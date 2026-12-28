//! Stall detection: when a session is stuck waiting on the owner. Pure functions over fleet
//! state and a transcript peek, plus the grace gate that keeps the assistant from jumping in too
//! early. Everything is conservative: a missed cue only means no nudge. The one exception is
//! permission prompts, where a miss is the dangerous direction (a permission is always held, a
//! question can be answered), so those cues are wide.

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use pooltime_plugin::{OpenQuestion, Peek, ToolStatus};
use sha2::{Digest, Sha256};

use super::closing::{closing_ask, closing_span, is_reminder, span_in};
use crate::fleet::ask::{Askable, Refusal};
use crate::fleet::proto::{ActivityKind, FleetSession, SessionState, StallKind};
use crate::fleet::server::push::watch::needs_input;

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

/// A final question that starts like this is an offer to do more.
const OFFER_LEADS: &[&str] = &[
    "want me to",
    "should i",
    "shall i",
    "would you like",
    "do you want me to",
];
/// A sentence with one of these and one of `WAIT_TARGETS` says the session waits on CI.
const WAIT_VERBS: &[&str] = &["waiting", "wait", "awaiting", "queued", "enqueued"];
/// "once" and "until" wait only when the sentence looks ahead (`WAIT_AHEAD`): "once the checks
/// pass I can merge" waits, "fixed the build once CI ran" does not.
const WAIT_WHEN: &[&str] = &["once", "until"];
const WAIT_AHEAD: &[&str] = &[
    "pass",
    "passes",
    "finish",
    "finishes",
    "complete",
    "completes",
    "go green",
    "goes green",
    "turn green",
    "turns green",
    "is green",
    "are green",
    "land",
    "lands",
    "clear",
    "clears",
    "i can",
    "we can",
    "i'll",
    "i will",
    "we'll",
    "will",
    "then",
];
const WAIT_TARGETS: &[&str] = &["ci", "checks", "merge queue"];
/// The last text lists work that is still to do.
const REMAINING_CUES: &[&str] = &[
    "remaining :",
    "remaining work :",
    "still need",
    "left to do",
    "next steps",
    "next i'll",
    "next i will",
    "todo :",
];

/// A stall visible from fleet state alone, before any transcript is read.
pub fn suspect(s: &FleetSession) -> Option<StallKind> {
    if needs_input(s) {
        return Some(if is_permission(s.info.needs.as_deref()) {
            StallKind::Permission
        } else {
            StallKind::Question
        });
    }
    if s.info.state != SessionState::Done {
        return None;
    }
    let kind = activity_kind(s);
    if kind == Some(ActivityKind::Scheduled) {
        return None;
    }
    if has_open_pr(s) || kind == Some(ActivityKind::Background) {
        return Some(StallKind::LooseEnds);
    }
    None
}

/// `suspect`, refined with the transcript. Without a transcript this is `suspect` itself.
pub fn confirm(s: &FleetSession, peek: &Peek) -> Option<StallKind> {
    if !peek.transcript {
        return suspect(s);
    }
    if needs_input(s) {
        // A tool call still running while the session waits, and no question open, is a tool
        // waiting on approval.
        let tool_running = peek
            .tools
            .last()
            .is_some_and(|t| t.status == ToolStatus::Running);
        if peek.question.is_none() && tool_running {
            return Some(StallKind::Permission);
        }
        let needs = s.info.needs.as_deref().unwrap_or_default();
        if open_dialog(peek).is_some_and(|q| waits_on(needs, q)) {
            return Some(StallKind::Question);
        }
        return suspect(s);
    }
    match s.info.state {
        SessionState::Working => {
            // Claude Code still says working, but nothing runs: an offer it ended on waits.
            if activity_kind(s) == Some(ActivityKind::Idle)
                && last_text(peek).is_some_and(ends_on_offer)
            {
                return Some(StallKind::Offer);
            }
            if buried_questions(peek).is_empty() {
                None
            } else {
                Some(StallKind::BuriedAsk)
            }
        }
        SessionState::Done => {
            let kind = activity_kind(s);
            if kind == Some(ActivityKind::Scheduled) {
                return None;
            }
            let last = last_text(peek);
            if last.is_some_and(ends_on_offer) {
                return Some(StallKind::Offer);
            }
            // Before the kinds `safe` may answer by itself: a question put to the owner is none.
            if last.and_then(closing_ask).is_some() {
                return Some(StallKind::Question);
            }
            // Background work (an armed watch) is loose ends, which `suspect` reports.
            if kind != Some(ActivityKind::Background) && last.is_some_and(says_waiting) {
                return Some(StallKind::Waiting);
            }
            let failed_last = peek
                .tools
                .last()
                .is_some_and(|t| t.status == ToolStatus::Error);
            if failed_last && last.is_some_and(|t| has_cue(&words(t), REMAINING_CUES)) {
                return Some(StallKind::SilentEnd);
            }
            suspect(s)
        }
        _ => suspect(s),
    }
}

/// Whether a message can be put to a session stopped on `stall` without answering anything: it
/// has stopped, its transcript was read, and no dialog and no permission prompt is open. In
/// doubt, no: whatever is typed into one of those counts as its answer.
pub fn takes_a_message(s: &FleetSession, peek: &Peek, stall: StallKind) -> bool {
    let needs = s.info.needs.as_deref().unwrap_or_default();
    // A tool still running while the session waits is one waiting on approval.
    let tool_running = peek
        .tools
        .last()
        .is_some_and(|t| t.status == ToolStatus::Running);
    matches!(s.info.state, SessionState::Blocked | SessionState::Done)
        && !matches!(stall, StallKind::Permission | StallKind::BuriedAsk)
        && peek.transcript
        && peek.question.is_none()
        && !tool_running
        && !is_permission(Some(needs))
        // How Claude Code puts an open dialog.
        && !is_dialog(needs)
}

/// [`takes_a_message`], with an open dialog named as why not.
pub fn askable(s: &FleetSession, peek: &Peek, stall: StallKind) -> Askable {
    if takes_a_message(s, peek, stall) {
        return Askable::Yes;
    }
    let needs = s.info.needs.as_deref().unwrap_or_default();
    let running = peek
        .tools
        .last()
        .is_some_and(|t| t.status == ToolStatus::Running);
    let waits = matches!(s.info.state, SessionState::Blocked | SessionState::Done);
    let dialog = stall == StallKind::Permission
        || (waits && running)
        || peek.question.is_some()
        || is_permission(Some(needs))
        || is_dialog(needs);
    Askable::No(dialog.then_some(Refusal::Dialog))
}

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
    /// When it was written as its identity has it: only from an agent that says so of every message.
    known: Option<u64>,
    /// How often these very words were said up to here.
    nth: usize,
}

/// The message a stall of `kind` is about and when it was written: the one that asks for a
/// question in its text, else the session's last (what it wrote before an open dialog, too).
pub fn asking_message<'a>(
    s: Option<&FleetSession>,
    peek: &'a Peek,
    kind: StallKind,
) -> Option<(&'a str, Option<u64>)> {
    let last = || Some((unanswered(peek).last()?.as_str(), peek.said_at));
    let asked = match kind {
        StallKind::BuriedAsk => buried(peek),
        StallKind::Question | StallKind::Offer => s.and_then(|s| standing(s, peek)),
        _ => None,
    };
    match asked {
        Some(a) => Some((a.text, a.at)),
        None if kind == StallKind::BuriedAsk => None,
        None => last(),
    }
}

/// What a finished session asks the owner at its end ([`closing_ask`]): where that only says again
/// that it waits, the question it waits on.
pub fn closing_question(s: &FleetSession, peek: &Peek) -> Option<String> {
    if s.info.state != SessionState::Done {
        return None;
    }
    let asked = standing(s, peek)?.text;
    closing_ask(asked).or_else(|| question_of(asked))
}

/// The question in one message: the last one put to the owner, else what it closes on.
pub fn question_of(message: &str) -> Option<String> {
    let asked = owner_asks(message).pop().map(str::to_owned);
    asked.or_else(|| closing_ask(message))
}

/// Where [`question_of`] stands in `message`.
pub fn question_span(message: &str) -> Option<Range<usize>> {
    let asked = owner_asks(message).pop().map(|q| span_in(message, q));
    asked.or_else(|| closing_span(message))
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

/// `peek`, where the messages that led into a dialog still ask what they do when that is listed
/// (one of `listed`, by fingerprint): such an item is not a dialog's for being followed by one.
pub fn with_listed(s: &FleetSession, peek: &Peek, listed: &[&str]) -> Peek {
    let mut p = peek.clone();
    if p.asked_in_dialog.is_empty() {
        return p;
    }
    let all = Peek {
        asked_in_dialog: Vec::new(),
        ..peek.clone()
    };
    let is = |a: &Asked| (listed.iter()).any(|print| has_print(&s.info.session_id, &all, a, print));
    for a in questions(&all).into_iter().filter(is) {
        p.asked_in_dialog.retain(|at| Some(*at) != a.known);
    }
    p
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
            known,
            nth: peek.said[..=i].iter().filter(|m| *m == text).count(),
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
        known: m.at.filter(|_| timed),
        nth: 1,
    });
    let all: Vec<Asked> = before.into_iter().chain(said).collect();
    if !all.is_empty() {
        return all;
    }
    // A reminder of nothing that is known stands for what it speaks of, however often it is said.
    let waits = unanswered(peek).iter().rposition(|m| is_reminder(m));
    let waits = waits.map(|i| of(from + i));
    let waits = waits.map(|a| Asked { known: None, ..a });
    waits.into_iter().collect()
}

/// How a question that was put more than once was asked: when first, how often, and what the
/// session asked before that.
#[derive(Debug, Default, PartialEq)]
pub struct Again {
    pub first_at: Option<u64>,
    pub times: usize,
    /// The other questions, oldest first, with when each was put.
    pub earlier: Vec<(u64, String)>,
}

/// What the session asked, since the owner last wrote, before the question of `message`.
pub fn asked_again(peek: &Peek, message: &str) -> Again {
    /// The most other questions that are told.
    const EARLIER: usize = 3;
    let Some(now) = question_of(message) else {
        return Again::default();
    };
    let all = questions(peek);
    let Some(last) = all.iter().rposition(|a| a.text == message) else {
        return Again::default();
    };
    let mut again = Again::default();
    for a in &all[..=last] {
        let Some(q) = question_of(a.text) else {
            continue;
        };
        if same_question(&q, &now) {
            again.times += 1;
            again.first_at = again.first_at.or(a.at);
        } else if let Some(at) = a.at.filter(|_| !owner_asks(a.text).is_empty()) {
            again.earlier.retain(|(_, e)| !same_question(e, &q));
            again.earlier.push((at, q));
        }
    }
    if again.times < 2 {
        (again.times, again.first_at) = (0, None);
    }
    let old = again.earlier.len().saturating_sub(EARLIER);
    again.earlier.drain(..old);
    again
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

/// Whether a dialog with these questions asks again what one of `asked` did: in the same words, or
/// with at least half of the words that say what the shorter of the two is about. In doubt it does
/// not: a question listed twice is better than one that is lost.
pub fn is_about(asked: &[String], dialog: &[pooltime_plugin::Question]) -> bool {
    let again = |q: &String, d: &str| {
        let (a, b) = (telling(q), telling(d));
        let both = a.iter().filter(|w| b.contains(w)).count();
        same_question(q, d) || (both > 0 && both * 2 >= a.len().min(b.len()))
    };
    (dialog.iter()).any(|d| asked.iter().any(|q| again(q, &d.question)))
}

/// The dialog the session waits on: not one the owner wrote after (a session that was stopped and
/// went on without it).
pub fn open_dialog(peek: &Peek) -> Option<&OpenQuestion> {
    let wrote = peek.last_user_at;
    (peek.question.as_ref()).filter(|q| q.at.is_none() || wrote.is_none() || wrote <= q.at)
}

/// The dialog an answer to what `peek` shows is for, for the session's agent to compare right
/// before it is sent: the call's id, or nothing where no dialog or permission prompt is open.
/// `None`: that can't be told, or it is for a permission prompt, which has no id.
pub fn expects(s: &FleetSession, peek: &Peek) -> Option<String> {
    let needs = s.info.needs.as_deref().unwrap_or_default();
    match &peek.question {
        _ if !peek.transcript => None,
        Some(q) => Some(q.tool_use_id.clone()).filter(|id| !id.is_empty()),
        // A dialog it doesn't show yet, or a permission prompt.
        None if prompts(needs) || awaits_approval(s, peek) => None,
        None => Some(String::new()),
    }
}

/// What makes a dialog that dialog: its call, else all it says.
fn dialog_print(sid: &str, q: &OpenQuestion) -> String {
    let mut h = Sha256::new();
    h.update(b"dialog\0");
    put_str(&mut h, sid);
    if !q.tool_use_id.is_empty() {
        h.update([1]);
        put_str(&mut h, &q.tool_use_id);
        return hex::encode(h.finalize());
    }
    h.update([0]);
    for q in &q.questions {
        put_str(&mut h, &q.question);
        put_opt(&mut h, q.header.as_deref().map(str::as_bytes));
        h.update([u8::from(q.multi_select)]);
        h.update((q.options.len() as u64).to_le_bytes());
        for o in &q.options {
            put_str(&mut h, &o.label);
            put_opt(&mut h, o.description.as_deref().map(str::as_bytes));
        }
    }
    hex::encode(h.finalize())
}

/// The fingerprint of the item about session `sid`'s dialog with this call `id`.
pub fn dialog_of(sid: &str, id: &str) -> String {
    let q = OpenQuestion {
        tool_use_id: id.to_owned(),
        ..OpenQuestion::default()
    };
    dialog_print(sid, &q)
}

/// The question in the session's text that its open dialog asks too, and nothing else.
pub fn joined(s: &FleetSession, peek: &Peek) -> Option<String> {
    let peek = &Peek {
        asked_in_dialog: Vec::new(),
        ..peek.clone()
    };
    let asked = joins(peek)?;
    Some(question_print(&s.info.session_id, peek, &asked))
}

fn joins(peek: &Peek) -> Option<Asked<'_>> {
    let dialog = &open_dialog(peek)?.questions;
    let asked = questions(peek).pop()?;
    (dialog.len() == 1 && asked_by(asked.text, dialog)).then_some(asked)
}

/// Whether the open dialog asks all that this message does.
fn in_dialog(peek: &Peek, asked: &Asked) -> bool {
    open_dialog(peek).is_some_and(|q| asked_by(asked.text, &q.questions))
}

/// What is read of a session as it would be without its open dialog, and without the question in
/// its text that the dialog asks too. `None` where an older agent doesn't say which message that is.
pub fn without_dialog(peek: &Peek) -> Option<Peek> {
    let mut rest = peek.clone();
    if joins(peek).is_some() {
        for its in questions(peek).iter().filter(|a| in_dialog(peek, a)) {
            rest.asked_in_dialog.push(its.known?);
        }
    }
    rest.question = None;
    rest.tools.clear();
    Some(rest)
}

/// The fingerprints that the questions in the session's text had while its agent did not say when
/// each was written, with those they have now.
pub fn renamed(s: &FleetSession, peek: &Peek) -> Vec<(String, String)> {
    let sid = &s.info.session_id;
    let all = questions(peek).into_iter().filter(|a| a.known.is_some());
    all.map(|a| (untimed_print(sid, peek, &a), question_print(sid, peek, &a)))
        .collect()
}

/// Whether what a session `needs`, by Claude Code's word, is an answer to an open dialog or
/// permission prompt.
pub fn prompts(needs: &str) -> bool {
    is_permission(Some(needs)) || is_dialog(needs)
}

/// A tool that still runs while the session waits: one that waits for approval.
fn awaits_approval(s: &FleetSession, peek: &Peek) -> bool {
    let last = peek.tools.last();
    s.info.state == SessionState::Blocked && last.is_some_and(|t| t.status == ToolStatus::Running)
}

/// A dialog or a permission prompt is open, which any text counts as the answer to.
pub fn prompt_open(s: &FleetSession, peek: &Peek) -> bool {
    let needs = s.info.needs.as_deref().unwrap_or_default();
    open_dialog(peek).is_some()
        || awaits_approval(s, peek)
        || (s.info.state == SessionState::Blocked && prompts(needs))
}

/// The message with the question the session stands on, where that is a question in its text: not
/// one that a dialog asks too, which is that dialog's.
fn standing<'a>(s: &FleetSession, peek: &'a Peek) -> Option<Asked<'a>> {
    if open_dialog(peek).is_some() {
        return None;
    }
    let text = last_text(peek)?;
    let said = questions(peek);
    // The last message, or where that only says again that it waits, what it waits on.
    let last = || {
        let known = peek.said_ats.last().copied().flatten();
        let own = Asked {
            text,
            at: peek.said_at,
            known: known.filter(|_| !is_reminder(text)),
            nth: peek.said.iter().filter(|m| *m == text).count(),
        };
        if is_reminder(text) {
            said.last().copied().unwrap_or(own)
        } else {
            own
        }
    };
    match s.info.state {
        SessionState::Done => closing_ask(text).map(|_| last()),
        SessionState::Working if activity_kind(s) == Some(ActivityKind::Idle) => {
            ends_on_offer(text).then(last)
        }
        SessionState::Blocked if prompt_open(s, peek) => None,
        SessionState::Blocked => question_of(text).map(|_| last()),
        _ => None,
    }
}

/// What a look at a stopped session says it still asks the owner, from the judge's own words
/// (`text`): the question in them, else the sentence that speaks of one. `None` when it says
/// there is none.
pub fn still_asks(text: &str) -> Option<String> {
    const SPEAKS_OF: &[&str] = &[
        "a question",
        "one question",
        "open question",
        "question about",
        "question for",
        "question whether",
        "asks whether",
        "asks if",
        "asks you",
        "asks the owner",
    ];
    const NONE: &[&str] = &[
        "no question",
        "no questions",
        "no open question",
        "no open questions",
        "not a question",
        "without a question",
        "isn't a question",
        "nothing",
        "never asked",
        "answered",
        "asked no",
    ];
    paragraphs(text).into_iter().flatten().find_map(|s| {
        let w = words(s);
        let asks = is_question(s) || (has_cue(&w, SPEAKS_OF) && !has_cue(&w, NONE));
        asks.then(|| s.to_owned())
    })
}

/// A hex digest of what makes this stall this stall: it changes when the session says more, asks
/// something else, or the owner types. Stored in the db and compared across restarts, so the
/// encoding is fixed: every field is length-prefixed and optional fields carry a presence byte.
pub fn fingerprint(s: &FleetSession, peek: &Peek) -> String {
    let mut h = Sha256::new();
    put_str(&mut h, &s.info.session_id);
    match &s.info.needs {
        Some(needs) => {
            h.update([1]);
            put_str(&mut h, needs);
        }
        None => h.update([0]),
    }
    h.update((peek.said.len() as u64).to_le_bytes());
    for said in &peek.said {
        put_str(&mut h, said);
    }
    match peek.last_user_at {
        Some(at) => {
            h.update([1]);
            h.update(at.to_le_bytes());
        }
        None => h.update([0]),
    }
    hex::encode(h.finalize())
}

/// [`fingerprint`] for a stall of `kind`. A question in the session's own text is the message that
/// asks it, by its words and when it was written: so it is one stall while it stands, whether the
/// session works on, finishes on it, says again that it waits or is woken, and the same words in
/// another message are another question. An open dialog is one by its call, whatever it says.
pub fn fingerprint_for(s: &FleetSession, peek: &Peek, kind: StallKind) -> String {
    if let Some(q) = open_dialog(peek).filter(|_| kind != StallKind::BuriedAsk) {
        return dialog_print(&s.info.session_id, q);
    }
    let asked = match kind {
        StallKind::BuriedAsk => buried(peek),
        StallKind::Question | StallKind::Offer => standing(s, peek),
        _ => None,
    };
    match asked {
        Some(a) => question_print(&s.info.session_id, peek, &a),
        None => fingerprint(s, peek),
    }
}

/// Where a session stands with a stall of `kind`: at its open dialog, else by all it said (for a
/// buried ask, by the last question put to the owner). It moved on once this changed, whatever its
/// question is. What was filed before questions had a fingerprint of their own has this one.
pub fn place(s: &FleetSession, peek: &Peek, kind: StallKind) -> String {
    if let Some(q) = open_dialog(peek).filter(|_| kind != StallKind::BuriedAsk) {
        return dialog_print(&s.info.session_id, q);
    }
    if kind != StallKind::BuriedAsk {
        return fingerprint(s, peek);
    }
    let mut h = Sha256::new();
    h.update(b"buried_ask\0");
    put_str(&mut h, &s.info.session_id);
    put_opt(
        &mut h,
        owner_questions(unanswered(peek))
            .last()
            .map(String::as_bytes),
    );
    put_time(&mut h, peek.last_user_at);
    hex::encode(h.finalize())
}

/// Whether words of the owner's would answer the item with this stall, fingerprint and place: the
/// session has not moved from that place, and what it asks last, in its text or a dialog, is the
/// item's question. With a dialog open, the item is that very dialog's. In doubt, no.
pub fn still_at(
    s: &FleetSession,
    peek: &Peek,
    kind: StallKind,
    print: &str,
    was: Option<&str>,
) -> bool {
    if let Some(q) = open_dialog(peek) {
        return dialog_print(&s.info.session_id, q) == print;
    }
    let peek = &with_listed(s, peek, &[print]);
    if place(s, peek, kind) != was.unwrap_or(print) {
        return false;
    }
    if was.is_none_or(|w| w == print) {
        // By its place alone: that is all it said, but for a buried ask.
        return kind != StallKind::BuriedAsk || !prompt_open(s, peek);
    }
    let sid = &s.info.session_id;
    let is = |a: &Asked| has_print(sid, peek, a, print);
    if prompt_open(s, peek) || s.info.state == SessionState::Blocked {
        return standing(s, peek).as_ref().is_some_and(is);
    }
    if s.info.state == SessionState::Done && kind == StallKind::BuriedAsk {
        // It stopped since: whether the question stands is to be seen.
        return standing(s, peek).as_ref().is_some_and(is);
    }
    match questions(peek).last() {
        Some(a) => is(a),
        None => standing(s, peek).as_ref().is_some_and(is),
    }
}

/// Whether the session said or did nothing to the owner since what the item with this stall, fingerprint
/// and place asks: words of theirs with nothing else are to that.
pub fn is_last_said(
    s: &FleetSession,
    peek: &Peek,
    kind: StallKind,
    print: &str,
    was: Option<&str>,
) -> bool {
    if let Some(q) = open_dialog(peek) {
        return dialog_print(&s.info.session_id, q) == print;
    }
    let peek = &with_listed(s, peek, &[print]);
    let last = peek.said.last().map(String::as_str);
    let is = |a: &Asked| Some(a.text) == last && has_print(&s.info.session_id, peek, a, print);
    if questions(peek).last().is_some_and(is) || standing(s, peek).as_ref().is_some_and(is) {
        return true;
    }
    // By all it said.
    kind != StallKind::BuriedAsk && was.is_none_or(|w| w == print) && place(s, peek, kind) == print
}

/// A session that may go on from a question of its own: at work, or with a wake-up to come.
pub fn goes_on(s: &FleetSession) -> bool {
    s.info.state == SessionState::Working
        || (s.info.state == SessionState::Done && activity_kind(s) == Some(ActivityKind::Scheduled))
}

/// The question in its text with this fingerprint, and whether no newer message puts one to the
/// owner outright.
pub fn asked_there<'a>(s: &FleetSession, peek: &'a Peek, print: &str) -> Option<(Asked<'a>, bool)> {
    let all = questions(peek);
    let at = all
        .iter()
        .rposition(|a| has_print(&s.info.session_id, peek, a, print))?;
    let outright = |a: &Asked| !owner_asks(a.text).is_empty();
    Some((all[at], !all[at + 1..].iter().any(outright)))
}

/// The question in its text that still waits beside an open dialog or permission prompt about
/// something else.
pub fn beside(s: &FleetSession, peek: &Peek) -> Option<String> {
    if !prompt_open(s, peek) {
        return None;
    }
    // The one that the dialog asks too is the dialog's; an older one waits on.
    let own = joined(s, peek).is_some();
    let mut all = questions(peek).into_iter();
    let left = all.rfind(|a| !(own && in_dialog(peek, a)))?;
    Some(question_print(&s.info.session_id, peek, &left))
}

/// The fingerprint of a message that asks: its words and when it was written, or, where that is
/// not known, when the owner (or the assistant, for what it lacked) last wrote.
fn question_print(sid: &str, peek: &Peek, asked: &Asked) -> String {
    print_at(sid, peek, asked, asked.known)
}

/// [`question_print`] as it is without the message's time.
fn untimed_print(sid: &str, peek: &Peek, asked: &Asked) -> String {
    print_at(sid, peek, asked, None)
}

/// Whether `print` is the question's: also as it was filed before its agent told the time.
fn has_print(sid: &str, peek: &Peek, asked: &Asked, print: &str) -> bool {
    question_print(sid, peek, asked) == print || untimed_print(sid, peek, asked) == print
}

fn print_at(sid: &str, peek: &Peek, asked: &Asked, known: Option<u64>) -> String {
    let mut h = Sha256::new();
    h.update(b"question\0");
    put_str(&mut h, sid);
    if is_reminder(asked.text) {
        // With no question it speaks of: one, however often it is said.
        h.update([2]);
    } else {
        h.update([1]);
        put_str(&mut h, asked.text);
    }
    match known {
        Some(_) => put_time(&mut h, known),
        None => {
            put_time(&mut h, peek.last_user_at);
            put_time(&mut h, peek.asked_at);
            if asked.nth > 1 && !is_reminder(asked.text) {
                // The same message once more is another question.
                h.update((asked.nth as u64).to_le_bytes());
            }
        }
    }
    hex::encode(h.finalize())
}

fn put_opt(h: &mut Sha256, v: Option<&[u8]>) {
    match v {
        Some(v) => {
            h.update([1]);
            h.update((v.len() as u64).to_le_bytes());
            h.update(v);
        }
        None => h.update([0]),
    }
}

fn put_time(h: &mut Sha256, at: Option<u64>) {
    match at {
        Some(at) => {
            h.update([1]);
            h.update(at.to_le_bytes());
        }
        None => h.update([0]),
    }
}

fn put_str(h: &mut Sha256, s: &str) {
    h.update((s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

/// Holds the assistant back until a stall has lasted the grace period, and until the owner has
/// been quiet.
pub struct Gate {
    grace: Duration,
    quiet: Duration,
    /// session id -> (stall key, when this key was first seen).
    seen: HashMap<String, (String, Instant)>,
}

impl Gate {
    pub fn new(grace: Duration, quiet: Duration) -> Gate {
        Gate {
            grace,
            quiet,
            seen: HashMap::new(),
        }
    }

    /// Records the first time this (session, key) is seen; true once it has stood for the grace
    /// period. A different key for the same session starts the clock again.
    pub fn ripe(&mut self, session_id: &str, key: &str, now: Instant) -> bool {
        let first = match self.seen.get_mut(session_id) {
            Some((seen_key, first)) if seen_key == key => *first,
            Some(entry) => {
                *entry = (key.to_string(), now);
                now
            }
            None => {
                self.seen
                    .insert(session_id.to_string(), (key.to_string(), now));
                now
            }
        };
        now.saturating_duration_since(first) >= self.grace
    }

    /// Drops a session's clock, for when its stall clears or the session vanishes.
    pub fn forget(&mut self, session_id: &str) {
        self.seen.remove(session_id);
    }

    /// The owner has not typed (`last_user_at_ms`) or looked at the session
    /// (`owner_replied_at_ms`) for the quiet period. The later of the two counts.
    pub fn owner_quiet(
        &self,
        last_user_at_ms: Option<u64>,
        owner_replied_at_ms: Option<u64>,
        now_ms: u64,
    ) -> bool {
        match last_user_at_ms.max(owner_replied_at_ms) {
            None => true,
            Some(latest) => u128::from(now_ms.saturating_sub(latest)) >= self.quiet.as_millis(),
        }
    }
}

fn activity_kind(s: &FleetSession) -> Option<ActivityKind> {
    s.info.activity.as_ref().map(|a| a.kind)
}

pub use crate::fleet::dialog::is_line as is_dialog;

/// Whether what the session `needs` is an answer to its open dialog `q`, and not to a prompt of
/// another call, which may quote the dialog.
fn waits_on(needs: &str, q: &OpenQuestion) -> bool {
    let said = words(needs);
    let asks = |q: &pooltime_plugin::Question| {
        let asked = words(&q.question);
        !asked.trim().is_empty() && said.trim() == asked.trim()
    };
    needs.trim().is_empty() || is_dialog(needs) || q.questions.iter().any(asks)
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

/// A PR badge or entry that is open or a draft.
fn has_open_pr(s: &FleetSession) -> bool {
    let open = |state: &str| state.eq_ignore_ascii_case("open");
    s.info.pr.as_ref().is_some_and(|p| open(&p.state))
        || s.info
            .prs
            .iter()
            .any(|p| open(&p.state) || p.state.eq_ignore_ascii_case("draft"))
}

/// The session's latest words: the last of `said`, else `last_text`. None that a dialog's answer
/// came after.
fn last_text(peek: &Peek) -> Option<&str> {
    let last = peek.said_ats.last().copied().flatten();
    if !peek.said.is_empty() && (unanswered(peek).is_empty() || is_dialogs(peek, last)) {
        return None;
    }
    peek.said
        .last()
        .map(String::as_str)
        .or(peek.last_text.as_deref())
}

fn ends_on_offer(text: &str) -> bool {
    paragraphs(text)
        .last()
        .and_then(|p| p.last())
        .is_some_and(|last| is_question(last) && starts_with_cue(&words(last), OFFER_LEADS))
}

/// Some sentence both waits (or queues) and names CI, checks or a merge queue.
fn says_waiting(text: &str) -> bool {
    waiting_sentence(text).is_some()
}

/// The first sentence of `text` that [`says_waiting`] goes by, and what it waits on (`CI`,
/// `the checks` or `the merge queue`), for the view to quote.
pub fn waiting_sentence(text: &str) -> Option<(String, &'static str)> {
    paragraphs(text).into_iter().flatten().find_map(|sentence| {
        let w = words(sentence);
        let waits = has_cue(&w, WAIT_VERBS) || (has_cue(&w, WAIT_WHEN) && has_cue(&w, WAIT_AHEAD));
        let on = WAIT_TARGETS.iter().copied().find(|&t| has_cue(&w, &[t]))?;
        let on = match on {
            "ci" => "CI",
            "checks" => "the checks",
            _ => "the merge queue",
        };
        waits.then(|| (sentence.to_owned(), on))
    })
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
    use crate::fleet::proto::{
        Activity, ActivityKind, PrBadge, PrInfo, SessionInfo, SessionState, SessionStatus,
    };
    use pooltime_plugin::{ToolCall, ToolStatus};
    use SessionState::{Blocked, Done, Working};

    #[test]
    fn a_reason_that_speaks_of_a_question_still_asks() {
        for (text, asks) in [
            (
                "Photos uploaded. It asks whether captions go under or beside them.",
                true,
            ),
            ("All merged. Should the banner stay?", true),
            ("The page is up. It asked no question.", false),
            ("It has no open questions. PR #4 waits for review.", false),
            ("The question was answered.", false),
            ("The page is up and PR #4 waits for review.", false),
        ] {
            assert_eq!(still_asks(text).is_some(), asks, "{text}");
        }
        assert_eq!(
            still_asks("All merged. Should the banner stay?").as_deref(),
            Some("Should the banner stay?")
        );
    }

    fn sess(state: SessionState, needs: Option<&str>) -> FleetSession {
        FleetSession {
            machine: "homelab".into(),
            info: SessionInfo {
                session_id: "s1".into(),
                state,
                needs: needs.map(str::to_string),
                ..SessionInfo::default()
            },
            offline_since: None,
            placement: None,
        }
    }

    fn peek(said: &[&str]) -> Peek {
        Peek {
            session_id: "s1".into(),
            said: said.iter().map(|s| s.to_string()).collect(),
            last_text: said.last().map(|s| s.to_string()),
            transcript: true,
            ..Peek::default()
        }
    }

    fn activity(mut s: FleetSession, kind: ActivityKind) -> FleetSession {
        s.info.activity = Some(Activity {
            kind,
            ..Activity::default()
        });
        s
    }

    fn pr(state: &str) -> PrInfo {
        PrInfo {
            number: 7,
            state: state.into(),
            ..PrInfo::default()
        }
    }

    fn tool(status: ToolStatus) -> ToolCall {
        ToolCall {
            name: "Bash".into(),
            summary: "cargo test".into(),
            status,
        }
    }

    #[test]
    fn a_message_is_only_put_where_it_answers_nothing() {
        use StallKind::{BuriedAsk, LooseEnds, Offer, Permission, Question};
        let read = || peek(&["Which region?"]);
        let open = || Peek {
            question: Some(Default::default()),
            ..read()
        };
        let running = || Peek {
            tools: vec![tool(ToolStatus::Ok), tool(ToolStatus::Running)],
            ..read()
        };
        let asks = Some("Which region?");
        for (s, p, stall, takes) in [
            (sess(Blocked, asks), read(), Question, true),
            (sess(Blocked, None), read(), Question, true),
            (sess(Done, None), read(), Offer, true),
            (sess(Done, None), read(), LooseEnds, true),
            // An open dialog, by the transcript or by Claude Code's word for it.
            (sess(Blocked, asks), open(), Question, false),
            (
                sess(Blocked, Some("answer: Which region?")),
                read(),
                Question,
                false,
            ),
            // A permission prompt, by any sign of it.
            (sess(Blocked, asks), read(), Permission, false),
            (sess(Blocked, asks), running(), Question, false),
            (
                sess(Blocked, Some("approve Bash: ls")),
                read(),
                Question,
                false,
            ),
            // At work, or not read.
            (sess(Working, asks), read(), Question, false),
            (sess(Working, None), read(), BuriedAsk, false),
            (sess(Blocked, asks), Peek::default(), Question, false),
        ] {
            let got = takes_a_message(&s, &p, stall);
            assert_eq!(got, takes, "{:?} {p:?} {stall:?}", s.info);
            // Only an open dialog is called one.
            let other = s.info.state == Working || !p.transcript;
            let want = match takes {
                true => Askable::Yes,
                false => Askable::No((!other).then_some(Refusal::Dialog)),
            };
            assert_eq!(askable(&s, &p, stall), want, "{:?} {p:?} {stall:?}", s.info);
        }
    }

    #[test]
    fn blocked_with_needs_is_a_question() {
        assert_eq!(
            suspect(&sess(Blocked, Some("Which region?"))),
            Some(StallKind::Question)
        );
    }

    #[test]
    fn blocked_without_needs_text_is_still_a_question() {
        assert_eq!(suspect(&sess(Blocked, None)), Some(StallKind::Question));
    }

    #[test]
    fn blocked_on_approval_is_permission() {
        assert_eq!(
            suspect(&sess(Blocked, Some("approve Bash: rm -rf build"))),
            Some(StallKind::Permission)
        );
    }

    /// Told apart by the tool: only `AskUserQuestion` opens a dialog, whatever its options say.
    #[test]
    fn a_dialog_is_no_permission_prompt() {
        let ask = "Do the new badges look right?";
        let mut open = peek(&["Here they are."]);
        open.tools = vec![tool(ToolStatus::Running)];
        open.question = Some(OpenQuestion {
            tool_use_id: "t".into(),
            questions: vec![pooltime_plugin::Question {
                question: ask.into(),
                header: None,
                multi_select: false,
                options: Vec::new(),
            }],
            ..OpenQuestion::default()
        });
        let dialog = "answer: Do the new badges look right? (Approve \u{b7} Reject)";
        let approve = "Approve the new badges?";
        assert_eq!(
            suspect(&sess(Blocked, Some(dialog))),
            Some(StallKind::Question)
        );
        for needs in [None, Some(dialog)] {
            let s = sess(Blocked, needs);
            assert_eq!(confirm(&s, &open), Some(StallKind::Question), "{needs:?}");
            assert_eq!(
                askable(&s, &open, StallKind::Question),
                Askable::No(Some(Refusal::Dialog))
            );
        }
        // By its own words alone, too.
        let mut own = open.clone();
        own.question.as_mut().unwrap().questions[0].question = approve.into();
        let s = sess(Blocked, Some(approve));
        assert_eq!(confirm(&s, &own), Some(StallKind::Question));
        assert!(prompts(dialog) && prompts(approve));
        // Another call of the same turn waits for approval.
        for needs in [
            "approve Bash: rm -rf build",
            "approve Bash: echo Do the new badges look right?",
        ] {
            let s = sess(Blocked, Some(needs));
            assert_eq!(confirm(&s, &open), Some(StallKind::Permission), "{needs}");
        }
        // Its dialog's words with no dialog there are a prompt's.
        let mut none = open.clone();
        none.question = None;
        assert_eq!(
            confirm(&sess(Blocked, Some(approve)), &none),
            Some(StallKind::Permission)
        );
    }

    #[test]
    fn a_dialog_is_about_a_question_where_they_share_what_they_say() {
        let of = |asked: &str, dialog: &str| {
            let q = pooltime_plugin::Question {
                question: dialog.into(),
                ..Default::default()
            };
            is_about(&[asked.into()], &[q])
        };
        for (asked, dialog) in [
            ("Which region?", "Which region now?"),
            (
                "Do you sign off the first sale badge?",
                "Is the sale badge approved?",
            ),
            ("Shall I go ahead?", "Shall I go ahead?"),
        ] {
            assert!(of(asked, dialog), "{asked} {dialog}");
        }
        for (asked, dialog) in [
            ("Which region?", "Who is told about the release?"),
            (
                "Do you sign off the first sale badge?",
                "Which shop branch is the first to go?",
            ),
            // Nothing says that it is the same.
            ("Which region?", "Which one do you prefer?"),
        ] {
            assert!(!of(asked, dialog), "{asked} {dialog}");
        }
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
            assert_eq!(
                suspect(&sess(Blocked, Some(needs))),
                Some(StallKind::Permission),
                "{needs}"
            );
        }
        for needs in ["Which region?", "Should I allow retries?", "Pick one"] {
            assert_eq!(
                suspect(&sess(Blocked, Some(needs))),
                Some(StallKind::Question),
                "{needs}"
            );
        }
    }

    #[test]
    fn a_running_tool_while_waiting_is_a_permission_but_an_open_question_is_not() {
        let mut waiting = sess(Blocked, Some("Claude is waiting"));
        waiting.info.status = Some(SessionStatus::Waiting);
        let mut p = peek(&["Running the tests."]);
        p.tools = vec![tool(ToolStatus::Ok), tool(ToolStatus::Running)];
        assert_eq!(confirm(&waiting, &p), Some(StallKind::Permission));
        assert_eq!(
            confirm(&sess(Blocked, None), &p),
            Some(StallKind::Permission)
        );

        // An AskUserQuestion is open: the pending tool is the question itself.
        let mut asking = p.clone();
        asking.question = Some(Default::default());
        assert_eq!(
            confirm(&sess(Blocked, Some("Which region?")), &asking),
            Some(StallKind::Question)
        );
        // The last tool finished: nothing is waiting on approval.
        let mut done_tool = p.clone();
        done_tool.tools = vec![tool(ToolStatus::Running), tool(ToolStatus::Ok)];
        assert_eq!(
            confirm(&sess(Blocked, Some("Which region?")), &done_tool),
            Some(StallKind::Question)
        );
        // No transcript: nothing to look at, so the state alone decides.
        let mut no_transcript = p;
        no_transcript.transcript = false;
        assert_eq!(
            confirm(&sess(Blocked, Some("Which region?")), &no_transcript),
            Some(StallKind::Question)
        );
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
            OFFER_LEADS,
            WAIT_VERBS,
            WAIT_WHEN,
            WAIT_AHEAD,
            WAIT_TARGETS,
            REMAINING_CUES,
        ] {
            for cue in list {
                assert_eq!(words(cue), *cue);
            }
        }
    }

    #[test]
    fn working_waiting_status_counts_as_needing_input() {
        let mut s = sess(Working, Some("Which region?"));
        s.info.status = Some(SessionStatus::Waiting);
        assert_eq!(suspect(&s), Some(StallKind::Question));
    }

    #[test]
    fn done_with_open_pr_or_background_work_is_loose_ends() {
        let mut open = sess(Done, None);
        open.info.pr = Some(PrBadge {
            number: 7,
            url: "https://example.com/pr/7".into(),
            state: "open".into(),
        });
        assert_eq!(suspect(&open), Some(StallKind::LooseEnds));

        let mut draft = sess(Done, None);
        draft.info.prs = vec![pr("merged"), pr("draft")];
        assert_eq!(suspect(&draft), Some(StallKind::LooseEnds));

        let mut listed = sess(Done, None);
        listed.info.prs = vec![pr("open")];
        assert_eq!(suspect(&listed), Some(StallKind::LooseEnds));

        assert_eq!(
            suspect(&activity(sess(Done, None), ActivityKind::Background)),
            Some(StallKind::LooseEnds)
        );
    }

    #[test]
    fn done_with_only_closed_or_merged_prs_is_not_a_stall() {
        let mut s = sess(Done, None);
        s.info.pr = Some(PrBadge {
            number: 7,
            url: String::new(),
            state: "merged".into(),
        });
        s.info.prs = vec![pr("merged"), pr("closed"), pr("")];
        assert_eq!(suspect(&s), None);
        assert_eq!(suspect(&sess(Done, None)), None);
    }

    #[test]
    fn done_with_wakeup_is_not_a_stall() {
        assert_eq!(
            suspect(&activity(sess(Done, None), ActivityKind::Scheduled)),
            None
        );
        let mut s = activity(sess(Done, None), ActivityKind::Scheduled);
        s.info.prs = vec![pr("open")];
        assert_eq!(
            suspect(&s),
            None,
            "a scheduled wake-up wins over an open PR"
        );
    }

    #[test]
    fn working_is_not_suspected_from_state() {
        assert_eq!(suspect(&sess(Working, Some("Which region?"))), None);
        assert_eq!(suspect(&sess(Working, None)), None);
        assert_eq!(suspect(&sess(SessionState::Failed, None)), None);
        assert_eq!(suspect(&sess(SessionState::Stopped, None)), None);
    }

    #[test]
    fn without_a_transcript_confirm_is_suspect() {
        let no_transcript = Peek {
            transcript: false,
            ..peek(&["Want me to also add the migration guard?"])
        };
        assert_eq!(confirm(&sess(Done, None), &no_transcript), None);
        assert_eq!(
            confirm(&sess(Blocked, Some("approve Bash: ls")), &no_transcript),
            Some(StallKind::Permission)
        );
        let mut open = sess(Done, None);
        open.info.prs = vec![pr("open")];
        assert_eq!(confirm(&open, &no_transcript), Some(StallKind::LooseEnds));
        assert_eq!(
            confirm(&sess(Working, None), &Peek::default()),
            None,
            "a default peek has no transcript"
        );
    }

    #[test]
    fn blocked_confirms_as_suspected_even_with_an_open_question() {
        let p = Peek {
            question: Some(Default::default()),
            ..peek(&["Choosing a region."])
        };
        assert_eq!(
            confirm(&sess(Blocked, Some("Which region?")), &p),
            Some(StallKind::Question)
        );
        assert_eq!(
            confirm(&sess(Blocked, Some("approve Bash: ls")), &peek(&["x"])),
            Some(StallKind::Permission)
        );
    }

    #[test]
    fn done_ending_on_offer_is_an_offer() {
        let p = peek(&[
            "Tests pass and the PR is up.",
            "Want me to also add the migration guard?",
        ]);
        assert_eq!(confirm(&sess(Done, None), &p), Some(StallKind::Offer));
    }

    #[test]
    fn offer_cues_are_case_insensitive_and_use_the_final_sentence() {
        for last in [
            "Done. SHOULD I open a PR?",
            "All green. Shall I merge it?",
            "Built it. Would you like a summary of the changes?",
            "Fixed. Do you want me to release it?",
            "**Want me to bump the version?**",
        ] {
            assert_eq!(
                confirm(&sess(Done, None), &peek(&[last])),
                Some(StallKind::Offer),
                "{last}"
            );
        }
        // An offer earlier in the text, followed by a closing statement, is not an offer.
        assert_eq!(
            confirm(
                &sess(Done, None),
                &peek(&["Want me to bump the version? I did it anyway. All done."])
            ),
            None
        );
        // A question that is not an offer.
        assert_eq!(
            confirm(&sess(Done, None), &peek(&["Why did it fail? Unknown."])),
            None
        );
    }

    #[test]
    fn offer_falls_back_to_last_text_when_nothing_was_said() {
        let p = Peek {
            last_text: Some("Shall I continue with the next module?".into()),
            transcript: true,
            ..Peek::default()
        };
        assert_eq!(confirm(&sess(Done, None), &p), Some(StallKind::Offer));
    }

    #[test]
    fn done_ending_on_a_statement_is_not_a_stall() {
        assert_eq!(
            confirm(&sess(Done, None), &peek(&["Merged and released v1.2."])),
            None
        );
        assert_eq!(confirm(&sess(Done, None), &peek(&[])), None);
    }

    /// `safe` may answer loose ends, a wait and a silent end by itself, and never a question.
    #[test]
    fn a_finished_sessions_question_outranks_the_kinds_that_may_be_answered() {
        const ASKS: &str = "Is this good to merge? If not, tell me what to change.";
        let done = sess(Done, None);
        assert_eq!(confirm(&done, &peek(&[ASKS])), Some(StallKind::Question));
        let mut open = sess(Done, None);
        open.info.prs = vec![pr("open")];
        assert_eq!(confirm(&open, &peek(&[ASKS])), Some(StallKind::Question));
        let armed = activity(sess(Done, None), ActivityKind::Background);
        assert_eq!(confirm(&armed, &peek(&[ASKS])), Some(StallKind::Question));
        let waits = format!("Waiting on CI. {ASKS}");
        assert_eq!(confirm(&done, &peek(&[&waits])), Some(StallKind::Question));
        let mut failed =
            peek(&["Still need to fix the lint errors. Should I go on? The rest is small."]);
        failed.tools = vec![tool(ToolStatus::Error)];
        assert_eq!(confirm(&done, &failed), Some(StallKind::Question));
        // One that wakes by itself goes on by itself.
        let wakes = activity(sess(Done, None), ActivityKind::Scheduled);
        assert_eq!(confirm(&wakes, &peek(&[ASKS])), None);
        // An offer at the very end is still one, and earlier messages are not the closing part.
        assert_eq!(
            confirm(&done, &peek(&["Built. Want me to merge it?"])),
            Some(StallKind::Offer)
        );
        assert_eq!(confirm(&done, &peek(&[ASKS, "Merged it."])), None);
    }

    #[test]
    fn done_waiting_on_ci_or_the_merge_queue_is_waiting() {
        for last in [
            "PR is up. Waiting on CI to go green.",
            "Pushed. I am waiting for the checks to finish.",
            "The PR is queued in the merge queue.",
            "Now we wait for CI to pass.",
            "Once the checks pass I can merge.",
            "Awaiting CI.",
        ] {
            assert_eq!(
                confirm(&sess(Done, None), &peek(&[last])),
                Some(StallKind::Waiting),
                "{last}"
            );
        }
    }

    #[test]
    fn once_or_until_wait_only_when_the_sentence_looks_ahead() {
        for last in [
            "Fixed the build once CI ran.",
            "Merged once CI was green.",
            "It failed until the checks were rerun.",
        ] {
            assert_eq!(confirm(&sess(Done, None), &peek(&[last])), None, "{last}");
        }
        for last in [
            "I'll merge once CI is green.",
            "Holding until the checks pass.",
            "Once CI finishes, then I tag it.",
        ] {
            assert_eq!(
                confirm(&sess(Done, None), &peek(&[last])),
                Some(StallKind::Waiting),
                "{last}"
            );
        }
    }

    #[test]
    fn an_idle_working_session_ending_on_an_offer_is_an_offer() {
        let p = peek(&["Tests pass.", "Want me to add the migration guard?"]);
        let idle = activity(sess(Working, None), ActivityKind::Idle);
        assert_eq!(confirm(&idle, &p), Some(StallKind::Offer));
        // Still running a turn: it may yet carry on, and the offer asks nothing of the reader.
        let active = activity(sess(Working, None), ActivityKind::Active);
        assert_eq!(confirm(&active, &p), None);
        assert_eq!(confirm(&sess(Working, None), &p), None);
        // Idle without an offer: a buried ask is still found, and plain text is nothing.
        let asked = peek(&["Done. Can you check the staging key? I'll wait."]);
        assert_eq!(confirm(&idle, &asked), Some(StallKind::BuriedAsk));
        assert_eq!(confirm(&idle, &peek(&["Done."])), None);
    }

    #[test]
    fn mentioning_ci_without_waiting_on_it_is_not_waiting() {
        for last in [
            "Removed the merge queue config.",
            "CI is green and the PR is merged.",
            "Fixed the checks script.",
        ] {
            assert_eq!(confirm(&sess(Done, None), &peek(&[last])), None, "{last}");
        }
    }

    #[test]
    fn a_background_session_waiting_on_ci_is_loose_ends_not_waiting() {
        let s = activity(sess(Done, None), ActivityKind::Background);
        assert_eq!(
            confirm(&s, &peek(&["Armed a watch. Waiting on CI to go green."])),
            Some(StallKind::LooseEnds)
        );
    }

    #[test]
    fn waiting_is_not_reported_when_a_wakeup_is_scheduled() {
        let s = activity(sess(Done, None), ActivityKind::Scheduled);
        assert_eq!(confirm(&s, &peek(&["Waiting on CI to go green."])), None);
    }

    #[test]
    fn done_after_a_failed_tool_with_work_left_is_a_silent_end() {
        let mut p = peek(&["The build failed. Still need to fix the lint errors."]);
        p.tools = vec![tool(ToolStatus::Ok), tool(ToolStatus::Error)];
        assert_eq!(confirm(&sess(Done, None), &p), Some(StallKind::SilentEnd));

        for last in [
            "Stopped here. Remaining: update the docs.",
            "Left to do: the migration.",
            "Next I will wire the route.",
            "TODO: handle the empty case.",
        ] {
            let mut p = peek(&[last]);
            p.tools = vec![tool(ToolStatus::Error)];
            assert_eq!(
                confirm(&sess(Done, None), &p),
                Some(StallKind::SilentEnd),
                "{last}"
            );
        }
    }

    #[test]
    fn remaining_work_is_listed_work() {
        let mut p = peek(&["Stopped. Remaining work: update the docs."]);
        p.tools = vec![tool(ToolStatus::Error)];
        assert_eq!(confirm(&sess(Done, None), &p), Some(StallKind::SilentEnd));
    }

    #[test]
    fn a_silent_end_needs_both_a_failed_last_tool_and_listed_work() {
        let mut ok_tool = peek(&["Still need to fix the lint errors."]);
        ok_tool.tools = vec![tool(ToolStatus::Error), tool(ToolStatus::Ok)];
        assert_eq!(confirm(&sess(Done, None), &ok_tool), None);

        let mut no_work = peek(&["The build failed."]);
        no_work.tools = vec![tool(ToolStatus::Error)];
        assert_eq!(confirm(&sess(Done, None), &no_work), None);

        let mut no_tools = peek(&["Still need to fix the lint errors."]);
        no_tools.tools = vec![];
        assert_eq!(confirm(&sess(Done, None), &no_tools), None);
    }

    #[test]
    fn a_bare_remaining_or_todo_is_not_listed_work() {
        for last in [
            "All remaining tests pass.",
            "Fixed the TODO comments.",
            "Nothing remaining to report.",
        ] {
            let mut p = peek(&[last]);
            p.tools = vec![tool(ToolStatus::Error)];
            assert_eq!(confirm(&sess(Done, None), &p), None, "{last}");
        }
    }

    #[test]
    fn done_with_wakeup_confirms_as_not_a_stall() {
        let s = activity(sess(Done, None), ActivityKind::Scheduled);
        assert_eq!(confirm(&s, &peek(&["Want me to continue?"])), None);
    }

    #[test]
    fn done_with_loose_ends_but_a_plain_last_text_stays_loose_ends() {
        let mut s = sess(Done, None);
        s.info.prs = vec![pr("open")];
        assert_eq!(
            confirm(&s, &peek(&["PR opened."])),
            Some(StallKind::LooseEnds)
        );
        // An offer outranks loose ends.
        assert_eq!(
            confirm(&s, &peek(&["PR opened. Want me to merge it?"])),
            Some(StallKind::Offer)
        );
    }

    #[test]
    fn working_text_with_a_buried_ask_is_a_buried_ask() {
        let p = peek(&[
            "Fixed the parser.",
            "Quick question for you: should the export include archived rows? I'll carry on with the UI meanwhile.",
        ]);
        assert_eq!(
            confirm(&sess(Working, None), &p),
            Some(StallKind::BuriedAsk)
        );
    }

    #[test]
    fn working_text_without_an_ask_is_not_a_stall() {
        let p = peek(&[
            "Fixed the parser.",
            "Why does this fail? Because the path is relative.",
        ]);
        assert_eq!(confirm(&sess(Working, None), &p), None);
        assert_eq!(confirm(&sess(Working, None), &peek(&[])), None);
    }

    #[test]
    fn working_but_waiting_for_input_confirms_as_a_question_not_a_buried_ask() {
        let mut s = sess(Working, Some("Which region?"));
        s.info.status = Some(SessionStatus::Waiting);
        let p = peek(&["Should I use the eu region? I'll wait."]);
        assert_eq!(confirm(&s, &p), Some(StallKind::Question));
    }

    #[test]
    fn stopped_sessions_do_not_produce_buried_asks() {
        let p = peek(&["Do you want the long form? Tell me."]);
        assert_eq!(confirm(&sess(SessionState::Stopped, None), &p), None);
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
            assert_eq!(
                confirm(&sess(Working, None), &peek(&[text])),
                None,
                "{text}"
            );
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

    #[test]
    fn fingerprint_changes_when_owner_or_session_moves() {
        let a = fingerprint(&sess(Blocked, Some("q")), &peek(&["x"]));
        assert_eq!(a, fingerprint(&sess(Blocked, Some("q")), &peek(&["x"])));
        assert_ne!(
            a,
            fingerprint(&sess(Blocked, Some("q")), &peek(&["x", "y"]))
        );
        assert_ne!(
            a,
            fingerprint(
                &sess(Blocked, Some("q")),
                &Peek {
                    last_user_at: Some(5),
                    ..peek(&["x"])
                }
            )
        );
        assert_ne!(a, fingerprint(&sess(Blocked, Some("other")), &peek(&["x"])));
        assert_ne!(a, fingerprint(&sess(Blocked, None), &peek(&["x"])));
        let mut other = sess(Blocked, Some("q"));
        other.info.session_id = "s2".into();
        assert_ne!(a, fingerprint(&other, &peek(&["x"])));
    }

    #[test]
    fn fingerprint_separates_said_entries_and_fields() {
        let s = sess(Blocked, Some("q"));
        assert_ne!(
            fingerprint(&s, &peek(&["ab"])),
            fingerprint(&s, &peek(&["a", "b"]))
        );
        assert_ne!(
            fingerprint(&s, &peek(&["a", ""])),
            fingerprint(&s, &peek(&["a"]))
        );
        // Text cannot slide between needs and said.
        assert_ne!(
            fingerprint(&sess(Blocked, Some("qx")), &peek(&["y"])),
            fingerprint(&sess(Blocked, Some("q")), &peek(&["xy"]))
        );
        // No needs differs from empty needs.
        assert_ne!(
            fingerprint(&sess(Blocked, None), &peek(&["a"])),
            fingerprint(&sess(Blocked, Some("")), &peek(&["a"]))
        );
    }

    #[test]
    fn a_buried_ask_is_fingerprinted_by_its_question() {
        let s = sess(Working, None);
        let ask = "Can you send the staging key?";
        let a = fingerprint_for(&s, &peek(&["Fixed it.", ask]), StallKind::BuriedAsk);
        // The session keeps talking; the question stands: the same stall.
        assert_eq!(
            a,
            fingerprint_for(
                &s,
                &peek(&["Fixed it.", ask, "Now on the UI.", "UI done."]),
                StallKind::BuriedAsk
            )
        );
        // A newer question, or the owner writing, is a new stall.
        assert_ne!(
            a,
            fingerprint_for(
                &s,
                &peek(&[ask, "Should I drop the old table?"]),
                StallKind::BuriedAsk
            )
        );
        assert_ne!(
            a,
            fingerprint_for(
                &s,
                &Peek {
                    last_user_at: Some(5),
                    ..peek(&["Fixed it.", ask])
                },
                StallKind::BuriedAsk
            )
        );
        let mut other = s.clone();
        other.info.session_id = "s2".into();
        assert_ne!(
            a,
            fingerprint_for(&other, &peek(&["Fixed it.", ask]), StallKind::BuriedAsk)
        );
        // Any other kind is the plain fingerprint.
        let p = peek(&["x"]);
        let b = sess(Blocked, Some("q"));
        assert_eq!(
            fingerprint_for(&b, &p, StallKind::Question),
            fingerprint(&b, &p)
        );
    }

    /// By the whole message and its time: the same last sentence elsewhere is another question.
    #[test]
    fn the_same_words_in_another_message_are_another_question() {
        let s = sess(Done, None);
        let print = |p: &Peek| fingerprint_for(&s, p, StallKind::Question);
        let (one, two) = (
            "PR #12 is up. Can I merge it?",
            "PR #13 is up. Can I merge it?",
        );
        assert_ne!(print(&peek(&[one])), print(&peek(&[one, two])));
        let at = |ats: &[u64]| Peek {
            said_ats: ats.iter().map(|t| Some(*t)).collect(),
            said_at: ats.last().copied(),
            ..peek(&vec!["Can I merge it?"; ats.len()])
        };
        assert_ne!(print(&at(&[1])), print(&at(&[1, 2])));
        // A reminder is no question of its own.
        let waits = Peek {
            said: vec![one.into(), "Still waiting for your go-ahead.".into()],
            said_ats: vec![Some(1), Some(2)],
            ..peek(&[])
        };
        let first = Peek {
            said: vec![one.into()],
            said_ats: vec![Some(1)],
            ..peek(&[])
        };
        assert_eq!(print(&waits), print(&first));
        assert_eq!(
            asking_message(Some(&s), &waits, StallKind::Question),
            Some((one, Some(1)))
        );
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

    /// With a dialog open, only that dialog's item stands, whatever the place.
    #[test]
    fn a_dialog_is_itself_and_nothing_else_stands_beside_it() {
        let ask = "Can you send the staging key?";
        let s = sess(Blocked, Some("answer: Go on? (A / B)"));
        let with = |id: &str, q: &str| Peek {
            question: Some(OpenQuestion {
                tool_use_id: id.into(),
                questions: vec![pooltime_plugin::Question {
                    question: q.into(),
                    ..Default::default()
                }],
                at: Some(5),
            }),
            ..peek(&[ask])
        };
        let of = |p: &Peek, k| (fingerprint_for(&s, p, k), place(&s, p, k));
        let one = with("t1", "Go on?");
        let (print, at) = of(&one, StallKind::Question);
        assert!(still_at(&s, &one, StallKind::Question, &print, Some(&at)));
        for other in [with("t2", "Go on?"), with("t2", "Drop it?"), peek(&[ask])] {
            assert!(!still_at(
                &s,
                &other,
                StallKind::Question,
                &print,
                Some(&at)
            ));
        }
        // Without an id, by all it says.
        let (bare, _) = of(&with("", "Go on?"), StallKind::Question);
        assert!(still_at(
            &s,
            &with("", "Go on?"),
            StallKind::Question,
            &bare,
            None
        ));
        assert!(!still_at(
            &s,
            &with("", "Drop it?"),
            StallKind::Question,
            &bare,
            None
        ));
        // The question in its text waits beside it, also where its place is just the same.
        let kind = StallKind::BuriedAsk;
        let (text, at) = of(&peek(&[ask]), kind);
        assert_eq!(at, place(&s, &one, kind));
        for was in [Some(at.as_str()), None] {
            let print = if was.is_some() { &text } else { &at };
            assert!(!still_at(&s, &one, kind, print, was));
            assert!(!still_at(&sess(Working, None), &one, kind, print, was));
        }
        assert_eq!(beside(&s, &one), Some(text));
        assert_eq!(beside(&s, &with("t1", ask)), None);
        // One that was left behind is not open.
        let gone = Peek {
            last_user_at: Some(9),
            ..one
        };
        assert!(open_dialog(&gone).is_none());
    }

    /// Words for a question in the text must not reach a permission prompt; words for the prompt
    /// name no dialog, as it has no id.
    #[test]
    fn a_permission_prompt_is_no_place_for_an_answer_to_a_question() {
        let kind = StallKind::BuriedAsk;
        let ask = "Can you send the staging key?";
        let text = Peek {
            said_ats: vec![Some(1)],
            ..peek(&[ask])
        };
        let running = Peek {
            tools: vec![tool(ToolStatus::Running)],
            ..text.clone()
        };
        let work = sess(Working, None);
        let (print, at) = (
            fingerprint_for(&work, &text, kind),
            place(&work, &text, kind),
        );
        for (s, p, there) in [
            (sess(Working, None), &running, true),
            (sess(Blocked, Some("Bash")), &running, false),
            (sess(Blocked, Some("approve Bash: ls")), &text, false),
        ] {
            assert_eq!(
                still_at(&s, p, kind, &print, Some(&at)),
                there,
                "{:?}",
                s.info
            );
            assert_eq!(expects(&s, p), there.then(String::new), "{:?}", s.info);
        }
        assert_eq!(expects(&sess(Blocked, Some("answer: Go on?")), &text), None);
        assert_eq!(expects(&work, &Peek::default()), None);
    }

    #[test]
    fn the_same_message_twice_is_two_questions_without_times_too() {
        let s = sess(Done, None);
        let ask = "Can I merge it?";
        let print = |p: &Peek| fingerprint_for(&s, p, StallKind::Question);
        assert_ne!(print(&peek(&[ask])), print(&peek(&[ask, ask])));
    }

    #[test]
    fn fingerprint_is_a_stable_hex_digest() {
        let fp = fingerprint(&sess(Blocked, Some("q")), &peek(&["x"]));
        assert_eq!(fp.len(), 64);
        assert!(fp.chars().all(|c| c.is_ascii_hexdigit()));
        // Stored in the db and compared across restarts: this value must never change.
        assert_eq!(
            fp,
            "4c6b3cfcf043f43210797ef824546f622f52a5826ab0dc55ce3f9d29665ca5b2"
        );
    }

    #[test]
    fn gate_waits_grace_and_resets_when_the_stall_changes() {
        let mut g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
        let t = Instant::now();
        assert!(!g.ripe("s", "k1", t));
        assert!(!g.ripe("s", "k1", t + Duration::from_secs(89)));
        assert!(g.ripe("s", "k1", t + Duration::from_secs(90)));
        assert!(!g.ripe("s", "k2", t + Duration::from_secs(91)));
        assert!(!g.ripe("s", "k2", t + Duration::from_secs(180)));
        assert!(g.ripe("s", "k2", t + Duration::from_secs(181)));
    }

    #[test]
    fn gate_tracks_sessions_separately() {
        let mut g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
        let t = Instant::now();
        assert!(!g.ripe("a", "k", t));
        assert!(!g.ripe("b", "k", t + Duration::from_secs(60)));
        assert!(g.ripe("a", "k", t + Duration::from_secs(90)));
        assert!(!g.ripe("b", "k", t + Duration::from_secs(90)));
    }

    #[test]
    fn forget_restarts_the_clock_and_frees_the_session() {
        let mut g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
        let t = Instant::now();
        assert!(!g.ripe("s", "k", t));
        assert!(g.ripe("s", "k", t + Duration::from_secs(100)));
        g.forget("s");
        // Seen anew: the clock starts at this call, not at `t`.
        assert!(!g.ripe("s", "k", t + Duration::from_secs(120)));
        assert!(g.ripe("s", "k", t + Duration::from_secs(210)));
        g.forget("never-seen");
    }

    #[test]
    fn owner_quiet_uses_the_latest_of_transcript_and_views() {
        let g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
        let now = 1_000_000_000;
        assert!(g.owner_quiet(Some(now - 601_000), None, now));
        assert!(!g.owner_quiet(Some(now - 601_000), Some(now - 60_000), now));
        assert!(g.owner_quiet(None, None, now));
    }

    #[test]
    fn owner_quiet_edges() {
        let g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
        let now = 1_000_000_000;
        assert!(
            g.owner_quiet(Some(now - 600_000), None, now),
            "exactly quiet"
        );
        assert!(!g.owner_quiet(Some(now - 599_999), None, now));
        assert!(g.owner_quiet(None, Some(now - 700_000), now));
        assert!(!g.owner_quiet(None, Some(now - 1), now));
        // A timestamp from the future (clock skew) counts as just now, never underflows.
        assert!(!g.owner_quiet(Some(now + 5_000), None, now));
    }

    #[test]
    fn a_question_put_again_knows_when_it_was_first_and_what_came_before() {
        let all = [
            "Which name do you want for the export? I can't tell.",
            "Should I also backfill the old rows?",
            "Rows are read.",
            "All done. Should I also backfill the old rows?",
        ];
        let p = Peek {
            said_ats: (1..=4).map(|n| Some(n * 10)).collect(),
            said_at: Some(40),
            ..peek(&all)
        };
        let again = asked_again(&p, all[3]);
        assert_eq!((again.times, again.first_at), (2, Some(20)));
        let earlier = "Which name do you want for the export?".to_owned();
        assert_eq!(again.earlier, [(10, earlier)]);
        // Once: nothing is said of it.
        let once = asked_again(&p, all[1]);
        assert_eq!((once.times, once.first_at), (0, None));
        assert_eq!(asked_again(&p, "Rows are read."), Again::default());
    }
}
