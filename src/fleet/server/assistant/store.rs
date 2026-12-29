//! The assistant's server-side persistence in `fleet.db`: items (what it held, handled or would
//! have done), the activity feed, per-project and per-session settings, driving and pause flags,
//! stall fingerprints and the figures behind its track record. Plus `decisions.md`, a text-free
//! line per decision and setting change.
//!
//! Text from a session is stored only for items and activity entries with `text_stored` set (the
//! profile's `store_text`): for any other item those columns are never written, and an activity
//! entry keeps only a fixed summary, so the database holds none (and with `secure_delete` on,
//! pruned text is overwritten, not left in free pages).

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::repo_project;
use crate::config::{Care, Level};
use crate::fleet::ask::{self, Askable, Missing, Refusal};
use crate::fleet::dialog::DialogAnswer;
use crate::fleet::grounds;
use crate::fleet::looks::{Look, Tracker};
use crate::fleet::proto::{
    BriefPart, Confidence, ItemBrief, JudgeExample, ProjectSummary, SaidAt, SinceAsked, StallKind,
};

/// Longest reason copied into a `decisions.md` line.
const REASON_MAX: usize = 160;
/// Longest id, profile or project copied into a `decisions.md` line.
const TOKEN_MAX: usize = 128;

/// What an item is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// Waiting for the owner's answer.
    Held,
    /// A reply the assistant sent on a clear case.
    Handled,
    /// A reply the assistant sent on a guess.
    Guessed,
    /// Shadow level: the reply it would have sent.
    WouldReply,
    /// Shadow level: it would have held this for the owner.
    WouldHold,
}

/// How an item ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    Answered,
    ResolvedWithoutYou,
    Undone,
    Dismissed,
}

/// How a decision turned out, once known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Shadow: the owner then said what the assistant would have.
    Matched,
    /// Shadow: the owner said something else.
    Differed,
    /// A sent reply the owner left alone.
    Kept,
    /// A sent reply the owner undid.
    Undone,
    /// A sent reply the owner called wrong.
    Wrong,
}

/// Where asking the session for what the owner needs stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskState {
    /// Nothing was sent; the owner can have it sent.
    Offered,
    /// Nothing was sent and nothing may be: a dialog is open, or it was asked once already.
    Barred,
    /// It was asked, and is at work on it.
    Waiting,
    /// It was asked and stopped again without a question of its own.
    Answered,
    /// It was asked and has not answered for a while.
    Unanswered,
}

/// What a session owes the owner before they decide, and whether it was asked for it. Fixed words
/// only, so it is kept for every profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAsk {
    pub missing: Vec<Missing>,
    pub state: AskState,
    /// When it was asked (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// Why it is barred, where that is known.
    #[serde(
        default,
        deserialize_with = "crate::fleet::ask::known_why",
        skip_serializing_if = "Option::is_none"
    )]
    pub why: Option<Refusal>,
}

impl SessionAsk {
    /// `missing` is owed and nothing was sent; `askable`: whether the session can be asked for it.
    pub fn owed(missing: Vec<Missing>, askable: Askable) -> SessionAsk {
        let (state, why) = match askable {
            Askable::Yes => (AskState::Offered, None),
            Askable::No(why) => (AskState::Barred, why),
        };
        SessionAsk {
            missing,
            state,
            at: None,
            why,
        }
    }
}

/// Why no judge has read an item's question: a code for a view to go by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnreadWhy {
    /// The day's runs are used up.
    Limit,
    /// The assistant's share of the pool is used up.
    Allowance,
    /// The pool itself is nearly full.
    Capacity,
    /// Its machine is offline.
    NoMachine,
    TimedOut,
    /// The run failed, or gave no verdict.
    Failed,
    /// The rules file can't be read.
    Rules,
    /// The machine's pooltime is too old to judge.
    Agent,
}

impl UnreadWhy {
    /// The same in words, after "couldn't judge: ".
    pub fn words(self) -> &'static str {
        match self {
            UnreadWhy::Limit => "daily run cap reached",
            UnreadWhy::Allowance => "over the pool allowance",
            UnreadWhy::Capacity => "pool capacity is low",
            UnreadWhy::NoMachine => "its machine is offline",
            UnreadWhy::TimedOut => "the judge timed out",
            UnreadWhy::Failed => "the judge failed",
            UnreadWhy::Rules => "the rules file is unreadable",
            UnreadWhy::Agent => "the agent cannot judge",
        }
    }
}

/// An item no judge has read yet, or none will.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unread {
    pub why: UnreadWhy,
    /// When it is tried next (Unix ms), where that is known: not while its machine is offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<u64>,
    /// It is not tried again.
    #[serde(default, rename = "final")]
    pub last: bool,
    /// How many reads of it failed.
    #[serde(default, skip_serializing_if = "is_none_yet")]
    pub failures: u32,
}

/// What an item's session asked, as it was when the item was filed: taken by code from its
/// messages and its dialog, and kept while the question is the item's.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskedOf {
    /// When the message was written, or the dialog opened (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// The message that asks, as markdown; before a dialog, what the session wrote just before it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The questions of the dialog, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dialog: Vec<AskedQuestion>,
    /// How many more it has.
    #[serde(skip_serializing_if = "is_none")]
    pub more: usize,
    /// Where the question stands in `text`, word for word; none where the assistant had to word it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    /// When it first asked this (Unix ms) and how often, where it asked more than once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_at: Option<u64>,
    #[serde(skip_serializing_if = "is_none")]
    pub times: usize,
    /// What it asked before it changed the question, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<SaidAt>,
    /// The folder its paths are from ([`pooltime_plugin::Peek::folder`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// A list has only the short parts: the text, descriptions and previews are on the item's own
    /// route.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub short: bool,
}

/// One question of a dialog: [`pooltime_plugin::Question`], no longer than an item keeps.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskedQuestion {
    pub question: String,
    pub header: Option<String>,
    pub multi_select: bool,
    pub options: Vec<AskedOption>,
    /// How many more it has.
    #[serde(skip_serializing_if = "is_none")]
    pub more: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskedOption {
    /// What the option says, word for word. An answer is sent in these words, unless `cut`.
    pub label: String,
    /// The label goes on: what is here is no answer.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// The most of a question, header or label in a list, in characters.
const LISTED: usize = 200;

impl AskedOf {
    /// What a list of items says of it.
    pub fn shortened(mut self) -> AskedOf {
        self.short = !self.text.is_empty();
        self.text.clear();
        // Whether it was cut.
        let cut = |t: &mut String| {
            let end = t.char_indices().nth(LISTED).map(|(i, _)| i);
            if let Some(end) = end {
                t.truncate(end);
                t.push('…');
            }
            end.is_some()
        };
        for q in &mut self.dialog {
            self.short |= cut(&mut q.question) | q.header.as_mut().is_some_and(cut);
            for o in &mut q.options {
                o.cut |= cut(&mut o.label);
                self.short |= o.cut || o.description.is_some() || o.preview.is_some();
                (o.description, o.preview) = (None, None);
            }
        }
        self
    }
}

fn is_none(n: &usize) -> bool {
    *n == 0
}

fn is_none_yet(n: &u32) -> bool {
    *n == 0
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Item {
    /// Assigned by [`AssistantStore::insert_item`]; ignored on insert.
    pub id: i64,
    pub profile: String,
    /// Keep the session's text in the db. Off: `name`, `decision_key`, `question`, `steps`,
    /// `suggested_answers`, `reply`, `reason`, `precedent` and `owner_text` are never stored.
    pub text_stored: bool,
    pub session_id: String,
    pub machine: String,
    pub project: String,
    pub name: String,
    pub level: Level,
    pub care: Care,
    pub kind: ItemKind,
    pub stall: StallKind,
    pub question: Option<String>,
    pub steps: Vec<String>,
    pub suggested_answers: Vec<String>,
    /// What was sent, or would have been.
    pub reply: Option<String>,
    pub reason: String,
    pub precedent: Option<String>,
    pub confidence: Option<Confidence>,
    pub always_ask: bool,
    pub decision_key: Option<String>,
    pub fingerprint: String,
    /// Since when the owner has waited: when the stall was first filed.
    pub created_at: u64,
    pub resolved_at: Option<u64>,
    pub resolution: Option<Resolution>,
    pub owner_text: Option<String>,
    pub outcome: Option<Outcome>,
    /// A would-reply only: whether `safe`, at the item's care, would have sent the same reply
    /// (the subset the "raise to safe" figure is counted on). `None`: not known (older rows).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safe_would_send: Option<bool>,
    /// What a compare said of the owner's own answer: whether it made a decision of an
    /// always-ask type. `None`: not known (no compare, or an older agent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_always_ask: Option<bool>,
    /// A held or would-hold item that is for the owner to look at when they have a minute, not
    /// a question waiting on them (loose ends that ask nothing, such as a PR up for review).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub to_check: bool,
    /// What the owner said was wrong with the reply (kept, like `owner_text`, only for a profile
    /// that stores text). Apart from `owner_text`, so a later answer to a would-reply keeps it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrong_note: Option<String>,
    /// The judge's brief for the owner (kept, like the other text, only for a profile that
    /// stores text). `None`: not judged, or by an older agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief: Option<ItemBrief>,
    /// When it was judged, at the level it has: later than `created_at` for a stall read again.
    /// `None`: when it was filed (older rows).
    #[serde(skip)]
    pub judged_at: Option<u64>,
    /// What the session has not given the owner yet, on an item that waits on them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask: Option<SessionAsk>,
    /// What the message it is about links to, in order (at most 8): taken from the message, not
    /// written by the judge, so it is there when none ran. Text, kept as the other text is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub looks: Vec<Look>,
    /// When the session wrote that message (Unix ms), where its machine says.
    #[serde(rename = "asked_at", skip_serializing_if = "Option::is_none")]
    pub question_at: Option<u64>,
    /// Why no judge has read it. `None`: one has, or its level has none read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unread: Option<Unread>,
    /// It is about a question in the session's own text, which stands however the session goes on
    /// until the owner writes or it asks another.
    #[serde(skip)]
    pub in_text: bool,
    /// Where its session stood when it was last looked at ([`super::stall::place`]): words of the
    /// owner's answer it only there. `None`: `fingerprint` says it (older rows).
    #[serde(skip)]
    pub place: Option<String>,
    /// What was asked. Text, kept as the other text is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked: Option<AskedOf>,
    /// The owner's answer was with the session's machine, and the session not running: it goes when
    /// that next starts.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub queued: bool,
    /// What the owner answered to each question of its dialog, where they answered by question.
    /// Text, kept as `owner_text` is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<DialogAnswer>,
    /// Claude Code's hook waits beside its dialog now, so each question can get an answer of its
    /// own ([`SessionInfo::dialog_hook`](crate::fleet::proto::SessionInfo::dialog_hook)). Said on
    /// the way to a view, never stored.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hook: bool,
    /// What happened in its session since it asked; none where it has stood there since.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<SinceAsked>,
    /// The owner answered it in the session itself. Text, kept as `owner_text` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answered: Option<SaidAt>,
    /// The owner put off the job it is about, in these words: it waits on them no more, and stays
    /// listed. Text, kept as `owner_text` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub later: Option<SaidAt>,
    /// When the owner opened something of what there is to look at, and saw the job's steps, from
    /// any view (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub looked_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_seen_at: Option<u64>,
}

impl Item {
    /// When it was judged: when it was filed, where nothing says otherwise.
    pub fn judged(&self) -> u64 {
        self.judged_at.unwrap_or(self.created_at)
    }

    /// When its session was asked for something, if it was. (Not [`Item::question_at`], which
    /// views get as `asked_at`: when the session asked the owner.)
    pub fn asked_at(&self) -> Option<u64> {
        self.ask.as_ref()?.at
    }

    /// Whether this open item waits on the owner (Needs you), as opposed to being there to
    /// check. A would-reply waits while it is open: the loop closes it once its session moves
    /// on from the stall it was made for.
    pub fn waits(&self) -> bool {
        match self.kind {
            ItemKind::Held | ItemKind::WouldHold => !self.to_check,
            ItemKind::WouldReply => true,
            ItemKind::Handled | ItemKind::Guessed => false,
        }
    }
}

/// What the owner did with the last like items (same profile, project, kind of stall and
/// to-check flag): the habit a card may repeat without a model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Habit {
    /// How many like items it counts (at most [`HABIT_OF`]).
    pub of: u32,
    pub dismissed: u32,
    pub answered: u32,
    /// The owner's most frequent answer among them, in their latest words (only where text is
    /// kept).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_reply: Option<String>,
    pub top_count: u32,
}

/// How many like items a habit counts.
pub const HABIT_OF: usize = 5;
/// How many past stalls the judge is shown.
pub const EXAMPLES_OF: usize = 6;
/// The longest text of one in an example.
const EXAMPLE_TEXT: usize = 240;

/// An answer as two are compared: one line, any case, without end marks or Claude Code's
/// "(Recommended)" mark.
pub fn answer_key(text: &str) -> String {
    text.replace("(Recommended)", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', '!', '?'])
        .to_lowercase()
}

/// How [`owner_settled`] names an answer that is the assistant's own guess, agreed with. The
/// owner went along with it once: that is no habit, and nothing they said themselves.
pub const AGREED_GUESS: &str = "agreed_guess";

/// Whether the owner's answer to `i` is the guess it was shown with, or has one of several.
fn agreed_to_guess(i: &Item) -> bool {
    let (Some(b), Some(said)) = (&i.brief, &i.owner_text) else {
        return false;
    };
    let said = answer_key(said);
    let whole = b.is_guess()
        && b.recommend_reply
            .as_deref()
            .is_some_and(|r| answer_key(r) == said);
    // A reply built of several answers: "Colour: green. Size: large."
    let labels = BriefPart::labels(&b.parts);
    let mut guessed = b.parts.iter().zip(&labels).filter(|(p, _)| p.guessed());
    let part = guessed.any(|(p, label)| {
        let pick = p.pick.and_then(|n| p.options.get(n));
        pick.is_some_and(|o| said.contains(&answer_key(&format!("{label}: {o}"))))
    });
    whole || part
}

/// How the owner settled a closed item, for the habit and the judge's examples: `answered`,
/// `agreed`, [`AGREED_GUESS`], `dismissed`, `wrong` or `undone`. `None` when they didn't (it resolved without
/// them, or is open).
pub fn owner_settled(i: &Item) -> Option<&'static str> {
    match (i.outcome, i.resolution) {
        (Some(Outcome::Wrong), _) => Some("wrong"),
        (Some(Outcome::Undone), _) | (_, Some(Resolution::Undone)) => Some("undone"),
        (_, Some(Resolution::Dismissed)) => Some("dismissed"),
        (Some(Outcome::Matched | Outcome::Kept), _) => Some("agreed"),
        (_, Some(Resolution::Answered)) if agreed_to_guess(i) => Some(AGREED_GUESS),
        (_, Some(Resolution::Answered)) if i.owner_text.is_some() || !i.text_stored => {
            Some("answered")
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ActivityEntry {
    pub at: u64,
    pub profile: String,
    pub session_id: Option<String>,
    pub project: Option<String>,
    pub kind: String,
    /// Free text of the entry. Replaced by a fixed, text-free summary when `text_stored` is false
    /// or `item_id` names an item whose text is not stored.
    pub text: String,
    pub item_id: Option<i64>,
    pub by_owner: bool,
    /// Whether `text` may be kept (the profile's `store_text`). Off: only a fixed summary is
    /// written, whether or not the entry names an item.
    pub text_stored: bool,
}

/// What a setting applies to. Projects are per profile; a session id is unique on its own.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    Project { profile: String, project: String },
    Session(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setting {
    pub level: Option<Level>,
    pub care: Option<Care>,
    pub set_at: u64,
}

/// The track record of a project over a window. Shadow figures count would-replies only (a
/// held item's compare never enters them); sends count handled and guessed items.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Figures {
    /// Would-replies the owner's answer matched, or the owner confirmed by hand.
    pub shadow_matched: u32,
    pub shadow_differed: u32,
    /// Differed would-replies `safe` would have sent too, whose owner answer was of an
    /// always-ask type.
    pub differed_always_ask: u32,
    pub sent: u32,
    /// Sent replies the owner confirmed.
    pub kept: u32,
    pub undone: u32,
    pub wrong: u32,
    /// Sent replies nobody has confirmed, undone or called wrong yet.
    pub unreviewed: u32,
    /// The "raise to safe" figure: would-replies `safe` would have sent too, matched with an
    /// owner answer known not to be of an always-ask type...
    pub safe_matched: u32,
    /// ... and differed (whatever the owner's answer was).
    pub safe_differed: u32,
    /// Would-replies `safe` would have sent too, whose owner answer was of an always-ask type,
    /// matched or not: any one blocks the raise to `safe`.
    pub safe_always_ask: u32,
}

/// Where a project was said to stand, as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSummary {
    pub profile: String,
    pub project: String,
    /// `None` for a profile that keeps no text.
    pub text: Option<ProjectSummary>,
    /// When what it was written from was read (Unix ms).
    pub at: u64,
    /// What it was written from, to tell whether that changed since. `None` as `text`.
    pub facts: Option<String>,
}

/// When a project may next be written about, for a restart to go by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredTry {
    pub profile: String,
    pub project: String,
    /// Unix ms.
    pub not_before: u64,
    /// Runs that failed since the last that worked.
    pub fails: u32,
    /// Its runs of the last day it had any, as the budget keeps its own.
    pub day: String,
}

/// What [`AssistantStore::reopen_dismissed`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reopen {
    Done,
    /// Open, missing, or resolved some other way than dismissed.
    NotDismissed,
    /// Another stall item of its session is open, or any item is newer.
    Replaced,
}

/// The assistant's tables in `fleet.db`, behind one connection. Cheap to clone.
#[derive(Clone)]
pub struct AssistantStore {
    conn: Arc<Mutex<Connection>>,
    dir: Arc<PathBuf>,
}

const ITEM_COLS: &str = "id, profile, text_stored, session_id, machine, project, name, level, \
    care, kind, stall, question, steps, suggested_answers, reply, reason, precedent, confidence, \
    always_ask, decision_key, fingerprint, created_at, resolved_at, resolution, owner_text, outcome, \
    safe_would_send, owner_always_ask, to_check, wrong_note, brief, \
    judged_at, ask, looks, question_at, in_text, unread, place, asked, queued, answers, \
    since, answered, later, looked_at, job_seen_at";

/// The note of when deliveries began to be recorded without a gap.
const DELIVERIES: &str = "deliveries_from";

/// A message that shows this close to a delivery may be it: queued, or by another clock.
const DELIVERY_NEAR_MS: u64 = 10 * 60_000;

/// The lines of an answer that has no letter or digit: an emoji.
const BARE: &str = "*";

/// When an item was judged ([`Item::judged_at`]): what its level's figures go by.
const JUDGED: &str = "COALESCE(judged_at, created_at)";

/// Which settled items are like one: [`AssistantStore::settled_items`].
struct Like<'a> {
    profile: &'a str,
    stall: StallKind,
    project: Option<&'a str>,
    to_check: Option<bool>,
    since: u64,
}

/// The most rules that wait for the owner's yes in one profile.
pub const MAX_PROPOSALS: usize = 20;

/// A rule that a session asked for: it backs nothing until the owner accepts it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    pub rule: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub always_ask: bool,
    /// Unix ms.
    pub at: u64,
}

impl Proposal {
    fn of(&self) -> Option<&str> {
        self.project.as_deref()
    }

    pub fn is(&self, rule: &str, project: Option<&str>) -> bool {
        let same = match (self.of(), project) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            (a, b) => a.is_none() && b.is_none(),
        };
        same && self.rule == rule.trim()
    }
}

/// What is kept of a delivered `text`: its lines' hashes.
pub(super) fn delivered_lines(text: &str) -> Vec<String> {
    let keys = grounds::line_keys(text);
    match keys.is_empty() {
        // That something went is worth knowing by itself.
        true => vec![String::new()],
        false => keys,
    }
}

/// The enum as its snake_case string.
fn enc<T: Serialize>(v: &T) -> anyhow::Result<String> {
    match serde_json::to_value(v)? {
        serde_json::Value::String(s) => Ok(s),
        other => anyhow::bail!("not a plain enum: {other}"),
    }
}

fn dec<T: DeserializeOwned>(s: &str) -> anyhow::Result<T> {
    Ok(serde_json::from_value(serde_json::Value::String(
        s.to_owned(),
    ))?)
}

fn conversion(
    idx: usize,
    e: impl Into<Box<dyn std::error::Error + Send + Sync>>,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, e.into())
}

fn col<T: DeserializeOwned>(row: &Row<'_>, idx: usize) -> rusqlite::Result<T> {
    let s: String = row.get(idx)?;
    dec(&s).map_err(|e| conversion(idx, e))
}

fn col_opt<T: DeserializeOwned>(row: &Row<'_>, idx: usize) -> rusqlite::Result<Option<T>> {
    match row.get::<_, Option<String>>(idx)? {
        Some(s) => dec(&s).map(Some).map_err(|e| conversion(idx, e)),
        None => Ok(None),
    }
}

fn col_vec(row: &Row<'_>, idx: usize) -> rusqlite::Result<Vec<String>> {
    match row.get::<_, Option<String>>(idx)? {
        Some(s) => serde_json::from_str(&s).map_err(|e| conversion(idx, e)),
        None => Ok(Vec::new()),
    }
}

/// A column of JSON; one this version can't read is none.
fn col_json<T: DeserializeOwned>(row: &Row<'_>, idx: usize) -> rusqlite::Result<Option<T>> {
    let text = row.get::<_, Option<String>>(idx)?;
    Ok(text.and_then(|s| serde_json::from_str(&s).ok()))
}

/// `said` as it is kept: when, and the words only with an item whose text is stored.
fn kept_said(said: &SaidAt, keep: bool) -> anyhow::Result<String> {
    let text = if keep { said.text.as_str() } else { "" };
    let said = SaidAt {
        at: said.at,
        text: text.to_owned(),
    };
    Ok(serde_json::to_string(&said)?)
}

/// `since` as it is kept: counts and times, and the words only with an item whose text is stored.
fn kept_since(since: &SinceAsked, keep: bool) -> anyhow::Result<String> {
    let mut since = since.clone();
    since.newest = since.newest.filter(|_| keep);
    Ok(serde_json::to_string(&since)?)
}

fn item_from_row(row: &Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: row.get(0)?,
        profile: row.get(1)?,
        text_stored: row.get(2)?,
        session_id: row.get(3)?,
        machine: row.get(4)?,
        project: row.get(5)?,
        name: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
        level: col(row, 7)?,
        care: col(row, 8)?,
        kind: col(row, 9)?,
        stall: col(row, 10)?,
        question: row.get(11)?,
        steps: col_vec(row, 12)?,
        suggested_answers: col_vec(row, 13)?,
        reply: row.get(14)?,
        reason: row.get::<_, Option<String>>(15)?.unwrap_or_default(),
        precedent: row.get(16)?,
        confidence: col_opt(row, 17)?,
        always_ask: row.get(18)?,
        decision_key: row.get(19)?,
        fingerprint: row.get(20)?,
        created_at: row.get::<_, i64>(21)? as u64,
        resolved_at: row.get::<_, Option<i64>>(22)?.map(|v| v as u64),
        resolution: col_opt(row, 23)?,
        owner_text: row.get(24)?,
        outcome: col_opt(row, 25)?,
        safe_would_send: row.get(26)?,
        owner_always_ask: row.get(27)?,
        to_check: row.get(28)?,
        wrong_note: row.get(29)?,
        // A brief this version can't read is dropped, not an error: the card falls back.
        brief: row
            .get::<_, Option<String>>(30)?
            .and_then(|s| serde_json::from_str(&s).ok()),
        judged_at: row.get::<_, Option<i64>>(31)?.map(|v| v as u64),
        ask: row
            .get::<_, Option<String>>(32)?
            .and_then(|s| serde_json::from_str(&s).ok()),
        looks: row
            .get::<_, Option<String>>(33)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        question_at: row.get::<_, Option<i64>>(34)?.map(|v| v as u64),
        in_text: row.get(35)?,
        unread: row
            .get::<_, Option<String>>(36)?
            .and_then(|s| serde_json::from_str(&s).ok()),
        place: row.get(37)?,
        asked: row
            .get::<_, Option<String>>(38)?
            .and_then(|s| serde_json::from_str(&s).ok()),
        queued: row.get(39)?,
        answers: row
            .get::<_, Option<String>>(40)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
        hook: false,
        since: col_json(row, 41)?,
        answered: col_json(row, 42)?,
        later: col_json(row, 43)?,
        looked_at: row.get::<_, Option<i64>>(44)?.map(|v| v as u64),
        job_seen_at: row.get::<_, Option<i64>>(45)?.map(|v| v as u64),
    })
}

fn get_item(conn: &Connection, id: i64) -> anyhow::Result<Option<Item>> {
    Ok(conn
        .query_row(
            &format!("SELECT {ITEM_COLS} FROM assistant_items WHERE id = ?1"),
            [id],
            item_from_row,
        )
        .optional()?)
}

/// `s` as one `decisions.md` word: no whitespace or control characters, bounded.
fn token(s: &str) -> String {
    s.chars()
        .take(TOKEN_MAX)
        .map(|c| {
            if c.is_whitespace() || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// `s` on one line, bounded.
fn one_line(s: &str) -> String {
    let flat: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    flat.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(REASON_MAX)
        .collect()
}

fn opt_str<T: Serialize>(v: &Option<T>) -> String {
    v.as_ref()
        .and_then(|v| enc(v).ok())
        .unwrap_or_else(|| "-".into())
}

/// The fixed summary shown in place of the text of an item that is not stored.
fn summary(kind: ItemKind, stall: StallKind) -> String {
    let stall = enc(&stall).unwrap_or_default();
    match kind {
        ItemKind::Held => format!("held: {stall}"),
        ItemKind::Handled | ItemKind::Guessed => "sent reply".into(),
        ItemKind::WouldReply => "would reply".into(),
        ItemKind::WouldHold => format!("would hold: {stall}"),
    }
}

impl AssistantStore {
    /// Open (creating when absent) the assistant's tables in the fleet database `db`, shared with
    /// [`FleetAuth`](crate::fleet::server::auth::FleetAuth); `dir` is where `decisions.md` goes.
    pub fn open(db: &Path, dir: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = db.parent() {
            crate::fsutil::create_private_dir(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        crate::fsutil::create_private_dir(dir)
            .with_context(|| format!("create {}", dir.display()))?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(db)
            .with_context(|| format!("create {}", db.display()))?;
        let conn = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // Deleted text is overwritten, not left in free pages.
        conn.pragma_update(None, "secure_delete", true)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS assistant_items (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 profile TEXT NOT NULL,
                 text_stored INTEGER NOT NULL,
                 session_id TEXT NOT NULL,
                 machine TEXT NOT NULL,
                 project TEXT NOT NULL,
                 name TEXT,
                 level TEXT NOT NULL,
                 care TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 stall TEXT NOT NULL,
                 question TEXT,
                 steps TEXT,
                 suggested_answers TEXT,
                 reply TEXT,
                 reason TEXT,
                 precedent TEXT,
                 confidence TEXT,
                 always_ask INTEGER NOT NULL,
                 decision_key TEXT,
                 fingerprint TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 resolved_at INTEGER,
                 resolution TEXT,
                 owner_text TEXT,
                 outcome TEXT
             );
             CREATE INDEX IF NOT EXISTS assistant_items_project
                 ON assistant_items (profile, project, created_at);
             CREATE INDEX IF NOT EXISTS assistant_items_created ON assistant_items (created_at);
             CREATE TABLE IF NOT EXISTS assistant_activity (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 at INTEGER NOT NULL,
                 profile TEXT NOT NULL,
                 session_id TEXT,
                 project TEXT,
                 kind TEXT NOT NULL,
                 text TEXT NOT NULL,
                 item_id INTEGER,
                 by_owner INTEGER NOT NULL,
                 text_stored INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS assistant_activity_at ON assistant_activity (at);
             CREATE TABLE IF NOT EXISTS assistant_settings (
                 scope TEXT NOT NULL,
                 profile TEXT NOT NULL,
                 key TEXT NOT NULL,
                 level TEXT,
                 care TEXT,
                 set_at INTEGER NOT NULL,
                 PRIMARY KEY (scope, profile, key)
             );
             CREATE TABLE IF NOT EXISTS assistant_driving (
                 session_id TEXT PRIMARY KEY
             );
             CREATE TABLE IF NOT EXISTS assistant_seen (
                 fingerprint TEXT PRIMARY KEY,
                 at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS assistant_delivered (
                 session_id TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 line TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS assistant_delivered_line ON assistant_delivered (line);
             CREATE INDEX IF NOT EXISTS assistant_delivered_at
                 ON assistant_delivered (session_id, at);
             CREATE TABLE IF NOT EXISTS assistant_answers (
                 session_id TEXT NOT NULL,
                 item TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 lines TEXT NOT NULL,
                 shown INTEGER
             );
             CREATE INDEX IF NOT EXISTS assistant_answers_at
                 ON assistant_answers (session_id, at);
             CREATE TABLE IF NOT EXISTS assistant_kv (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS assistant_project_summaries (
                 profile TEXT NOT NULL,
                 project TEXT NOT NULL,
                 overall TEXT,
                 moving TEXT,
                 at INTEGER NOT NULL,
                 facts TEXT,
                 PRIMARY KEY (profile, project)
             );
             CREATE TABLE IF NOT EXISTS assistant_summary_tries (
                 profile TEXT NOT NULL,
                 project TEXT NOT NULL,
                 not_before INTEGER NOT NULL,
                 fails INTEGER NOT NULL,
                 day TEXT NOT NULL,
                 PRIMARY KEY (profile, project)
             );",
        )?;
        // Columns added after the first release: older databases get them, empty.
        for (col, decl) in [
            ("safe_would_send", "INTEGER"),
            ("owner_always_ask", "INTEGER"),
            ("to_check", "INTEGER NOT NULL DEFAULT 0"),
            ("wrong_note", "TEXT"),
            ("brief", "TEXT"),
            ("judged_at", "INTEGER"),
            ("ask", "TEXT"),
            ("looks", "TEXT"),
            ("question_at", "INTEGER"),
            ("in_text", "INTEGER NOT NULL DEFAULT 0"),
            ("unread", "TEXT"),
            ("place", "TEXT"),
            ("asked", "TEXT"),
            ("queued", "INTEGER NOT NULL DEFAULT 0"),
            ("answers", "TEXT"),
            ("since", "TEXT"),
            ("answered", "TEXT"),
            ("later", "TEXT"),
            ("looked_at", "INTEGER"),
            ("job_seen_at", "INTEGER"),
        ] {
            add_column(&conn, "assistant_items", col, decl)?;
        }
        Ok(AssistantStore {
            conn: Arc::new(Mutex::new(conn)),
            dir: Arc::new(dir.to_path_buf()),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn decisions_path(&self) -> PathBuf {
        self.dir.join("decisions.md")
    }

    /// Append one line to `decisions.md`. The database is the record of truth, so a failure here
    /// is logged (no content) and not returned. Callers hold the connection lock, which also
    /// serializes this with [`Self::prune`]'s rewrite.
    fn append_decision(&self, at: u64, line: &str) {
        let write = || -> std::io::Result<()> {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(self.decisions_path())?;
            writeln!(f, "{at} {line}")
        };
        if let Err(e) = write() {
            tracing::warn!(error = %e, "assistant decision log write failed");
        }
    }

    // ---- items ----

    /// Store `item` (its `id` is ignored) and return the new id.
    pub fn insert_item(&self, item: &Item) -> anyhow::Result<i64> {
        let id = Self::insert_on(&self.conn(), item)?;
        self.note_item(id, item)?;
        Ok(id)
    }

    /// Store `item` as the one that takes the place of `closed`, items of its session that are
    /// closed already, and return its id with where its ask stands. For the question it shares
    /// with one of them it knows what they knew: an ask that was made, unless the owner has
    /// written there since (`wrote`), and else what was missing, where it waits on the owner and
    /// names nothing itself. `askable`: whether the session can be asked for that. Read and stored in one
    /// step: once an item is closed no ask begins from it ([`Self::begin_ask`]).
    pub fn insert_in_place_of(
        &self,
        item: &mut Item,
        closed: &[i64],
        wrote: Option<u64>,
        askable: Askable,
    ) -> anyhow::Result<i64> {
        let id = {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            for id in closed {
                let old = get_item(&tx, *id)?.filter(|o| o.fingerprint == item.fingerprint);
                let Some(ask) = old.and_then(|o| o.ask) else {
                    continue;
                };
                let made = ask.at.is_some_and(|at| wrote.is_none_or(|w| w <= at));
                let held = matches!(item.kind, ItemKind::Held | ItemKind::WouldHold);
                if made {
                    item.ask = Some(ask);
                    break;
                }
                if held && !item.to_check && item.ask.is_none() {
                    item.ask = Some(SessionAsk::owed(ask.missing, askable));
                }
            }
            let id = Self::insert_on(&tx, item)?;
            tx.commit()?;
            id
        };
        self.note_item(id, item)?;
        Ok(id)
    }

    /// Insert `item`'s row.
    fn insert_on(conn: &Connection, item: &Item) -> anyhow::Result<i64> {
        let keep = item.text_stored;
        let text = |v: &Option<String>| v.clone().filter(|_| keep);
        let json = |v: &Vec<String>| -> anyhow::Result<Option<String>> {
            keep.then(|| serde_json::to_string(v))
                .transpose()
                .map_err(Into::into)
        };
        conn.execute(
            &format!(
                "INSERT INTO assistant_items ({}) VALUES (NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
                 ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
                 ?, ?, ?, ?, ?, ?, ?)",
                ITEM_COLS
            ),
            params![
                item.profile,
                keep,
                item.session_id,
                item.machine,
                item.project,
                keep.then(|| item.name.clone()),
                enc(&item.level)?,
                enc(&item.care)?,
                enc(&item.kind)?,
                enc(&item.stall)?,
                text(&item.question),
                json(&item.steps)?,
                json(&item.suggested_answers)?,
                text(&item.reply),
                keep.then(|| item.reason.clone()),
                text(&item.precedent),
                item.confidence.as_ref().map(enc).transpose()?,
                item.always_ask,
                text(&item.decision_key),
                item.fingerprint,
                item.created_at as i64,
                item.resolved_at.map(|v| v as i64),
                item.resolution.as_ref().map(enc).transpose()?,
                text(&item.owner_text),
                item.outcome.as_ref().map(enc).transpose()?,
                item.safe_would_send,
                item.owner_always_ask,
                item.to_check,
                text(&item.wrong_note),
                item.brief
                    .as_ref()
                    .filter(|_| keep)
                    .map(serde_json::to_string)
                    .transpose()?,
                item.judged_at.map(|v| v as i64),
                item.ask.as_ref().map(serde_json::to_string).transpose()?,
                (keep && !item.looks.is_empty())
                    .then(|| serde_json::to_string(&item.looks))
                    .transpose()?,
                item.question_at.map(|v| v as i64),
                item.in_text,
                item.unread
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
                item.place,
                item.asked
                    .as_ref()
                    .filter(|_| keep)
                    .map(serde_json::to_string)
                    .transpose()?,
                item.queued,
                (keep && !item.answers.is_empty())
                    .then(|| serde_json::to_string(&item.answers))
                    .transpose()?,
                (item.since.as_ref())
                    .map(|s| kept_since(s, keep))
                    .transpose()?,
                (item.answered.as_ref())
                    .map(|s| kept_said(s, keep))
                    .transpose()?,
                (item.later.as_ref())
                    .map(|s| kept_said(s, keep))
                    .transpose()?,
                item.looked_at.map(|v| v as i64),
                item.job_seen_at.map(|v| v as i64),
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// The line of `decisions.md` for the new item `id`.
    fn note_item(&self, id: i64, item: &Item) -> anyhow::Result<()> {
        let mut line = format!(
            "item {id} profile={} session={} project={} kind={} stall={} level={} care={}",
            token(&item.profile),
            token(&item.session_id),
            token(&item.project),
            enc(&item.kind)?,
            enc(&item.stall)?,
            enc(&item.level)?,
            enc(&item.care)?,
        );
        if item.text_stored && !item.reason.trim().is_empty() {
            line.push_str(&format!(" reason={}", one_line(&item.reason)));
        }
        self.append_decision(item.judged(), &line);
        Ok(())
    }

    /// Every unresolved item of any kind, newest first; callers split by kind (held and would-hold
    /// for the owner, would-reply and guessed to check, any for a stall-clears sweep).
    pub fn open_items(&self) -> anyhow::Result<Vec<Item>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {ITEM_COLS} FROM assistant_items WHERE resolution IS NULL \
             ORDER BY created_at DESC, id DESC"
        ))?;
        let rows = st.query_map([], item_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// [`Self::open_items`] of session `sid`.
    pub fn open_items_for_session(&self, sid: &str) -> anyhow::Result<Vec<Item>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {ITEM_COLS} FROM assistant_items WHERE resolution IS NULL AND session_id = ?1 \
             ORDER BY created_at DESC, id DESC"
        ))?;
        let rows = st.query_map([sid], item_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Items of `profile` for a stall of `stall`, made since `since`, that the owner settled
    /// ([`owner_settled`]), newest settled first: at most `limit` of those `keep` picks. With
    /// `project`, only that repo's ([`repo_project`]: rows that named a folder of it count too);
    /// with `to_check`, only items listed there or not. One query, read row by row until
    /// `limit`.
    fn settled_items(
        &self,
        like: Like<'_>,
        limit: usize,
        keep: impl Fn(&Item) -> bool,
    ) -> anyhow::Result<Vec<Item>> {
        let mut sql = format!(
            "SELECT {ITEM_COLS} FROM assistant_items WHERE profile = ?1 AND stall = ?2 \
             AND {JUDGED} >= ?3 AND resolved_at IS NOT NULL"
        );
        let mut args: Vec<Box<dyn rusqlite::ToSql>> = vec![
            Box::new(like.profile.to_owned()),
            Box::new(enc(&like.stall)?),
            Box::new(like.since as i64),
        ];
        if let Some(p) = like.project {
            // The repo itself, or a folder in it ('0' sorts right after '/').
            args.push(Box::new(p.to_owned()));
            let n = args.len();
            sql.push_str(&format!(
                " AND (project = ?{n} OR (project >= ?{n} || '/' AND project < ?{n} || '0'))"
            ));
        }
        if let Some(t) = like.to_check {
            args.push(Box::new(t));
            sql.push_str(&format!(" AND to_check = ?{}", args.len()));
        }
        sql.push_str(" ORDER BY resolved_at DESC, id DESC");
        let conn = self.conn();
        let mut st = conn.prepare(&sql)?;
        let rows = st.query_map(
            rusqlite::params_from_iter(args.iter().map(|a| a.as_ref())),
            item_from_row,
        )?;
        let mut out = Vec::new();
        for i in rows {
            let i = i?;
            let same_repo = like.project.is_none_or(|p| repo_project(&i.project) == p);
            if same_repo && owner_settled(&i).is_some() && keep(&i) {
                out.push(i);
                if out.len() == limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// The owner's habit for items like `item` since `since`: what they did with the last
    /// [`HABIT_OF`] of the same profile, project, kind of stall and to-check flag. `None` when
    /// there are none, or one of them was marked wrong or undone (a habit that went wrong once
    /// isn't repeated).
    pub fn habit(&self, item: &Item, since: u64) -> anyhow::Result<Option<Habit>> {
        let project = repo_project(&item.project);
        let like = self.settled_items(
            Like {
                profile: &item.profile,
                stall: item.stall,
                project: Some(&project),
                to_check: Some(item.to_check),
                since,
            },
            HABIT_OF,
            |i| i.id != item.id,
        )?;
        if like.is_empty()
            || like
                .iter()
                .any(|i| matches!(owner_settled(i), Some("wrong" | "undone")))
        {
            return Ok(None);
        }
        let dismissed = like
            .iter()
            .filter(|i| owner_settled(i) == Some("dismissed"))
            .count() as u32;
        // The answers in the owner's own words, newest first: the most frequent wins, a tie goes
        // to the newest. A reply of the assistant's they let stand is no words of theirs, nor a
        // guess of its they agreed with.
        let words: Vec<&str> = like
            .iter()
            .filter(|i| matches!(owner_settled(i), Some("answered" | "agreed")))
            .filter_map(|i| i.owner_text.as_deref())
            .filter(|t| !t.trim().is_empty())
            .collect();
        let answered = like
            .iter()
            .filter(|i| matches!(owner_settled(i), Some("answered" | "agreed" | AGREED_GUESS)))
            .count() as u32;
        let mut top: Option<(&str, u32)> = None;
        for w in &words {
            let n = words
                .iter()
                .filter(|o| answer_key(o) == answer_key(w))
                .count() as u32;
            if top.is_none_or(|(_, best)| n > best) {
                top = Some((w, n));
            }
        }
        Ok(Some(Habit {
            of: like.len() as u32,
            dismissed,
            answered,
            top_reply: top.map(|(w, _)| w.trim().to_owned()),
            top_count: top.map_or(0, |(_, n)| n),
        }))
    }

    /// The judge's examples for a stall of `stall` in `project` ([`JudgeExample`]): up to
    /// [`EXAMPLES_OF`] items of `profile` only (profiles are separate tenants) whose text is
    /// kept, settled by the owner since `since`. Those marked wrong come first (they teach the
    /// most), then the same project, then the same kind of stall in the profile's other
    /// projects; newest first within each. Every text is cut to [`EXAMPLE_TEXT`] characters.
    pub fn judge_examples(
        &self,
        profile: &str,
        project: &str,
        stall: StallKind,
        since: u64,
        now: u64,
    ) -> anyhow::Result<Vec<JudgeExample>> {
        let project = repo_project(project);
        let mut like = self.settled_items(
            Like {
                profile,
                stall,
                project: None,
                to_check: None,
                since,
            },
            200,
            |i| i.text_stored,
        )?;
        // Stable: newest first stays within each group.
        like.sort_by_key(|i| {
            (
                owner_settled(i) != Some("wrong"),
                repo_project(&i.project) != project,
            )
        });
        let cut = |t: &Option<String>| {
            t.as_deref()
                .map(|t| {
                    t.split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(EXAMPLE_TEXT)
                        .collect::<String>()
                })
                .filter(|t| !t.trim().is_empty())
        };
        Ok(like
            .iter()
            .take(EXAMPLES_OF)
            .map(|i| JudgeExample {
                project: repo_project(&i.project),
                stall: enc(&i.stall).unwrap_or_default(),
                days_ago: now.saturating_sub(i.created_at) / (24 * 3600 * 1000),
                asked: cut(&i.question),
                would_have_said: cut(&i.reply),
                owner: owner_settled(i).unwrap_or_default().to_owned(),
                owner_text: cut(&i.owner_text),
                note: cut(&i.wrong_note),
            })
            .collect())
    }

    /// Session `sid`'s newest item, open or resolved, for the stall `fp`.
    pub fn item_for(&self, sid: &str, fp: &str) -> anyhow::Result<Option<Item>> {
        Ok(self
            .conn()
            .query_row(
                &format!(
                    "SELECT {ITEM_COLS} FROM assistant_items \
                     WHERE session_id = ?1 AND fingerprint = ?2 ORDER BY id DESC LIMIT 1"
                ),
                [sid, fp],
                item_from_row,
            )
            .optional()?)
    }

    /// The open item `id` is still what its session stands on, now with this stall and from this
    /// place; `dialog`: a dialog asks it too, as this has it. Returns whether that is news.
    pub fn set_place(
        &self,
        id: i64,
        stall: StallKind,
        place: &str,
        in_text: bool,
        dialog: Option<&AskedOf>,
    ) -> anyhow::Result<bool> {
        let conn = self.conn();
        let mut n = conn.execute(
            "UPDATE assistant_items SET stall = ?2, place = ?3, in_text = ?4 \
             WHERE id = ?1 AND resolution IS NULL \
             AND (stall != ?2 OR place IS NOT ?3 OR in_text != ?4)",
            params![id, enc(&stall)?, place, in_text],
        )?;
        if let Some(asked) = dialog {
            let asked = serde_json::to_string(asked)?;
            n += conn.execute(
                "UPDATE assistant_items SET asked = ?2 \
                 WHERE id = ?1 AND resolution IS NULL AND text_stored = 1 AND asked IS NOT ?2",
                params![id, asked],
            )?;
        }
        Ok(n > 0)
    }

    /// The stall `from` of session `sid` is `to` from now on: its open item, and what is marked of
    /// it (seen, pushed, read again).
    pub fn rename_stall(&self, sid: &str, from: &str, to: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        for mark in ["", "pushed:", "brief:", "facts:"] {
            conn.execute(
                "INSERT OR IGNORE INTO assistant_seen (fingerprint, at) \
                 SELECT ?2, at FROM assistant_seen WHERE fingerprint = ?1",
                [format!("{mark}{from}"), format!("{mark}{to}")],
            )?;
        }
        conn.execute(
            "UPDATE assistant_items SET fingerprint = ?3 \
             WHERE session_id = ?1 AND fingerprint = ?2 AND resolution IS NULL",
            [sid, from, to],
        )?;
        Ok(())
    }

    /// The open item `id` is a dialog's now, asked in its words and with its answers.
    pub fn ask_in_dialog(
        &self,
        id: i64,
        place: &str,
        (question, answers): (Option<&str>, &[String]),
        brief: Option<&ItemBrief>,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE assistant_items SET place = ?2, in_text = 0, \
             question = CASE WHEN text_stored = 1 THEN COALESCE(?3, question) END, \
             suggested_answers = CASE WHEN text_stored = 1 THEN ?4 END, \
             brief = CASE WHEN text_stored = 1 THEN ?5 END \
             WHERE id = ?1 AND resolution IS NULL",
            params![
                id,
                place,
                question,
                serde_json::to_string(answers)?,
                brief.map(serde_json::to_string).transpose()?
            ],
        )?;
        Ok(())
    }

    /// The open item `id` was read after all. Returns whether that is news.
    pub fn clear_unread(&self, id: i64) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "UPDATE assistant_items SET unread = NULL \
             WHERE id = ?1 AND resolution IS NULL AND unread IS NOT NULL",
            [id],
        )?;
        Ok(n == 1)
    }

    /// The open item `id` is not read, now for this reason. One that was read before keeps its own.
    /// Returns whether that is news.
    pub fn set_unread(&self, id: i64, unread: &Unread, reason: &str) -> anyhow::Result<bool> {
        let said = serde_json::to_string(unread)?;
        let n = self.conn().execute(
            "UPDATE assistant_items SET unread = ?2, \
             reason = CASE WHEN text_stored = 1 AND confidence IS NULL THEN ?3 ELSE reason END \
             WHERE id = ?1 AND resolution IS NULL AND unread IS NOT ?2",
            params![id, said, reason],
        )?;
        Ok(n == 1)
    }

    /// Replies the assistant sent (handled or guessed) created at or after `since_ms`, newest
    /// first.
    pub fn handled_since(&self, since_ms: u64) -> anyhow::Result<Vec<Item>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {ITEM_COLS} FROM assistant_items WHERE kind IN ('handled', 'guessed') \
             AND created_at >= ?1 ORDER BY created_at DESC, id DESC"
        ))?;
        let rows = st.query_map([since_ms as i64], item_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn item(&self, id: i64) -> anyhow::Result<Option<Item>> {
        get_item(&self.conn(), id)
    }

    /// Record how item `id` ended, at `at`, replacing an earlier resolution. `Undone` also sets
    /// the outcome to `Undone` in the same statement, so the two never disagree. An item that is
    /// gone (pruned) is left alone.
    pub fn resolve(&self, id: i64, r: Resolution, at: u64) -> anyhow::Result<()> {
        let conn = self.conn();
        self.resolve_where(&conn, id, r, at, "")?;
        Ok(())
    }

    /// [`Self::resolve`] only when the item is still unresolved; returns whether it changed. For
    /// a sweep that must not overwrite an owner's answer it raced.
    pub fn resolve_open(&self, id: i64, r: Resolution, at: u64) -> anyhow::Result<bool> {
        let conn = self.conn();
        self.resolve_where(&conn, id, r, at, " AND resolution IS NULL")
    }

    /// The owner answered item `id` (of the stall `fp`) with `text` at `at`: resolve it so when it is
    /// open, or when the sweep closed it first, having seen the session move on with that answer.
    /// `queued`: the answer waits there until the session starts. Returns whether it was resolved
    /// now, and only then is `e` logged.
    pub fn answered(
        &self,
        (id, fp): (i64, &str),
        text: &str,
        queued: bool,
        at: u64,
        e: &ActivityEntry,
    ) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        // From the start for writing: one that reads first doesn't wait for another writer.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let swept = enc(&Resolution::ResolvedWithoutYou)?;
        let and = format!(" AND (resolution IS NULL OR resolution = '{swept}')");
        let Some(line) = Self::set_resolution(&tx, id, Resolution::Answered, at, &and)? else {
            return Ok(false);
        };
        tx.execute(
            "UPDATE assistant_items SET queued = ?2, \
             owner_text = CASE WHEN text_stored = 1 THEN ?3 ELSE owner_text END WHERE id = ?1",
            params![id, queued, text],
        )?;
        Self::see(&tx, fp, at)?;
        Self::insert_entry(&tx, e)?;
        tx.commit()?;
        self.append_decision(at, &line);
        Ok(true)
    }

    /// Open item `id` again when the owner dismissed it, and nothing took its place: no other
    /// stall item of its session is open (a sent reply stays unresolved for good and doesn't
    /// count), and no item is newer (so a session never has two rows). An item resolved any
    /// other way, or open, is left alone.
    pub fn reopen_dismissed(&self, id: i64, at: u64) -> anyhow::Result<Reopen> {
        let conn = self.conn();
        let Some(item) = get_item(&conn, id)? else {
            return Ok(Reopen::NotDismissed);
        };
        if item.resolution != Some(Resolution::Dismissed) {
            return Ok(Reopen::NotDismissed);
        }
        let replaced: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM assistant_items \
             WHERE session_id = ?1 AND id != ?2 AND (id > ?2 OR (resolution IS NULL \
               AND kind IN ('held', 'would_hold', 'would_reply'))))",
            params![item.session_id, id],
            |r| r.get(0),
        )?;
        if replaced {
            return Ok(Reopen::Replaced);
        }
        let changed = conn.execute(
            "UPDATE assistant_items SET resolution = NULL, resolved_at = NULL \
             WHERE id = ?1 AND resolution = ?2",
            params![id, enc(&Resolution::Dismissed)?],
        )?;
        if changed == 0 {
            return Ok(Reopen::NotDismissed);
        }
        self.append_decision(
            at,
            &format!(
                "reopen {id} profile={} session={} project={}",
                token(&item.profile),
                token(&item.session_id),
                token(&item.project),
            ),
        );
        Ok(Reopen::Done)
    }

    fn resolve_where(
        &self,
        conn: &Connection,
        id: i64,
        r: Resolution,
        at: u64,
        and: &str,
    ) -> anyhow::Result<bool> {
        let line = Self::set_resolution(conn, id, r, at, and)?;
        if let Some(line) = &line {
            self.append_decision(at, line);
        }
        Ok(line.is_some())
    }

    /// Resolve item `id` where `and` holds: the line for the decision log, if that changed it.
    fn set_resolution(
        conn: &Connection,
        id: i64,
        r: Resolution,
        at: u64,
        and: &str,
    ) -> anyhow::Result<Option<String>> {
        let Some(item) = get_item(conn, id)? else {
            return Ok(None);
        };
        let changed = conn.execute(
            &format!(
                "UPDATE assistant_items SET resolution = ?2, resolved_at = ?3, \
                 outcome = CASE WHEN ?2 = 'undone' THEN 'undone' ELSE outcome END \
                 WHERE id = ?1{and}"
            ),
            params![id, enc(&r)?, at as i64],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(Some(format!(
            "resolve {id} profile={} session={} project={} resolution={}",
            token(&item.profile),
            token(&item.session_id),
            token(&item.project),
            enc(&r)?,
        )))
    }

    /// A look again at open item `id` at a raised `level` left it to the owner: it stands at
    /// that level now, with the judge's `reason` (kept only for a profile that stores text).
    /// Returns whether it was still open.
    pub fn relevel(&self, id: i64, level: Level, reason: &str) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "UPDATE assistant_items SET level = ?2, unread = NULL, \
             reason = CASE WHEN text_stored = 1 THEN ?3 ELSE reason END \
             WHERE id = ?1 AND resolution IS NULL",
            params![id, enc(&level)?, reason],
        )?;
        Ok(n == 1)
    }

    /// Open item `id` has `brief` now (kept only for a profile that stores text), and its session
    /// owes the owner `owes`: what was missing before stays when that names nothing, and an ask
    /// that was made always. `held`: why a new look holds or leaves it, and how sure it was; one
    /// that would have been replied to is then no longer that, unless it has an outcome: the owner's
    /// mark on it counts. Returns whether it was still open.
    pub fn set_brief(
        &self,
        id: i64,
        brief: &ItemBrief,
        owes: Option<&SessionAsk>,
        held: (&str, Confidence),
    ) -> anyhow::Result<bool> {
        let conn = self.conn();
        let open = get_item(&conn, id)?.filter(|i| i.resolution.is_none() && i.text_stored);
        let Some(mut item) = open else {
            return Ok(false);
        };
        if item.asked_at().is_none() {
            item.ask = owes.cloned().or(item.ask);
        }
        if item.kind == ItemKind::WouldReply && item.outcome.is_none() {
            item.kind = ItemKind::WouldHold;
            item.safe_would_send = None;
            item.reason = held.0.to_owned();
            item.confidence = Some(held.1);
            // Its words stay only as the suggestion they still are.
            item.reply = item.reply.filter(|_| brief.suggests_grounded());
        }
        conn.execute(
            "UPDATE assistant_items SET brief = ?2, ask = ?3, kind = ?4, safe_would_send = ?5, \
             reason = ?6, confidence = ?7, reply = ?8 WHERE id = ?1",
            params![
                id,
                serde_json::to_string(brief)?,
                item.ask.as_ref().map(serde_json::to_string).transpose()?,
                enc(&item.kind)?,
                item.safe_would_send,
                item.reason,
                item.confidence.as_ref().map(enc).transpose()?,
                item.reply,
            ],
        )?;
        Ok(true)
    }

    /// Open item `id`, filed as only to check, asks the owner `question` after all: it needs
    /// them. The question is kept only for a profile that stores text.
    pub fn asks_after_all(&self, id: i64, question: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE assistant_items SET to_check = 0, \
             question = CASE WHEN text_stored = 1 THEN ?2 ELSE question END \
             WHERE id = ?1 AND resolution IS NULL",
            params![id, question],
        )?;
        Ok(())
    }

    /// What the owner said about item `id`. A no-op for an item whose text is not stored.
    pub fn set_owner_text(&self, id: i64, text: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE assistant_items SET owner_text = ?2 WHERE id = ?1 AND text_stored = 1",
            params![id, text],
        )?;
        Ok(())
    }

    /// What the owner answered, by question; kept only for a profile that stores text.
    pub fn set_answers(&self, id: i64, answers: &[DialogAnswer]) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE assistant_items SET answers = ?2 WHERE id = ?1 AND text_stored = 1",
            params![id, serde_json::to_string(answers)?],
        )?;
        Ok(())
    }

    /// What its session did since it asked open item `id`. Returns whether that is news.
    pub fn set_since(&self, id: i64, since: Option<&SinceAsked>) -> anyhow::Result<bool> {
        let conn = self.conn();
        let Some(item) = get_item(&conn, id)?.filter(|i| i.resolution.is_none()) else {
            return Ok(false);
        };
        let since = since.map(|s| kept_since(s, item.text_stored)).transpose()?;
        let n = conn.execute(
            "UPDATE assistant_items SET since = ?2 WHERE id = ?1 AND since IS NOT ?2",
            params![id, since],
        )?;
        Ok(n == 1)
    }

    /// The judge's line of that, on open item `id`: only where its brief is stored.
    pub fn set_since_said(&self, id: i64, line: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        let item = get_item(&conn, id)?.filter(|i| i.resolution.is_none() && i.text_stored);
        let Some(mut b) = item.and_then(|i| i.brief) else {
            return Ok(false);
        };
        b.since = Some(line.to_owned());
        conn.execute(
            "UPDATE assistant_items SET brief = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&b)?],
        )?;
        Ok(true)
    }

    /// The owner answered item `id`, which closed without them, in its session with `said`.
    pub fn set_answered(&self, id: i64, said: &SaidAt) -> anyhow::Result<bool> {
        let conn = self.conn();
        let item =
            get_item(&conn, id)?.filter(|i| i.resolution == Some(Resolution::ResolvedWithoutYou));
        let Some(item) = item else { return Ok(false) };
        let n = conn.execute(
            "UPDATE assistant_items SET answered = ?2 WHERE id = ?1 AND answered IS NULL",
            params![id, kept_said(said, item.text_stored)?],
        )?;
        Ok(n == 1)
    }

    /// The owner put off the job of the answered item `id` with `said`: it stays listed. `None`:
    /// it is done, or taken off. Returns whether that is news.
    pub fn set_later(&self, id: i64, said: Option<&SaidAt>) -> anyhow::Result<bool> {
        let conn = self.conn();
        let Some(item) = get_item(&conn, id)? else {
            return Ok(false);
        };
        let said = said.map(|s| kept_said(s, item.text_stored)).transpose()?;
        let n = conn.execute(
            "UPDATE assistant_items SET later = ?2 WHERE id = ?1 AND later IS NOT ?2",
            params![id, said],
        )?;
        Ok(n == 1)
    }

    /// Items the owner answered in the session itself since `since_ms`, the last answered first.
    pub fn answered_since(&self, since_ms: u64) -> anyhow::Result<Vec<Item>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {ITEM_COLS} FROM assistant_items \
             WHERE answered IS NOT NULL AND resolved_at >= ?1 ORDER BY resolved_at DESC, id DESC"
        ))?;
        let rows = st.query_map([since_ms as i64], item_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The jobs the owner put off, the newest first.
    pub fn jobs(&self) -> anyhow::Result<Vec<Item>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {ITEM_COLS} FROM assistant_items WHERE later IS NOT NULL \
             ORDER BY created_at DESC, id DESC"
        ))?;
        let rows = st.query_map([], item_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The owner opened what there is to look at on item `id`, or saw its job's steps (`job`), at
    /// `at`. The first time counts. Returns whether this was it.
    pub fn set_looked(&self, id: i64, job: bool, at: u64) -> anyhow::Result<bool> {
        let col = if job { "job_seen_at" } else { "looked_at" };
        let n = self.conn().execute(
            &format!("UPDATE assistant_items SET {col} = ?2 WHERE id = ?1 AND {col} IS NULL"),
            params![id, at as i64],
        )?;
        Ok(n == 1)
    }

    /// The owner's answer to item `id` waits there until its session starts.
    pub fn set_queued(&self, id: i64) -> anyhow::Result<()> {
        self.conn()
            .execute("UPDATE assistant_items SET queued = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// What the owner said was wrong with the reply; kept only for a profile that stores text.
    pub fn set_wrong_note(&self, id: i64, text: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE assistant_items SET wrong_note = ?2 WHERE id = ?1 AND text_stored = 1",
            params![id, text],
        )?;
        Ok(())
    }

    pub fn set_outcome(&self, id: i64, o: Outcome) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE assistant_items SET outcome = ?2 WHERE id = ?1",
            params![id, enc(&o)?],
        )?;
        Ok(())
    }

    /// The owner's own verdict on a would-reply: matched or differed, and whether their answer
    /// was of an always-ask type (`None`: not known).
    pub fn set_judged_by_owner(
        &self,
        id: i64,
        o: Outcome,
        owner_always_ask: Option<bool>,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE assistant_items SET outcome = ?2, owner_always_ask = ?3 WHERE id = ?1",
            params![id, enc(&o)?, owner_always_ask],
        )?;
        Ok(())
    }

    /// A compare's verdict, recorded only when the item has no outcome yet (the owner's own
    /// verdict, given by hand, wins). Returns whether it was recorded.
    pub fn set_compared(
        &self,
        id: i64,
        o: Outcome,
        owner_always_ask: Option<bool>,
    ) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "UPDATE assistant_items SET outcome = ?2, owner_always_ask = ?3 \
             WHERE id = ?1 AND outcome IS NULL",
            params![id, enc(&o)?, owner_always_ask],
        )?;
        Ok(n == 1)
    }

    // ---- activity ----

    /// Append to the activity feed. The text is replaced by a fixed summary when the entry names
    /// an item whose text is not stored ("held: question", "sent reply"), and by the entry's
    /// `kind` label when `text_stored` is false and there is no such item.
    pub fn log(&self, e: &ActivityEntry) -> anyhow::Result<()> {
        Self::insert_entry(&self.conn(), e)
    }

    /// Do `f` and log it as `e`, or neither: nothing is logged when `f` fails, and it is not done
    /// when it can't be logged (`undo` takes it back if that fails last). Neither may use the
    /// store.
    pub fn log_with<T>(
        &self,
        e: &ActivityEntry,
        f: impl FnOnce() -> anyhow::Result<T>,
        undo: impl FnOnce(T) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        Self::insert_entry(&tx, e)?;
        let done = f()?;
        if let Err(e) = tx.commit() {
            undo(done)?;
            return Err(e.into());
        }
        Ok(())
    }

    fn insert_entry(conn: &Connection, e: &ActivityEntry) -> anyhow::Result<()> {
        let item = match e.item_id {
            Some(id) => get_item(conn, id)?,
            None => None,
        };
        let text = match item {
            Some(i) if !i.text_stored => summary(i.kind, i.stall),
            _ if !e.text_stored => e.kind.clone(),
            _ => e.text.clone(),
        };
        conn.execute(
            "INSERT INTO assistant_activity (at, profile, session_id, project, kind, text, \
             item_id, by_owner, text_stored) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                e.at as i64,
                e.profile,
                e.session_id,
                e.project,
                e.kind,
                text,
                e.item_id,
                e.by_owner,
                e.text_stored
            ],
        )?;
        Ok(())
    }

    /// The newest `limit` entries, newest first; only `session`'s and `profile`'s when given.
    pub fn activity(
        &self,
        limit: usize,
        session: Option<&str>,
        profile: Option<&str>,
    ) -> anyhow::Result<Vec<ActivityEntry>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT at, profile, session_id, project, kind, text, item_id, by_owner, text_stored \
             FROM assistant_activity WHERE (?1 IS NULL OR session_id = ?1) \
             AND (?2 IS NULL OR profile = ?2) ORDER BY at DESC, id DESC LIMIT ?3",
        )?;
        let rows = st.query_map(params![session, profile, limit as i64], |r| {
            Ok(ActivityEntry {
                at: r.get::<_, i64>(0)? as u64,
                profile: r.get(1)?,
                session_id: r.get(2)?,
                project: r.get(3)?,
                kind: r.get(4)?,
                text: r.get(5)?,
                item_id: r.get(6)?,
                by_owner: r.get(7)?,
                text_stored: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    // ---- settings ----

    /// Replace the setting of `scope`, logged in `decisions.md` at its `set_at`.
    pub fn set(&self, scope: &Scope, s: &Setting) -> anyhow::Result<()> {
        self.set_logged_at(scope, s, s.set_at)
    }

    /// [`Self::set`], logged at `at` (a care change keeps the level's `set_at`).
    pub fn set_logged_at(&self, scope: &Scope, s: &Setting, at: u64) -> anyhow::Result<()> {
        let (kind, profile, key) = scope_cols(scope);
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO assistant_settings (scope, profile, key, level, care, set_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                kind,
                profile,
                key,
                s.level.as_ref().map(enc).transpose()?,
                s.care.as_ref().map(enc).transpose()?,
                s.set_at as i64
            ],
        )?;
        let target = match scope {
            Scope::Project { profile, project } => {
                format!(
                    "project profile={} project={}",
                    token(profile),
                    token(project)
                )
            }
            Scope::Session(id) => format!("session session={}", token(id)),
        };
        self.append_decision(
            at,
            &format!(
                "set {target} level={} care={}",
                opt_str(&s.level),
                opt_str(&s.care)
            ),
        );
        Ok(())
    }

    pub fn setting(&self, scope: &Scope) -> anyhow::Result<Option<Setting>> {
        let (kind, profile, key) = scope_cols(scope);
        Ok(self
            .conn()
            .query_row(
                "SELECT level, care, set_at FROM assistant_settings \
                 WHERE scope = ?1 AND profile = ?2 AND key = ?3",
                params![kind, profile, key],
                setting_from_row,
            )
            .optional()?)
    }

    /// Every setting, oldest first.
    pub fn settings(&self) -> anyhow::Result<Vec<(Scope, Setting)>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT level, care, set_at, scope, profile, key FROM assistant_settings \
             ORDER BY set_at, scope, profile, key",
        )?;
        let rows = st.query_map([], |r| {
            let setting = setting_from_row(r)?;
            let scope = match r.get::<_, String>(3)?.as_str() {
                "session" => Scope::Session(r.get(5)?),
                _ => Scope::Project {
                    profile: r.get(4)?,
                    project: r.get(5)?,
                },
            };
            Ok((scope, setting))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    // ---- driving, pause ----

    /// Mark session `sid` as one the owner has handed to the assistant (or take it back).
    pub fn set_driving(&self, sid: &str, on: bool) -> anyhow::Result<()> {
        let conn = self.conn();
        if on {
            conn.execute(
                "INSERT OR IGNORE INTO assistant_driving (session_id) VALUES (?1)",
                [sid],
            )?;
        } else {
            conn.execute("DELETE FROM assistant_driving WHERE session_id = ?1", [sid])?;
        }
        Ok(())
    }

    pub fn driving(&self, sid: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM assistant_driving WHERE session_id = ?1",
                [sid],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The global pause: caps every level at `shadow`.
    pub fn set_paused(&self, on: bool) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO assistant_kv (key, value) VALUES ('paused', ?1)",
            [if on { "1" } else { "0" }],
        )?;
        Ok(())
    }

    pub fn paused(&self) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT value FROM assistant_kv WHERE key = 'paused'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .is_some_and(|v| v == "1"))
    }

    /// A small value kept under `key` (a level suggestion's note, a day's run count). Its own
    /// namespace: no key here reaches the pause flag.
    pub fn note(&self, key: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT value FROM assistant_kv WHERE key = ?1",
                [format!("note/{key}")],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    /// Keep where a project stands, in place of what was kept before. Without `store_text` only
    /// when it was written is.
    pub fn set_summary(&self, s: &StoredSummary, store_text: bool) -> anyhow::Result<()> {
        let text = s.text.as_ref().filter(|_| store_text);
        self.conn().execute(
            "INSERT OR REPLACE INTO assistant_project_summaries
                 (profile, project, overall, moving, at, facts) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                s.profile,
                s.project,
                text.and_then(|t| t.overall.as_deref()),
                text.and_then(|t| t.moving.as_deref()),
                s.at as i64,
                s.facts.as_deref().filter(|_| store_text),
            ],
        )?;
        Ok(())
    }

    /// Where every project was last said to stand.
    pub fn summaries(&self) -> anyhow::Result<Vec<StoredSummary>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT profile, project, overall, moving, at, facts FROM assistant_project_summaries",
        )?;
        let rows = st.query_map([], |r| {
            let overall: Option<String> = r.get(2)?;
            Ok(StoredSummary {
                profile: r.get(0)?,
                project: r.get(1)?,
                text: match overall {
                    None => None,
                    overall => Some(ProjectSummary {
                        overall,
                        moving: r.get(3)?,
                    }),
                },
                at: r.get::<_, i64>(4)? as u64,
                facts: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn set_summary_try(&self, t: &StoredTry) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO assistant_summary_tries
                 (profile, project, not_before, fails, day) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![t.profile, t.project, t.not_before as i64, t.fails, t.day],
        )?;
        Ok(())
    }

    pub fn summary_tries(&self) -> anyhow::Result<Vec<StoredTry>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT profile, project, not_before, fails, day FROM assistant_summary_tries",
        )?;
        let rows = st.query_map([], |r| {
            Ok(StoredTry {
                profile: r.get(0)?,
                project: r.get(1)?,
                not_before: r.get::<_, i64>(2)? as u64,
                fails: r.get(3)?,
                day: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Every note whose key starts with `prefix`, keyed by the rest of the key.
    pub fn notes_under(&self, prefix: &str) -> anyhow::Result<Vec<(String, String)>> {
        let full = format!("note/{prefix}");
        let conn = self.conn();
        let mut st = conn
            .prepare("SELECT key, value FROM assistant_kv WHERE substr(key, 1, length(?1)) = ?1")?;
        let rows = st.query_map([&full], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (key, value) = row?;
            out.push((key[full.len()..].to_string(), value));
        }
        Ok(out)
    }

    /// Where asking the session for item `id` stands now. Only of an open item.
    pub fn set_ask(&self, id: i64, ask: &SessionAsk) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE assistant_items SET ask = ?2 WHERE id = ?1 AND resolution IS NULL",
            params![id, serde_json::to_string(ask)?],
        )?;
        Ok(())
    }

    /// Take open item `id` from offered to waiting at `at`, for one sender only: `None` when it
    /// is not offered (any more), or its session was asked already, for whichever item, and the
    /// owner hasn't written there since (`wrote`: when they last did).
    pub fn begin_ask(
        &self,
        id: i64,
        at: u64,
        wrote: Option<u64>,
    ) -> anyhow::Result<Option<SessionAsk>> {
        let conn = self.conn();
        let open = get_item(&conn, id)?.filter(|i| i.resolution.is_none());
        let Some(open) = open else {
            return Ok(None);
        };
        let asked = Self::asks(&conn, &open.session_id)?;
        if asked.iter().any(|(at, _)| wrote.is_none_or(|w| w <= *at)) {
            return Ok(None);
        }
        let Some(ask) = open.ask.filter(|a| a.state == AskState::Offered) else {
            return Ok(None);
        };
        let ask = SessionAsk {
            state: AskState::Waiting,
            at: Some(at),
            ..ask
        };
        conn.execute(
            "UPDATE assistant_items SET ask = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&ask)?],
        )?;
        Ok(Some(ask))
    }

    /// Open item `id` was refused its ask for `why`, which lasts: it is no longer offered.
    pub fn bar_ask(&self, id: i64, why: Refusal) -> anyhow::Result<()> {
        let conn = self.conn();
        let open = get_item(&conn, id)?.filter(|i| i.resolution.is_none());
        let ask = open.and_then(|i| i.ask);
        if let Some(ask) = ask.filter(|a| a.state == AskState::Offered) {
            let barred = SessionAsk::owed(ask.missing, Askable::No(Some(why)));
            conn.execute(
                "UPDATE assistant_items SET ask = ?2 WHERE id = ?1",
                params![id, serde_json::to_string(&barred)?],
            )?;
        }
        Ok(())
    }

    /// The ask session `sid` was sent at `at` did not arrive: every item that has it can be asked
    /// about again.
    pub fn take_back_ask(&self, sid: &str, at: u64) -> anyhow::Result<()> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, ask FROM assistant_items WHERE session_id = ?1 AND ask IS NOT NULL",
        )?;
        let rows = st.query_map([sid], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for (id, ask) in rows.collect::<Result<Vec<_>, _>>()? {
            let ask = serde_json::from_str::<SessionAsk>(&ask).ok();
            if let Some(ask) = ask.filter(|a| a.at == Some(at)) {
                conn.execute(
                    "UPDATE assistant_items SET ask = ?2 WHERE id = ?1",
                    params![
                        id,
                        serde_json::to_string(&SessionAsk::owed(ask.missing, Askable::Yes))?
                    ],
                )?;
            }
        }
        Ok(())
    }

    /// When session `sid` was last asked for something.
    pub fn last_asked_at(&self, sid: &str) -> anyhow::Result<Option<u64>> {
        Ok(Self::asks(&self.conn(), sid)?
            .into_iter()
            .map(|(at, _)| at)
            .max())
    }

    /// Every time session `sid` was asked for something, and for what.
    fn asks(conn: &Connection, sid: &str) -> anyhow::Result<Vec<(u64, Vec<Missing>)>> {
        let mut st = conn
            .prepare("SELECT ask FROM assistant_items WHERE session_id = ?1 AND ask IS NOT NULL")?;
        let rows = st.query_map([sid], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            let ask = serde_json::from_str::<SessionAsk>(&r?).ok();
            out.extend(ask.and_then(|a| Some((a.at?, a.missing))));
        }
        Ok(out)
    }

    /// When the assistant last sent session `sid` anything: a reply, by its handled and guessed
    /// items (made just after the send), or a message asking for something.
    pub fn last_sent_at(&self, sid: &str) -> anyhow::Result<Option<u64>> {
        let asked = self.last_asked_at(sid)?;
        let replied: Option<i64> = self.conn().query_row(
            "SELECT MAX(created_at) FROM assistant_items \
             WHERE session_id = ?1 AND kind IN ('handled', 'guessed')",
            [sid],
            |r| r.get(0),
        )?;
        Ok(asked.max(replied.map(|v| v as u64)))
    }

    /// `text` is about to go to session `sid` from here, whoever wrote it. Known by its lines'
    /// hashes, so its words are not kept.
    pub fn note_delivery(&self, sid: &str, text: &str, at: u64) -> anyhow::Result<()> {
        self.note_delivered_lines(sid, &delivered_lines(text), at)
    }

    /// [`Self::note_delivery`], by its lines ([`delivered_lines`]).
    pub fn note_delivered_lines(&self, sid: &str, lines: &[String], at: u64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for key in lines {
            tx.execute(
                "INSERT INTO assistant_delivered (session_id, at, line) VALUES (?1, ?2, ?3)",
                params![sid, at as i64, key],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Session `sid` is sent `text` at `at`, as the answer to its item with the fingerprint `item`.
    /// Its words are not kept ([`Self::note_delivery`]); none for an answer that is no message.
    pub fn note_answer(&self, sid: &str, item: &str, text: &str, at: u64) -> anyhow::Result<()> {
        let lines = match grounds::line_keys(text).join(" ") {
            // That something went is worth knowing by itself.
            none if none.is_empty() && !text.trim().is_empty() => BARE.to_owned(),
            lines => lines,
        };
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM assistant_answers WHERE session_id = ?1 AND item = ?2 AND at = ?3",
            params![sid, item, at as i64],
        )?;
        tx.execute(
            "INSERT INTO assistant_answers (session_id, item, at, lines) VALUES (?1, ?2, ?3, ?4)",
            params![sid, item, at as i64, lines],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The answer noted at `at` did not go out.
    pub fn forget_answer(&self, sid: &str, item: &str, at: u64) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM assistant_answers WHERE session_id = ?1 AND item = ?2 AND at = ?3",
            params![sid, item, at as i64],
        )?;
        Ok(())
    }

    /// Which items of session `sid` were answered from here, by fingerprint, and when.
    pub fn answers_sent(&self, sid: &str) -> anyhow::Result<Vec<(String, u64)>> {
        let conn = self.conn();
        let mut all =
            conn.prepare("SELECT item, at FROM assistant_answers WHERE session_id = ?1")?;
        let all = all.query_map([sid], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?;
        Ok(all.collect::<Result<_, _>>()?)
    }

    /// The item whose answer from here is the message of these `lines`, hashed with `salt`, that
    /// shows in session `sid` at `at`. An answer is one message, the first that shows with its words
    /// from `slack` before it was sent (by another clock): the same words later are the owner's own.
    pub fn answer_shown(
        &self,
        sid: &str,
        at: u64,
        (lines, salt): (&[String], &str),
        slack: u64,
    ) -> anyhow::Result<Option<String>> {
        let conn = self.conn();
        let mut all = conn.prepare(
            "SELECT rowid, item, lines, shown FROM assistant_answers \
             WHERE session_id = ?1 AND at <= ?2 AND lines != '' ORDER BY at DESC, rowid DESC",
        )?;
        let all = all.query_map(params![sid, at.saturating_add(slack) as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?;
        let all = all.collect::<Result<Vec<_>, _>>()?;
        if let Some((_, item, ..)) = all.iter().find(|a| a.3 == Some(at as i64)) {
            return Ok(Some(item.clone()));
        }
        let is = |sent: &str| {
            if sent == BARE || lines.is_empty() {
                return sent == BARE && lines.is_empty();
            }
            let sent: Vec<String> = sent.split(' ').map(str::to_owned).collect();
            // With pictures it says more than was typed.
            let sent = grounds::salted(&sent, salt);
            sent.iter().all(|l| lines.contains(l))
        };
        let Some((row, item, ..)) = all.iter().find(|a| a.3.is_none() && is(&a.2)) else {
            return Ok(None);
        };
        conn.execute(
            "UPDATE assistant_answers SET shown = ?2 WHERE rowid = ?1",
            params![row, at as i64],
        )?;
        Ok(Some(item.clone()))
    }

    /// Deliveries are recorded without a gap from `at` on, unless they were already.
    pub fn deliveries_from(&self, at: u64) -> anyhow::Result<()> {
        if self.note(DELIVERIES)?.is_none() {
            self.set_note(DELIVERIES, &at.to_string())?;
        }
        Ok(())
    }

    /// Deliveries went unrecorded until `at`: only what is typed well after it is known to be.
    pub fn deliveries_missed(&self, at: u64) -> anyhow::Result<()> {
        let from = at.saturating_add(DELIVERY_NEAR_MS);
        self.set_note(DELIVERIES, &from.to_string())
    }

    /// The server runs without recording deliveries.
    pub fn deliveries_off(&self) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM assistant_kv WHERE key = ?1",
            [format!("note/{DELIVERIES}")],
        )?;
        Ok(())
    }

    /// Whether the message of these `lines` that shows in session `sid` at `at` was typed there:
    /// nothing went to the session around then, none of its lines was in anything delivered (to
    /// any session: one may go on under another id), and deliveries were recorded all along.
    /// `salt`: the lines are hashed with it.
    pub fn was_typed(
        &self,
        sid: &str,
        at: u64,
        lines: &[String],
        salt: Option<&str>,
    ) -> anyhow::Result<bool> {
        let from = self.note(DELIVERIES)?.and_then(|t| t.parse::<u64>().ok());
        if lines.is_empty() || from.is_none_or(|from| at < from) {
            return Ok(false);
        }
        let near: bool = self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM assistant_delivered \
             WHERE session_id = ?1 AND at BETWEEN ?2 AND ?3)",
            params![
                sid,
                at.saturating_sub(DELIVERY_NEAR_MS) as i64,
                at.saturating_add(DELIVERY_NEAR_MS) as i64
            ],
            |r| r.get(0),
        )?;
        Ok(!near && self.none_delivered(lines, salt)?)
    }

    /// [`Self::was_typed`] by its words alone, whatever else went there around `at`: enough to say
    /// that the owner was there, not that every word is theirs.
    pub fn has_own_words(&self, at: u64, lines: &[String], salt: &str) -> anyhow::Result<bool> {
        let from = self.note(DELIVERIES)?.and_then(|t| t.parse::<u64>().ok());
        let known = !lines.is_empty() && from.is_some_and(|from| at >= from);
        Ok(known && self.none_delivered(lines, Some(salt))?)
    }

    /// Whether none of `lines` was in anything delivered, to any session.
    fn none_delivered(&self, lines: &[String], salt: Option<&str>) -> anyhow::Result<bool> {
        let conn = self.conn();
        if let Some(salt) = salt {
            let mut all = conn.prepare("SELECT DISTINCT line FROM assistant_delivered")?;
            let all = all.query_map([], |r| r.get::<_, String>(0))?;
            let all = all.collect::<Result<Vec<String>, _>>()?;
            let sent = grounds::salted(&all, salt);
            return Ok(!sent.iter().any(|s| lines.contains(s)));
        }
        let mut same =
            conn.prepare("SELECT EXISTS (SELECT 1 FROM assistant_delivered WHERE line = ?1)")?;
        for l in lines {
            if same.query_row([l], |r| r.get::<_, bool>(0))? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The replies the assistant sent session `sid` (its handled and guessed items, made just
    /// after each send), newest first, as (when the item was made, the reply). Items whose text
    /// is not stored have none to give. The messages asking for something count too.
    pub fn sent_replies(&self, sid: &str) -> anyhow::Result<Vec<(u64, String)>> {
        let asked = Self::asks(&self.conn(), sid)?;
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT created_at, reply FROM assistant_items \
             WHERE session_id = ?1 AND kind IN ('handled', 'guessed') \
               AND text_stored = 1 AND reply IS NOT NULL \
             ORDER BY created_at DESC LIMIT 200",
        )?;
        let rows = stmt.query_map([sid], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?))
        })?;
        let mut sent = rows.collect::<Result<Vec<(u64, String)>, _>>()?;
        let said = |(at, m): (u64, Vec<Missing>)| Some((at, ask::message(&m)?));
        sent.extend(asked.into_iter().filter_map(said));
        sent.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        Ok(sent)
    }

    // ---- what the owner sets, and what sessions ask them to ----

    /// Where the trackers of `profile`'s projects are.
    pub fn trackers(&self, profile: &str) -> anyhow::Result<Vec<Tracker>> {
        self.list_note(&format!("trackers/{profile}"))
    }

    /// Those of one `project`.
    pub fn trackers_of(&self, profile: &str, project: &str) -> anyhow::Result<Vec<Tracker>> {
        let mut all = self.trackers(profile)?;
        all.retain(|t| t.project.eq_ignore_ascii_case(project));
        Ok(all)
    }

    /// Set `t` for its project and prefix, or (`None`) forget what those had. Whether that changed
    /// anything.
    pub fn set_tracker(
        &self,
        profile: &str,
        (project, prefix): (&str, &str),
        t: Option<Tracker>,
    ) -> anyhow::Result<bool> {
        self.change_list(&format!("trackers/{profile}"), |all: &mut Vec<Tracker>| {
            let was = all.clone();
            all.retain(|o| {
                !(o.project.eq_ignore_ascii_case(project) && o.prefix.eq_ignore_ascii_case(prefix))
            });
            all.extend(t);
            all.sort_by(|a, b| (&a.project, &a.prefix).cmp(&(&b.project, &b.prefix)));
            *all != was
        })
    }

    /// The rules that sessions asked for in `profile`, oldest first.
    pub fn proposals(&self, profile: &str) -> anyhow::Result<Vec<Proposal>> {
        self.list_note(&format!("rules-proposed/{profile}"))
    }

    /// Keep `p` for the owner to accept. `false`: it is there already, or [`MAX_PROPOSALS`] are.
    pub fn propose(&self, profile: &str, p: Proposal) -> anyhow::Result<bool> {
        let key = format!("rules-proposed/{profile}");
        self.change_list(&key, |all: &mut Vec<Proposal>| {
            let fits = all.len() < MAX_PROPOSALS && !all.iter().any(|o| o.is(&p.rule, p.of()));
            if fits {
                all.push(p);
            }
            fits
        })
    }

    /// Drop the proposal with these words. Whether it was there.
    pub fn drop_proposal(
        &self,
        profile: &str,
        rule: &str,
        project: Option<&str>,
    ) -> anyhow::Result<bool> {
        let key = format!("rules-proposed/{profile}");
        self.change_list(&key, |all: &mut Vec<Proposal>| {
            let had = all.len();
            all.retain(|p| !p.is(rule, project));
            all.len() < had
        })
    }

    fn list_note<T: serde::de::DeserializeOwned>(&self, key: &str) -> anyhow::Result<Vec<T>> {
        Ok(match self.note(key)? {
            Some(v) => serde_json::from_str(&v)?,
            None => Vec::new(),
        })
    }

    /// Change the list kept under `key` in one step; written only where `f` says that it changed.
    fn change_list<T: Serialize + serde::de::DeserializeOwned>(
        &self,
        key: &str,
        f: impl FnOnce(&mut Vec<T>) -> bool,
    ) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let key = format!("note/{key}");
        let was: Option<String> = tx
            .query_row(
                "SELECT value FROM assistant_kv WHERE key = ?1",
                [&key],
                |r| r.get(0),
            )
            .optional()?;
        let mut all: Vec<T> = match was {
            Some(v) => serde_json::from_str(&v)?,
            None => Vec::new(),
        };
        let changed = f(&mut all);
        if changed {
            tx.execute(
                "INSERT OR REPLACE INTO assistant_kv (key, value) VALUES (?1, ?2)",
                params![key, serde_json::to_string(&all)?],
            )?;
            tx.commit()?;
        }
        Ok(changed)
    }

    pub fn set_note(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO assistant_kv (key, value) VALUES (?1, ?2)",
            params![format!("note/{key}"), value],
        )?;
        Ok(())
    }

    // ---- fingerprints ----

    /// Whether the stall with this fingerprint was already looked at.
    pub fn seen(&self, fp: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM assistant_seen WHERE fingerprint = ?1",
                [fp],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// When `fp` was marked.
    pub fn seen_at(&self, fp: &str) -> anyhow::Result<Option<u64>> {
        let at = self.conn().query_row(
            "SELECT at FROM assistant_seen WHERE fingerprint = ?1",
            [fp],
            |r| r.get::<_, i64>(0),
        );
        Ok(at.optional()?.and_then(|at| u64::try_from(at).ok()))
    }

    pub fn mark_seen(&self, fp: &str, at: u64) -> anyhow::Result<()> {
        Self::see(&self.conn(), fp, at)
    }

    fn see(conn: &Connection, fp: &str, at: u64) -> anyhow::Result<()> {
        conn.execute(
            "INSERT OR REPLACE INTO assistant_seen (fingerprint, at) VALUES (?1, ?2)",
            params![fp, at as i64],
        )?;
        Ok(())
    }

    pub fn forget_seen(&self, fp: &str) -> anyhow::Result<()> {
        self.conn()
            .execute("DELETE FROM assistant_seen WHERE fingerprint = ?1", [fp])?;
        Ok(())
    }

    // ---- figures, prune ----

    /// The track record of `project` under `profile` for items judged at or after `since_ms`.
    /// A sent reply counts as kept only once the owner confirmed it; until then it is unreviewed.
    pub fn figures(&self, profile: &str, project: &str, since_ms: u64) -> anyhow::Result<Figures> {
        let n = |v: i64| u32::try_from(v).unwrap_or(u32::MAX);
        let sql = format!(
            "SELECT
                 COALESCE(SUM(kind = 'would_reply' AND outcome = 'matched'), 0),
                 COALESCE(SUM(kind = 'would_reply' AND outcome = 'differed'), 0),
                 COALESCE(SUM(kind = 'would_reply' AND outcome = 'differed'
                     AND safe_would_send = 1 AND owner_always_ask = 1), 0),
                 COALESCE(SUM(kind IN ('handled', 'guessed')), 0),
                 COALESCE(SUM(kind IN ('handled', 'guessed') AND outcome = 'kept'), 0),
                 COALESCE(SUM(outcome = 'undone'), 0),
                 COALESCE(SUM(outcome = 'wrong'), 0),
                 COALESCE(SUM(kind IN ('handled', 'guessed') AND outcome IS NULL), 0),
                 COALESCE(SUM(kind = 'would_reply' AND safe_would_send = 1
                     AND outcome = 'matched' AND owner_always_ask = 0), 0),
                 COALESCE(SUM(kind = 'would_reply' AND safe_would_send = 1
                     AND outcome = 'differed'), 0),
                 COALESCE(SUM(kind = 'would_reply' AND safe_would_send = 1
                     AND owner_always_ask = 1), 0)
             FROM assistant_items WHERE profile = ?1 AND project = ?2 AND {JUDGED} >= ?3"
        );
        Ok(self
            .conn()
            .query_row(&sql, params![profile, project, since_ms as i64], |r| {
                Ok(Figures {
                    shadow_matched: n(r.get(0)?),
                    shadow_differed: n(r.get(1)?),
                    differed_always_ask: n(r.get(2)?),
                    sent: n(r.get(3)?),
                    kept: n(r.get(4)?),
                    undone: n(r.get(5)?),
                    wrong: n(r.get(6)?),
                    unreviewed: n(r.get(7)?),
                    safe_matched: n(r.get(8)?),
                    safe_differed: n(r.get(9)?),
                    safe_always_ask: n(r.get(10)?),
                })
            })?)
    }

    /// Drop items judged and activity made before `before_ms`, the fingerprints marked before it, and
    /// the lines of `decisions.md` older than it. Settings stay. Returns how many items and
    /// activity entries went.
    pub fn prune(&self, before_ms: u64) -> anyhow::Result<usize> {
        let conn = self.conn();
        let before = before_ms as i64;
        let items = conn.execute(
            &format!("DELETE FROM assistant_items WHERE {JUDGED} < ?1"),
            [before],
        )?;
        let activity = conn.execute("DELETE FROM assistant_activity WHERE at < ?1", [before])?;
        conn.execute("DELETE FROM assistant_seen WHERE at < ?1", [before])?;
        // A message older than the deliveries kept is no longer known to be typed.
        conn.execute("DELETE FROM assistant_delivered WHERE at < ?1", [before])?;
        conn.execute("DELETE FROM assistant_answers WHERE at < ?1", [before])?;
        conn.execute(
            "UPDATE assistant_kv SET value = ?2 WHERE key = ?1 AND CAST(value AS INTEGER) < ?3",
            params![format!("note/{DELIVERIES}"), before_ms.to_string(), before],
        )?;
        conn.execute(
            "DELETE FROM assistant_project_summaries WHERE at < ?1",
            [before],
        )?;
        conn.execute(
            "DELETE FROM assistant_summary_tries WHERE not_before < ?1",
            [before],
        )?;
        if let Err(e) = self.prune_decisions(before_ms) {
            tracing::warn!(error = %e, "assistant decision log prune failed");
        }
        Ok(items + activity)
    }

    fn prune_decisions(&self, before_ms: u64) -> anyhow::Result<()> {
        let path = self.decisions_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let mut kept = String::new();
        for line in text.lines() {
            let old = line
                .split(' ')
                .next()
                .and_then(|t| t.parse::<u64>().ok())
                .is_some_and(|at| at < before_ms);
            if !old {
                kept.push_str(line);
                kept.push('\n');
            }
        }
        if kept != text {
            crate::fsutil::atomic_write(&path, kept.as_bytes(), 0o600)?;
        }
        Ok(())
    }
}

/// Add `col` to `table` unless it is there already.
fn add_column(conn: &Connection, table: &str, col: &str, decl: &str) -> anyhow::Result<()> {
    let mut st = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = st.query_map([], |r| r.get::<_, String>(1))?;
    for name in names {
        if name? == col {
            return Ok(());
        }
    }
    conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"))?;
    Ok(())
}

fn scope_cols(scope: &Scope) -> (&'static str, &str, &str) {
    match scope {
        Scope::Project { profile, project } => ("project", profile, project),
        Scope::Session(id) => ("session", "", id),
    }
}

fn setting_from_row(r: &Row<'_>) -> rusqlite::Result<Setting> {
    Ok(Setting {
        level: col_opt(r, 0)?,
        care: col_opt(r, 1)?,
        set_at: r.get::<_, i64>(2)? as u64,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fleet::server::auth::FleetAuth;

    fn store() -> (AssistantStore, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        let s =
            AssistantStore::open(&d.path().join("fleet.db"), &d.path().join("assistant")).unwrap();
        (s, d)
    }

    pub(crate) fn held(session: &str, fp: &str) -> Item {
        Item {
            id: 0,
            profile: "default".into(),
            text_stored: true,
            session_id: session.into(),
            machine: "laptop".into(),
            project: "o/shop-app".into(),
            name: "shop work".into(),
            level: Level::Shadow,
            care: Care::Normal,
            kind: ItemKind::Held,
            stall: StallKind::Question,
            question: Some("Use postgres or sqlite?".into()),
            steps: vec!["step one".into()],
            suggested_answers: vec!["postgres".into(), "sqlite".into()],
            reply: None,
            reason: "needs a product call".into(),
            precedent: Some("chose sqlite last time".into()),
            confidence: Some(Confidence::Medium),
            always_ask: false,
            decision_key: Some("db-choice".into()),
            fingerprint: fp.into(),
            created_at: 1,
            resolved_at: None,
            resolution: None,
            owner_text: None,
            outcome: None,
            safe_would_send: None,
            owner_always_ask: None,
            to_check: false,
            wrong_note: None,
            brief: None,
            judged_at: None,
            ask: None,
            looks: vec![],
            question_at: None,
            in_text: false,
            unread: None,
            place: None,
            asked: None,
            queued: false,
            answers: Vec::new(),
            hook: false,
            since: None,
            answered: None,
            later: None,
            looked_at: None,
            job_seen_at: None,
        }
    }

    fn entry(at: u64, session: Option<&str>) -> ActivityEntry {
        ActivityEntry {
            at,
            profile: "default".into(),
            session_id: session.map(Into::into),
            project: Some("o/shop-app".into()),
            kind: "peek".into(),
            text: format!("note {at}"),
            item_id: None,
            by_owner: false,
            text_stored: true,
        }
    }

    fn decisions(d: &tempfile::TempDir) -> String {
        std::fs::read_to_string(d.path().join("assistant/decisions.md")).unwrap()
    }

    /// What the owner said of an item whose text is not kept has only its time in the store.
    #[test]
    fn later_and_answered_keep_no_words_of_a_profile_that_stores_none() {
        for keep in [true, false] {
            let (s, _d) = store();
            let said = SaidAt {
                at: 70,
                text: "after the holidays".into(),
            };
            let mut i = held("s1", "fp");
            i.text_stored = keep;
            let id = s.insert_item(&i).unwrap();
            s.resolve(id, Resolution::ResolvedWithoutYou, 60).unwrap();
            assert!(s.set_later(id, Some(&said)).unwrap());
            assert!(s.set_answered(id, &said).unwrap());
            let i = s.item(id).unwrap().unwrap();
            let want = if keep { said.text.as_str() } else { "" };
            for got in [i.later.unwrap(), i.answered.unwrap()] {
                assert_eq!((got.at, got.text.as_str()), (70, want));
            }
        }
    }

    #[test]
    fn notes_round_trip_in_their_own_namespace() {
        let (s, _d) = store();
        assert_eq!(s.note("suggest/default/o/a").unwrap(), None);
        s.set_note("suggest/default/o/a", "one").unwrap();
        s.set_note("suggest/default/o/a", "two").unwrap();
        assert_eq!(
            s.note("suggest/default/o/a").unwrap().as_deref(),
            Some("two")
        );
        // Its own namespace: a key named like the pause flag leaves the pause alone.
        s.set_note("paused", "1").unwrap();
        assert!(!s.paused().unwrap());
        s.set_note("runs/default", "1 2").unwrap();
        s.set_note("runs/claude-work", "1 3").unwrap();
        s.set_note("runsx", "no").unwrap();
        let mut runs = s.notes_under("runs/").unwrap();
        runs.sort();
        assert_eq!(
            runs,
            [
                ("claude-work".to_string(), "1 3".to_string()),
                ("default".to_string(), "1 2".to_string())
            ]
        );
    }

    #[test]
    fn last_sent_at_is_the_newest_reply_sent() {
        let (s, _d) = store();
        assert_eq!(s.last_sent_at("s1").unwrap(), None);
        for (fp, kind, at) in [
            ("a", ItemKind::Handled, 10),
            ("b", ItemKind::Guessed, 30),
            ("c", ItemKind::Held, 50),
            ("d", ItemKind::WouldReply, 60),
        ] {
            s.insert_item(&Item {
                kind,
                created_at: at,
                ..held("s1", fp)
            })
            .unwrap();
        }
        assert_eq!(s.last_sent_at("s1").unwrap(), Some(30));
        assert_eq!(s.last_sent_at("s2").unwrap(), None);
    }

    #[test]
    fn sent_replies_are_the_handled_and_guessed_replies_kept() {
        let (s, _d) = store();
        for (fp, kind, at, reply, stored) in [
            ("a", ItemKind::Handled, 10, Some("yes"), true),
            ("b", ItemKind::Guessed, 30, Some("UTC"), true),
            ("c", ItemKind::WouldReply, 40, Some("no"), true),
            ("d", ItemKind::Handled, 50, Some("hidden"), false),
            ("e", ItemKind::Handled, 60, None, true),
        ] {
            s.insert_item(&Item {
                kind,
                created_at: at,
                reply: reply.map(String::from),
                text_stored: stored,
                ..held("s1", fp)
            })
            .unwrap();
        }
        assert_eq!(
            s.sent_replies("s1").unwrap(),
            vec![(30, "UTC".to_owned()), (10, "yes".to_owned())]
        );
        assert!(s.sent_replies("s2").unwrap().is_empty());
    }

    #[test]
    fn an_ask_is_kept_for_every_profile_begun_once_and_known_as_sent() {
        let (s, _d) = store();
        let ask = |state, at| SessionAsk {
            missing: vec![Missing::Picture],
            state,
            at,
            why: None,
        };
        let insert = |fp: &str, stored, a: Option<SessionAsk>| {
            s.insert_item(&Item {
                ask: a,
                text_stored: stored,
                ..held("s1", fp)
            })
            .unwrap()
        };
        assert_eq!(s.last_asked_at("s1").unwrap(), None);
        // Fixed words: kept where the session's own text is not.
        let id = insert("a", false, Some(ask(AskState::Offered, None)));
        let read = |id| s.item(id).unwrap().unwrap().ask;
        assert_eq!(read(id), Some(ask(AskState::Offered, None)));
        assert_eq!(s.last_asked_at("s1").unwrap(), None, "nothing was sent");
        assert_eq!(s.last_sent_at("s1").unwrap(), None);
        // One sender only.
        let begun = ask(AskState::Waiting, Some(70));
        assert_eq!(s.begin_ask(id, 70, None).unwrap(), Some(begun.clone()));
        assert_eq!(s.begin_ask(id, 80, Some(75)).unwrap(), None);
        assert_eq!(read(id), Some(begun.clone()));
        // The message is the assistant's, not the owner's.
        assert_eq!(s.last_asked_at("s1").unwrap(), Some(70));
        assert_eq!(s.last_sent_at("s1").unwrap(), Some(70));
        let text = ask::message(&[Missing::Picture]).unwrap();
        assert_eq!(s.sent_replies("s1").unwrap(), [(70, text)]);
        assert_eq!(s.last_asked_at("s2").unwrap(), None);
        // Neither one that may not be asked nor a closed one.
        let barred = insert("b", true, Some(ask(AskState::Barred, None)));
        let none = insert("c", true, None);
        let closed = insert("d", true, Some(ask(AskState::Offered, None)));
        s.resolve(closed, Resolution::Dismissed, 90).unwrap();
        for id in [barred, none, closed, 999] {
            assert_eq!(s.begin_ask(id, 99, Some(98)).unwrap(), None);
        }
        s.set_ask(closed, &begun).unwrap();
        assert_eq!(read(closed), Some(ask(AskState::Offered, None)));
        // Another item of the session: not before the owner has written there.
        let next = insert("e", true, Some(ask(AskState::Offered, None)));
        for wrote in [None, Some(69), Some(70)] {
            assert_eq!(s.begin_ask(next, 99, wrote).unwrap(), None, "{wrote:?}");
        }
        assert!(s.begin_ask(next, 99, Some(71)).unwrap().is_some());
        // One that did not arrive is taken back, and only that one.
        s.take_back_ask("s1", 99).unwrap();
        assert_eq!(read(next), Some(ask(AskState::Offered, None)));
        assert_eq!(read(id), Some(begun.clone()));
        // One that was refused for good is no longer offered; one that was sent stays as it is.
        s.bar_ask(next, Refusal::Dialog).unwrap();
        s.bar_ask(id, Refusal::Asked).unwrap();
        let dialog = Askable::No(Some(Refusal::Dialog));
        assert_eq!(
            read(next),
            Some(SessionAsk::owed(vec![Missing::Picture], dialog))
        );
        assert_eq!(read(id), Some(begun));
        s.resolve(next, Resolution::Dismissed, 100).unwrap();
        s.bar_ask(next, Refusal::Asked).unwrap();
        assert_eq!(read(next).unwrap().why, Some(Refusal::Dialog));
    }

    #[test]
    fn an_ask_of_another_version_is_still_read() {
        let old: SessionAsk =
            serde_json::from_str(r#"{"missing": ["picture"], "state": "barred"}"#).unwrap();
        assert_eq!(old.why, None);
        let new = r#"{"missing": ["picture"], "state": "barred", "why": "later"}"#;
        assert_eq!(serde_json::from_str::<SessionAsk>(new).unwrap(), old);
    }

    #[test]
    fn an_item_takes_over_what_its_question_was_asked() {
        let (s, _d) = store();
        let ask = |state, at| SessionAsk {
            missing: vec![Missing::Picture],
            state,
            at,
            why: None,
        };
        let made = Some(ask(AskState::Waiting, Some(70)));
        let offered = Some(ask(AskState::Offered, None));
        let barred = Some(SessionAsk {
            why: Some(Refusal::Dialog),
            ..ask(AskState::Barred, None)
        });
        let (yes, no) = (Askable::Yes, Askable::No(Some(Refusal::Dialog)));
        let hold = ItemKind::WouldHold;
        let cases = [
            // Whatever the new kind, unless the owner has written since.
            (&made, "fp", hold, None, yes, &made),
            (&made, "fp", ItemKind::WouldReply, Some(70), yes, &made),
            (&made, "fp", ItemKind::Handled, None, no, &made),
            (&made, "fp", hold, Some(71), yes, &offered),
            (&made, "other", hold, None, yes, &None),
            // Never asked: it is still missing, where the item waits on the owner.
            (&offered, "fp", hold, None, yes, &offered),
            (&offered, "fp", hold, None, no, &barred),
            (&offered, "fp", ItemKind::Handled, None, yes, &None),
            (&offered, "other", hold, None, yes, &None),
        ];
        for (old, fp, kind, wrote, askable, want) in cases {
            let id = |i: &Item| s.insert_item(i).unwrap();
            let old = id(&Item {
                ask: old.clone(),
                ..held("s1", "fp")
            });
            s.resolve(old, Resolution::ResolvedWithoutYou, 80).unwrap();
            let mut new = Item {
                kind,
                ..held("s1", fp)
            };
            let new = s.insert_in_place_of(&mut new, &[old], wrote, askable);
            let is = s.item(new.unwrap()).unwrap().unwrap();
            assert_eq!(&is.ask, want, "{fp} {kind:?} {wrote:?} {askable:?}");
        }
    }

    #[test]
    fn a_new_brief_keeps_an_ask_that_was_made_and_what_was_missing() {
        let (s, _d) = store();
        let ask = |missing, state, at| SessionAsk {
            missing: vec![missing],
            state,
            at,
            why: None,
        };
        let made = ask(Missing::Picture, AskState::Waiting, Some(70));
        let offered = ask(Missing::Picture, AskState::Offered, None);
        let own = ask(Missing::Why, AskState::Offered, None);
        let none: Option<SessionAsk> = None;
        for (old, new, want) in [
            (Some(&made), Some(&own), Some(&made)),
            (Some(&made), None, Some(&made)),
            (Some(&offered), Some(&own), Some(&own)),
            (Some(&offered), None, Some(&offered)),
            (None, Some(&own), Some(&own)),
            (none.as_ref(), None, None),
        ] {
            let item = Item {
                ask: old.cloned(),
                ..held("s1", "fp")
            };
            let id = s.insert_item(&item).unwrap();
            let held = ("why", Confidence::Low);
            assert!(s.set_brief(id, &ItemBrief::default(), new, held).unwrap());
            let is = s.item(id).unwrap().unwrap();
            assert_eq!(is.ask.as_ref(), want, "{old:?} {new:?}");
            assert_eq!(
                (is.kind, is.reason),
                (item.kind, item.reason),
                "held before"
            );
            s.resolve(id, Resolution::Dismissed, 90).unwrap();
            assert!(!s.set_brief(id, &ItemBrief::default(), new, held).unwrap());
        }
    }

    /// Known by its words, whenever it shows: once, and not from long before it was sent.
    #[test]
    fn a_message_from_here_is_the_answer_to_its_item_once() {
        let (s, _d) = store();
        let shown = |at: u64, text: &str| {
            let lines = grounds::salted(&grounds::line_keys(text), "x");
            s.answer_shown("s1", at, (&lines, "x"), 10).unwrap()
        };
        s.note_answer("s1", "a", "Yes.", 100).unwrap();
        s.note_answer("s1", "b", "", 200).unwrap();
        assert_eq!(shown(80, "yes"), None);
        assert_eq!(shown(150, "no"), None);
        for _ in 0..2 {
            assert_eq!(shown(9000, "yes\n[Image #1]").as_deref(), Some("a"));
        }
        assert_eq!(shown(9001, "yes"), None, "typed there");
        s.note_answer("s1", "c", "Yes.", 9100).unwrap();
        s.forget_answer("s1", "c", 9100).unwrap();
        assert_eq!(shown(9200, "yes"), None, "never went");
        // One without a letter has no line to know it by, only that something went.
        assert_eq!(shown(9300, "\u{1F44D}"), None);
        s.note_answer("s1", "d", "\u{1F44D}", 9300).unwrap();
        assert_eq!(shown(9301, "no"), None);
        assert_eq!(shown(9301, "\u{1F44D}").as_deref(), Some("d"));
        assert_eq!(shown(9302, "\u{1F44D}"), None);
        s.forget_answer("s1", "d", 9300).unwrap();
        let sent = [("a".to_string(), 100), ("b".to_string(), 200)];
        assert_eq!(s.answers_sent("s1").unwrap(), sent);
        s.prune(150).unwrap();
        assert_eq!(s.answers_sent("s1").unwrap(), sent[1..]);
    }

    #[test]
    fn only_a_message_nothing_here_delivered_was_typed() {
        const MIN: u64 = 60_000;
        let (s, d) = store();
        let key = grounds::line_keys;
        let typed = |s: &AssistantStore, sid: &str, at, text: &str| {
            let known = s.was_typed(sid, at, &key(text), None).unwrap();
            // The same under a salt of its own.
            let salted = grounds::salted(&key(text), "x");
            assert_eq!(s.was_typed(sid, at, &salted, Some("x")).unwrap(), known);
            known
        };
        let at = 100 * MIN;
        assert!(!typed(&s, "s1", at, "Use region B."), "not known yet");
        s.deliveries_from(50 * MIN).unwrap();
        s.deliveries_from(99 * MIN).unwrap();
        assert!(typed(&s, "s1", at, "Use region B."));
        assert!(!typed(&s, "s1", 49 * MIN, "Use region B."), "before that");
        assert!(
            !s.was_typed("s1", at, &[], None).unwrap(),
            "no lines to look for"
        );
        s.note_delivery("s1", "Use region B.\n\nAnd rest", at)
            .unwrap();
        s.note_delivery("s3", "\u{1F44D}", at).unwrap();
        for s in [
            s,
            AssistantStore::open(&d.path().join("fleet.db"), d.path()).unwrap(),
        ] {
            // Its words, whenever they show and wherever the session went on; or with more.
            for (sid, text) in [
                ("s1", "use region B"),
                ("s2", "Use region B."),
                ("s1", "And rest"),
                ("s1", "Go on.\nUse region B.\n[Image: x.png]"),
            ] {
                assert!(!typed(&s, sid, 900 * MIN, text), "{sid} {text}");
            }
            // Other words, but close to it.
            for near in [at - 9 * MIN, at, at + 9 * MIN] {
                assert!(!typed(&s, "s1", near, "Use region C."));
                assert!(!typed(&s, "s3", near, "Use region C."));
                assert!(typed(&s, "s2", near, "Use region C."));
            }
            assert!(typed(&s, "s1", at + 11 * MIN, "Use region C."));
        }
        // What is pruned is no longer known, nor is a time it ran without recording.
        let s = AssistantStore::open(&d.path().join("fleet.db"), d.path()).unwrap();
        s.prune(200 * MIN).unwrap();
        assert!(!typed(&s, "s1", 199 * MIN, "Use region B."));
        assert!(typed(&s, "s1", 201 * MIN, "Use region B."));
        s.deliveries_off().unwrap();
        assert!(!typed(&s, "s1", 300 * MIN, "Use region B."));
        s.deliveries_from(301 * MIN).unwrap();
        assert!(!typed(&s, "s1", 300 * MIN, "Use region B."));
        let kept = std::fs::read(d.path().join("fleet.db")).unwrap();
        assert!(!String::from_utf8_lossy(&kept).contains("region"));
    }

    /// The last step of a change, keeping its entry, can fail after the file was written.
    #[test]
    fn a_change_whose_entry_is_not_kept_is_taken_back() {
        use crate::fleet::server::assistant::rules::Rules;
        let (s, d) = store();
        let rules = Rules::load_or_seed(d.path(), "default", true).unwrap();
        let path = rules.path().to_path_buf();
        let before = std::fs::read_to_string(&path).unwrap();
        let change = rules.add("Paint it blue.", None, false).unwrap();
        // Checked only when the transaction ends.
        s.conn()
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE known (kind TEXT PRIMARY KEY);
                 CREATE TABLE logs (kind TEXT REFERENCES known (kind)
                     DEFERRABLE INITIALLY DEFERRED);
                 CREATE TRIGGER t AFTER INSERT ON assistant_activity
                     BEGIN INSERT INTO logs VALUES (new.kind); END;",
            )
            .unwrap();
        let rules = std::cell::RefCell::new(rules);
        let mut written = String::new();
        let done = s.log_with(
            &entry(1, None),
            || {
                rules.borrow_mut().apply(&change)?;
                written = std::fs::read_to_string(&path)?;
                Ok(change)
            },
            |c| rules.borrow_mut().apply(&c.back()),
        );
        assert!(done.is_err());
        assert!(written.contains("Paint it blue."));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert!(s.activity(10, None, None).unwrap().is_empty());
    }

    #[test]
    fn what_is_logged_is_done_and_what_is_done_is_logged() {
        let (s, _d) = store();
        let count = || s.activity(10, None, None).unwrap().len();
        s.log_with(&entry(1, None), || Ok(()), |()| Ok(())).unwrap();
        assert_eq!(count(), 1);
        let failed = s.log_with(&entry(2, None), || anyhow::bail!("no"), |()| Ok(()));
        assert!(failed.is_err());
        assert_eq!(count(), 1);
        s.conn()
            .execute("DROP TABLE assistant_activity", [])
            .unwrap();
        let mut done = false;
        let failed = s.log_with(
            &entry(3, None),
            || {
                done = true;
                Ok(())
            },
            |()| Ok(()),
        );
        assert!(failed.is_err() && !done);
    }

    #[test]
    fn new_columns_are_added_to_an_older_database() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        {
            // The items table as the first release made it.
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE assistant_items (
                     id INTEGER PRIMARY KEY AUTOINCREMENT, profile TEXT NOT NULL,
                     text_stored INTEGER NOT NULL, session_id TEXT NOT NULL,
                     machine TEXT NOT NULL, project TEXT NOT NULL, name TEXT,
                     level TEXT NOT NULL, care TEXT NOT NULL, kind TEXT NOT NULL,
                     stall TEXT NOT NULL, question TEXT, steps TEXT, suggested_answers TEXT,
                     reply TEXT, reason TEXT, precedent TEXT, confidence TEXT,
                     always_ask INTEGER NOT NULL, decision_key TEXT, fingerprint TEXT NOT NULL,
                     created_at INTEGER NOT NULL, resolved_at INTEGER, resolution TEXT,
                     owner_text TEXT, outcome TEXT);
                 INSERT INTO assistant_items (profile, text_stored, session_id, machine,
                     project, level, care, kind, stall, always_ask, fingerprint, created_at)
                 VALUES ('default', 1, 's1', 'laptop', 'o/a', 'shadow', 'normal',
                     'would_reply', 'question', 0, 'fp', 1);",
            )
            .unwrap();
        }
        let s = AssistantStore::open(&db, &d.path().join("assistant")).unwrap();
        let old = s.open_items().unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(
            (old[0].safe_would_send, old[0].owner_always_ask),
            (None, None)
        );
        // Opening again leaves the columns as they are.
        drop(s);
        let s = AssistantStore::open(&db, &d.path().join("assistant")).unwrap();
        let id = s
            .insert_item(&Item {
                safe_would_send: Some(true),
                ..held("s2", "fp2")
            })
            .unwrap();
        assert_eq!(s.item(id).unwrap().unwrap().safe_would_send, Some(true));
        // An older row was judged when it was filed.
        assert_eq!((old[0].judged_at, old[0].judged()), (None, 1));
        s.set_outcome(old[0].id, Outcome::Matched).unwrap();
        for (since, matched) in [(1, 1), (2, 0)] {
            let f = s.figures("default", "o/a", since).unwrap();
            assert_eq!(f.shadow_matched, matched);
        }
    }

    #[test]
    fn held_items_are_open_until_resolved() {
        let (s, _d) = store();
        let id = s.insert_item(&held("s1", "fp1")).unwrap();
        assert_eq!(s.open_items().unwrap().len(), 1);
        s.resolve(id, Resolution::Answered, 2).unwrap();
        assert!(s.open_items().unwrap().is_empty());
        let item = s.item(id).unwrap().unwrap();
        assert_eq!(item.resolution, Some(Resolution::Answered));
        assert_eq!(item.resolved_at, Some(2));
        assert_eq!(item.id, id);
        assert!(s.item(id + 100).unwrap().is_none());
    }

    #[test]
    fn items_round_trip_every_field() {
        let (s, _d) = store();
        let want = Item {
            reply: Some("go with postgres".into()),
            confidence: Some(Confidence::High),
            always_ask: true,
            kind: ItemKind::WouldReply,
            outcome: Some(Outcome::Differed),
            ..held("s1", "fp1")
        };
        let id = s.insert_item(&want).unwrap();
        s.set_owner_text(id, "sqlite please").unwrap();
        let got = s.item(id).unwrap().unwrap();
        assert_eq!(
            got,
            Item {
                id,
                owner_text: Some("sqlite please".into()),
                ..want
            }
        );
    }

    #[test]
    fn every_kind_is_open_until_resolved() {
        let (s, _d) = store();
        let kinds = [
            ItemKind::Held,
            ItemKind::WouldHold,
            ItemKind::WouldReply,
            ItemKind::Guessed,
        ];
        let ids: Vec<i64> = kinds
            .iter()
            .enumerate()
            .map(|(n, kind)| {
                s.insert_item(&Item {
                    kind: *kind,
                    session_id: if n % 2 == 0 { "s1".into() } else { "s2".into() },
                    ..held("s", &format!("fp{n}"))
                })
                .unwrap()
            })
            .collect();
        let open_ids = || -> Vec<i64> { s.open_items().unwrap().iter().map(|i| i.id).collect() };
        assert_eq!(open_ids().len(), 4);
        let for_s1: Vec<i64> = s
            .open_items_for_session("s1")
            .unwrap()
            .iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(for_s1, vec![ids[2], ids[0]]);
        assert!(s.open_items_for_session("nobody").unwrap().is_empty());
        for id in &ids {
            s.resolve(*id, Resolution::ResolvedWithoutYou, 5).unwrap();
        }
        assert!(open_ids().is_empty());
        assert!(s.open_items_for_session("s1").unwrap().is_empty());
    }

    /// Nobody sees an item that is answered and doesn't say yet that the answer waits, nor does a
    /// stop in between leave one.
    #[test]
    fn an_answer_is_stored_as_a_whole_or_not_at_all() {
        let (s, d) = store();
        let id = s.insert_item(&held("s1", "fp")).unwrap();
        let answered = || s.answered((id, "fp"), "use B", true, 5, &entry(5, Some("s1")));
        let broken = "CREATE TRIGGER broken BEFORE UPDATE OF queued ON assistant_items \
                      BEGIN SELECT RAISE(ABORT, 'broken'); END";
        s.conn().execute_batch(broken).unwrap();
        answered().unwrap_err();
        let item = s.item(id).unwrap().unwrap();
        assert_eq!((item.resolution, item.owner_text), (None, None));
        assert!(!decisions(&d).contains("resolution=answered"));
        s.conn().execute_batch("DROP TRIGGER broken").unwrap();
        assert!(answered().unwrap());
        let item = s.item(id).unwrap().unwrap();
        assert_eq!(item.resolution, Some(Resolution::Answered));
        assert_eq!(item.owner_text.as_deref(), Some("use B"));
        assert!(item.queued);
        assert!(!answered().unwrap(), "once");
        assert_eq!(decisions(&d).matches("resolution=answered").count(), 1);
        // The sweep saw the session move on with the answer, and closed it first.
        let id = s.insert_item(&held("s2", "fp2")).unwrap();
        s.resolve(id, Resolution::ResolvedWithoutYou, 6).unwrap();
        let e = entry(7, Some("s2"));
        assert!(s.answered((id, "fp2"), "use B", false, 7, &e).unwrap());
        let item = s.item(id).unwrap().unwrap();
        assert_eq!(item.resolution, Some(Resolution::Answered));
        assert!(!item.queued);
    }

    /// The session has the answer by then: another part of the server that writes is waited for.
    #[test]
    fn an_answer_waits_for_another_writer() {
        let (s, d) = store();
        let id = s.insert_item(&held("s1", "fp")).unwrap();
        let other = Connection::open(d.path().join("fleet.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let writes = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            other.execute_batch("COMMIT").unwrap();
        });
        let e = entry(5, Some("s1"));
        assert!(s.answered((id, "fp"), "use B", true, 5, &e).unwrap());
        writes.join().unwrap();
    }

    #[test]
    fn resolve_open_never_overwrites_an_earlier_resolution() {
        let (s, d) = store();
        let id = s.insert_item(&held("s1", "a")).unwrap();
        s.resolve(id, Resolution::Answered, 2).unwrap();
        assert!(!s
            .resolve_open(id, Resolution::ResolvedWithoutYou, 3)
            .unwrap());
        let item = s.item(id).unwrap().unwrap();
        assert_eq!(item.resolution, Some(Resolution::Answered));
        assert_eq!(item.resolved_at, Some(2));
        // On an open item it resolves, once.
        let open = s.insert_item(&held("s1", "b")).unwrap();
        assert!(s
            .resolve_open(open, Resolution::ResolvedWithoutYou, 4)
            .unwrap());
        assert!(!s.resolve_open(open, Resolution::Dismissed, 5).unwrap());
        assert_eq!(
            s.item(open).unwrap().unwrap().resolution,
            Some(Resolution::ResolvedWithoutYou)
        );
        assert!(!s
            .resolve_open(open + 100, Resolution::Dismissed, 6)
            .unwrap());
        // Only the two real resolutions are in the decision log.
        assert_eq!(
            decisions(&d)
                .lines()
                .filter(|l| l.contains(" resolve "))
                .count(),
            2
        );
    }

    #[test]
    fn resolving_undone_records_the_undone_outcome() {
        let (s, _d) = store();
        let sent = |fp: &str| Item {
            kind: ItemKind::Handled,
            created_at: 1000,
            ..held("s1", fp)
        };
        let undone = s.insert_item(&sent("u")).unwrap();
        let kept = s.insert_item(&sent("k")).unwrap();
        s.resolve(undone, Resolution::Undone, 2000).unwrap();
        assert_eq!(
            s.item(undone).unwrap().unwrap().outcome,
            Some(Outcome::Undone)
        );
        // Other resolutions leave the outcome alone.
        s.resolve(kept, Resolution::Dismissed, 2000).unwrap();
        assert_eq!(s.item(kept).unwrap().unwrap().outcome, None);
        let f = s.figures("default", "o/shop-app", 0).unwrap();
        // Left alone is not kept: it is unreviewed until the owner confirms it.
        assert_eq!((f.sent, f.undone, f.kept, f.unreviewed), (2, 1, 0, 1));
        // Through resolve_open too.
        let again = s.insert_item(&sent("u2")).unwrap();
        assert!(s.resolve_open(again, Resolution::Undone, 2000).unwrap());
        assert_eq!(
            s.item(again).unwrap().unwrap().outcome,
            Some(Outcome::Undone)
        );
    }

    #[test]
    fn resolved_without_you_counts_by_kind() {
        let (s, _d) = store();
        // A sent item resolved without the owner is still sent, and unreviewed however old.
        let sent = s
            .insert_item(&Item {
                kind: ItemKind::Handled,
                created_at: 1000,
                ..held("s1", "sent")
            })
            .unwrap();
        s.resolve(sent, Resolution::ResolvedWithoutYou, 2000)
            .unwrap();
        let f = s.figures("default", "o/shop-app", 0).unwrap();
        assert_eq!(
            f,
            Figures {
                sent: 1,
                unreviewed: 1,
                ..Figures::default()
            }
        );
        // A non-sent item resolved without the owner adds nothing to any figure.
        for (n, kind) in [ItemKind::WouldHold, ItemKind::Held]
            .into_iter()
            .enumerate()
        {
            let id = s
                .insert_item(&Item {
                    kind,
                    created_at: 1000,
                    ..held("s2", &format!("other{n}"))
                })
                .unwrap();
            s.resolve(id, Resolution::ResolvedWithoutYou, 2000).unwrap();
        }
        assert_eq!(s.figures("default", "o/shop-app", 0).unwrap(), f);
    }

    #[test]
    fn handled_items_list_by_time() {
        let (s, _d) = store();
        s.insert_item(&Item {
            kind: ItemKind::Handled,
            created_at: 10,
            ..held("s1", "a")
        })
        .unwrap();
        s.insert_item(&Item {
            kind: ItemKind::Handled,
            created_at: 30,
            ..held("s2", "b")
        })
        .unwrap();
        s.insert_item(&Item {
            kind: ItemKind::Held,
            created_at: 40,
            ..held("s3", "c")
        })
        .unwrap();
        let got = s.handled_since(20).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].session_id, "s2");
    }

    #[test]
    fn owner_text_and_outcome_are_recorded() {
        let (s, _d) = store();
        let id = s.insert_item(&held("s1", "a")).unwrap();
        s.set_owner_text(id, "owner said this").unwrap();
        s.set_outcome(id, Outcome::Matched).unwrap();
        let item = s.item(id).unwrap().unwrap();
        assert_eq!(item.owner_text.as_deref(), Some("owner said this"));
        assert_eq!(item.outcome, Some(Outcome::Matched));
    }

    #[test]
    fn activity_lists_newest_first_and_filters_by_session() {
        let (s, _d) = store();
        s.log(&entry(1, Some("s1"))).unwrap();
        s.log(&entry(2, Some("s2"))).unwrap();
        s.log(&entry(3, Some("s1"))).unwrap();
        s.log(&ActivityEntry {
            by_owner: true,
            item_id: Some(7),
            ..entry(4, None)
        })
        .unwrap();
        let all = s.activity(10, None, None).unwrap();
        assert_eq!(all.iter().map(|e| e.at).collect::<Vec<_>>(), [4, 3, 2, 1]);
        assert!(all[0].by_owner && all[0].item_id == Some(7) && all[0].session_id.is_none());
        assert_eq!(s.activity(2, None, None).unwrap().len(), 2);
        let s1 = s.activity(10, Some("s1"), None).unwrap();
        assert_eq!(s1.iter().map(|e| e.at).collect::<Vec<_>>(), [3, 1]);
        assert_eq!(s1[0], entry(3, Some("s1")));
    }

    #[test]
    fn activity_filters_by_profile() {
        let (s, _d) = store();
        s.log(&entry(1, Some("s1"))).unwrap();
        s.log(&ActivityEntry {
            profile: "claude-work".into(),
            ..entry(2, Some("s2"))
        })
        .unwrap();
        s.log(&ActivityEntry {
            profile: "claude-work".into(),
            ..entry(3, Some("s1"))
        })
        .unwrap();
        let at = |v: Vec<ActivityEntry>| v.iter().map(|e| e.at).collect::<Vec<_>>();
        assert_eq!(
            at(s.activity(10, None, Some("claude-work")).unwrap()),
            [3, 2]
        );
        assert_eq!(at(s.activity(10, None, Some("default")).unwrap()), [1]);
        assert_eq!(
            at(s.activity(10, Some("s1"), Some("claude-work")).unwrap()),
            [3]
        );
        assert!(s.activity(10, None, Some("nobody")).unwrap().is_empty());
    }

    /// A closed like item of `held`'s project and stall, settled `how` at `at`.
    fn settled(s: &AssistantStore, at: u64, how: &str, text: Option<&str>) -> i64 {
        let id = s
            .insert_item(&Item {
                created_at: at,
                ..held(&format!("s{at}"), &format!("f{at}"))
            })
            .unwrap();
        match how {
            "answered" => {
                s.resolve(id, Resolution::Answered, at).unwrap();
                s.set_owner_text(id, text.unwrap()).unwrap();
            }
            "dismissed" => s.resolve(id, Resolution::Dismissed, at).unwrap(),
            "wrong" => {
                s.resolve(id, Resolution::Answered, at).unwrap();
                s.set_owner_text(id, text.unwrap()).unwrap();
                s.set_outcome(id, Outcome::Wrong).unwrap();
            }
            "without" => s.resolve(id, Resolution::ResolvedWithoutYou, at).unwrap(),
            _ => unreachable!(),
        }
        id
    }

    #[test]
    fn no_summary_text_is_stored_for_a_profile_that_keeps_no_text() {
        let (s, d) = store();
        let of = |profile: &str, words: &str, at| StoredSummary {
            profile: profile.into(),
            project: "acme/shop-app".into(),
            text: Some(ProjectSummary {
                overall: Some(format!("{words} overall")),
                moving: Some(format!("{words} moving")),
            }),
            at,
            facts: Some(format!("{words} facts")),
        };
        // Kept before, then not any more: what was there is gone too.
        s.set_summary(&of("claude-work", "SECRETWORDS", 5), true)
            .unwrap();
        s.set_summary(&of("claude-work", "SECRETWORDS", 6), false)
            .unwrap();
        s.set_summary(&of("default", "Open", 7), true).unwrap();
        let mut all = s.summaries().unwrap();
        all.sort_by_key(|x| x.at);
        assert_eq!((all[0].at, &all[0].text, &all[0].facts), (6, &None, &None));
        assert_eq!(all[1], of("default", "Open", 7));
        for f in std::fs::read_dir(d.path()).unwrap() {
            let f = f.unwrap().path();
            if f.is_file() {
                let bytes = std::fs::read(&f).unwrap();
                let found = bytes.windows(11).any(|w| w == b"SECRETWORDS");
                assert!(!found, "{}", f.display());
            }
        }
        // They go with the retention, as do the tries.
        let tried = |project: &str, not_before| StoredTry {
            profile: "default".into(),
            project: project.into(),
            not_before,
            fails: 2,
            day: "2461390 9".into(),
        };
        s.set_summary_try(&tried("a", 6)).unwrap();
        s.set_summary_try(&tried("b", 7)).unwrap();
        s.prune(7).unwrap();
        assert_eq!(s.summary_tries().unwrap(), [tried("b", 7)]);
        assert_eq!(s.summaries().unwrap(), [of("default", "Open", 7)]);
    }

    /// Going along with a guess is no habit, and the judge is told what it was.
    #[test]
    fn an_agreed_guess_is_neither_a_habit_nor_the_owners_own_answer() {
        use crate::fleet::proto::BriefPart;
        let (s, _d) = store();
        let open = s.insert_item(&held("s-now", "f-now")).unwrap();
        let open = s.item(open).unwrap().unwrap();
        let whole = ItemBrief {
            recommend_action: Some("guess".into()),
            recommend_reply: Some("The red one".into()),
            recommend_basis: Some("guess".into()),
            ..ItemBrief::default()
        };
        let part = |label: &str, pick| BriefPart {
            label: label.into(),
            ask: "Which?".into(),
            options: vec!["Red".into(), "Blue".into()],
            pick,
            ..BriefPart::default()
        };
        let several = ItemBrief {
            parts: vec![part("Colour", Some(0)), part("Trim", None)],
            ..ItemBrief::default()
        };
        let mut at = 10;
        let mut answered = |brief: &ItemBrief, said: &str| {
            at += 1;
            let id = s
                .insert_item(&Item {
                    created_at: at,
                    brief: Some(brief.clone()),
                    ..held(&format!("s{at}"), &format!("f{at}"))
                })
                .unwrap();
            s.resolve(id, Resolution::Answered, at).unwrap();
            s.set_owner_text(id, said).unwrap();
            owner_settled(&s.item(id).unwrap().unwrap()).unwrap()
        };
        for _ in 0..3 {
            assert_eq!(answered(&whole, "the red one."), AGREED_GUESS);
        }
        let h = s.habit(&open, 0).unwrap().unwrap();
        assert_eq!((h.answered, h.top_reply, h.top_count), (3, None, 0));
        assert_eq!(answered(&several, "Colour: red. Trim: blue."), AGREED_GUESS);
        // Their own pick, or their own words, are theirs.
        assert_eq!(answered(&whole, "The blue one"), "answered");
        assert_eq!(answered(&several, "Colour: blue. Trim: red."), "answered");
        // As the reply was built: under the question's own words where two labels are the same.
        let ask = |ask: &str, pick| BriefPart {
            ask: ask.into(),
            ..part(if pick == Some(0) { "Page" } else { "page" }, pick)
        };
        let twins = ItemBrief {
            parts: vec![ask("Which cover?", Some(0)), ask("Which back?", None)],
            ..ItemBrief::default()
        };
        let labels = BriefPart::labels(&twins.parts);
        let said = |a: &str, b: &str| format!("{}: {a}. {}: {b}.", labels[0], labels[1]);
        assert_eq!(answered(&twins, &said("Red", "Blue")), AGREED_GUESS);
        assert_eq!(answered(&twins, &said("Blue", "Red")), "answered");
        let shown = s
            .judge_examples("default", "o/shop-app", StallKind::Question, 0, 100)
            .unwrap();
        let agreed = shown.iter().filter(|e| e.owner == AGREED_GUESS).count();
        assert_eq!((shown.len(), agreed), (6, 3));
        assert_eq!(
            s.figures("default", "o/shop-app", 0).unwrap(),
            Figures::default()
        );
    }

    #[test]
    fn a_habit_counts_the_owners_last_like_answers() {
        let (s, _d) = store();
        let open = s.insert_item(&held("s-now", "f-now")).unwrap();
        let open = s.item(open).unwrap().unwrap();
        assert_eq!(s.habit(&open, 0).unwrap(), None, "no record yet");
        settled(&s, 10, "answered", Some("Merge it."));
        settled(&s, 11, "without", None);
        settled(&s, 12, "answered", Some("merge  it"));
        settled(&s, 13, "dismissed", None);
        settled(&s, 14, "answered", Some("Close it"));
        settled(&s, 15, "answered", Some("Merge it"));
        // Another project and another stall don't count.
        s.insert_item(&Item {
            project: "o/other".into(),
            created_at: 16,
            ..held("s-o", "f-o")
        })
        .and_then(|id| s.resolve(id, Resolution::Dismissed, 16))
        .unwrap();
        let h = s.habit(&open, 0).unwrap().unwrap();
        assert_eq!(
            h,
            Habit {
                of: 5,
                dismissed: 1,
                answered: 4,
                top_reply: Some("Merge it".into()),
                top_count: 3,
            }
        );
        // Older than `since`: left out.
        assert_eq!(s.habit(&open, 14).unwrap().unwrap().of, 2);
        // One marked wrong among the last five: no habit.
        settled(&s, 17, "wrong", Some("Merge it"));
        assert_eq!(s.habit(&open, 0).unwrap(), None);
    }

    #[test]
    fn a_habit_finds_like_items_past_many_newer_ones_and_in_folders_of_the_repo() {
        let (s, _d) = store();
        let open = s.insert_item(&held("s-now", "f-now")).unwrap();
        let open = s.item(open).unwrap().unwrap();
        // Three like answers, one filed under a folder of the repo (as rows before #234 were).
        settled(&s, 10, "answered", Some("Close it"));
        settled(&s, 11, "answered", Some("Close it"));
        let folder = s
            .insert_item(&Item {
                project: "o/shop-app/.claude/worktrees/w1".into(),
                created_at: 12,
                ..held("s-f", "f-f")
            })
            .unwrap();
        s.resolve(folder, Resolution::Answered, 12).unwrap();
        s.set_owner_text(folder, "Close it").unwrap();
        // Then 600 newer settled items of other projects, and of another stall here.
        for n in 0..600u64 {
            let other = if n % 2 == 0 {
                Item {
                    project: format!("o/other-{n}"),
                    created_at: 100 + n,
                    ..held(&format!("s-o{n}"), &format!("f-o{n}"))
                }
            } else {
                Item {
                    stall: StallKind::Offer,
                    created_at: 100 + n,
                    ..held(&format!("s-o{n}"), &format!("f-o{n}"))
                }
            };
            let id = s.insert_item(&other).unwrap();
            s.resolve(id, Resolution::Dismissed, 100 + n).unwrap();
        }
        // A repo whose name only starts the same: not this one.
        let lookalike = s
            .insert_item(&Item {
                project: "o/shop-app-old".into(),
                created_at: 900,
                ..held("s-l", "f-l")
            })
            .unwrap();
        s.resolve(lookalike, Resolution::Dismissed, 900).unwrap();
        let h = s.habit(&open, 0).unwrap().unwrap();
        assert_eq!((h.of, h.dismissed, h.top_count), (3, 0, 3), "{h:?}");
        assert_eq!(h.top_reply.as_deref(), Some("Close it"));
    }

    #[test]
    fn a_reply_of_the_assistants_let_stand_is_no_words_of_the_owners() {
        let (s, _d) = store();
        let open = s.insert_item(&held("s-now", "f-now")).unwrap();
        let open = s.item(open).unwrap().unwrap();
        for at in 10..13 {
            let id = s
                .insert_item(&Item {
                    kind: ItemKind::Handled,
                    reply: Some("Merge it".into()),
                    created_at: at,
                    ..held(&format!("s{at}"), &format!("f{at}"))
                })
                .unwrap();
            s.resolve(id, Resolution::ResolvedWithoutYou, at).unwrap();
            s.set_outcome(id, Outcome::Kept).unwrap();
        }
        let h = s.habit(&open, 0).unwrap().unwrap();
        assert_eq!(h.of, 3);
        assert_eq!(h.top_reply, None, "{h:?}");
        assert_eq!(h.top_count, 0);
    }

    #[test]
    fn judge_examples_put_a_wrong_one_first_then_this_project() {
        let (s, _d) = store();
        settled(&s, 10, "answered", Some("Use sqlite"));
        settled(&s, 11, "wrong", Some("Use postgres"));
        // Another project, newer: after this project's.
        let other = s
            .insert_item(&Item {
                project: "o/other".into(),
                created_at: 12,
                ..held("s-o", "f-o")
            })
            .unwrap();
        s.resolve(other, Resolution::Dismissed, 12).unwrap();
        settled(&s, 13, "answered", Some(&"long ".repeat(100)));
        // Another profile, or text not kept: never.
        let work = s
            .insert_item(&Item {
                profile: "claude-work".into(),
                created_at: 14,
                ..held("s-w", "f-w")
            })
            .unwrap();
        s.resolve(work, Resolution::Dismissed, 14).unwrap();
        let bare = s
            .insert_item(&Item {
                text_stored: false,
                created_at: 15,
                ..held("s-b", "f-b")
            })
            .unwrap();
        s.resolve(bare, Resolution::Dismissed, 15).unwrap();
        let ex = s
            .judge_examples(
                "default",
                "o/shop-app",
                StallKind::Question,
                0,
                2 * 86_400_000,
            )
            .unwrap();
        let owners: Vec<(&str, &str)> = ex
            .iter()
            .map(|e| (e.owner.as_str(), e.project.as_str()))
            .collect();
        assert_eq!(
            owners,
            vec![
                ("wrong", "o/shop-app"),
                ("answered", "o/shop-app"),
                ("answered", "o/shop-app"),
                ("dismissed", "o/other"),
            ]
        );
        assert_eq!(ex[1].owner_text.as_ref().unwrap().chars().count(), 240);
        assert_eq!(ex[0].asked.as_deref(), Some("Use postgres or sqlite?"));
        assert_eq!(ex[0].days_ago, 1);
        // Another kind of stall: none.
        assert!(s
            .judge_examples("default", "o/shop-app", StallKind::Offer, 0, 0)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn the_brief_is_kept_only_with_the_text() {
        let (s, d) = store();
        let brief = ItemBrief {
            summary: Some("UNIQUE-BRIEF-TEXT is done.".into()),
            recommend_action: Some("reply".into()),
            recommend_reply: Some("Ship it".into()),
            ..ItemBrief::default()
        };
        let kept = s
            .insert_item(&Item {
                brief: Some(brief.clone()),
                ..held("s1", "f1")
            })
            .unwrap();
        assert_eq!(s.item(kept).unwrap().unwrap().brief, Some(brief.clone()));
        let dropped = s
            .insert_item(&Item {
                text_stored: false,
                brief: Some(ItemBrief {
                    summary: Some("UNIQUE-SECRET-BRIEF".into()),
                    ..brief
                }),
                ..held("s2", "f2")
            })
            .unwrap();
        assert_eq!(s.item(dropped).unwrap().unwrap().brief, None);
        // Older rows (and a brief this version can't read) have none.
        s.conn()
            .execute(
                "UPDATE assistant_items SET brief = 'not json' WHERE id = ?1",
                [kept],
            )
            .unwrap();
        assert_eq!(s.item(kept).unwrap().unwrap().brief, None);
        drop(s);
        let bytes = std::fs::read(d.path().join("fleet.db")).unwrap();
        assert!(!bytes
            .windows(b"UNIQUE-SECRET".len())
            .any(|w| w == b"UNIQUE-SECRET"));
    }

    #[test]
    fn an_unlinked_no_store_entry_keeps_no_text() {
        let (s, d) = store();
        s.log(&ActivityEntry {
            profile: "claude-work".into(),
            text: "UNIQUE-UNLINKED-TEXT".into(),
            text_stored: false,
            ..entry(1, Some("w1"))
        })
        .unwrap();
        let got = s.activity(10, None, None).unwrap();
        assert_eq!(got[0].text, "peek");
        assert!(!got[0].text_stored);
        drop(s);
        let bytes = std::fs::read(d.path().join("fleet.db")).unwrap();
        assert!(!bytes
            .windows(b"UNIQUE-UNLINKED".len())
            .any(|w| w == b"UNIQUE-UNLINKED"));
    }

    #[test]
    fn activity_of_a_no_store_item_is_text_free() {
        let (s, _d) = store();
        let held_id = s
            .insert_item(&Item {
                text_stored: false,
                ..held("w1", "a")
            })
            .unwrap();
        let sent_id = s
            .insert_item(&Item {
                text_stored: false,
                kind: ItemKind::Handled,
                ..held("w1", "b")
            })
            .unwrap();
        let kept_id = s.insert_item(&held("w2", "c")).unwrap();
        for id in [held_id, sent_id, kept_id] {
            s.log(&ActivityEntry {
                text: "SECRET-SESSION-TEXT".into(),
                item_id: Some(id),
                ..entry(5, Some("w1"))
            })
            .unwrap();
        }
        let got = s.activity(10, None, None).unwrap();
        let text_of = |id| {
            got.iter()
                .find(|e| e.item_id == Some(id))
                .unwrap()
                .text
                .clone()
        };
        assert_eq!(text_of(held_id), "held: question");
        assert_eq!(text_of(sent_id), "sent reply");
        assert_eq!(text_of(kept_id), "SECRET-SESSION-TEXT");
    }

    #[test]
    fn settings_round_trip_per_scope() {
        let (s, _d) = store();
        let shop = Scope::Project {
            profile: "default".into(),
            project: "o/shop-app".into(),
        };
        s.set(
            &shop,
            &Setting {
                level: Some(Level::Shadow),
                care: Some(Care::Strict),
                set_at: 1,
            },
        )
        .unwrap();
        s.set(
            &Scope::Session("s1".into()),
            &Setting {
                level: Some(Level::Watch),
                care: None,
                set_at: 2,
            },
        )
        .unwrap();
        assert_eq!(s.setting(&shop).unwrap().unwrap().care, Some(Care::Strict));
        assert_eq!(
            s.setting(&Scope::Session("s1".into()))
                .unwrap()
                .unwrap()
                .level,
            Some(Level::Watch)
        );
        assert!(s
            .setting(&Scope::Project {
                profile: "claude-work".into(),
                project: "o/shop-app".into()
            })
            .unwrap()
            .is_none());
        assert_eq!(s.settings().unwrap().len(), 2);
        // Setting again replaces the row.
        s.set(
            &shop,
            &Setting {
                level: Some(Level::Safe),
                care: None,
                set_at: 3,
            },
        )
        .unwrap();
        let again = s.setting(&shop).unwrap().unwrap();
        assert_eq!(
            (again.level, again.care, again.set_at),
            (Some(Level::Safe), None, 3)
        );
        assert_eq!(s.settings().unwrap().len(), 2);
    }

    #[test]
    fn settings_and_figures_are_per_profile() {
        let (s, _d) = store();
        let scope = |p: &str| Scope::Project {
            profile: p.into(),
            project: "o/app".into(),
        };
        s.set(
            &scope("default"),
            &Setting {
                level: Some(Level::Autopilot),
                care: None,
                set_at: 1,
            },
        )
        .unwrap();
        s.set(
            &scope("claude-work"),
            &Setting {
                level: Some(Level::Off),
                care: Some(Care::Strict),
                set_at: 2,
            },
        )
        .unwrap();
        assert_eq!(
            s.setting(&scope("default")).unwrap().unwrap().level,
            Some(Level::Autopilot)
        );
        let work = s.setting(&scope("claude-work")).unwrap().unwrap();
        assert_eq!(
            (work.level, work.care),
            (Some(Level::Off), Some(Care::Strict))
        );
        let listed = s.settings().unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().any(|(sc, _)| *sc == scope("claude-work")));

        let item = |profile: &str, fp: &str, outcome| Item {
            profile: profile.into(),
            project: "o/app".into(),
            kind: ItemKind::WouldReply,
            outcome: Some(outcome),
            ..held("s", fp)
        };
        s.insert_item(&item("default", "a", Outcome::Matched))
            .unwrap();
        s.insert_item(&item("default", "b", Outcome::Matched))
            .unwrap();
        s.insert_item(&item("claude-work", "c", Outcome::Differed))
            .unwrap();
        let d = s.figures("default", "o/app", 0).unwrap();
        let w = s.figures("claude-work", "o/app", 0).unwrap();
        assert_eq!((d.shadow_matched, d.shadow_differed), (2, 0));
        assert_eq!((w.shadow_matched, w.shadow_differed), (0, 1));
    }

    #[test]
    fn figures_count_outcomes_per_project() {
        let (s, _d) = store();
        // (fingerprint, outcome, owner answer of an always-ask type, safe would have sent)
        let shadow = |fp: &str, outcome, owner_always_ask, safe_would_send| Item {
            project: "o/shop-app".into(),
            kind: ItemKind::WouldReply,
            outcome: Some(outcome),
            owner_always_ask,
            safe_would_send,
            ..held("s1", fp)
        };
        use Outcome::{Differed, Matched};
        for item in [
            shadow("m1", Matched, Some(false), Some(true)),
            // Matched, but the owner's answer was of an always-ask type: never toward a raise.
            shadow("m2", Matched, Some(true), Some(true)),
            // Matched with no ask type known (an older agent): not toward a raise either.
            shadow("m3", Matched, None, Some(true)),
            // Safe would not have sent it: outside the raise-to-safe subset.
            shadow("m4", Matched, Some(false), Some(false)),
            shadow("d1", Differed, Some(true), Some(true)),
            // A differed item with no ask type known counts as differed, not always-ask.
            shadow("d2", Differed, None, Some(true)),
            shadow("d3", Differed, Some(false), None),
            // An always-ask answer outside the raise-to-safe subset counts toward neither.
            shadow("d4", Differed, Some(true), Some(false)),
        ] {
            s.insert_item(&item).unwrap();
        }
        // A held item's compare never enters the shadow figures, nor does its own always_ask.
        s.insert_item(&Item {
            project: "o/shop-app".into(),
            outcome: Some(Differed),
            always_ask: true,
            owner_always_ask: Some(true),
            ..held("s1", "h0")
        })
        .unwrap();
        // homelab: 4 sent, 1 undone, 1 wrong, 1 kept, 1 unreviewed
        let sent = |fp: &str, kind, outcome| Item {
            project: "o/homelab".into(),
            kind,
            outcome,
            ..held("s2", fp)
        };
        s.insert_item(&sent("h1", ItemKind::Handled, Some(Outcome::Undone)))
            .unwrap();
        s.insert_item(&sent("h2", ItemKind::Guessed, Some(Outcome::Wrong)))
            .unwrap();
        s.insert_item(&sent("h3", ItemKind::Handled, Some(Outcome::Kept)))
            .unwrap();
        s.insert_item(&sent("h4", ItemKind::Handled, None)).unwrap();
        // Items resolved without the owner count nowhere.
        let gone = s.insert_item(&held("s3", "g1")).unwrap();
        s.resolve(gone, Resolution::ResolvedWithoutYou, 5).unwrap();
        let shop = s.figures("default", "o/shop-app", 0).unwrap();
        assert_eq!(
            shop,
            Figures {
                shadow_matched: 4,
                shadow_differed: 4,
                differed_always_ask: 1,
                safe_matched: 1,
                safe_differed: 2,
                // m2 and d1: matched or not, an always-ask answer `safe` would have sent.
                safe_always_ask: 2,
                ..Figures::default()
            }
        );
        let lab = s.figures("default", "o/homelab", 0).unwrap();
        assert_eq!(
            lab,
            Figures {
                sent: 4,
                kept: 1,
                undone: 1,
                wrong: 1,
                unreviewed: 1,
                ..Figures::default()
            }
        );
        assert_eq!(
            s.figures("default", "o/none", 0).unwrap(),
            Figures::default()
        );
    }

    #[test]
    fn a_sent_item_is_kept_only_once_confirmed() {
        let (s, _d) = store();
        let day = 24 * 3600 * 1000;
        let mk = |fp: &str, created_at| Item {
            kind: ItemKind::Handled,
            created_at,
            ..held("s1", fp)
        };
        let old = s.insert_item(&mk("old", 1000)).unwrap();
        s.insert_item(&mk("fresh", 1000 + day)).unwrap();
        // However old, a reply nobody looked at is unreviewed, not kept.
        let f = s.figures("default", "o/shop-app", 0).unwrap();
        assert_eq!((f.sent, f.kept, f.unreviewed), (2, 0, 2));
        s.set_outcome(old, Outcome::Kept).unwrap();
        let f = s.figures("default", "o/shop-app", 0).unwrap();
        assert_eq!((f.sent, f.kept, f.unreviewed), (2, 1, 1));
        // `since` limits the window.
        let f = s.figures("default", "o/shop-app", 1000 + 1).unwrap();
        assert_eq!((f.sent, f.kept, f.unreviewed), (1, 0, 1));
    }

    #[test]
    fn a_compare_never_overwrites_the_owners_own_verdict() {
        let (s, _d) = store();
        let would = |fp: &str| Item {
            kind: ItemKind::WouldReply,
            ..held("s1", fp)
        };
        let a = s.insert_item(&would("a")).unwrap();
        assert!(s.set_compared(a, Outcome::Matched, Some(false)).unwrap());
        let got = s.item(a).unwrap().unwrap();
        assert_eq!(
            (got.outcome, got.owner_always_ask),
            (Some(Outcome::Matched), Some(false))
        );
        let b = s.insert_item(&would("b")).unwrap();
        s.set_judged_by_owner(b, Outcome::Differed, None).unwrap();
        assert!(!s.set_compared(b, Outcome::Matched, Some(true)).unwrap());
        let got = s.item(b).unwrap().unwrap();
        assert_eq!(
            (got.outcome, got.owner_always_ask),
            (Some(Outcome::Differed), None)
        );
    }

    #[test]
    fn no_store_items_leave_no_text_in_the_db() {
        let (s, d) = store();
        let id = s
            .insert_item(&Item {
                profile: "claude-work".into(),
                text_stored: false,
                question: Some("UNIQUE-WORK-TEXT?".into()),
                reply: Some("UNIQUE-WORK-REPLY".into()),
                reason: "UNIQUE-WORK-REASON".into(),
                precedent: Some("UNIQUE-WORK-PRECEDENT".into()),
                steps: vec!["UNIQUE-WORK-STEP".into()],
                suggested_answers: vec!["UNIQUE-WORK-ANSWER".into()],
                owner_text: Some("UNIQUE-WORK-OWNER-INSERT".into()),
                name: "UNIQUE-WORK-NAME".into(),
                decision_key: Some("UNIQUE-WORK-KEY".into()),
                ..held("w1", "fpw")
            })
            .unwrap();
        s.set_owner_text(id, "UNIQUE-OWNER-TEXT").unwrap();
        s.log(&ActivityEntry {
            item_id: Some(id),
            text: "UNIQUE-ACTIVITY-TEXT".into(),
            ..entry(3, Some("w1"))
        })
        .unwrap();
        let item = s.item(id).unwrap().unwrap();
        assert!(!item.text_stored);
        assert_eq!(
            (item.question, item.reply, item.precedent, item.owner_text),
            (None, None, None, None)
        );
        assert!(item.steps.is_empty() && item.suggested_answers.is_empty());
        assert_eq!(item.reason, "");
        assert_eq!((item.name.as_str(), item.decision_key), ("", None));
        drop(s);
        let mut files = vec![d.path().join("fleet.db")];
        for suffix in ["-wal", "-journal"] {
            files.push(d.path().join(format!("fleet.db{suffix}")));
        }
        files.push(d.path().join("assistant/decisions.md"));
        for f in files.iter().filter(|f| f.exists()) {
            let bytes = std::fs::read(f).unwrap();
            assert!(
                !bytes.windows(b"UNIQUE".len()).any(|w| w == b"UNIQUE"),
                "text stored in {}",
                f.display()
            );
        }
        // The ids are still there.
        assert!(decisions(&d).contains("w1"));
    }

    #[test]
    fn fingerprints_survive_reopen() {
        let d = tempfile::tempdir().unwrap();
        let open = || {
            AssistantStore::open(&d.path().join("fleet.db"), &d.path().join("assistant")).unwrap()
        };
        open().mark_seen("fp", 1).unwrap();
        let s = open();
        assert!(s.seen("fp").unwrap() && !s.seen("other").unwrap());
        s.forget_seen("fp").unwrap();
        assert!(!s.seen("fp").unwrap());
    }

    #[test]
    fn pause_and_driving_toggle_and_persist() {
        let d = tempfile::tempdir().unwrap();
        let open = || {
            AssistantStore::open(&d.path().join("fleet.db"), &d.path().join("assistant")).unwrap()
        };
        let s = open();
        assert!(!s.paused().unwrap() && !s.driving("s1").unwrap());
        s.set_paused(true).unwrap();
        s.set_driving("s1", true).unwrap();
        s.set_driving("s1", true).unwrap();
        drop(s);
        let s = open();
        assert!(s.paused().unwrap() && s.driving("s1").unwrap());
        assert!(!s.driving("s2").unwrap());
        s.set_paused(false).unwrap();
        s.set_driving("s1", false).unwrap();
        assert!(!s.paused().unwrap() && !s.driving("s1").unwrap());
    }

    #[test]
    fn decisions_md_gets_a_line_per_decision_and_setting() {
        let (s, d) = store();
        let id = s
            .insert_item(&Item {
                question: Some("RULES-TEXT-QUESTION".into()),
                precedent: Some("RULES-TEXT-PRECEDENT".into()),
                ..held("s1", "fp1")
            })
            .unwrap();
        s.resolve(id, Resolution::Dismissed, 2).unwrap();
        s.set(
            &Scope::Project {
                profile: "default".into(),
                project: "o/shop-app".into(),
            },
            &Setting {
                level: Some(Level::Safe),
                care: None,
                set_at: 3,
            },
        )
        .unwrap();
        s.set(
            &Scope::Session("s9".into()),
            &Setting {
                level: Some(Level::Off),
                care: Some(Care::Strict),
                set_at: 4,
            },
        )
        .unwrap();
        let text = decisions(&d);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].contains("item") && lines[0].contains("s1") && lines[0].contains("held"));
        assert!(lines[0].contains("o/shop-app") && lines[0].contains(&id.to_string()));
        assert!(lines[0].contains("needs a product call"));
        assert!(lines[1].contains("resolve") && lines[1].contains("dismissed"));
        assert!(lines[2].contains("o/shop-app") && lines[2].contains("safe"));
        assert!(lines[3].contains("s9") && lines[3].contains("off") && lines[3].contains("strict"));
        assert!(!text.contains("RULES-TEXT") && !text.contains("postgres"));
    }

    #[test]
    fn decisions_md_lines_stay_on_one_line_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let (s, d) = store();
        s.insert_item(&Item {
            reason: "line one\nline two\r\n- injected".into(),
            project: "o/shop\napp".into(),
            ..held("s1", "fp1")
        })
        .unwrap();
        assert_eq!(decisions(&d).lines().count(), 1);
        let mode =
            |p: std::path::PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(d.path().join("assistant/decisions.md")), 0o600);
        assert_eq!(mode(d.path().join("assistant")), 0o700);
        assert_eq!(mode(d.path().join("fleet.db")), 0o600);
    }

    #[test]
    fn prune_drops_old_text_keeps_new_and_settings() {
        let (s, d) = store();
        for (at, fp) in [(10, "old"), (1000, "new")] {
            s.insert_item(&Item {
                created_at: at,
                ..held("s1", fp)
            })
            .unwrap();
            s.log(&entry(at, Some("s1"))).unwrap();
        }
        s.mark_seen("old", 10).unwrap();
        s.mark_seen("new", 1000).unwrap();
        s.set(
            &Scope::Session("s1".into()),
            &Setting {
                level: Some(Level::Watch),
                care: None,
                set_at: 5,
            },
        )
        .unwrap();
        assert_eq!(s.prune(500).unwrap(), 2);
        let items = s.open_items().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].fingerprint, "new");
        let act = s.activity(10, None, None).unwrap();
        assert_eq!(act.len(), 1);
        assert_eq!(act[0].at, 1000);
        assert_eq!(s.settings().unwrap().len(), 1);
        assert!(!s.seen("old").unwrap() && s.seen("new").unwrap());
        // The decision log drops the lines before the cutoff; the setting's line (set_at 5)
        // goes with them, the new item's stays.
        let text = decisions(&d);
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.starts_with("1000 "));
        // Appending still works after the rewrite.
        s.insert_item(&held("s2", "later")).unwrap();
        assert_eq!(decisions(&d).lines().count(), 2);
    }

    #[test]
    fn shares_fleet_db_with_auth() {
        use crate::fleet::server::auth::{CodeTrust, Role};
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let auth = FleetAuth::open(&db).unwrap();
        let s = AssistantStore::open(&db, &d.path().join("assistant")).unwrap();
        let id = s.insert_item(&held("s1", "fp1")).unwrap();
        s.mark_seen("fp1", 1).unwrap();
        // Both keep working on the one file.
        let code = auth
            .create_join_code(
                Role::View,
                "laptop",
                std::time::Duration::from_secs(60),
                "https://example.test",
                CodeTrust::System,
            )
            .unwrap();
        assert!(!code.is_empty());
        assert_eq!(s.open_items().unwrap().len(), 1);
        drop((auth, s));
        let auth = FleetAuth::open(&db).unwrap();
        let s = AssistantStore::open(&db, &d.path().join("assistant")).unwrap();
        assert!(auth.list().unwrap().is_empty());
        assert!(s.item(id).unwrap().is_some() && s.seen("fp1").unwrap());
    }
}
