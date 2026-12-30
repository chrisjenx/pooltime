//! Masking a command's output: each key's value, and its standard base64 (padded and unpadded)
//! and URL-encoded (upper- or lowercase hex) forms, becomes `<redacted:NAME>`.
//!
//! The masker is a guard rail, not a boundary. It does not catch, among others: `+` for a space
//! in URL encoding, base64 wrapped across lines, base64 of a value together with other bytes
//! (`user:TOKEN`), or any other transformation of a value.

use super::Keys;

/// Values shorter than this many characters are not masked (they would mangle output).
pub const MIN_LEN: usize = 4;

/// The names of the keys too short to mask, sorted.
pub fn too_short(keys: &Keys) -> Vec<&str> {
    keys.iter()
        .filter(|(_, v)| v.expose().chars().count() < MIN_LEN)
        .map(|(k, _)| k)
        .collect()
}

/// Rewrites one output stream. Output that can't be the start of a pattern is released at once;
/// only a tail that is the start of one is held back until the next chunk (or [`finish`]) shows
/// whether it is.
///
/// [`finish`]: Masker::finish
pub struct Masker {
    /// (pattern, its replacement), longest pattern first.
    patterns: Vec<(Vec<u8>, Vec<u8>)>,
    held: Vec<u8>,
    /// How many leading bytes of `held` belong to a match already replaced in released output.
    carried: usize,
}

impl Masker {
    pub fn new(keys: &Keys) -> Masker {
        use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
        use base64::Engine;
        let mut patterns = Vec::new();
        for (name, value) in keys.iter() {
            let raw = value.expose();
            if raw.chars().count() < MIN_LEN {
                continue;
            }
            let replacement = format!("<redacted:{name}>").into_bytes();
            let forms = [
                raw.to_owned(),
                STANDARD.encode(raw),
                STANDARD_NO_PAD.encode(raw),
                url_encode(raw, false),
                url_encode(raw, true),
            ];
            for (i, form) in forms.iter().enumerate() {
                if forms[..i].contains(form) {
                    continue;
                }
                patterns.push((form.as_bytes().to_vec(), replacement.clone()));
            }
        }
        patterns.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        Masker {
            patterns,
            held: Vec::new(),
            carried: 0,
        }
    }

    /// The masked output of `chunk` (with what was held before it) that is safe to release.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.held.extend_from_slice(chunk);
        self.scan(false)
    }

    /// The rest of the output, at the end of the stream.
    pub fn finish(mut self) -> Vec<u8> {
        self.scan(true)
    }

    /// Every byte of `held` inside any pattern's match is dropped; each run of overlapping
    /// matches becomes one replacement, that of the longest pattern matching where the run
    /// starts, so overlapping values leave no byte of either. Unless `end`, the bytes from the
    /// first that could start a longer pattern on are held back (fewer than the longest pattern),
    /// noting how many of them a released run already covers.
    fn scan(&mut self, end: bool) -> Vec<u8> {
        let buf = std::mem::take(&mut self.held);
        let n = buf.len();
        let hold = if end {
            n
        } else {
            (0..n)
                .find(|&i| {
                    let rest = &buf[i..];
                    self.patterns
                        .iter()
                        .any(|(p, _)| p.len() > rest.len() && p.starts_with(rest))
                })
                .unwrap_or(n)
        };
        // Bytes before `reach` are in a run already replaced.
        let mut reach = self.carried;
        let mut out = Vec::with_capacity(hold);
        for i in 0..hold {
            let rest = &buf[i..];
            let found = self.patterns.iter().find(|(p, _)| rest.starts_with(p));
            if i >= reach {
                match found {
                    Some((_, replacement)) => out.extend_from_slice(replacement),
                    None => {
                        out.push(buf[i]);
                        continue;
                    }
                }
            }
            if let Some((p, _)) = found {
                reach = reach.max(i + p.len());
            }
        }
        self.carried = reach.saturating_sub(hold);
        self.held = buf[hold..].to_vec();
        out
    }
}

/// Percent-encoding of every byte outside the unreserved set (`A-Z a-z 0-9 - . _ ~`), with
/// lowercase hex digits if `lower`.
fn url_encode(s: &str, lower: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&if lower {
                format!("%{b:02x}")
            } else {
                format!("%{b:02X}")
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::secrets::Secret;

    fn keys(pairs: &[(&str, &str)]) -> Keys {
        Keys::from(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), Secret::new(*v)))
                .collect::<BTreeMap<_, _>>(),
        )
    }

    fn mask_all(m: &mut Masker, chunks: &[&[u8]]) -> String {
        let mut out = Vec::new();
        for c in chunks {
            out.extend(m.push(c));
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn values_and_their_base64_and_url_forms_are_masked() {
        // "tok/en+1=" is "dG9rL2VuKzE9" in base64 and "tok%2Fen%2B1%3D" URL-encoded;
        // "abcde" is "YWJjZGU=" padded and "YWJjZGU" unpadded.
        let k = keys(&[("TOKEN", "tok/en+1="), ("OTHER", "abcde")]);
        let mut m = Masker::new(&k);
        let mut out = mask_all(
            &mut m,
            &[
                b"raw tok/en+1= b64 dG9rL2VuKzE9 url tok%2Fen%2B1%3D\n",
                b"YWJjZGU= and YWJjZGU. abcde\n",
            ],
        );
        out.push_str(&String::from_utf8(m.finish()).unwrap());
        assert_eq!(
            out,
            "raw <redacted:TOKEN> b64 <redacted:TOKEN> url <redacted:TOKEN>\n\
             <redacted:OTHER> and <redacted:OTHER>. <redacted:OTHER>\n"
        );
    }

    #[test]
    fn a_value_split_across_writes_is_masked() {
        let k = keys(&[("TOKEN", "s3cr3tvalue")]);
        let mut m = Masker::new(&k);
        // Text that can't start the value is released at once; a possible start is held.
        assert_eq!(m.push(b"progress 10%\r"), b"progress 10%\r");
        assert_eq!(m.push(b"key=s3c"), b"key=");
        assert_eq!(m.push(b"r3tval"), b"");
        assert_eq!(m.push(b"ue done s3"), b"<redacted:TOKEN> done ");
        // A held start that turns out not to be the value is released.
        assert_eq!(m.push(b"x"), b"s3x");
        assert_eq!(m.push(b" s3cr"), b" ");
        assert_eq!(m.finish(), b"s3cr");
    }

    #[test]
    fn longest_pattern_wins_when_they_overlap() {
        let k = keys(&[("SHORT", "abcd"), ("LONG", "abcdef")]);
        let mut m = Masker::new(&k);
        assert_eq!(m.push(b"abcd"), b"");
        assert_eq!(m.push(b"ef abcd!"), b"<redacted:LONG> <redacted:SHORT>!");
        let mut m = Masker::new(&k);
        assert_eq!(m.push(b"abcd"), b"");
        assert_eq!(m.finish(), b"<redacted:SHORT>");
    }

    #[test]
    fn overlapping_values_leave_no_byte_of_either() {
        let k = keys(&[("A", "wxyz"), ("B", "yzab12")]);
        let mut m = Masker::new(&k);
        assert_eq!(m.push(b"wxyzab12\n"), b"<redacted:A>\n");
        // The same, split so that B is still incomplete when A is released.
        let mut m = Masker::new(&k);
        let mut out = m.push(b"wxyzab");
        out.extend(m.push(b"12!"));
        out.extend(m.finish());
        assert_eq!(out, b"<redacted:A>!");
    }

    #[test]
    fn a_replaced_run_is_never_released_again() {
        let k = keys(&[("A", "wxyz"), ("B", "yzab12")]);
        let stream = |chunks: &[&[u8]]| {
            let mut m = Masker::new(&k);
            let mut out = Vec::new();
            for c in chunks {
                out.extend(m.push(c));
            }
            out.extend(m.finish());
            String::from_utf8(out).unwrap()
        };
        assert_eq!(stream(&[b"wxyzab", b"1", b"x\n"]), "<redacted:A>ab1x\n");
        assert_eq!(stream(&[b"wxyzab", b"1", b"2!"]), "<redacted:A>!");
    }

    /// Every split of each input into 2 and 3 chunks gives the one-shot output, which holds no
    /// value.
    #[test]
    fn output_does_not_depend_on_how_it_is_split() {
        type Case<'a> = (&'a [(&'a str, &'a str)], &'a [&'a str]);
        let cases: &[Case] = &[
            (
                &[("A", "wxyz"), ("B", "yzab12")],
                &["wxyzab12\n", "wxyzab1x\n", "yzab12wxyz", "wxwxyzabwxyz"],
            ),
            (
                &[("SHORT", "abcd"), ("LONG", "abcdef")],
                &["abcdef abcd abcdeabcdef", "aabcdabcdefe"],
            ),
            (&[("T", "s3cr3t")], &["s3cr3ts3cr3t s3s3cr3t s3cr3"]),
        ];
        for (pairs, inputs) in cases {
            let k = keys(pairs);
            for input in *inputs {
                let input = input.as_bytes();
                let mut whole = Masker::new(&k);
                let mut expected = whole.push(input);
                expected.extend(whole.finish());
                let text = String::from_utf8(expected.clone()).unwrap();
                for (_, v) in pairs.iter() {
                    assert!(!text.contains(v), "{text:?} holds {v:?}");
                }
                let n = input.len();
                for i in 0..=n {
                    for j in i..=n {
                        let mut m = Masker::new(&k);
                        let mut out = m.push(&input[..i]);
                        out.extend(m.push(&input[i..j]));
                        out.extend(m.push(&input[j..]));
                        out.extend(m.finish());
                        assert_eq!(
                            String::from_utf8(out).unwrap(),
                            text,
                            "{:?} split at {i}, {j}",
                            String::from_utf8_lossy(input)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn lowercase_percent_hex_is_masked() {
        let k = keys(&[("TOKEN", "tok/en")]);
        let mut m = Masker::new(&k);
        let mut out = m.push(b"tok%2fen tok%2Fen");
        out.extend(m.finish());
        assert_eq!(out, b"<redacted:TOKEN> <redacted:TOKEN>");
    }

    #[test]
    fn short_values_are_left_alone() {
        let k = keys(&[("PIN", "123"), ("LONG", "1234")]);
        assert_eq!(too_short(&k), vec!["PIN"]);
        let mut m = Masker::new(&k);
        assert_eq!(m.push(b"12 123 x\n"), b"12 123 x\n");
        assert_eq!(m.finish(), b"");
        // Characters, not bytes: "été" is 5 bytes but 3 characters.
        assert_eq!(too_short(&keys(&[("E", "été")])), vec!["E"]);
    }
}
