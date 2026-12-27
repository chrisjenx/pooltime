//! A plain click on a link in a session on another machine opens it here. The session has the
//! mouse (Claude Code asks for its reports), so the terminal opens a link only with a modifier
//! (Cmd-click in iTerm2), and Claude Code's own answer to a click would be on its machine.

use std::time::{Duration, Instant};

use super::escapes::pieces;

/// How a link to a session starts; its id follows, and nothing else.
const SESSION_LINK: &str = "pooltime://session/";

/// Whether `url` is one of pooltime's own links, which no browser is ever given.
pub fn is_own(url: &str) -> bool {
    url.split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("pooltime"))
}

/// The id in a link to a session. The link's text comes from a session, so it must be exactly
/// an id as Claude Code makes them.
pub fn session_of(url: &str) -> Option<&str> {
    url.strip_prefix(SESSION_LINK)
        .filter(|id| crate::fleet::attach::frame::plain_session_id(id))
}

/// A second click on the same link this soon is a double click: it opens nothing more.
const DOUBLE: Duration = Duration::from_millis(500);

/// A press on a link, kept from the session until it is a click or a drag.
struct Down {
    at: (u16, u16),
    url: String,
    bytes: Vec<u8>,
}

/// The clicks in what is typed.
#[derive(Default)]
pub struct Clicks {
    down: Option<Down>,
    opened: Option<(String, Instant)>,
}

/// What [`Clicks::input`] makes of a read.
#[derive(Debug, Default, PartialEq)]
pub struct Judged {
    /// What goes to the session.
    pub pass: Vec<u8>,
    /// The links clicked, each with how much of `pass` was typed before it.
    pub open: Vec<(String, usize)>,
}

impl Clicks {
    /// `data` (whole escape sequences) as typed; `link_at` says what the cell at a row and
    /// column (from 0) links to. A click on a link is taken out; everything else goes on, a drag
    /// that starts on a link too (it selects).
    pub fn input(
        &mut self,
        data: &[u8],
        now: Instant,
        link_at: impl Fn(u16, u16) -> Option<String>,
    ) -> Judged {
        let mut out = Judged::default();
        for piece in pieces(data) {
            let mouse = report(piece);
            if let Some(down) = self.down.take() {
                match mouse {
                    // The pointer still on the cell.
                    Some((32, at, true)) if at == down.at => {
                        self.down = Some(down);
                        continue;
                    }
                    Some((0, at, false)) if at == down.at => {
                        let again = self.opened.as_ref().is_some_and(|(url, t)| {
                            *url == down.url && now.saturating_duration_since(*t) < DOUBLE
                        });
                        if !again {
                            out.open.push((down.url.clone(), out.pass.len()));
                        }
                        self.opened = Some((down.url, now));
                        continue;
                    }
                    _ => out.pass.extend(down.bytes),
                }
            }
            if let Some((0, at, true)) = mouse {
                if let Some(url) = link_at(at.0, at.1) {
                    self.down = Some(Down {
                        at,
                        url,
                        bytes: piece.to_vec(),
                    });
                    continue;
                }
            }
            out.pass.extend_from_slice(piece);
        }
        out
    }
}

/// An SGR mouse report (`ESC [ < button ; column ; row M`, `m` for a release): its button code,
/// the cell (row, column, from 0) and whether it is a press or a move.
fn report(seq: &[u8]) -> Option<(u16, (u16, u16), bool)> {
    let (&last, body) = seq.strip_prefix(b"\x1b[<")?.split_last()?;
    if !matches!(last, b'M' | b'm') {
        return None;
    }
    let mut n = std::str::from_utf8(body)
        .ok()?
        .split(';')
        .map(|n| n.parse::<u16>().ok());
    let (button, col, row) = (n.next()??, n.next()??, n.next()??);
    let at = (row.checked_sub(1)?, col.checked_sub(1)?);
    n.next().is_none().then_some((button, at, last == b'M'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_exact_link_to_a_session_names_one() {
        let long = format!("pooltime://session/{}", "a".repeat(65));
        for (url, own, id) in [
            ("pooltime://session/0a1b-2c", true, Some("0a1b-2c")),
            ("pooltime://session/", true, None),
            ("pooltime://session/a/b", true, None),
            ("pooltime://session/a?x=1", true, None),
            ("pooltime://session/a%20b", true, None),
            ("pooltime://session/--a b", true, None),
            ("pooltime://session/é", true, None),
            (&long, true, None),
            ("pooltime://join/abc", true, None),
            ("pooltime:session/a", true, None),
            ("PoolTime://session/a", true, None),
            ("https://session/a", false, None),
            ("https://example.com/pooltime://session/a", false, None),
        ] {
            assert_eq!((is_own(url), session_of(url)), (own, id), "{url}");
        }
    }

    /// Row 4, columns 10 to 19 are a link.
    fn link(row: u16, col: u16) -> Option<String> {
        (row == 4 && (10..20).contains(&col)).then(|| "https://example.com/a".to_owned())
    }

    fn run(c: &mut Clicks, data: &str, now: Instant) -> (String, usize) {
        let j = c.input(data.as_bytes(), now, link);
        (String::from_utf8(j.pass).unwrap(), j.open.len())
    }

    #[test]
    fn a_click_on_a_link_opens_it_and_never_reaches_the_session() {
        let (mut c, now) = (Clicks::default(), Instant::now());
        let j = c.input(b"\x1b[<0;11;5M\x1b[<0;11;5m", now, link);
        assert_eq!(j.open, [("https://example.com/a".to_owned(), 0)]);
        assert!(j.pass.is_empty());
        // What was typed around it goes on, and it says what came first.
        let j = Clicks::default().input(b"hi\x1b[<0;11;5M\x1b[<0;11;5m!", now, link);
        assert_eq!((j.open[0].1, &j.pass[..]), (2, &b"hi!"[..]));
        // In reads of its own, the pointer reported still in between.
        let later = now + Duration::from_secs(2);
        assert_eq!(run(&mut c, "\x1b[<0;12;5M", later), (String::new(), 0));
        assert_eq!(run(&mut c, "\x1b[<32;12;5M", later), (String::new(), 0));
        assert_eq!(run(&mut c, "\x1b[<0;12;5m", later), (String::new(), 1));
        // The second half of a double click opens nothing more.
        let double = "\x1b[<0;12;5M\x1b[<0;12;5m";
        assert_eq!(run(&mut c, double, later), (String::new(), 0));
    }

    #[test]
    fn everything_else_goes_to_the_session_as_typed() {
        let (mut c, now) = (Clicks::default(), Instant::now());
        for typed in [
            "hi",
            "\x1b[A",
            // Beside a link, with a modifier, another button, the wheel, moving.
            "\x1b[<0;30;5M\x1b[<0;30;5m",
            "\x1b[<16;11;5M\x1b[<16;11;5m",
            "\x1b[<2;11;5M\x1b[<2;11;5m",
            "\x1b[<64;11;5M",
            "\x1b[<35;11;5M",
            // A drag from a link, and one that ends off it.
            "\x1b[<0;11;5M\x1b[<32;15;5M\x1b[<0;15;5m",
            "\x1b[<0;11;5M\x1b[<0;11;6m",
            // A key between press and release.
            "\x1b[<0;11;5Mx\x1b[<0;11;5m",
        ] {
            assert_eq!(run(&mut c, typed, now), (typed.to_owned(), 0), "{typed:?}");
        }
    }
}
