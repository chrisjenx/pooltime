//! The assistant in `pooltime view`: what the server's `/fleet/v1/assistant` routes answer, the
//! Assistant mode's state, keys and screen, the small additions to the session list, and the
//! text of `pooltime view assistant`.
//!
//! Everything here is inert unless the server has the assistant on ([`App::assistant_on`]): no
//! request is made and the list renders as it always did.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

mod brief;
pub(super) mod rich;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use pooltime_plugin::Peek;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde::Deserialize;

use super::app::{Action, App};
use super::input::Input;
use super::model::{age, counts_for, pad, truncate, ProfileFilter, ViewMode};
use super::ui::{safe_url, tone_color, AMBER, DARK_GREY, GREEN, GREY, LAVENDER, RED};
use crate::config::{Care, Level};
use crate::fleet::proto::{server_capability, ActivityKind, FleetSession, PrInfo, Snapshot};
use crate::fleet::server::assistant::stall::waiting_sentence;
use brief::{Brief, BriefIn, Rec};
use rich::{CardLines, Linker};

/// Undo is only for a reply the assistant sent ("that was wrong" and `k` also for a
/// would-reply).
const SENT_KINDS: [&str; 2] = ["handled", "guessed"];
/// A session the assistant answered this recently says so in the list.
const ANSWERED_FOR: Duration = Duration::from_secs(10 * 60);
/// How long a failed fetch waits before the next try: in the mode, where it is shown, and
/// elsewhere, where it is not.
const RETRY_SHOWN: Duration = Duration::from_secs(5);
const RETRY_QUIET: Duration = Duration::from_secs(30);
/// After the row under the cursor vanished and the cursor landed on a neighbour, keys that act
/// at once ignore this long (unless the cursor is moved), so a key meant for the old row never
/// lands on the new one.
const DISPLACED_FOR: Duration = Duration::from_millis(1500);
/// How many of the session's latest lines the card shows, and how many activity lines and
/// transcript entries it asks for (tool calls take entries, so it asks for more of those).
const CARD_RECENT: usize = 5;
pub const CARD_RECENT_FETCH: usize = 8;
pub const CARD_TRANSCRIPT_FETCH: u32 = 40;
/// An agree (`tab`) this soon after the card opened is dropped: a double press on the list
/// can't agree.
const AGREE_AFTER: Duration = Duration::from_millis(400);
/// The card is laid out no wider than this, however wide the terminal: prose stays readable.
pub(super) const CARD_WIDTH: usize = 120;
/// Where the brief's text starts, after its labels (`Going on`, `Needs you`, …).
const LABEL_W: usize = 13;
/// What stands in the card for text the profile does not keep.
const NOT_KEPT: &str = "(text isn't kept for this profile)";
const LEVEL_WIDTH: usize = 9;
const CARE_WIDTH: usize = 7;
const AGE_WIDTH: usize = 4;
/// The levels in the order `l` steps through them.
const LEVELS: [Level; 5] = [
    Level::Off,
    Level::Watch,
    Level::Shadow,
    Level::Safe,
    Level::Autopilot,
];
const CARES: [Care; 3] = [Care::Strict, Care::Normal, Care::Relaxed];

// ---- what the routes answer (the parts the view uses) ----

/// One item of `GET /fleet/v1/assistant` (the server's store `Item`, read leniently).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AItem {
    pub id: i64,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub name: String,
    pub level: Level,
    pub care: Care,
    /// `held`, `handled`, `guessed`, `would_reply` or `would_hold`.
    pub kind: String,
    #[serde(default)]
    pub stall: String,
    #[serde(default)]
    pub question: Option<String>,
    /// What was sent, or would have been.
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub resolution: Option<String>,
    /// Whether the item's profile keeps the session's text; when not, the text fields are what
    /// the server still had in memory (or none).
    #[serde(default = "yes")]
    pub text_stored: bool,
    #[serde(default)]
    pub suggested_answers: Vec<String>,
    /// Why it came to the owner (or was handled as it was).
    #[serde(default)]
    pub reason: String,
    /// A decision that is always the owner's (a hard limit or a permission prompt).
    #[serde(default)]
    pub always_ask: bool,
    /// How sure the judge was: `high`, `medium` or `low`.
    #[serde(default)]
    pub confidence: Option<String>,
    /// The judge's brief for the owner (a newer server and agent; else the rule of thumb).
    /// Boxed: most items have none.
    #[serde(default)]
    pub brief: Option<Box<crate::fleet::proto::ItemBrief>>,
    /// What the owner did with the last like items (a newer server; open items only).
    #[serde(default)]
    pub habit: Option<Habit>,
}

/// What the owner did with the last like items: same profile, project, kind of stall and
/// to-check flag, within 60 days.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Habit {
    #[serde(default)]
    pub of: u32,
    #[serde(default)]
    pub dismissed: u32,
    #[serde(default)]
    pub answered: u32,
    #[serde(default)]
    pub top_reply: Option<String>,
    #[serde(default)]
    pub top_count: u32,
}

fn yes() -> bool {
    true
}

/// One line of `GET /fleet/v1/assistant/activity` (the parts the card uses).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Act {
    pub at: u64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub item_id: Option<i64>,
    #[serde(default)]
    pub by_owner: bool,
}

/// Who said a line of the card's Recent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    You,
    Session,
    /// A reply the assistant sent (the server tags it: `by_assistant`).
    Assistant,
}

/// A line of the session's own conversation, for the card's Recent.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    /// Unix milliseconds, when the transcript says.
    pub at: Option<u64>,
    pub who: Who,
    pub text: String,
}

/// The lines of a transcript page the card shows, oldest first: the owner's messages and the
/// session's text. Tool calls and results, thinking, subagents, compactions and rows the user
/// did not type are left out.
pub fn said_lines(page: &crate::fleet::transcript::TranscriptPage) -> Vec<Said> {
    use crate::fleet::transcript::Block;
    use time::format_description::well_known::Rfc3339;
    page.entries
        .iter()
        .filter(|e| e.agent_id.is_none() && !e.meta && !e.compact_summary && e.compact.is_none())
        .filter_map(|e| {
            let who = match e.role.as_str() {
                "user" if e.by_assistant => Who::Assistant,
                "user" => Who::You,
                "assistant" => Who::Session,
                _ => return None,
            };
            let text = e
                .blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            // Kept as written (the card shows the line it is about in full); Recent puts each
            // on one line.
            let text = text.trim().to_owned();
            if text.is_empty() {
                return None;
            }
            let at =
                e.at.as_deref()
                    .and_then(|t| time::OffsetDateTime::parse(t, &Rfc3339).ok())
                    .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as u64);
            Some(Said { at, who, text })
        })
        .collect()
}

/// What the card's own fetch brought back: the item as `GET items/{id}` has it now (a live
/// question for an item whose text isn't kept) and the session's latest activity. The tail of
/// its conversation comes on its own ([`App::assistant_card_transcript`]), so a slow machine
/// doesn't hold the rest up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardFetched {
    pub id: i64,
    pub item: Option<AItem>,
    /// Newest first, as the route gives it.
    pub recent: Vec<Act>,
}

/// What the event loop is asked to fetch for an open card ([`App::assistant_card_wanted`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardRequest {
    pub id: i64,
    pub session_id: String,
    pub profile: Option<String>,
    /// The machine the session shows on, for its transcript.
    pub machine: Option<String>,
    /// Whether to read the session's peek (not for a reply already sent: the card doesn't use
    /// it there).
    pub peek: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Budget {
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub used_share: Option<f64>,
    #[serde(default)]
    pub allowance: f64,
    /// `ok` or `paused`.
    #[serde(default)]
    pub state: String,
}

/// `GET /fleet/v1/assistant`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Overview {
    pub paused: bool,
    pub needs_you: Vec<AItem>,
    pub to_check: Vec<AItem>,
    pub handled: Vec<AItem>,
    pub judging: Vec<String>,
    pub budgets: Vec<Budget>,
    /// Each online session's levels (a newer server; empty from an older one).
    pub sessions: BTreeMap<String, SessionLevels>,
}

/// A session's level in effect, its own stored level (none when it inherits) and its profile's
/// cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct SessionLevels {
    pub level: Level,
    #[serde(default)]
    pub stored: Option<Level>,
    #[serde(default)]
    pub max_level: Option<Level>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Figures {
    pub shadow_matched: u32,
    pub shadow_differed: u32,
    pub sent: u32,
    /// Sent replies the owner confirmed (a newer server; an older one counted any left alone).
    pub kept: u32,
    pub undone: u32,
    pub wrong: u32,
    /// Sent replies nobody has reviewed yet (a newer server).
    pub unreviewed: u32,
}

/// A change of level the track record argues for: `{"raise": "safe"}` or `{"lower": "shadow"}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Suggest {
    Raise(Level),
    Lower(Level),
}

/// One project of `GET /fleet/v1/assistant/projects`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ProjectRow {
    pub profile: String,
    pub project: String,
    /// The level in effect (capped by the profile's `max_level`).
    pub level: Level,
    pub care: Care,
    /// The project's own level as stored, which may be above the cap (a newer server; none
    /// when it has no level of its own).
    #[serde(default)]
    pub stored_level: Option<Level>,
    /// The profile's cap (a newer server).
    #[serde(default)]
    pub max_level: Option<Level>,
    #[serde(default)]
    pub figures: Figures,
    #[serde(default)]
    pub suggestion: Option<Suggest>,
}

/// What a fetch brought back.
#[derive(Clone, Debug, PartialEq)]
pub struct Fetched {
    /// The brief's version it was asked at.
    pub version: u64,
    /// The request's number ([`Request::seq`]).
    pub seq: u64,
    /// The profile it was asked for; `None` is every profile.
    pub profile: Option<String>,
    pub overview: Overview,
    /// Left out when the fetch was for a list mode's header only.
    pub projects: Option<Vec<ProjectRow>>,
}

/// What the event loop is asked to fetch ([`App::assistant_wanted`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub version: u64,
    /// Counts the requests handed out: a setting the server stored shows in a fetch asked
    /// after that ([`App::assistant_setting_stored`]).
    pub seq: u64,
    pub profile: Option<String>,
    pub projects: bool,
    pub since: u64,
}

/// What a level or care setting applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Project { profile: String, project: String },
    Session(String),
}

// ---- the mode's state ----

/// A row the cursor can rest on, by identity (so a refresh keeps it).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Sel {
    Item(i64),
    Project(String, String),
    Handled,
}

/// What the bottom input line is being used for in the mode, apart from an open card's reply
/// line: a "that was wrong" note.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Compose {
    id: i64,
    label: String,
    /// The card's reply line as it was when the note started: back on the line when the note
    /// ends, sent or not.
    kept: String,
}

/// The footer's picker for a level or a care: nothing is sent until `enter`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Picker {
    scope: Scope,
    /// What the footer names: the project, or "project · session".
    label: String,
    /// `Some(cap)` for a level (values above the cap can't be picked), `None` for a care.
    cap: Option<Level>,
    /// Where it stands, in [`LEVELS`] or [`CARES`].
    at: usize,
    /// Where it stood when opened: what the footer calls "Now".
    was: usize,
}

impl Picker {
    fn len(&self) -> usize {
        if self.cap.is_some() {
            LEVELS.len()
        } else {
            CARES.len()
        }
    }

    fn allowed(&self, at: usize) -> bool {
        self.cap.is_none_or(|cap| LEVELS[at] <= cap)
    }

    /// One step left or right, past the values above the cap, wrapping.
    fn step(&mut self, delta: isize) {
        let n = self.len() as isize;
        let mut at = self.at as isize;
        for _ in 0..n {
            at = (at + delta).rem_euclid(n);
            if self.allowed(at as usize) {
                break;
            }
        }
        self.at = at as usize;
    }
}

/// An answer that waits for `y`: one the server wanted a second thought about (a 409 that
/// `force` overrides), or an agreed reply to an always-ask item (the risk named).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Confirm {
    id: i64,
    /// "project · session", so the prompt says which answer it is.
    label: String,
    text: String,
    reason: String,
    /// `y` sends with `force` (past the server's 409).
    force: bool,
    /// The always-ask risk the prompt names ("deletes data"), for an agreed reply.
    risk: Option<String>,
}

#[derive(Default)]
pub struct State {
    pub overview: Option<Overview>,
    /// The Projects rows as shown: as fetched, with the settings sent and not yet fetched.
    pub projects: Vec<ProjectRow>,
    /// The Projects rows as last fetched.
    fetched_projects: Vec<ProjectRow>,
    /// "Handled since": what the handled count and its clock time start from.
    pub since: u64,
    /// Whether the assistant was on at some point (so `since` is worth saving).
    pub seen: bool,
    /// (version, profile, with projects) of the last answer.
    fetched: Option<(u64, Option<String>, bool)>,
    in_flight: bool,
    retry_at: Option<Instant>,
    sel: Option<Sel>,
    idx: usize,
    handled_open: bool,
    compose: Option<Compose>,
    /// What is typed for a reply or a "wrong" note: its own, so the list's prompt draft (and
    /// its yank slot) are never touched.
    pub draft: Input,
    confirm: Option<Confirm>,
    /// Until when keys that act at once are ignored ([`DISPLACED_FOR`]).
    guard_until: Option<Instant>,
    /// Sessions the owner took over, as the server last said.
    driving: HashSet<String>,
    /// The item card that is open (it reuses [`State::draft`] as its reply line).
    card: Option<Card>,
    /// Settings sent from the picker that no fetch has shown yet, one per PUT, oldest first:
    /// the Projects rows, an open card and the next `l`, `L` or `c` show them in place of what
    /// was last fetched.
    sent: Vec<Sent>,
    /// Requests handed out so far ([`Request::seq`]).
    asked: u64,
    /// Fetch again whatever the brief's version says: a setting was stored, or failed.
    refetch: bool,
    /// The level or care picker open in the footer.
    picker: Option<Picker>,
    /// The item `x` just dismissed: `u` as the next key brings it back.
    dismissed: Option<i64>,
    /// What the last setting stored did, in the footer until the next key in the mode.
    said: Option<String>,
    /// What a waiting item's session said it waits on, as the item's card's peek found it:
    /// its row says so too. By item, so a newer item of the session starts afresh.
    waits_on: HashMap<i64, &'static str>,
    /// The clock keys and footers read the time by in tests (a frame is drawn at a fixed time).
    #[cfg(test)]
    pub clock: Option<u64>,
}

/// One PUT of a level or care for a scope (see [`State::sent`]).
#[derive(Clone, Debug, PartialEq)]
struct Sent {
    scope: Scope,
    /// What the picker named: the project, or "project · session".
    label: String,
    level: Option<Level>,
    care: Option<Care>,
    /// What the picker opened on, for "(was watch)".
    was_level: Option<Level>,
    was_care: Option<Care>,
    /// The level in effect when it was sent: a level sent above it looks again at what is
    /// listed (the server does, [`App::assistant_setting_said`]).
    was_effective: Option<Level>,
    /// The server stored it: the first fetch with projects numbered this or later shows it.
    /// `None` while the PUT is out.
    shown_from: Option<u64>,
}

impl Sent {
    /// Whether this is the PUT out for `scope` with `level` and `care`. Its answer is matched
    /// by what it sent: one from a PUT whose entry is gone finds nothing, or an identical PUT,
    /// where marking either is the same.
    fn is_out(&self, scope: &Scope, level: Option<Level>, care: Option<Care>) -> bool {
        self.shown_from.is_none()
            && self.scope == *scope
            && self.level == level
            && self.care == care
    }
}

/// An open item card: which item, and what its own fetch brought.
#[derive(Clone, Debug, PartialEq)]
struct Card {
    id: i64,
    /// The item as `GET items/{id}` has it now (see [`CardFetched`]).
    fetched: Option<AItem>,
    /// The session's latest activity, newest first.
    recent: Vec<Act>,
    /// The tail of the session's conversation, oldest first (see [`CardFetched::transcript`]).
    transcript: Option<Vec<Said>>,
    /// The session as its machine reads it now: its open question with the options and their
    /// descriptions, and its latest message. `None` until it lands, or when it couldn't be read.
    peek: Option<Peek>,
    /// Whether the card's fetch was handed out.
    requested: bool,
    /// Writing: every key is text for the reply line (`space`, a number or `r` starts it, `esc`
    /// ends it and keeps what is typed). Reading otherwise: letters are commands, and nothing
    /// typed goes to the session.
    typing: bool,
    /// How many lines of the body are scrolled off the top (short terminals).
    scroll: usize,
    /// When it opened from the list: an agree this soon after is dropped ([`AGREE_AFTER`]).
    opened: Option<Instant>,
    /// The recommended reply `tab` put on the reply line: `esc` takes it back off while it is
    /// as it was put.
    agreed: Option<String>,
    /// What sending the agreed reply would do, when the card said to ask first, as it was
    /// when `tab` put it there: a brief that changes before `enter` doesn't drop the question.
    agreed_confirm: Option<String>,
}

impl Card {
    fn new(id: i64, typing: bool) -> Card {
        Card {
            id,
            fetched: None,
            recent: Vec::new(),
            transcript: None,
            peek: None,
            requested: false,
            typing,
            scroll: 0,
            opened: None,
            agreed: None,
            agreed_confirm: None,
        }
    }

    /// Whether the reply line holds the agreed reply, as it was put there.
    fn agreed_on(&self, draft: &str) -> bool {
        self.agreed.as_deref().is_some_and(|a| a == draft)
    }
}

impl State {
    /// The level last sent for `scope` that no fetch has shown yet.
    fn sent_level(&self, scope: &Scope) -> Option<Level> {
        self.sent
            .iter()
            .rev()
            .filter(|s| s.scope == *scope)
            .find_map(|s| s.level)
    }

    /// [`State::sent_level`] once the server stored it: items show a level only then (the
    /// project's row shows it on its way).
    fn stored_level(&self, scope: &Scope) -> Option<Level> {
        self.sent
            .iter()
            .rev()
            .filter(|s| s.scope == *scope && s.shown_from.is_some())
            .find_map(|s| s.level)
    }

    /// Whether a level sent for `scope` is still on its way.
    fn level_out(&self, scope: &Scope) -> bool {
        self.sent
            .iter()
            .any(|s| s.scope == *scope && s.level.is_some() && s.shown_from.is_none())
    }

    /// The care last sent for `scope` that no fetch has shown yet.
    fn sent_care(&self, scope: &Scope) -> Option<Care> {
        self.sent
            .iter()
            .rev()
            .filter(|s| s.scope == *scope)
            .find_map(|s| s.care)
    }

    /// Note a setting being sent, and show it in its project's row at once.
    fn send(&mut self, sent: Sent) {
        self.sent.push(sent);
        self.show_sent();
    }

    /// The Projects rows as the settings sent make them: a project's level is stored as sent
    /// and in effect up to its profile's cap (the pause shows when drawn), as the server does.
    fn show_sent(&mut self) {
        self.projects = self.fetched_projects.clone();
        for s in &self.sent {
            let Scope::Project { profile, project } = &s.scope else {
                continue;
            };
            let Some(p) = self
                .projects
                .iter_mut()
                .find(|p| p.profile == *profile && p.project == *project)
            else {
                continue;
            };
            if let Some(l) = s.level {
                p.stored_level = Some(l);
                p.level = p.max_level.map_or(l, |max| l.min(max));
            }
            if let Some(c) = s.care {
                p.care = c;
            }
        }
    }

    /// Forget everything fetched, as when the server turns the assistant off.
    pub fn reset(&mut self) {
        *self = State {
            since: self.since,
            seen: self.seen,
            // Request numbers only grow: an answer to one asked before is never taken for one
            // asked after.
            asked: self.asked,
            #[cfg(test)]
            clock: self.clock,
            ..State::default()
        };
    }

    /// A newer status line: what the last setting did no longer shows.
    pub(super) fn said_yields(&mut self) {
        self.said = None;
    }

    /// Leaving the mode: nothing typed or asked carries over.
    pub fn leave(&mut self) {
        self.picker = None;
        self.said = None;
        self.card = None;
        self.compose = None;
        self.confirm = None;
        self.draft.clear();
        self.guard_until = None;
    }

    /// A confirmation to send anyway is waiting for `y` or `n`.
    pub fn confirming(&self) -> bool {
        self.confirm.is_some()
    }

    /// What the footer says in the mode while something is being asked or written, if anything:
    /// each names the item it is for.
    fn prompt(&self) -> Option<String> {
        if let Some(c) = &self.confirm {
            if let Some(risk) = &c.risk {
                return Some(format!(
                    "{risk}: send \"{}\"? y send · n cancel",
                    one_line(&c.text)
                ));
            }
            return Some(format!(
                "{}: {}. Send anyway? y send · n cancel",
                c.label, c.reason
            ));
        }
        if let Some(c) = &self.compose {
            return Some(format!(
                "{}: enter to mark it wrong · esc to cancel",
                c.label
            ));
        }
        if self.writing() {
            let label = self
                .card_item()
                .map_or_else(|| "that item".into(), |i| item_label(&i));
            if self
                .card
                .as_ref()
                .is_some_and(|c| c.agreed_on(&self.draft.text))
            {
                return Some(format!(
                    "to {label} · enter send · esc don't send · type to change it"
                ));
            }
            return Some(format!(
                "writing to {label} · enter send · esc stop writing"
            ));
        }
        None
    }

    /// The input line's hint while a question, a note or a card is open, if any. `open`: what
    /// the card's session has open now; `rec`: what the card recommends.
    fn hint(&self, open: Option<&Open>, b: Option<&Brief>) -> Option<String> {
        // `tab` steps the footer's picker while it is open: no "tab to …" then.
        let rec = b.map(|b| &b.rec).filter(|_| self.picker.is_none());
        if let Some(c) = &self.confirm {
            // The reply that is waiting for `y`, so it is plain what would be sent.
            return Some(one_line(&c.text));
        }
        if let Some(c) = &self.compose {
            return Some(format!("what was wrong with {}? (optional)", c.label));
        }
        self.card.as_ref()?;
        let item = self.card_item();
        if self.writing() {
            let label = item.as_ref().map_or_else(|| "that item".into(), item_label);
            return Some(format!("reply to {label}"));
        }
        let Some(i) = item else {
            return Some("esc to go back".into());
        };
        let (list, source) = self.card_picks(&i, open, b);
        match rec {
            Some(Rec::Say(_)) => {
                return Some(match list.len() {
                    0 | 1 => "tab to agree · space to write your own".into(),
                    n => format!("tab to agree · 1-{n} to pick another · space to write your own"),
                })
            }
            Some(Rec::Open) => {
                return Some("tab to open the session and allow or deny · space to write".into())
            }
            Some(Rec::TakeOff) => {
                return Some("tab to take it off the list · space to write your own".into())
            }
            Some(Rec::Leave(_)) => {
                return Some("tab to leave it for now · space to write your own".into())
            }
            Some(Rec::Keep) => {
                return Some(
                    "tab to keep it · u to undo · w that was wrong · space to write a follow-up"
                        .into(),
                )
            }
            Some(Rec::NoLean(_)) | None => {}
        }
        if sent_and_open(&i) {
            return Some("k keep · u undo · w that was wrong · space to write a follow-up".into());
        }
        if source != Source::ReadyMade && !list.is_empty() {
            return Some(match list.len() {
                1 => "space to write · 1 to pick the answer".into(),
                n => format!("space to write · 1-{n} to pick an answer"),
            });
        }
        let base = match i.stall.as_str() {
            "permission" => "→ to open the session and allow or deny · space to write",
            "offer" | "silent_end" | "waiting" => "space to tell the session what to do next",
            _ if plain_loose_end(&i) => "space to tell the session what to do next",
            _ => "space to write your answer",
        };
        Some(match list.len() {
            0 => base.to_owned(),
            1 => format!("{base} · 1 for the ready-made reply"),
            n => format!("{base} · 1-{n} for a ready-made reply"),
        })
    }

    /// What the card's footer says while reading: its keys, `tab` first when it acts on what
    /// is recommended, the review keys only for a reply that was sent or would have been.
    /// `open`: what the card's session has open now; `level`: the level its session runs at
    /// now; `rec`: what the card recommends.
    fn card_hint(
        &self,
        open: Option<&Open>,
        level: Option<Level>,
        b: Option<&Brief>,
    ) -> Option<String> {
        let rec = b.map(|b| &b.rec);
        self.card.as_ref()?;
        let item = self.card_item();
        let driving = item
            .as_ref()
            .is_some_and(|i| self.driving.contains(&i.session_id));
        let take = if driving {
            "t hand back"
        } else {
            "t take over"
        };
        let typed = !self.draft.is_empty();
        let mut keys: Vec<String> = Vec::new();
        match &item {
            Some(i) if sent_and_open(i) => {
                if !typed {
                    keys.push("tab keep".into());
                }
                keys.extend(["u undo", "w wrong", "space write", "→ open", take].map(String::from));
            }
            // A permission prompt is allowed or denied in the session: opening it leads.
            Some(i) if i.stall == "permission" => {
                keys.push(if typed { "→ open" } else { "tab open" }.into());
                keys.extend(["space write", take, "x off the list"].map(String::from));
            }
            // One order and one name for every other card: tab, picks, space, b, →, t, l, the
            // review keys, x.
            Some(i) => {
                if !typed && rec.is_some_and(Rec::acts) {
                    keys.push("tab agree".into());
                }
                match self.card_picks(i, open, b).0.len() {
                    0 => {}
                    1 => keys.push("1 pick".into()),
                    n => keys.push(format!("1-{n} pick")),
                }
                keys.push("space write".into());
                if open.is_some_and(|o| o.url().is_some()) {
                    keys.push("b open PR".into());
                }
                keys.push("→ open".into());
                keys.push(take.into());
                if level == Some(Level::Watch)
                    && !i.project.is_empty()
                    && self.sel == Some(Sel::Item(i.id))
                {
                    // The level line points here: raising the project gets the judge's brief.
                    keys.push("l level".into());
                }
                if reviewable(i) {
                    keys.push("k right".into());
                    keys.push("w wrong".into());
                }
                if !SENT_KINDS.contains(&i.kind.as_str()) {
                    keys.push("x off the list".into());
                }
            }
            None => {}
        }
        if typed {
            keys.insert(0, "enter to keep writing".into());
        }
        keys.push("← back".into());
        Some(keys.join(" · "))
    }

    /// [`picks`] for the open card's item, with the reply its brief `b` recommends
    /// ([`with_rec`]).
    fn card_picks(
        &self,
        i: &AItem,
        open: Option<&Open>,
        b: Option<&Brief>,
    ) -> (Vec<String>, Source) {
        let (list, source) = picks(i, self.card.as_ref().and_then(|c| c.peek.as_ref()), open);
        (with_rec(list, source, b), source)
    }

    /// Whether a reply is being written: on the card, or a "wrong" note.
    pub fn writing(&self) -> bool {
        self.compose.is_some() || self.card.as_ref().is_some_and(|c| c.typing)
    }

    /// Whether the input line is in use for a reply or a "wrong" note.
    pub fn composing(&self) -> bool {
        self.writing()
    }

    /// Whether the input line takes text: a reply or note from the list, or the card's reply
    /// line.
    pub fn replying(&self) -> bool {
        self.compose.is_some() || self.card.is_some()
    }

    /// Whether the owner has something typed that a late question must not take over.
    fn typed_over(&self) -> bool {
        self.compose.is_some() || (self.card.is_some() && !self.draft.is_empty())
    }

    /// Whether an item card is open.
    pub fn card_open(&self) -> bool {
        self.card.is_some()
    }

    /// How far the card's body is scrolled.
    pub fn card_scroll(&self) -> usize {
        self.card.as_ref().map_or(0, |c| c.scroll)
    }

    /// The card's item as the lists have it now, with what the card's own fetch adds (the live
    /// question of an item whose text isn't kept). `None` once the item is no longer listed:
    /// answered, dismissed or replaced.
    fn card_item(&self) -> Option<AItem> {
        let card = self.card.as_ref()?;
        let Some(ov) = &self.overview else {
            return card.fetched.clone();
        };
        let mut item = ov
            .needs_you
            .iter()
            .chain(&ov.to_check)
            .chain(&ov.handled)
            .find(|i| i.id == card.id)?
            .clone();
        if let Some(f) = &card.fetched {
            if item.question.is_none() {
                item.question.clone_from(&f.question);
            }
            if item.suggested_answers.is_empty() {
                item.suggested_answers.clone_from(&f.suggested_answers);
            }
            if item.reason.is_empty() {
                item.reason.clone_from(&f.reason);
            }
            if item.reply.is_none() {
                item.reply.clone_from(&f.reply);
            }
        }
        Some(item)
    }
}

/// A reply the assistant sent, at a level that sends, that has not been undone: the card
/// offers `u` and `w` for it.
fn sent_and_open(i: &AItem) -> bool {
    SENT_KINDS.contains(&i.kind.as_str())
        && i.level.sends()
        && i.resolution.as_deref() != Some("undone")
}

/// A reply the assistant sent and that is not undone, or an open would-reply: `k` confirms it
/// (kept, or "would have been right") and `w` calls it wrong.
fn reviewable(i: &AItem) -> bool {
    sent_and_open(i) || (i.kind == "would_reply" && i.resolution.is_none())
}

/// The questions of the session's open question prompt, as the card's peek read them (none
/// when it hasn't landed, couldn't be read or the session has none open).
fn asked(peek: Option<&Peek>) -> &[pooltime_plugin::Question] {
    peek.and_then(|p| p.question.as_ref())
        .map_or(&[], |q| q.questions.as_slice())
}

/// Where the answers the numbers put on the card's reply line come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// The session's own options, listed as the session asked them.
    Options,
    /// The assistant's suggested answers.
    Suggested,
    /// Fixed replies for the kind of stall ([`ready_made`]).
    ReadyMade,
}

/// What `1`-`9` put on the card's reply line, and where they come from: the session's options
/// when it asks one question, picking one answer, and every suggested answer is one of them;
/// else the suggested answers; else, with neither, the ready-made replies for the kind of stall
/// (`open`: what the session has open). None for a reply already sent. `peek` is the card's
/// peek, used only when it is this item's ([`item_peek`]).
fn picks(i: &AItem, peek: Option<&Peek>, open: Option<&Open>) -> (Vec<String>, Source) {
    if SENT_KINDS.contains(&i.kind.as_str()) {
        return (Vec::new(), Source::Suggested);
    }
    let labels: Vec<String> = match asked(item_peek(i, peek)) {
        [q] if !q.multi_select => q.options.iter().map(|o| o.label.clone()).collect(),
        _ => Vec::new(),
    };
    if !labels.is_empty() {
        let keys: Vec<String> = labels.iter().map(|l| answer_key(l)).collect();
        if i.suggested_answers
            .iter()
            .all(|a| keys.contains(&answer_key(a)))
        {
            return (labels.into_iter().take(9).collect(), Source::Options);
        }
    }
    if !i.suggested_answers.is_empty() || !asked(item_peek(i, peek)).is_empty() {
        return (
            i.suggested_answers.iter().take(9).cloned().collect(),
            Source::Suggested,
        );
    }
    (ready_made(i, open), Source::ReadyMade)
}

/// The numbered answers with the reply brief `b` recommends: first, when it is none of them
/// (not for the session's own options, which keep its numbers), and then without the ready-made
/// reply the rule of thumb would have given in its place.
fn with_rec(mut list: Vec<String>, source: Source, b: Option<&Brief>) -> Vec<String> {
    let Some(Brief {
        rec: Rec::Say(r),
        rule_say,
        ..
    }) = b
    else {
        return list;
    };
    let key = answer_key(r);
    if source == Source::Options || list.iter().any(|a| answer_key(a) == key) {
        return list;
    }
    if let (Source::ReadyMade, Some(rs)) = (source, rule_say) {
        let rule_key = answer_key(rs);
        list.retain(|a| answer_key(a) != rule_key);
    }
    list.insert(0, r.clone());
    list.truncate(9);
    list
}

/// The card's peek when it is about this item, else `None`: never for a reply already sent;
/// not when the owner has written to the session since the item was made (the session has
/// moved on); and, for a question stall, only while the session has a question open.
fn item_peek<'a>(i: &AItem, peek: Option<&'a Peek>) -> Option<&'a Peek> {
    peek.filter(|p| {
        !SENT_KINDS.contains(&i.kind.as_str())
            && p.last_user_at.is_none_or(|t| t <= i.created_at)
            && (i.stall != "question" || p.question.is_some())
    })
}

/// Whether `draft` is one of the answers a number puts on the line (the server's or the
/// session's options), as it was put there: a number may replace it.
fn is_a_pick(i: &AItem, peek: Option<&Peek>, draft: &str) -> bool {
    let key = answer_key(draft);
    i.suggested_answers.iter().any(|a| answer_key(a) == key)
        || asked(peek)
            .iter()
            .flat_map(|q| &q.options)
            .any(|o| answer_key(&o.label) == key)
}

/// What a session has left open, as the snapshot shows it now: its open and draft pull requests
/// and the work it started that still runs. Read live, so a row follows CI as it changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Open {
    prs: Vec<PrInfo>,
    /// `activity.label` without its "waiting on " ("1 monitor", "2 subagents").
    running: Option<String>,
    /// What the session said it waits on ("CI", "the checks", "the merge queue"), when known:
    /// from its status line, or from a card's peek of it.
    waits_on: Option<&'static str>,
}

impl Open {
    /// What `s` has open: its open and draft PRs (its PR badge when the list has none) and its
    /// background work.
    fn of(s: &FleetSession) -> Open {
        let open =
            |state: &str| state.eq_ignore_ascii_case("open") || state.eq_ignore_ascii_case("draft");
        let mut prs: Vec<PrInfo> = s
            .info
            .prs
            .iter()
            .filter(|p| open(&p.state))
            .cloned()
            .collect();
        if s.info.prs.is_empty() {
            if let Some(b) = s.info.pr.as_ref().filter(|b| open(&b.state)) {
                prs.push(PrInfo {
                    number: b.number,
                    url: b.url.clone(),
                    state: b.state.to_lowercase(),
                    ..PrInfo::default()
                });
            }
        }
        let running = s
            .info
            .activity
            .as_ref()
            .filter(|a| a.kind == ActivityKind::Background)
            .map(|a| {
                let label = a.label.trim();
                let label = label.strip_prefix("waiting on ").unwrap_or(label).trim();
                if label.is_empty() {
                    "background work".to_owned()
                } else {
                    label.to_owned()
                }
            });
        let waits_on = [&s.info.detail, &s.info.needs]
            .into_iter()
            .flatten()
            .find_map(|t| waiting_sentence(t))
            .map(|w| w.1);
        Open {
            prs,
            running,
            waits_on,
        }
    }

    /// The PR `b` opens: the first open one, else the first draft, with a plain web link.
    fn pr_to_open(&self) -> Option<&PrInfo> {
        let open = self.prs.iter().filter(|p| !is_draft(p));
        let draft = self.prs.iter().filter(|p| is_draft(p));
        open.chain(draft).find(|p| safe_url(&p.url))
    }

    /// [`Open::pr_to_open`]'s link.
    fn url(&self) -> Option<String> {
        self.pr_to_open().map(|p| p.url.clone())
    }

    /// The short tail of a row that asks something: `#431 open`, `3 PRs`, or the running work.
    fn short(&self) -> Option<String> {
        match self.prs.as_slice() {
            [] => self.running.as_ref().map(|r| format!("still running: {r}")),
            [p] => Some(format!("#{} {}", p.number, pr_state(p))),
            many => Some(format!("{} PRs", many.len())),
        }
    }

    /// The tail of a waiting row: its PR and how the checks stand (`#88 checks passed`).
    fn checks(&self) -> Option<String> {
        match self.prs.as_slice() {
            [] => None,
            [p] => Some(match checks_short(p) {
                Some(c) => format!("#{} {c}", p.number),
                None => format!("#{} {}", p.number, pr_state(p)),
            }),
            many => Some(format!("{} PRs", many.len())),
        }
    }
}

fn is_draft(p: &PrInfo) -> bool {
    p.state.eq_ignore_ascii_case("draft")
}

/// `open` or `draft`.
fn pr_state(p: &PrInfo) -> &'static str {
    if is_draft(p) {
        "draft"
    } else {
        "open"
    }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// How a PR's checks stand, short: `checks passed`, `2 checks failed`, `checks running`; none
/// when it has no checks.
fn checks_short(p: &PrInfo) -> Option<String> {
    if p.checks_failed > 0 {
        Some(format!(
            "{} failed",
            plural(p.checks_failed, "check", "checks")
        ))
    } else if p.checks_pending > 0 {
        Some("checks running".to_owned())
    } else if p.checks_passed > 0 {
        Some("checks passed".to_owned())
    } else {
        None
    }
}

/// How a PR's checks stand, for the card: `14 checks passed`, `3 of 11 checks running`.
fn checks_long(p: &PrInfo) -> Option<String> {
    let total = p.checks_passed + p.checks_failed + p.checks_pending;
    if p.checks_failed > 0 {
        Some(format!("{} of {total} checks failed", p.checks_failed))
    } else if p.checks_pending > 0 {
        Some(format!("{} of {total} checks running", p.checks_pending))
    } else if p.checks_passed > 0 {
        Some(format!(
            "{} passed",
            plural(p.checks_passed, "check", "checks")
        ))
    } else {
        None
    }
}

/// A to-check loose end's row text, from what its session has open now (`None`: the session
/// isn't in the snapshot).
fn left_open_text(open: Option<&Open>) -> String {
    let Some(o) = open else {
        return "Left something open".to_owned();
    };
    let pr = match o.prs.as_slice() {
        [] => None,
        [p] if is_draft(p) => Some(format!("#{} draft", p.number)),
        [p] => Some(match checks_short(p) {
            Some(c) => format!("#{} open · {c}", p.number),
            None => format!("#{} open", p.number),
        }),
        many => {
            let failed = many.iter().filter(|p| p.checks_failed > 0).count();
            Some(if failed > 0 {
                format!("{} PRs · {failed} with failed checks", many.len())
            } else {
                format!("{} PRs", many.len())
            })
        }
    };
    match (pr, &o.running) {
        (Some(pr), Some(r)) => format!("Left open: {pr} · still running: {r}"),
        (Some(pr), None) => format!("Left open: {pr}"),
        (None, Some(r)) => format!("Still running: {r}"),
        (None, None) => "Left something open".to_owned(),
    }
}

/// The item carries a question of the session's own.
fn has_question(i: &AItem) -> bool {
    i.question.as_deref().is_some_and(|q| !q.trim().is_empty())
}

/// A loose end that asks nothing (To check): the row and card say what is open, not a question.
fn plain_loose_end(i: &AItem) -> bool {
    i.stall == "loose_ends" && !has_question(i) && !SENT_KINDS.contains(&i.kind.as_str())
}

/// Why the item is here, in terms of the session.
fn why_here(i: &AItem, open: Option<&Open>) -> String {
    let none = Open::default();
    let o = open.unwrap_or(&none);
    let (pr, run) = (!o.prs.is_empty(), o.running.is_some());
    let why = match i.stall.as_str() {
        "loose_ends" if has_question(i) => match (pr, run) {
            (true, _) => {
                "the session stopped on a question for you, with a pull request still open."
            }
            (false, true) => "the session stopped on a question for you, with work still running.",
            _ => "the session stopped on a question for you.",
        },
        "loose_ends" => match (pr, run) {
            (true, true) => {
                "the session stopped with a pull request open and work still running. It asked \
                 you nothing."
            }
            (true, false) => {
                "the session stopped with a pull request still open. It asked you nothing."
            }
            (false, true) => "the session stopped with work still running. It asked you nothing.",
            (false, false) => "the session stopped with something left open. It asked you nothing.",
        },
        "waiting" => "the session is waiting for something and has no way to hear about it.",
        "offer" => "the session stopped on an offer.",
        "silent_end" => "the session stopped after an error, with work left.",
        "buried_ask" => "it asked you something and didn't wait for the answer.",
        "permission" => "the session needs your OK to go on.",
        _ => "the session stopped on a question for you.",
    };
    format!("Why it's here: {why}")
}

/// The one line on levels a card at `watch` adds (in its Notes).
const AT_WATCH: &str = "At watch I only list things. Raise the project to shadow (l) and I read \
                        the session before I suggest.";

/// Fixed replies the numbers fill on a card the session gave no options and the assistant no
/// answers, by the kind of stall: sent in the owner's name, so only once `enter` sends them.
fn ready_made(i: &AItem, open: Option<&Open>) -> Vec<String> {
    let none = Open::default();
    let o = open.unwrap_or(&none);
    let mut words: Vec<&str> = match i.stall.as_str() {
        "loose_ends" if !has_question(i) => {
            // A draft isn't ready to merge: none of these fit it.
            let ready: Vec<&PrInfo> = o.prs.iter().filter(|p| !is_draft(p)).collect();
            let mut w = Vec::new();
            if ready.iter().any(|p| p.checks_failed > 0) {
                w.extend([brief::FIX_CHECKS, "Close it"]);
            } else if !ready.is_empty() {
                // Once the checks have passed there is nothing to wait for.
                let passed = ready.iter().all(|p| p.checks_pending == 0);
                let merge = if passed {
                    "Merge it"
                } else {
                    "Merge it once the checks pass"
                };
                w.extend([merge, "Close it"]);
            }
            if o.running.is_some() {
                w.push(brief::STOP_LEFT_RUNNING);
                if ready.is_empty() {
                    w.push("What are you waiting for?");
                }
            }
            w
        }
        // The words name CI: only when that is what it waits on.
        "waiting" if waits_on_ci(open) => {
            let failed = o.prs.iter().any(|p| p.checks_failed > 0);
            if failed {
                vec![brief::FIX_CHECKS, "CI is done, carry on"]
            } else {
                vec!["CI is done, carry on"]
            }
        }
        "waiting" => vec!["Carry on"],
        "offer" => vec!["Yes, go ahead", "No, leave it"],
        "silent_end" => vec!["Carry on"],
        _ => Vec::new(),
    };
    words.dedup();
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// Whether a waiting session said it waits on CI or the checks.
fn waits_on_ci(open: Option<&Open>) -> bool {
    matches!(open.and_then(|o| o.waits_on), Some("CI" | "the checks"))
}

/// The level in one sentence, for the picker's second line.
fn level_sentence(l: Level) -> &'static str {
    match l {
        Level::Off => "off: I don't look at this project.",
        Level::Watch => "watch: I list what needs you. I don't judge it and I send nothing.",
        Level::Shadow => "shadow: I read each one and show what I'd say. Nothing is sent.",
        Level::Safe => "safe: I send low-risk replies myself and keep the rest for you.",
        Level::Autopilot => "autopilot: I send what your rules allow and keep the rest for you.",
    }
}

/// The care in one sentence, for the picker's second line.
fn care_sentence(c: Care) -> &'static str {
    match c {
        Care::Strict => "strict: I only answer when I'm sure.",
        Care::Normal => {
            "normal: I may answer on a fair guess, if it stays private and can be undone."
        }
        Care::Relaxed => "relaxed: I may answer on a fair guess, if it can be undone.",
    }
}

/// `text` broken into lines of at most `width` characters at spaces (a longer word is cut);
/// each line break of `text` starts a new line.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let mut rest: Vec<char> = word.chars().collect();
            while rest.len() > width {
                if !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                }
                out.push(rest.drain(..width).collect());
            }
            let word: String = rest.into_iter().collect();
            let used = line.chars().count();
            if used == 0 {
                line = word;
            } else if used + 1 + word.chars().count() <= width {
                line.push(' ');
                line.push_str(&word);
            } else {
                out.push(std::mem::replace(&mut line, word));
            }
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

/// The part of a 409 that says why, when sending with `force` would get past it ("the session
/// has moved on", "couldn't check the session before sending"); `None` for any other refusal
/// (already resolved, another answer on its way), which `force` does not override.
pub fn force_reason(message: &str) -> Option<String> {
    if !message.contains("\"force\": true") {
        return None;
    }
    let why = message
        .split(": send with")
        .next()
        .unwrap_or(message)
        .trim();
    Some(why.to_owned())
}

/// The status line for a setting the server stored: `{name}: level …, care …`, the level as it
/// stands ("autopilot (capped at safe)", "default (watch)") when the server says what is in
/// effect.
pub fn setting_words(name: &str, v: &serde_json::Value) -> String {
    let word = |k: &str| v[k].as_str().map(str::to_owned);
    let level = match (word("level"), word("effective")) {
        (Some(l), Some(e)) if l != e => format!("{l} (capped at {e})"),
        (Some(l), _) => l,
        (None, Some(e)) => format!("default ({e})"),
        (None, None) => "default".to_owned(),
    };
    let care = word("care").unwrap_or_else(|| "default".to_owned());
    format!("{name}: level {level}, care {care}")
}

/// `HH:MM` on this machine's clock.
pub fn clock(ms: u64) -> String {
    let at = time::OffsetDateTime::from_unix_timestamp((ms / 1000) as i64)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    let at = at.to_offset(crate::analytics::local_offset(at));
    format!("{:02}:{:02}", at.hour(), at.minute())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What an item says it needs, in one line, as the lists show it.
pub fn item_text(i: &AItem) -> String {
    let (main, tail) = item_parts(i);
    format!("{main}{}", tail.unwrap_or_default())
}

/// [`item_text`] in two parts without the snapshot (`pooltime view assistant`): see
/// [`row_parts`].
fn item_parts(i: &AItem) -> (String, Option<String>) {
    let would = match i.kind.as_str() {
        "would_reply" | "would_hold" => i.reply.as_deref(),
        _ => None,
    };
    row_parts(i, None, would)
}

/// A row's text in two parts: what is asked, was answered, or (for a loose end that asks
/// nothing) what the session left open, from `open`; then a grey tail a narrow row cuts first:
/// the reply the assistant would give (`say`: ` · I'd say "…"`), else for a loose end that asks
/// something its PR (` · #431 open`), for a waiting session its PR's checks.
fn row_parts(i: &AItem, open: Option<&Open>, say: Option<&str>) -> (String, Option<String>) {
    let said = |text: &Option<String>| text.as_deref().map(one_line).filter(|t| !t.is_empty());
    if SENT_KINDS.contains(&i.kind.as_str()) {
        return (answered_text(i), None);
    }
    let question = said(&i.question);
    let main = question.clone().unwrap_or_else(|| match i.stall.as_str() {
        "loose_ends" => left_open_text(open),
        // The target only when known: never a guess at CI.
        "waiting" => match open.and_then(|o| o.waits_on) {
            Some(on) => format!("Waiting on {on}, but nothing will wake it"),
            None => stall_label("waiting").to_owned(),
        },
        stall => stall_label(stall).to_owned(),
    });
    let would = say
        .map(one_line)
        .filter(|r| !r.is_empty())
        .map(|r| format!(" · I'd say \"{r}\""));
    let tail = would.or_else(|| {
        match i.stall.as_str() {
            "loose_ends" if question.is_some() => open.and_then(Open::short),
            "waiting" => open.and_then(Open::checks),
            _ => None,
        }
        .map(|t| {
            if t.starts_with(" · ") {
                t
            } else {
                format!(" · {t}")
            }
        })
    });
    (main, tail)
}

/// A sent item as "answered …", any other as what it asks.
fn answered_text(i: &AItem) -> String {
    let said = |text: &Option<String>| text.as_deref().map(one_line).filter(|t| !t.is_empty());
    let asked = || said(&i.question).unwrap_or_else(|| stall_label(&i.stall).into());
    match i.kind.as_str() {
        "guessed" => match said(&i.reply) {
            Some(r) => format!("answered \"{r}\" (a guess)"),
            None => asked(),
        },
        "handled" => match said(&i.reply) {
            Some(r) => format!("answered \"{r}\""),
            None => asked(),
        },
        _ => asked(),
    }
}

/// A stall kind in words: the card's heading, and the row's text when the item has none.
fn stall_label(stall: &str) -> &'static str {
    match stall {
        "permission" => "Wants your OK to run something",
        "offer" => "Offered to do more",
        "loose_ends" => "Left open",
        "silent_end" => "Stopped partway",
        "waiting" => "Waiting, but nothing will wake it",
        "buried_ask" => "Asked you, then kept working",
        _ => "Asked you a question",
    }
}

/// The track record in one line: how shadow decisions matched, what was sent and kept, and the
/// level the figures argue for.
pub fn figures_text(p: &ProjectRow) -> String {
    let mut parts = vec![figures_only(p)];
    parts.extend(suggestion_text(p));
    parts.retain(|t| !t.is_empty());
    parts.join(" · ")
}

/// The level the figures argue for, as a question.
fn suggestion_text(p: &ProjectRow) -> Option<String> {
    match p.suggestion {
        Some(Suggest::Raise(to) | Suggest::Lower(to)) => Some(format!("move to {}?", to.as_str())),
        None => None,
    }
}

/// The figures alone, without the suggestion.
fn figures_only(p: &ProjectRow) -> String {
    let f = &p.figures;
    let mut parts = Vec::new();
    let shadow = f.shadow_matched + f.shadow_differed;
    if shadow > 0 {
        parts.push(format!("{} of {shadow} matched", f.shadow_matched));
        if f.shadow_differed > 0 {
            parts.push(format!("{} differed", f.shadow_differed));
        }
    }
    if f.sent > 0 {
        parts.push(format!("{} sent", f.sent));
        parts.push(format!("{} kept", f.kept));
        if f.unreviewed > 0 {
            parts.push(format!("{} unreviewed", f.unreviewed));
        }
    }
    if f.undone > 0 {
        parts.push(format!("{} undone", f.undone));
    }
    if f.wrong > 0 {
        parts.push(format!("{} wrong", f.wrong));
    }
    parts.join(" · ")
}

/// `pieces` one after another in at most `room` columns, the last that fits cut with `…`.
fn fit_spans(pieces: Vec<(String, Style)>, room: usize) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut used = 0;
    for (text, style) in pieces {
        let left = room.saturating_sub(used);
        if left == 0 {
            break;
        }
        let t = truncate(&text, left);
        used += t.chars().count();
        out.push(Span::styled(t, style));
    }
    out
}

fn budget_text(b: &Budget) -> String {
    if b.state == "paused" {
        return "budget used up for now".into();
    }
    let allowed = format!("{:.0}%", b.allowance * 100.0);
    match b.used_share {
        Some(used) => format!("budget {:.0}% of {allowed} this week", used * 100.0),
        None => format!("budget {allowed} this week"),
    }
}

// ---- the app's side ----

/// A row in display order.
enum Row<'a> {
    Item(&'a AItem),
    Project(&'a ProjectRow),
    Handled,
}

impl Row<'_> {
    fn key(&self) -> Sel {
        match self {
            Row::Item(i) => Sel::Item(i.id),
            Row::Project(p) => Sel::Project(p.profile.clone(), p.project.clone()),
            Row::Handled => Sel::Handled,
        }
    }
}

impl App {
    /// The server runs the assistant: it says so and sends its brief.
    pub fn assistant_on(&self) -> bool {
        self.snap.assistant.is_some()
            && self
                .snap
                .server_capabilities
                .iter()
                .any(|c| c == server_capability::ASSISTANT)
    }

    /// Whether an item (or anything of a session) shows under the profile filter: by its
    /// session when that is listed, else by its own profile.
    fn assistant_visible(&self, session_id: &str, profile: &str) -> bool {
        match self
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == session_id)
        {
            Some(s) => self.profile.matches(&s.info),
            None => self.profile.id().is_none_or(|id| id == profile),
        }
    }

    fn assistant_items<'a>(&'a self, list: &'a [AItem]) -> impl Iterator<Item = &'a AItem> {
        list.iter()
            .filter(|i| self.assistant_visible(&i.session_id, &i.profile))
    }

    /// The handled items since [`State::since`] (the fetch reaches further back).
    fn assistant_handled(&self) -> impl Iterator<Item = &AItem> {
        let since = self.assistant.since;
        self.assistant
            .overview
            .iter()
            .flat_map(|ov| self.assistant_items(&ov.handled))
            .filter(move |i| i.created_at >= since)
    }

    fn assistant_projects(&self) -> impl Iterator<Item = &ProjectRow> {
        self.assistant
            .projects
            .iter()
            .filter(|p| self.profile.id().is_none_or(|id| id == p.profile))
    }

    /// Rows the cursor visits, in the order they show.
    fn assistant_rows(&self) -> Vec<Row<'_>> {
        let mut rows = Vec::new();
        if let Some(ov) = &self.assistant.overview {
            rows.extend(self.assistant_items(&ov.needs_you).map(Row::Item));
            rows.extend(self.assistant_items(&ov.to_check).map(Row::Item));
        }
        rows.push(Row::Handled);
        if self.assistant.handled_open {
            rows.extend(self.assistant_handled().map(Row::Item));
        }
        rows.extend(self.assistant_projects().map(Row::Project));
        rows
    }

    /// Put the cursor back on its row after the rows changed; if the row is gone, on the one
    /// now at its place.
    pub(super) fn assistant_fix(&mut self) {
        let keys: Vec<Sel> = self.assistant_rows().iter().map(Row::key).collect();
        let st = &mut self.assistant;
        let found = st
            .sel
            .as_ref()
            .and_then(|s| keys.iter().position(|k| k == s));
        if found.is_none() && st.sel.is_some() {
            // The row the cursor was on is gone and it lands on another.
            st.guard_until = Some(Instant::now() + DISPLACED_FOR);
        }
        let at = found.unwrap_or_else(|| st.idx.min(keys.len().saturating_sub(1)));
        st.idx = at;
        st.sel = keys.get(at).cloned();
    }

    /// What to fetch for the card that was just opened, once: the item as the server has it now
    /// (a live question for one whose text isn't kept) and its session's latest activity.
    pub fn assistant_card_wanted(&mut self) -> Option<CardRequest> {
        self.assistant.card.as_ref().filter(|c| !c.requested)?;
        let item = self.assistant.card_item()?;
        self.assistant.card.as_mut()?.requested = true;
        let machine = self
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == item.session_id)
            .map(|s| s.machine.clone());
        Some(CardRequest {
            peek: !SENT_KINDS.contains(&item.kind.as_str()),
            id: item.id,
            session_id: item.session_id,
            profile: Some(item.profile).filter(|p| !p.is_empty()),
            machine,
        })
    }

    /// The card's own fetch landed; one for a card since closed or replaced is dropped.
    pub fn assistant_card_loaded(&mut self, f: CardFetched) {
        if let Some(card) = self.assistant.card.as_mut().filter(|c| c.id == f.id) {
            card.fetched = f.item;
            card.recent = f.recent;
        }
    }

    /// The tail of the open card's conversation landed (`None`: it couldn't be read, and the
    /// card shows the assistant's activity instead); one for a card since closed is dropped.
    pub fn assistant_card_transcript(&mut self, id: i64, said: Option<Vec<Said>>) {
        if let Some(card) = self.assistant.card.as_mut().filter(|c| c.id == id) {
            card.transcript = said;
        }
    }

    /// The session's peek for the open card landed (`None`: it couldn't be read, and the card
    /// shows the item as the server has it); one for a card since closed or replaced is dropped.
    pub fn assistant_card_peek(&mut self, id: i64, peek: Option<Peek>) {
        // What a waiting session waits on, for its row too.
        let item = self.assistant.card_item().filter(|i| i.id == id);
        if let (Some(i), Some(p)) = (item.filter(|i| i.stall == "waiting"), peek.as_ref()) {
            if let Some((_, on)) = p
                .said
                .last()
                .or(p.last_text.as_ref())
                .and_then(|t| waiting_sentence(t))
            {
                self.assistant.waits_on.insert(i.id, on);
            }
        }
        if let Some(card) = self.assistant.card.as_mut().filter(|c| c.id == id) {
            card.peek = peek;
            // Lines came in above where it was scrolled to: back to the top.
            card.scroll = 0;
        }
    }

    /// Scroll the card's body by `delta` lines, as far as it has lines past the screen.
    pub(super) fn card_scroll(&mut self, delta: isize) {
        let len = self
            .assistant_card_lines(self.width as usize, self.wall_ms())
            .len();
        // The screen's rows (`page` + 1); a card taller than that gives two of them to its
        // "more" markers.
        let rows = self.page + 1;
        let most = if len > rows {
            len.saturating_sub(rows.saturating_sub(2))
        } else {
            0
        };
        if let Some(card) = self.assistant.card.as_mut() {
            card.scroll = (card.scroll as isize + delta).clamp(0, most as isize) as usize;
        }
    }

    pub(super) fn assistant_step(&mut self, delta: isize) {
        if self.assistant.card.is_some() {
            // Under a card the wheel scrolls its body.
            self.card_scroll(delta);
            return;
        }
        let n = self.assistant_rows().len();
        let st = &mut self.assistant;
        st.idx = (st.idx as isize + delta).clamp(0, n as isize - 1) as usize;
        st.sel = None;
        st.guard_until = None;
        self.assistant_fix();
    }

    fn assistant_paused(&self) -> bool {
        self.snap.assistant.as_ref().is_some_and(|b| b.paused)
    }

    fn assistant_item_at_cursor(&self) -> Option<&AItem> {
        match self.assistant_rows().into_iter().nth(self.assistant.idx)? {
            Row::Item(i) => Some(i),
            _ => None,
        }
    }

    /// What the session of item `i` has open now, when it is in the snapshot.
    fn assistant_open_of(&self, i: &AItem) -> Option<Open> {
        let mut open = self
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == i.session_id)
            .map(Open::of)?;
        if open.waits_on.is_none() {
            open.waits_on = self.assistant.waits_on.get(&i.id).copied();
        }
        Some(open)
    }

    /// [`App::assistant_open_of`] for the open card's item.
    fn assistant_card_open(&self) -> Option<Open> {
        let i = self.assistant.card_item()?;
        self.assistant_open_of(&i)
    }

    /// The time now, in Unix milliseconds.
    fn wall_ms(&self) -> u64 {
        #[cfg(test)]
        if let Some(t) = self.assistant.clock {
            return t;
        }
        crate::util::now_ms()
    }

    /// Item `i`'s session, while it is in the fleet.
    fn assistant_session_of(&self, i: &AItem) -> Option<&FleetSession> {
        self.snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == i.session_id)
    }

    /// The brief of item `i`: on its card (`card`) with what the session's peek and transcript
    /// say, else (a row) from the item and the snapshot alone.
    fn assistant_brief_of(&self, i: &AItem, card: Option<&Card>, now_ms: u64) -> Brief {
        let open = self.assistant_open_of(i);
        let peek = card.and_then(|c| item_peek(i, c.peek.as_ref()));
        let said = card.and_then(|c| card_said(c, i, peek));
        let waits = (i.stall == "waiting")
            .then(|| peek.and_then(|p| p.said.last().or(p.last_text.as_ref())))
            .flatten()
            .and_then(|t| waiting_sentence(t));
        let waits_on = waits
            .as_ref()
            .map(|w| w.1)
            .or(open.as_ref().and_then(|o| o.waits_on));
        let detail = self
            .assistant_session_of(i)
            .and_then(|s| s.info.detail.as_deref());
        let list = picks(i, peek, open.as_ref()).0;
        brief::brief(
            i,
            &BriefIn {
                picks: &list,
                open: open.as_ref(),
                peek,
                said: said.as_deref(),
                detail,
                waits: waits.as_ref(),
                waits_on,
                now_ms,
            },
        )
    }

    /// The open card's item and its brief.
    fn card_brief(&self) -> Option<(AItem, Brief)> {
        let card = self.assistant.card.as_ref()?;
        let i = self.assistant.card_item()?;
        let b = self.assistant_brief_of(&i, Some(card), self.wall_ms());
        Some((i, b))
    }

    /// What a row says the assistant would say, for its grey tail.
    fn assistant_row_say(&self, i: &AItem, now_ms: u64) -> Option<String> {
        match self.assistant_brief_of(i, None, now_ms).rec {
            Rec::Say(t) => Some(t),
            _ => None,
        }
    }

    /// The recommended reply the empty reply line shows dim, as Claude Code shows its prompt
    /// suggestion: on a card that has one, while nothing is typed and `tab` would agree (not
    /// while the footer's picker, which `tab` steps, is open).
    pub fn assistant_ghost(&self) -> Option<String> {
        let st = &self.assistant;
        if st.confirm.is_some()
            || st.compose.is_some()
            || st.picker.is_some()
            || !st.draft.is_empty()
        {
            return None;
        }
        match self.card_brief()?.1.rec {
            Rec::Say(text) => Some(text),
            _ => None,
        }
    }

    /// Whether item `id` is listed under To check.
    fn assistant_to_check(&self, id: i64) -> bool {
        self.assistant
            .overview
            .as_ref()
            .is_some_and(|ov| ov.to_check.iter().any(|i| i.id == id))
    }

    fn assistant_project_at_cursor(&self) -> Option<&ProjectRow> {
        match self.assistant_rows().into_iter().nth(self.assistant.idx)? {
            Row::Project(p) => Some(p),
            _ => None,
        }
    }

    /// The project row of `profile`/`project`, when listed.
    fn assistant_project(&self, profile: &str, project: &str) -> Option<&ProjectRow> {
        self.assistant
            .projects
            .iter()
            .find(|p| p.profile == profile && p.project == project)
    }

    /// The levels the server gave for a session (a newer server, while it is online).
    fn assistant_session_levels(&self, session_id: &str) -> Option<SessionLevels> {
        self.assistant
            .overview
            .as_ref()
            .and_then(|ov| ov.sessions.get(session_id).copied())
    }

    /// The level shown for a session: one just stored for it or its project, else the one the
    /// server gave for it, else the one the brief gives (sessions at shadow or above), else its
    /// project's, else what the item was made at.
    fn assistant_level_of(&self, i: &AItem) -> Level {
        let level = self
            .assistant_sent_level_of(i)
            .or_else(|| {
                self.assistant_session_levels(&i.session_id)
                    .map(|l| l.level)
            })
            .or_else(|| {
                self.snap
                    .assistant
                    .as_ref()
                    .and_then(|b| b.levels.get(&i.session_id).copied())
            })
            .or_else(|| {
                // With a level on its way, the one fetched: the item moves once it is stored.
                let scope = Scope::Project {
                    profile: i.profile.clone(),
                    project: i.project.clone(),
                };
                if self.assistant.level_out(&scope) {
                    self.assistant
                        .fetched_projects
                        .iter()
                        .find(|p| p.profile == i.profile && p.project == i.project)
                        .map(|p| p.level)
                } else {
                    self.assistant_project(&i.profile, &i.project)
                        .map(|p| p.level)
                }
            })
            .unwrap_or(i.level);
        // The server caps a session's level while paused; a project's it does not.
        if self.assistant_paused() {
            level.min(Level::Shadow)
        } else {
            level
        }
    }

    /// The level a session of item `i` runs at by what was sent and not yet fetched: its own,
    /// else (when it has none of its own) its project's, under the profile's cap.
    fn assistant_sent_level_of(&self, i: &AItem) -> Option<Level> {
        let own = self.assistant_session_levels(&i.session_id);
        let cap = |l: Level, max: Option<Level>| max.map_or(l, |max| l.min(max));
        if let Some(l) = self
            .assistant
            .stored_level(&Scope::Session(i.session_id.clone()))
        {
            return Some(cap(l, own.and_then(|o| o.max_level)));
        }
        if own.is_some_and(|o| o.stored.is_some()) {
            return None;
        }
        let project = Scope::Project {
            profile: i.profile.clone(),
            project: i.project.clone(),
        };
        let l = self.assistant.stored_level(&project)?;
        let max = self
            .assistant_project(&i.profile, &i.project)
            .and_then(|p| p.max_level)
            .or_else(|| own.and_then(|o| o.max_level));
        Some(cap(l, max))
    }

    /// The care of item `i`'s project: as sent and not yet fetched, else as fetched, else as
    /// the item was made at.
    fn assistant_care_of(&self, i: &AItem) -> Care {
        let project = Scope::Project {
            profile: i.profile.clone(),
            project: i.project.clone(),
        };
        self.assistant
            .sent_care(&project)
            .or_else(|| {
                self.assistant_project(&i.profile, &i.project)
                    .map(|p| p.care)
            })
            .unwrap_or(i.care)
    }

    /// What `l` steps a project from, and the cap it wraps at: its stored level (else the one
    /// in effect) and its profile's `max_level`, as the server last said them.
    fn assistant_project_base(
        &self,
        profile: &str,
        project: &str,
        fallback: Level,
    ) -> (Level, Level) {
        match self.assistant_project(profile, project) {
            Some(p) => (
                p.stored_level.unwrap_or(p.level),
                p.max_level.unwrap_or(Level::Autopilot),
            ),
            None => (fallback, Level::Autopilot),
        }
    }

    // -- fetching --

    /// What to fetch now, if anything: once the mode is first asked for, again whenever the
    /// brief's version or the profile filter changes, and (for the header's handled count) in
    /// the list modes too. One at a time; a failure waits. With the assistant off, nothing.
    pub fn assistant_wanted(&mut self, now: Instant) -> Option<Request> {
        if !self.assistant_on() {
            if self.assistant.fetched.is_some() || self.assistant.in_flight {
                self.assistant.reset();
            }
            return None;
        }
        let version = self.snap.assistant.as_ref()?.version;
        let profile = self.profile.id().map(str::to_owned);
        let projects = self.mode == ViewMode::Assistant;
        let st = &mut self.assistant;
        st.seen = true;
        if st.in_flight || st.retry_at.is_some_and(|t| now < t) {
            return None;
        }
        let stale = st.refetch
            || match &st.fetched {
                None => true,
                Some((v, p, with)) => *v != version || *p != profile || (projects && !with),
            };
        if !stale {
            return None;
        }
        st.in_flight = true;
        st.refetch = false;
        st.asked += 1;
        Some(Request {
            version,
            seq: st.asked,
            profile,
            projects,
            // Far enough back to know what was answered in the last 10 minutes ("answered 2m
            // ago"), whatever "handled since" counts from.
            since: st
                .since
                .min(crate::util::now_ms().saturating_sub(ANSWERED_FOR.as_millis() as u64)),
        })
    }

    pub fn assistant_loaded(&mut self, f: Fetched) {
        let st = &mut self.assistant;
        st.in_flight = false;
        st.retry_at = None;
        // What the server stored before this fetch was asked, its projects show now (a fetch
        // for a list mode's header has none).
        if f.projects.is_some() {
            st.sent
                .retain(|s| s.shown_from.is_none_or(|from| f.seq < from));
        }
        st.fetched = Some((f.version, f.profile, f.projects.is_some()));
        st.overview = Some(f.overview);
        if let Some(projects) = f.projects {
            st.fetched_projects = projects;
        }
        // A fetch asked before the server stored a setting shows the old one: keep the new.
        st.show_sent();
        self.assistant_fix();
    }

    /// The server stored the `level` and `care` sent for `scope`: the next fetch shows them,
    /// so one is asked for now, whether or not the brief's version reaches the view.
    pub fn assistant_setting_stored(
        &mut self,
        scope: &Scope,
        level: Option<Level>,
        care: Option<Care>,
    ) {
        let st = &mut self.assistant;
        let next = st.asked + 1;
        if let Some(s) = st.sent.iter_mut().find(|s| s.is_out(scope, level, care)) {
            s.shown_from = Some(next);
        }
        st.refetch = true;
    }

    /// The `level` and `care` sent for `scope` failed, so they were not stored: they show no
    /// longer (what else was sent for it still does) and a fetch is asked for, so the next
    /// `l`, `L` or `c` on `scope` starts from what the server has.
    pub fn assistant_setting_failed(
        &mut self,
        scope: &Scope,
        level: Option<Level>,
        care: Option<Care>,
    ) {
        let st = &mut self.assistant;
        if let Some(at) = st.sent.iter().position(|s| s.is_out(scope, level, care)) {
            st.sent.remove(at);
        }
        st.show_sent();
        st.refetch = true;
    }

    pub fn assistant_failed(&mut self, text: String, now: Instant) {
        let shown = self.mode == ViewMode::Assistant;
        let st = &mut self.assistant;
        st.in_flight = false;
        st.retry_at = Some(now + if shown { RETRY_SHOWN } else { RETRY_QUIET });
        // A stored setting still waits for a fetch to show it: ask again when the wait is over,
        // whether or not the brief's version moves meanwhile.
        if st.sent.iter().any(|s| s.shown_from.is_some()) {
            st.refetch = true;
        }
        if shown {
            self.set_status(text, true, now);
        }
    }

    /// The server refused an answer in a way `force` gets past. The reply arrives late, so it
    /// only asks (`y` sends anyway) when the owner is in the mode with nothing being typed (on
    /// the list or on a card) and no earlier question open; otherwise it is an error naming the item, and the owner
    /// answers again from the mode.
    pub fn assistant_conflict(&mut self, id: i64, text: String, reason: String, now: Instant) {
        let label = self.assistant_label(id);
        let st = &self.assistant;
        // Over another item's card a late question would read as that card's: not asked.
        let elsewhere = st.card.as_ref().is_some_and(|c| c.id != id);
        if self.mode != ViewMode::Assistant || st.typed_over() || st.confirming() || elsewhere {
            self.set_status(
                format!("{label}: {reason}. Answer it again from the Assistant mode (ctrl+n)"),
                true,
                now,
            );
            return;
        }
        self.assistant.confirm = Some(Confirm {
            id,
            label,
            text,
            reason,
            force: true,
            risk: None,
        });
        // The cursor moved on when the reply went: back on the item the question is about.
        if self.assistant.card.is_none() {
            self.assistant.sel = Some(Sel::Item(id));
            self.assistant_fix();
        }
    }

    /// The server refused the answer `text` to item `id` for good: put it back where it was
    /// typed (the card's reply line, or a reply from the list) when that is empty and still
    /// there, so a refusal doesn't cost the owner their words.
    pub fn assistant_restore(&mut self, id: i64, text: String) {
        let st = &mut self.assistant;
        if self.mode != ViewMode::Assistant
            || st.confirming()
            || st.compose.is_some()
            || !st.draft.is_empty()
        {
            return;
        }
        match &mut st.card {
            Some(card) if card.id == id => {
                card.typing = true;
                st.draft.set(&text);
            }
            Some(_) => {}
            None => {
                st.card = Some(Card::new(id, true));
                st.draft.set(&text);
            }
        }
    }

    /// "project · session" of item `id`, as far as the fetched lists know it.
    fn assistant_label(&self, id: i64) -> String {
        self.assistant
            .overview
            .iter()
            .flat_map(|ov| ov.needs_you.iter().chain(&ov.to_check).chain(&ov.handled))
            .find(|i| i.id == id)
            .map_or_else(|| "that item".to_owned(), item_label)
    }

    /// The server said whether the owner now drives a session.
    pub fn assistant_driving(&mut self, session_id: &str, on: bool) {
        if on {
            self.assistant.driving.insert(session_id.to_owned());
        } else {
            self.assistant.driving.remove(session_id);
        }
    }

    // -- the list's additions --

    /// The clause at the end of the list header's counts: `· 3 need you · 7 handled since
    /// 23:40 · paused · ctrl+n`, each part only when there is something (the count and "paused"
    /// in amber); empty when the assistant is off, and in the Assistant mode, whose own header
    /// says it.
    pub fn assistant_clause(&self) -> Vec<Span<'static>> {
        if !self.assistant_on() || self.mode == ViewMode::Assistant {
            return Vec::new();
        }
        let grey = Style::new().fg(GREY);
        let amber = Style::new().fg(AMBER);
        let (needs, handled) = self.assistant_counts();
        let mut out = Vec::new();
        if needs > 0 {
            out.push(Span::styled(" · ", grey));
            out.push(Span::styled(need_you(needs), amber));
        }
        if handled > 0 {
            out.push(Span::styled(
                format!(" · {handled} handled since {}", clock(self.assistant.since)),
                grey,
            ));
        }
        if self.assistant_paused() {
            out.push(Span::styled(" · ", grey));
            out.push(Span::styled("paused", amber));
        }
        if needs > 0 {
            out.push(Span::styled(" · ctrl+n", grey));
        }
        out
    }

    /// (needing you, handled since), under the profile filter.
    fn assistant_counts(&self) -> (usize, usize) {
        let handled = self.assistant_handled().count();
        let needs = match (&self.profile, &self.snap.assistant) {
            (ProfileFilter::All, Some(b)) => b.needs_you as usize,
            _ => self
                .assistant
                .overview
                .as_ref()
                .map_or(0, |ov| self.assistant_items(&ov.needs_you).count()),
        };
        (needs, handled)
    }

    /// What the assistant puts in a session's detail text in the list, and whether it is in
    /// amber: "answering…" while it judges; "needs you: …" (amber) for a session with an item
    /// waiting on the owner that the list does not show under Needs input; "answered 2m ago ·
    /// {summary}" for ten minutes after it replied.
    pub fn assistant_note(&self, s: &FleetSession, now_ms: u64) -> Option<(String, bool)> {
        let brief = self
            .snap
            .assistant
            .as_ref()
            .filter(|_| self.assistant_on())?;
        let id = &s.info.session_id;
        if brief.judging.contains(id) {
            return Some(("answering…".into(), false));
        }
        let ov = self.assistant.overview.as_ref()?;
        if super::model::group_of(&s.info) != super::model::Group::NeedsInput {
            if let Some(i) = ov.needs_you.iter().find(|i| i.session_id == *id) {
                let open = Open::of(s);
                return Some((
                    format!("needs you: {}", row_parts(i, Some(&open), None).0),
                    true,
                ));
            }
        }
        let window = ANSWERED_FOR.as_millis() as u64;
        ov.handled
            .iter()
            .filter(|i| i.session_id == *id && i.resolution.as_deref() != Some("undone"))
            .map(|i| i.created_at)
            .filter(|at| now_ms.saturating_sub(*at) < window)
            .max()
            .map(|at| {
                let when = format!("answered {} ago", age(now_ms, Some(at)));
                let said = super::model::summary(s);
                let text = if said.is_empty() {
                    when
                } else {
                    format!("{when} · {said}")
                };
                (text, false)
            })
    }

    /// The level shown at a list row's right edge: only for sessions at shadow or above.
    pub fn assistant_row_level(&self, s: &FleetSession) -> Option<Level> {
        if !self.assistant_on() {
            return None;
        }
        self.snap
            .assistant
            .as_ref()?
            .levels
            .get(&s.info.session_id)
            .copied()
    }

    // -- keys --

    /// Keys in the Assistant mode. Bare letters are commands here (there is no new-session
    /// prompt), and `space` starts a reply as in the session list; the input line only takes
    /// text while a card's reply or a "wrong" note is written.
    pub(super) fn assistant_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        let dismissed = self.assistant.dismissed.take();
        // What the last setting did shows until the next key.
        self.assistant.said = None;
        if let Some(c) = self.assistant.confirm.clone() {
            // Only `y` sends: an Enter meant for something else never does.
            return match key.code {
                KeyCode::Char('y' | 'Y') => {
                    self.assistant.confirm = None;
                    // An agreed reply asked about on its card: the card closes as it goes.
                    if self.assistant.card.as_ref().is_some_and(|k| k.id == c.id) {
                        self.assistant.card = None;
                        self.assistant.draft.clear();
                    }
                    self.assistant_next_after(c.id);
                    Action::AssistantAnswer {
                        id: c.id,
                        text: c.text,
                        force: c.force,
                    }
                }
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    // Leaving the mode drops the question.
                    self.switch_view();
                    Action::None
                }
                KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                    // Not sent: the reply is back on its card's line.
                    self.assistant.confirm = None;
                    self.set_status("not sent", false, now);
                    self.assistant_restore(c.id, c.text);
                    Action::None
                }
                _ => Action::None,
            };
        }
        if self.assistant.picker.is_some() {
            return self.picker_key(key);
        }
        if self.assistant.compose.is_some() {
            return self.compose_key(key);
        }
        if self.assistant.card.is_some() {
            return self.card_key(key, now);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        // `u` right after `x` brings the item back (whatever row is under the cursor now).
        if let Some(id) = dismissed {
            if key.code == KeyCode::Char('u') && !ctrl && !alt {
                return Action::AssistantBringBack(id);
            }
        }
        if ctrl || alt {
            return match key.code {
                KeyCode::Char('s') if ctrl => {
                    self.switch_view();
                    Action::None
                }
                _ => Action::None,
            };
        }
        match key.code {
            KeyCode::Esc if self.help => self.help = false,
            // Back to the list mode it was opened from, as ctrl+n does.
            KeyCode::Esc => self.switch_view(),
            KeyCode::Char('?') => self.help = !self.help,
            KeyCode::Up => self.assistant_step(-1),
            KeyCode::Down => self.assistant_step(1),
            KeyCode::PageUp => self.assistant_step(-(self.page as isize)),
            KeyCode::PageDown => self.assistant_step(self.page as isize),
            KeyCode::Home => self.assistant_step(isize::MIN / 2),
            KeyCode::End => self.assistant_step(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right | KeyCode::Left => match self.assistant.sel.clone() {
                Some(Sel::Handled) => {
                    self.assistant.handled_open = match key.code {
                        KeyCode::Left => false,
                        KeyCode::Right => true,
                        _ => !self.assistant.handled_open,
                    };
                    self.assistant_fix();
                }
                Some(Sel::Item(id)) if key.code == KeyCode::Enter => self.open_card(id, false, now),
                // Into the session, as → does in the session list.
                Some(Sel::Item(_)) if key.code == KeyCode::Right => {
                    return self.assistant_open(now)
                }
                _ => {}
            },
            KeyCode::Char('p') if !shift => self.cycle_profile(),
            KeyCode::Char('P' | 'p') => {
                return Action::AssistantPause(!self.assistant_paused());
            }
            KeyCode::Char('o') => return self.assistant_open(now),
            KeyCode::Char(' ' | 'r') => self.assistant_reply(now),
            KeyCode::Char('w') => self.assistant_wrong(now),
            KeyCode::Char('t' | 'l' | 'L' | 'c' | 'x' | 'u' | 'k' | 'b')
                if self.assistant_guarded(now) => {}
            KeyCode::Char('b') => {
                return match self.assistant_item_at_cursor().cloned() {
                    Some(i) => self.open_pr(&i, now),
                    None => {
                        self.set_status("pick an item first", true, now);
                        Action::None
                    }
                };
            }
            KeyCode::Char('t') => return self.assistant_drive(now),
            KeyCode::Char('l') => return self.assistant_level(false, now),
            KeyCode::Char('L') => return self.assistant_level(true, now),
            KeyCode::Char('c') => return self.assistant_care(now),
            KeyCode::Char('x') => return self.assistant_resolve(Resolve::Dismiss, now),
            KeyCode::Char('u') => return self.assistant_resolve(Resolve::Undo, now),
            KeyCode::Char('k') => return self.assistant_resolve(Resolve::Confirm, now),
            _ => {}
        }
        Action::None
    }

    /// ctrl+c in the mode: cancel a "send anyway?" question, else clear a typed reply or note,
    /// else end the note or the card's writing. False when there is none of that.
    pub(super) fn assistant_interrupt(&mut self, now: Instant) -> bool {
        let st = &mut self.assistant;
        if st.confirm.take().is_some() {
            self.set_status("not sent", false, now);
            return true;
        }
        if !st.draft.is_empty() {
            st.draft.clear();
            return true;
        }
        if st.compose.take().is_some() {
            return true;
        }
        if let Some(card) = st.card.as_mut().filter(|c| c.typing) {
            card.typing = false;
            return true;
        }
        false
    }

    /// Open the card of item `id`: for reading, or (`space`) already writing.
    fn open_card(&mut self, id: i64, writing: bool, now: Instant) {
        self.assistant.draft.clear();
        let mut card = Card::new(id, writing);
        card.opened = Some(now);
        self.assistant.card = Some(card);
        self.help = false;
    }

    /// Keys on the item card. Reading (as it opens with `enter`): letters are commands and any
    /// other is ignored, so nothing typed reaches the session; `space` (or `r`) starts writing,
    /// and a number fills that answer and starts writing. Writing: every key is text, `enter`
    /// sends, and `esc` stops writing and keeps what is typed (the next `esc` closes the card).
    fn card_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && key.code == KeyCode::Char('s') {
            self.switch_view();
            return Action::None;
        }
        if self.assistant.writing() {
            if let Some(a) = self.newline_or_paste(key) {
                return a;
            }
            if self.arrow_in_text(key) {
                return Action::None;
            }
            match key.code {
                KeyCode::Esc => {
                    // The agreed reply, as it was put there, comes back off the line.
                    let agreed = self
                        .assistant
                        .card
                        .as_ref()
                        .is_some_and(|c| c.agreed_on(&self.assistant.draft.text));
                    if agreed {
                        self.assistant.draft.clear();
                    }
                    if let Some(c) = self.assistant.card.as_mut() {
                        c.agreed = None;
                        c.agreed_confirm = None;
                    }
                    self.card_typing(false);
                }
                KeyCode::Tab => return self.card_agree(now),
                KeyCode::Enter => return self.card_send(now),
                KeyCode::PageUp => self.card_scroll(-(self.page as isize)),
                KeyCode::PageDown => self.card_scroll(self.page as isize),
                KeyCode::Up if key.modifiers.is_empty() => self.card_scroll(-1),
                KeyCode::Down if key.modifiers.is_empty() => self.card_scroll(1),
                _ => return self.edit_key(key).unwrap_or(Action::None),
            }
            return Action::None;
        }
        match key.code {
            KeyCode::Esc if self.help => self.help = false,
            KeyCode::Esc => {
                self.assistant.card = None;
                self.assistant.draft.clear();
            }
            // Back to the list, as ← leaves a session in the session list; not with words on
            // the reply line (esc keeps them as it goes).
            KeyCode::Left if key.modifiers.is_empty() && self.assistant.draft.is_empty() => {
                self.help = false;
                self.assistant.card = None;
            }
            // Into the session, as from the list; not with words on the reply line.
            KeyCode::Right if key.modifiers.is_empty() => {
                if !self.assistant.draft.is_empty() {
                    self.set_status(
                        "the reply line has words on it: ctrl+c clears them",
                        true,
                        now,
                    );
                    return Action::None;
                }
                if let Some(i) = self.assistant.card_item() {
                    return self.open_session(&i.session_id, now);
                }
            }
            KeyCode::PageUp => self.card_scroll(-(self.page as isize)),
            KeyCode::PageDown => self.card_scroll(self.page as isize),
            KeyCode::Up if key.modifiers.is_empty() => self.card_scroll(-1),
            KeyCode::Down if key.modifiers.is_empty() => self.card_scroll(1),
            KeyCode::Tab => return self.card_agree(now),
            // Back to writing, with what was left on the line; the next enter sends it.
            KeyCode::Enter => self.card_typing(true),
            KeyCode::Char(' ') if !ctrl && !alt => self.card_typing(true),
            KeyCode::Char('?') if !ctrl && !alt => self.help = !self.help,
            KeyCode::Char(c) if !ctrl && !alt => {
                if let Some(a) = self.card_command(c, now) {
                    return a;
                }
                self.set_status("press space to write", false, now);
            }
            _ => {}
        }
        Action::None
    }

    fn card_typing(&mut self, on: bool) {
        if let Some(c) = self.assistant.card.as_mut() {
            c.typing = on;
        }
    }

    /// Writing starts on the card (a paste does it too).
    pub(super) fn card_start_writing(&mut self) {
        self.card_typing(true);
    }

    /// `enter` on the card: send the reply line.
    fn card_send(&mut self, now: Instant) -> Action {
        let Some(id) = self.assistant.card.as_ref().map(|c| c.id) else {
            return Action::None;
        };
        let text = self.assistant.draft.text.trim().to_owned();
        if text.is_empty() {
            self.set_status("write the answer first, or press its number", true, now);
            return Action::None;
        }
        // Nothing is sent, and nothing typed is lost, for an item the server would refuse.
        match self.assistant.card_item() {
            None => {
                self.set_status("this item is no longer open: esc to go back", true, now);
                return Action::None;
            }
            Some(i) if i.resolution.is_some() => {
                self.set_status("already resolved: nothing sent", true, now);
                return Action::None;
            }
            // A reply the card put on the line (agreed with `tab`, or picked by number) asks once
            // more, naming what it would do, when it is for an item the owner always decides or
            // the keyword screen hits: as the card said when `tab` put it there, or as its words
            // say now.
            Some(i) if self.card_send_risk(&i).is_some() => {
                let risk = self.card_send_risk(&i).unwrap_or_default();
                self.assistant.confirm = Some(Confirm {
                    id,
                    label: item_label(&i),
                    text,
                    reason: String::new(),
                    force: false,
                    risk: Some(risk),
                });
                return Action::None;
            }
            Some(_) => {}
        }
        self.assistant.draft.clear();
        // Done with this one: back to the list, on the next item that needs you.
        self.assistant.card = None;
        self.assistant_next_after(id);
        Action::AssistantAnswer {
            id,
            text,
            force: false,
        }
    }

    /// What sending the reply line to item `i` would do, when it must be asked first: for a
    /// reply the card put there, not one typed by hand. The decision stored when `tab` put it
    /// there, the brief now, or the keyword screen on the words themselves.
    fn card_send_risk(&self, i: &AItem) -> Option<String> {
        let card = self.assistant.card.as_ref()?;
        let draft = self.assistant.draft.text.as_str();
        let agreed = card.agreed_on(draft);
        let picked = agreed || {
            let open = self.assistant_open_of(i);
            is_a_pick(i, card.peek.as_ref(), draft)
                || self
                    .assistant
                    .card_picks(i, open.as_ref(), None)
                    .0
                    .iter()
                    .any(|a| answer_key(a) == answer_key(draft))
        };
        if !picked {
            return None;
        }
        let stored = card.agreed_confirm.clone().filter(|_| agreed);
        let now = self
            .card_brief()
            .filter(|(_, b)| matches!(&b.rec, Rec::Say(r) if r == draft))
            .and_then(|(_, b)| b.confirm);
        stored.or(now).or_else(|| brief::screened_act(draft))
    }

    /// `tab` on the card: agree with what it recommends. A reply goes on the empty reply line
    /// (nothing is sent: `enter` sends it, `esc` takes it back off); taking it off the list,
    /// opening the session or keeping a sent reply happen at once, and leaving it goes on to
    /// the next item. Words the owner typed are never touched, and a `tab` right after the card
    /// opened is dropped.
    fn card_agree(&mut self, now: Instant) -> Action {
        let Some(card) = self.assistant.card.as_ref() else {
            return Action::None;
        };
        if card.opened.is_some_and(|t| now < t + AGREE_AFTER) {
            return Action::None;
        }
        if !self.assistant.draft.is_empty() {
            return Action::None;
        }
        let Some((i, b)) = self.card_brief() else {
            return Action::None;
        };
        match b.rec {
            Rec::Say(text) => {
                self.assistant.draft.set(&text);
                if let Some(c) = self.assistant.card.as_mut() {
                    c.agreed = Some(text);
                    c.agreed_confirm = b.confirm;
                    c.typing = true;
                }
                Action::None
            }
            Rec::TakeOff => self.card_command('x', now).unwrap_or(Action::None),
            Rec::Open => self.open_session(&i.session_id, now),
            Rec::Keep => self.card_command('k', now).unwrap_or(Action::None),
            Rec::Leave(_) => {
                self.help = false;
                self.assistant.card = None;
                self.assistant_select_after(i.id);
                self.set_status("left as it is", false, now);
                Action::None
            }
            Rec::NoLean(_) => {
                self.set_status("no lean here: space to write your own", false, now);
                Action::None
            }
        }
    }

    /// Put the cursor on the item that needs you after item `id` (round to the first), where
    /// there is another; else leave it where it is.
    fn assistant_next_after(&mut self, id: i64) {
        let ids: Vec<i64> = match &self.assistant.overview {
            Some(ov) => self.assistant_items(&ov.needs_you).map(|i| i.id).collect(),
            None => return,
        };
        let next = match ids.iter().position(|&i| i == id) {
            Some(p) => ids[p + 1..].iter().chain(&ids[..p]).next().copied(),
            None => ids.first().copied(),
        };
        if let Some(n) = next {
            self.assistant.sel = Some(Sel::Item(n));
            self.assistant_fix();
        }
    }

    /// A command key on the card while reading; `None` when `c` is no command here.
    fn card_command(&mut self, c: char, now: Instant) -> Option<Action> {
        let i = self.assistant.card_item()?;
        let open = self.assistant_open_of(&i);
        if let Some(d) = c.to_digit(10).filter(|d| (1..=9).contains(d)) {
            // A number fills the line with that answer (it isn't sent) and starts writing.
            let b = self.card_brief().map(|(_, b)| b);
            let (list, _) = self.assistant.card_picks(&i, open.as_ref(), b.as_ref());
            if d as usize > list.len() {
                return None;
            }
            // A reply of the owner's own is never swapped for an answer; one picked and left
            // as it was is.
            let draft = &self.assistant.draft.text;
            let peek = self.assistant.card.as_ref().and_then(|c| c.peek.as_ref());
            let picked = is_a_pick(&i, peek, draft)
                || list.iter().any(|a| answer_key(a) == answer_key(draft));
            if !draft.is_empty() && !picked {
                self.set_status("esc again to clear first", false, now);
                return Some(Action::None);
            }
            let answer = list.get(d as usize - 1)?.clone();
            self.assistant.draft.set(&answer);
            self.card_typing(true);
            return Some(Action::None);
        }
        match c {
            'r' => {
                self.card_typing(true);
                Some(Action::None)
            }
            'o' => Some(self.open_session(&i.session_id, now)),
            't' => Some(self.drive_session(&i.session_id)),
            // The project's level, from the picker the list uses (the cursor is on this item).
            'l' if self.assistant.sel == Some(Sel::Item(i.id)) => {
                Some(self.assistant_level(false, now))
            }
            'b' => Some(self.open_pr(&i, now)),
            // Off the list, as `x` there: back to the list, on the next row; `u` right after
            // brings it back.
            'x' if !SENT_KINDS.contains(&i.kind.as_str()) => {
                if !self.assistant.draft.is_empty() {
                    self.set_status(
                        "the reply line has words on it: ctrl+c clears them",
                        true,
                        now,
                    );
                    return Some(Action::None);
                }
                self.help = false;
                self.assistant.card = None;
                self.assistant_select_after(i.id);
                self.assistant.dismissed = Some(i.id);
                Some(Action::AssistantDismiss(i.id))
            }
            'u' if sent_and_open(&i) => Some(Action::AssistantUndo(i.id)),
            'k' if reviewable(&i) => Some(Action::AssistantConfirm(i.id)),
            'w' if reviewable(&i) => {
                let kept = std::mem::take(&mut self.assistant.draft.text);
                self.assistant.draft.clear();
                self.assistant.compose = Some(Compose {
                    id: i.id,
                    label: item_label(&i),
                    kept,
                });
                Some(Action::None)
            }
            _ => None,
        }
    }

    /// Put the cursor on the item row after item `id` (Needs you, then To check), else the one
    /// before it: where it lands once `id` leaves the list.
    fn assistant_select_after(&mut self, id: i64) {
        let ids: Vec<i64> = match &self.assistant.overview {
            Some(ov) => self
                .assistant_items(&ov.needs_you)
                .chain(self.assistant_items(&ov.to_check))
                .map(|i| i.id)
                .collect(),
            None => return,
        };
        let Some(p) = ids.iter().position(|&i| i == id) else {
            return;
        };
        let next = ids
            .get(p + 1)
            .or_else(|| p.checked_sub(1).and_then(|q| ids.get(q)));
        if let Some(&n) = next {
            self.assistant.sel = Some(Sel::Item(n));
            self.assistant_fix();
        }
    }

    /// `b`: the item's pull request in the browser (the first open one), when it has one with a
    /// plain web link.
    fn open_pr(&mut self, i: &AItem, now: Instant) -> Action {
        match self.assistant_open_of(i).and_then(|o| o.url()) {
            Some(url) => Action::OpenUrl(url),
            None => {
                self.set_status("no pull request to open here", true, now);
                Action::None
            }
        }
    }

    /// Whether keys that act at once are ignored now (see [`DISPLACED_FOR`]); says so when so.
    fn assistant_guarded(&mut self, now: Instant) -> bool {
        let guarded = self.assistant.guard_until.is_some_and(|t| now < t);
        if guarded {
            self.set_status("the list just changed: move or press again", false, now);
        }
        guarded
    }

    /// Keys while a "that was wrong" note is typed.
    fn compose_key(&mut self, key: KeyEvent) -> Action {
        if let Some(a) = self.newline_or_paste(key) {
            return a;
        }
        if self.arrow_in_text(key) {
            return Action::None;
        }
        match key.code {
            KeyCode::Esc => {
                if let Some(c) = self.assistant.compose.take() {
                    self.assistant.draft.set(&c.kept);
                }
                Action::None
            }
            KeyCode::Enter => {
                let text = self.assistant.draft.text.trim().to_owned();
                let Some(Compose { id, kept, .. }) = self.assistant.compose.take() else {
                    return Action::None;
                };
                self.assistant.draft.set(&kept);
                Action::AssistantWrong {
                    id,
                    text: Some(text).filter(|t| !t.is_empty()),
                }
            }
            _ => self.edit_key(key).unwrap_or(Action::None),
        }
    }

    /// `space` (or `r`) on the list: the card of the item under the cursor, already writing.
    fn assistant_reply(&mut self, now: Instant) {
        match self.assistant_item_at_cursor() {
            Some(i) => {
                let id = i.id;
                self.open_card(id, true, now);
            }
            None => self.set_status("pick an item first", true, now),
        }
    }

    /// `w` ("that was wrong") on the item under the cursor.
    fn assistant_wrong(&mut self, now: Instant) {
        let Some(i) = self.assistant_item_at_cursor() else {
            self.set_status("pick an item first", true, now);
            return;
        };
        let (id, label) = (i.id, item_label(i));
        if !SENT_KINDS.contains(&i.kind.as_str()) && i.kind != "would_reply" {
            self.set_status("nothing was sent for this item", true, now);
            return;
        }
        self.assistant.draft.clear();
        self.assistant.compose = Some(Compose {
            id,
            label,
            kept: String::new(),
        });
    }

    fn assistant_open(&mut self, now: Instant) -> Action {
        let Some(i) = self.assistant_item_at_cursor() else {
            self.set_status("pick an item first", true, now);
            return Action::None;
        };
        let session = i.session_id.clone();
        self.open_session(&session, now)
    }

    /// Attach to a session (the full-screen view), when it is online.
    fn open_session(&mut self, session_id: &str, now: Instant) -> Action {
        match self
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == session_id)
        {
            Some(s) => Action::Attach(s.clone()),
            None => {
                self.set_status("that session is not online", true, now);
                Action::None
            }
        }
    }

    fn assistant_drive(&mut self, now: Instant) -> Action {
        let Some(i) = self.assistant_item_at_cursor() else {
            self.set_status("pick an item first", true, now);
            return Action::None;
        };
        let session = i.session_id.clone();
        self.drive_session(&session)
    }

    /// Take a session over, or hand it back, as the server last said it stands.
    fn drive_session(&mut self, session_id: &str) -> Action {
        Action::AssistantDriving {
            session_id: session_id.to_owned(),
            on: !self.assistant.driving.contains(session_id),
        }
    }

    /// `l`: the level of the project under the cursor (of an item's project too); `L`: the
    /// override of an item's own session. Opens the footer's picker on the stored level (the
    /// one in effect when none is stored, or the one just sent until a fetch says otherwise),
    /// with the values above the profile's cap shown but not pickable.
    fn assistant_level(&mut self, session: bool, now: Instant) -> Action {
        let rows = self.assistant_rows();
        let (scope, label, profile, current, cap) = match rows.into_iter().nth(self.assistant.idx) {
            Some(Row::Item(_)) if session && self.assistant_paused() => {
                self.set_status(
                    "paused: levels are capped at shadow, so a session's level can't be set; resume first",
                    true,
                    now,
                );
                return Action::None;
            }
            Some(Row::Item(i)) if session => {
                let (base, cap) = match self.assistant_session_levels(&i.session_id) {
                    Some(l) => (
                        l.stored.unwrap_or(l.level),
                        l.max_level.unwrap_or(Level::Autopilot),
                    ),
                    None => (self.assistant_level_of(i), Level::Autopilot),
                };
                (
                    Scope::Session(i.session_id.clone()),
                    item_label(i),
                    i.profile.clone(),
                    base,
                    cap,
                )
            }
            Some(Row::Item(i)) if i.project.is_empty() => {
                self.set_status(
                    "this session has no project: L sets its own level",
                    true,
                    now,
                );
                return Action::None;
            }
            Some(Row::Item(i)) => {
                let (base, cap) = self.assistant_project_base(&i.profile, &i.project, i.level);
                (
                    Scope::Project {
                        profile: i.profile.clone(),
                        project: i.project.clone(),
                    },
                    i.project.clone(),
                    i.profile.clone(),
                    base,
                    cap,
                )
            }
            Some(Row::Project(p)) if !session => {
                let (base, cap) = self.assistant_project_base(&p.profile, &p.project, p.level);
                (
                    Scope::Project {
                        profile: p.profile.clone(),
                        project: p.project.clone(),
                    },
                    p.project.clone(),
                    p.profile.clone(),
                    base,
                    cap,
                )
            }
            _ => {
                let what = if session {
                    "an item to set its session"
                } else {
                    "a project or an item"
                };
                self.set_status(format!("pick {what} first"), true, now);
                return Action::None;
            }
        };
        if cap == Level::Off {
            // Not an error: the profile's owner chose it.
            let who = if profile.is_empty() {
                "This profile".to_owned()
            } else {
                self.profile_label(&profile)
            };
            self.set_status(
                format!("{who} is capped at off (max_level in the server's config)"),
                false,
                now,
            );
            return Action::None;
        }
        let current = self.assistant.sent_level(&scope).unwrap_or(current);
        let at = LEVELS.iter().position(|l| *l == current).unwrap_or(0);
        self.assistant.picker = Some(Picker {
            scope,
            label,
            cap: Some(cap),
            at,
            was: at,
        });
        Action::None
    }

    fn assistant_care(&mut self, now: Instant) -> Action {
        let rows = self.assistant_rows();
        let (scope, label, current) = match rows.into_iter().nth(self.assistant.idx) {
            Some(Row::Item(i)) if !i.project.is_empty() => (
                Scope::Project {
                    profile: i.profile.clone(),
                    project: i.project.clone(),
                },
                i.project.clone(),
                self.assistant_care_of(i),
            ),
            Some(Row::Project(p)) => (
                Scope::Project {
                    profile: p.profile.clone(),
                    project: p.project.clone(),
                },
                p.project.clone(),
                p.care,
            ),
            _ => {
                self.set_status("pick a project or an item first", true, now);
                return Action::None;
            }
        };
        let current = self.assistant.sent_care(&scope).unwrap_or(current);
        let at = CARES.iter().position(|c| *c == current).unwrap_or(0);
        self.assistant.picker = Some(Picker {
            scope,
            label,
            cap: None,
            at,
            was: at,
        });
        Action::None
    }

    /// Keys while the footer's picker is open: ←/→ (or the key that opened it) choose,
    /// `enter` sets it, `esc` cancels.
    fn picker_key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(picker) = self.assistant.picker.as_mut() else {
            return Action::None;
        };
        match key.code {
            KeyCode::Char('s') if ctrl => {
                self.switch_view();
            }
            KeyCode::Left | KeyCode::Up => picker.step(-1),
            KeyCode::Right | KeyCode::Down | KeyCode::Tab => picker.step(1),
            KeyCode::Char('l' | 'L') if picker.cap.is_some() => picker.step(1),
            KeyCode::Char('c') if picker.cap.is_none() => picker.step(1),
            KeyCode::Esc => self.assistant.picker = None,
            KeyCode::Enter => {
                let Some(picker) = self.assistant.picker.take() else {
                    return Action::None;
                };
                let sent = Sent {
                    scope: picker.scope.clone(),
                    label: picker.label.clone(),
                    level: None,
                    care: None,
                    was_level: None,
                    was_care: None,
                    was_effective: self.assistant_effective(&picker.scope),
                    shown_from: None,
                };
                if picker.cap.is_none() {
                    let care = CARES[picker.at];
                    self.assistant.send(Sent {
                        care: Some(care),
                        was_care: Some(CARES[picker.was]),
                        ..sent
                    });
                    return Action::AssistantSetting {
                        scope: picker.scope,
                        level: None,
                        care: Some(care),
                    };
                }
                if !picker.allowed(picker.at) {
                    // Opened on a level above the cap and left there: nothing to set.
                    return Action::None;
                }
                let level = LEVELS[picker.at];
                self.assistant.send(Sent {
                    level: Some(level),
                    was_level: Some(LEVELS[picker.was]),
                    ..sent
                });
                return Action::AssistantSetting {
                    scope: picker.scope,
                    level: Some(level),
                    care: None,
                };
            }
            _ => {}
        }
        Action::None
    }

    /// The level in effect for `scope` as last fetched: a project's, or a session's.
    fn assistant_effective(&self, scope: &Scope) -> Option<Level> {
        match scope {
            Scope::Project { profile, project } => self
                .assistant
                .fetched_projects
                .iter()
                .find(|p| p.profile == *profile && p.project == *project)
                .map(|p| p.level),
            Scope::Session(sid) => self.assistant_session_levels(sid).map(|l| l.level),
        }
    }

    /// The picker's second footer line: what the highlighted value does, and where it is now.
    pub fn assistant_picker_detail(&self) -> Option<Line<'static>> {
        let p = self.assistant.picker.as_ref()?;
        let (said, now) = match p.cap {
            Some(_) => (level_sentence(LEVELS[p.at]), LEVELS[p.was].as_str()),
            None => (care_sentence(CARES[p.at]), CARES[p.was].as_str()),
        };
        Some(Line::styled(
            format!("  {said} Now: {now}."),
            Style::new().fg(GREY),
        ))
    }

    /// What the last setting did, until the next key in the mode.
    pub fn assistant_said(&self) -> Option<&str> {
        self.assistant.said.as_deref()
    }

    /// The server stored the `level` or `care` sent for `scope` (`answer`: the setting as
    /// stored and the level in effect): say what it did and what it covers of what is listed,
    /// in the footer until the next key while in the mode, else in the status line. A level
    /// raised to one that judges looks again at what was listed below it (the server does);
    /// anything else applies to what comes next.
    pub fn assistant_setting_said(
        &mut self,
        scope: &Scope,
        level: Option<Level>,
        care: Option<Care>,
        answer: &serde_json::Value,
        now: Instant,
    ) {
        let sent = self
            .assistant
            .sent
            .iter()
            .find(|s| s.is_out(scope, level, care))
            .cloned();
        let label = sent.as_ref().map_or_else(
            || match scope {
                Scope::Project { project, .. } => project.clone(),
                Scope::Session(_) => "the session".to_owned(),
            },
            |s| s.label.clone(),
        );
        let word = |k: &str| answer[k].as_str().map(str::to_owned);
        let mut text = if level.is_some() {
            let at = match (word("level"), word("effective")) {
                (Some(l), Some(e)) if l != e => format!("{l} (capped at {e})"),
                (Some(l), _) => l,
                (None, Some(e)) => format!("the default ({e})"),
                (None, None) => "the default".to_owned(),
            };
            let was = sent
                .as_ref()
                .and_then(|s| s.was_level)
                .filter(|w| Some(*w) != level);
            match was {
                Some(w) => format!("{label} is now at {at} (was {})", w.as_str()),
                None => format!("{label} is now at {at}"),
            }
        } else {
            let at = word("care").unwrap_or_else(|| "the default".to_owned());
            let was = sent
                .as_ref()
                .and_then(|s| s.was_care)
                .filter(|w| Some(*w) != care);
            match was {
                Some(w) => format!("{label} care is now {at} (was {})", w.as_str()),
                None => format!("{label} care is now {at}"),
            }
        };
        let listed: Vec<&AItem> = self
            .assistant
            .overview
            .iter()
            .flat_map(|ov| ov.needs_you.iter().chain(&ov.to_check))
            .filter(|i| !SENT_KINDS.contains(&i.kind.as_str()))
            .filter(|i| match scope {
                Scope::Project { profile, project } => {
                    i.profile == *profile && i.project == *project
                }
                Scope::Session(sid) => i.session_id == *sid,
            })
            .collect();
        // As the server compares them: the levels in effect, under the pause.
        let paused = self.assistant_paused();
        let cap = |l: Level| if paused { l.min(Level::Shadow) } else { l };
        let effective = serde_json::from_value::<Level>(answer["effective"].clone())
            .ok()
            .map(cap);
        let before = sent.as_ref().and_then(|s| s.was_effective).map(cap);
        // What the server looks at again (see its `look_again`): filed below the new level and
        // below one that sends, in a session that is online and, for a project, has no level
        // of its own.
        let online = |sid: &str| {
            self.snap
                .sessions
                .iter()
                .any(|s| s.info.session_id == sid && s.offline_since.is_none())
        };
        let own_level = |sid: &str| {
            matches!(scope, Scope::Project { .. })
                && self
                    .assistant_session_levels(sid)
                    .is_some_and(|l| l.stored.is_some())
        };
        let again = match (level, effective, before) {
            (Some(_), Some(e), Some(b)) if e > b && e.judges() => listed
                .iter()
                .filter(|i| i.level < e && !i.level.sends())
                .filter(|i| online(&i.session_id) && !own_level(&i.session_id))
                .count(),
            _ => 0,
        };
        let rest = match (again, listed.len()) {
            (1, _) => {
                "I'll look again at the one already listed, unless it is busy or yours.".to_owned()
            }
            (n, _) if n > 1 => {
                format!("I'll look again at the {n} already listed, unless one is busy or yours.")
            }
            (_, 0) => "It applies to what comes next.".to_owned(),
            (_, 1) => {
                "It applies to what comes next; the one already listed stays as it is.".to_owned()
            }
            (_, n) => {
                format!("It applies to what comes next; the {n} already listed stay as they are.")
            }
        };
        text.push_str(". ");
        text.push_str(&rest);
        if self.mode == ViewMode::Assistant {
            self.assistant.said = Some(text);
        } else {
            self.set_status(text, false, now);
        }
    }

    /// The footer while the level or care picker is open: the values, the one chosen in
    /// brackets, those above the cap dim.
    pub fn assistant_picker_line(&self) -> Option<Line<'static>> {
        let p = self.assistant.picker.as_ref()?;
        let grey = Style::new().fg(GREY);
        let (what, names): (&str, Vec<&str>) = match p.cap {
            Some(_) => ("level", LEVELS.iter().map(|l| l.as_str()).collect()),
            None => ("care", CARES.iter().map(|c| c.as_str()).collect()),
        };
        let mut spans = vec![Span::styled(format!("  {} {what}: ", p.label), grey)];
        for (n, name) in names.iter().enumerate() {
            if n > 0 {
                spans.push(Span::styled(" · ", grey));
            }
            if n == p.at {
                spans.push(Span::styled(
                    format!("[{name}]"),
                    Style::new().fg(LAVENDER).add_modifier(Modifier::BOLD),
                ));
            } else if p.allowed(n) {
                spans.push(Span::raw(name.to_string()));
            } else {
                spans.push(Span::styled(
                    format!("{name} (capped)"),
                    grey.add_modifier(Modifier::DIM),
                ));
            }
        }
        spans.push(Span::styled("  ←/→ choose · enter set · esc cancel", grey));
        Some(Line::from(spans))
    }

    fn assistant_resolve(&mut self, what: Resolve, now: Instant) -> Action {
        if let (Resolve::Dismiss, Some(p)) = (&what, self.assistant_project_at_cursor()) {
            // `x` on a project: its level suggestion, until its figures change.
            if p.suggestion.is_none() {
                self.set_status("no suggestion to dismiss here", true, now);
                return Action::None;
            }
            return Action::AssistantDismissSuggestion {
                profile: p.profile.clone(),
                project: p.project.clone(),
            };
        }
        let Some(i) = self.assistant_item_at_cursor() else {
            self.set_status("pick an item first", true, now);
            return Action::None;
        };
        let id = i.id;
        match what {
            Resolve::Dismiss => {
                self.assistant.dismissed = Some(id);
                Action::AssistantDismiss(id)
            }
            Resolve::Undo if SENT_KINDS.contains(&i.kind.as_str()) => Action::AssistantUndo(id),
            Resolve::Undo => {
                self.set_status("nothing was sent for this item", true, now);
                Action::None
            }
            Resolve::Confirm if reviewable(i) => Action::AssistantConfirm(id),
            Resolve::Confirm => {
                self.set_status("only a reply sent or one it would have sent", true, now);
                Action::None
            }
        }
    }

    // -- the screen --

    /// The input line's hint in the mode: what is being asked or written, else what `space`
    /// and `enter` do on the row under the cursor.
    pub fn assistant_placeholder(&self) -> String {
        let b = self.card_brief().map(|(_, b)| b);
        if let Some(h) = self
            .assistant
            .hint(self.assistant_card_open().as_ref(), b.as_ref())
        {
            return h;
        }
        match self.assistant_rows().into_iter().nth(self.assistant.idx) {
            Some(Row::Item(i)) if SENT_KINDS.contains(&i.kind.as_str()) => {
                format!("enter for the card of {}", item_label(i))
            }
            Some(Row::Item(i)) if plain_loose_end(i) => format!(
                "enter to see what {} left open · space to tell it what to do",
                item_label(i)
            ),
            Some(Row::Item(i)) => {
                format!("space to reply to {} · enter for the card", item_label(i))
            }
            Some(Row::Handled) => "enter to show or hide what was handled".into(),
            Some(Row::Project(p)) => format!("l to change the level of {}, c its care", p.project),
            None => "? for keys".into(),
        }
    }

    /// The footer in the mode: the question or writing in hand, the card's keys, else the keys
    /// of the row under the cursor.
    pub fn assistant_footer(&self) -> String {
        if let Some(p) = self.assistant.prompt() {
            return p;
        }
        let level = self
            .assistant
            .card_item()
            .map(|i| self.assistant_level_of(&i));
        let b = self.card_brief().map(|(_, b)| b);
        if let Some(h) =
            self.assistant
                .card_hint(self.assistant_card_open().as_ref(), level, b.as_ref())
        {
            return h;
        }
        let row = self.assistant_rows().into_iter().nth(self.assistant.idx);
        let pr = match &row {
            Some(Row::Item(i)) => self.assistant_open_of(i).is_some_and(|o| o.url().is_some()),
            _ => false,
        };
        let mut keys: Vec<&str> = match row {
            Some(Row::Item(i)) if sent_and_open(i) => {
                vec![
                    "enter card",
                    "k keep",
                    "u undo",
                    "w wrong",
                    "→ open",
                    "t take over",
                ]
            }
            Some(Row::Item(i)) if SENT_KINDS.contains(&i.kind.as_str()) => {
                vec!["enter card", "→ open", "t take over"]
            }
            Some(Row::Item(i)) if reviewable(i) => vec![
                "space reply",
                "enter card",
                "→ open",
                "k would've been right",
                "w wrong",
                "x off the list",
            ],
            Some(Row::Item(i)) if plain_loose_end(i) => vec![
                "enter card",
                "space write",
                "→ open",
                "t take over",
                "x off the list",
            ],
            Some(Row::Item(_)) => vec![
                "space reply",
                "enter card",
                "→ open",
                "t take over",
                "x off the list",
            ],
            Some(Row::Handled) => vec!["enter show / hide"],
            Some(Row::Project(p)) if p.suggestion.is_some() => {
                vec![
                    "l level",
                    "c care",
                    "x dismiss the suggestion",
                    "P pause all",
                ]
            }
            Some(Row::Project(_)) => vec!["l level", "c care", "P pause all"],
            None => vec![],
        };
        if pr {
            // Before `→ open`, as on the card.
            let at = keys
                .iter()
                .position(|k| *k == "→ open")
                .unwrap_or(keys.len());
            keys.insert(at, "b open PR");
        }
        if self.assistant_paused() {
            keys.retain(|k| *k != "P pause all");
            keys.push("P resume");
        }
        keys.push("? help");
        keys.join(" · ")
    }

    /// The item card's lines and the links on them. It leads with the brief: what is going on,
    /// what is open, what it needs of the owner and what the assistant would say or do (and
    /// why); then the other answers (the session's options, suggested or ready-made replies, and
    /// the keys that answer too); then, under `more`, what the session said, Recent and Notes.
    /// The reply line is the bottom input, which the layout pins.
    pub(super) fn assistant_card_lines(&self, width: usize, now_ms: u64) -> CardLines {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let lavender = Style::new().fg(LAVENDER);
        let cw = width.min(CARD_WIDTH);
        let room = cw.saturating_sub(2).max(1);
        let mut out = CardLines::default();
        let Some(card) = &self.assistant.card else {
            return out;
        };
        let Some(i) = self.assistant.card_item() else {
            let text = if self.assistant.overview.is_none() {
                " loading…"
            } else {
                " This item is no longer open: it was answered, dismissed or the session moved on. esc to go back."
            };
            out.extend(
                wrap(text.trim_start(), room)
                    .into_iter()
                    .map(|l| Line::styled(format!(" {l}"), grey)),
            );
            return out;
        };
        let open = self.assistant_open_of(&i);
        let none = Open::default();
        let o = open.as_ref().unwrap_or(&none);

        // Header: "project · session" on the left; the kind, level, care and how long on the
        // right.
        let care = self.assistant_care_of(&i);
        let how_long = age(now_ms, Some(i.created_at));
        let sent = SENT_KINDS.contains(&i.kind.as_str());
        let when = if sent {
            format!("answered {how_long} ago")
        } else if self.assistant_to_check(i.id) {
            format!("open {how_long}")
        } else {
            format!("waiting {how_long}")
        };
        let level_now = self.assistant_level_of(&i);
        let kind = brief::kind_word(&i, open.as_ref());
        let right = if sent {
            format!("{} · {} · {when}", level_now.as_str(), care.as_str())
        } else {
            format!(
                "{kind} · {} · {} · {when}",
                level_now.as_str(),
                care.as_str()
            )
        };
        let left = item_label(&i);
        let (lw, rw) = (left.chars().count(), right.chars().count());
        if 1 + lw + 2 + rw < cw {
            out.push(Line::from(vec![
                Span::styled(format!(" {left}"), bold),
                Span::raw(" ".repeat(cw - 1 - lw - rw - 1)),
                Span::styled(right, grey),
            ]));
        } else {
            out.push(Line::styled(format!(" {}", truncate(&left, room)), bold));
            out.push(Line::styled(format!(" {}", truncate(&right, room)), grey));
        }
        out.push(Line::styled(
            format!(" {}", "─".repeat(room)),
            Style::new().fg(DARK_GREY),
        ));

        let b = self.assistant_brief_of(&i, Some(card), now_ms);
        let peek = item_peek(&i, card.peek.as_ref());
        let said = card_said(card, &i, peek);
        let target = self
            .assistant_session_of(&i)
            .and_then(|s| self.link_target(s));
        let linker = Linker {
            target: target.as_ref(),
            prs: &o.prs,
        };
        let text_w = cw.saturating_sub(LABEL_W + 1).max(8);
        let label = |l: &str| Span::styled(format!(" {}", pad(l, LABEL_W - 1)), grey);
        let indent = || Span::raw(" ".repeat(LABEL_W));

        // What is going on, in two lines at most.
        out.wrapped(
            vec![label("Going on")],
            vec![indent()],
            &b.going_on,
            linker,
            text_w,
            Some(2),
            Style::new(),
        );

        // What it has open: its PRs, and the work still running.
        let mut lead = Some(label("Open"));
        for p in &o.prs {
            out.push(pr_line(p, cw, lead.take().unwrap_or_else(indent)));
        }
        if let Some(r) = &o.running {
            let quiet = now_ms.saturating_sub(i.created_at);
            let text = if quiet >= 3600 * 1000 && !sent {
                format!("{r}, still running {how_long} after its last word")
            } else {
                format!("{r}, still running")
            };
            out.push(Line::from(vec![
                lead.take().unwrap_or_else(indent),
                Span::raw(truncate(&text, text_w)),
            ]));
        }

        // A reply the assistant sent: what it was asked, and what it said.
        if sent {
            if let Some(q) = brief::question_text(&i, peek) {
                out.wrapped(
                    vec![label("It asked")],
                    vec![indent()],
                    &q,
                    linker,
                    text_w,
                    Some(3),
                    Style::new(),
                );
            }
            let head = if i.kind == "guessed" {
                "I guessed"
            } else {
                "I answered"
            };
            let reply = i
                .reply
                .as_deref()
                .map(one_line)
                .filter(|r| !r.is_empty())
                .map_or_else(|| "(not kept)".to_owned(), |r| format!("\"{r}\""));
            for (n, l) in wrap(&reply, text_w).into_iter().enumerate() {
                let lead = if n == 0 { label(head) } else { indent() };
                out.push(Line::from(vec![lead, Span::styled(l, bold)]));
            }
        }

        // What it needs of the owner: amber when something is, with an always-ask risk named.
        let needs_style = if b.needs_amber {
            Style::new().fg(AMBER)
        } else {
            grey
        };
        let risk = risk_tag(&i)
            .map(|(t, red)| {
                vec![Span::styled(
                    t,
                    if red { Style::new().fg(RED) } else { bold },
                )]
            })
            .unwrap_or_default();
        out.wrapped_right(
            vec![label("Needs you")],
            vec![indent()],
            &b.needs,
            linker,
            (text_w, cw.saturating_sub(1)),
            risk,
            needs_style,
        );

        // What the assistant would say or do, `tab` to agree, and why.
        let (list, source) = self.assistant.card_picks(&i, open.as_ref(), Some(&b));
        let rec_key = match &b.rec {
            Rec::Say(t) => Some(answer_key(t)),
            _ => None,
        };
        let rec_n = rec_key
            .as_ref()
            .and_then(|k| list.iter().position(|a| answer_key(a) == *k));
        let typed = !self.assistant.draft.is_empty();
        let key = |k: &str, w: &str| {
            vec![
                Span::styled(k.to_owned(), lavender),
                Span::styled(format!(" {w}"), grey),
            ]
        };
        let right: Vec<Span<'static>> = match &b.rec {
            _ if typed => Vec::new(),
            Rec::Open => key("tab", "open"),
            Rec::Keep => key("tab", "keep"),
            Rec::NoLean(_) => {
                let mut parts: Vec<Vec<Span<'static>>> = Vec::new();
                match list.len() {
                    0 => {}
                    1 => parts.push(key("1", "pick")),
                    n => parts.push(key(&format!("1-{n}"), "pick")),
                }
                if o.url().is_some() {
                    parts.push(key("b", "look"));
                }
                let mut spans = Vec::new();
                for (n, p) in parts.into_iter().enumerate() {
                    if n > 0 {
                        spans.push(Span::styled(" · ", grey));
                    }
                    spans.extend(p);
                }
                spans
            }
            _ => key("tab", "agree"),
        };
        let right_w: usize = right.iter().map(Span::width).sum();
        let room_for = |w: usize| {
            if right_w > 0 {
                w.saturating_sub(right_w + 2).max(8)
            } else {
                w
            }
        };
        // The number only for the session's own options: a ready-made reply is on the `Or`
        // line with its mark.
        let from_options = source == Source::Options;
        let (head, number, words, style) = match &b.rec {
            Rec::Say(t) => (
                "I'd say",
                rec_n
                    .filter(|_| from_options)
                    .map(|n| format!("{}  ", n + 1)),
                format!("\"{t}\""),
                bold,
            ),
            other => (
                "I'd do",
                None,
                other.words().unwrap_or_default(),
                Style::new(),
            ),
        };
        let number_w = number.as_ref().map_or(0, |n| n.chars().count());
        for (n, l) in wrap(&words, room_for(text_w.saturating_sub(number_w)))
            .into_iter()
            .enumerate()
        {
            let mut spans = vec![if n == 0 { label(head) } else { indent() }];
            match &number {
                Some(num) if n == 0 => spans.push(Span::styled(num.clone(), lavender)),
                Some(num) => spans.push(Span::raw(" ".repeat(num.chars().count()))),
                None => {}
            }
            spans.push(Span::styled(l, style));
            out.push(Line::from(spans));
            if n == 0 && right_w > 0 {
                out.right_align(right.clone(), cw.saturating_sub(1));
            }
        }
        if let Some(why) = brief::why_line(&b, level_now) {
            for l in wrap(&why, text_w) {
                out.push(Line::from(vec![indent(), Span::styled(l, grey)]));
            }
        }

        // The session's questions as it asked them, when its options aren't the numbered
        // answers (several questions, pick any, or the assistant's own answers).
        let questions = asked(peek);
        if !questions.is_empty() && !from_options && !sent {
            let several = questions.len() > 1;
            for (n, q) in questions.iter().enumerate() {
                out.push(Line::raw(""));
                if several {
                    let head = q
                        .header
                        .as_deref()
                        .map(str::trim)
                        .filter(|h| !h.is_empty())
                        .map_or_else(|| format!("Question {}", n + 1), str::to_owned);
                    out.push(Line::styled(format!(" {head}"), bold));
                    out.wrapped(
                        vec![Span::raw(" ")],
                        vec![Span::raw(" ")],
                        q.question.trim(),
                        linker,
                        room,
                        None,
                        Style::new(),
                    );
                }
                if q.multi_select {
                    out.push(Line::styled("   (pick any)", grey));
                }
                for opt in &q.options {
                    let label = one_line(&opt.label);
                    let style = if opt.recommended() {
                        Style::new().fg(GREEN)
                    } else {
                        Style::new()
                    };
                    for (k, l) in wrap(&label, room.saturating_sub(6).max(8))
                        .into_iter()
                        .enumerate()
                    {
                        let lead = if k == 0 { "   ·  " } else { "      " };
                        out.push(Line::from(vec![
                            Span::styled(lead, lavender),
                            Span::styled(l, style),
                        ]));
                    }
                    if let Some(d) = opt.description.as_deref().map(str::trim) {
                        for l in wrap(d, room.saturating_sub(6).max(8)) {
                            out.push(Line::styled(format!("      {l}"), grey));
                        }
                    }
                }
            }
        }

        // The other answers: the numbered ones, then the keys that answer too.
        let draft = self.assistant.draft.text.trim().to_owned();
        let picked = list
            .iter()
            .position(|a| !draft.is_empty() && answer_key(a) == answer_key(&draft));
        let pick_style = |n: usize| -> (Style, Style) {
            match picked {
                None => (lavender, Style::new()),
                Some(p) if p == n => {
                    let s = lavender.add_modifier(Modifier::BOLD);
                    (s, s)
                }
                Some(_) => (grey, grey),
            }
        };
        let mine = Span::styled("  ← I'd pick", lavender.add_modifier(Modifier::BOLD));
        let keys: Vec<Vec<Span<'static>>> = or_keys(&i, o)
            .into_iter()
            .map(|(k, w)| {
                vec![
                    Span::styled(k.to_owned(), lavender),
                    Span::styled(format!("  {w}"), grey),
                ]
            })
            .collect();
        let described = from_options
            && questions
                .first()
                .is_some_and(|q| q.options.iter().any(|o| has_text(o.description.as_deref())));
        out.push(Line::raw(""));
        if described {
            let q = &questions[0];
            let tag_w = mine.width();
            let label_w = q
                .options
                .iter()
                .take(9)
                .enumerate()
                .map(|(n, o)| {
                    option_label(&o.label).chars().count()
                        + if rec_n == Some(n) { tag_w } else { 0 }
                })
                .max()
                .unwrap_or(0)
                .min(room / 2);
            let desc_col = 3 + 3 + label_w + 5;
            let desc_w = cw.saturating_sub(desc_col + 1);
            for (n, opt) in q.options.iter().take(9).enumerate() {
                let (num, words) = pick_style(n);
                let tag = if rec_n == Some(n) { tag_w } else { 0 };
                let text = truncate(
                    &option_label(&opt.label),
                    label_w.saturating_sub(tag).max(4),
                );
                let used = text.chars().count() + tag;
                let mut spans = vec![
                    Span::raw("   "),
                    Span::styled(format!("{}  ", n + 1), num),
                    Span::styled(text, words),
                ];
                if rec_n == Some(n) {
                    spans.push(mine.clone());
                }
                let desc = opt.description.as_deref().map(one_line).unwrap_or_default();
                if desc.is_empty() {
                    out.push(Line::from(spans));
                } else if desc_w >= 20 {
                    spans.push(Span::raw(" ".repeat(label_w.saturating_sub(used) + 5)));
                    let lines = wrap(&desc, desc_w);
                    for (k, l) in lines.into_iter().enumerate() {
                        if k == 0 {
                            spans.push(Span::styled(l, grey));
                            out.push(Line::from(std::mem::take(&mut spans)));
                        } else {
                            out.push(Line::from(vec![
                                Span::raw(" ".repeat(desc_col)),
                                Span::styled(l, grey),
                            ]));
                        }
                    }
                } else {
                    out.push(Line::from(spans));
                    for l in wrap(&desc, room.saturating_sub(6).max(8)) {
                        out.push(Line::styled(format!("      {l}"), grey));
                    }
                }
            }
            flow(
                &mut out,
                Span::raw("   "),
                Span::raw("   "),
                keys,
                cw.saturating_sub(4),
            );
        } else {
            let mut items: Vec<Vec<Span<'static>>> = Vec::new();
            if !sent {
                for (n, a) in list.iter().take(9).enumerate() {
                    let (num, words) = pick_style(n);
                    let mut item = vec![
                        Span::styled(format!("{}  ", n + 1), num),
                        Span::styled(option_label(a), words),
                    ];
                    if rec_n == Some(n) {
                        item.push(mine.clone());
                    }
                    items.push(item);
                }
            }
            items.extend(keys);
            flow(&mut out, label("Or"), indent(), items, text_w);
        }

        // Under `more`: what the session said (unless the brief quoted all of it already),
        // Recent, and Notes.
        out.push(Line::raw(""));
        out.push(Line::styled(
            format!(" ── more {}", "─".repeat(cw.saturating_sub(10))),
            Style::new().fg(DARK_GREY),
        ));
        // Right under the line, the first section needs no blank line above it.
        let more_at = out.len();
        let waits = (i.stall == "waiting" && !sent)
            .then(|| peek.and_then(|p| p.said.last().or(p.last_text.as_ref())))
            .flatten()
            .and_then(|t| waiting_sentence(t));
        let quoted = |t: &String| {
            waits.as_ref().is_some_and(|(q, _)| {
                let mut lines = CardLines::default();
                message_lines(&mut lines, t, room, Linker::default());
                one_line(t).contains(&one_line(q)) && lines.len() <= 2
            })
        };
        if let Some(text) = said.as_ref().filter(|t| !quoted(t)) {
            out.push(Line::styled(" The session said", bold));
            if let Some(at) = card_said_at(card, &i) {
                out.right_align(vec![Span::styled(clock(at), grey)], cw.saturating_sub(1));
            }
            message_lines(&mut out, text, room, linker);
        }
        let gap = out.len() > more_at;
        self.card_recent(&mut out, card, &i, cw, linker, gap);

        let mut notes: Vec<String> = Vec::new();
        let reason = Some(one_line(&i.reason)).filter(|r| !r.is_empty());
        if sent {
            if let Some(r) = &reason {
                notes.push(format!("Why I answered: {}", sentence(r)));
            }
        } else {
            notes.push(why_here(&i, open.as_ref()));
            // The judge's reason, unless the why-line said it already.
            let shown = b.why_is_reason;
            if let Some(r) = reason.filter(|r| r != "listed for you" && !shown) {
                // The level the item was filed at: a level raised since doesn't change why
                // this one came.
                let (plain, alone) = if i.kind == "would_reply" {
                    (sentence(&r), false)
                } else {
                    plain_reason(&r, i.level)
                };
                let note = if alone {
                    plain
                } else {
                    let why = match i.kind.as_str() {
                        "would_reply" => "Why I'd say that",
                        _ => "Why I left it to you",
                    };
                    format!("{why}: {}", brief::after_colon(&sentence(&plain)))
                };
                if note != AT_WATCH {
                    notes.push(note);
                }
            }
            if let Some(rests) = brief::rests_on(&b, i.confidence.as_deref()) {
                notes.push(rests);
            }
            if level_now == Level::Watch {
                notes.push(AT_WATCH.to_owned());
            } else if i.level < level_now
                && !i.level.sends()
                && i.reply.is_none()
                && !(i.always_ask || i.stall == "permission")
            {
                // Listed before a raise: the look again replaces or updates it (not one the
                // assistant never answers).
                notes.push(format!(
                    "Listed at {}, before the level went up. I look again after a raise; a reply \
                     shows here if I have one.",
                    i.level.as_str()
                ));
            }
        }
        if !notes.is_empty() {
            if out.len() > more_at {
                out.push(Line::raw(""));
            }
            out.push(Line::styled(" Notes", bold));
            for n in notes {
                for l in wrap(&n, room) {
                    out.push(Line::styled(format!(" {l}"), grey));
                }
            }
        }
        out
    }

    /// The card's Recent: the tail of the session's conversation (`you`, `session`, and
    /// `assistant` for what the assistant sent), the line the item is about marked in amber.
    /// Without a transcript, the assistant's own activity for the session, less this item's.
    fn card_recent(
        &self,
        out: &mut CardLines,
        card: &Card,
        i: &AItem,
        width: usize,
        linker: Linker,
        gap: bool,
    ) {
        let grey = Style::new().fg(GREY);
        let mut rows: Vec<(Option<u64>, &'static str, String, bool)> = Vec::new();
        let title;
        match card.transcript.as_deref().filter(|t| !t.is_empty()) {
            Some(said) => {
                title = "Recent";
                for l in said {
                    let who = match l.who {
                        Who::You => "you",
                        Who::Session => "session",
                        Who::Assistant => "assistant",
                    };
                    let text = crate::fleet::claude::peek::redact(&l.text.replace("**", ""));
                    rows.push((l.at, who, one_line(&text), false));
                }
                // The line shown in full above is only marked here.
                if let Some(n) = ask_in(said, i) {
                    rows[n].3 = true;
                }
                let skip = rows.len().saturating_sub(CARD_RECENT);
                rows.drain(..skip);
            }
            None => {
                title = "Assistant activity";
                let acts: Vec<&Act> = card
                    .recent
                    .iter()
                    .filter(|a| a.item_id != Some(i.id))
                    .take(CARD_RECENT)
                    .collect();
                for a in acts.into_iter().rev() {
                    let who = if a.by_owner { "you" } else { "assistant" };
                    rows.push((Some(a.at), who, one_line(&a.text), false));
                }
            }
        }
        if rows.is_empty() {
            return;
        }
        if gap {
            out.push(Line::raw(""));
        }
        out.push(Line::styled(
            format!(" {title}"),
            Style::new().add_modifier(Modifier::BOLD),
        ));
        for (at, who, text, ask) in rows {
            let lead = format!(
                " {}  {}  ",
                at.map_or_else(|| " ".repeat(5), clock),
                pad(who, 9)
            );
            let room = width.saturating_sub(1 + lead.chars().count());
            let pieces = rich::wrap(&linker.words(&text), room, Some(1))
                .into_iter()
                .next()
                .unwrap_or_default();
            out.rich(
                vec![
                    Span::styled(if ask { "▸" } else { " " }, Style::new().fg(AMBER)),
                    Span::styled(lead, grey),
                ],
                pieces,
                Style::new(),
            );
        }
    }

    /// The mode's lines and the line the cursor is on.
    pub(super) fn assistant_lines(&self, width: usize, now_ms: u64) -> (Vec<Line<'static>>, usize) {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let mut out: Vec<Line<'static>> = Vec::new();
        let mut cursor_line = 0;
        let cursor = self.assistant.idx;
        let mut at = 0usize;

        let (needs, handled) = self.assistant_counts();
        let working = counts_for(&self.snap, &self.profile).working;
        let mut head = format!(" Assistant · {}", need_you(needs));
        if handled > 0 {
            head.push_str(&format!(
                " · {handled} handled since {}",
                clock(self.assistant.since)
            ));
        }
        if working > 0 {
            head.push_str(&format!(" · {working} working"));
        }
        let budgets: Vec<&Budget> = self
            .assistant
            .overview
            .iter()
            .flat_map(|ov| &ov.budgets)
            .filter(|b| self.profile.id().is_none_or(|id| id == b.profile))
            .collect();
        // The count in amber when something needs the owner.
        let lead = " Assistant · ";
        let count = need_you(needs);
        let rest = head[lead.len() + count.len()..].to_owned();
        let count_style = if needs > 0 { bold.fg(AMBER) } else { bold };
        let mut spans = vec![
            Span::styled(lead, bold),
            Span::styled(count, count_style),
            Span::styled(rest, bold),
        ];
        if let [one] = budgets.as_slice() {
            let text = budget_text(one);
            let room = width.saturating_sub(head.chars().count() + text.chars().count() + 1);
            spans.push(Span::raw(" ".repeat(room.max(2))));
            spans.push(Span::styled(text, grey));
        }
        out.push(Line::from(spans));
        if budgets.len() > 1 {
            for b in &budgets {
                let label = self.profile_label(&b.profile);
                out.push(Line::styled(
                    format!("   {label}: {}", budget_text(b)),
                    grey,
                ));
            }
        }
        if self.snap.assistant.as_ref().is_some_and(|b| b.paused) {
            out.push(Line::styled(
                " Paused: nothing is sent, everything runs at shadow · P to resume",
                Style::new().fg(AMBER),
            ));
        }
        out.push(Line::raw(""));

        let Some(ov) = &self.assistant.overview else {
            out.push(Line::styled(" loading…", grey));
            return (out, 0);
        };
        let needs_list: Vec<&AItem> = self.assistant_items(&ov.needs_you).collect();
        let check_list: Vec<&AItem> = self.assistant_items(&ov.to_check).collect();
        let shown: Vec<&AItem> = needs_list.iter().chain(&check_list).copied().collect();
        let handled_list: Vec<&AItem> = if self.assistant.handled_open {
            self.assistant_handled().collect()
        } else {
            Vec::new()
        };
        let label_w = shown
            .iter()
            .chain(&handled_list)
            .map(|i| item_label(i).chars().count())
            .max()
            .unwrap_or(0)
            .min(width / 3);
        // A row: what needs the owner in the text colour, the rest (to check, handled) grey.
        let item_line = |i: &AItem, selected: bool, needs: bool| -> Line<'static> {
            let cursor_mark = if selected { "❯ " } else { "  " };
            let level = self.assistant_level_of(i);
            let fixed = 2 + label_w + 2 + 2 + LEVEL_WIDTH + 2 + AGE_WIDTH;
            let text_w = width.saturating_sub(fixed + 1);
            let text_style = if needs { Style::new() } else { grey };
            let label_style = if selected {
                Style::new().fg(LAVENDER)
            } else {
                text_style
            };
            let mut spans = vec![
                Span::styled(cursor_mark, Style::new().fg(LAVENDER)),
                Span::styled(
                    pad(&truncate(&item_label(i), label_w), label_w),
                    label_style,
                ),
                Span::raw("  "),
            ];
            let open = self.assistant_open_of(i);
            let say = (!SENT_KINDS.contains(&i.kind.as_str()))
                .then(|| self.assistant_row_say(i, now_ms))
                .flatten();
            spans.extend(text_spans(
                i,
                open.as_ref(),
                say.as_deref(),
                text_w,
                text_style,
            ));
            spans.extend([
                Span::raw("  "),
                Span::styled(format!("{:>w$}", level.as_str(), w = LEVEL_WIDTH), grey),
                Span::styled(
                    format!("{:>w$}", age(now_ms, Some(i.created_at)), w = AGE_WIDTH + 2),
                    grey,
                ),
            ]);
            Line::from(spans)
        };

        out.push(Line::styled(" Needs you", bold.fg(AMBER)));
        if needs_list.is_empty() {
            out.push(Line::styled("   nothing needs you", grey));
        }
        for i in &needs_list {
            if at == cursor {
                cursor_line = out.len();
            }
            out.push(item_line(i, at == cursor, true));
            at += 1;
        }
        if !check_list.is_empty() {
            out.push(Line::raw(""));
            out.push(Line::styled(" To check", bold));
        }
        for i in &check_list {
            if at == cursor {
                cursor_line = out.len();
            }
            out.push(item_line(i, at == cursor, false));
            at += 1;
        }
        out.push(Line::raw(""));
        // The collapsed counts. The handled line is a row of its own: it opens to its items.
        if at == cursor {
            cursor_line = out.len();
        }
        let mark = if at == cursor { "❯ " } else { "  " };
        // Nothing handled: nothing to open, so no ▸ (the same width, so Working stays put).
        let handled_n = self.assistant_handled().count();
        let open = match (handled_n, self.assistant.handled_open) {
            (0, _) => " ",
            (_, true) => "▾",
            (_, false) => "▸",
        };
        out.push(Line::from(vec![
            Span::styled(mark, Style::new().fg(LAVENDER)),
            Span::styled(
                format!(
                    "Handled since {}  {handled_n} {open}",
                    clock(self.assistant.since),
                ),
                grey,
            ),
            Span::styled(format!("       Working  {working}"), grey),
        ]));
        at += 1;
        for i in &handled_list {
            if at == cursor {
                cursor_line = out.len();
            }
            out.push(item_line(i, at == cursor, false));
            at += 1;
        }

        let projects: Vec<&ProjectRow> = self.assistant_projects().collect();
        out.push(Line::raw(""));
        let name_w = projects
            .iter()
            .map(|p| p.project.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(8, (width / 3).max(8));
        // Paused: a level above shadow runs at shadow, and says so.
        let paused = self.assistant_paused();
        let level_word = |p: &ProjectRow| -> String {
            let word = if paused && p.level > Level::Shadow {
                "shadow (paused)".to_owned()
            } else {
                p.level.as_str().to_owned()
            };
            // A level sent and not answered yet: from what it was, until the server answers.
            let scope = Scope::Project {
                profile: p.profile.clone(),
                project: p.project.clone(),
            };
            let out = self
                .assistant
                .sent
                .iter()
                .any(|s| s.scope == scope && s.level.is_some() && s.shown_from.is_none());
            let was = self
                .assistant
                .fetched_projects
                .iter()
                .find(|f| f.profile == p.profile && f.project == p.project)
                .map(|f| f.level)
                .filter(|w| out && *w != p.level);
            match was {
                Some(w) => format!("{} → {word}…", w.as_str()),
                None => word,
            }
        };
        let level_w = projects
            .iter()
            .map(|p| level_word(p).chars().count())
            .max()
            .unwrap_or(0)
            .max(LEVEL_WIDTH);
        out.push(Line::from(vec![
            Span::styled(" Projects", bold),
            Span::styled(
                format!(
                    "{}{}{}since level set (max 2 weeks)",
                    " ".repeat((name_w + 4).saturating_sub(9)),
                    pad("level", level_w + 2),
                    pad("care", CARE_WIDTH + 2)
                ),
                grey,
            ),
        ]));
        let several = projects
            .iter()
            .map(|p| p.profile.as_str())
            .collect::<HashSet<_>>()
            .len()
            > 1;
        let mut group: Option<&str> = None;
        for p in &projects {
            if several && group != Some(p.profile.as_str()) {
                group = Some(p.profile.as_str());
                out.push(Line::styled(
                    format!("   {}", self.profile_label(&p.profile)),
                    grey.add_modifier(Modifier::BOLD),
                ));
            }
            if at == cursor {
                cursor_line = out.len();
            }
            let selected = at == cursor;
            let mark = if selected { "❯ " } else { "  " };
            let name_style = if selected {
                Style::new().fg(LAVENDER)
            } else {
                Style::new()
            };
            let used = 2 + name_w + 2 + level_w + 2 + CARE_WIDTH + 2;
            // The figures column: a cap that holds the stored level down, the figures, then
            // the suggestion (in the text colour: it asks something of the owner).
            let mut said: Vec<String> = Vec::new();
            if let (Some(stored), Some(max)) = (p.stored_level, p.max_level) {
                if stored > max {
                    said.push(format!(
                        "capped at {} by the profile (set: {})",
                        max.as_str(),
                        stored.as_str()
                    ));
                }
            }
            said.push(figures_only(p));
            said.retain(|t| !t.is_empty());
            let mut pieces = vec![(said.join(" · "), grey)];
            if let Some(sugg) = suggestion_text(p) {
                let sep = if pieces[0].0.is_empty() { "" } else { " · " };
                pieces.push((sep.to_owned(), grey));
                pieces.push((sugg, Style::new()));
                if selected {
                    pieces.push((" · l to change · x to dismiss".to_owned(), grey));
                }
            }
            let mut spans = vec![
                Span::styled(mark, Style::new().fg(LAVENDER)),
                Span::styled(pad(&truncate(&p.project, name_w), name_w), name_style),
                Span::raw("  "),
                Span::styled(
                    pad(&level_word(p), level_w),
                    Style::new().fg(if p.level == Level::Off {
                        DARK_GREY
                    } else {
                        GREY
                    }),
                ),
                Span::raw("  "),
                Span::styled(pad(p.care.as_str(), CARE_WIDTH), grey),
                Span::raw("  "),
            ];
            spans.extend(fit_spans(pieces, width.saturating_sub(used)));
            out.push(Line::from(spans));
            at += 1;
        }
        if projects.is_empty() {
            out.push(Line::styled("   none yet", grey));
        }
        (out, cursor_line)
    }
}

enum Resolve {
    Dismiss,
    Undo,
    Confirm,
}

/// The session's message the card's item is about: its peek's latest text (when the peek is
/// the item's), else the transcript's line the item is about.
fn card_said(card: &Card, i: &AItem, peek: Option<&Peek>) -> Option<String> {
    let from_transcript = || {
        // The agent redacts transcript text as it does the peek's; masked again here in case an
        // older one didn't.
        card.transcript
            .as_deref()
            .and_then(|t| ask_in(t, i).map(|n| crate::fleet::claude::peek::redact(&t[n].text)))
    };
    match peek {
        Some(p) => p.last_text.clone().or_else(from_transcript),
        None => from_transcript(),
    }
    .filter(|t| !t.trim().is_empty())
}

/// When the session said the card's line, from the transcript.
fn card_said_at(card: &Card, i: &AItem) -> Option<u64> {
    let t = card.transcript.as_deref()?;
    t[ask_in(t, i)?].at
}

/// Which line of the card's transcript the item is about: the session's last line before the
/// item was made; for a reply the assistant sent, the session's last line before that reply.
fn ask_in(said: &[Said], i: &AItem) -> Option<usize> {
    let until = if SENT_KINDS.contains(&i.kind.as_str()) {
        let reply = i.reply.as_deref().map(one_line);
        said.iter()
            .rposition(|r| r.who == Who::Assistant && Some(one_line(&r.text)) == reply)
            .or_else(|| said.iter().rposition(|r| r.who == Who::Assistant))
    } else {
        None
    };
    match until {
        Some(n) => said[..n].iter().rposition(|r| r.who == Who::Session),
        None => said.iter().rposition(|r| {
            r.who == Who::Session && r.at.is_none_or(|at| at <= i.created_at + 1000)
        }),
    }
}

/// `text` with a closing full stop, unless it already ends a sentence.
fn sentence(text: &str) -> String {
    let t = text.trim_end();
    if t.ends_with(['.', '!', '?', '…']) {
        t.to_owned()
    } else {
        format!("{t}.")
    }
}

/// The question text without what the server adds for its one-line form: a leading `answer: `
/// and, when the session's own `labels` are known, the trailing ` (a · b · c)` that lists
/// them. Anything else is left as it is.
fn strip_question(question: &str, labels: &[&str]) -> String {
    let mut q = question.trim();
    q = q.strip_prefix("answer: ").unwrap_or(q).trim_start();
    if let Some(first) = labels.first().filter(|f| !f.is_empty()) {
        let whole = format!(" ({})", labels.join(" · "));
        if let Some(rest) = q.strip_suffix(whole.as_str()) {
            q = rest;
        } else if q.ends_with(')') {
            // A summary the server cut or worded a little differently: it still opens on the
            // first option.
            if let Some(at) = q.rfind(&format!(" ({first}")) {
                q = &q[..at];
            }
        }
    }
    q.trim_end().to_owned()
}

/// An option's label as the card shows it: one line, without Claude Code's "(Recommended)"
/// mark (the card marks its pick itself).
fn option_label(label: &str) -> String {
    one_line(&label.replace("(Recommended)", ""))
}

/// An answer as compared with an option label: one line, any case, without Claude Code's
/// "(Recommended)" mark.
fn answer_key(text: &str) -> String {
    one_line(&text.replace("(Recommended)", "")).to_lowercase()
}

/// Why an item is here, in plain words: the server's reasons name its internal rules
/// ("listed for you", "low confidence: …", "hard limit: money: …"). The flag says the words
/// stand alone (no "Why it came to you:" before them). An unknown reason is left as it is.
fn plain_reason(reason: &str, level: Level) -> (String, bool) {
    let reason = one_line(reason);
    if reason == "listed for you" {
        let text = if level == Level::Watch {
            AT_WATCH.to_owned()
        } else {
            format!("{} level: I only list this.", capitalized(level.as_str()))
        };
        return (text, true);
    }
    let rules: Vec<(&str, String)> =
        vec![
        (
            "level does not send replies",
            format!("at {} I don't send replies", level.as_str()),
        ),
        (
            "judge held it for the owner",
            "I think this one is yours to decide".into(),
        ),
        ("no reply to send", "I had no reply to suggest".into()),
        ("low confidence", "I wasn't sure enough to answer".into()),
        ("permission prompt", "permission prompts are always yours".into()),
        (
            "not a low-risk step at safe",
            "at safe I only send low-risk steps".into(),
        ),
        (
            "medium confidence at strict care",
            "at strict care I only answer when I'm sure".into(),
        ),
        (
            "not a private, reversible step or a rule at strict care",
            "at strict care I only answer private steps that can be undone, or ones a rule covers"
                .into(),
        ),
        (
            "medium confidence on a risky step at normal care",
            "I wasn't sure, and the step is risky".into(),
        ),
        (
            "medium confidence on an irreversible step at relaxed care",
            "I wasn't sure, and the step can't be undone".into(),
        ),
        ("hard limit: money", "spending money is always yours".into()),
        (
            "hard limit: destructive",
            "deleting data is always yours".into(),
        ),
        ("hard limit: going public", "going public is always yours".into()),
        (
            "hard limit: contacting people",
            "contacting people is always yours".into(),
        ),
        (
            "hard limit: physical step",
            "a physical step is always yours".into(),
        ),
        ("hard limit: secrets", "secrets are always yours".into()),
        (
            "hard limit: risky deploy",
            "a risky deploy is always yours".into(),
        ),
        (
            "hard limit: direction",
            "the direction of the work is always yours".into(),
        ),
    ];
    let rest_of = |prefix: &str| -> Option<String> {
        let rest = reason.strip_prefix(prefix)?;
        if rest.is_empty() {
            Some(String::new())
        } else {
            rest.strip_prefix(": ").map(str::to_owned)
        }
    };
    let join = |plain: &str, rest: &str| -> String {
        if rest.trim().is_empty() {
            sentence(&capitalized(plain))
        } else {
            format!(
                "{} {}",
                sentence(&capitalized(plain)),
                sentence(&capitalized(rest.trim()))
            )
        }
    };
    for (prefix, plain) in &rules {
        if let Some(rest) = rest_of(prefix) {
            return (join(plain, &rest), false);
        }
    }
    if let Some(rest) = rest_of("keyword screen") {
        // "keyword screen: deploy" or "keyword screen: deploy: <judge's reason>".
        let (word, rest) = rest.split_once(": ").unwrap_or((rest.as_str(), ""));
        let plain = format!("it mentions \"{word}\", which I always leave to you");
        return (join(&plain, rest), false);
    }
    if let Some(why) = rest_of("couldn't judge") {
        let plain = if why.is_empty() {
            "I couldn't judge it".to_owned()
        } else {
            format!("I couldn't judge it ({why})")
        };
        return (join(&plain, ""), false);
    }
    (reason, false)
}

fn capitalized(text: &str) -> String {
    let mut c = text.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The session's message as card lines `room` wide, with light markdown: `**` and heading
/// marks dropped, list items kept with their marks and wrapped under themselves, code fences
/// dropped, one blank line between paragraphs, and its links as links.
fn message_lines(out: &mut CardLines, text: &str, room: usize, linker: Linker) {
    let start = out.len();
    let mut blank = false;
    for raw in text.lines() {
        let line = raw.replace("**", "");
        let trimmed = line.trim_end();
        if trimmed.trim_start().starts_with("```") {
            continue;
        }
        if trimmed.trim().is_empty() {
            blank = out.len() > start;
            continue;
        }
        if blank {
            out.push(Line::raw(""));
            blank = false;
        }
        let indent = trimmed.chars().take_while(|c| *c == ' ').count().min(8);
        let body = trimmed.trim_start();
        let body = body.trim_start_matches('#').trim_start();
        // The list mark, kept, and the room it takes for the lines under it.
        let mark = list_mark(body);
        let (head, rest) = body.split_at(mark);
        let hang = indent + head.chars().count();
        out.wrapped(
            vec![Span::raw(format!(" {}{head}", " ".repeat(indent)))],
            vec![Span::raw(format!(" {}", " ".repeat(hang)))],
            rest,
            linker,
            room.saturating_sub(hang).max(8),
            None,
            Style::new(),
        );
    }
}

/// The byte length of a list mark at the start of `line` with its space (`- `, `* `, `• `,
/// `12. `), or 0.
fn list_mark(line: &str) -> usize {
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

/// What marks an item the owner always decides, and whether it is red: every hard limit the
/// server names (from its reason) is red, in plain words ("deletes data"); a permission prompt,
/// or a kind the server doesn't name, is a neutral bold "always asked".
fn risk_tag(i: &AItem) -> Option<(String, bool)> {
    if !i.always_ask || SENT_KINDS.contains(&i.kind.as_str()) {
        return None;
    }
    let kind = i.reason.trim().strip_prefix("hard limit: ").unwrap_or("");
    let named = [
        ("destructive", "deletes data"),
        ("money", "spends money"),
        ("going public", "goes public"),
        ("contacting people", "contacts someone"),
        ("physical step", "physical step"),
        ("secrets", "secrets"),
        ("risky deploy", "risky deploy"),
        ("direction", "your call"),
    ]
    .into_iter()
    .find(|(k, _)| kind.starts_with(k));
    Some(match named {
        Some((_, word)) => (word.to_owned(), true),
        None => ("always asked".to_owned(), false),
    })
}

/// A row's `· I'd say "…"` this wide or less is kept whole (the question is cut instead).
const SAY_WHOLE: usize = 40;
/// What a row's question keeps at least when its "I'd say" is kept whole.
const MAIN_AT_LEAST: usize = 20;
/// Fewer of the reply's characters than this on a row, and its "I'd say" is left off.
const SAY_AT_LEAST: usize = 12;

/// An item's text in a row `width` wide, padded: what it asks (or what is open, from `open`)
/// in `style`, a tag (a hard limit, or that the session kept working), then the grey tail
/// ([`row_parts`]), which is cut first when the row is narrow.
fn text_spans(
    i: &AItem,
    open: Option<&Open>,
    say: Option<&str>,
    width: usize,
    style: Style,
) -> Vec<Span<'static>> {
    let (main, tail) = row_parts(i, open, say);
    let says = say.is_some() && tail.is_some();
    let tag = risk_tag(i)
        .map(|(tag, red)| {
            let style = if red {
                Style::new().fg(RED)
            } else {
                Style::new().add_modifier(Modifier::BOLD)
            };
            (tag, style)
        })
        .or_else(|| {
            (i.stall == "buried_ask" && has_question(i) && !SENT_KINDS.contains(&i.kind.as_str()))
                .then(|| {
                    (
                        "asked earlier, it kept working".to_owned(),
                        Style::new().fg(GREY),
                    )
                })
        });
    // A short "I'd say" is kept whole and the question cut instead; one that would show fewer
    // than SAY_AT_LEAST of its reply's characters is left off.
    let tail_w = tail.as_ref().map_or(0, |t| t.chars().count());
    let tag_w = tag.as_ref().map_or(0, |(t, _)| t.chars().count() + 2);
    let keep_tail = says
        && tail_w <= SAY_WHOLE
        && width >= tail_w + tag_w + MAIN_AT_LEAST
        && main.chars().count() + tag_w + tail_w > width;
    let main = truncate(
        &main,
        if keep_tail {
            width - tail_w - tag_w
        } else {
            width
        },
    );
    let mut used = main.chars().count();
    let mut out = vec![Span::styled(main, style)];
    if let Some((tag, tag_style)) = tag.filter(|_| width.saturating_sub(used) >= 6) {
        let tag = truncate(&format!("  {tag}"), width - used);
        used += tag.chars().count();
        out.push(Span::styled(tag, tag_style));
    }
    let tail_at_least = if says {
        // ` · I'd say "`, the reply's characters, `…`.
        " · I'd say \"".chars().count() + SAY_AT_LEAST + 1
    } else {
        6
    };
    let tail = tail.filter(|t| {
        let room = width.saturating_sub(used);
        room >= t.chars().count() || room >= tail_at_least
    });
    if let Some(t) = tail {
        let t = truncate(&t, width - used);
        used += t.chars().count();
        out.push(Span::styled(t, Style::new().fg(GREY)));
    }
    out.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    out
}

/// One of the session's PRs on the card, after `lead`: `#412  title`, its state and checks on
/// the right, in the session list's PR colours.
fn pr_line(p: &PrInfo, width: usize, lead: Span<'static>) -> Line<'static> {
    let tone = Style::new().fg(tone_color(super::model::pr_tone(p)));
    let number = format!("#{}", p.number);
    let mut right = pr_state(p).to_owned();
    if let Some(c) = checks_long(p) {
        right.push_str(" · ");
        right.push_str(&c);
    }
    let title = one_line(&p.title);
    // The right edge where the card's header ends.
    let end = width.saturating_sub(1);
    let lead_w = lead.width() + number.chars().count() + 2;
    let title = truncate(
        &title,
        end.saturating_sub(lead_w + right.chars().count() + 2),
    );
    let gap = end
        .saturating_sub(lead_w + title.chars().count() + right.chars().count())
        .max(2);
    Line::from(vec![
        lead,
        Span::styled(number, tone),
        Span::raw("  "),
        Span::raw(title),
        Span::raw(" ".repeat(gap)),
        Span::styled(right, tone),
    ])
}

/// The keys that answer a card too, with what they do: `b` for its PR, `x`, `space`, and the
/// review keys; on a permission prompt, `space` and `x`; on a sent reply, `u`, `w` and
/// `space`.
fn or_keys(i: &AItem, o: &Open) -> Vec<(&'static str, String)> {
    if sent_and_open(i) {
        return vec![
            ("u", "undo it".into()),
            ("w", "that was wrong".into()),
            ("space", "write a follow-up".into()),
        ];
    }
    if SENT_KINDS.contains(&i.kind.as_str()) {
        return vec![("space", "write a follow-up".into())];
    }
    if i.stall == "permission" {
        return vec![
            ("space", "write to it instead".into()),
            ("x", "take it off the list".into()),
        ];
    }
    let mut keys = Vec::new();
    if let Some(p) = o.pr_to_open() {
        keys.push(("b", format!("look at #{}", p.number)));
    }
    keys.push(("x", "take it off the list".into()));
    keys.push(("space", "your own words".into()));
    if reviewable(i) {
        keys.push(("k", "I'd have been right".into()));
        keys.push(("w", "wrong".into()));
    }
    keys
}

/// `items` one after another, as many to a line as fit `width` after the lead (`first`, then
/// `next` on the lines after); one too wide for a line is cut.
fn flow(
    out: &mut CardLines,
    first: Span<'static>,
    next: Span<'static>,
    items: Vec<Vec<Span<'static>>>,
    width: usize,
) {
    const GAP: usize = 6;
    let mut lead = Some(first);
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    let mut flush = |row: &mut Vec<Span<'static>>, used: &mut usize, out: &mut CardLines| {
        if row.is_empty() {
            return;
        }
        let mut spans = vec![lead.take().unwrap_or_else(|| next.clone())];
        spans.append(row);
        out.push(Line::from(spans));
        *used = 0;
    };
    for mut item in items {
        let mut w: usize = item.iter().map(Span::width).sum();
        if w > width {
            // Cut the item's last span to fit.
            let over = w - width;
            if let Some(last) = item.last_mut() {
                let keep = last.width().saturating_sub(over).max(1);
                *last = Span::styled(truncate(&last.content, keep), last.style);
            }
            w = item.iter().map(Span::width).sum();
        }
        if !row.is_empty() && used + GAP + w > width {
            flush(&mut row, &mut used, out);
        }
        if !row.is_empty() {
            row.push(Span::raw(" ".repeat(GAP)));
            used += GAP;
        }
        row.extend(item);
        used += w;
    }
    flush(&mut row, &mut used, out);
}

/// Whether `t` has any text.
fn has_text(t: Option<&str>) -> bool {
    t.is_some_and(|t| !t.trim().is_empty())
}

/// "1 needs you", "3 need you".
pub fn need_you(n: usize) -> String {
    if n == 1 {
        "1 needs you".into()
    } else {
        format!("{n} need you")
    }
}

fn item_label(i: &AItem) -> String {
    if i.project.is_empty() {
        i.name.clone()
    } else {
        format!("{} · {}", i.project, i.name)
    }
}

/// The shortcuts the help grid shows in the mode (5 rows of 4).
pub fn help_cells() -> [&'static str; 20] {
    [
        "space to reply",
        "t to take over / hand back",
        "→ or o to open the session",
        "x off the list (project: its suggestion)",
        "l to change the level",
        "L to set the session's level",
        "c to change the care",
        "u to undo a sent reply",
        "k / w: right or wrong",
        "P to pause / resume all",
        "p to switch profiles",
        "enter for the card",
        "b to open the PR",
        "tab to agree, 1-9 to pick",
        "← or esc back from a card",
        "ctrl+c to clear the line",
        "ctrl+n or esc to go back",
        "ctrl+s for the list modes",
        "↑/↓ to move",
        "? to close",
    ]
}

// ---- `pooltime view assistant` ----

/// The report `pooltime view assistant` prints: Needs you, To check and Projects.
pub fn report(ov: &Overview, projects: &[ProjectRow], now_ms: u64) -> String {
    let mut out = String::new();
    if ov.paused {
        out.push_str("Paused: nothing is sent\n\n");
    }
    let items = |out: &mut String, title: &str, list: &[AItem], none: &str| {
        out.push_str(&format!("{title}\n"));
        if list.is_empty() {
            out.push_str(&format!("  {none}\n"));
        }
        let w = list
            .iter()
            .map(|i| item_label(i).chars().count())
            .max()
            .unwrap_or(0);
        for i in list {
            out.push_str(&format!(
                "  {}  {}  {}  {}\n",
                pad(&item_label(i), w),
                item_text(i),
                i.level.as_str(),
                age(now_ms, Some(i.created_at))
            ));
        }
        out.push('\n');
    };
    items(&mut out, "Needs you", &ov.needs_you, "nothing needs you");
    items(&mut out, "To check", &ov.to_check, "nothing to check");
    if !ov.handled.is_empty() {
        out.push_str(&format!("Handled: {}\n\n", ov.handled.len()));
    }
    out.push_str("Projects\n");
    if projects.is_empty() {
        out.push_str("  none yet\n");
    }
    let several = projects
        .iter()
        .map(|p| p.profile.as_str())
        .collect::<HashSet<_>>()
        .len()
        > 1;
    let w = projects
        .iter()
        .map(|p| p.project.chars().count())
        .max()
        .unwrap_or(0);
    let mut group: Option<&str> = None;
    for p in projects {
        if several && group != Some(p.profile.as_str()) {
            group = Some(p.profile.as_str());
            out.push_str(&format!("  [{}]\n", p.profile));
        }
        let line = format!(
            "  {}  {}  {}  {}",
            pad(&p.project, w),
            pad(p.level.as_str(), LEVEL_WIDTH),
            pad(p.care.as_str(), CARE_WIDTH),
            figures_text(p)
        );
        out.push_str(line.trim_end());
        out.push('\n');
    }
    for b in &ov.budgets {
        out.push_str(&format!("\n{}: {}", b.profile, budget_text(b)));
    }
    if !ov.budgets.is_empty() {
        out.push('\n');
    }
    out
}

/// What `level` names: a project (optionally in a profile) or a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Project {
        profile: Option<String>,
        project: String,
    },
    Session(String),
}

/// Decide whether `arg` names a project or a session: a name with a `/` (`owner/repo`) or one
/// of the projects the server lists is a project; otherwise it is tried as a session id against
/// `sessions`. A project's profile is `profile` when given, else the one profile that lists it
/// (none known: the server's default).
pub fn resolve_target(
    arg: &str,
    projects: &[ProjectRow],
    sessions: &Snapshot,
    profile: Option<&str>,
) -> Result<Target, String> {
    let known: Vec<&ProjectRow> = projects.iter().filter(|p| p.project == arg).collect();
    if arg.contains('/') || !known.is_empty() {
        let profile = match profile {
            Some(p) => Some(p.to_owned()),
            None => {
                let mut ids: Vec<&str> = known.iter().map(|p| p.profile.as_str()).collect();
                ids.sort();
                ids.dedup();
                match ids.as_slice() {
                    [] => None,
                    [one] => Some((*one).to_owned()),
                    many => {
                        return Err(format!(
                            "{arg} is in several profiles ({}): add --profile ID",
                            many.join(", ")
                        ))
                    }
                }
            }
        };
        return Ok(Target::Project {
            profile,
            project: arg.to_owned(),
        });
    }
    if sessions.sessions.iter().any(|s| s.info.session_id == arg) {
        return Ok(Target::Session(arg.to_owned()));
    }
    Err(format!(
        "no project or session called {arg:?} (a project is named like owner/repo; a session by its id)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{SessionInfo, SessionState};
    use crate::fleet::server::assistant::budget::BudgetView;
    use crate::fleet::server::assistant::levels::Suggestion;
    use crate::fleet::server::assistant::store::{
        Figures as ServerFigures, Item, ItemKind, Outcome, Resolution,
    };
    use serde_json::json;

    fn server_item(kind: ItemKind) -> Item {
        Item {
            id: 7,
            profile: "default".into(),
            text_stored: true,
            session_id: "s1".into(),
            machine: "laptop".into(),
            project: "shop-app".into(),
            name: "checkout-v2".into(),
            level: Level::Safe,
            care: Care::Relaxed,
            kind,
            stall: crate::fleet::proto::StallKind::Question,
            question: Some("Deploy now?\n  Really?".into()),
            steps: vec!["one".into()],
            suggested_answers: vec!["yes".into()],
            reply: Some("yes".into()),
            reason: "because".into(),
            precedent: None,
            confidence: Some(crate::fleet::proto::Confidence::High),
            always_ask: false,
            decision_key: None,
            fingerprint: "f".into(),
            created_at: 5,
            resolved_at: Some(9),
            resolution: Some(Resolution::Undone),
            owner_text: None,
            outcome: Some(Outcome::Undone),
            safe_would_send: None,
            owner_always_ask: None,
            to_check: false,
            wrong_note: None,
            brief: None,
        }
    }

    #[test]
    fn the_servers_own_shapes_decode_into_the_views() {
        // A shape drifting on the server side breaks here, not on the owner's screen.
        let mut sent = server_item(ItemKind::WouldReply);
        sent.always_ask = true;
        let item: AItem = serde_json::from_value(serde_json::to_value(sent).unwrap()).unwrap();
        assert_eq!(item.id, 7);
        assert!(item.always_ask);
        assert_eq!(item.kind, "would_reply");
        assert_eq!(item.level, Level::Safe);
        assert_eq!(item.resolution.as_deref(), Some("undone"));
        assert_eq!(item_text(&item), "Deploy now? Really? · I'd say \"yes\"");
        let budget = BudgetView {
            profile: "default".into(),
            used_share: Some(0.04),
            allowance: 0.15,
            runs_today: 3,
            cap: 100,
            state: "ok".into(),
        };
        let b: Budget = serde_json::from_value(serde_json::to_value(&budget).unwrap()).unwrap();
        assert_eq!(budget_text(&b), "budget 4% of 15% this week");
        let figures: Figures = serde_json::from_value(
            serde_json::to_value(ServerFigures {
                sent: 4,
                kept: 3,
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!((figures.sent, figures.kept), (4, 3));
        for (s, want) in [
            (Suggestion::Raise(Level::Safe), Suggest::Raise(Level::Safe)),
            (
                Suggestion::Lower(Level::Shadow),
                Suggest::Lower(Level::Shadow),
            ),
        ] {
            let got: Suggest = serde_json::from_value(serde_json::to_value(s).unwrap()).unwrap();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn an_item_without_text_says_what_kind_of_stall_it_was() {
        let mut item: AItem = serde_json::from_value(json!({
            "id": 1, "level": "watch", "care": "normal", "kind": "held",
            "stall": "permission", "question": null
        }))
        .unwrap();
        assert_eq!(item_text(&item), "Wants your OK to run something");
        // Without the snapshot (the printed report) a loose end can't say what is open.
        item.stall = "loose_ends".into();
        assert_eq!(item_text(&item), "Left something open");
        item.stall = "waiting".into();
        assert_eq!(item_text(&item), "Waiting, but nothing will wake it");
        item.stall = "nonsense".into();
        assert_eq!(item_text(&item), "Asked you a question");
        item.question = Some("  Which\nregion? ".into());
        assert_eq!(item_text(&item), "Which region?");
    }

    #[test]
    fn the_picker_steps_past_capped_levels_and_wraps() {
        let mut p = Picker {
            scope: Scope::Session("s".into()),
            label: "x".into(),
            cap: Some(Level::Safe),
            at: 2,
            was: 2,
        };
        let mut seen = vec![];
        for _ in 0..4 {
            p.step(1);
            seen.push(LEVELS[p.at]);
        }
        assert_eq!(seen, [Level::Safe, Level::Off, Level::Watch, Level::Shadow]);
        p.at = 0;
        p.step(-1);
        assert_eq!(LEVELS[p.at], Level::Safe, "left from off wraps to the cap");
        let mut care = Picker {
            cap: None,
            at: 2,
            ..p
        };
        care.step(1);
        assert_eq!(CARES[care.at], Care::Strict);
    }

    #[test]
    fn only_a_force_able_409_asks_for_confirmation() {
        let moved = "the session has moved on: send with \"force\": true to answer anyway";
        assert_eq!(
            force_reason(moved).as_deref(),
            Some("the session has moved on")
        );
        let unchecked = "couldn't check the session before sending: send with \"force\": true \
                         to answer anyway";
        assert_eq!(
            force_reason(unchecked).as_deref(),
            Some("couldn't check the session before sending")
        );
        assert_eq!(force_reason("that item is already resolved"), None);
        assert_eq!(force_reason("another answer is on its way"), None);
    }

    fn project(profile: &str, name: &str) -> ProjectRow {
        serde_json::from_value(json!({
            "profile": profile, "project": name, "level": "watch", "care": "normal"
        }))
        .unwrap()
    }

    fn snap_with(ids: &[&str]) -> Snapshot {
        Snapshot {
            sessions: ids
                .iter()
                .map(|id| FleetSession {
                    machine: "laptop".into(),
                    info: SessionInfo {
                        session_id: (*id).into(),
                        state: SessionState::Working,
                        ..Default::default()
                    },
                    offline_since: None,
                    placement: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_target_is_a_project_when_it_has_a_slash_or_is_known_else_a_session() {
        let projects = [
            project("claude-personal", "homelab"),
            project("claude-work", "homelab"),
        ];
        let snap = snap_with(&["abc123"]);
        // A slash: a project, whatever is known.
        assert_eq!(
            resolve_target("me/new-repo", &[], &snap, None),
            Ok(Target::Project {
                profile: None,
                project: "me/new-repo".into()
            })
        );
        // Known in one profile only: that profile.
        assert_eq!(
            resolve_target("homelab", &projects[..1], &snap, None),
            Ok(Target::Project {
                profile: Some("claude-personal".into()),
                project: "homelab".into()
            })
        );
        // Known in two: the owner has to say which; a profile flag settles it.
        let err = resolve_target("homelab", &projects, &snap, None).unwrap_err();
        assert!(
            err.contains("claude-personal, claude-work") && err.contains("--profile"),
            "{err}"
        );
        assert_eq!(
            resolve_target("homelab", &projects, &snap, Some("claude-work")),
            Ok(Target::Project {
                profile: Some("claude-work".into()),
                project: "homelab".into()
            })
        );
        // Not a project: a session id on the snapshot.
        assert_eq!(
            resolve_target("abc123", &projects, &snap, None),
            Ok(Target::Session("abc123".into()))
        );
        let err = resolve_target("nothing", &projects, &snap, None).unwrap_err();
        assert!(
            err.contains("no project or session called \"nothing\""),
            "{err}"
        );
    }

    #[test]
    fn the_report_lists_needs_you_to_check_and_projects() {
        let ov: Overview = serde_json::from_value(json!({
            "paused": true,
            "needs_you": [{"id": 1, "profile": "default", "session_id": "s1",
                "project": "shop-app", "name": "checkout-v2", "level": "shadow",
                "care": "strict", "kind": "held", "question": "Deploy now?",
                "created_at": 1_000_000}],
            "to_check": [{"id": 2, "profile": "default", "session_id": "s2",
                "project": "shop-site", "name": "seo-fixes", "level": "shadow",
                "care": "strict", "kind": "would_reply", "reply": "fix it",
                "created_at": 1_000_000}],
            "handled": [{"id": 3, "level": "safe", "care": "normal", "kind": "handled"}],
            "budgets": [{"profile": "default", "used_share": 0.04, "allowance": 0.15,
                "state": "ok"}]
        }))
        .unwrap();
        let mut homelab = project("default", "homelab");
        homelab.level = Level::Safe;
        homelab.figures = Figures {
            sent: 11,
            kept: 11,
            ..Default::default()
        };
        homelab.suggestion = Some(Suggest::Raise(Level::Autopilot));
        let text = report(&ov, &[homelab], 1_000_000 + 12 * 60_000);
        let at = |s: &str| {
            text.find(s)
                .unwrap_or_else(|| panic!("{s:?} missing:\n{text}"))
        };
        assert!(at("Paused: nothing is sent") < at("Needs you"));
        assert!(at("Needs you") < at("To check") && at("To check") < at("Projects"));
        assert!(
            text.contains("shop-app · checkout-v2  Deploy now?  shadow  12m"),
            "{text}"
        );
        assert!(text.contains(" · I'd say \"fix it\""), "{text}");
        assert!(text.contains("Handled: 1"), "{text}");
        assert!(
            text.contains("homelab  safe       normal   11 sent · 11 kept · move to autopilot?"),
            "{text}"
        );
        assert!(
            text.contains("default: budget 4% of 15% this week"),
            "{text}"
        );
    }

    #[test]
    fn the_question_loses_the_servers_prefix_and_options_summary() {
        let labels = [
            "Plan A (Recommended)",
            "Reliability only (PRs 1-2)",
            "Copy first",
        ];
        let q = "answer: The review found 3 gaps (2 small). Which plan should I follow? \
                 (Plan A (Recommended) · Reliability only (PRs 1-2) · Copy first)";
        assert_eq!(
            strip_question(q, &labels),
            "The review found 3 gaps (2 small). Which plan should I follow?"
        );
        // A summary cut short still goes, from where its first option starts.
        let cut = "answer: Which plan? (Plan A (Recommended) · Reliab…)";
        assert_eq!(strip_question(cut, &labels), "Which plan?");
        // The session's own text is left alone: no prefix, or parentheses that aren't options.
        assert_eq!(
            strip_question("Which plan (of 3)?", &labels),
            "Which plan (of 3)?"
        );
        assert_eq!(
            strip_question("Use the cache (v2)", &labels),
            "Use the cache (v2)"
        );
        // Without options only the prefix goes.
        assert_eq!(
            strip_question("answer: Ship it? (yes · no)", &[]),
            "Ship it? (yes · no)"
        );
    }

    #[test]
    fn internal_reasons_read_as_plain_words() {
        assert_eq!(
            plain_reason("listed for you", Level::Watch),
            (AT_WATCH.to_owned(), true)
        );
        let plain = |r: &str| plain_reason(r, Level::Safe).0;
        assert_eq!(
            plain("low confidence: the owner never said which region"),
            "I wasn't sure enough to answer. The owner never said which region."
        );
        assert_eq!(
            plain("hard limit: money: it buys a domain"),
            "Spending money is always yours. It buys a domain."
        );
        assert_eq!(
            plain("hard limit: destructive"),
            "Deleting data is always yours."
        );
        assert_eq!(
            plain("keyword screen: deploy: looks routine"),
            "It mentions \"deploy\", which I always leave to you. Looks routine."
        );
        assert_eq!(
            plain("couldn't judge: the judge timed out"),
            "I couldn't judge it (the judge timed out)."
        );
        assert_eq!(
            plain("judge held it for the owner: a product call"),
            "I think this one is yours to decide. A product call."
        );
        // What the view doesn't know stays as the server wrote it.
        assert_eq!(
            plain("deletes data (always asked)"),
            "deletes data (always asked)"
        );
        assert!(!plain_reason("low confidence", Level::Shadow).1);
    }

    #[test]
    fn the_message_keeps_its_paragraphs_and_lists_and_drops_bold() {
        let text = "**Short version:** two gaps.\n\n\n- first gap, which is long enough to wrap \
                    onto a second line\n2. second\n```\ncode\n```";
        let mut out = CardLines::default();
        message_lines(&mut out, text, 30, Linker::default());
        let lines: Vec<String> = out.lines.iter().map(|l| l.to_string()).collect();
        assert_eq!(
            lines,
            vec![
                " Short version: two gaps.",
                "",
                " - first gap, which is long",
                "   enough to wrap onto a second",
                "   line",
                " 2. second",
                " code",
            ],
            "{lines:#?}"
        );
    }
}
