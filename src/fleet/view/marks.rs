//! What the attach helper ([`super::attach_pty`]) tells the view's relay ([`super::relay`])
//! about its link, in its own output: the link went (the session's screen stays, with a
//! notice), a new attach is drawing (shown afresh, as an opening is), or it ended and why.
//!
//! Each is an APC string (`ESC _ … ESC \`, which terminals and the relay's screen model
//! ignore) holding a random token the relay gave the helper in [`ENV`]: a session's own
//! output can't pass for one, and a helper started without the token (by an older view)
//! writes none. The relay takes them out before anything reaches the terminal.

/// The variable the relay puts the token in, for the helper it starts.
pub const ENV: &str = "POOLTIME_ATTACH_MARKS";
const LEAD: &[u8] = b"\x1b_pooltime-attach;";
const ST: &[u8] = b"\x1b\\";
/// Longest text a mark carries; longer is cut. A reason can name a whole path, twice as long quoted.
const TEXT_MAX: usize = 2500;
/// A mark not closed within this many bytes is no mark: what was held back goes on as output.
const MARK_MAX: usize = 4 * TEXT_MAX + 256;

/// What the helper says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The link to `machine` went; the helper is getting it back. Keys typed now are dropped.
    Lost { machine: String },
    /// A new attach got going: what follows is its output, drawn from scratch.
    Back,
    /// The helper is ending, for this reason (the link could not be got back, or the machine
    /// said the session can't go on).
    Fail { message: String },
}

/// A fresh random token.
pub fn new_token() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

/// Whether `t` can be a token ([`new_token`]): plain hex, 16 to 64 long.
pub fn token_ok(t: &str) -> bool {
    (16..=64).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `text` as a mark carries it: no control characters (no `ESC` or `;` can end it early), at
/// most [`TEXT_MAX`] characters.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(TEXT_MAX)
        .collect()
}

/// `mark` with `token`, as the helper writes it.
pub fn encode(token: &str, mark: &Mark) -> Vec<u8> {
    let body = match mark {
        Mark::Lost { machine } => format!("lost;{}", clean(machine)),
        Mark::Back => "back".to_owned(),
        Mark::Fail { message } => format!("fail;{}", clean(message)),
    };
    let mut out = LEAD.to_vec();
    out.extend_from_slice(token.as_bytes());
    out.push(b';');
    out.extend_from_slice(body.as_bytes());
    out.extend_from_slice(ST);
    out
}

fn decode(body: &[u8]) -> Option<Mark> {
    let body = std::str::from_utf8(body).ok()?;
    let (kind, text) = body.split_once(';').unwrap_or((body, ""));
    match kind {
        "lost" => Some(Mark::Lost {
            machine: text.to_owned(),
        }),
        "back" => Some(Mark::Back),
        "fail" => Some(Mark::Fail {
            message: text.to_owned(),
        }),
        // A newer helper's: ignored.
        _ => None,
    }
}

/// A piece of the helper's output: terminal bytes, or a mark, in the order written.
#[derive(Debug, PartialEq, Eq)]
pub enum Piece {
    Data(Vec<u8>),
    Mark(Mark),
}

/// Finds the marks of one token in the helper's output, across reads: a read that ends
/// inside one (or inside what may be the start of one) keeps that tail for the next.
pub struct Scanner {
    prefix: Vec<u8>,
    carry: Vec<u8>,
}

impl Scanner {
    pub fn new(token: &str) -> Scanner {
        let mut prefix = LEAD.to_vec();
        prefix.extend_from_slice(token.as_bytes());
        prefix.push(b';');
        Scanner {
            prefix,
            carry: Vec::new(),
        }
    }

    /// `data`, read next, as output and marks.
    pub fn scan(&mut self, data: &[u8]) -> Vec<Piece> {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(data);
        let mut out = Vec::new();
        let mut from = 0;
        let data = |out: &mut Vec<Piece>, b: &[u8]| {
            if !b.is_empty() {
                out.push(Piece::Data(b.to_vec()));
            }
        };
        loop {
            let rest = &buf[from..];
            let Some(at) = find(rest, &self.prefix) else {
                // The tail may be the start of a mark cut by the read.
                let keep = (1..self.prefix.len().min(rest.len() + 1))
                    .rev()
                    .find(|&k| self.prefix.starts_with(&rest[rest.len() - k..]))
                    .unwrap_or(0);
                data(&mut out, &rest[..rest.len() - keep]);
                self.carry = rest[rest.len() - keep..].to_vec();
                return out;
            };
            data(&mut out, &rest[..at]);
            let body_at = at + self.prefix.len();
            match find(&rest[body_at..], ST) {
                Some(len) => {
                    if let Some(m) = decode(&rest[body_at..body_at + len]) {
                        out.push(Piece::Mark(m));
                    }
                    from += body_at + len + ST.len();
                }
                None if rest.len() - at <= MARK_MAX => {
                    self.carry = rest[at..].to_vec();
                    return out;
                }
                None => {
                    data(&mut out, &rest[at..]);
                    return out;
                }
            }
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn lost() -> Mark {
        Mark::Lost {
            machine: "mini-1".into(),
        }
    }

    #[test]
    fn marks_come_out_in_order_with_the_output_around_them() {
        let mut s = Scanner::new(TOKEN);
        let mut read = b"old screen".to_vec();
        read.extend(encode(TOKEN, &lost()));
        read.extend(encode(TOKEN, &Mark::Back));
        read.extend_from_slice(b"\x1b[2Jnew");
        assert_eq!(
            s.scan(&read),
            vec![
                Piece::Data(b"old screen".to_vec()),
                Piece::Mark(lost()),
                Piece::Mark(Mark::Back),
                Piece::Data(b"\x1b[2Jnew".to_vec()),
            ]
        );
    }

    #[test]
    fn a_mark_cut_between_reads_is_put_together() {
        let whole = [&b"ab"[..], &encode(TOKEN, &Mark::Back), b"cd"].concat();
        for cut in 1..whole.len() {
            let mut s = Scanner::new(TOKEN);
            let mut got = s.scan(&whole[..cut]);
            got.extend(s.scan(&whole[cut..]));
            let mut data = Vec::new();
            let mut marks = Vec::new();
            for p in got {
                match p {
                    Piece::Data(d) => data.extend(d),
                    Piece::Mark(m) => {
                        // Output before it has all come out by then.
                        assert_eq!(data, b"ab", "cut at {cut}");
                        marks.push(m);
                    }
                }
            }
            assert_eq!(data, b"abcd", "cut at {cut}");
            assert_eq!(marks, vec![Mark::Back], "cut at {cut}");
        }
    }

    #[test]
    fn another_token_or_a_lookalike_is_plain_output() {
        let mut s = Scanner::new(TOKEN);
        let other = encode("ffffffffffffffffffffffffffffffff", &Mark::Back);
        assert_eq!(s.scan(&other), vec![Piece::Data(other.clone())]);
        // An APC that never ends is let through once it is clearly no mark.
        let mut open = Scanner::new(TOKEN);
        let mut start = b"\x1b_pooltime-attach;".to_vec();
        start.extend_from_slice(TOKEN.as_bytes());
        start.extend_from_slice(b";lost;");
        assert_eq!(open.scan(&start), vec![]);
        let long = vec![b'x'; MARK_MAX];
        let got = open.scan(&long);
        assert_eq!(got, vec![Piece::Data([&start[..], &long[..]].concat())]);
    }

    #[test]
    fn text_is_kept_plain_and_unknown_kinds_are_dropped() {
        let fail = Mark::Fail {
            message: "lost\x1b\\ the link;\r\nreally".into(),
        };
        let mut s = Scanner::new(TOKEN);
        assert_eq!(
            s.scan(&encode(TOKEN, &fail)),
            vec![Piece::Mark(Mark::Fail {
                message: "lost \\ the link;  really".into()
            })]
        );
        let mut newer = b"\x1b_pooltime-attach;".to_vec();
        newer.extend_from_slice(TOKEN.as_bytes());
        newer.extend_from_slice(b";ping\x1b\\x");
        assert_eq!(s.scan(&newer), vec![Piece::Data(b"x".to_vec())]);
    }

    /// The longest path there is, every character of it four bytes.
    #[test]
    fn a_reason_with_a_long_path_comes_whole() {
        let fail = Mark::Fail {
            message: format!("make it again: mkdir -p '/{}'", "𝄞".repeat(2000)),
        };
        let got = Scanner::new(TOKEN).scan(&encode(TOKEN, &fail));
        assert_eq!(got, vec![Piece::Mark(fail)]);
    }

    #[test]
    fn tokens_are_random_hex() {
        let (a, b) = (new_token(), new_token());
        assert!(token_ok(&a) && token_ok(&b));
        assert_ne!(a, b);
        for bad in ["", "abc", "zz23456789abcdef", &"a".repeat(65)] {
            assert!(!token_ok(bad), "{bad:?}");
        }
    }
}
