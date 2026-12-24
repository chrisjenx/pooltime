//! What a finished session's last message asks the owner. Any form counts (a question with a
//! sentence after it, "reply yes", "pick one"), and the judge decides whether it needs them. What
//! is quoted, shown as code, answered on the spot or only a courtesy does not.

use super::stall::{has_cue, is_question, starts_with_cue, words, ANSWER_LEADS};

// Cue lists are as in `stall`: lowercase whole words, single spaces. A quoted text or code span
// reads as `qq`, so what it quotes is no question and `reply "build it"` is still a request.

/// A question that starts like this asks for a decision, also when a sentence follows it.
const DECISION_LEADS: &[&str] = &[
    "are",
    "is",
    "should",
    "shall",
    "can",
    "could",
    "would",
    "may",
    "want me",
    "do you",
    "do we",
    "do these",
    "do they look",
    "does this",
    "does that",
    "which",
    "ok",
    "okay",
    "good",
    "fine",
    "ready",
    "happy",
    "sound good",
    "sounds good",
    "look good",
    "looks good",
    "all good",
    "agree",
    "agreed",
    "go ahead",
    "merge",
    "ship",
    "keep",
];
/// Any other question (why, what, how, "the result?") is usually answered by the sentence that
/// follows it, unless it says one of these.
const DECISION_CUES: &[&str] = &[
    "should",
    "shall",
    "do you",
    "would you",
    "can you",
    "could you",
    "you want",
    "you'd like",
    "you prefer",
    "for you",
    "your call",
];
/// The sentence after a question that starts like this says it is settled, or that the session
/// goes to find out.
const SETTLED_LEADS: &[&str] = &[
    "already",
    "not yet",
    "i did",
    "i already",
    "i've already",
    "i went",
    "i chose",
    "i kept",
    "i picked",
    "i decided",
    "let me check",
    "let me look",
    "let me see",
    "let's see",
    "let's find out",
    "i'll check",
    "i'll look",
    "i'll find out",
    "checking",
    "reading",
    "looking",
    "searching",
    "running",
    "trying",
];
/// So does one whose first clause is just this ("Yes, by 40%.").
const SETTLED: &[&str] = &[
    "yes", "no", "it is", "it was", "it does", "it did", "they are", "they do",
];
/// Closing courtesies, as questions.
const COURTESY_QUESTIONS: &[&str] = &[
    "anything else",
    "any questions",
    "any other questions",
    "need anything",
];
/// And as "let me know if ...".
const COURTESIES: &[&str] = &[
    "any questions",
    "any other questions",
    "have questions",
    "if anything",
    "anything else",
    "need anything",
    "want anything",
    "any issues",
    "any problems",
    "any trouble",
    "any concerns",
    "any changes",
    "any tweaks",
    "any adjustments",
    "need help",
    "more help",
    "need more",
];
/// A sentence that says one of these leaves the next step to the owner.
const REQUEST_CUES: &[&str] = &[
    "let me know",
    "and tell me",
    "or tell me",
    "then tell me",
    "and say which",
    "and say whether",
    "and say qq",
    "say the word",
    "need your",
    "needs your",
    "need you to",
    "needs you to",
    "waiting for you",
    "waiting for your",
    "waiting on you",
    "waiting on your",
    "waits for you",
    "waits for your",
    "waits on you",
    "waits on your",
    "awaiting your",
    "ready for you to",
    "over to you",
    "up to you",
    "your call",
    "your turn",
    "until you say",
    "until you approve",
    "until you confirm",
    "until you reply",
    "until you answer",
    "once you say",
    "once you approve",
    "once you confirm",
    "when you say",
    "when you approve",
    "if you approve",
];
/// Unless it says one of these.
const NOT_NEEDED: &[&str] = &[
    "nothing needs",
    "nothing else needs",
    "nothing here needs",
    "nothing is waiting",
    "nothing waits",
    "no need",
    "don't need",
    "doesn't need",
    "do not need",
    "does not need",
    "no longer need",
    "no longer needs",
    "for details",
    "for the details",
];
/// "please" and one of these.
const PLEASE_VERBS: &[&str] = &[
    "reply", "respond", "answer", "choose", "pick", "select", "confirm", "approve", "decide",
    "review", "check", "look", "tell", "say", "test", "try", "verify", "merge", "open", "sign",
    "send", "share", "provide", "give", "run", "read", "take", "have", "let",
];
/// A clause that starts like this asks the owner for a word, in a list item too.
const REPLY_LEADS: &[&str] = &[
    "tell me",
    "send me",
    "give me",
    "reply qq",
    "reply with",
    "reply yes",
    "reply no",
    "reply ok",
    "reply to",
    "reply here",
    "reply if",
    "reply when",
    "respond qq",
    "respond with",
    "answer qq",
    "answer with",
    "answer yes",
    "answer here",
    "say qq",
    "say yes",
    "say no",
    "say ok",
    "say go",
    "say so",
    "say if",
    "say when",
    "say whether",
    "say which",
    "say what",
    "say how",
];
/// A clause that starts like this asks the owner to choose, approve or look. Not in a list item:
/// those tell what the work does or how it was tested ("- Confirm the address before sign-in").
const DECIDE_LEADS: &[&str] = &[
    "choose a",
    "choose one",
    "choose qq",
    "choose the",
    "choose from",
    "choose which",
    "choose between",
    "pick a",
    "pick one",
    "pick qq",
    "pick the",
    "pick from",
    "pick which",
    "pick between",
    "select one",
    "select which",
    "confirm qq",
    "confirm that",
    "confirm the",
    "confirm this",
    "confirm these",
    "confirm it",
    "confirm if",
    "confirm whether",
    "confirm which",
    "confirm and",
    "confirm or",
    "confirm you",
    "approve qq",
    "approve the",
    "approve this",
    "approve these",
    "approve it",
    "approve pr",
    "approve and",
    "approve or",
    "decide on",
    "decide if",
    "decide whether",
    "decide which",
    "decide between",
    "look at",
    "look over",
    "look through",
    "take a look",
    "have a look",
];
/// A clause that is only this is a request too ("Approve, or tell me what to change").
const DECIDE_WORDS: &[&str] = &["approve", "confirm", "choose", "pick", "reply", "decide"];
/// What the clause of a request or question may start with.
const LEAD_INS: &[&str] = &[
    "and",
    "or",
    "so",
    "but",
    "then",
    "just",
    "either",
    "otherwise",
    "also",
    "if so",
    "if not",
    "if yes",
    "if no",
];

/// What the closing part of `text`, a session's last message, asks the owner, in its own words:
/// from the first sentence that asks to the last. `None` when it asks nothing. The closing part is
/// the last paragraph, with the one before it when the last is only a list, a table or links.
/// Code blocks, quoted lines and headings are not read.
pub fn closing_ask(text: &str) -> Option<String> {
    let said = sentences(text);
    let asks = |i: &usize| said[*i].requests() || (said[*i].question && stays_open(&said, *i));
    let first = (0..said.len()).find(asks)?;
    let last = (first..said.len()).rfind(asks)?;
    let raw: Vec<&str> = said[first..=last].iter().map(|s| s.raw).collect();
    Some(raw.join(" "))
}

/// A sentence of the closing part.
struct Sentence<'a> {
    raw: &'a str,
    /// All of it through [`words`], each quoted span as `qq`.
    words: String,
    /// Its clauses the same way, without what leads in to them.
    clauses: Vec<String>,
    question: bool,
    /// It is in a list item.
    item: bool,
}

impl<'a> Sentence<'a> {
    fn new(raw: &'a str, masked: &str, item: bool) -> Sentence<'a> {
        let clause = |c: &str| {
            let c = masked_words(c);
            let mut rest = c.as_str();
            while let Some(after) = LEAD_INS
                .iter()
                .find_map(|l| rest.strip_prefix(l)?.strip_prefix(' '))
            {
                rest = after;
            }
            rest.to_owned()
        };
        Sentence {
            raw,
            words: masked_words(masked),
            clauses: masked
                .split([',', ';', ':', '(', '\u{2013}', '\u{2014}'])
                .map(clause)
                .collect(),
            question: is_question(masked),
            item,
        }
    }

    /// It asks the owner to reply, choose, confirm, approve, look or tell.
    fn requests(&self) -> bool {
        let w = &self.words;
        if has_cue(w, COURTESIES) || has_cue(w, NOT_NEEDED) {
            return false;
        }
        let all: Vec<&str> = w.split(' ').collect();
        has_cue(w, REQUEST_CUES)
            || all
                .windows(2)
                .any(|p| p[0] == "please" && PLEASE_VERBS.contains(&p[1]))
            || self.clauses.iter().any(|c| {
                starts_with_cue(c, REPLY_LEADS)
                    || (!self.item
                        && (starts_with_cue(c, DECIDE_LEADS) || DECIDE_WORDS.contains(&c.as_str())))
            })
    }

    /// It answers the question before it.
    fn settles(&self) -> bool {
        starts_with_cue(&self.words, SETTLED_LEADS)
            || self
                .clauses
                .first()
                .is_some_and(|c| SETTLED.contains(&c.as_str()))
    }
}

/// Whether the question `said[i]` is left to the owner: nothing after it answers it.
fn stays_open(said: &[Sentence], i: usize) -> bool {
    let q = &said[i];
    if has_cue(&q.words, COURTESY_QUESTIONS) || q.words == "questions" {
        return false;
    }
    let later = &said[i + 1..];
    let Some(next) = later.iter().find(|s| !s.question && !s.requests()) else {
        return true;
    };
    let answered = |s: &Sentence| starts_with_cue(&s.words, ANSWER_LEADS);
    if next.settles() || later.iter().any(answered) {
        return false;
    }
    has_cue(&q.words, DECISION_CUES) || q.clauses.iter().any(|c| starts_with_cue(c, DECISION_LEADS))
}

/// The sentences of `text`'s closing part ([`closing_ask`]).
fn sentences(text: &str) -> Vec<Sentence<'_>> {
    let mut blocks: Vec<Vec<&str>> = vec![Vec::new()];
    let mut code = false;
    for line in text.lines().map(str::trim) {
        let fence = line.starts_with("```") || line.starts_with("~~~");
        code ^= fence;
        let rule = line.len() >= 3 && line.chars().all(|c| matches!(c, '-' | '*' | '_'));
        if code || fence || rule || line.is_empty() || line.starts_with(['>', '#']) {
            blocks.push(Vec::new());
        } else if let Some(b) = blocks.last_mut() {
            b.push(line);
        }
    }
    blocks.retain(|b| !b.is_empty());
    let attached = |line: &&str| {
        list_item(line).is_some() || line.starts_with(['|', '[', '!']) || line.starts_with("http")
    };
    let from = blocks
        .iter()
        .rposition(|b| !b.iter().all(attached))
        .unwrap_or(0);
    let mut out = Vec::new();
    for line in blocks.into_iter().skip(from).flatten() {
        let (line, item) = list_item(line).map_or((line, false), |rest| (rest, true));
        let masked = without_quotes(line);
        let mut start = 0;
        for end in sentence_ends(&masked) {
            let raw = line[start..end].trim();
            if !raw.is_empty() {
                out.push(Sentence::new(raw, masked[start..end].trim(), item));
            }
            start = end;
        }
    }
    out
}

/// `line` without its list marker, when it has one.
fn list_item(line: &str) -> Option<&str> {
    let numbered = || {
        let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
        let rest = (rest.len() < line.len()).then_some(rest)?;
        rest.strip_prefix(['.', ')'])
    };
    let rest = line
        .strip_prefix(['-', '*', '+', '\u{2022}'])
        .or_else(numbered)?;
    rest.starts_with(' ').then(|| rest.trim_start())
}

/// `line` with all that is in quotes or backticks as `q`, of the same length in bytes.
fn without_quotes(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        out.push(c);
        rest = &rest[c.len_utf8()..];
        let close = match c {
            '"' | '`' => c,
            '\u{201c}' => '\u{201d}',
            _ => continue,
        };
        if let Some(n) = rest.find(close) {
            out.push_str(&"q".repeat(n));
            out.push(close);
            rest = &rest[n + close.len_utf8()..];
        }
    }
    out
}

/// Where each sentence of `line` ends: after `.`, `!` or `?` and any closing marks, before a
/// space; and at its end.
fn sentence_ends(line: &str) -> Vec<usize> {
    let mut ends = Vec::new();
    for (i, _) in line.match_indices(['.', '!', '?']) {
        let after =
            line[i + 1..].trim_start_matches(['*', '_', ')', ']', '"', '\'', '`', '\u{201d}']);
        if after.starts_with(char::is_whitespace) {
            ends.push(line.len() - after.len());
        }
    }
    ends.push(line.len());
    ends
}

/// [`words`] of a masked text, each quoted span as one `qq`.
fn masked_words(text: &str) -> String {
    let quoted = |w: &str| w.len() > 1 && w.bytes().all(|b| b == b'q');
    words(text)
        .split(' ')
        .map(|w| if quoted(w) { "qq" } else { w })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whatever_its_form_a_closing_ask_is_found() {
        for (last, asked) in [
            (
                "Both screens are built. Are these screens good, so I can merge #12? If not, tell \
                 me what to change.",
                "Are these screens good, so I can merge #12? If not, tell me what to change.",
            ),
            (
                "Drawn.\n\nReply \"build it\" for pictures 1 to 5.",
                "Reply \"build it\" for pictures 1 to 5.",
            ),
            (
                "**Are these screens good?** If not, tell me what to change.",
                "**Are these screens good?** If not, tell me what to change.",
            ),
            ("Is this OK to merge? I'll wait.", "Is this OK to merge?"),
            ("Is it fine like this? No rush.", "Is it fine like this?"),
            ("Can it go out? Yes or no is enough.", "Can it go out?"),
            ("Good to merge? CI is green.", "Good to merge?"),
            (
                "One thing: should old rows stay? They are 2% of the table.",
                "One thing: should old rows stay?",
            ),
            (
                "What should the empty page say? It is blank now.",
                "What should the empty page say?",
            ),
            (
                "All built. What happens to the old rows?",
                "What happens to the old rows?",
            ),
            (
                "Should the button say \"Save\"? It says \"OK\" now.",
                "Should the button say \"Save\"?",
            ),
            (
                "Want me to merge #12? If not, tell me what to change.",
                "Want me to merge #12? If not, tell me what to change.",
            ),
            (
                "Which layout do you want?\n\n1. Cards\n2. A table",
                "Which layout do you want?",
            ),
            (
                "Can this go out?\n\n[Home](/w/home.png)\n[Cart](/w/cart.png)",
                "Can this go out?",
            ),
            (
                "Two questions:\n1. Keep the banner?\n2. Drop the old page?",
                "Keep the banner? Drop the old page?",
            ),
            ("Done. Pick one of the three.", "Pick one of the three."),
            ("Please confirm the address.", "Please confirm the address."),
            (
                "Approve, or tell me what to change.",
                "Approve, or tell me what to change.",
            ),
            (
                "Look at the pictures and say which you like.",
                "Look at the pictures and say which you like.",
            ),
            (
                "Built. Let me know which one you want.",
                "Let me know which one you want.",
            ),
            (
                "Nothing is merged until you approve.",
                "Nothing is merged until you approve.",
            ),
            (
                "It needs your call on the price.",
                "It needs your call on the price.",
            ),
            (
                "Run this, then tell me what it prints:\n\n```sh\nshop --check\n```",
                "Run this, then tell me what it prints:",
            ),
        ] {
            assert_eq!(closing_ask(last).as_deref(), Some(asked), "{last}");
        }
    }

    #[test]
    fn what_is_answered_quoted_or_a_courtesy_asks_nothing() {
        for last in [
            // Answered by what follows.
            "Why was it slow? The cache was cold.",
            "The result? 40% faster.",
            "What changed? Two files.",
            "What changed?\n\n- The cart\n- The header",
            "Is it faster? Yes, by 40%.",
            "Should it retry? It does.",
            "Can the header stay? I kept it.",
            "Should it be cached? Because the page is slow, it is.",
            "Is the old key still used? Let me check.",
            // Quoted, or in code.
            "The dialog now asks \"Are you sure?\"",
            "The dialog asks \"Are you sure? This can't be undone.\" before it deletes.",
            "The dialog now asks \u{201c}Delete it?\u{201d}",
            "The new title is `Ready to go?`",
            "The prompt is now:\n\n```\nShould I go on?\n```",
            "Fixed the prompt.\n\n> Should I go on?",
            // Courtesies.
            "Merged. Let me know if you have any questions.",
            "Merged. Let me know if you need anything else!",
            "Merged. If anything looks off, tell me.",
            "Merged. Please let me know if you run into any issues.",
            "Merged. Any questions?",
            "Merged. Anything else I can help with?",
            // Not asked at the end.
            "Should I keep the banner?\n\nI kept it. Merged and released.",
            "### Does it work?\nAll 40 tests pass.",
            // Told, not asked.
            "Merged. Nothing needs your attention.",
            "Merged. You don't need to do anything.",
            "The logs tell me the cache was cold.",
            "Confirm dialogs now close on escape.",
            "What it does:\n- Confirm the address before sign-in\n- Pick the nearest shop",
            "Look at `docs/shop.md` for details.",
            "The PR is up, ready for your review.",
            "\"",
            "\u{201c}\u{e9}? \u{201d}? `",
            "",
        ] {
            assert_eq!(closing_ask(last), None, "{last}");
        }
    }

    #[test]
    fn cues_are_written_as_they_are_matched() {
        for list in [
            DECISION_LEADS,
            DECISION_CUES,
            SETTLED_LEADS,
            SETTLED,
            COURTESY_QUESTIONS,
            COURTESIES,
            REQUEST_CUES,
            NOT_NEEDED,
            PLEASE_VERBS,
            REPLY_LEADS,
            DECIDE_LEADS,
            DECIDE_WORDS,
            LEAD_INS,
        ] {
            for cue in list {
                assert_eq!(words(cue), *cue);
            }
        }
    }
}
