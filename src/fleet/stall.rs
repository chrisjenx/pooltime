//! What a session asks its owner, read from its words: the questions in its text, whether a dialog
//! asks the same, and what it `needs`. Pure functions, all conservative: a question listed twice is
//! better than one that is lost, and a permission prompt is never taken for a question.

use std::ops::Range;

use pooltime_plugin::{OpenQuestion, Peek};

use super::closing::{closing_ask, closing_span, is_reminder, span_in};
pub use crate::fleet::dialog::is_line as is_dialog;
use crate::fleet::proto::StallKind;

// Cue lists are stored already normalised (see `words`): lowercase, single spaces between whole
// words, and a `:` written as its own word (`remaining :`). A test checks that each one is.

/// `needs` containing one of these is a tool permission prompt.
const PERMISSION_CUES: &[&str] = &[
    "permission",
    "approve",
    "approval",
    "wants to run",
    "wants to use",
];
/// `needs` starting with one of these is a tool permission prompt.
const PERMISSION_LEADS: &[&str] = &["allow"];

/// What a session `needs` may be about a sign-in, a limit or billing with one of these: wide on
/// purpose.
const ACCESS_CUES: &[&str] = &[
    "login",
    "log in",
    "log back in",
    "logged in",
    "logged out",
    "sign in",
    "sign back in",
    "signed in",
    "signed out",
    "signin",
    "auth",
    "authenticate",
    "authentication",
    "authenticated",
    "reauthenticate",
    "oauth",
    "unauthorized",
    "api key",
    "limit",
    "limits",
    "quota",
    "credit",
    "credits",
    "billing",
    "spend",
];
/// What Claude Code itself says when it stops at one of those (the texts of 2.1.358: "Login expired
/// · Please run /login", "You've hit your session limit", "Credit balance is too low").
const SHUT_OUT: &[&str] = &[
    "please run login",
    "run login to",
    "not logged in",
    "login expired",
    "sign in again",
    "session has expired",
    "session expired",
    "oauth token expired",
    "oauth token revoked",
    "invalid api key",
    "authentication failed",
    "credit balance",
    "limit reached",
    "hit your limit",
    "usage limit",
    "session limit",
    "weekly limit",
    "monthly limit",
    "spend limit",
    "fast limit",
    "out of extra usage",
    "out of usage credits",
];

/// A question is addressed to the reader when it has one of these.
const READER_CUES: &[&str] = &[
    "you",
    "your",
    "you're",
    "should i",
    "do you want",
    "can you",
];
/// A question that says one of these asks the reader outright, even when the session carries on.
const DIRECT_ASKS: &[&str] = &["for you", "can you", "do you want", "should i", "your call"];
/// A sentence after a question that starts like this answers it.
pub(super) const ANSWER_LEADS: &[&str] = &[
    "because",
    "since",
    "that's because",
    "it's because",
    "it is because",
    "this is because",
    "the answer",
    "answer :",
    "turns out",
];
/// A sentence right after a question that starts like this is the session going to find out
/// for itself, so the question was to itself.
const SELF_DIRECTED_LEADS: &[&str] = &[
    "let me",
    "let's",
    "i'll",
    "i will",
    "i'm going to",
    "checking",
    "reading",
    "looking",
    "searching",
    "running",
    "trying",
];

/// The question sentences in the session's own text that are addressed to the owner. A question
/// is dropped when it has no cue for the reader, when a later sentence in its paragraph answers
/// it, or when the very next sentence is the session going to look for itself (unless the
/// question asks the reader outright).
pub fn owner_questions(said: &[String]) -> Vec<String> {
    let all = said.iter().flat_map(|text| owner_asks(text));
    all.map(str::to_owned).collect()
}

/// [`owner_questions`] of one message, as slices of it.
fn owner_asks(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    {
        for paragraph in paragraphs(text) {
            for (i, sentence) in paragraph.iter().enumerate() {
                if !is_question(sentence) {
                    continue;
                }
                let question = words(sentence);
                if !has_cue(&question, READER_CUES) {
                    continue;
                }
                let later = &paragraph[i + 1..];
                if later
                    .iter()
                    .any(|s| starts_with_cue(&words(s), ANSWER_LEADS))
                {
                    continue;
                }
                let self_directed = later
                    .first()
                    .is_some_and(|s| starts_with_cue(&words(s), SELF_DIRECTED_LEADS));
                if self_directed && !has_cue(&question, DIRECT_ASKS) {
                    continue;
                }
                found.push(*sentence);
            }
        }
    }
    found
}

/// The questions a session put to the owner and went on from: those of its newest message that
/// asks one, however long ago that was, until the owner writes. (An older agent sends only the
/// latest messages.)
pub fn buried_questions(peek: &Peek) -> Vec<String> {
    let asked = buried(peek).map(|a| a.text.to_owned());
    asked.map_or(Vec::new(), |m| owner_questions(&[m]))
}

/// A message in which the session asks the owner something, and when it was written.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Asked<'a> {
    pub text: &'a str,
    pub at: Option<u64>,
}

/// The message a stall of `kind` is about and when it was written: for a question it went on from
/// the one that asks it, else the session's last (what it wrote before an open dialog, too).
pub fn asking_message(peek: &Peek, kind: StallKind) -> Option<(&str, Option<u64>)> {
    match kind {
        StallKind::BuriedAsk => buried(peek).map(|a| (a.text, a.at)),
        _ => Some((unanswered(peek).last()?.as_str(), peek.said_at)),
    }
}

/// The question in one message: the last one put to the owner, else what it closes on.
pub fn question_of(message: &str) -> Option<String> {
    let asked = owner_asks(message).pop().map(str::to_owned);
    asked.or_else(|| closing_ask(message))
}

/// Whether what was written `at` came before the owner's answer to a dialog that asked it.
fn is_answered(peek: &Peek, at: Option<u64>) -> bool {
    matches!((at, peek.answered_at), (Some(at), Some(answer)) if at <= answer)
}

/// Whether the message written `at` is one whose question a dialog put right after it
/// ([`reads_as`]).
fn is_dialogs(peek: &Peek, at: Option<u64>) -> bool {
    at.is_some_and(|at| peek.asked_in_dialog.contains(&at))
}

/// What the session said since the owner answered what it had asked by then, in a dialog.
fn unanswered(peek: &Peek) -> &[String] {
    let last = (peek.said_ats.iter()).rposition(|at| is_answered(peek, *at));
    let from = last.map_or(0, |i| i + 1).min(peek.said.len());
    &peek.said[from..]
}

fn asks(message: &str) -> bool {
    question_of(message).is_some() && !is_reminder(message)
}

/// The messages since the owner last wrote that ask them something, oldest first, but for those
/// that only say again that an earlier one waits.
pub fn questions(peek: &Peek) -> Vec<Asked<'_>> {
    let timed = timed(peek);
    let from = peek.said.len() - unanswered(peek).len();
    let of = |i: usize| {
        let text = peek.said[i].as_str();
        let known = if timed { peek.said_ats[i] } else { None };
        let kept = peek.asks.as_ref().filter(|m| m.text == text);
        let last = (i + 1 == peek.said.len()).then_some(peek.said_at).flatten();
        Asked {
            text,
            at: known.or(last).or(kept.and_then(|m| m.at)),
        }
    };
    let said = (from..peek.said.len())
        .filter(|&i| asks(&peek.said[i]) && !(timed && is_dialogs(peek, peek.said_ats[i])))
        .map(of);
    // From before all that is read of it.
    let before =
        (peek.asks.as_ref()).filter(|m| !peek.said.contains(&m.text) && !is_answered(peek, m.at));
    let before = before.filter(|m| !is_dialogs(peek, m.at));
    let before = before.map(|m| Asked {
        text: &m.text,
        at: m.at,
    });
    let all: Vec<Asked> = before.into_iter().chain(said).collect();
    if !all.is_empty() {
        return all;
    }
    // A reminder of nothing that is known stands for what it speaks of, however often it is said.
    let waits = unanswered(peek).iter().rposition(|m| is_reminder(m));
    waits.map(|i| of(from + i)).into_iter().collect()
}

/// Whether the session's agent says when each message was written.
pub fn timed(peek: &Peek) -> bool {
    peek.said_ats.len() == peek.said.len() && !peek.said.is_empty()
}

/// The newest message whose question is one that waits while the session works on.
fn buried(peek: &Peek) -> Option<Asked<'_>> {
    let asks = |a: &Asked| !owner_asks(a.text).is_empty();
    questions(peek).into_iter().rfind(asks)
}

/// Which of the messages `said` ask the owner something, and whether a dialog with these questions
/// asks all of that.
pub fn asked_of_dialog(
    said: &[String],
    dialog: &[pooltime_plugin::Question],
) -> Vec<(usize, bool)> {
    let asking = said.iter().enumerate().filter(|(_, m)| asks(m));
    asking.map(|(i, m)| (i, asked_by(m, dialog))).collect()
}

/// Words that say nothing of what is asked.
const PLAIN: &[&str] = &[
    "a", "an", "and", "are", "be", "can", "could", "do", "does", "for", "go", "how", "i", "i'm",
    "in", "is", "it", "me", "my", "of", "ok", "on", "one", "or", "pick", "choose", "prefer",
    "should", "shall", "so", "that", "the", "them", "these", "this", "to", "use", "want", "we",
    "what", "which", "who", "with", "would", "you", "your", "like", "please",
];

/// Whether a dialog with these questions asks all that `message` does.
pub fn asked_by(message: &str, dialog: &[pooltime_plugin::Question]) -> bool {
    let there =
        |(q, _): &(String, Range<usize>)| dialog.iter().any(|d| same_question(q, &d.question));
    let asks = all_asks(message);
    !asks.is_empty() && asks.iter().all(there)
}

/// Whether all that a message asks which led straight into a dialog reads as that dialog's own
/// question: each is the same question ([`same_question`]), or a [`bare_choice`] or a
/// [`bare_request`] that the message says nothing else around, or that comes right after a sentence
/// with a telling word of the dialog's question, or asks to pick what the dialog is about
/// ([`asks_to_pick`]). In doubt it does not: a question listed twice is better than one that is lost.
pub fn reads_as(message: &str, dialog: &[pooltime_plugin::Question]) -> bool {
    let there: Vec<String> = dialog.iter().flat_map(|d| telling(&d.question)).collect();
    let about = |at: &Range<usize>| {
        let (before, after) = (&message[..at.start], &message[at.end..]);
        if telling(before).is_empty() && telling(after).is_empty() {
            return true;
        }
        let leads = paragraphs(before).into_iter().flatten().next_back();
        leads.is_some_and(|l| telling(l).iter().any(|w| there.contains(w)))
    };
    let own = |(q, at): &(String, Range<usize>)| {
        dialog.iter().any(|d| same_question(q, &d.question))
            || ((bare_choice(q) || bare_request(q)) && about(at))
            || asks_to_pick(q).is_some_and(|what| what.iter().all(|w| there.contains(w)))
    };
    let asks = all_asks(message);
    !asks.is_empty() && asks.iter().all(own)
}

/// What a question for a choice begins with.
const CHOOSES: &[&str] = &["which", "what", "who", "where", "when", "how"];

/// The words of `text` that say what it is about, a plural as its singular.
fn telling(text: &str) -> Vec<String> {
    let bare = words(&text.replace(':', " "));
    let tells =
        |w: &&str| !w.is_empty() && !PLAIN.contains(w) && !CHOOSES.contains(w) && *w != "think";
    let one = |w: &str| match w.strip_suffix('s') {
        Some(o) if o.len() > 2 && !o.ends_with('s') => o.to_owned(),
        _ => w.to_owned(),
    };
    bare.split(' ').filter(tells).map(one).collect()
}

/// Whether a question asks for a choice with no word of what it is about ("Which one do you
/// prefer?", "What do you think?"), and not whether to do something ("Can I go on?").
fn bare_choice(question: &str) -> bool {
    // What a yes-or-no question begins with.
    const WHETHER: &[&str] = &[
        "am", "are", "can", "could", "do", "does", "is", "may", "shall", "should", "will", "would",
    ];
    let bare = words(&question.replace(':', " "));
    let first = |of: &[&str]| bare.split(' ').position(|w| of.contains(&w));
    let whether = first(WHETHER).unwrap_or(usize::MAX);
    first(CHOOSES).is_some_and(|c| c < whether) && telling(question).is_empty()
}

/// Whether a sentence asks for the owner's word with none of what it is about ("I need your input
/// on two points.").
fn bare_request(asks: &str) -> bool {
    const FOR: &[&str] = &["input", "answer", "decision", "choice", "opinion", "call"];
    // Singular, as [`telling`] has them.
    const BESIDE: &[&str] = &[
        "need",
        "waiting",
        "wait",
        "give",
        "tell",
        "let",
        "know",
        "have",
        "few",
        "couple",
        "two",
        "three",
        "four",
        "2",
        "3",
        "4",
        "point",
        "question",
        "thing",
        "following",
        "below",
        "here",
        "now",
        "quick",
        "before",
        "first",
        "next",
        "continue",
        "still",
        "some",
        "more",
        "your",
    ];
    let said = telling(asks);
    !is_question(asks)
        && said.iter().any(|w| FOR.contains(&w.as_str()))
        && (said.iter()).all(|w| FOR.contains(&w.as_str()) || BESIDE.contains(&w.as_str()))
}

/// What a sentence asks to have picked ("Please pick a theme."), where it asks for that alone.
fn asks_to_pick(asks: &str) -> Option<Vec<String>> {
    let bare = words(asks);
    let bare = bare.trim();
    let bare = bare.strip_prefix("please ").unwrap_or(bare);
    let first = bare.split(' ').next().unwrap_or_default();
    let what = telling(bare);
    let what: Vec<String> = what.into_iter().filter(|w| w != "select").collect();
    let picks = ["pick", "choose", "select"].contains(&first);
    (picks && !is_question(asks) && !what.is_empty()).then_some(what)
}

/// All that a message asks the owner, with what it closes on, and where each stands in it.
fn all_asks(message: &str) -> Vec<(String, Range<usize>)> {
    let asks = owner_asks(message).into_iter();
    let mut asks: Vec<_> = asks.map(|q| (q.to_owned(), span_in(message, q))).collect();
    if let (Some(c), Some(at)) = (closing_ask(message), closing_span(message)) {
        // More than a question it closes on ("Reply yes to merge it." after one about a table).
        if !asks.iter().any(|(q, _)| c.contains(q)) {
            asks.push((c, at));
        }
    }
    asks
}

/// Whether two questions are one: in the same words but for case, spaces, punctuation and
/// markdown, or with the whole of the shorter one in the other, where that says enough by itself.
/// In doubt they are two: an answer to one must not reach the other.
fn same_question(a: &str, b: &str) -> bool {
    const ENOUGH: usize = 4;
    let bare = |t: &str| words(&t.replace(':', " "));
    let (x, y) = (bare(a), bare(b));
    if x.is_empty() || y.is_empty() {
        return false;
    }
    if x == y {
        return true;
    }
    let (raw, short, long) = match x.len() < y.len() {
        true => (a, x, y),
        false => (b, y, x),
    };
    let says = short.split(' ').filter(|w| !PLAIN.contains(w)).count();
    is_question(raw) && says >= ENOUGH && format!(" {long} ").contains(&format!(" {short} "))
}

/// The dialog the session waits on: not one the owner wrote after (a session that was stopped and
/// went on without it).
pub fn open_dialog(peek: &Peek) -> Option<&OpenQuestion> {
    let wrote = peek.last_user_at;
    (peek.question.as_ref()).filter(|q| q.at.is_none() || wrote.is_none() || wrote <= q.at)
}

/// Whether what a session `needs`, by Claude Code's word, is an answer to an open dialog or
/// permission prompt.
pub fn prompts(needs: &str) -> bool {
    is_permission(Some(needs)) || is_dialog(needs)
}

/// Wide on purpose: a permission prompt taken for a question could be answered by the assistant.
/// Never a dialog, whatever its question and options say.
fn is_permission(needs: Option<&str>) -> bool {
    needs.is_some_and(|n| !is_dialog(n) && speaks_of_approval(n))
}

/// Whether what a session `needs` is to have something approved or allowed.
pub fn speaks_of_approval(needs: &str) -> bool {
    let needs = words(needs);
    has_cue(&needs, PERMISSION_CUES) || starts_with_cue(&needs, PERMISSION_LEADS)
}

/// Whether a session that `needs` this, and says this of itself (`detail`), may be stopped by a
/// sign-in problem, a usage limit or billing.
pub fn is_shut_out(needs: Option<&str>, detail: Option<&str>) -> bool {
    let says = |text: Option<&str>, cues| text.is_some_and(|t| has_cue(&words(t), cues));
    says(needs, ACCESS_CUES) || says(needs, SHUT_OUT) || says(detail, SHUT_OUT)
}

/// The sentences of `text`, grouped by paragraph (a blank line ends one), each trimmed. A
/// sentence ends at `.`, `!` or `?` followed by whitespace or the end, and at a line break.
fn paragraphs(text: &str) -> Vec<Vec<&str>> {
    let mut out = Vec::new();
    let mut current = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            continue;
        }
        let mut start = 0;
        let mut chars = line.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            let end_mark = matches!(c, '.' | '!' | '?');
            let boundary = end_mark && chars.peek().is_none_or(|(_, next)| next.is_whitespace());
            if boundary {
                let end = i + c.len_utf8();
                push_sentence(&mut current, &line[start..end]);
                start = end;
            }
        }
        push_sentence(&mut current, &line[start..]);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn push_sentence<'a>(out: &mut Vec<&'a str>, s: &'a str) {
    let s = s.trim();
    if !s.is_empty() {
        out.push(s);
    }
}

/// Ends in `?`, ignoring closing quotes, brackets and emphasis marks.
pub(super) fn is_question(sentence: &str) -> bool {
    sentence
        .trim_end_matches(['"', '\'', ')', '*', '_', '`'])
        .ends_with('?')
}

/// The text as lowercase words (letters, digits and apostrophes) joined by single spaces, with
/// each `:` as a word of its own. This is the form the cue lists are written in.
pub(super) fn words(text: &str) -> String {
    let spaced: String = text
        .to_lowercase()
        .chars()
        .map(|c| match c {
            '\u{2019}' => "'".to_string(),
            ':' => " : ".to_string(),
            c if c.is_alphanumeric() || c == '\'' => c.to_string(),
            _ => " ".to_string(),
        })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Any cue appears in `text` (already through `words`) as whole words.
pub(super) fn has_cue(text: &str, cues: &[&str]) -> bool {
    let hay: Vec<&str> = text.split(' ').collect();
    cues.iter().any(|cue| {
        let n = cue.split(' ').count();
        hay.windows(n).any(|w| w.iter().copied().eq(cue.split(' ')))
    })
}

/// `text` (already through `words`) starts with a cue as whole words.
pub(super) fn starts_with_cue(text: &str, cues: &[&str]) -> bool {
    let hay: Vec<&str> = text.split(' ').collect();
    cues.iter().any(|cue| {
        let n = cue.split(' ').count();
        hay.len() >= n && hay[..n].iter().copied().eq(cue.split(' '))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peek(said: &[&str]) -> Peek {
        Peek {
            session_id: "s1".into(),
            said: said.iter().map(|s| s.to_string()).collect(),
            last_text: said.last().map(|s| s.to_string()),
            transcript: true,
            ..Peek::default()
        }
    }

    /// Told apart by the tool: only `AskUserQuestion` opens a dialog, whatever its options say.
    #[test]
    fn a_dialog_is_no_permission_prompt() {
        let dialog = "answer: Do the new badges look right? (Approve \u{b7} Reject)";
        assert!(!is_permission(Some(dialog)) && prompts(dialog));
        let prompt = "approve Bash: echo Do the new badges look right?";
        assert!(is_permission(Some(prompt)) && prompts(prompt));
        assert!(!is_permission(None));
    }

    #[test]
    fn permission_cues_match_in_any_case_and_after_whitespace() {
        for needs in [
            "Approve Bash: cargo test",
            "  allow Edit on src/main.rs",
            "PERMISSION needed to write the file",
            "Permission: read /etc/hosts",
            "Claude wants to run npm install",
            "claude WANTS TO RUN a command",
            "Claude needs your permission to use Bash",
            "(approve Bash: ls)",
            "`allow` edit?",
            "Claude wants to use the Edit tool",
            "Needs approval to push",
        ] {
            assert!(speaks_of_approval(needs) && prompts(needs), "{needs}");
        }
        for needs in ["Which region?", "Should I allow retries?", "Pick one"] {
            assert!(!speaks_of_approval(needs) && !prompts(needs), "{needs}");
        }
    }

    #[test]
    fn cue_lists_are_stored_normalised() {
        for list in [
            PERMISSION_CUES,
            PERMISSION_LEADS,
            ACCESS_CUES,
            SHUT_OUT,
            READER_CUES,
            DIRECT_ASKS,
            ANSWER_LEADS,
            SELF_DIRECTED_LEADS,
        ] {
            for cue in list {
                assert_eq!(words(cue), *cue);
            }
        }
    }

    #[test]
    fn buried_asks_are_found_in_working_text() {
        let q = owner_questions(&[
            "Fixed the parser.".into(),
            "Quick question for you: should the export include archived rows? I'll carry on with the UI meanwhile.".into(),
        ]);
        assert_eq!(q.len(), 1);
        assert!(q[0].contains("archived rows"));
        assert!(
            owner_questions(&["Why does this fail? Because the path is relative.".into()])
                .is_empty()
        );
    }

    #[test]
    fn buried_asks_need_a_cue_for_the_reader_and_no_answer() {
        // Rhetorical, answered in the next sentence, even with a reader cue.
        assert!(owner_questions(&[
            "Which one should you pick? Because the later write replaces the earlier one.".into()
        ])
        .is_empty());
        // No cue for the reader.
        assert!(owner_questions(&["Is the cache stale?".into()]).is_empty());
        // Statements, and a word that only contains a cue ("young").
        assert!(owner_questions(&["You can see the result above.".into()]).is_empty());
        assert!(owner_questions(&["Is the young cache stale?".into()]).is_empty());
        // Each cue on its own.
        for ask in [
            "Can you check the staging key?",
            "Can you confirm the region?",
            "Should I drop the old table?",
            "Do you want the long form?",
            "Which branch should I use as the base?",
            "Is that your intent?",
        ] {
            assert_eq!(
                owner_questions(&[ask.into()]),
                vec![ask.to_string()],
                "{ask}"
            );
        }
    }

    #[test]
    fn which_and_confirm_alone_do_not_address_the_reader() {
        for ask in [
            "Which file defines the route?",
            "Does this confirm the theory?",
            "Which branch is the base?",
        ] {
            assert!(owner_questions(&[ask.into()]).is_empty(), "{ask}");
        }
    }

    #[test]
    fn a_question_to_itself_followed_by_action_is_not_a_buried_ask() {
        for text in [
            "Which file defines the route? Let me grep.",
            "Does this confirm the theory? Checking now.",
            "What happens if you pass null? Reading the code.",
            "Is your config loaded here? I'll check the loader.",
            "What does your handler return? Looking at it now.",
        ] {
            assert!(owner_questions(&[text.into()]).is_empty(), "{text}");
            assert!(buried_questions(&peek(&[text])).is_empty(), "{text}");
        }
    }

    #[test]
    fn a_direct_ask_stays_even_when_the_session_carries_on() {
        for text in [
            "Quick question for you: should the export include archived rows? I'll carry on with the UI meanwhile.",
            "Can you tell me the region? Checking the docs meanwhile.",
            "Do you want the long form? Let me draft it either way.",
            "Should I keep the old column? Running the migration in the meantime.",
            "Is this the right schema for you? Let me continue.",
        ] {
            assert_eq!(owner_questions(&[text.into()]).len(), 1, "{text}");
        }
    }

    #[test]
    fn an_answer_anywhere_later_in_the_paragraph_drops_the_question() {
        assert!(owner_questions(&[
            "What does your handler return? It is a string. Because the codec wraps it.".into()
        ])
        .is_empty());
        // A new paragraph is not an answer.
        assert_eq!(
            owner_questions(&["Can you pick the region?\n\nBecause I need it later.".into()]).len(),
            1
        );
    }

    #[test]
    fn buried_asks_come_from_every_said_entry_in_order() {
        let q = owner_questions(&[
            "Should I rename it?".into(),
            "Done with that.".into(),
            "Can you send the key?\nAnd then which port should I use?".into(),
        ]);
        assert_eq!(
            q,
            vec![
                "Should I rename it?".to_string(),
                "Can you send the key?".to_string(),
                "And then which port should I use?".to_string(),
            ]
        );
        assert!(owner_questions(&[]).is_empty());
    }

    /// A reminder is no question of its own: what it speaks of still stands.
    #[test]
    fn a_question_stands_while_the_session_only_says_that_it_waits() {
        let asks = "PR #12 is up. Can I merge it for you?";
        let mut p = peek(&[asks, "Still waiting for your go-ahead."]);
        p.said_ats = vec![Some(1), Some(2)];
        assert_eq!(
            asking_message(&p, StallKind::BuriedAsk),
            Some((asks, Some(1)))
        );
        assert_eq!(buried_questions(&p), ["Can I merge it for you?"]);
        // Answered in a dialog since.
        p.answered_at = Some(2);
        assert_eq!(asking_message(&p, StallKind::BuriedAsk), None);
        assert_eq!(asking_message(&p, StallKind::Question), None);
    }

    #[test]
    fn a_dialog_asks_what_the_text_does_only_in_its_words() {
        let asks = |qs: &[&str]| -> Vec<pooltime_plugin::Question> {
            let one = |q: &&str| pooltime_plugin::Question {
                question: (*q).into(),
                ..Default::default()
            };
            qs.iter().map(one).collect()
        };
        let layout = "Two layouts are drawn. Which layout do you want?";
        let table = "The old cart data is still there. Should I delete the old table?";
        let long = "Should I delete the old orders table on staging?";
        for (text, dialog, same) in [
            (layout, &["Which layout do you want?"][..], true),
            (layout, &["which  **layout** do you want"], true),
            (layout, &["Which layout?"], false),
            (layout, &["Pick a layout for the cart"], false),
            (layout, &["Which cart layout do you want?"], false),
            (table, &["Which table layout do you want?"], false),
            (table, &["Should I delete the new table?"], false),
            // Whole in the other, but too short to say what it is about.
            (
                table,
                &["Should I delete the old table? It has orders."],
                false,
            ),
            (
                long,
                &["Cleaning up. Should I delete the old orders table on staging? It is unused."],
                true,
            ),
            (
                "Tell me: should I delete the old orders table on staging, or keep it?",
                &["Should I delete the old orders table on staging?"],
                true,
            ),
            // Not a question by itself.
            (long, &["Delete the old orders table on staging"], false),
            // Something else is asked with it.
            (
                "Should I drop the table? Which layout do you want?",
                &["Which layout do you want?"],
                false,
            ),
            (
                "Should I drop the table? Which layout do you want?",
                &["Which layout do you want?", "Should I drop the table?"],
                true,
            ),
            (
                "Should I drop the table?\n\nReply yes to merge PR #12.",
                &["Should I drop the table?"],
                false,
            ),
            ("???", &["!!!"], false),
        ] {
            assert_eq!(asked_by(text, &asks(dialog)), same, "{text} / {dialog:?}");
        }
    }

    #[test]
    fn a_lead_in_is_the_dialogs_question_in_its_words_or_as_a_bare_choice() {
        const CART: &str = "Which layout should I use for the cart?";
        const LONG: &str = "Should I delete the old orders table on staging?";
        for (text, dialog, own) in [
            // The same words, or the whole of the shorter one.
            (
                "Two are drawn. Which layout should I use for the **cart**?",
                CART,
                true,
            ),
            (
                "Should I delete the old orders table on staging? It is unused.",
                LONG,
                true,
            ),
            // A choice that says nothing of what it is about.
            ("Which one do you prefer?", CART, true),
            ("What do you think?", CART, true),
            ("Which would you like?", CART, true),
            (
                "Two layouts are drawn. So, which one do you want?",
                CART,
                true,
            ),
            ("Ok, so what do you think?", CART, true),
            ("What do you think? Which one do you prefer?", CART, true),
            // By the sentence right before it, a plural as its singular.
            (
                "Staging is broken. I drew each cart page. Which one do you want?",
                CART,
                true,
            ),
            (
                "The **layouts** are drawn:\n\nWhich one do you want?",
                CART,
                true,
            ),
            // One about something else, or that may be.
            (
                "Two backups are left. Which one should I use?",
                "Dark or light?",
                false,
            ),
            (
                "Staging is broken. How should I go on?",
                "Dark or light?",
                false,
            ),
            ("Two are drawn. Which one do you want?", CART, false),
            (
                "The layouts are drawn. Two backups are left. Which one should I use?",
                CART,
                false,
            ),
            ("Which one should I use? Two backups are left.", CART, false),
            (
                "Which one should I use? The layouts are drawn.",
                CART,
                false,
            ),
            // The header does not count.
            ("The region is down. How should I go on?", CART, false),
            // No choice, or one with any word of its own.
            ("Should I go on?", CART, false),
            ("Can I do it when you like?", CART, false),
            ("Which layout do you want?", CART, false),
            ("Which style do you want?", CART, false),
            (
                "Should I delete the table?",
                "Which table layout do you want?",
                false,
            ),
            (
                "PR #12 is up. Should I merge #12?",
                "Which title should #12 get?",
                false,
            ),
            (
                "Should I delete the old table?",
                "Which old layout should I copy for the new table?",
                false,
            ),
            ("Which region should I use?", "Dark or light?", false),
            ("Where do you want the backups?", CART, false),
            (
                "Can I deploy it?",
                "Which region should I deploy the docs to?",
                false,
            ),
            ("Which one gets merged?", CART, false),
            // Each question of the text counts, and one is no question.
            (
                "Should I drop the orders table? Which one do you want?",
                CART,
                false,
            ),
            ("Two layouts are drawn.", CART, false),
            // No question at all, but words that lead into one.
            ("I need your input on two points.", CART, true),
            (
                "The layouts are drawn. I need your input on two points.",
                CART,
                true,
            ),
            ("I need your decision.", CART, true),
            ("Please pick a layout.", CART, true),
            ("Please pick a layout for the cart.", CART, true),
            ("Please pick a layout for the invoice.", CART, false),
            ("Please pick a theme.", CART, false),
            ("Two backups are left. I need your decision.", CART, false),
            ("I need your input on the backups.", CART, false),
            ("I need your answer to merge PR #12.", CART, false),
            ("Reply yes to merge the cart layout.", CART, false),
            (
                "Should I delete the old table? I need your decision.",
                CART,
                false,
            ),
        ] {
            let dialog = [pooltime_plugin::Question {
                question: dialog.into(),
                // These count for nothing.
                header: Some("Delete table region".into()),
                options: vec![pooltime_plugin::QuestionOption {
                    label: "Merge and deploy the layout".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }];
            assert_eq!(reads_as(text, &dialog), own, "{text}");
        }
    }
}
