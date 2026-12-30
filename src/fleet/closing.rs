//! What a finished session's last message asks the owner. Any form counts (a question with a
//! sentence after it, "reply yes", "pick one"), and its reader decides whether it needs them. What
//! is quoted, shown as code, answered on the spot or only a courtesy does not.

use std::ops::Range;

use super::stall::{has_cue, is_question, starts_with_cue, words, ANSWER_LEADS};

// Cue lists are as in `stall`: lowercase whole words, single spaces. A quoted text or code span
// reads as `qq`, so what it quotes is no question and `reply "build it"` is still a request.

/// A question that starts like this asks for a decision, also when a sentence follows it.
const DECISION_LEADS: &[&str] = &[
    "should",
    "shall",
    "would",
    "may",
    "want me",
    "do you",
    "do we",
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
/// One that starts like this does when it also says one of [`VERDICTS`]: "is the build green?" is
/// as often answered by the next sentence.
const CHECK_LEADS: &[&str] = &["are", "is", "can", "could", "do", "does"];
const VERDICTS: &[&str] = &[
    "ok",
    "okay",
    "good",
    "fine",
    "right",
    "happy",
    "enough",
    "acceptable",
    "alright",
    "better",
    "look",
    "sound",
    "go",
    "merge",
    "ship",
    "stay",
    "keep",
    "drop",
    "want",
    "prefer",
    "instead",
    "like this",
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
    "done",
    "went with",
    "going with",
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
    "how it goes",
    "how it went",
    "how that goes",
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
    "ready for you to review",
    "ready for you to check",
    "ready for you to look",
    "ready for you to try",
    "ready for you to test",
    "ready for you to approve",
    "ready for you to merge",
    "ready for you to decide",
    "ready for you to pick",
    "over to you",
    "up to you",
    "your call",
    "need a decision",
    "need an answer",
    "needs a decision",
    "needs an answer",
    "decision from you",
    "answer from you",
    "input from you",
    "blocked on you",
    "can't continue without",
    "cannot continue without",
    "can't go on without",
    "can't proceed without",
    "cannot proceed without",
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
/// A sentence about one of these tells what the work does ("The app now waits for your answer
/// before closing."), not what the session needs.
const THINGS: &[&str] = &[
    "app", "page", "form", "dialog", "screen", "view", "button", "field", "prompt", "wizard",
    "script", "command", "tool", "cart", "modal", "popup", "banner", "menu", "server", "api",
    "endpoint", "test", "function", "bot", "game", "timer", "site",
];
/// A sentence that starts with "your" ("Your approval ...") and says one of these.
const YOURS_NEEDED: &[&str] = &["is needed", "are needed", "is required"];
/// A sentence that only starts like a request says one of these when it tells what is there
/// ("Reply with images works now.").
const TOLD: &[&str] = &[
    "works now",
    "work now",
    "now works",
    "now work",
    "works again",
    "is live",
    "are live",
    "is fixed",
    "are fixed",
    "is in place",
    "was added",
    "were added",
];
/// A clause that starts with "please" and none of these after it is a request.
const PLEASE_NOT: &[&str] = &[
    "note", "see", "find", "be", "don't", "ignore", "enjoy", "wait", "hold", "bear", "stand",
];
/// "please" and one of these, anywhere.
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
const DECIDE_WORDS: &[&str] = &[
    "approve",
    "confirm",
    "choose",
    "pick",
    "reply",
    "decide",
    "your turn",
    "it's your turn",
];
/// A sentence that ends like this only says again that an earlier question waits.
const REMINDERS: &[&str] = &[
    "waiting for you",
    "waiting on you",
    "waiting for your answer",
    "waiting on your answer",
    "waiting for your reply",
    "waiting on your reply",
    "waiting for your response",
    "waiting for your decision",
    "waiting on your decision",
    "waiting for your call",
    "waiting for your input",
    "waiting on your input",
    "waiting for your go ahead",
    "waiting on your go ahead",
    "waiting for the go ahead",
    "waiting for your approval",
    "waiting for your ok",
    "waiting for your confirmation",
    "waiting for your word",
    "awaiting your go ahead",
    "awaiting your approval",
    "need your go ahead",
    "need your approval",
    "awaiting your answer",
    "awaiting your reply",
    "awaiting your decision",
    "awaiting your input",
    "need your answer",
    "need your decision",
    "need your reply",
    "need your input",
];
/// The most a paragraph after the one that asks may have, in bytes, and how many there may be: a
/// line on a pull request, a footer.
const ASIDE_BYTES: usize = 160;
const ASIDES: usize = 2;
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
/// the last paragraph, with the one before it when the last is only a list, a table or links, or
/// is short and asks nothing itself. Code blocks, quoted lines and headings are not read.
pub fn closing_ask(text: &str) -> Option<String> {
    closing_raws(text).map(|raw| raw.join(" "))
}

/// Where [`closing_ask`] stands in `text`.
pub(super) fn closing_span(text: &str) -> Option<Range<usize>> {
    let raws = closing_raws(text)?;
    Some(span_in(text, raws.first()?).start..span_in(text, raws.last()?).end)
}

/// Where `part`, a slice of `text`, is in it.
pub(super) fn span_in(text: &str, part: &str) -> Range<usize> {
    let from = (part.as_ptr() as usize).saturating_sub(text.as_ptr() as usize);
    from..from + part.len()
}

fn closing_raws(text: &str) -> Option<Vec<&str>> {
    let blocks = blocks(text);
    if blocks.is_empty() {
        return None;
    }
    let attached = |line: &&str| {
        list_item(line).is_some() || line.starts_with(['|', '[', '!']) || line.starts_with("http")
    };
    let mut from = blocks
        .iter()
        .rposition(|b| !b.iter().all(attached))
        .unwrap_or(0);
    for _ in 0..=ASIDES {
        let said = sentences(blocks.get(from..)?);
        let asks = asking(&said);
        if let (Some(first), Some(last)) = (asks.first(), asks.last()) {
            return Some(said[*first..=*last].iter().map(|s| s.raw).collect());
        }
        let size: usize = blocks[from].iter().map(|l| l.len()).sum();
        if from == 0 || size > ASIDE_BYTES {
            return None;
        }
        from -= 1;
    }
    None
}

/// Whether what `message` asks ([`closing_ask`]) only says again that an earlier question waits
/// ("Still waiting for your answer."). With other news in it, it must say "still": a go-ahead
/// "PR #13 is up" waits for is that one's.
pub fn is_reminder(message: &str) -> bool {
    let Some(asks) = closing_ask(message) else {
        return false;
    };
    let w = words(&asks);
    let still = has_cue(&w, &["still"]);
    let bare = [" on this", " on that", " here", " above", " still"]
        .iter()
        .fold(w.as_str(), |w, end| w.strip_suffix(end).unwrap_or(w));
    !is_asked(&asks)
        && (still || words(message) == w)
        && REMINDERS.iter().any(|r| {
            bare.strip_suffix(r)
                .is_some_and(|b| b.is_empty() || b.ends_with(' '))
        })
}

/// Which of `said` ask the owner something. One pass from the end, however many there are.
fn asking(said: &[Sentence]) -> Vec<usize> {
    let mut asks = Vec::new();
    // The next sentence that only tells, and whether any after it answers.
    let mut told: Option<&Sentence> = None;
    let mut answered = false;
    for (i, s) in said.iter().enumerate().rev() {
        let requests = s.requests();
        if requests || (s.question && !answered && s.stays_open(told)) {
            asks.push(i);
        }
        answered |= starts_with_cue(&s.words, ANSWER_LEADS);
        if !requests && !s.question {
            told = Some(s);
        }
    }
    asks.reverse();
    asks
}

/// Ends in a question mark, of either width.
fn is_asked(text: &str) -> bool {
    is_question(text) || text.trim_end_matches(['"', ')', '*', '_']).ends_with('？')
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
            question: is_asked(masked),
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
        let please = |c: &String| {
            c.strip_prefix("please ")
                .is_some_and(|r| !starts_with_cue(r, PLEASE_NOT))
        };
        let thing = |w: &&str| THINGS.contains(w);
        let told = matches!(
            all.first(),
            Some(&("the" | "a" | "an" | "this" | "each" | "every"))
        ) && all.iter().skip(1).take(2).any(thing);
        (!told && has_cue(w, REQUEST_CUES))
            || (w.starts_with("your ") && has_cue(w, YOURS_NEEDED))
            || self.clauses.iter().any(please)
            || all
                .windows(2)
                .any(|p| p[0] == "please" && PLEASE_VERBS.contains(&p[1]))
            || (!has_cue(w, TOLD)
                && self.clauses.iter().any(|c| {
                    starts_with_cue(c, REPLY_LEADS)
                        || (!self.item
                            && (starts_with_cue(c, DECIDE_LEADS)
                                || DECIDE_WORDS.contains(&c.as_str())))
                }))
    }

    /// The question is left to the owner by `next`, the first sentence after it that only tells.
    fn stays_open(&self, next: Option<&Sentence>) -> bool {
        if has_cue(&self.words, COURTESY_QUESTIONS) || self.words == "questions" {
            return false;
        }
        let Some(next) = next else { return true };
        !next.settles(self)
            && (has_cue(&self.words, DECISION_CUES)
                || self.clauses.iter().any(|c| {
                    starts_with_cue(c, DECISION_LEADS)
                        || (starts_with_cue(c, CHECK_LEADS) && has_cue(c, VERDICTS))
                }))
    }

    /// It answers the question `asked` before it: also by saying that what was asked is done
    /// ("Want me to add tests? Added them.").
    fn settles(&self, asked: &Sentence) -> bool {
        let did = self.words.split(' ').next().unwrap_or_default();
        let stem = did.strip_suffix("ed").filter(|s| s.len() > 1);
        let done = stem.is_some_and(|s| {
            let mut ends = s.chars().rev();
            let twice = ends.next() == ends.next();
            asked.words.split(' ').any(|w| {
                w == s || w.strip_suffix('e') == Some(s) || (twice && w == &s[..s.len() - 1])
            })
        });
        done || starts_with_cue(&self.words, SETTLED_LEADS)
            || self
                .clauses
                .first()
                .is_some_and(|c| SETTLED.contains(&c.as_str()))
    }
}

/// The paragraphs of `text`, by line: code blocks, quoted lines, headings and rules end one and
/// are left out.
fn blocks(text: &str) -> Vec<Vec<&str>> {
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
    blocks
}

fn sentences<'a>(blocks: &[Vec<&'a str>]) -> Vec<Sentence<'a>> {
    let mut out = Vec::new();
    for line in blocks.iter().flatten().copied() {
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
    // No closing mark is left: not looked for again.
    let mut open = false;
    while let Some(c) = rest.chars().next() {
        out.push(c);
        rest = &rest[c.len_utf8()..];
        let close = match c {
            '"' | '`' => c,
            '\u{201c}' if !open => '\u{201d}',
            _ => continue,
        };
        if let Some(n) = rest.find(close) {
            out.push_str(&"q".repeat(n));
            out.push(close);
            rest = &rest[n + close.len_utf8()..];
        } else {
            open |= c == '\u{201c}';
        }
    }
    out
}

/// Where each sentence of `line` ends: after `.`, `!` or `?` and any closing marks, before a
/// space (the full-width marks need none); and at its end.
fn sentence_ends(line: &str) -> Vec<usize> {
    let mut ends = Vec::new();
    for (i, _) in line.match_indices(['.', '!', '?']) {
        let after =
            line[i + 1..].trim_start_matches(['*', '_', ')', ']', '"', '\'', '`', '\u{201d}']);
        if after.starts_with(char::is_whitespace) {
            ends.push(line.len() - after.len());
        }
    }
    let wide = line.match_indices(['？', '。', '！']);
    ends.extend(wide.map(|(i, m)| i + m.len()));
    ends.push(line.len());
    ends.sort_unstable();
    ends.dedup();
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
                "Can this go out?\n\nPR: https://example.com/pull/12",
                "Can this go out?",
            ),
            (
                "Should the banner stay?\n\nNo changes were made yet.",
                "Should the banner stay?",
            ),
            (
                "Which one do you want?\n\n---\n_Drawn in 3 minutes._",
                "Which one do you want?",
            ),
            (
                "I need a decision from you on the price.",
                "I need a decision from you on the price.",
            ),
            (
                "Your approval is needed before I merge.",
                "Your approval is needed before I merge.",
            ),
            (
                "Blocked: I can't continue without the staging URL.",
                "Blocked: I can't continue without the staging URL.",
            ),
            (
                "Please add the key to Bitwarden.",
                "Please add the key to Bitwarden.",
            ),
            ("Can this go out?\n\nUpdated the PR.", "Can this go out?"),
            (
                "This waits for your go-ahead.",
                "This waits for your go-ahead.",
            ),
            ("完成了。可以合并吗？", "可以合并吗？"),
            (
                "Listo. \u{bf}Quieres que lo publique?",
                "\u{bf}Quieres que lo publique?",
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
            "Is the build green? All 40 checks passed.",
            "Is it done? The last test passed.",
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
            "Reply with images works now.",
            "Pick a plan: page is live.",
            "Your turn timer now shows 30 s.",
            "The change is live, ready for you to use.",
            "Please note the new address.",
            "The app now waits for your answer before closing.",
            "The form needs an answer in every field.",
            "Please wait while I run the tests.",
            "Merged. Let me know how it goes.",
            "Want me to add tests?\n\nAdded them. All pass.",
            "Should I drop the old table? Dropped it.",
            "Shall I rename the page? Renamed it to Cart.",
            "\"",
            "\u{201c}\u{e9}? \u{201d}? `",
            "",
        ] {
            assert_eq!(closing_ask(last), None, "{last}");
        }
    }

    #[test]
    fn only_a_bare_reminder_is_one() {
        for (text, is) in [
            ("Still waiting for your go-ahead.", true),
            ("Checked: fine. Still waiting for your answer.", true),
            ("PR #13 is up. Waiting for your go-ahead.", false),
            ("Still waiting for your answer.", true),
            ("I still need your decision on this.", true),
            ("Waiting on you.", true),
            ("Waiting for your OK to merge #12.", false),
            ("Do you want the blue one?", false),
            ("I need your decision on the price.", false),
        ] {
            assert_eq!(is_reminder(text), is, "{text}");
        }
    }

    #[test]
    fn a_long_message_is_read_in_no_time() {
        for text in [
            format!("{}b.", "a? ".repeat(20_000)),
            "\u{201c}".repeat(20_000),
            "a, ".repeat(20_000),
        ] {
            // The time it works, not what passes while the machine is at something else.
            let start = crate::test_support::worked();
            closing_ask(&text);
            let took = crate::test_support::worked() - start;
            assert!(took.as_secs() < 5, "{took:?}");
        }
    }

    #[test]
    fn cues_are_written_as_they_are_matched() {
        for list in [
            DECISION_LEADS,
            CHECK_LEADS,
            VERDICTS,
            YOURS_NEEDED,
            TOLD,
            PLEASE_NOT,
            THINGS,
            REMINDERS,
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
