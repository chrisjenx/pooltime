//! A row of pooltime's own over an open session (#660): an assistant's chat says there which project it
//! is, what waits for the owner, and the way back to the list.
//!
//! The session is told of a terminal with one row less, and all it draws is moved down by one: the
//! places it names, and the part of the screen that scrolls. What the terminal says of places
//! (the mouse, the cursor) is moved up again on its way in.

use std::time::{Duration, Instant};

use super::escapes::{pieces, Kind, Queries};

/// What stands in the row at a width: text and its colours, all of the width, without any move of the
/// cursor.
pub type Line<'a> = &'a (dyn Fn(u16) -> Vec<u8> + Sync);

/// How long a session's saved place of the cursor keeps the row from being drawn: ours is saved in the
/// same slot.
const SAVED_FOR: Duration = Duration::from_secs(1);
/// Drawn again this often: some terminals let a session's cursor go above the part that is its own.
const EVERY: Duration = Duration::from_secs(5);
/// The least rows of a terminal that has room for it.
pub const LEAST: u16 = 4;
/// The longest cut-short mouse report that is waited for.
const REPORT_MAX: usize = 32;

pub struct TopRow<'a> {
    line: Line<'a>,
    /// The session's size: a row less than the terminal's.
    rows: u16,
    cols: u16,
    /// What was drawn last.
    drawn: Vec<u8>,
    drawn_at: Option<Instant>,
    /// Something cleared it.
    gone: bool,
    /// The session counts its places from the scrolling part (DECOM), which is moved already.
    origin: bool,
    /// Since when it has the cursor's place saved.
    saved: Option<Instant>,
    /// The start of a mouse report whose end is still to come.
    carry: Vec<u8>,
}

/// What came in, for the session.
#[derive(Debug, Default, PartialEq)]
pub struct In {
    pub data: Vec<u8>,
    /// The row was clicked: `data` is what came before that.
    pub clicked: bool,
}

/// A CSI's private mark (`?`, `<`, …), its numbers as written, and its final byte.
fn csi(seq: &[u8]) -> Option<(&[u8], &[u8], u8)> {
    let (&end, body) = seq.strip_prefix(b"\x1b[")?.split_last()?;
    let mark = body.iter().take_while(|b| (0x3c..=0x3f).contains(*b));
    let (mark, numbers) = body.split_at(mark.count());
    Some((mark, numbers, end))
}

/// The number at `i` of `numbers`: none where nothing, or a 0, stands there, which is the default.
fn number(numbers: &[u8], i: usize) -> Option<u16> {
    let one = numbers.split(|b| *b == b';').nth(i)?;
    let n = std::str::from_utf8(one).ok()?.parse().ok()?;
    Some(n).filter(|n| *n > 0)
}

/// `numbers` with the one at `i` as `n`.
fn with(numbers: &[u8], i: usize, n: u32) -> Vec<u8> {
    let mut all: Vec<Vec<u8>> = numbers.split(|b| *b == b';').map(<[u8]>::to_vec).collect();
    if let Some(one) = all.get_mut(i) {
        *one = n.to_string().into_bytes();
    }
    all.join(&b';')
}

impl<'a> TopRow<'a> {
    /// Over a session of `rows` x `cols`.
    pub fn new(line: Line<'a>, rows: u16, cols: u16) -> TopRow<'a> {
        TopRow {
            line,
            rows,
            cols,
            drawn: Vec::new(),
            drawn_at: None,
            gone: false,
            origin: false,
            saved: None,
            carry: Vec::new(),
        }
    }

    /// The part of the screen that scrolls: from the session's row `top` to its `bottom`.
    fn part(&self, top: u16, bottom: u16) -> String {
        format!("\x1b[{};{}r", u32::from(top) + 1, u32::from(bottom) + 1)
    }

    /// The row drawn, with the cursor and all that goes with it as it was.
    fn paint(&mut self) -> Vec<u8> {
        self.drawn = (self.line)(self.cols);
        self.drawn_at = Some(Instant::now());
        self.gone = false;
        let mut out = b"\x1b7\x1b[?6l\x1b(B\x0f\x1b[1;1H\x1b[0m".to_vec();
        out.extend_from_slice(&self.drawn);
        out.extend_from_slice(b"\x1b[0m\x1b8");
        out
    }

    /// Before a session's first output, and before that of one that starts again.
    pub fn begin(&mut self) -> Vec<u8> {
        (self.origin, self.saved) = (false, None);
        self.carry.clear();
        let mut out = b"\x1b[?6l".to_vec();
        out.extend(self.part(1, self.rows).into_bytes());
        out.extend(self.paint());
        out.extend_from_slice(b"\x1b[2;1H");
        out
    }

    /// The terminal has another size, and `rows` x `cols` of it are the session's.
    pub fn resize(&mut self, rows: u16, cols: u16) -> Vec<u8> {
        (self.rows, self.cols) = (rows, cols);
        self.again()
    }

    /// Set the scrolling part and draw the row, with the cursor left where it is.
    fn again(&mut self) -> Vec<u8> {
        let mut out = b"\x1b7".to_vec();
        out.extend(self.part(1, self.rows).into_bytes());
        out.extend_from_slice(b"\x1b8");
        out.extend(self.paint());
        out
    }

    /// The row drawn again, if it says something else now or was cleared.
    pub fn due(&mut self, now: Instant) -> Option<Vec<u8>> {
        let saved = |t: Instant| now.saturating_duration_since(t) < SAVED_FOR;
        if self.saved.is_some_and(saved) {
            return None;
        }
        let old = |t: Instant| now.saturating_duration_since(t) >= EVERY;
        (self.gone || self.drawn_at.is_some_and(old) || (self.line)(self.cols) != self.drawn)
            .then(|| self.paint())
    }

    /// Whole sequences of our own, drawn over the session by its places: moved down.
    pub fn over(&mut self, ours: &[u8]) -> Vec<u8> {
        let was = (self.saved, self.origin);
        let out = self.down(ours);
        (self.saved, self.origin) = was;
        out
    }

    /// Whole sequences of the session's, moved down by the row.
    pub fn down(&mut self, out: &[u8]) -> Vec<u8> {
        let mut to = Vec::with_capacity(out.len() + 64);
        for p in pieces(out) {
            if p[0] != 0x1b {
                to.extend_from_slice(p);
                continue;
            }
            self.sequence(p, &mut to);
            if self.gone && self.saved.is_none() {
                to.extend(self.paint());
            }
        }
        to
    }

    fn sequence(&mut self, p: &[u8], to: &mut Vec<u8>) {
        match p {
            b"\x1b7" | b"\x1b[s" => self.saved = Some(Instant::now()),
            b"\x1b8" | b"\x1b[u" => self.saved = None,
            // All of the terminal as it was at first.
            b"\x1bc" => {
                to.extend_from_slice(p);
                to.extend(self.begin());
                return;
            }
            b"\x1b[!p" | b"\x1b#8" => {
                (self.origin, self.saved) = (false, None);
                to.extend_from_slice(p);
                to.extend(self.again());
                return;
            }
            _ => {}
        }
        let Some((mark, numbers, end)) = csi(p) else {
            to.extend_from_slice(p);
            return;
        };
        let plain = mark.is_empty() && numbers.iter().all(|b| b.is_ascii_digit() || *b == b';');
        match end {
            b'H' | b'f' | b'd' if plain && !self.origin => {
                let row = u32::from(number(numbers, 0).unwrap_or(1)) + 1;
                to.extend_from_slice(b"\x1b[");
                to.extend(with(numbers, 0, row));
                to.push(end);
            }
            b'r' if plain => {
                let top = number(numbers, 0).unwrap_or(1);
                let bottom = number(numbers, 1).unwrap_or(self.rows).min(self.rows);
                // The terminal takes no other.
                if top < bottom {
                    to.extend(self.part(top, bottom).into_bytes());
                    if !self.origin {
                        to.extend_from_slice(b"\x1b[2;1H");
                    }
                }
            }
            b'h' | b'l' if mark == b"?" && numbers.split(|b| *b == b';').any(|n| n == b"6") => {
                self.origin = end == b'h';
                to.extend_from_slice(p);
                if !self.origin {
                    to.extend_from_slice(b"\x1b[2;1H");
                }
            }
            b'J' => {
                self.gone |= matches!(number(numbers, 0), Some(1 | 2));
                to.extend_from_slice(p);
            }
            _ => to.extend_from_slice(p),
        }
    }

    /// What was typed or said by the terminal, as the session's: its places moved up. The row itself is
    /// not the session's, but the end of what was begun below it with the mouse.
    pub fn up(&mut self, data: &[u8], queries: &Queries, now: Instant) -> In {
        let mut all = std::mem::take(&mut self.carry);
        all.extend_from_slice(data);
        let mut got = In::default();
        let mut at = 0;
        for p in pieces(&all) {
            at += p.len();
            let cut = at == all.len() && !p.last().is_some_and(|b| b.is_ascii_alphabetic());
            if cut && p.starts_with(b"\x1b[<") && p.len() < REPORT_MAX {
                self.carry = p.to_vec();
                break;
            }
            match self.report(p, queries, now) {
                Some(p) => got.data.extend(p),
                None => {
                    got.clicked = true;
                    break;
                }
            }
        }
        got
    }

    /// One piece of what came in; none for a click on the row.
    fn report(&self, p: &[u8], queries: &Queries, now: Instant) -> Option<Vec<u8>> {
        let same = || Some(p.to_vec());
        let Some((mark, numbers, end)) = csi(p) else {
            return same();
        };
        let moved = |i: usize, n: u32| {
            let numbers = with(numbers, i, n);
            Some([b"\x1b[", mark, &numbers[..], &[end]].concat())
        };
        let less = |i: usize| match number(numbers, i) {
            Some(n) => moved(i, u32::from(n).saturating_sub(1).max(1)),
            None => same(),
        };
        match (mark, end) {
            (b"<", b'M' | b'm') => {
                let button = numbers.split(|b| *b == b';').next().unwrap_or_default();
                let button = std::str::from_utf8(button)
                    .ok()
                    .and_then(|b| b.parse().ok());
                let button: u16 = button.unwrap_or(0);
                if number(numbers, 2) != Some(1) {
                    return less(2);
                }
                let (moves, wheel) = (button & 32 != 0, button & 64 != 0);
                match end {
                    b'M' if button & 0b1100_0011 == 0 && !moves => None,
                    // Let go there, or drawn over it, it goes on in the first row.
                    b'm' => less(2),
                    _ if moves && !wheel && button & 3 != 3 => less(2),
                    _ => Some(Vec::new()),
                }
            }
            (b"" | b"?", b'R') if queries.asked(Kind::Cpr, now) => less(0),
            (b"", b't') if number(numbers, 0) == Some(8) => less(1),
            (b"", b't') if number(numbers, 0) == Some(48) => less(1),
            (b"", b't') if number(numbers, 0) == Some(4) => {
                let (tall, rows) = (number(numbers, 1).unwrap_or(0), u32::from(self.rows));
                moved(1, u32::from(tall) * rows / (rows + 1))
            }
            _ => same(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU16;

    use super::*;

    const LINE: &[u8] = b"the row   ";

    fn line(cols: u16) -> Vec<u8> {
        LINE[..usize::from(cols).min(LINE.len())].to_vec()
    }

    fn dim(n: u16) -> NonZeroU16 {
        NonZeroU16::new(n).unwrap()
    }

    fn screen(bytes: &[u8], rows: u16) -> vt100::Parser {
        let mut p = vt100::Parser::new(dim(rows), dim(10), 0);
        p.process(bytes);
        p
    }

    fn rows(p: &vt100::Parser) -> Vec<String> {
        let all = p.screen().rows(0, 10);
        all.map(|r| r.trim_end().to_owned()).collect()
    }

    /// Whatever a session draws in 5 rows stands one row lower in 6, under the row, with the cursor
    /// in the same place.
    #[test]
    fn what_a_session_draws_stands_under_the_row() {
        let all: [&[u8]; 15] = [
            b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven",
            b"\x1b[Ha\x1b[2;3Hb\x1b[;4Hc\x1b[5Hd\x1b[3dx\x1b[99;1Hlast",
            b"1\r\n2\r\n3\r\n4\r\n5\x1b[2;4r\x1b[1S\x1b[rx\x1b[4;1Hy",
            b"1\r\n2\r\n3\r\n4\r\n5\x1b[2r\x1b[5;1H\n\nz\x1b[r",
            b"a\x1b[2J\x1b[Hb",
            b"a\r\nb\r\nc\x1b[1Jd",
            b"a\x1b[3;1Hb\x1b[Jc",
            b"a\r\nb\x1b[H\x1bMtop",
            b"a\r\nb\x1b[H\x1b[2Lin",
            b"a\r\nb\r\nc\x1b[H\x1b[1Mup",
            b"\x1b[9Aup\x1b[9Bdown\x1b[9Aup",
            b"\x1b7\x1b[4;4Hx\x1b[2J\x1b8y",
            b"\x1b[2;4r\x1b[?6h\x1b[1;1Ha\x1b[?6lb\x1b[r",
            b"abc\x1bcd\x1b[2;2He",
            b"0123456789012\x1b[3;1Hx",
        ];
        for out in all {
            let alone = screen(out, 5);
            // However it is read.
            for by in [1, out.len()] {
                let mut top = TopRow::new(&line, 5, 10);
                let mut to = top.begin();
                let mut whole = Vec::new();
                for b in out.chunks(by) {
                    whole.extend_from_slice(b);
                    let n = super::super::escapes::whole_len(&whole);
                    let rest = whole.split_off(n);
                    to.extend(top.down(&whole));
                    whole = rest;
                }
                let under = screen(&to, 6);
                let name = String::from_utf8_lossy(out).into_owned();
                assert_eq!(rows(&under)[0], "the row", "{name:?}");
                assert_eq!(rows(&under)[1..], rows(&alone)[..], "{name:?}");
                let (y, x) = alone.screen().cursor_position();
                assert_eq!(under.screen().cursor_position(), (y + 1, x), "{name:?}");
            }
        }
    }

    /// A terminal takes no part that isn't one, and leaves the cursor where it is.
    #[test]
    fn a_part_that_is_none_goes_nowhere() {
        let mut top = TopRow::new(&line, 5, 10);
        assert_eq!(top.down(b"\x1b[4;2rx\x1b[9;9ry"), b"xy");
        assert_eq!(top.down(b"\x1b[2;99r"), b"\x1b[3;6r\x1b[2;1H");
    }

    #[test]
    fn it_is_drawn_again_when_it_says_something_else_and_after_a_resize() {
        let text = std::sync::Mutex::new("one       ");
        let line = |_: u16| text.lock().unwrap().as_bytes().to_vec();
        let mut top = TopRow::new(&line, 3, 10);
        let mut p = screen(&top.begin(), 4);
        p.process(&top.down(b"a\r\nbc"));
        let now = Instant::now();
        assert_eq!(top.due(now), None);
        *text.lock().unwrap() = "two       ";
        p.process(&top.due(now).unwrap());
        assert_eq!(rows(&p), ["two", "a", "bc", ""]);
        assert_eq!(p.screen().cursor_position(), (2, 2));
        assert_eq!(top.due(now), None);
        p.process(b"\x1b7\x1b[1;1Hover\x1b8");
        p.process(&top.due(now + EVERY + SAVED_FOR).unwrap());
        assert_eq!(rows(&p)[0], "two");
        // Not while the session has a place saved, which ours would take.
        *text.lock().unwrap() = "three     ";
        p.process(&top.down(b"\x1b7\x1b[3;1Hx"));
        assert_eq!(top.due(now), None);
        p.process(&top.down(b"\x1b8y"));
        p.process(&top.due(now).unwrap());
        assert_eq!(rows(&p), ["three", "a", "bcy", "x"]);
        p.screen_mut().set_size(dim(6), dim(10));
        p.process(&top.resize(5, 10));
        p.process(&top.down(b"\x1b[5;1Hlow\x1b[H"));
        assert_eq!(rows(&p), ["three", "a", "bcy", "x", "", "low"]);
        assert_eq!(p.screen().cursor_position(), (1, 0));
        p.process(&top.over(b"\x1b7\x1b[5;1Hours\x1b8"));
        assert_eq!(rows(&p)[5], "ours");
    }

    #[test]
    fn what_the_terminal_says_of_places_is_moved_up() {
        let mut top = TopRow::new(&line, 23, 80);
        let now = Instant::now();
        let none = Queries::default();
        let mut up = |s: &str| {
            let got = top.up(s.as_bytes(), &none, now);
            (String::from_utf8(got.data).unwrap(), got.clicked)
        };
        let is = |s: &str| (s.to_owned(), false);
        assert_eq!(
            up("ab\x1b[<0;3;4M\x1b[<0;3;4mc"),
            is("ab\x1b[<0;3;3M\x1b[<0;3;3mc")
        );
        assert_eq!(up("\x1b[A\x1b[1;5R\x1b"), is("\x1b[A\x1b[1;5R\x1b"));
        assert_eq!(
            up("\x1b[8;24;80t\x1b[4;480;800t"),
            is("\x1b[8;23;80t\x1b[4;460;800t")
        );
        // A click on the row; what came before it is the session's.
        assert_eq!(up("x\x1b[<0;9;1My"), ("x".into(), true));
        // The wheel and the pointer over it are nobody's, a button let go there is the session's.
        assert_eq!(up("\x1b[<64;9;1M\x1b[<35;9;1M\x1b[<2;9;1M"), is(""));
        assert_eq!(
            up("\x1b[<32;9;1M\x1b[<0;9;1m"),
            is("\x1b[<32;9;1M\x1b[<0;9;1m")
        );
        // One cut in two.
        assert_eq!(up("a\x1b[<0;3"), is("a"));
        assert_eq!(up(";12Mb"), is("\x1b[<0;3;11Mb"));
        let mut asked = Queries::default();
        asked.saw(b"\x1b[6n", now);
        assert_eq!(top.up(b"\x1b[7;2R", &asked, now).data, b"\x1b[6;2R");
    }
}
