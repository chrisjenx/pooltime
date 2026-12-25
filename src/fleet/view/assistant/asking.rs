//! What a text says and what it asks: the sentences of a line, and the one that asks in a long question.

use std::ops::Range;

/// A question longer than this, or on several lines, is read as what leads up to it and the sentence that
/// asks.
const LONG: usize = 160;

/// Words that end in a full stop and end no sentence.
const SHORT: [&str; 14] = [
    "e.g.", "i.e.", "etc.", "vs.", "cf.", "no.", "nr.", "ca.", "approx.", "incl.", "mr.", "mrs.",
    "dr.", "st.",
];

/// A question, in the words it is asked in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Asking {
    pub before: String,
    /// The sentence that asks, or all of it.
    pub ask: String,
    pub after: String,
}

/// `question` with its last sentence that asks apart. A short one stays whole, and one that asks nothing.
pub(super) fn asking(question: &str) -> Asking {
    let all = question.trim();
    let whole = || Asking {
        ask: all.to_owned(),
        ..Asking::default()
    };
    if all.chars().count() <= LONG && !all.contains('\n') {
        return whole();
    }
    let mut at = None;
    let (mut from, mut code) = (0, false);
    for line in all.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            code = !code;
        } else if !code {
            let asks =
                |r: &Range<usize>| line[r.clone()].trim_end_matches(is_closer).ends_with('?');
            let last = sentences(line).into_iter().rfind(asks);
            at = last.map(|r| from + r.start..from + r.end).or(at);
        }
        from += line.len();
    }
    let Some(r) = at else {
        return whole();
    };
    Asking {
        before: all[..r.start].trim_end().to_owned(),
        ask: all[r.clone()].to_owned(),
        after: all[r.end..].trim_start().to_owned(),
    }
}

/// Marks that may stand after the end of a sentence and belong to it.
fn is_closer(c: char) -> bool {
    matches!(c, ')' | ']' | '"' | '\'' | '”' | '’' | '*' | '_' | '`')
}

/// Where the sentences of `line` are, without the mark of a list.
pub(super) fn sentences(line: &str) -> Vec<Range<usize>> {
    let end = line.trim_end().len();
    let begins = line.len() - line.trim_start().len();
    let mut start = begins + super::list_mark(&line[begins..]);
    let mut out = Vec::new();
    let mut code = false;
    let mut chars = line[..end].char_indices().peekable();
    while let Some((n, c)) = chars.next() {
        code ^= c == '`';
        if n < start || code || !matches!(c, '.' | '!' | '?' | '…') {
            continue;
        }
        while chars
            .next_if(|(_, c)| matches!(c, '.' | '!' | '?') || is_closer(*c))
            .is_some()
        {}
        let to = chars.peek().map_or(end, |(n, _)| *n);
        let rest = &line[to..end];
        let next = rest.trim_start();
        // The next begins with a space and no small letter.
        let ends =
            rest.is_empty() || (next.len() < rest.len() && !next.starts_with(char::is_lowercase));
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
        assert!(of("   ").is_empty());
    }

    #[test]
    fn a_long_question_is_cut_at_what_asks() {
        let more = "It is a long story. ".repeat(12);
        let a = asking(&format!("{more}**Go on?** Tell me."));
        assert_eq!(
            (a.ask.as_str(), a.after.as_str()),
            ("**Go on?**", "Tell me.")
        );
        assert_eq!(a.before, more.trim_end());
        assert_eq!(asking("Why?\n- One\n- Which?").ask, "Which?");
        assert_eq!(asking("Why?\n```\nwhat?\n```").ask, "Why?");
        assert_eq!(asking("One. Two?").ask, "One. Two?");
        assert_eq!(asking(&more).ask, more.trim());
    }
}
