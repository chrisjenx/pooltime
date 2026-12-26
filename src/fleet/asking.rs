//! What a text says and what it asks: the sentences of a line, and the one that asks in a long question.

use std::ops::Range;

/// A question longer than this, or on several lines, is read as what leads up to it, the sentence that
/// asks and what follows it.
const LONG: usize = 160;

/// Words that end in a full stop and end no sentence.
const SHORT: [&str; 14] = [
    "e.g.", "i.e.", "etc.", "vs.", "cf.", "no.", "nr.", "ca.", "approx.", "incl.", "mr.", "mrs.",
    "dr.", "st.",
];

/// A question, in the words it is asked in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Asking {
    pub before: String,
    /// The sentence that asks, or all of it.
    pub ask: String,
    pub after: String,
}

/// `question` with its last sentence that asks apart: none in quotes or code, and one of a list only
/// where no other asks. It stays whole where it is short, where none asks, and where two sentences or
/// more follow the last that does: those may ask, too.
pub fn asking(question: &str) -> Asking {
    let all = question.trim();
    let whole = || Asking {
        ask: all.to_owned(),
        ..Asking::default()
    };
    if all.chars().count() <= LONG && !all.contains('\n') {
        return whole();
    }
    let said: Vec<(Range<usize>, bool, bool)> = units(all)
        .into_iter()
        .flat_map(|(at, kind)| {
            let text = &all[at.clone()];
            let of = sentences(text).into_iter().map(move |r| {
                let asks = kind != Kind::Quote && asks(text, &r);
                let r = at.start + r.start..at.start + r.end;
                (r, asks, kind == Kind::List)
            });
            of.collect::<Vec<_>>()
        })
        .collect();
    let last = |listed: bool| said.iter().rposition(|(_, a, l)| *a && *l == listed);
    let Some(n) = last(false).or_else(|| last(true)) else {
        return whole();
    };
    if said.len() - n > 2 {
        return whole();
    }
    let r = said[n].0.clone();
    let before = all[..r.start].trim_end();
    // Of its list's item nothing is left but the mark.
    let line = before.rfind('\n').map_or(0, |n| n + 1);
    let mark = before[line..].trim_start();
    let bare = !mark.is_empty() && list_mark(&format!("{mark} ")) > mark.len();
    Asking {
        before: if bare { &before[..line] } else { before }
            .trim_end()
            .to_owned(),
        ask: all[r.clone()].to_owned(),
        after: all[r.end..].trim_start_matches(['\n', ' ']).to_owned(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Prose,
    List,
    Quote,
}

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

/// The paragraphs and the items of `text`: a sentence may go over several lines of one. Code is none.
fn units(text: &str) -> Vec<(Range<usize>, Kind)> {
    let mut out: Vec<(Range<usize>, Kind)> = Vec::new();
    let (mut from, mut code, mut open) = (0, false, false);
    for line in text.split_inclusive('\n') {
        let at = from..from + line.len();
        from = at.end;
        let body = line.trim_start();
        if body.starts_with("```") {
            code = !code;
            open = false;
            continue;
        }
        if code || body.trim().is_empty() {
            open = false;
            continue;
        }
        let kind = match body {
            b if b.starts_with('>') => Kind::Quote,
            b if list_mark(b) > 0 => Kind::List,
            _ => Kind::Prose,
        };
        let alone = body.starts_with(['#', '|']);
        // The next line of the same item, or of the same paragraph.
        let goes_on = |k: Kind| match k {
            Kind::Prose => true,
            _ => line.starts_with([' ', '\t']),
        };
        match out.last_mut() {
            Some((r, k)) if open && !alone && kind == Kind::Prose && goes_on(*k) => r.end = at.end,
            _ => out.push((at, kind)),
        }
        open = !alone;
    }
    out
}

/// Whether the sentence `r` of `text` asks: it ends in a question mark that is its own, and not that of
/// something quoted or of code.
fn asks(text: &str, r: &Range<usize>) -> bool {
    let body = text[r.clone()].trim_end_matches(is_closer);
    if !body.ends_with(is_question) {
        return false;
    }
    let mut open: Vec<char> = Vec::new();
    let mut before = ' ';
    let mut chars = text[..r.start + body.len()].chars().peekable();
    while let Some(c) = chars.next() {
        let next = chars.peek().is_some_and(|n| n.is_alphanumeric());
        let starts = !before.is_alphanumeric();
        // One in a word is no quote.
        let ends = open.last() == Some(&c) && (c != '\'' || !next);
        match c {
            _ if ends => drop(open.pop()),
            '"' | '`' => open.push(c),
            '\'' if starts => open.push(c),
            '„' => open.push('“'),
            '“' => open.push('”'),
            '‘' => open.push('’'),
            '«' => open.push('»'),
            '「' => open.push('」'),
            '『' => open.push('』'),
            _ => {}
        }
        before = c;
    }
    open.is_empty()
}

fn is_question(c: char) -> bool {
    matches!(c, '?' | '？' | '؟')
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

    #[test]
    fn a_long_question_is_cut_at_what_asks() {
        let more = "It is a long story. ".repeat(12);
        let more = more.trim_end();
        let of = |t: &str| {
            let a = asking(t);
            (a.before, a.ask, a.after)
        };
        let split = |before: &str, ask: &str, after: &str| {
            (before.to_owned(), ask.to_owned(), after.to_owned())
        };
        for ask in ["**Go on?**", "Do I\ngo on?", "可以删除吗？", "هل أحذفه؟"] {
            assert_eq!(
                of(&format!("{more}\n{ask} Tell me.")),
                split(more, ask, "Tell me.")
            );
        }
        // What follows it stays as it is.
        let code = "```\nrm -rf  build\n```";
        assert_eq!(
            of(&format!("{more} Shall I run this?\n{code}")),
            split(more, "Shall I run this?", code)
        );
        // Neither what is quoted nor code asks, and one of a list only where no other does.
        let quoted = "They wrote: \"Can I get my money back today?\"";
        assert_eq!(
            of(&format!("{more} Should I refund the customer? {quoted}")),
            split(more, "Should I refund the customer?", quoted)
        );
        assert_eq!(of("Why?\n- One\n"), split("", "Why?", "- One"));
        assert_eq!(
            of("Why?\n```\nwhat?\n```"),
            split("", "Why?", "```\nwhat?\n```")
        );
        assert_eq!(
            of("Two things:\n1. The list\n2. Go on?"),
            split("Two things:\n1. The list", "Go on?", "")
        );
        // Else all of it asks.
        let whole = |t: &str| assert_eq!(of(t), split("", t.trim(), ""));
        whole("One. Two?");
        whole(more);
        whole("Why?\n- One\n- Which?");
        whole(&format!(
            "{more} Is it live? It is. Tell me whether it may go."
        ));
        whole(&format!("{more} {quoted}"));
        whole(&format!("{more} He said 'I don't know. Can I?'"));
        whole(&format!("{more}\n> Can I have it?"));
        whole(&format!("{more} Tell me whether I may delete it now."));
    }
}
