//! Stall detection: when a session is stuck waiting on the owner. Pure functions over fleet
//! state and a transcript peek, plus the grace gate that keeps the assistant from jumping in too
//! early. Everything is conservative: a missed cue only means no nudge. The one exception is
//! permission prompts, where a miss is the dangerous direction (a permission is always held, a
//! question can be answered), so those cues are wide.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use pooltime_plugin::{Peek, ToolStatus};
use sha2::{Digest, Sha256};

use super::closing::{closing_ask, is_reminder};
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
        && !needs.trim_start().starts_with("answer:")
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
        || needs.trim_start().starts_with("answer:");
    Askable::No(dialog.then_some(Refusal::Dialog))
}

/// The question sentences in the session's own text that are addressed to the owner. A question
/// is dropped when it has no cue for the reader, when a later sentence in its paragraph answers
/// it, or when the very next sentence is the session going to look for itself (unless the
/// question asks the reader outright).
pub fn owner_questions(said: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for text in said {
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
                found.push(sentence.to_string());
            }
        }
    }
    found
}

/// The questions a session put to the owner and went on from: those of its newest message that
/// asks one, however long ago that was, until the owner writes. (An older agent sends only the
/// latest messages.)
pub fn buried_questions(peek: &Peek) -> Vec<String> {
    match &peek.asks {
        Some(m) => owner_questions(std::slice::from_ref(&m.text)),
        None => owner_questions(&peek.said),
    }
}

/// The message a stall of `kind` is about and when it was written: the one that asks for a
/// buried ask, else the session's last.
pub fn asking_message<'a>(
    s: Option<&FleetSession>,
    peek: &'a Peek,
    kind: StallKind,
) -> Option<(&'a str, Option<u64>)> {
    let last = || Some((peek.said.last()?.as_str(), peek.said_at));
    if kind == StallKind::Question {
        return s.and_then(|s| standing(s, peek)).or_else(last);
    }
    if kind != StallKind::BuriedAsk {
        return last();
    }
    match &peek.asks {
        Some(m) => Some((&m.text, m.at)),
        None => {
            let asks = |m: &&String| !owner_questions(std::slice::from_ref(*m)).is_empty();
            Some((peek.said.iter().rfind(asks)?, None))
        }
    }
}

/// What a finished session asks the owner at its end ([`closing_ask`]): where that only says again
/// that it waits, the question it waits on.
pub fn closing_question(s: &FleetSession, peek: &Peek) -> Option<String> {
    if s.info.state != SessionState::Done {
        return None;
    }
    closing_ask(standing(s, peek)?.0).or_else(|| question_of(standing(s, peek)?.0))
}

/// The question in one message that makes it the same question wherever the session goes on to:
/// the last one put to the owner, else what it closes on.
fn question_of(message: &str) -> Option<String> {
    let mut asked = owner_questions(std::slice::from_ref(&message.to_owned()));
    asked.pop().or_else(|| closing_ask(message))
}

/// The message with the question the session stands on, and when it was written, where that is a
/// question in its text and no dialog or permission prompt.
fn standing<'a>(s: &FleetSession, peek: &'a Peek) -> Option<(&'a str, Option<u64>)> {
    let last = (last_text(peek)?, peek.said_at);
    match s.info.state {
        SessionState::Done if is_reminder(&closing_ask(last.0)?) => {
            Some(waited_on(peek).unwrap_or(last))
        }
        SessionState::Done => Some(last),
        SessionState::Working if activity_kind(s) == Some(ActivityKind::Idle) => {
            ends_on_offer(last.0).then_some(last)
        }
        SessionState::Blocked => {
            let needs = s.info.needs.as_deref().unwrap_or_default();
            let dialog = peek.question.is_some()
                || is_permission(Some(needs))
                || needs.trim_start().starts_with("answer:");
            let (said, needs) = (words(last.0), words(needs));
            let same = needs.is_empty() || has_cue(&said, &[needs.as_str()]);
            (!dialog && same && question_of(last.0).is_some()).then_some(last)
        }
        _ => None,
    }
}

/// The question an earlier message asked, for a session that only says that it waits.
fn waited_on(peek: &Peek) -> Option<(&str, Option<u64>)> {
    let earlier = peek.said.split_last()?.1;
    let asks = |m: &&String| question_of(m).is_some_and(|q| !is_reminder(&q));
    let kept = peek.asks.as_ref().map(|m| (m.text.as_str(), m.at));
    match earlier.iter().rfind(asks) {
        Some(m) => Some((m, kept.filter(|k| k.0 == m).and_then(|k| k.1))),
        None => kept.filter(|k| Some(k.0) != peek.said.last().map(String::as_str)),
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

/// [`fingerprint`] for a stall of `kind`. A question in the session's own text is the question
/// itself: the session id, its words and when the owner last wrote. So it is one stall while it
/// stands, whether the session works on, finishes on it, says again that it waits or is woken.
pub fn fingerprint_for(s: &FleetSession, peek: &Peek, kind: StallKind) -> String {
    match kind {
        StallKind::BuriedAsk => {
            question_print(&s.info.session_id, peek, buried_questions(peek).pop())
        }
        StallKind::Question | StallKind::Offer => {
            let asked = standing(s, peek).and_then(|(m, _)| question_of(m));
            match asked {
                Some(q) => question_print(&s.info.session_id, peek, Some(q)),
                None => fingerprint(s, peek),
            }
        }
        _ => fingerprint(s, peek),
    }
}

/// Whether a stall of `kind` with this fingerprint is where the session stands now: also one
/// filed before a question was its own fingerprint, and a question it works on from.
pub fn still_at(s: &FleetSession, peek: &Peek, kind: StallKind, print: &str) -> bool {
    fingerprint_for(s, peek, kind) == print
        || fingerprint(s, peek) == print
        || (goes_on(s) && asked_at_place(s, peek, print).is_some())
}

/// A session that may go on from a question of its own: at work, or with a wake-up to come.
pub fn goes_on(s: &FleetSession) -> bool {
    s.info.state == SessionState::Working
        || (s.info.state == SessionState::Done && activity_kind(s) == Some(ActivityKind::Scheduled))
}

/// Where in `said` the newest message stands that asks the question with this fingerprint: 0 for
/// one from before all of them, else its place counted from 1.
pub fn asked_at_place(s: &FleetSession, peek: &Peek, print: &str) -> Option<usize> {
    let is = |m: &str| {
        question_of(m).is_some_and(|q| question_print(&s.info.session_id, peek, Some(q)) == print)
    };
    let place = peek.said.iter().rposition(|m| is(m)).map(|n| n + 1);
    place.or_else(|| peek.asks.as_ref().filter(|m| is(&m.text)).map(|_| 0))
}

/// The fingerprint of a question in the session's text, since the owner last wrote. One asked
/// again after the assistant asked for what it lacked is another.
fn question_print(sid: &str, peek: &Peek, question: Option<String>) -> String {
    let mut h = Sha256::new();
    h.update(b"buried_ask\0");
    put_str(&mut h, sid);
    match &question {
        Some(q) => {
            h.update([1]);
            put_str(&mut h, q);
        }
        None => h.update([0]),
    }
    match peek.last_user_at {
        Some(at) => {
            h.update([1]);
            h.update(at.to_le_bytes());
        }
        None => h.update([0]),
    }
    if let Some(at) = peek.asked_at {
        h.update([2]);
        h.update(at.to_le_bytes());
    }
    hex::encode(h.finalize())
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

/// Wide on purpose: a permission prompt taken for a question could be answered by the assistant.
fn is_permission(needs: Option<&str>) -> bool {
    let Some(needs) = needs else { return false };
    let needs = words(needs);
    has_cue(&needs, PERMISSION_CUES) || starts_with_cue(&needs, PERMISSION_LEADS)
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

/// The session's latest words: the last of `said`, else `last_text`.
fn last_text(peek: &Peek) -> Option<&str> {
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
        assert_ne!(
            fingerprint_for(&b, &p, StallKind::BuriedAsk),
            fingerprint(&b, &p)
        );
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
}
