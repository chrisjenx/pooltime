//! The sentences of a line.

use std::ops::Range;

/// Words that end in a full stop and end no sentence.
const SHORT: [&str; 14] = [
    "e.g.", "i.e.", "etc.", "vs.", "cf.", "no.", "nr.", "ca.", "approx.", "incl.", "mr.", "mrs.",
    "dr.", "st.",
];

/// The byte length of a list mark at the start of `line` with its space (`- `, `* `, `• `,
/// `12. `), or 0.
pub fn list_mark(line: &str) -> usize {
    for m in ["- ", "* ", "• "] {
        if line.starts_with(m) {
            return m.len();
        }
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits) && line[digits..].starts_with(". ") {
        return digits + 2;
    }
    0
}

/// Marks that end a sentence with no space after them.
fn is_wide_end(c: char) -> bool {
    matches!(c, '。' | '！' | '？')
}

/// Marks that may stand after the end of a sentence and belong to it.
fn is_closer(c: char) -> bool {
    matches!(
        c,
        ')' | ']' | '"' | '\'' | '”' | '’' | '“' | '»' | '」' | '』' | '）' | '*' | '_' | '`'
    )
}

/// Where the sentences of `line` are, without the mark of a list.
pub fn sentences(line: &str) -> Vec<Range<usize>> {
    let end = line.trim_end().len();
    let begins = line.len() - line.trim_start().len();
    let mut start = begins + list_mark(&line[begins..]);
    let mut out = Vec::new();
    let mut code = false;
    let mut chars = line[..end].char_indices().peekable();
    while let Some((n, c)) = chars.next() {
        code ^= c == '`';
        if n < start || code || !(matches!(c, '.' | '!' | '?' | '…' | '؟') || is_wide_end(c)) {
            continue;
        }
        while chars
            .next_if(|(_, c)| {
                matches!(c, '.' | '!' | '?' | '؟') || is_wide_end(*c) || is_closer(*c)
            })
            .is_some()
        {}
        let to = chars.peek().map_or(end, |(n, _)| *n);
        let rest = &line[to..end];
        let next = rest.trim_start();
        // The next begins with a space and no small letter.
        let ends = is_wide_end(c)
            || rest.is_empty()
            || (next.len() < rest.len() && !next.starts_with(char::is_lowercase));
        let word = line[start..to].rsplit(char::is_whitespace).next();
        let word = word
            .unwrap_or_default()
            .trim_start_matches(['(', '"', '\'']);
        let short = c == '.' && !rest.is_empty() && SHORT.contains(&word.to_lowercase().as_str());
        if ends && !short {
            out.push(start..to);
            start = end - next.len();
        }
    }
    if start < end {
        out.push(start..end);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_read_by_its_sentences() {
        let of = |t: &str| -> Vec<String> {
            let all = sentences(t).into_iter();
            all.map(|r| t[r].to_owned()).collect()
        };
        assert_eq!(
            of("  1. One. Two!  Is it (three?) Yes"),
            ["One.", "Two!", "Is it (three?)", "Yes"]
        );
        assert_eq!(
            of("Set v1.2.3, e.g. The new one. See a.b?"),
            ["Set v1.2.3, e.g. The new one.", "See a.b?"]
        );
        assert_eq!(
            of("Is \"why?\" fine... or not?"),
            ["Is \"why?\" fine... or not?"]
        );
        assert_eq!(of("Run `a. B?` now."), ["Run `a. B?` now."]);
        assert_eq!(of("Größe? Ärger."), ["Größe?", "Ärger."]);
        assert_eq!(
            of("它在。可以吗？「不。」好！"),
            ["它在。", "可以吗？", "「不。」", "好！"]
        );
        assert!(of("   ").is_empty());
    }
}
