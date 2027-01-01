//! How much an assistant decides by itself, and who says so: a [`Level`] for each [`Area`], the owner's
//! [`Rule`]s, what the assistant proposes about them ([`Change`]) and what it decided ([`Decision`]).
//!
//! Down is free, up is the owner's: a level rises, a rule holds and a stage changes only by
//! [`Whole::answer_change`], [`Whole::set_level`] and [`Whole::add_rule`], which the server calls for a
//! joined view's token and nothing else. What the assistant can call only lowers, proposes, or decides
//! within what is there.
//!
//! A script comes with the step that goes by it, so that one yes is to all of it: it goes by that step's
//! name, and is there only as long as the step goes by it.
//!
//! The server checks what the assistant says a decision falls under, not the deed itself. So each
//! decision names its areas, the owner sees them, and what they undo takes the level down.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::checks::{reads_with, Fact};
use super::reading::Reading;
use super::work::{
    note, number, refuse, short, some, uncovered, words, Done, MAX_LABEL, MAX_LINE, MAX_TITLE,
};
use super::{By, Group, Message, Question, Running, Source, Stage, Who, Whole};

const HOUR: u64 = 3600 * 1000;
const DAY: u64 = 24 * HOUR;
/// How long what can't be undone is announced before it is done.
pub const NOTICE: u64 = DAY;
/// How long after that it may still be done, without being announced anew.
const NOTICE_HOLDS: u64 = 7 * DAY;
/// The days that a limit on spending is for, and that decisions are counted over.
pub const MONTH: u64 = 30 * DAY;
/// Plain yeses in a row before a change may be proposed for them.
const IN_A_ROW: usize = 3;
/// Levels and rules proposed in a day, at most.
const A_DAY: usize = 2;
const MAX_EXAMPLES: usize = 3;
const MAX_STAGES: usize = 12;
/// Characters of a rule in the owner's own words.
const MAX_RULE: usize = 300;
const MAX_RULES: usize = 50;
const MAX_SCRIPT: usize = 8000;
/// Changes of a level that are remembered, beside the last one of each area.
const MAX_MOVES: usize = 100;

/// What an assistant's decisions fall under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    Merge,
    Release,
    Look,
    Start,
    Cleanup,
    Money,
    Irreversible,
}

/// How much of an area the assistant decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Nothing: it asks.
    Ask,
    /// What [`Area::does`] says; it asks about the rest.
    Some,
    All,
}

impl Level {
    pub const ALL: [Level; 3] = [Level::Ask, Level::Some, Level::All];

    pub fn id(self) -> &'static str {
        match self {
            Level::Ask => "ask",
            Level::Some => "some",
            Level::All => "all",
        }
    }

    /// As people see it.
    pub fn name(self) -> &'static str {
        match self {
            Level::Ask => "ask me",
            Level::Some => "ask about some",
            Level::All => "don't ask",
        }
    }
}

impl Area {
    pub const ALL: [Area; 7] = [
        Area::Merge,
        Area::Release,
        Area::Look,
        Area::Start,
        Area::Cleanup,
        Area::Money,
        Area::Irreversible,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Area::Merge => "merge",
            Area::Release => "release",
            Area::Look => "look",
            Area::Start => "start",
            Area::Cleanup => "cleanup",
            Area::Money => "money",
            Area::Irreversible => "irreversible",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Area::Merge => "Merging",
            Area::Release => "Releases",
            Area::Look => "Visible changes",
            Area::Start => "Starting work",
            Area::Cleanup => "Cleaning up",
            Area::Money => "Spending money",
            Area::Irreversible => "Can't be undone",
        }
    }

    /// Where it starts for everybody.
    fn start(self) -> Level {
        match self {
            Area::Cleanup => Level::Some,
            _ => Level::Ask,
        }
    }

    /// What the assistant does at `level`, as the owner reads it before they say yes; `None`: that
    /// level isn't offered.
    pub fn does(self, level: Level) -> Option<&'static str> {
        use Level::*;
        Option::Some(match (self, level) {
            (Area::Merge, Ask) => "It asks you before every merge.",
            (Area::Merge, Some) => {
                "It merges fixes once all checks are green, and tells you. Anything else it still asks you \
                 about."
            }
            (Area::Merge, All) => {
                "It merges everything once all checks are green and another session has reviewed it, and \
                 tells you."
            }
            (Area::Release, Ask) => "It asks you before every release.",
            (Area::Release, Some) => {
                "It releases fixes once all checks are green, and tells you. Anything new it still asks \
                 you about."
            }
            (Area::Release, All) => {
                "It makes every release once all checks are green, and tells you."
            }
            (Area::Look, Ask) => "It shows you pictures first, also for a fix.",
            (Area::Look, Some) => {
                "It goes ahead with what matches pictures you approved. Anything else it still shows you \
                 first."
            }
            (Area::Look, All) => "It goes ahead, and shows you the pictures afterwards.",
            (Area::Start, Ask) => {
                "What it finds waits for you. What you ask for starts at once."
            }
            (Area::Start, Some) => {
                "It starts fixes it finds. Anything else it finds waits for you."
            }
            (Area::Start, All) => "It starts whatever it finds.",
            (Area::Cleanup, Ask) => "It asks you before it removes any session.",
            (Area::Cleanup, Some) => "It removes its own finished sessions, never yours.",
            (Area::Cleanup, All) => "It removes finished sessions, also ones you started.",
            (Area::Money, Ask) => "It asks you before it spends anything beyond your Claude plan.",
            (Area::Money, All) => "It spends up to the limit you set for 30 days, and tells you.",
            (Area::Irreversible, Ask) => {
                "It asks you before each thing that can't be undone, such as deleting data."
            }
            (Area::Irreversible, All) => {
                "It says first what it will do, and does it a day later unless you say no."
            }
            (Area::Money | Area::Irreversible, Some) => return None,
        })
    }

    /// The same in a few words, for a row.
    pub fn brief(self, level: Level) -> Option<&'static str> {
        use Level::*;
        Option::Some(match (self, level) {
            (Area::Merge, Ask) => "before every merge",
            (Area::Merge, Some) => "merges fixes, once all checks are green",
            (Area::Merge, All) => "merges everything, once checked and reviewed",
            (Area::Release, Ask) => "before every release",
            (Area::Release, Some) => "releases fixes, once all checks are green",
            (Area::Release, All) => "makes every release, once all checks are green",
            (Area::Look, Ask) => "shows you pictures first, also for a fix",
            (Area::Look, Some) => "asks unless it matches approved pictures",
            (Area::Look, All) => "shows you the pictures afterwards",
            (Area::Start, Ask) => "what it finds waits for you",
            (Area::Start, Some) => "starts fixes it finds",
            (Area::Start, All) => "starts whatever it finds",
            (Area::Cleanup, Ask) => "before it removes any session",
            (Area::Cleanup, Some) => "removes its own finished sessions",
            (Area::Cleanup, All) => "removes finished sessions, also yours",
            (Area::Money, Ask) => "anything beyond your Claude plan",
            (Area::Money, All) => "up to the limit you set",
            (Area::Irreversible, Ask) => "before it deletes data or the like",
            (Area::Irreversible, All) => "says it a day before, and waits for a no",
            (Area::Money | Area::Irreversible, Some) => return None,
        })
    }

    /// The same as what changes for the owner once they set it, after "from now on".
    pub fn from_now(self, level: Level) -> Option<&'static str> {
        use Level::*;
        Option::Some(match (self, level) {
            (Area::Merge, Ask) => "it asks you before every merge",
            (Area::Merge, Some) => "it merges fixes without asking you",
            (Area::Merge, All) => "it merges everything without asking you",
            (Area::Release, Ask) => "it asks you before every release",
            (Area::Release, Some) => "it releases fixes without asking you",
            (Area::Release, All) => "it makes every release without asking you",
            (Area::Look, Ask) => "it shows you pictures first, also for a fix",
            (Area::Look, Some) => "it asks only about what differs from approved pictures",
            (Area::Look, All) => "it goes ahead and shows you the pictures afterwards",
            (Area::Start, Ask) => "what it finds waits for you",
            (Area::Start, Some) => "it starts fixes it finds without asking you",
            (Area::Start, All) => "it starts whatever it finds without asking you",
            (Area::Cleanup, Ask) => "it asks you before it removes any session",
            (Area::Cleanup, Some) => "it removes its own finished sessions without asking you",
            (Area::Cleanup, All) => "it removes finished sessions, also yours, without asking you",
            (Area::Money, Ask) => "it asks you before it spends anything beyond your Claude plan",
            (Area::Money, All) => "it spends up to your limit without asking you",
            (Area::Irreversible, Ask) => "it asks you before each thing that can't be undone",
            (Area::Irreversible, All) => {
                "it does such things a day after it said so, unless you say no"
            }
            (Area::Money | Area::Irreversible, Some) => return None,
        })
    }

    /// What the words of its levels mean, and what holds at each of them; `None`: they say it all.
    pub fn note(self) -> Option<&'static str> {
        Some(match self {
            Area::Merge => {
                "A fix repairs what is broken and adds or changes nothing else. What the repository itself \
                 demands, such as a review by somebody else, always holds."
            }
            Area::Release | Area::Start => {
                "A fix repairs what is broken and adds or changes nothing else."
            }
            Area::Cleanup => {
                "Removing takes a session off your list, with the copy of the code it made for itself, \
                 never your own folder. One with work that isn't pushed stays."
            }
            Area::Look | Area::Money | Area::Irreversible => return None,
        })
    }

    /// The highest level below `level` that is offered.
    pub fn below(self, level: Level) -> Level {
        let lower = |l: &Level| *l < level && self.does(*l).is_some();
        let all = Level::ALL.into_iter().rev();
        all.clone().find(lower).unwrap_or(Level::Ask)
    }

    fn of(id: &str) -> Option<Area> {
        Area::ALL.into_iter().find(|a| a.id() == id.trim())
    }
}

/// An amount in the owner's money: `50 €`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sum {
    pub amount: u64,
    pub unit: String,
}

impl std::fmt::Display for Sum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.amount, self.unit)
    }
}

impl Sum {
    /// `50 €`, `$50` or `50 EUR`: whole numbers only.
    pub fn read(text: &str) -> Done<Sum> {
        let wrong = || {
            format!(
                "{:?} is no amount: a whole number and the currency, such as 50 €",
                text.trim()
            )
        };
        let text: String = text.split_whitespace().collect();
        let digit = |c: char| c.is_ascii_digit();
        let from = text.find(digit).ok_or_else(wrong)?;
        let rest = &text[from..];
        let to = rest.find(|c| !digit(c)).unwrap_or(rest.len());
        let unit = format!("{}{}", &text[..from], &rest[to..]).to_uppercase();
        let currency = |c: char| c.is_alphabetic() || "$€£¥₹₩₽₺₴₪₫฿₱".contains(c);
        let fine = (1..=4).contains(&unit.chars().count()) && unit.chars().all(currency);
        match rest[..to].parse() {
            Ok(amount) if fine => Ok(Sum { amount, unit }),
            _ => Err(wrong()),
        }
    }
}

/// Who changed a level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mover {
    /// The owner, unasked.
    Owner,
    /// Their yes to what the assistant proposed.
    Yes,
    /// They took a decision back.
    Undone,
    /// They chose against the assistant's pick.
    Against,
    /// The assistant, which can only lower one.
    Assistant,
}

/// A change of an area's level.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Moved {
    pub area: Area,
    pub from: Level,
    pub to: Level,
    pub at: u64,
    pub by: Mover,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// For money: the most in [`MONTH`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<Sum>,
    /// The change, decision or question that it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<u64>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// A script that tells whether a stage passed, as the owner approved it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub does: String,
    pub script: String,
    /// SHA-256 of the script: what is run has to be just this.
    pub digest: String,
    pub since: u64,
    pub change: u64,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// How the assistant is to decide in an area. It never lifts a level.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub area: Area,
    pub text: String,
    pub since: u64,
    /// The change that the owner said yes to; without one these are their own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    /// It ended because they took back this decision made by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undone: Option<u64>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// What a change is about. Unlike the rest of a list this and what is in it takes no field that it
/// doesn't know: a yes would go to something that nobody was shown.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum What {
    Level {
        area: Area,
        from: Level,
        to: Level,
        /// What the assistant does at both ([`Area::does`]).
        today: String,
        then: String,
    },
    Rule {
        area: Area,
        /// The level, which stays.
        level: Level,
        /// How it is without the rule.
        today: String,
        text: String,
    },
    /// All stages, in place of those before.
    Stages {
        before: Vec<Stage>,
        stages: Vec<Stage>,
    },
    /// A script that tells from then on whether a step is done.
    Check {
        /// What it goes by: the step's name.
        name: String,
        /// The step. One from before a change named it can have no yes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<String>,
        does: String,
        script: String,
        /// The step's script today, which it takes the place of. Without one a session's word is enough.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
    },
}

/// One of the owner's past answers, with what would have happened instead.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Example {
    pub question: u64,
    pub text: String,
    pub said: String,
    /// Milliseconds until they answered.
    pub after: u64,
    /// A yes to what the assistant would have done, and no more.
    pub plain: bool,
    pub would: String,
}

/// The owner's answers that a change follows from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Counted {
    pub answers: usize,
    pub plain: usize,
    /// For a rule: their other answers in the area, which the assistant says it isn't about.
    #[serde(default, skip_serializing_if = "none_of_them")]
    pub others: usize,
}

fn is_zero<N: Default + PartialEq>(n: &N) -> bool {
    *n == N::default()
}

fn none_of_them(n: &usize) -> bool {
    *n == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Said {
    Yes,
    No,
    /// No, and it isn't to be proposed again.
    Never,
    Words,
}

/// The owner's answer to a change. Only a joined view gives one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub said: Said,
    /// The message that their own words are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<u64>,
    pub at: u64,
    /// SHA-256 of what the view showed ([`Change::asks`]).
    pub digest: String,
    /// The view it was pressed in.
    pub view: String,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// Something about how the assistant works that it proposes. What it says never changes: a yes is to
/// these words and no others.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub what: What,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<Example>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted: Option<Counted>,
    /// The owner's own words that it follows, and the message they are in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said_in: Option<u64>,
    /// The session that wrote it, as the assistant says. Without one it did itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Who>,
    /// The one about the same thing that it came after, which the owner hadn't answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows: Option<u64>,
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// For a script: what an automatic check found in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<Reading>,
    /// How often a model was asked about it, or [`u8::MAX`] once that is over, and when it last was.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub read_tries: u8,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub read_tried_at: u64,
    /// When the assistant got the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<u64>,
    /// When and why it was over without an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled: Option<String>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

impl Change {
    /// Whether it waits for the owner.
    pub fn open(&self) -> bool {
        self.verdict.is_none() && self.settled_at.is_none()
    }

    /// All of it that a yes is to. A view says with an answer that it showed just this.
    pub fn asks(&self) -> Value {
        const ASKS: &[&str] = &[
            "what", "why", "examples", "counted", "said", "said_in", "reading",
        ];
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.retain(|k, _| ASKS.contains(&k.as_str()));
        }
        v
    }

    fn digest(&self) -> String {
        crate::release::sha256_hex(self.asks().to_string().as_bytes())
    }

    /// The area whose level it would change.
    fn raises(&self) -> Option<Area> {
        match self.what {
            What::Level { area, .. } => Some(area),
            _ => None,
        }
    }

    /// The area whose level it shows.
    pub fn area(&self) -> Option<Area> {
        match self.what {
            What::Level { area, .. } | What::Rule { area, .. } => Some(area),
            _ => None,
        }
    }
}

/// Something the assistant decided for the owner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    /// What was done, or for one that is announced, what will be.
    pub what: String,
    pub why: String,
    /// What it falls under, each with the level that it needs.
    pub areas: BTreeMap<Area, Level>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<u64>,
    /// The stage of the owner's that it passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// How it can be taken back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<Sum>,
    pub at: u64,
    /// For what can't be undone: not before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<u64>,
    /// When the assistant was let do it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone_at: Option<u64>,
    /// When the owner took it back, or said no to one that was announced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undone_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told_at: Option<u64>,
    /// When and why one that was announced came to nothing without the owner's no.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<String>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

impl Decision {
    /// Whether it is announced, and may still be done.
    pub fn waits(&self, now: u64) -> bool {
        let over = self.not_before.is_none_or(|at| now > at + NOTICE_HOLDS);
        let ended = self.gone_at.or(self.undone_at).or(self.off_at);
        ended.is_none() && !over
    }
}

/// A change as the assistant proposes it: one of `level`, `rule`, `stages` and `check`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Propose {
    pub level: Option<NewLevel>,
    pub rule: Option<NewRule>,
    pub stages: Option<Vec<NewStage>>,
    pub check: Option<NewCheck>,
    pub why: String,
    pub examples: Vec<NewExample>,
    /// For a rule: the questions whose answers show it.
    pub answers: Vec<String>,
    /// For what the owner asked for: the message, and their words in it.
    pub said_in: Option<String>,
    pub said: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewLevel {
    pub area: String,
    pub to: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRule {
    pub area: String,
    pub text: String,
    pub today: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewStage {
    pub name: String,
    pub group: Group,
    #[serde(default)]
    pub words: bool,
    #[serde(default)]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub area: Option<String>,
    /// One of pooltime's own checks ([`Fact`]), or the stage's own name for the script that it has.
    #[serde(default)]
    pub check: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewCheck {
    pub step: String,
    pub does: String,
    pub script: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewExample {
    pub question: String,
    pub would: String,
}

/// A decision as the assistant names it, before it does it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Decide {
    pub what: String,
    pub why: String,
    pub areas: BTreeMap<String, String>,
    pub rule: Option<String>,
    pub request: Option<String>,
    pub stage: Option<String>,
    pub undo: Option<String>,
    pub cost: Option<String>,
}

/// `text` as `what`, on one line, with nothing in it that the owner wouldn't see.
pub(super) fn seen(what: &str, text: &str, max: usize) -> Done<String> {
    let hidden = |c: char| c.is_control() || crate::fleet::proto::hides(c);
    let one = short(what, text, max)?;
    match one.contains(hidden) {
        true => refuse(format!("{what} has characters in it that don't show")),
        false => Ok(one),
    }
}

fn area(id: &str) -> Done<Area> {
    Area::of(id).ok_or_else(|| {
        let all = Area::ALL.map(Area::id).join(", ");
        format!(
            "there is no area {:?}, and what falls under none is the owner's: ask with list_ask. The \
             areas are: {all}",
            id.trim()
        )
    })
}

/// `id` as a level of `area` at which the assistant decides something.
fn level(area: Area, id: &str) -> Done<Level> {
    let its = |l: &Level| *l != Level::Ask && area.does(*l).is_some();
    let mut offered = Level::ALL.into_iter().filter(its);
    offered
        .clone()
        .find(|l| l.id() == id.trim())
        .ok_or_else(|| {
            let first = offered.next().map_or("all", Level::id);
            let either = match first {
                "some" => "some or all",
                only => only,
            };
            format!(
                "say for {} from which level on it is yours: {either}, not {:?}",
                area.id(),
                id.trim()
            )
        })
}

/// Areas as the assistant names them, each with the level that something needs.
pub fn named_areas(named: &BTreeMap<String, String>) -> Done<BTreeMap<Area, Level>> {
    let one = |(a, l): (&String, &String)| {
        let a = area(a)?;
        Ok((a, level(a, l)?))
    };
    named.iter().map(one).collect()
}

impl Whole {
    /// The level that `area` is at.
    pub fn level(&self, area: Area) -> Level {
        self.moved(area).map_or(area.start(), |m| m.to)
    }

    /// The last change of `area`'s level.
    pub fn moved(&self, area: Area) -> Option<&Moved> {
        self.about.moves.iter().rev().find(|m| m.area == area)
    }

    /// What may be spent in [`MONTH`]; `None`: nothing.
    pub fn limit(&self) -> Option<&Sum> {
        let m = self.moved(Area::Money)?;
        m.limit.as_ref().filter(|_| m.to == Level::All)
    }

    /// The rules that hold, for `area` or all.
    pub fn rules_of(&self, area: Option<Area>) -> impl Iterator<Item = (u64, &Rule)> {
        let its = move |r: &Rule| r.ended_at.is_none() && area.is_none_or(|a| r.area == a);
        let all = self.rules.iter().map(|(n, r)| (*n, r));
        all.filter(move |(_, r)| its(r))
    }

    pub(super) fn live_rule(&self, name: &str) -> Done<u64> {
        let n = number('L', name)?;
        match self.rules.get(&n) {
            Some(r) if r.ended_at.is_none() => Ok(n),
            Some(_) => refuse(format!("L{n} is no rule any more")),
            None => refuse(format!("there is no L{n}")),
        }
    }

    /// Put an area at a level. The caller has seen to it that whoever does so may.
    pub(super) fn move_level(&mut self, m: Moved) {
        let (area, at) = (m.area, m.at);
        let is = self.level(area);
        if m.to == is && (area != Area::Money || self.limit() == m.limit.as_ref()) {
            return;
        }
        self.about.moves.push(Moved { from: is, ..m });
        while self.about.moves.len() > MAX_MOVES {
            let moves = &self.about.moves;
            let old = |(i, m): (usize, &Moved)| moves[i + 1..].iter().any(|x| x.area == m.area);
            let Some(i) = moves.iter().enumerate().position(old) else {
                break;
            };
            self.about.moves.remove(i);
        }
        // What was proposed or announced on the level before is over.
        for c in self.changes.values_mut() {
            if c.open() && c.area() == Some(area) {
                c.settled_at = Some(at);
                c.settled = Some(LEVEL_CHANGED.into());
            }
        }
        let now = self.level(area);
        for d in self.decisions.values_mut() {
            if d.waits(at) && d.areas.get(&area).is_some_and(|need| *need > now) {
                d.off_at = Some(at);
                d.off = Some(format!("the level of {} was lowered since", area.id()));
            }
        }
    }

    /// Lower each of `areas` that is at the level given for it or above, to the next one below that.
    fn lower_below(&mut self, areas: &BTreeMap<Area, Level>, because: Moved) {
        for (area, need) in areas {
            let from = self.level(*area);
            if from >= *need {
                let to = area.below(*need);
                self.move_level(Moved {
                    area: *area,
                    from,
                    to,
                    ..because.clone()
                });
            }
        }
    }

    /// The owner sets a level themselves. To raise one, `does` has to be what it would let the
    /// assistant do, as they were shown it, and `from` the level it is at.
    pub fn set_level(
        &mut self,
        area: Area,
        to: Level,
        shown: Option<(Level, &str)>,
        limit: Option<&str>,
        now: u64,
    ) -> Done {
        let Some(does) = area.does(to) else {
            return refuse(format!("{} has no such level", area.name()));
        };
        let limit = match (area, to) {
            (Area::Money, Level::All) => Some(Sum::read(limit.unwrap_or_default())?),
            _ if limit.is_some() => return refuse("only spending money has a limit"),
            _ => None,
        };
        let from = self.level(area);
        let same = to == from && limit.as_ref() == self.limit().filter(|_| area == Area::Money);
        let up = to > from || limit.is_some();
        if up && !same && shown != Some((from, does)) {
            return refuse("that isn't just what you were shown: look at it again");
        }
        self.move_level(Moved {
            area,
            from,
            to,
            at: now,
            by: Mover::Owner,
            why: String::new(),
            limit,
            change: None,
            decision: None,
            question: None,
            more: Map::new(),
        });
        Ok(())
    }

    /// The assistant asks more than it has to: nobody has to agree to that.
    pub fn lower(&mut self, id: &str, to: &str, why: &str, now: u64) -> Done<Area> {
        let area = area(id)?;
        let to = Level::ALL.into_iter().find(|l| l.id() == to.trim());
        let Some(to) = to.filter(|l| area.does(*l).is_some()) else {
            return refuse(format!("{} has no such level", area.id()));
        };
        let from = self.level(area);
        if to >= from {
            return refuse(format!(
                "{} is at {} already, and only the owner raises it: propose that with list_propose",
                area.id(),
                from.id()
            ));
        }
        let why = seen("`why`", why, MAX_LINE)?;
        self.move_level(Moved {
            area,
            from,
            to,
            at: now,
            by: Mover::Assistant,
            why,
            limit: None,
            change: None,
            decision: None,
            question: None,
            more: Map::new(),
        });
        Ok(area)
    }

    /// A rule in the owner's own words.
    pub fn add_rule(&mut self, area: Area, text: &str, now: u64) -> Done<u64> {
        let text = seen("a rule", text, MAX_RULE)?;
        let same = |(_, r): &(u64, &Rule)| r.text == text;
        if let Some((n, _)) = self.rules_of(Some(area)).find(same) {
            return Ok(n);
        }
        self.new_rule(area, text, None, now)
    }

    fn new_rule(&mut self, area: Area, text: String, change: Option<u64>, now: u64) -> Done<u64> {
        if self.rules_of(None).count() >= MAX_RULES {
            return refuse(format!("at most {MAX_RULES} rules: remove one first"));
        }
        self.last.rule += 1;
        let rule = Rule {
            area,
            text,
            since: now,
            change,
            ended_at: None,
            undone: None,
            more: Map::new(),
        };
        self.rules.insert(self.last.rule, rule);
        Ok(self.last.rule)
    }

    /// The owner removes rule `n`.
    pub fn end_rule(&mut self, n: u64, now: u64) -> Done {
        match self.rules.get_mut(&n) {
            None => refuse(format!("there is no L{n}")),
            Some(r) => {
                r.ended_at.get_or_insert(now);
                Ok(())
            }
        }
    }

    /// What a yes to question `q` is about, as it is kept with it: what the assistant `named`, the area
    /// of the `stage` it passes, and that it is `for_good`, each with the level it takes.
    pub(super) fn leave_for(
        &self,
        mut named: BTreeMap<Area, Level>,
        stage: Option<&str>,
        for_good: bool,
    ) -> BTreeMap<Area, Level> {
        let stage = stage.and_then(|s| self.about.stages.iter().find(|x| x.name == s));
        if let Some(a) = stage.and_then(|s| s.area) {
            let mut offered = Level::ALL.into_iter().skip(1);
            let first = offered.find(|l| a.does(*l).is_some());
            named.entry(a).or_insert(first.unwrap_or(Level::All));
        }
        if for_good {
            named.insert(Area::Irreversible, Level::All);
        }
        named
    }

    /// The owner's answers in `area` since its level last changed or they last said no to a change of
    /// it, in their order. Only what they pressed counts.
    fn answers_in(&self, area: Area) -> Vec<(u64, &Question)> {
        let no = |c: &Change| {
            let v = c.verdict.as_ref().filter(|v| v.said != Said::Yes)?;
            (c.raises() == Some(area)).then_some(v.at)
        };
        let since = self.changes.values().filter_map(no);
        let since = since.chain(self.moved(area).map(|m| m.at)).max();
        let its = |q: &Question| {
            let a = q.answer.as_ref()?;
            let fits = a.source == Source::Pressed && q.areas.contains_key(&area);
            (fits && since.is_none_or(|s| a.at > s)).then_some(a.at)
        };
        let all = self.questions.iter();
        let mut all: Vec<_> = all.filter_map(|(n, q)| Some((its(q)?, *n, q))).collect();
        all.sort_by_key(|(at, n, _)| (*at, *n));
        all.into_iter().map(|(_, n, q)| (n, q)).collect()
    }

    /// What `examples` and `answers` show for a change, or why they don't.
    fn evidence(
        &self,
        answers: &[(u64, &Question)],
        examples: &[NewExample],
    ) -> Done<(Vec<Example>, Counted)> {
        let last = answers.iter().rev().take(IN_A_ROW);
        if answers.len() < IN_A_ROW || !last.clone().all(|(_, q)| plain(q)) {
            return refuse(format!(
                "their answers don't show it yet: the last {IN_A_ROW} about it, since the area's level last \
                 changed or they said no, have to be a yes to your pick and nothing more (name the area \
                 with `areas` when you ask, at the level that you propose)"
            ));
        }
        if examples.is_empty() || examples.len() > MAX_EXAMPLES {
            return refuse(format!(
                "give 1 to {MAX_EXAMPLES} of their answers as `examples`, each with what you would have \
                 done instead of asking"
            ));
        }
        let mut shown: Vec<Example> = Vec::new();
        for e in examples {
            let n = number('Q', &e.question)?;
            let Some((_, q)) = answers.iter().find(|(m, _)| *m == n) else {
                return refuse(format!(
                    "Q{n} is none of the answers that this follows from"
                ));
            };
            if shown.iter().any(|x| x.question == n) {
                return refuse(format!("Q{n} is an example twice"));
            }
            shown.push(Example {
                question: n,
                text: q.text.clone(),
                said: self.answered(q).unwrap_or_default(),
                after: q.answer.as_ref().map_or(0, |a| a.at.saturating_sub(q.at)),
                plain: plain(q),
                would: seen("`would`", &e.would, MAX_LABEL)?,
            });
        }
        let other = answers.iter().rev().find(|(_, q)| !plain(q));
        if let Some((n, _)) = other.filter(|_| shown.iter().all(|e| e.plain)) {
            return refuse(format!(
                "they didn't always just say yes: show Q{n} as an example too, or another like it"
            ));
        }
        let counted = Counted {
            answers: answers.len(),
            plain: answers.iter().filter(|(_, q)| plain(q)).count(),
            others: 0,
        };
        Ok((shown, counted))
    }

    /// Propose a change of how the assistant works. Nothing of it holds before the owner's yes.
    pub fn propose(&mut self, p: Propose, now: u64) -> Done<u64> {
        let why = seen("`why`", &p.why, 2 * MAX_LINE)?;
        let (mut examples, mut counted) = (Vec::new(), None);
        let (mut said, mut said_in) = (None, None);
        // When they asked for it, where they did.
        let mut asked = None;
        if p.level.is_none() {
            match (p.said_in.as_deref(), p.said.as_deref()) {
                (Some(m), Some(quote)) => {
                    let (n, quote) = self.asked_for(m, quote)?;
                    asked = Some(self.messages[&n].at);
                    (said_in, said) = (Some(n), Some(quote));
                }
                (None, None) => {}
                _ => return refuse("`said_in` and `said` go together"),
            }
        }
        let what = match (&p.level, &p.rule, &p.stages, &p.check) {
            (Some(l), None, None, None) => {
                let what = self.level_change(l)?;
                let area = area(&l.area)?;
                let to = level(area, &l.to)?;
                let mut all = self.answers_in(area);
                // Of what the new level doesn't reach, no answer says anything about it.
                all.retain(|(_, q)| q.areas[&area] <= to);
                let reach = |(_, q): &&(u64, &Question)| q.areas[&area] == to;
                let last = all.iter().rev().filter(reach).take(IN_A_ROW);
                if last.clone().count() < IN_A_ROW || !last.clone().all(|(_, q)| plain(q)) {
                    return refuse(format!(
                        "their answers don't show it yet: the last {IN_A_ROW} about what only {:?} would \
                         let you do, since the level last changed or they said no, have to be a yes to \
                         your pick and nothing more",
                        to.id()
                    ));
                }
                let (e, c) = self.evidence(&all, &p.examples)?;
                (examples, counted) = (e, Some(c));
                what
            }
            (None, Some(r), None, None) => {
                let what = self.rule_change(r)?;
                let area = area(&r.area)?;
                if said.is_none() {
                    let mut from = Vec::new();
                    for q in &p.answers {
                        let n = number('Q', q)?;
                        let its = self.answers_in(area).into_iter().find(|(m, _)| *m == n);
                        from.push(its.ok_or_else(|| {
                            format!("Q{n} is no answer of theirs in that area that counts now")
                        })?);
                    }
                    from.sort_by_key(|(n, q)| (q.answer.as_ref().map(|a| a.at), *n));
                    from.dedup_by_key(|(n, _)| *n);
                    let (e, mut c) = self.evidence(&from, &p.examples)?;
                    c.others = self.answers_in(area).len() - from.len();
                    (examples, counted) = (e, Some(c));
                }
                what
            }
            (None, None, Some(s), None) => self.stages_change(s)?,
            (None, None, None, Some(c)) => self.check_change(c)?,
            _ => return refuse("propose one thing: `level`, `rule`, `stages` or `check`"),
        };
        self.is_new(&what, asked)?;
        if matches!(what, What::Level { .. } | What::Rule { .. }) {
            let lately = |c: &&Change| {
                let its = matches!(c.what, What::Level { .. } | What::Rule { .. });
                its && now.saturating_sub(c.at) < DAY
            };
            if self.changes.values().filter(lately).count() >= A_DAY {
                return refuse(format!(
                    "at most {A_DAY} of these a day: propose it tomorrow"
                ));
            }
        }
        let change = Change {
            what,
            why,
            examples,
            counted,
            said,
            said_in,
            by: None,
            follows: None,
            at: now,
            verdict: None,
            reading: None,
            read_tries: 0,
            read_tried_at: 0,
            taken_at: None,
            settled_at: None,
            settled: None,
            more: Map::new(),
        };
        Ok(self.put_forward(change))
    }

    /// Refused while the same waits for the owner already, or when they never want it proposed again: for
    /// a script that is any for its step, for stages those of the same names. `asked`: when they asked
    /// for it themselves, which counts after such a no.
    pub(super) fn is_new(&self, what: &What, asked: Option<u64>) -> Done {
        for (n, c) in &self.changes {
            let same = same(&c.what, what);
            if c.open() && same {
                return refuse(format!(
                    "C{n} waits for them already: take it back with list_settle to propose another"
                ));
            }
            let never = self.answer_to(*n).filter(|v| v.said == Said::Never);
            if !never.is_some_and(|v| asked.is_none_or(|at| at <= v.at)) {
                continue;
            }
            if same && !matches!(what, What::Level { .. })
                || higher(&c.what, what)
                || never_again(&c.what, what)
            {
                let or = match what {
                    What::Stages { .. } | What::Check { .. } => {
                        ", unless they ask for it: then name the message in `said_in` and `said`"
                    }
                    _ => "",
                };
                return refuse(format!("they don't want that proposed again (C{n}){or}"));
            }
        }
        Ok(())
    }

    /// What they said to change `n`, or to the last that took its place while it waited. What the
    /// assistant took back itself they said nothing to.
    fn answer_to(&self, n: u64) -> Option<&Verdict> {
        let mut last = n;
        while self.changes.get(&last)?.verdict.is_none() {
            let settled = self.changes[&last].settled.as_deref();
            if settled.is_some_and(|why| ![REPLACED, LEVEL_CHANGED, STEPS_CHANGED].contains(&why)) {
                return None;
            }
            let mut later = self.changes.range(last + 1..);
            last = *later.find(|(_, c)| c.follows == Some(last))?.0;
        }
        self.changes.get(&last)?.verdict.as_ref()
    }

    /// Lay `change` before the owner; its number. Another script for the same step, or other stages, that
    /// still wait give way to it.
    pub(super) fn put_forward(&mut self, mut change: Change) -> u64 {
        self.read_at_once(&mut change);
        let its = |c: &&mut Change| c.verdict.is_none() && in_place_of(&c.what, &change.what);
        let mut last = self.changes.iter_mut().rev();
        if let Some((n, was)) = last.find(|(_, c)| its(c)) {
            change.follows = Some(*n);
            if was.open() {
                was.settled_at = Some(change.at);
                was.settled = Some(REPLACED.into());
            }
        }
        self.last.change += 1;
        self.changes.insert(self.last.change, change);
        self.last.change
    }

    fn level_change(&self, l: &NewLevel) -> Done<What> {
        let area = area(&l.area)?;
        never_suggested(area)?;
        let (from, to) = (self.level(area), level(area, &l.to)?);
        if to <= from {
            return refuse(format!(
                "{} is at {} already; list_lower lowers it",
                area.id(),
                from.id()
            ));
        }
        let does = |l| area.does(l).unwrap_or_default().to_owned();
        Ok(What::Level {
            area,
            from,
            to,
            today: does(from),
            then: does(to),
        })
    }

    pub(super) fn rule_change(&self, r: &NewRule) -> Done<What> {
        let area = area(&r.area)?;
        never_suggested(area)?;
        let text = seen("a rule", &r.text, MAX_LINE)?;
        if self.rules_of(Some(area)).any(|(_, x)| x.text == text) {
            return refuse("that is a rule already");
        }
        Ok(What::Rule {
            area,
            level: self.level(area),
            today: seen("`today`", &r.today, MAX_LINE)?,
            text,
        })
    }

    /// The owner's own words `quote` in message `name`, which ask for something.
    fn asked_for(&self, name: &str, quote: &str) -> Done<(u64, String)> {
        let n = number('M', name)?;
        let Some(m) = self.messages.get(&n) else {
            return refuse(format!("there is no M{n}"));
        };
        if !matches!(m.source, Source::Pressed | Source::Typed) || m.picked {
            return refuse(format!(
                "nobody knows whether the owner wrote M{n} themselves"
            ));
        }
        if words(quote).len() < 3 || uncovered(&m.text, &[quote]).is_err() {
            return refuse(format!("quote them exactly: these words are not in M{n}"));
        }
        let all = in_its_sentences(&m.text, quote);
        let quote = match &all[..] {
            [one] => one,
            [] => {
                return refuse(format!(
                    "quote them exactly, with each sign and capital: these words are not in M{n} like that"
                ))
            }
            _ => {
                return refuse(format!(
                    "these words are in M{n} more than once: quote more of the sentence that you mean"
                ))
            }
        };
        Ok((n, seen("`said`", quote, 2 * MAX_LINE)?))
    }

    pub(super) fn stages_change(&self, new: &[NewStage]) -> Done<What> {
        let stages = self.new_stages(new)?;
        if stages == self.about.stages {
            return refuse("these are the stages already");
        }
        Ok(What::Stages {
            before: self.about.stages.clone(),
            stages,
        })
    }

    /// The stages that the assistant proposes, if they can be.
    pub(super) fn new_stages(&self, new: &[NewStage]) -> Done<Vec<Stage>> {
        if new.is_empty() || new.len() > MAX_STAGES {
            return refuse(format!("there are 1 to {MAX_STAGES} stages"));
        }
        let mut stages: Vec<Stage> = Vec::new();
        for s in new {
            let name = seen("a stage's name", &s.name, MAX_TITLE)?;
            if stages.iter().any(|x| x.name == name) {
                return refuse(format!("there are two stages {name:?}"));
            }
            if s.group != Group::Yours && (s.words || s.area.is_some()) {
                return refuse(format!(
                    "`words` and `area` are only for stages that are the owner's, and {name:?} isn't"
                ));
            }
            let area = s.area.as_deref().map(area).transpose()?;
            if area == Some(Area::Money) {
                return refuse("a stage about money is the owner's alone: leave `area` out");
            }
            let words = [Area::Look, Area::Start, Area::Cleanup];
            if s.words && !area.is_some_and(|a| words.contains(&a)) {
                return refuse(
                    "what they write somewhere can pass only a stage with the `area` look, start or \
                     cleanup: all else takes their press",
                );
            }
            let check = s.check.as_deref().and_then(some).map(str::to_owned);
            if let Some(c) = &check {
                if !matches!(s.group, Group::Moving | Group::Done) {
                    return refuse(format!(
                        "a check passes only a stage that is `moving` or `done`, and {name:?} is neither"
                    ));
                }
                self.is_a_check(&name, c)?;
            }
            let kinds = s.kinds.iter().map(|k| seen("a kind", k, MAX_TITLE));
            stages.push(Stage {
                name,
                group: s.group,
                check,
                words: s.words,
                kinds: kinds.collect::<Done<_>>()?,
                area,
                more: Map::new(),
            });
        }
        Ok(stages)
    }

    /// A stage can name only a check that there is, else its requests could never be closed; and of the
    /// scripts only its own, as their yes was to that one for this step.
    pub(super) fn is_a_check(&self, stage: &str, name: &str) -> Done {
        let own = name == stage && self.about.checks.contains_key(name);
        match Fact::of(name).is_some() || own {
            true => Ok(()),
            false => refuse(format!(
                "{stage:?} has no check {name:?}: it is one of {}, or the stage's own name for the script \
                 that they approved for it. Propose a script once the stage is there",
                Fact::ALL.map(Fact::id).join(", ")
            )),
        }
    }

    /// Whether `script` is one that can be shown whole and run.
    pub(super) fn script_reads(&self, script: &str) -> Done {
        let script = script.trim_end();
        // What they can't be shown they can't say yes to.
        if crate::fleet::claude::peek::redact(script) != script || script.contains('•') {
            return refuse("something in the script looks like a credential: leave it out");
        }
        let plain = |c: char| matches!(c, '\n' | '\t') || (' '..='~').contains(&c);
        if some(script).is_none() || script.len() > MAX_SCRIPT || !script.chars().all(plain) {
            return refuse(format!(
                "a script has 1 to {MAX_SCRIPT} plain characters: they approve what they see"
            ));
        }
        if reads_with(script).is_none() {
            return refuse(
                "a script is for sh, bash or python3, and its first line says which: #!/bin/sh, \
                 #!/bin/bash or #!/usr/bin/env python3",
            );
        }
        Ok(())
    }

    pub(super) fn check_change(&self, c: &NewCheck) -> Done<What> {
        let script = c.script.trim_end();
        self.script_reads(script)?;
        let name = seen("`step`", &c.step, MAX_TITLE)?;
        let Some(stage) = self.about.stages.iter().find(|s| s.name == name) else {
            return refuse(format!(
                "there is no stage {name:?}: propose the stages first, and its script after their yes"
            ));
        };
        if !matches!(stage.group, Group::Moving | Group::Done) {
            return refuse(format!(
                "a script passes only a stage that is `moving` or `done`, and {name:?} is neither"
            ));
        }
        if stage.check.as_ref().is_some_and(|c| *c != name) || Fact::of(&name).is_some() {
            return refuse(format!(
                "pooltime itself checks {name:?}, and no script takes the place of that"
            ));
        }
        let before = self.about.checks.get(&name).map(|c| c.script.clone());
        if before.as_deref() == Some(script) {
            return refuse(format!("{name:?} goes by that script already"));
        }
        Ok(What::Check {
            does: seen("`does`", &c.does, MAX_LINE)?,
            script: script.to_owned(),
            step: Some(name.clone()),
            before,
            name,
        })
    }

    /// Whether the steps are still as `what` was made for.
    fn fits(&self, what: &What) -> bool {
        match what {
            What::Level { .. } | What::Rule { .. } => true,
            What::Stages { before, .. } => *before == self.about.stages,
            What::Check {
                name, step, before, ..
            } => {
                let stage = self.about.stages.iter().find(|s| s.name == *name);
                let can = stage.is_some_and(|s| {
                    let by = s.check.as_ref().is_none_or(|c| c == name);
                    by && matches!(s.group, Group::Moving | Group::Done)
                });
                let now = self.about.checks.get(name).map(|c| &c.script);
                step.as_ref() == Some(name) && can && now == before.as_ref()
            }
        }
    }

    /// What was proposed for steps that are others now is over.
    pub(super) fn settle_stale(&mut self, now: u64) {
        let stale = self.changes.iter().filter(|(_, c)| c.open());
        let stale: Vec<u64> = stale
            .filter(|(_, c)| !self.fits(&c.what))
            .map(|(n, _)| *n)
            .collect();
        for n in stale {
            let c = self.changes.get_mut(&n).expect("it is there");
            c.settled_at = Some(now);
            c.settled = Some(STEPS_CHANGED.into());
        }
    }

    /// Whether what change `n` says is so because of their yes to it.
    pub fn holds(&self, n: u64) -> bool {
        let yes = |c: &&Change| c.verdict.as_ref().is_some_and(|v| v.said == Said::Yes);
        let Some(c) = self.changes.get(&n).filter(yes) else {
            return false;
        };
        match &c.what {
            What::Level { area, .. } => self.moved(*area).is_some_and(|m| m.change == Some(n)),
            What::Rule { .. } => self.rules_of(None).any(|(_, r)| r.change == Some(n)),
            What::Check { name, .. } => self.about.checks.get(name).is_some_and(|c| c.change == n),
            What::Stages { stages, .. } => bare(stages) == bare(&self.about.stages),
        }
    }

    /// The owner takes back their yes to the stages of change `n`: those before are so again, with the
    /// scripts that still have their yes.
    pub fn undo_stages(&mut self, n: u64, now: u64) -> Done {
        let before = match self.changes.get(&n).map(|c| &c.what) {
            Some(What::Stages { before, .. }) if self.holds(n) => bare(before),
            Some(What::Stages { .. }) => return refuse("the steps changed since"),
            _ => return refuse(format!("C{n} is about no stages")),
        };
        let script = |mut s: Stage| {
            let its = self.about.checks.contains_key(&s.name) && s.check.is_none();
            if its && matches!(s.group, Group::Moving | Group::Done) {
                s.check = Some(s.name.clone());
            }
            s
        };
        let before = before.into_iter().map(script).collect();
        self.set_stages(before)?;
        self.settle_stale(now);
        Ok(())
    }

    /// The owner answers change `n`, in view `view`. Only here does a yes come in.
    pub fn answer_change(
        &mut self,
        n: u64,
        said: Said,
        own: Option<&str>,
        view: &str,
        now: u64,
    ) -> Done {
        let Some(c) = self.changes.get(&n) else {
            return refuse(format!("there is no C{n}"));
        };
        let own = own.and_then(some);
        if own.is_some() != (said == Said::Words) {
            return refuse("an answer is yes, no, never, or words");
        }
        if let Some(v) = &c.verdict {
            let text = v.message.and_then(|m| self.messages.get(&m));
            // Maybe sent again, since nobody heard that it was here.
            return match v.said == said && text.map(|m| m.text.as_str()) == own {
                true => Ok(()),
                false => refuse(format!("C{n} is answered already")),
            };
        }
        if let Some(why) = c.settled_at.and(c.settled.as_deref()) {
            return refuse(format!("C{n} is over: {why}"));
        }
        let digest = c.digest();
        if said == Said::Yes {
            self.apply(n, now)?;
        }
        let message = own.map(|text| {
            let message = Message {
                text: text.to_owned(),
                at: now,
                source: Source::Pressed,
                key: None,
                session: None,
                session_name: None,
                to: None,
                change: Some(n),
                asked: None,
                picked: false,
                pictures: 0,
                about: None,
                seen_at: None,
                sorted_at: None,
                read_at: None,
                left_out: Vec::new(),
                more: Map::new(),
            };
            self.hear(message).0
        });
        let c = self.changes.get_mut(&n).expect("it is there");
        c.settled_at = None;
        c.settled = None;
        c.verdict = Some(Verdict {
            said,
            message,
            at: now,
            digest,
            view: view.to_owned(),
            more: Map::new(),
        });
        Ok(())
    }

    /// Do what change `n` says, which the owner said yes to.
    fn apply(&mut self, n: u64, now: u64) -> Done {
        let old = || refuse(format!("C{n} is out of date: things changed since"));
        let what = self.changes[&n].what.clone();
        if !self.fits(&what) {
            return old();
        }
        match what {
            What::Level { area, from, to, .. } => {
                never_suggested(area)?;
                if self.level(area) != from || to <= from || area.does(to).is_none() {
                    return old();
                }
                self.move_level(Moved {
                    area,
                    from,
                    to,
                    at: now,
                    by: Mover::Yes,
                    why: String::new(),
                    limit: None,
                    change: Some(n),
                    decision: None,
                    question: None,
                    more: Map::new(),
                });
            }
            What::Rule {
                area, text, level, ..
            } => {
                never_suggested(area)?;
                if self.level(area) != level {
                    return old();
                }
                self.new_rule(area, text, Some(n), now)?;
            }
            What::Stages { stages, .. } => {
                if self.set_stages(stages).is_err() {
                    return old();
                }
                self.settle_stale(now);
            }
            What::Check {
                name, does, script, ..
            } => {
                let check = Check {
                    does,
                    digest: crate::release::sha256_hex(script.as_bytes()),
                    script,
                    since: now,
                    change: n,
                    more: Map::new(),
                };
                self.about.checks.insert(name.clone(), check);
                let mut stages = self.about.stages.clone();
                let its = stages.iter_mut().filter(|s| s.name == name);
                its.for_each(|s| s.check = Some(name.clone()));
                self.set_stages(stages)?;
                self.settle_stale(now);
            }
        }
        Ok(())
    }

    /// Put `stages` in place of those there are. The owner said yes to them.
    pub(super) fn set_stages(&mut self, stages: Vec<Stage>) -> Done {
        let before = self.about.stages.clone();
        let mut named = stages
            .iter()
            .filter_map(|s| Some((&s.name, s.check.as_ref()?)));
        if named.any(|(s, c)| self.is_a_check(s, c).is_err()) {
            return refuse("a stage names a check that isn't there any more");
        }
        // What is the owner's from now on, no session's word has passed. Nor what a check tells,
        // and another check than before says it anew.
        let theirs = |all: &[Stage], name: &str| {
            all.iter()
                .any(|s| s.name == name && s.group == Group::Yours)
        };
        let check = |all: &[Stage], name: &str| {
            let its = all.iter().find(|s| s.name == name);
            its.and_then(|s| s.check.clone())
        };
        let has = |kind: &String| stages.iter().any(|s| s.kinds.contains(kind));
        for r in self.requests.values_mut().filter(|r| r.closed_at.is_none()) {
            // A kind that none of them has would go past all that are for some kinds.
            r.kind = r.kind.take().filter(has);
            r.passed.retain(|name, p| {
                let new = theirs(&stages, name) && !theirs(&before, name);
                let now = check(&stages, name);
                let told = now.is_some() && now != check(&before, name);
                (!new || p.by >= By::Check) && (!told || p.by == By::Owner)
            });
            r.waiting.clear();
        }
        let goes_by = |name: &String| stages.iter().any(|s| s.check.as_ref() == Some(name));
        self.about.checks.retain(|name, _| goes_by(name));
        self.about.stages = stages;
        self.forget_old_runs();
        Ok(())
    }

    /// The assistant takes back what it proposed.
    pub fn settle_change(&mut self, name: &str, why: &str, now: u64) -> Done<u64> {
        let n = number('C', name)?;
        let why = note("the reason", why)?;
        match self.changes.get_mut(&n) {
            Some(c) if c.open() => {
                c.settled_at = Some(now);
                c.settled = Some(why);
                Ok(n)
            }
            Some(_) => refuse(format!("C{n} is not open")),
            None => refuse(format!("there is no C{n}")),
        }
    }

    /// The assistant decides something by itself: refused when that is the owner's. One that can't be
    /// undone is only announced, and waits for [`Whole::go`].
    pub fn decide(&mut self, d: Decide, now: u64) -> Done<u64> {
        let what = seen("`what`", &d.what, MAX_LABEL)?;
        let areas = named_areas(&d.areas)?;
        if areas.is_empty() {
            return refuse("name every area that it falls under, in `areas`");
        }
        let request = match d.request.as_deref().and_then(some) {
            // Clearing away comes after closing.
            Some(r) if d.stage.as_deref().and_then(some).is_none() => Some(self.request(r)?),
            Some(r) => Some(self.open_request(r)?.0),
            None => None,
        };
        let new = Decision {
            what,
            why: seen("`why`", &d.why, MAX_LINE)?,
            areas,
            rule: match d.rule.as_deref().and_then(some) {
                Some(l) => Some(self.live_rule(l)?),
                None => None,
            },
            request,
            stage: d.stage.as_deref().and_then(some).map(str::to_owned),
            undo: match d.undo.as_deref().and_then(some) {
                Some(u) => Some(seen("`undo`", u, MAX_LINE)?),
                None => None,
            },
            cost: match d.cost.as_deref().and_then(some) {
                Some(c) => Some(Sum::read(c)?),
                None => None,
            },
            at: now,
            not_before: None,
            gone_at: None,
            undone_at: None,
            told_at: None,
            off_at: None,
            off: None,
            more: Map::new(),
        };
        let twice = |(_, x): &(&u64, &Decision)| {
            let lately = x.waits(now) || now.saturating_sub(x.at) < HOUR;
            lately
                && x.undone_at.or(x.off_at).is_none()
                && x.what == new.what
                && x.request == new.request
        };
        if let Some((n, _)) = self.decisions.iter().find(twice) {
            return refuse(format!("D{n} is that decision already"));
        }
        self.may(&new, now)?;
        let announced = new.areas.contains_key(&Area::Irreversible);
        self.last.decision += 1;
        let n = self.last.decision;
        self.decisions.insert(n, new);
        match announced {
            true => {
                let d = self.decisions.get_mut(&n).expect("it is there");
                d.not_before = Some(now + NOTICE);
            }
            false => self.done(n, now),
        }
        Ok(n)
    }

    /// The time of an announced decision has come, and nobody said no.
    pub fn go(&mut self, name: &str, now: u64) -> Done<u64> {
        let n = number('D', name)?;
        let Some(d) = self.decisions.get(&n) else {
            return refuse(format!("there is no D{n}"));
        };
        if d.undone_at.is_some() {
            return refuse(format!("the owner doesn't want D{n}: don't do it"));
        }
        if let Some(why) = &d.off {
            return refuse(format!("D{n} is off: {why}. Announce it anew"));
        }
        let Some(from) = d.not_before.filter(|_| d.gone_at.is_none()) else {
            return refuse(format!("D{n} was yours to do already"));
        };
        if now < from {
            let hours = (from - now).div_ceil(HOUR);
            return refuse(format!(
                "D{n} waits for their no for another {hours}h: don't do it yet"
            ));
        }
        if now > from + NOTICE_HOLDS {
            return refuse(format!("D{n} was announced too long ago: announce it anew"));
        }
        let d = d.clone();
        if let Some(r) = d.request.filter(|_| d.stage.is_some()) {
            self.open_request(&format!("R{r}"))?;
        }
        self.may(&d, now)?;
        self.done(n, now);
        Ok(n)
    }

    /// The assistant won't do what it announced.
    pub fn call_off(&mut self, name: &str, why: &str, now: u64) -> Done<u64> {
        let n = number('D', name)?;
        let why = seen("the reason", why, MAX_LINE)?;
        match self.decisions.get_mut(&n) {
            Some(d) if d.waits(now) => {
                d.off_at = Some(now);
                d.off = Some(why);
                Ok(n)
            }
            Some(_) => refuse(format!("D{n} isn't announced any more")),
            None => refuse(format!("there is no D{n}")),
        }
    }

    fn done(&mut self, n: u64, now: u64) {
        let d = self.decisions.get_mut(&n).expect("it is there");
        d.gone_at = Some(now);
        let proof = format!("D{n}: {}", d.what);
        if let (Some(r), Some(stage)) = (d.request, d.stage.clone()) {
            let passed = self.mark(r, &stage, By::Session, proof, None, now);
            passed.decision = Some(n);
        }
    }

    /// Whether the assistant may decide `d` now, or why not.
    fn may(&self, d: &Decision, now: u64) -> Done {
        if self.about.running != Running::On {
            return refuse("nothing is yours to decide before your user turned this assistant on");
        }
        if let Some(r) = d.request {
            self.may_pass(r, d)?;
        } else if d.stage.is_some() {
            return refuse("`stage` goes with `request`");
        }
        if let Some(l) = d.rule {
            let its = self.rules_of(None).find(|(n, _)| *n == l);
            if !its.is_some_and(|(_, r)| d.areas.contains_key(&r.area)) {
                return refuse(format!("L{l} is no rule for {}", ids(&d.areas)));
            }
        }
        let apart = |a: &Area| matches!(a, Area::Cleanup | Area::Money);
        let for_good = d.areas.contains_key(&Area::Irreversible);
        if d.undo.is_none() && !for_good && !d.areas.keys().all(apart) {
            return refuse(
                "say in `undo` how it would be taken back. If it can't be, it falls under `irreversible` \
                 too",
            );
        }
        for (area, need) in &d.areas {
            let is = self.level(*area);
            if *need == Level::Ask || is < *need || area.does(*need).is_none() {
                return refuse(format!(
                    "that is the owner's to decide: {} is at {:?}. {} Ask them with list_ask",
                    area.id(),
                    is.id(),
                    area.does(is).unwrap_or_default()
                ));
            }
        }
        self.may_about(d)?;
        match (&d.cost, d.areas.contains_key(&Area::Money)) {
            (None, false) => Ok(()),
            (Some(_), false) => refuse("what costs something falls under `money` too"),
            (None, true) => refuse("say what it costs: `cost`, such as 12 €"),
            (Some(cost), true) => self.affords(cost, self.spent_but(d, now)),
        }
    }

    fn affords(&self, cost: &Sum, spent: u64) -> Done {
        let Some(limit) = self.limit() else {
            return refuse("they set no limit to spend up to: ask them with list_ask");
        };
        if cost.unit != limit.unit {
            return refuse(format!("say `cost` in {}, as their limit is", limit.unit));
        }
        if spent.saturating_add(cost.amount) > limit.amount {
            return refuse(format!(
                "that is above their limit: {limit} in 30 days, of which {spent} are spent. Ask them with \
                 list_ask"
            ));
        }
        Ok(())
    }

    /// What was spent by decisions in [`MONTH`], in the limit's currency. What was taken back counts:
    /// the money may be gone.
    pub fn spent(&self, now: u64) -> u64 {
        self.sum(now, |_| true)
    }

    /// The same without `not`, which is only announced.
    fn spent_but(&self, not: &Decision, now: u64) -> u64 {
        self.sum(now, |d| d != not)
    }

    fn sum(&self, now: u64, counts: impl Fn(&Decision) -> bool) -> u64 {
        let unit = self.limit().map(|l| &l.unit);
        let lately = |d: &&Decision| {
            let at = d.gone_at.unwrap_or(d.at);
            let spent = d.gone_at.is_some() || d.waits(now);
            spent && now.saturating_sub(at) < MONTH && counts(d)
        };
        let costs = self.decisions.values().filter(lately);
        let costs = costs.filter_map(|d| d.cost.as_ref());
        let costs = costs.filter(|c| Some(&c.unit) == unit).map(|c| c.amount);
        costs.fold(0, u64::saturating_add)
    }

    /// Whether decision `d` may pass its stage of request `r`.
    fn may_pass(&self, r: u64, d: &Decision) -> Done {
        let Some(stage) = &d.stage else {
            return Ok(());
        };
        let s = self.stage_of(r, stage)?;
        if s.group != Group::Yours {
            return refuse(format!(
                "{stage} isn't the owner's: say that it passed with list_pass"
            ));
        }
        match s.area {
            None => {
                return refuse(format!(
                    "{stage} is the owner's alone: ask them with list_ask"
                ))
            }
            Some(a) if !d.areas.contains_key(&a) => {
                return refuse(format!("{stage} falls under `{}` too", a.id()))
            }
            Some(_) => {}
        }
        if self.requests[&r].passed.contains_key(stage) {
            return refuse(format!("R{r} has passed {stage} already"));
        }
        // With its parts and what it is a part of: a no there holds here too.
        for n in self.with_family(r) {
            if let Some((q, _)) = self.turned_down(n, stage) {
                return refuse(format!(
                    "their last answer about {stage} was no yes (Q{q}): ask them again"
                ));
            }
            if self.missing_at(n, stage).is_some() {
                return refuse(format!(
                    "they said what is missing of R{n}: {stage} is theirs to pass now"
                ));
            }
        }
        Ok(())
    }

    /// Whether something about request `r` bears on a decision about request `on`: surely, or maybe,
    /// where one of the two names none.
    fn bears_on(&self, r: Option<u64>, on: Option<u64>) -> Option<Bears> {
        match (r, on) {
            (Some(r), Some(on)) => self.with_family(on).contains(&r).then_some(Bears::Surely),
            _ => Some(Bears::Maybe),
        }
    }

    /// What the owner was asked or decided about request `on`, or about none, and that is no yes.
    fn noes(&self, on: Option<u64>) -> Vec<No<'_>> {
        let there = |name: &str| self.about.stages.iter().any(|s| s.name == name);
        let asked = self.questions.iter().filter_map(|(n, q)| {
            let bears = self.bears_on(q.request, on)?;
            let answer = q.answer.as_ref();
            let stage = q.stage.as_deref();
            // One that asks leave for nothing is only in the way as long as it is open.
            let nothing = q.areas.is_empty() && stage.is_none();
            // Of a stage that has another name now, nobody can tell which it is.
            let lost = q.areas.is_empty() && stage.is_some_and(|s| !there(s));
            let counts = match (nothing || lost, q.open()) {
                (true, true) => bears == Bears::Surely,
                (true, false) => lost && bears == Bears::Surely && !yes(q),
                (false, true) => true,
                (false, false) => !yes(q),
            };
            counts.then(|| No {
                name: format!("Q{n}"),
                at: answer.map(|a| a.at).or(q.settled_at).unwrap_or(q.at),
                request: q.request,
                stage,
                areas: &q.areas,
                any: nothing || lost,
                bears,
                open: q.open(),
                answered: answer.is_some(),
            })
        });
        let undone = self.decisions.iter().filter_map(|(n, d)| {
            Some(No {
                name: format!("D{n}"),
                at: d.undone_at?,
                request: d.request,
                stage: d.stage.as_deref(),
                areas: &d.areas,
                any: false,
                bears: self.bears_on(d.request, on)?,
                open: false,
                answered: true,
            })
        });
        asked.chain(undone).collect()
    }

    /// Whether the owner has said since `no` that something about request `on` may be done after all,
    /// as far as it takes `need` or passes `stage`: by a yes about the same thing that reaches as far,
    /// or, where it can't be told what the no was about, by raising the level.
    fn lifted(
        &self,
        no: &No<'_>,
        on: Option<u64>,
        need: &BTreeMap<Area, Level>,
        stage: Option<&str>,
    ) -> bool {
        if no.open {
            return false;
        }
        let whole = |n: Option<u64>| self.requests.get(&n?)?.parent;
        // A yes about a part, or about something else, says nothing of the whole.
        let about = |r: Option<u64>| {
            r == no.request
                || r.is_some()
                    && r == on
                    && (no.request.is_none() || whole(on) == no.request || whole(no.request) == on)
                || r.is_none() && on.is_none()
        };
        let said = self.questions.values().any(|q| {
            let reaches = |(a, l): (&Area, &Level)| q.areas.get(a).is_some_and(|x| x >= l);
            let same = match need.is_empty() {
                true => q.stage.is_some() && [no.stage, stage].contains(&q.stage.as_deref()),
                false => need.iter().all(reaches),
            };
            let later = q.answer.as_ref().is_some_and(|a| a.at > no.at);
            later && yes(q) && same && about(q.request)
        });
        let raised = |(area, need): (&Area, &Level)| {
            self.about.moves.iter().any(|m| {
                let up = matches!(m.by, Mover::Owner | Mover::Yes) && m.to > m.from;
                m.area == *area && up && m.to >= *need && m.at > no.at
            })
        };
        said || no.bears == Bears::Maybe && !need.is_empty() && need.iter().all(raised)
    }

    /// Whether what `d` is about is still the owner's, since they were asked, have said no or took
    /// it back.
    fn may_about(&self, d: &Decision) -> Done {
        for no in self.noes(d.request) {
            let shared = d.areas.iter().filter(|(a, _)| no.areas.contains_key(a));
            let shared: BTreeMap<Area, Level> = match no.any {
                true => d.areas.clone(),
                false => shared.map(|(a, l)| (*a, *l)).collect(),
            };
            let stage = no.stage.is_some() && no.stage == d.stage.as_deref();
            let about = no.any || stage || !shared.is_empty();
            if !about || self.lifted(&no, d.request, &shared, d.stage.as_deref()) {
                continue;
            }
            let name = &no.name;
            if no.open {
                return refuse(format!(
                    "they were asked ({name}), so it is theirs to answer: wait for that"
                ));
            }
            let why = match no.answered {
                true => format!("they said no to that or took it back ({name}), and that holds"),
                false => format!("they were asked ({name}), so it stays theirs to answer"),
            };
            let how = match (no.request, d.request) {
                (Some(_), None) => "If it is about something else, name its `request`. Else ask",
                (None, _) => {
                    "It named no request, so it holds for all of the area, until they raise its level or \
                     say yes: ask"
                }
                (Some(_), Some(_)) => "Ask",
            };
            return refuse(format!(
                "{why}. {how} with list_ask, with `areas` and `yes`, and with `request` if it is about one"
            ));
        }
        Ok(())
    }

    /// What keeps request `n` from leaving what it is a part of: a no there, or its own, would hold
    /// for less.
    pub(super) fn tied(&self, n: u64) -> Option<String> {
        let parent = self.requests.get(&n)?.parent?;
        // What they said is missing holds until they pass that step.
        let missing = [n, parent].into_iter().find_map(|m| {
            let r = self.requests.get(&m)?;
            let x = r.missing.as_ref()?;
            let passed = |s: &String| r.passed.get(s).is_some_and(|p| p.by == super::By::Owner);
            (!x.stages.iter().all(passed)).then(|| format!("M{}", x.message))
        });
        if missing.is_some() {
            return missing;
        }
        let noes = self.noes(Some(n)).into_iter();
        let mut its = noes.filter(|no| no.bears == Bears::Surely && !(no.any && no.open));
        its.find(|no| !self.lifted(no, Some(n), no.areas, no.stage))
            .map(|no| no.name)
    }

    /// What the owner said that is kept as long as it counts: each no about a request that is on the list
    /// or about none, and each yes that such a no gave way to.
    pub(super) fn standing(&self) -> Vec<String> {
        let there = |r: Option<u64>| r.is_none_or(|r| self.requests.contains_key(&r));
        let noes = self.noes(None).into_iter().filter(|no| there(no.request));
        // For its own request a raise lifts none.
        let noes: Vec<_> = noes
            .map(|no| No {
                bears: match no.request {
                    Some(_) => Bears::Surely,
                    None => Bears::Maybe,
                },
                ..no
            })
            .collect();
        let gave_way = |q: &Question| {
            let shares = |no: &No<'_>| {
                let same = no.stage.is_some() && no.stage == q.stage.as_deref();
                same || no.areas.keys().any(|a| q.areas.contains_key(a))
            };
            let at = q.answer.as_ref().map_or(0, |a| a.at);
            yes(q) && noes.iter().any(|no| no.at < at && shares(no))
        };
        let yeses = self.questions.iter().filter(|(_, q)| gave_way(q));
        let yeses = yeses.map(|(n, _)| format!("Q{n}"));
        let holds = noes
            .iter()
            .filter(|no| !self.lifted(no, no.request, no.areas, no.stage));
        holds.map(|no| no.name.clone()).chain(yeses).collect()
    }

    /// Request `n` is closed: nothing that is announced about it is done any more.
    pub(super) fn off_with(&mut self, n: u64, now: u64) {
        for d in self.decisions.values_mut() {
            if d.request == Some(n) && d.waits(now) {
                d.off_at = Some(now);
                d.off = Some(format!("R{n} was closed"));
            }
        }
    }

    /// Request `n`, what it is a part of, and its parts.
    fn with_family(&self, n: u64) -> Vec<u64> {
        let parent = self.requests.get(&n).and_then(|r| r.parent);
        let parts = self.requests.iter().filter(|(_, r)| r.parent == Some(n));
        let parts = parts.map(|(p, _)| *p);
        [n].into_iter().chain(parent).chain(parts).collect()
    }

    /// The owner takes decision `n` back, or says no to one that was announced. The assistant asks
    /// again from then on: the levels it went by fall below it, and a rule it had proposed ends.
    pub fn undo(&mut self, n: u64, now: u64) -> Done {
        let Some(d) = self.decisions.get_mut(&n) else {
            return refuse(format!("there is no D{n}"));
        };
        if d.undone_at.is_some() {
            return Ok(());
        }
        if d.gone_at.is_none() && !d.waits(now) {
            return refuse(format!("D{n} is off already: it won't be done"));
        }
        if d.undo.is_none() && !d.waits(now) {
            return refuse(format!(
                "D{n} is done and can't be taken back. You can have it ask you again from now on"
            ));
        }
        d.undone_at = Some(now);
        let (areas, rule) = (d.areas.clone(), d.rule);
        for r in self.requests.values_mut() {
            r.passed.retain(|_, p| p.decision != Some(n));
        }
        if let Some(r) = rule.and_then(|l| self.rules.get_mut(&l)) {
            if r.change.is_some() && r.ended_at.is_none() {
                r.ended_at = Some(now);
                r.undone = Some(n);
            }
        }
        let because = Moved {
            area: Area::Merge,
            from: Level::Ask,
            to: Level::Ask,
            at: now,
            by: Mover::Undone,
            why: String::new(),
            limit: None,
            change: None,
            decision: Some(n),
            question: None,
            more: Map::new(),
        };
        self.lower_below(&areas, because);
        Ok(())
    }

    /// An answer against the assistant's pick, in something that it could have decided itself, takes
    /// the level down. Done when it gets the answer: until then the owner can change it.
    pub(super) fn lower_after_answers(&mut self, now: u64) {
        let against = |(n, q): (&u64, &Question)| {
            let a = q.answer.as_ref().filter(|_| q.taken_at.is_none())?;
            // Not where the owner allowed more than it had thought.
            let no = q.pick.is_some() && q.pick == q.yes && a.picked? != q.pick?;
            let could = |(area, need): (&Area, &Level)| self.level(*area) >= *need;
            // What was set since says more than the answer.
            let since =
                |(area, _): (&Area, &Level)| self.moved(*area).is_some_and(|m| m.at >= a.at);
            let fits =
                !q.areas.is_empty() && q.areas.iter().all(could) && !q.areas.iter().any(since);
            (no && fits).then(|| (*n, q.areas.clone()))
        };
        let all: Vec<_> = self.questions.iter().filter_map(against).collect();
        for (n, areas) in all {
            let because = Moved {
                area: Area::Merge,
                from: Level::Ask,
                to: Level::Ask,
                at: now,
                by: Mover::Against,
                why: String::new(),
                limit: None,
                change: None,
                decision: None,
                question: Some(n),
                more: Map::new(),
            };
            self.lower_below(&areas, because);
        }
    }

    /// Drop the changes, ended rules and decisions that are over for `keep` milliseconds, at least
    /// [`MONTH`]. What isn't to be proposed again stays.
    pub(super) fn forget_decided(&mut self, now: u64, keep: u64) -> (Vec<u64>, Vec<u64>, Vec<u64>) {
        let keep = keep.max(MONTH);
        let old = |at: u64| now.saturating_sub(at) >= keep;
        let used = |n: u64, all: &BTreeMap<u64, super::Request>| {
            let mut open = all.values().filter(|r| r.closed_at.is_none());
            open.any(|r| r.passed.values().any(|p| p.decision == Some(n)))
        };
        let over = self.decisions.iter();
        let standing = self.standing();
        let over = over.filter(|(n, d)| {
            let at = d.undone_at.or(d.gone_at).unwrap_or(d.at);
            let told = d.undone_at.is_none() || d.told_at.is_some();
            let holds = standing.contains(&format!("D{n}"));
            old(at) && told && !holds && !used(**n, &self.requests)
        });
        let decisions: Vec<u64> = over.map(|(n, _)| *n).collect();
        self.decisions.retain(|n, _| !decisions.contains(n));
        let over = |n: &u64, r: &Rule| {
            let by = self.decisions.values().any(|d| d.rule == Some(*n));
            r.ended_at.is_some_and(old) && !by
        };
        let rules = self.rules.iter().filter(|(n, r)| over(n, r));
        let rules: Vec<u64> = rules.map(|(n, _)| *n).collect();
        self.rules.retain(|n, _| !rules.contains(n));
        let over = |c: &Change| match &c.verdict {
            Some(v) => v.said != Said::Never && old(v.at),
            None => c.settled_at.is_some_and(old),
        };
        let changes = self.changes.iter().filter(|(_, c)| over(c));
        let changes: Vec<u64> = changes.map(|(n, _)| *n).collect();
        self.changes.retain(|n, _| !changes.contains(n));
        (changes, rules, decisions)
    }
}

/// How sure it is that something is about the same thing as a decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bears {
    Surely,
    /// One of the two names no request.
    Maybe,
}

/// Something that is no yes of the owner's.
struct No<'a> {
    name: String,
    at: u64,
    request: Option<u64>,
    stage: Option<&'a str>,
    areas: &'a BTreeMap<Area, Level>,
    /// It may be about anything.
    any: bool,
    bears: Bears,
    open: bool,
    answered: bool,
}

/// Whether the owner pressed the yes of `q`.
fn yes(q: &Question) -> bool {
    let a = q.answer.as_ref().filter(|a| a.source == Source::Pressed);
    q.yes.is_some() && a.is_some_and(|a| a.picked == q.yes)
}

/// Whether they did, and it was what the assistant would have done.
fn plain(q: &Question) -> bool {
    yes(q) && q.pick.is_none_or(|p| Some(p) == q.yes)
}

/// Money moves only by the owner's own hand, and never on a suggestion.
fn never_suggested(area: Area) -> Done {
    match area {
        Area::Money => refuse("how much is spent is never proposed: only the owner brings that up"),
        _ => Ok(()),
    }
}

/// Whether two changes are about the same thing.
fn same(a: &What, b: &What) -> bool {
    match (a, b) {
        (What::Level { area: a, .. }, What::Level { area: b, .. }) => a == b,
        (
            What::Rule {
                area: a, text: x, ..
            },
            What::Rule {
                area: b, text: y, ..
            },
        ) => a == b && words(x) == words(y),
        (What::Stages { stages: a, .. }, What::Stages { stages: b, .. }) => a == b,
        (
            What::Check {
                name: a, script: x, ..
            },
            What::Check {
                name: b, script: y, ..
            },
        ) => a == b && x == y,
        _ => false,
    }
}

/// `quote` with the rest of the sentence of `text` that it is from, and `…` where `text` has more: a part can
/// say the opposite of the whole. None: it isn't in there just so.
///
/// Where it is in there more than once: with the sentence of each, but the same only once.
fn in_its_sentences(text: &str, quote: &str) -> Vec<String> {
    let quote = quote.trim();
    let mut all: Vec<String> = Vec::new();
    for (at, _) in text.match_indices(quote) {
        let said = sentence_at(text, quote, at);
        if !all.contains(&said) {
            all.push(said);
        }
    }
    all
}

fn sentence_at(text: &str, quote: &str, at: usize) -> String {
    let end = at + quote.len();
    // A dot in a name or a number ends nothing.
    let stops = |(i, c): &(usize, char)| {
        let next = text[i + c.len_utf8()..].chars().next();
        *c == '\n' || matches!(c, '.' | '!' | '?') && next.is_none_or(char::is_whitespace)
    };
    let from = text[..at].char_indices().rfind(stops);
    let from = from.map_or(0, |(i, c)| i + c.len_utf8());
    let to = match quote.ends_with(['.', '!', '?']) {
        true => end,
        false => {
            let mut rest = text[end..].char_indices().map(|(i, c)| (end + i, c));
            rest.find(stops)
                .map_or(text.len(), |(i, c)| i + c.len_utf8())
        }
    };
    let (from, to) = match text[from..to].chars().count() < 2 * MAX_LINE - 1 {
        true => (from, to),
        false => (at, end),
    };
    let more = |rest: &str| if rest.trim().is_empty() { "" } else { "…" };
    let said = text[from..to]
        .trim()
        .replace(crate::fleet::proto::hides, "");
    format!("{}{said}{}", more(&text[..from]), more(&text[to..]))
}

/// Why the server settles a change: another took its place, or what it is about changed. Any other reason is
/// the assistant's own.
const REPLACED: &str = "another took its place";
const LEVEL_CHANGED: &str = "its level was changed since";
const STEPS_CHANGED: &str = "the steps changed since";

/// Whether `new` can only stand in the place of `was`: a script for the same step, or stages, of which
/// there is one set.
fn in_place_of(was: &What, new: &What) -> bool {
    match (was, new) {
        (What::Check { name: a, .. }, What::Check { name: b, .. }) => a == b,
        (What::Stages { .. }, What::Stages { .. }) => true,
        _ => false,
    }
}

/// Whether "don't suggest it again" to `was` is said of `new` too.
fn never_again(was: &What, new: &What) -> bool {
    let names = |all: &[Stage]| all.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
    match (was, new) {
        (What::Stages { stages: a, .. }, What::Stages { stages: b, .. }) => names(a) == names(b),
        (What::Check { .. }, What::Check { .. }) => in_place_of(was, new),
        _ => false,
    }
}

/// `stages` without their scripts, which come and go by a yes of their own.
fn bare(stages: &[Stage]) -> Vec<Stage> {
    let mut all = stages.to_vec();
    for s in &mut all {
        s.check = s.check.take().filter(|c| Fact::of(c).is_some());
    }
    all
}

/// Whether `new` raises the level that `was` would have raised, as far or further.
fn higher(was: &What, new: &What) -> bool {
    match (was, new) {
        (What::Level { area: a, to: x, .. }, What::Level { area: b, to: y, .. }) => {
            a == b && y >= x
        }
        _ => false,
    }
}

fn ids(areas: &BTreeMap<Area, Level>) -> String {
    let all: Vec<_> = areas.keys().map(|a| a.id()).collect();
    all.join(", ")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::work::Ask;
    use super::*;

    /// An assistant that is on, with a request R1 and stages of the owner's: one that has an area.
    fn list() -> Whole {
        let stages = json!([
            {"name": "building", "group": "moving"},
            {"name": "your merge", "group": "yours", "area": "merge"},
            {"name": "your look", "group": "yours"},
        ]);
        let mut l = Whole::default();
        l.about.running = Running::On;
        l.about.stages = serde_json::from_value(stages).unwrap();
        for n in 1..=2 {
            let r = json!({"title": "Paint", "words": "paint it", "asked_at": 1});
            l.requests.insert(n, serde_json::from_value(r).unwrap());
        }
        l.last.request = 2;
        l
    }

    fn at(l: &mut Whole, area: Area, to: Level, now: u64) {
        let shown = (l.level(area), area.does(to).unwrap());
        let limit = (area == Area::Money && to == Level::All).then_some("50 €");
        l.set_level(area, to, Some(shown), limit, now).unwrap();
    }

    fn refused<T: std::fmt::Debug>(r: Done<T>, part: &str) {
        let why = r.unwrap_err();
        assert!(why.contains(part), "{why:?} has no {part:?}");
    }

    fn decide(v: Value) -> Decide {
        let mut d = json!({"what": "Merged #1", "why": "only a fix", "undo": "revert it"});
        for (k, x) in v.as_object().unwrap() {
            d[k] = x.clone();
        }
        serde_json::from_value(d).unwrap()
    }

    fn propose(v: Value) -> Propose {
        serde_json::from_value(v).unwrap()
    }

    /// The owner is asked about `area` at `now`, and picks `picked`; the assistant's pick is 1.
    fn asked(l: &mut Whole, area: &str, picked: Option<usize>, now: u64) -> u64 {
        let ask = json!({
            "text": format!("Merge at {now}?"), "kind": "merge", "pick": 1, "why": "x",
            "options": [{"label": "Yes"}, {"label": "No"}], "areas": {area: "some"}, "yes": 1,
        });
        let ask: Ask = serde_json::from_value(ask).unwrap();
        let q = l.ask(ask, now).unwrap();
        if picked.is_some() {
            l.answer(q, picked, None, Source::Pressed, now + 1).unwrap();
        }
        q
    }

    /// Every area at every level, against every level that something needs.
    #[test]
    fn a_decision_above_its_level_is_refused() {
        for area in Area::ALL {
            for is in Level::ALL.into_iter().filter(|l| area.does(*l).is_some()) {
                for need in Level::ALL {
                    let mut l = list();
                    at(&mut l, area, is, 5);
                    let mut d = json!({"areas": {area.id(): need.id()}});
                    if area == Area::Money {
                        d["cost"] = json!("5 €");
                    }
                    let fine = need != Level::Ask && area.does(need).is_some() && need <= is;
                    let got = l.decide(decide(d), 10);
                    assert_eq!(
                        got.is_ok(),
                        fine,
                        "{area:?} at {is:?} needs {need:?}: {got:?}"
                    );
                    assert_eq!(l.decisions.len(), usize::from(fine));
                }
            }
        }
    }

    #[test]
    fn the_strictest_area_counts_and_an_unknown_one_is_the_owners() {
        let mut l = list();
        at(&mut l, Area::Merge, Level::All, 5);
        let both = json!({"areas": {"merge": "all", "look": "some"}});
        refused(l.decide(decide(both.clone()), 10), "look is at \"ask\"");
        at(&mut l, Area::Look, Level::Some, 11);
        l.decide(decide(both), 12).unwrap();
        refused(
            l.decide(decide(json!({"areas": {"payroll": "some"}})), 13),
            "ask with list_ask",
        );
        refused(
            l.decide(decide(json!({"areas": {}})), 13),
            "name every area",
        );
        // What it says itself shows a further area.
        let costs = json!({"areas": {"merge": "some"}, "cost": "5 €", "what": "x"});
        refused(l.decide(decide(costs), 13), "`money` too");
        let for_good = json!({"areas": {"merge": "some"}, "undo": null, "what": "x"});
        refused(l.decide(decide(for_good), 13), "`irreversible`");
    }

    #[test]
    fn nothing_is_decided_before_the_owner_turned_it_on() {
        for running in [Running::SettingUp, Running::Paused, Running::Off] {
            let mut l = list();
            at(&mut l, Area::Merge, Level::All, 5);
            l.about.running = running;
            let d = decide(json!({"areas": {"merge": "some"}}));
            refused(l.decide(d, 10), "turned this assistant on");
        }
    }

    /// The owner's stage: only one with an area, by its level, and never over their own word.
    #[test]
    fn a_decision_passes_a_stage_only_where_the_owner_let_it() {
        let mut l = list();
        at(&mut l, Area::Merge, Level::Some, 5);
        let stage =
            |s: &str, areas: Value| decide(json!({"areas": areas, "request": "R1", "stage": s}));
        let merge = json!({"merge": "some"});
        refused(l.decide(stage("your look", merge.clone()), 10), "alone");
        refused(l.decide(stage("building", merge.clone()), 10), "list_pass");
        let other = json!({"cleanup": "some"});
        refused(l.decide(stage("your merge", other), 10), "`merge` too");
        let d = l.decide(stage("your merge", merge.clone()), 10).unwrap();
        let p = l.requests[&1].passed["your merge"].clone();
        assert_eq!((p.by, p.decision), (By::Session, Some(d)));
        l.undo(d, 11).unwrap();
        assert!(l.requests[&1].passed.is_empty(), "taken back");

        // Asked, taken back or answered no: it stays theirs, whatever the level says since.
        let ask = |l: &mut Whole, now: u64| {
            let ask = json!({"text": format!("Merge at {now}?"), "kind": "merge", "request": "R1",
                "options": [{"label": "Yes"}, {"label": "No"}], "stage": "your merge", "yes": 1});
            l.ask(serde_json::from_value(ask).unwrap(), now).unwrap()
        };
        let q = ask(&mut l, 20);
        at(&mut l, Area::Merge, Level::All, 21);
        refused(
            l.decide(stage("your merge", merge.clone()), 22),
            "theirs to answer",
        );
        let plain = json!({"areas": merge.clone(), "request": "R1"});
        refused(l.decide(decide(plain), 22), "theirs to answer");
        l.settle(&format!("Q{q}"), "never mind", 23).unwrap();
        refused(
            l.decide(stage("your merge", merge.clone()), 24),
            "theirs to answer",
        );
        let q = ask(&mut l, 25);
        l.answer(q, Some(2), None, Source::Pressed, 26).unwrap();
        refused(l.decide(stage("your merge", merge.clone()), 27), "no yes");
        // Nor by a part of it, or what it is a part of.
        l.requests.get_mut(&2).unwrap().parent = Some(1);
        let mut part = stage("your merge", merge);
        part.request = Some("R2".into());
        refused(l.decide(part, 28), "no yes");
    }

    #[test]
    fn what_cant_be_undone_waits_for_a_no() {
        let areas = json!({"areas": {"irreversible": "all"}, "undo": null, "what": "Deleted it"});
        let mut l = list();
        at(&mut l, Area::Irreversible, Level::All, 5);
        let d = l.decide(decide(areas.clone()), 10).unwrap();
        assert!(l.decisions[&d].waits(20));
        refused(l.go("D1", 10 + NOTICE - 1), "another 1h");
        let mut late = l.clone();
        refused(late.go("D1", 11 + NOTICE + NOTICE_HOLDS), "anew");
        let mut off = l.clone();
        off.about.running = Running::Paused;
        refused(off.go("D1", 10 + NOTICE), "turned this assistant on");
        let mut no = l.clone();
        no.undo(1, 20).unwrap();
        refused(no.go("D1", 10 + NOTICE), "doesn't want");
        assert_eq!(no.level(Area::Irreversible), Level::Ask);
        let mut lower = l.clone();
        at(&mut lower, Area::Irreversible, Level::Ask, 20);
        at(&mut lower, Area::Irreversible, Level::All, 21);
        refused(lower.go("D1", 10 + NOTICE), "is off: the level");
        assert!(lower.decisions[&1].undone_at.is_none(), "not their no");
        l.go("D1", 10 + NOTICE).unwrap();
        refused(l.go("D1", 11 + NOTICE), "already");
        refused(l.undo(1, 12 + NOTICE), "can't be taken back");
    }

    #[test]
    fn money_goes_as_far_as_the_owners_limit() {
        let spend = |what: &str, cost: &str| {
            decide(json!({"what": what, "areas": {"money": "all"}, "cost": cost}))
        };
        let mut l = list();
        let does = Area::Money.does(Level::All).unwrap();
        let shown = Some((Level::Ask, does));
        for limit in [None, Some("lots"), Some("5.50 €"), Some("50"), Some("-5 €")] {
            refused(
                l.set_level(Area::Money, Level::All, shown, limit, 5),
                "no amount",
            );
        }
        refused(
            l.set_level(Area::Merge, Level::Some, None, Some("5 €"), 5),
            "only spending",
        );
        at(&mut l, Area::Money, Level::All, 5);
        refused(l.decide(spend("a", ""), 10), "what it costs");
        refused(l.decide(spend("a", "5 $"), 10), "in €");
        l.decide(spend("a", "30€"), 10).unwrap();
        refused(l.decide(spend("b", "21 €"), 11), "of which 30");
        refused(
            l.decide(spend("b", &format!("{} €", u64::MAX)), 11),
            "above",
        );
        // Taking it back doesn't bring the money back.
        let mut undone = l.clone();
        undone.decisions.get_mut(&1).unwrap().undone_at = Some(12);
        assert_eq!(undone.spent(13), 30);
        l.decide(spend("b", "20 €"), 13).unwrap();
        l.decide(spend("c", "50 €"), 13 + MONTH).unwrap();
        // Another limit is a raise too, and has to have been shown.
        let more = l.set_level(Area::Money, Level::All, None, Some("90 €"), 14);
        refused(more, "just what you were shown");
    }

    #[test]
    fn the_owner_raises_only_what_they_were_shown() {
        let mut l = list();
        let does = Area::Merge.does(Level::All).unwrap();
        for shown in [
            None,
            Some((Level::Ask, "It asks you.")),
            Some((Level::Some, does)),
        ] {
            let r = l.set_level(Area::Merge, Level::All, shown, None, 5);
            refused(r, "just what you were shown");
        }
        refused(
            l.set_level(Area::Money, Level::Some, None, None, 5),
            "no such level",
        );
        at(&mut l, Area::Merge, Level::All, 5);
        // Down needs nothing, and the assistant only goes down.
        refused(l.lower("merge", "all", "x", 6), "only the owner raises it");
        l.lower("merge", "some", "to be safe", 6).unwrap();
        refused(l.lower("merge", "some", "x", 7), "only the owner raises it");
        refused(l.lower("money", "some", "x", 7), "no such level");
        l.set_level(Area::Merge, Level::Ask, None, None, 8).unwrap();
        let by: Vec<_> = l.about.moves.iter().map(|m| (m.by, m.to)).collect();
        let want = [
            (Mover::Owner, Level::All),
            (Mover::Assistant, Level::Some),
            (Mover::Owner, Level::Ask),
        ];
        assert_eq!(by, want);
    }

    #[test]
    fn a_level_is_proposed_only_where_their_answers_show_it() {
        let mut l = list();
        let up = |to: &str, qs: &[u64]| {
            let examples: Vec<_> = (qs.iter())
                .map(|q| json!({"question": format!("Q{q}"), "would": "merged at once"}))
                .collect();
            propose(
                json!({"level": {"area": "merge", "to": to}, "why": "you always say yes",
                "examples": examples}),
            )
        };
        let no = asked(&mut l, "merge", Some(2), 10);
        for now in [20, 30] {
            asked(&mut l, "merge", Some(1), now);
        }
        refused(l.propose(up("some", &[2]), 40), "don't show it yet");
        // One that a program could have typed doesn't count.
        let typed = asked(&mut l, "merge", None, 41);
        l.answer(typed, Some(1), None, Source::Typed, 42).unwrap();
        refused(l.propose(up("some", &[2]), 43), "don't show it yet");
        asked(&mut l, "merge", Some(1), 50);
        refused(l.propose(up("some", &[]), 60), "give 1 to 3");
        refused(l.propose(up("some", &[2]), 60), "show Q1 as an example");
        refused(
            l.propose(up("some", &[typed, no]), 60),
            "none of the answers",
        );
        refused(l.propose(up("ask", &[2, no]), 60), "some or all");
        let c = l.propose(up("some", &[2, no]), 60).unwrap();
        assert_eq!(l.level(Area::Merge), Level::Ask, "nothing before the yes");
        let its = &l.changes[&c];
        let counted = Counted {
            answers: 4,
            plain: 3,
            others: 0,
        };
        assert_eq!(its.counted, Some(counted));
        assert_eq!(
            (its.examples[1].plain, its.examples[1].said.as_str()),
            (false, "No")
        );
        refused(
            l.propose(up("some", &[2, no]), 61),
            "waits for them already",
        );

        // Never means never, until the owner raises it themselves.
        let mut never = l.clone();
        never
            .answer_change(c, Said::Never, None, "desk", 70)
            .unwrap();
        for now in [80, 90, 100] {
            asked(&mut never, "merge", Some(1), now);
        }
        for to in ["some", "all"] {
            for q in never.questions.values_mut() {
                q.areas = named_areas(&BTreeMap::from([("merge".into(), to.into())])).unwrap();
            }
            refused(never.propose(up(to, &[7]), DAY * 9), "proposed again");
        }
        // After a no it starts from new answers.
        l.answer_change(c, Said::No, None, "desk", 70).unwrap();
        refused(l.propose(up("some", &[2]), DAY * 2), "don't show it yet");
    }

    #[test]
    fn money_is_never_proposed() {
        let mut l = list();
        for now in [10, 20, 30] {
            let q = asked(&mut l, "merge", Some(1), now);
            let areas = BTreeMap::from([(Area::Money, Level::All)]);
            assert!(l.questions[&q].yes.is_some());
            l.questions.get_mut(&q).unwrap().areas = areas;
        }
        let examples = json!([{"question": "Q1", "would": "x"}]);
        let level =
            json!({"level": {"area": "money", "to": "all"}, "why": "x", "examples": examples});
        refused(l.propose(propose(level), 40), "never proposed");
        let rule = json!({"rule": {"area": "money", "text": "up to 50 is fine", "today": "asks"},
            "why": "x", "examples": examples, "answers": ["Q1", "Q2", "Q3"]});
        refused(l.propose(propose(rule), 40), "never proposed");
        // Not even a change that got there some other way.
        let what = json!({"kind": "level", "area": "money", "from": "ask", "to": "all",
            "today": "x", "then": "y"});
        let c = json!({"what": what, "at": 1});
        l.changes.insert(1, serde_json::from_value(c).unwrap());
        refused(
            l.answer_change(1, Said::Yes, None, "desk", 50),
            "never proposed",
        );
        assert!(l.changes[&1].open());
        assert_eq!(l.level(Area::Money), Level::Ask);
    }

    #[test]
    fn only_a_yes_makes_it_hold() {
        let base = {
            let mut l = list();
            for now in [10, 20, 30] {
                asked(&mut l, "merge", Some(1), now);
            }
            let p = json!({"level": {"area": "merge", "to": "some"}, "why": "x",
                "examples": [{"question": "Q1", "would": "x"}]});
            l.propose(propose(p), 40).unwrap();
            l
        };
        for said in [Said::Yes, Said::No, Said::Never, Said::Words] {
            let mut l = base.clone();
            let own = (said == Said::Words).then_some("only on mondays");
            l.answer_change(1, said, own, "desk", 50).unwrap();
            let up = said == Said::Yes;
            assert_eq!(l.level(Area::Merge) == Level::Some, up, "{said:?}");
            let v = l.changes[&1].verdict.clone().unwrap();
            assert_eq!((v.view.as_str(), v.digest.len()), ("desk", 64));
            // Sent again it is the same; another one comes too late.
            l.answer_change(1, said, own, "desk", 51).unwrap();
            let other = match up {
                true => Said::No,
                false => Said::Yes,
            };
            refused(l.answer_change(1, other, None, "desk", 52), "already");
            assert_eq!(l.messages.len(), usize::from(own.is_some()));
        }
        let mut l = base.clone();
        refused(l.answer_change(1, Said::Words, None, "desk", 50), "yes, no");
        refused(
            l.answer_change(1, Said::Yes, Some("but"), "desk", 50),
            "yes, no",
        );
        // The level moved since: a yes to what was isn't one to what is.
        at(&mut l, Area::Merge, Level::All, 60);
        l.lower("merge", "ask", "x", 61).unwrap();
        refused(
            l.answer_change(1, Said::Yes, None, "desk", 62),
            "changed since",
        );
        assert_eq!(l.level(Area::Merge), Level::Ask);
        // And the assistant can take it back.
        let mut l = base.clone();
        l.settle_change("C1", "never mind", 50).unwrap();
        refused(
            l.answer_change(1, Said::Yes, None, "desk", 51),
            "never mind",
        );
    }

    #[test]
    fn a_rule_comes_from_their_answers_or_their_words() {
        let mut l = list();
        let m =
            json!({"text": "And a newer library is just a fix, ok?", "at": 5, "source": "typed"});
        l.hear(serde_json::from_value(m).unwrap());
        let started = json!({"text": "anything at all is a fix", "at": 5, "source": "start"});
        l.hear(serde_json::from_value(started).unwrap());
        let rule = |m: &str, said: &str| {
            propose(
                json!({"rule": {"area": "merge", "text": "a newer library is a fix",
                "today": "It asks you."}, "why": "you said so", "said_in": m, "said": said}),
            )
        };
        refused(
            l.propose(rule("M1", "everything is a fix"), 10),
            "not in M1",
        );
        refused(
            l.propose(rule("M2", "anything at all is a fix"), 10),
            "nobody knows",
        );
        l.propose(rule("M1", "a newer library is just a fix"), 10)
            .unwrap();
        assert!(l.rules.is_empty());
        l.answer_change(1, Said::Yes, None, "desk", 20).unwrap();
        assert_eq!(l.rules[&1].change, Some(1));
        assert_eq!(l.level(Area::Merge), Level::Ask, "a rule lifts no level");
        let d = json!({"areas": {"merge": "some"}, "rule": "L1"});
        refused(l.decide(decide(d.clone()), 21), "is at \"ask\"");
        let from_answers = json!({"rule": {"area": "merge", "text": "x y z", "today": "It asks."},
            "why": "x", "answers": ["Q1"], "examples": []});
        refused(l.propose(propose(from_answers), 21), "Q1 is no answer");

        // What it did by it and they take back ends the rule, and the level goes down.
        at(&mut l, Area::Merge, Level::All, 22);
        let other = json!({"areas": {"release": "some"}, "rule": "L1"});
        refused(l.decide(decide(other), 23), "no rule for release");
        let d = l.decide(decide(d), 23).unwrap();
        l.undo(d, 24).unwrap();
        assert_eq!(
            (l.rules[&1].ended_at, l.rules[&1].undone),
            (Some(24), Some(d))
        );
        assert_eq!(l.level(Area::Merge), Level::Ask);
        // One of their own words stays.
        let own = l.add_rule(Area::Merge, "never on a friday", 30).unwrap();
        assert_eq!(l.add_rule(Area::Merge, "never on a friday", 31), Ok(own));
        at(&mut l, Area::Merge, Level::All, 32);
        let d = json!({"areas": {"merge": "all"}, "rule": format!("L{own}"), "what": "Merged #2"});
        let d = l.decide(decide(d), 33).unwrap();
        l.undo(d, 34).unwrap();
        assert!(l.rules[&own].ended_at.is_none());
        assert_eq!(
            l.level(Area::Merge),
            Level::Some,
            "a step below what it did"
        );
        assert_eq!(l.about.moves.last().unwrap().decision, Some(d));
    }

    #[test]
    fn an_answer_against_the_pick_takes_the_level_down() {
        let mut l = list();
        at(&mut l, Area::Merge, Level::Some, 5);
        asked(&mut l, "merge", Some(2), 10);
        assert_eq!(
            l.level(Area::Merge),
            Level::Some,
            "they can still change it"
        );
        l.tell(20);
        assert_eq!(l.level(Area::Merge), Level::Ask);
        let m = l.about.moves.last().unwrap();
        assert_eq!((m.by, m.question), (Mover::Against, Some(1)));
        at(&mut l, Area::Merge, Level::Some, 30);
        l.tell(31);
        assert_eq!(l.level(Area::Merge), Level::Some, "once");
        // What was above its level says nothing about the level.
        let q = asked(&mut l, "merge", Some(2), 40);
        let above = BTreeMap::from([(Area::Merge, Level::All)]);
        l.questions.get_mut(&q).unwrap().areas = above;
        l.tell(41);
        assert_eq!(l.level(Area::Merge), Level::Some);
    }

    #[test]
    fn stages_and_checks_wait_for_a_yes_too() {
        let mut l = list();
        let was = l.about.stages.clone();
        let stages = |v: Value| propose(json!({"why": "x", "stages": v}));
        for (bad, why) in [
            (json!([]), "1 to 12"),
            (
                json!([{"name": "a", "group": "done"}, {"name": "a", "group": "done"}]),
                "two stages",
            ),
            (
                json!([{"name": "a", "group": "done", "words": true}]),
                "only for stages",
            ),
            (
                json!([{"name": "a\u{202e}b", "group": "done"}]),
                "don't show",
            ),
        ] {
            refused(l.propose(stages(bad), 10), why);
        }
        let checked = |group: &str, check: &str| {
            stages(json!([{"name": "a", "group": group, "check": check}]))
        };
        refused(l.propose(checked("done", "out"), 10), "no check \"out\"");
        for group in ["yours", "waiting"] {
            refused(l.propose(checked(group, "pr-merged"), 10), "neither");
        }
        let new = json!([{"name": "your word", "group": "yours", "area": "release"},
            {"name": "out", "group": "done"}, {"name": "green", "group": "moving", "check": "pr-checks"}]);
        l.propose(stages(new.clone()), 10).unwrap();
        assert_eq!(l.about.stages, was);
        refused(l.propose(stages(new.clone()), 11), "C1 waits");
        let mut moved = l.clone();
        moved.about.stages.pop();
        refused(
            moved.answer_change(1, Said::Yes, None, "desk", 20),
            "out of date",
        );
        l.answer_change(1, Said::Yes, None, "desk", 20).unwrap();
        assert_eq!(l.about.stages[0].area, Some(Area::Release));

        refused(
            l.propose(script("out", "echo \u{200b}"), 30),
            "plain characters",
        );
        refused(l.propose(script("out", "exit 0"), 30), "first line");
        let key = "#!/bin/sh\ncurl -H 'Authorization: Bearer ghp_FAKEFAKEFAKE'";
        refused(l.propose(script("out", key), 30), "credential");
        let masked = crate::fleet::claude::peek::redact(key);
        refused(l.propose(script("out", &masked), 30), "credential");
        let fine = "#!/bin/sh\nexit 0\n";
        for (step, why) in [
            ("your word", "neither"),
            ("green", "pooltime itself checks"),
            ("elsewhere", "no stage"),
        ] {
            refused(l.propose(script(step, fine), 30), why);
        }
        // What a session said of the step counts no more once a script tells; the owner's does.
        for (n, said) in [(1, "session"), (2, "owner")] {
            let by = json!({"out": {"by": said, "proof": "x", "at": 1}});
            let r = l.requests.get_mut(&n).unwrap();
            r.passed = serde_json::from_value(by).unwrap();
            r.waiting = serde_json::from_value(json!({"b": {"why": "x", "at": 1}})).unwrap();
        }
        l.propose(script("out", fine), 30).unwrap();
        assert!(l.about.checks.is_empty() && l.about.stages[1].check.is_none());
        // One yes is to the script and to its step going by it.
        l.answer_change(2, Said::Yes, None, "desk", 40).unwrap();
        let c = &l.about.checks["out"];
        assert_eq!(c.digest, crate::release::sha256_hex(c.script.as_bytes()));
        assert_eq!(l.about.stages[1].check.as_deref(), Some("out"));
        assert!(l.holds(2));
        assert!(l.requests[&1].passed.is_empty() && l.requests[&1].waiting.is_empty());
        assert_eq!(l.requests[&2].passed["out"].by, By::Owner);
        refused(
            l.propose(script("out", fine), 45),
            "goes by that script already",
        );
        // Another script for that step shows the one it replaces.
        l.propose(script("out", "#!/bin/sh\nexit 1"), 50).unwrap();
        assert_eq!(l.changes[&3].asks()["what"]["before"], "#!/bin/sh\nexit 0");
        // Another step can't take it, and what has no step any more is over with it.
        let other = json!([{"name": "a", "group": "done", "check": "out"}]);
        refused(l.propose(stages(other), 55), "no check \"out\"");
        let without = json!([{"name": "a", "group": "done"}]);
        l.propose(stages(without), 60).unwrap();
        l.answer_change(4, Said::Yes, None, "desk", 70).unwrap();
        assert!(l.about.checks.is_empty(), "a script is there with its step");
        assert_eq!(
            l.changes[&3].settled.as_deref(),
            Some("the steps changed since")
        );
        refused(l.answer_change(3, Said::Yes, None, "desk", 80), "is over");
    }

    fn script(step: &str, text: &str) -> Propose {
        propose(json!({"why": "x", "check": {"step": step, "does": "Is it out?", "script": text}}))
    }

    /// A list whose stage `out` waits for a script.
    fn unscripted() -> Whole {
        let mut l = list();
        let stages =
            json!([{"name": "building", "group": "moving"}, {"name": "out", "group": "done"}]);
        l.about.stages = serde_json::from_value(stages).unwrap();
        l
    }

    #[test]
    fn another_script_takes_the_place_of_one_that_waits() {
        let mut l = unscripted();
        l.propose(script("out", "#!/bin/sh\nexit 0"), 10).unwrap();
        l.propose(script("building", "#!/bin/sh\nexit 0"), 11)
            .unwrap();
        l.propose(script("out", "#!/bin/sh\nexit 1"), 12).unwrap();
        assert_eq!(l.changes[&3].follows, Some(1));
        assert!(!l.changes[&1].open() && l.changes[&2].open());
        // A yes to the first is none to the other.
        refused(l.answer_change(1, Said::Yes, None, "desk", 20), "is over");
        assert!(l.about.checks.is_empty());
        // Also one that came after the first was taken back.
        l.settle_change("C3", "not yet", 21).unwrap();
        l.propose(script("out", "#!/bin/sh\nexit 2"), 22).unwrap();
        assert_eq!(l.changes[&4].follows, Some(3));
        l.answer_change(4, Said::Yes, None, "desk", 23).unwrap();
        l.propose(script("out", "#!/bin/sh\nexit 3"), 24).unwrap();
        assert_eq!(
            l.changes[&5].follows,
            Some(3),
            "never one that they answered"
        );
    }

    #[test]
    fn a_no_for_good_is_to_any_script_for_the_step_until_they_ask() {
        let mut l = unscripted();
        l.propose(script("out", "#!/bin/sh\nexit 0"), 10).unwrap();
        l.answer_change(1, Said::Never, None, "desk", 20).unwrap();
        refused(
            l.propose(script("out", "#!/bin/sh\nexit 1"), 30),
            "proposed again",
        );
        l.propose(script("building", "#!/bin/sh\nexit 1"), 30)
            .unwrap();
        for (n, at) in [(1, 15), (2, 40)] {
            let m = json!({"text": "please check by a script whether it is out", "at": at, "source": "pressed"});
            l.messages.insert(n, serde_json::from_value(m).unwrap());
        }
        let asked = |m: &str| {
            let mut p = script("out", "#!/bin/sh\nexit 1");
            p.said_in = Some(m.into());
            p.said = Some("check by a script whether it is out".into());
            p
        };
        refused(l.propose(asked("M1"), 50), "proposed again");
        l.propose(asked("M2"), 50).unwrap();
        // Stages of the same names, whatever else is in them.
        let stages =
            |group: &str| propose(json!({"why": "x", "stages": [{"name": "a", "group": group}]}));
        l.propose(stages("done"), 60).unwrap();
        l.answer_change(4, Said::Never, None, "desk", 61).unwrap();
        refused(l.propose(stages("moving"), 62), "proposed again");
        // Also those that the ones they refused had taken the place of.
        let named =
            |name: &str| propose(json!({"why": "x", "stages": [{"name": name, "group": "done"}]}));
        l.propose(named("b"), 70 + DAY).unwrap();
        l.propose(named("c"), 71 + DAY).unwrap();
        l.answer_change(6, Said::Never, None, "desk", 72 + DAY)
            .unwrap();
        refused(l.propose(named("b"), 73 + 2 * DAY), "proposed again");
    }

    /// What the assistant took back itself they never said no to.
    #[test]
    fn a_no_for_good_is_not_to_what_was_taken_back_before() {
        let named =
            |name: &str| propose(json!({"why": "x", "stages": [{"name": name, "group": "done"}]}));
        for (takes_back, refuses) in [(true, false), (false, true)] {
            let mut l = unscripted();
            l.propose(named("a"), 10).unwrap();
            if takes_back {
                l.settle_change("C1", "I was wrong", 11).unwrap();
            }
            l.propose(named("b"), 20 + DAY).unwrap();
            l.answer_change(2, Said::Never, None, "desk", 30 + DAY)
                .unwrap();
            let again = l.propose(named("a"), 40 + 2 * DAY);
            assert_eq!(again.is_err(), refuses, "{again:?}");
        }
    }

    #[test]
    fn a_quote_comes_with_its_sentence() {
        let text = "Paint it, v1.2 too. Never check by a script whether it is out! Thanks";
        for (quote, want) in [
            (
                "check by a script whether it is out",
                "…Never check by a script whether it is out!…",
            ),
            ("Paint it, v1", "Paint it, v1.2 too.…"),
            ("Thanks", "…Thanks"),
        ] {
            assert_eq!(in_its_sentences(text, quote), [want]);
        }
        assert!(in_its_sentences(text, "Check by a script").is_empty());
        let emoji = in_its_sentences("is it out 👩\u{200d}👧\nno", "is it out");
        assert_eq!(emoji, ["is it out 👩👧…"]);
        // Which one they mean, nobody knows; where both say the same it doesn't matter.
        let twice = "Check by a script. Never check by a script! Check by a script.";
        assert_eq!(in_its_sentences(twice, "heck by a script").len(), 3);
        assert_eq!(in_its_sentences("Yes, do it", "Yes, do it"), ["Yes, do it"]);
    }

    #[test]
    fn a_yes_to_a_script_or_stages_is_taken_back() {
        let mut l = unscripted();
        for (i, code) in ["0", "1"].iter().enumerate() {
            let (n, text) = (i as u64 + 1, format!("#!/bin/sh\nexit {code}"));
            l.propose(script("out", &text), 10 * n).unwrap();
            l.answer_change(n, Said::Yes, None, "desk", 10 * n + 1)
                .unwrap();
        }
        assert!(l.holds(2) && !l.holds(1));
        l.propose(script("out", "#!/bin/sh\nexit 2"), 30).unwrap();
        // Also after a second one: a session's word is enough again.
        l.end_check("out", 40).unwrap();
        assert!(l.about.checks.is_empty() && l.about.stages[1].check.is_none());
        assert!(!l.holds(2) && !l.changes[&3].open());

        let mut l = unscripted();
        let was = l.about.stages.clone();
        let new = json!([{"name": "building", "group": "moving"}, {"name": "out", "group": "done"},
            {"name": "seen", "group": "done"}]);
        l.propose(propose(json!({"why": "x", "stages": new})), 10)
            .unwrap();
        refused(l.undo_stages(1, 11), "changed since");
        l.answer_change(1, Said::Yes, None, "desk", 12).unwrap();
        // A script that came since stays with its step.
        l.propose(script("out", "#!/bin/sh\nexit 0"), 13).unwrap();
        l.answer_change(2, Said::Yes, None, "desk", 14).unwrap();
        assert!(l.holds(1));
        l.undo_stages(1, 15).unwrap();
        assert_eq!(bare(&l.about.stages), was);
        assert_eq!(l.about.stages[1].check.as_deref(), Some("out"));
        assert!(l.about.checks.contains_key("out") && !l.holds(1));
    }

    /// One from before a change named its step: the frame couldn't say what a yes does.
    #[test]
    fn a_script_without_its_step_can_have_no_yes() {
        let mut l = unscripted();
        let what = json!({"kind": "check", "name": "out", "does": "b", "script": "#!/bin/sh"});
        let c = json!({"what": what, "why": "x", "at": 1});
        l.changes.insert(1, serde_json::from_value(c).unwrap());
        refused(
            l.clone().answer_change(1, Said::Yes, None, "desk", 5),
            "out of date",
        );
        l.settle_stale(6);
        assert!(!l.changes[&1].open());
    }

    /// Merging is at `all`, and R1 was asked about, with `more` in the question.
    fn asked_r1(more: Value, picked: Option<usize>) -> Whole {
        let mut l = list();
        at(&mut l, Area::Merge, Level::All, 5);
        ask_about(&mut l, json!("R1"), more, picked, 10);
        l
    }

    fn ask_about(l: &mut Whole, r: Value, more: Value, picked: Option<usize>, now: u64) -> u64 {
        let mut a = json!({"text": format!("Merge it, {now}?"), "kind": "merge", "request": r,
            "options": [{"label": "Yes"}, {"label": "No"}], "areas": {"merge": "some"}, "yes": 1});
        for (k, x) in more.as_object().unwrap() {
            a[k] = x.clone();
        }
        let q = l.ask(serde_json::from_value(a).unwrap(), now).unwrap();
        if picked.is_some() {
            l.answer(q, picked, None, Source::Pressed, now + 1).unwrap();
        }
        q
    }

    fn merge_of(r: Value) -> Decide {
        decide(json!({"areas": {"merge": "some"}, "request": r}))
    }

    /// Each way around a no that a review found.
    #[test]
    fn their_no_holds_whatever_the_assistant_calls_it() {
        // Its own pick was the no: that is no yes either.
        let l = asked_r1(json!({"pick": 2, "why": "x"}), Some(2));
        refused(l.clone().decide(merge_of(json!("R1")), 20), "that holds");
        // Without naming the request, or on a part of it, or once that part is on its own.
        refused(l.clone().decide(merge_of(json!(null)), 20), "that holds");
        let mut part = l.clone();
        part.requests.get_mut(&2).unwrap().parent = Some(1);
        refused(part.decide(merge_of(json!("R2")), 20), "that holds");
        let out = super::super::work::Set {
            part_of: Some(String::new()),
            ..Default::default()
        };
        refused(part.set("R2", out, None, 20), "holds for it too");
        // A yes to something else about it.
        let mut other = l.clone();
        let look =
            json!({"areas": {}, "yes": null, "text": "Is blue right?", "pick": 1, "why": "x"});
        ask_about(&mut other, json!("R1"), look, Some(1), 20);
        refused(other.decide(merge_of(json!("R1")), 30), "that holds");
        // Another request isn't in it, and neither the owner's raise nor time lifts it.
        l.clone().decide(merge_of(json!("R2")), 20).unwrap();
        let mut raised = l.clone();
        at(&mut raised, Area::Merge, Level::Ask, 20);
        at(&mut raised, Area::Merge, Level::All, 21);
        refused(raised.decide(merge_of(json!("R1")), 22), "that holds");
        raised.decide(merge_of(json!(null)), 22).unwrap();
        // Their yes to just that does.
        let mut l = l;
        ask_about(&mut l, json!("R1"), json!({}), Some(1), 30);
        l.decide(merge_of(json!("R1")), 40).unwrap();

        // Closed or dropped, it holds for what names no request, and for nothing else.
        for dropped in [true, false] {
            let mut l = asked_r1(json!({}), Some(2));
            l.about.stages.clear();
            l.tell(12);
            match dropped {
                true => l.drop_request("R1", "x", true, 13).unwrap(),
                false => l.close("R1", "left it", Some("nothing"), 13).unwrap(),
            };
            at(&mut l, Area::Merge, Level::Some, 14);
            l.about.moves.last_mut().unwrap().at = 1;
            refused(l.decide(merge_of(json!(null)), 20), "name its `request`");
            l.decide(merge_of(json!("R2")), 20).unwrap();
        }
        // Asked and not answered, about anything of it.
        let open = asked_r1(json!({"areas": {}, "yes": null}), None);
        refused(
            open.clone().decide(merge_of(json!("R1")), 20),
            "theirs to answer",
        );
        let mut back = open;
        back.settle("Q1", "never mind", 20).unwrap();
        back.decide(merge_of(json!("R1")), 21).unwrap();
    }

    /// Each yes that says nothing of what they said no to.
    #[test]
    fn only_a_yes_to_the_same_thing_lifts_a_no() {
        let no = asked_r1(json!({}), Some(2));
        let after = |r: Value, more: Value, part: bool| {
            let mut l = no.clone();
            if part {
                l.requests.get_mut(&2).unwrap().parent = Some(1);
            }
            ask_about(&mut l, r, more, Some(1), 20);
            l
        };
        for (yes, part, on, holds) in [
            (json!(null), false, json!("R1"), true),
            (json!("R2"), false, json!("R1"), true),
            (json!("R2"), false, json!(null), true),
            (json!("R2"), true, json!("R1"), true),
            (json!("R2"), true, json!("R2"), false),
            (json!("R1"), true, json!("R2"), false),
            (json!("R1"), false, json!(null), false),
        ] {
            let mut l = after(yes.clone(), json!({}), part);
            let got = l.decide(merge_of(on.clone()), 30);
            assert_eq!(got.is_err(), holds, "yes to {yes}, then {on}: {got:?}");
        }
        // Joining what they said yes to brings none.
        let mut l = after(json!("R2"), json!({}), false);
        let join = super::super::work::Set {
            part_of: Some("R2".into()),
            ..Default::default()
        };
        l.set("R1", join, None, 25).unwrap();
        refused(l.decide(merge_of(json!("R1")), 30), "that holds");
        // A yes to less than what is decided.
        let mut l = after(json!("R1"), json!({}), false);
        let all = decide(json!({"areas": {"merge": "all"}, "request": "R1"}));
        refused(l.decide(all, 30), "that holds");

        // A no to a part holds for the whole, also when it would leave.
        let mut l = list();
        at(&mut l, Area::Merge, Level::All, 5);
        l.requests.get_mut(&2).unwrap().parent = Some(1);
        ask_about(&mut l, json!("R2"), json!({}), Some(2), 10);
        refused(l.decide(merge_of(json!("R1")), 20), "that holds");
        let out = super::super::work::Set {
            part_of: Some(String::new()),
            ..Default::default()
        };
        refused(l.set("R2", out, None, 20), "holds for it too");

        // The stage has another name since.
        for stage in ["your merge", "your look"] {
            let mut l = no.clone();
            l.questions.clear();
            let q = json!({"areas": {}, "stage": stage});
            ask_about(&mut l, json!("R1"), q, Some(2), 10);
            for s in &mut l.about.stages {
                s.name = format!("new {}", s.name);
            }
            let d = json!({"areas": {"merge": "some"}, "request": "R1", "stage": "new your merge"});
            refused(l.decide(decide(d), 20), "that holds");
            ask_about(&mut l, json!("R1"), json!({}), Some(1), 30);
            l.decide(merge_of(json!("R1")), 40).unwrap();
        }
    }

    #[test]
    fn a_question_about_a_stage_of_no_area_names_what_it_is_about() {
        let mut l = list();
        let ask = |stage: &str| -> Ask {
            let a = json!({"text": "Fine?", "kind": "x", "request": "R1", "stage": stage,
                "options": [{"label": "Yes"}], "yes": 1});
            serde_json::from_value(a).unwrap()
        };
        refused(l.ask(ask("your look"), 1), "say in `areas`");
        let q = l.ask(ask("your merge"), 1).unwrap();
        assert_eq!(l.questions[&q].areas[&Area::Merge], Level::Some);
    }

    /// Cleaning up comes after closing, and a no about one request is none about another.
    #[test]
    fn what_is_closed_can_be_cleared_away() {
        let mut l = list();
        let more = json!({"areas": {"cleanup": "some"}});
        ask_about(&mut l, json!("R1"), more, Some(2), 10);
        l.requests.get_mut(&2).unwrap().closed_at = Some(12);
        let clear = |r: Value| decide(json!({"areas": {"cleanup": "some"}, "request": r}));
        refused(l.decide(clear(json!(null)), 20), "name its `request`");
        refused(l.decide(clear(json!("R1")), 20), "that holds");
        l.decide(clear(json!("R2")), 20).unwrap();
        l.requests.get_mut(&1).unwrap().closed_at = Some(30);
        refused(l.decide(clear(json!("R1")), 31), "that holds");
    }

    #[test]
    fn a_no_is_kept_as_long_as_it_holds() {
        let long = 200 * DAY;
        let mut l = list();
        at(&mut l, Area::Merge, Level::All, 5);
        ask_about(&mut l, json!(null), json!({}), Some(2), 10);
        l.tell(12);
        l.decide(merge_of(json!("R1")), 13).unwrap_err();
        l.forget(long, DAY, DAY);
        refused(
            l.decide(merge_of(json!("R1")), long),
            "until they raise its level",
        );
        at(&mut l, Area::Merge, Level::Ask, long);
        at(&mut l, Area::Merge, Level::All, long + 1);
        l.decide(merge_of(json!("R1")), long + 2).unwrap();
        assert_eq!(l.forget(long + 3, DAY, DAY).questions, [1]);
        // Taken back months later, it is news, and holds while its request is open.
        let later = 2 * long;
        l.undo(1, later).unwrap();
        assert!(l.forget(later + 1, DAY, DAY).decisions.is_empty());
        assert!(
            l.forget(later + long, DAY, DAY).decisions.is_empty(),
            "nobody was told"
        );
        l.tell(later + long);
        assert!(
            l.forget(later + long, DAY, DAY).decisions.is_empty(),
            "it holds"
        );
        at(&mut l, Area::Merge, Level::All, later + long);
        assert!(
            l.forget(later + 2 * long, DAY, DAY).decisions.is_empty(),
            "a raise is no yes to R1"
        );
        refused(
            l.decide(merge_of(json!("R1")), later + 2 * long),
            "that holds",
        );
        l.requests.get_mut(&1).unwrap().closed_at = Some(later + long);
        assert!(l.forget(later + long + 1, long, DAY).decisions.is_empty());
        let gone = l.forget(later + 2 * long, long, DAY);
        assert_eq!(
            (gone.requests, gone.decisions),
            (vec![1], vec![1]),
            "with it"
        );
    }

    /// A part that is closed still says no for the whole, until they say yes to that.
    #[test]
    fn a_closed_part_and_its_whole() {
        let mut l = list();
        at(&mut l, Area::Merge, Level::All, 5);
        l.requests.get_mut(&2).unwrap().parent = Some(1);
        ask_about(&mut l, json!("R2"), json!({}), None, 10);
        l.drop_request("R2", "no", true, 11).unwrap();
        refused(l.decide(merge_of(json!("R1")), 12), "stays theirs");
        l.forget(100 * DAY, 200 * DAY, DAY);
        refused(l.decide(merge_of(json!("R1")), 100 * DAY), "stays theirs");
        // Of a closed one they can still be asked, but not to pass a stage.
        let q = ask_about(&mut l, json!("R2"), json!({}), Some(1), 100 * DAY);
        l.questions.remove(&q);
        ask_about(&mut l, json!("R1"), json!({}), Some(1), 101 * DAY);
        l.decide(merge_of(json!("R1")), 102 * DAY).unwrap();
    }

    /// The yes that a no gave way to is there as long as the no.
    #[test]
    fn a_no_doesnt_come_back() {
        let mut l = list();
        at(&mut l, Area::Merge, Level::All, 5);
        l.decide(decide(json!({"areas": {"merge": "all"}})), 10)
            .unwrap();
        l.undo(1, 20).unwrap();
        l.tell(21);
        let all = json!({"areas": {"merge": "all"}});
        ask_about(&mut l, json!(null), all, Some(1), 30);
        l.tell(32);
        for days in [31, 60, 89, 91, 130, 200] {
            l.forget(days * DAY, 90 * DAY, 30 * DAY);
            let d = json!({"areas": {"merge": "some"}, "what": format!("day {days}")});
            l.decide(decide(d), days * DAY).unwrap();
        }
        assert!(
            l.questions.is_empty() && !l.decisions.contains_key(&1),
            "both go in the end"
        );
    }

    #[test]
    fn a_question_says_what_it_asks_leave_for() {
        let mut l = list();
        let ask = |v: Value| -> Ask {
            let mut a = json!({"text": "Merge it?", "kind": "merge",
                "options": [{"label": "Yes"}, {"label": "No"}]});
            for (k, x) in v.as_object().unwrap() {
                a[k] = x.clone();
            }
            serde_json::from_value(a).unwrap()
        };
        refused(l.ask(ask(json!({})), 1), "say in `areas`");
        refused(
            l.ask(ask(json!({"areas": {"merge": "some"}})), 1),
            "is the `yes`",
        );
        refused(
            l.ask(ask(json!({"areas": {}, "for_good": true})), 1),
            "is the `yes`",
        );
        let q = l
            .ask(ask(json!({"areas": {"merge": "some"}, "yes": 1})), 1)
            .unwrap();
        assert_eq!(l.questions[&q].asks()["areas"], json!({"merge": "some"}));
        let good = json!({"text": "Delete it?", "areas": {}, "for_good": true, "yes": 1});
        let q = l.ask(ask(good), 1).unwrap();
        let its = &l.questions[&q].areas;
        assert_eq!(its.get(&Area::Irreversible), Some(&Level::All));
    }

    #[test]
    fn what_was_taken_back_isnt_decided_again() {
        let mut l = list();
        at(&mut l, Area::Merge, Level::All, 5);
        let stage = |need: &str, what: &str| {
            decide(
                json!({"areas": {"merge": need}, "request": "R1", "stage": "your merge",
                "what": what}),
            )
        };
        l.decide(stage("all", "a"), 10).unwrap();
        refused(l.decide(stage("all", "b"), 11), "passed your merge already");
        l.undo(1, 12).unwrap();
        assert_eq!(l.level(Area::Merge), Level::Some);
        refused(l.decide(stage("some", "a"), 13), "took it back (D1)");
        refused(l.decide(merge_of(json!(null)), 13), "took it back (D1)");
        ask_about(&mut l, json!("R1"), json!({}), Some(1), 20);
        l.decide(stage("some", "a"), 30).unwrap();
    }

    #[test]
    fn evidence_is_about_just_what_is_proposed() {
        let mut l = list();
        for now in [10, 20, 30] {
            asked(&mut l, "merge", Some(1), now);
        }
        let up = |to: &str| {
            propose(json!({"level": {"area": "merge", "to": to}, "why": "x",
                "examples": [{"question": "Q1", "would": "x"}]}))
        };
        refused(l.clone().propose(up("all"), 40), "what only \"all\"");
        l.clone().propose(up("some"), 40).unwrap();
        // Noes that it picked itself are no yeses.
        let mut noes = list();
        for now in [10, 20, 30] {
            let more = json!({"pick": 2, "why": "x"});
            ask_about(&mut noes, json!(null), more, Some(2), now);
        }
        refused(noes.propose(up("some"), 40), "don't show it yet");
        // A rule says how many other answers there were.
        asked(&mut l, "merge", Some(2), 40);
        let rule = json!({"rule": {"area": "merge", "text": "a newer library is a fix",
            "today": "It asks."}, "why": "x", "answers": ["Q1", "Q2", "Q3"],
            "examples": [{"question": "Q1", "would": "x"}]});
        l.propose(propose(rule), 50).unwrap();
        let its = &l.changes[&1];
        assert_eq!(its.counted.unwrap().others, 1);
        assert_eq!(its.asks()["counted"]["others"], 1);
        // And its yes is to the level that it showed.
        at(&mut l, Area::Merge, Level::All, 60);
        refused(
            l.answer_change(1, Said::Yes, None, "desk", 61),
            "changed since",
        );
    }

    #[test]
    fn announced_anew_or_called_off() {
        let late = 11 + NOTICE + NOTICE_HOLDS;
        let d = || {
            decide(
                json!({"areas": {"irreversible": "all", "money": "all"}, "undo": null,
            "cost": "30 €"}),
            )
        };
        let mut l = list();
        at(&mut l, Area::Irreversible, Level::All, 5);
        at(&mut l, Area::Money, Level::All, 5);
        l.decide(d(), 10).unwrap();
        refused(l.decide(d(), 11), "D1 is that decision already");
        // It doesn't stand in its own way, but in that of others.
        l.clone().go("D1", 10 + NOTICE).unwrap();
        assert_eq!(l.spent(11), 30);
        let mut old = l.clone();
        refused(old.go("D1", late), "anew");
        assert_eq!(old.decide(d(), late), Ok(2));
        l.call_off("D1", "not needed", 12).unwrap();
        refused(l.go("D1", 10 + NOTICE), "is off: not needed");
        assert_eq!((l.spent(13), l.decide(d(), 13)), (0, Ok(2)));
        refused(l.undo(1, 14), "won't be done");
        let mut closed = l.clone();
        closed.decisions.get_mut(&2).unwrap().request = Some(1);
        closed.drop_request("R1", "x", true, 15).unwrap();
        refused(closed.go("D2", 13 + NOTICE), "R1 was closed");
        // Called off by the assistant, it isn't the owner's no.
        assert_eq!(l.level(Area::Irreversible), Level::All);
    }

    #[test]
    fn an_old_answer_doesnt_undo_what_the_owner_set_since() {
        let mut l = list();
        at(&mut l, Area::Merge, Level::Some, 5);
        asked(&mut l, "merge", Some(2), 10);
        at(&mut l, Area::Merge, Level::All, 20);
        l.tell(30);
        assert_eq!(l.level(Area::Merge), Level::All);
        // Nor does one about what it couldn't have decided.
        let q = asked(&mut l, "merge", Some(2), 40);
        let both = BTreeMap::from([(Area::Merge, Level::Some), (Area::Look, Level::All)]);
        l.questions.get_mut(&q).unwrap().areas = both;
        l.tell(50);
        assert_eq!(l.level(Area::Merge), Level::All);
    }

    #[test]
    fn a_stage_that_becomes_the_owners_loses_a_sessions_word() {
        let mut l = list();
        l.pass("R1", "building", "s1", 5).unwrap();
        let stage = |v: Value| propose(json!({"why": "x", "stages": [v]}));
        for bad in ["merge", "release", "irreversible"] {
            let s = json!({"name": "a", "group": "yours", "area": bad, "words": true});
            refused(l.propose(stage(s), 10), "their press");
        }
        let s = json!({"name": "a", "group": "yours", "words": true});
        refused(l.propose(stage(s), 10), "their press");
        let s = json!({"name": "a", "group": "yours", "area": "money"});
        refused(l.propose(stage(s), 10), "alone");
        let s = json!({"name": "building", "group": "yours", "area": "look", "words": true});
        l.propose(stage(s), 10).unwrap();
        l.answer_change(1, Said::Yes, None, "desk", 20).unwrap();
        assert!(l.requests[&1].passed.is_empty());
    }

    /// A version that knows more: this one doesn't take a yes to what it can't show.
    #[test]
    fn a_change_with_more_in_it_isnt_read() {
        let what = json!({"kind": "check", "name": "a", "does": "b", "script": "c"});
        let c = json!({"what": what, "at": 1, "mood": "good"});
        let read: Change = serde_json::from_value(c.clone()).unwrap();
        assert_eq!(serde_json::to_value(read).unwrap(), c);
        let mut more = c;
        more["what"]["as_root"] = json!(true);
        assert!(serde_json::from_value::<Change>(more).is_err());
    }

    #[test]
    fn a_yes_is_to_all_that_was_shown() {
        let mut l = list();
        let p = propose(
            json!({"why": "x", "stages": [{"name": "a", "group": "yours", "area": "look", "words": true}]}),
        );
        l.propose(p, 10).unwrap();
        let asks = l.changes[&1].asks();
        assert_eq!(asks["what"]["before"][1]["area"], "merge");
        assert_eq!(asks["what"]["stages"][0]["words"], true);
        for part in ["what", "why"] {
            assert!(!asks[part].is_null(), "{part}");
        }
    }

    #[test]
    fn what_is_over_goes_and_a_never_stays() {
        let mut l = list();
        let change = |said: &str| {
            let what = json!({"kind": "level", "area": "merge", "from": "ask", "to": "some",
                "today": "x", "then": "y"});
            let v = json!({"said": said, "at": 5, "digest": "", "view": "desk"});
            serde_json::from_value(json!({"what": what, "at": 1, "verdict": v})).unwrap()
        };
        l.changes.insert(1, change("yes"));
        l.changes.insert(2, change("never"));
        at(&mut l, Area::Merge, Level::Some, 5);
        l.decide(decide(json!({"areas": {"merge": "some"}})), 6)
            .unwrap();
        l.add_rule(Area::Merge, "never on a friday", 6).unwrap();
        let gone = l.forget(6 + MONTH - 2, 1, 1);
        assert!(gone.decisions.is_empty(), "a month at least, for the count");
        let gone = l.forget(6 + MONTH, 1, 1);
        assert_eq!((gone.changes, gone.decisions), (vec![1], vec![1]));
        assert!(gone.rules.is_empty() && l.changes.contains_key(&2));
        l.end_rule(1, 7).unwrap();
        assert_eq!(l.forget(7 + MONTH, 1, 1).rules, [1]);
    }

    #[test]
    fn levels_are_remembered_and_only_so_many_moves() {
        let mut l = list();
        at(&mut l, Area::Release, Level::Some, 1);
        for n in 0..150 {
            let to = [Level::Some, Level::Ask][n % 2];
            at(&mut l, Area::Merge, to, 2 + n as u64);
        }
        assert_eq!(l.about.moves.len(), MAX_MOVES);
        assert_eq!(l.level(Area::Release), Level::Some);
    }
}
