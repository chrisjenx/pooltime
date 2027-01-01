//! An assistant's list (#659): what its owner said, what they asked for and how far it is, and what
//! waits for their answer. The fleet server keeps it ([`super::server::lists`]), for one Claude Code
//! profile and one project, so it outlives the assistant's session and machine.
//!
//! Here is what a list is made of and what follows from it: the stage a request stands at is worked
//! out from what passed ([`stands_at`]), never kept.
//!
//! Each kind keeps the fields it doesn't know (`more`): a server that is a version behind writes them
//! back as they were. A list with a value it doesn't know (a new [`Group`], say) it can't read, and
//! leaves as it is.

pub mod checks;
pub mod closing;
pub mod levels;
pub mod listed;
pub mod news;
pub mod open;
pub mod press;
pub mod reading;
pub mod setup;
pub mod stands;
pub mod state;
pub mod steps;
pub mod takeover;
pub mod work;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use levels::{Area, Change, Check, Decision, Level, Moved, Rule};

/// Whether an assistant works, as its owner set it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Running {
    /// Not approved yet: it decides and starts nothing.
    #[default]
    SettingUp,
    On,
    Paused,
    /// Its list is kept.
    Off,
}

/// Where a stage belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    /// Nobody has it yet.
    Waiting,
    Moving,
    /// The owner's to pass.
    Yours,
    Done,
}

/// One of the stages a project's requests go through, in their order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub name: String,
    pub group: Group,
    /// What can tell by itself that it passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// The owner agreed that what they wrote in a message can pass it, as the assistant reads it. Else
    /// only their answer to a question about it does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub words: bool,
    /// The kinds of request it is for; empty: all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// For one of the owner's: the area whose level can let the assistant pass it. Without one only
    /// the owner does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<Area>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// What a list is, without what is on it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct About {
    pub title: String,
    /// The id of the assistant's session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant: Option<String>,
    #[serde(default)]
    pub running: Running,
    #[serde(default)]
    pub stages: Vec<Stage>,
    /// The pull requests that the assistant leaves as they are on purpose, by their number (`#12`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub leaves: BTreeMap<String, Leaves>,
    /// When the owner last left the list's page, in Unix milliseconds: what came after it is new to them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_at: Option<u64>,
    /// Each change of a level, the oldest first: an area is at the level that its last one says
    /// ([`Whole::level`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<Moved>,
    /// The checks that the owner approved, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub checks: BTreeMap<String, Check>,
    /// How it was set up, unless the owner named its assistant themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<setup::Setup>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// Why a pull request is left as it is, until somebody does something on it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Leaves {
    pub why: String,
    pub at: u64,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// Where words that are the owner's come from. It decides what they are good for: only [`Pressed`] is
/// their yes to something that can't be undone, or to what the assistant may do.
///
/// [`Pressed`]: Source::Pressed
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// A request with a joined view's token, noted by the server itself.
    Pressed,
    /// A machine read them in a conversation, where Claude Code marks them as typed by a person. A
    /// program on that machine could have made them up.
    Typed,
    /// Another session, or a command, passed them on as theirs.
    Relayed,
    /// The first message of a session that another one started: maybe not the owner's at all.
    Start,
    /// From the files of a list kept elsewhere before.
    Imported,
}

/// Part of a message that is no request, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LeftOut {
    /// The owner's words.
    pub quote: String,
    pub why: String,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// Something the owner said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub text: String,
    /// Unix milliseconds.
    pub at: u64,
    pub source: Source,
    /// The sender's own id for it, or the id of its row in the conversation: kept once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The session they said it in, and its name then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    /// The question that it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
    /// The change (`C3`) that it is their answer to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<u64>,
    /// What it answers, where that was asked in a session: the questions of a dialog, or what the
    /// owner quoted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<String>,
    /// Some of it is a choice that a session wrote and the owner picked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub picked: bool,
    /// The pictures that came with it, which are only in that session.
    #[serde(default, skip_serializing_if = "no_pictures")]
    pub pictures: u32,
    /// The request that they said it about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<u64>,
    /// When the owner left the page with what became of it in view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<u64>,
    /// When the assistant said what became of all of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sorted_at: Option<u64>,
    /// When the assistant was first shown all of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<LeftOut>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

fn no_pictures(n: &u32) -> bool {
    *n == 0
}

/// Who says that a stage passed. A later one of these outweighs an earlier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    /// A session said so.
    Session,
    /// The assistant read it in the owner's words.
    Words,
    /// pooltime looked.
    Check,
    /// The owner, in a view.
    Owner,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Passed {
    pub by: By,
    pub proof: String,
    pub at: u64,
    /// The question whose answer it was, or the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<u64>,
    /// For what a check said: what it was about, the links and which check ([`checks::Run::about`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// The assistant decided it for the owner, within what they let it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<u64>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// What comes next for a request that no session is on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Next {
    /// What comes then. In one from before [`Next::waits_for`] also what it waits for.
    pub what: String,
    /// What it waits for, in words for the owner: `the checks of #12`.
    #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
    pub waits_for: Option<String>,
    /// When it is looked at again at the latest, in Unix milliseconds.
    pub look: u64,
    /// What it waits for: another request (`R12`), a link, or `release`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// When it was said, in Unix milliseconds: a `release` before that is none it waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said_at: Option<u64>,
    /// Which of those on GitHub are over, and when pooltime saw it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub over: BTreeMap<String, u64>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// A session, by the id it keeps, and its name when it was put here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Who {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// Something to get done.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub title: String,
    /// The owner's own words, or the assistant's where it is its own.
    pub words: String,
    /// The message it comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    /// The question whose answer it comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<u64>,
    /// Why the assistant filed something that the owner did not ask for. Without it the request is
    /// the owner's, whoever filed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own: Option<String>,
    pub asked_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The request it is a part of. A part has no parts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u64>,
    /// The sessions on it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub who: Vec<Who>,
    /// When a session was first on it: it doesn't wait to be begun any more, also with none on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub begun_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// How it stands, in a line, and when that was last said to be so.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub line: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Next>,
    /// What passed, by the name of the stage.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub passed: BTreeMap<String, Passed>,
    /// Why a stage that a check passes hasn't yet, by its name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub waiting: BTreeMap<String, checks::Waits>,
    /// The stages of the owner's that their last answer was no yes to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turned_down: Vec<String>,
    /// Where they find what was done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<press::Live>,
    /// They pressed that it is fine, and what they last said is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fine: Option<press::Fine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing: Option<press::Missing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<u64>,
    /// It was closed without being done.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dropped: bool,
    /// The owner dropped it, not the assistant; and when the assistant was told.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_owner: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told_at: Option<u64>,
    /// At closing: what was done and decided, or why it was dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// At closing: what came out other than the owner's words had it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub different: Option<String>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// One of the answers a question offers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    /// What it means, under it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// A picture that a question shows: a file on the machine of a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Picture {
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub caption: String,
    /// The session whose machine has it; the assistant's own when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// Something the owner is to run, whole, to be copied.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToRun {
    pub text: String,
    /// The machine it is for.
    pub on: String,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// The owner's answer: a choice, or their own words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// Which of the options, from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picked: Option<usize>,
    /// The message that their own words are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<u64>,
    pub at: u64,
    pub source: Source,
    /// What had passed the question's stage before, and doesn't count since this answer. It is back
    /// when the owner changes the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undid: Option<Passed>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// Something the owner decides. What it asks never changes once it is there: an answer is to these
/// words and no others.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<Choice>,
    /// The option the assistant would take, from 1, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<usize>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// What they need to know besides.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<Picture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<ToRun>,
    /// The sort of decision, by which picks are counted.
    pub kind: String,
    /// What it leads to can't be undone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub for_good: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<u64>,
    /// The session whose need it is: what that wrote or flagged before stands here ([`listed`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The stage of that request which option `yes` passes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yes: Option<usize>,
    /// What it falls under, each with the level at which the assistant could decide it itself.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub areas: BTreeMap<Area, Level>,
    /// The rule because of which it is asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<u64>,
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
    /// When the assistant got the answer: until then the owner can change it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<u64>,
    /// When and why the assistant took it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled: Option<String>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// Said beside an answer that came from the files of a list before.
pub const NO_YES: &str = "from the list before, no yes of theirs";

impl Question {
    /// Whether its answer is only known from the files of a list kept elsewhere before.
    pub fn imported(&self) -> bool {
        (self.answer.as_ref()).is_some_and(|a| a.source == Source::Imported)
    }

    /// Whether it waits for the owner.
    pub fn open(&self) -> bool {
        self.answer.is_none() && self.settled_at.is_none()
    }

    /// Whether it has an answer that the assistant hasn't read.
    pub fn unread(&self) -> bool {
        self.answer.is_some() && self.taken_at.is_none() && self.settled_at.is_none()
    }

    /// Whether the assistant has read its answer: there is nothing left to do for the owner.
    pub fn taken(&self) -> bool {
        self.answer.is_some() && self.taken_at.is_some() && self.settled_at.is_none()
    }

    /// All of it that an answer is to: what it asks, and what a yes does. A view says with an answer
    /// that it showed just this.
    pub fn asks(&self) -> Value {
        const ASKS: &[&str] = &[
            "text", "options", "pick", "why", "detail", "pictures", "run", "for_good", "request",
            "stage", "yes", "areas", "rule",
        ];
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.retain(|k, _| ASKS.contains(&k.as_str()));
        }
        v
    }
}

/// The highest number given to each kind of thing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Last {
    pub message: u64,
    pub request: u64,
    pub question: u64,
    pub change: u64,
    pub rule: u64,
    pub decision: u64,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// The most of one message that is kept, in bytes.
pub const MAX_TEXT: usize = 64 * 1024;

/// The numbers of what [`Whole::forget`] dropped.
#[derive(Debug, Default, PartialEq)]
pub struct Gone {
    pub requests: Vec<u64>,
    pub messages: Vec<u64>,
    pub questions: Vec<u64>,
    pub changes: Vec<u64>,
    pub rules: Vec<u64>,
    pub decisions: Vec<u64>,
}

/// A list with all that is on it. `M3`, `R12` and `Q7` are places in `messages`, `requests` and
/// `questions`, `C2`, `L1` and `D4` in `changes`, `rules` and `decisions`; a number is never given twice.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Whole {
    pub about: About,
    pub messages: BTreeMap<u64, Message>,
    pub requests: BTreeMap<u64, Request>,
    pub questions: BTreeMap<u64, Question>,
    /// What the assistant proposes about how it works, and what became of it.
    pub changes: BTreeMap<u64, Change>,
    pub rules: BTreeMap<u64, Rule>,
    /// What the assistant decided without asking.
    pub decisions: BTreeMap<u64, Decision>,
    pub last: Last,
}

impl Whole {
    /// Nothing stands on it, whatever it is called and however it was set up.
    pub fn has_nothing(&self) -> bool {
        let Whole {
            about: _,
            messages,
            requests,
            questions,
            changes,
            rules,
            decisions,
            last: _,
        } = self;
        let said = messages.is_empty() && requests.is_empty() && questions.is_empty();
        said && changes.is_empty() && rules.is_empty() && decisions.is_empty()
    }

    /// Keep something the owner said; its number, and whether it is new. One with a `key` that is
    /// there already is that one.
    pub fn hear(&mut self, said: Message) -> (u64, bool) {
        let same = |m: &Message| m.key.is_some() && m.key == said.key;
        if let Some((n, _)) = self.messages.iter().find(|(_, m)| same(m)) {
            return (*n, false);
        }
        self.last.message += 1;
        self.messages.insert(self.last.message, said);
        (self.last.message, true)
    }

    /// The parts of request `n`.
    pub fn parts(&self, n: u64) -> Vec<&Request> {
        let its = |r: &&Request| r.parent == Some(n);
        self.requests.values().filter(its).collect()
    }

    /// The stages that request `n` goes through, in their order.
    pub fn stages_of(&self, n: u64) -> Vec<&Stage> {
        let kind = self.requests.get(&n).and_then(|r| r.kind.as_deref());
        stages_for(&self.about.stages, kind)
    }

    /// The stage that request `n` stands at ([`stands_at`]).
    pub fn stage(&self, n: u64) -> Option<&Stage> {
        let r = self.requests.get(&n)?;
        stands_at(&self.about.stages, r, &self.parts(n))
    }

    /// Drop what is over: a request, with its parts, `requests` milliseconds after it closed; and
    /// `messages` milliseconds after it was sorted, or answered, a message or question that nothing left
    /// here comes from or is about.
    pub fn forget(&mut self, now: u64, requests: u64, messages: u64) -> Gone {
        let old = |at: Option<u64>, keep: u64| at.is_some_and(|at| now.saturating_sub(at) >= keep);
        let goes = |n: &u64, r: &Request| {
            old(r.closed_at, requests) && self.parts(*n).iter().all(|p| old(p.closed_at, requests))
        };
        // A part stays as long as what it is a part of.
        let over: Vec<u64> = (self.requests.iter())
            .filter(
                |(n, r)| match r.parent.and_then(|p| Some((p, self.requests.get(&p)?))) {
                    Some((p, whole)) => goes(&p, whole),
                    None => goes(n, r),
                },
            )
            .map(|(n, _)| *n)
            .collect();
        self.requests.retain(|n, _| !over.contains(n));
        let (changes, rules, decisions) = self.forget_decided(now, requests);
        let about = |n: &u64, q: &Question| {
            let its = q.request.is_some_and(|r| self.requests.contains_key(&r));
            its || self.requests.values().any(|r| r.answer == Some(*n))
        };
        let standing = self.standing();
        let ended = |q: &Question| q.settled_at.or(q.answer.as_ref().and(q.taken_at));
        let asked: Vec<u64> = (self.questions.iter())
            .filter(|(n, q)| !about(n, q) && old(ended(q), messages))
            .filter(|(n, _)| !standing.contains(&format!("Q{n}")))
            .map(|(n, _)| *n)
            .collect();
        self.questions.retain(|n, _| !asked.contains(n));
        let used: Vec<u64> = (self.requests.values().filter_map(|r| r.from))
            .chain(
                self.questions
                    .values()
                    .filter_map(|q| q.answer.as_ref()?.message),
            )
            .chain(
                self.changes
                    .values()
                    .filter_map(|c| c.verdict.as_ref()?.message),
            )
            .collect();
        let read: Vec<u64> = (self.messages.iter())
            .filter(|(n, m)| !used.contains(n) && old(m.sorted_at, messages))
            .map(|(n, _)| *n)
            .collect();
        self.messages.retain(|n, _| !read.contains(n));
        Gone {
            requests: over,
            messages: read,
            questions: asked,
            changes,
            rules,
            decisions,
        }
    }
}

/// The stages that are for a request of `kind`. One without a kind goes through all of them.
fn stages_for<'a>(stages: &'a [Stage], kind: Option<&str>) -> Vec<&'a Stage> {
    let its = |s: &&Stage| match kind {
        Some(k) if !s.kinds.is_empty() => s.kinds.iter().any(|x| x == k),
        _ => true,
    };
    stages.iter().filter(its).collect()
}

/// The stages of `r` that nothing has passed, in their order.
///
/// What only leads up to a later stage goes with it: a merged change isn't being built any more, and
/// one that a session was on, or that is a part of, doesn't wait to be begun. The owner's own stage
/// never goes that way, nor does one with a check: only its own check tells.
fn left<'a>(stages: &'a [Stage], r: &Request, parts: &[&Request]) -> Vec<&'a Stage> {
    let its = stages_for(stages, r.kind.as_deref());
    let far = its.iter().rposition(|s| r.passed.contains_key(&s.name));
    let begun = |r: &Request| r.begun_at.is_some() || !r.who.is_empty() || !r.passed.is_empty();
    let begun = begun(r) || parts.iter().any(|p| begun(p) || p.closed_at.is_some());
    let open = |(n, s): &(usize, &Stage)| {
        let goes_along = s.group != Group::Yours && s.check.is_none();
        let behind = goes_along && far.is_some_and(|far| *n < far);
        let waits = s.group == Group::Waiting && begun;
        !(r.passed.contains_key(&s.name) || behind || waits)
    };
    its.iter()
        .copied()
        .enumerate()
        .filter(open)
        .map(|(_, s)| s)
        .collect()
}

/// What is left of `r` itself. What one of its parts got past, it did for the whole, unless a session
/// is or was on the whole too: then that has work of its own. Nor does a yes to a part outweigh the
/// owner's no to the whole; and where the whole links something that a check is about, that check tells.
fn its_own<'a>(stages: &'a [Stage], r: &Request, parts: &[&Request]) -> Vec<&'a Stage> {
    let looked_at = |s: &Stage| {
        let check = s.check.as_deref();
        check.is_some_and(|c| r.links.iter().any(|l| checks::is_about(c, l)))
    };
    let past = |s: &Stage| {
        // One that was dropped got nowhere.
        parts.iter().filter(|p| !p.dropped).any(|p| {
            let named = |x: &&Stage| x.name == s.name;
            stages_for(stages, p.kind.as_deref()).iter().any(named)
                && !left(stages, p, &[]).iter().any(named)
        })
    };
    let mut own = left(stages, r, parts);
    let worked = r.begun_at.is_some() || !r.who.is_empty();
    own.retain(|s| worked || r.turned_down.contains(&s.name) || looked_at(s) || !past(s));
    own
}

/// The stage `r` stands at; `None` once it is closed, or has passed them all. With parts it stands
/// where the open one that is furthest back does, and never past a stage of its own.
pub fn stands_at<'a>(stages: &'a [Stage], r: &Request, parts: &[&Request]) -> Option<&'a Stage> {
    if r.closed_at.is_some() {
        return None;
    }
    let place = |s: &&Stage| stages.iter().position(|x| x.name == s.name);
    // Once one of them was begun, the whole is: a part that waits holds it at the first step after.
    let begun = !left(stages, r, parts)
        .iter()
        .any(|s| s.group == Group::Waiting);
    let mut its = stages_for(stages, r.kind.as_deref()).into_iter();
    let first = its.find(|s| s.group != Group::Waiting);
    let open = parts.iter().filter(|p| p.closed_at.is_none());
    // A part with nothing left only has to be closed.
    let back = open
        .filter_map(|p| left(stages, p, &[]).into_iter().next())
        .map(|s| match s.group {
            Group::Waiting if begun => first.unwrap_or(s),
            _ => s,
        });
    let own = its_own(stages, r, parts).into_iter().next();
    back.chain(own).min_by_key(place)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(name: &str, group: Group) -> Stage {
        Stage {
            name: name.into(),
            group,
            check: None,
            words: false,
            kinds: Vec::new(),
            area: None,
            more: Map::new(),
        }
    }

    fn stages() -> Vec<Stage> {
        vec![
            stage("asked", Group::Waiting),
            stage("building", Group::Moving),
            stage("your look", Group::Yours),
            stage("merged", Group::Moving),
            stage("out", Group::Done),
        ]
    }

    /// A request that these stages passed.
    fn request(passed: &[&str]) -> Request {
        let by = |s: &&str| {
            let p = Passed {
                by: By::Check,
                proof: "#1".into(),
                at: 1,
                question: None,
                message: None,
                about: None,
                decision: None,
                more: Map::new(),
            };
            (s.to_string(), p)
        };
        Request {
            title: "Paint it".into(),
            words: "paint it".into(),
            from: Some(1),
            answer: None,
            own: None,
            asked_at: 1,
            kind: None,
            parent: None,
            who: Vec::new(),
            begun_at: None,
            links: Vec::new(),
            line: String::new(),
            line_at: None,
            next: None,
            passed: passed.iter().map(by).collect(),
            waiting: BTreeMap::new(),
            turned_down: Vec::new(),
            live: None,
            fine: None,
            missing: None,
            closed_at: None,
            dropped: false,
            by_owner: false,
            told_at: None,
            note: None,
            different: None,
            more: Map::new(),
        }
    }

    fn at(r: &Request, parts: &[&Request]) -> String {
        stands_at(&stages(), r, parts).map_or("-".into(), |s| s.name.clone())
    }

    /// Each stage that the try-out had wrong, and the plain ones.
    #[test]
    fn a_stage_follows_from_what_passed() {
        let begun = |passed: &[&str]| Request {
            begun_at: Some(2),
            ..request(passed)
        };
        let closed = Request {
            closed_at: Some(3),
            ..request(&[])
        };
        let new = request(&[]);
        assert_eq!(at(&new, &[]), "asked");
        assert_eq!(at(&begun(&[]), &[]), "building", "its session is gone");
        assert_eq!(at(&request(&["building"]), &[]), "your look");
        assert_eq!(at(&request(&["your look", "merged"]), &[]), "out");
        assert_eq!(at(&request(&["merged"]), &[]), "your look", "never skipped");
        assert_eq!(at(&request(&["your look", "out"]), &[]), "-");
        assert_eq!(at(&closed, &[]), "-");
        let (a, b) = (begun(&["building"]), begun(&[]));
        assert_eq!(at(&new, &[&a, &b]), "building", "the one furthest back");
        assert_eq!(at(&new, &[&a, &closed]), "your look");
        assert_eq!(at(&new, &[&new, &a]), "building", "begun by a part");
        assert_eq!(at(&new, &[&new]), "asked");
        assert_eq!(at(&new, &[&closed]), "building", "a part that was dropped");
        let done = Request {
            closed_at: Some(3),
            ..request(&["building", "your look", "merged"])
        };
        assert_eq!(at(&new, &[&done]), "out");
        let on_it = Request {
            who: vec![Who {
                id: "s1".into(),
                name: "Shop".into(),
                more: Map::new(),
            }],
            ..request(&[])
        };
        assert_eq!(at(&on_it, &[&done]), "building", "a side job is done");
        assert_eq!(
            at(&begun(&[]), &[&done]),
            "building",
            "also once its session is gone"
        );
        let merged = request(&["building", "your look", "merged"]);
        assert_eq!(at(&merged, &[&new]), "building", "a new part");
    }

    /// Whatever passed a later stage says nothing about a check before it, another check neither.
    #[test]
    fn a_word_takes_no_check_along() {
        let mut all = stages();
        all[3].check = Some("pr-merged".into());
        let mut r = request(&["building", "your look", "out"]);
        let at = |r: &Request| stands_at(&all, r, &[]).map(|s| s.name.clone());
        for by in [By::Session, By::Words, By::Check, By::Owner] {
            r.passed.get_mut("out").unwrap().by = by;
            assert_eq!(at(&r).as_deref(), Some("merged"), "{by:?}");
        }
    }

    #[test]
    fn a_stage_is_only_for_its_kinds() {
        let mut all = stages();
        all[2].kinds = vec!["screen".into()];
        let of = |kind: &str| Request {
            kind: Some(kind.into()),
            ..request(&["building"])
        };
        let at = |r: &Request| stands_at(&all, r, &[]).unwrap().name.clone();
        assert_eq!(at(&of("screen")), "your look");
        assert_eq!(at(&of("fix")), "merged");
        assert_eq!(at(&request(&["building"])), "your look");
        // The look at the whole is its own, whatever its parts passed.
        let part = Request {
            kind: Some("fix".into()),
            ..request(&["merged"])
        };
        let mut closed = part.clone();
        closed.closed_at = Some(3);
        for p in [part, closed] {
            let whole = stands_at(&all, &of("screen"), &[&p]).unwrap();
            assert_eq!(whole.name, "your look");
        }
    }

    fn message(key: &str, sorted_at: Option<u64>) -> Message {
        Message {
            text: "paint it".into(),
            at: 1,
            source: Source::Typed,
            key: Some(key.into()),
            session: None,
            session_name: None,
            to: None,
            change: None,
            asked: None,
            picked: false,
            pictures: 0,
            about: None,
            seen_at: None,
            sorted_at,
            read_at: None,
            left_out: Vec::new(),
            more: Map::new(),
        }
    }

    #[test]
    fn what_is_said_is_kept_once_and_never_numbered_twice() {
        let mut l = Whole::default();
        assert_eq!(l.hear(message("a", Some(10))), (1, true));
        assert_eq!(l.hear(message("a", None)), (1, false));
        assert_eq!(l.hear(message("b", None)), (2, true));
        l.messages.remove(&2);
        assert_eq!(l.hear(message("c", None)), (3, true));
        let nameless = Message {
            key: None,
            ..message("", None)
        };
        assert_eq!(l.hear(nameless.clone()), (4, true));
        assert_eq!(l.hear(nameless), (5, true), "the owner may say it twice");
    }

    #[test]
    fn what_is_open_stays_and_the_rest_goes_in_its_time() {
        let closed = |at, parent, from| Request {
            closed_at: at,
            parent,
            from: Some(from),
            ..request(&[])
        };
        let mut l = Whole::default();
        for sorted in [Some(0), Some(0), Some(0), None, Some(95)] {
            l.hear(message(&l.last.message.to_string(), sorted));
        }
        // 1 has an open part, 3 closed long ago with its part, 5 lately.
        let all = [
            closed(Some(0), None, 1),
            closed(None, Some(1), 1),
            closed(Some(0), None, 2),
            closed(Some(0), Some(3), 2),
            closed(Some(90), None, 3),
        ];
        l.requests = (1..).zip(all).collect();
        let gone = l.forget(100, 50, 20);
        assert_eq!((gone.requests, gone.messages), (vec![3, 4], vec![2]));
        let left: Vec<_> = l.messages.keys().copied().collect();
        assert_eq!(left, [1, 3, 4, 5], "used, used, unsorted, sorted lately");
        // A part closed long ago waits for the whole.
        l.requests.get_mut(&2).unwrap().closed_at = Some(1);
        l.requests.get_mut(&1).unwrap().closed_at = Some(80);
        assert!(l.forget(100, 50, 20).requests.is_empty());
        assert_eq!(l.forget(130, 50, 20).requests, [1, 2]);
    }

    /// A server a version behind writes back what it doesn't know.
    #[test]
    fn unknown_fields_are_kept() {
        let mut v = serde_json::to_value(request(&["building"])).unwrap();
        v["mood"] = "good".into();
        v["passed"]["building"]["seen"] = 3.into();
        let r: Request = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(r).unwrap(), v);
    }
}
