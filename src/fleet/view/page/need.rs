//! What a session waits for that no dialog asks: a question in its text, its "needs you" flag, or a plan.
//! What it wrote is read from its machine and shown whole, and the answer goes only to what was shown
//! ([`Way`]). Where nothing takes one from here, that is said, with the reason ([`Shut`]).
//!
//! All of it is a session's own word: nothing in it is an answer, and nothing is filled in for the owner.

use pooltime_plugin::{Belongs, Peek, Question, QuestionOption};
use sha2::Digest;

use super::super::allow;
pub(super) use super::super::ask_page::visible;
use super::super::model::{needs_input, plain};
use super::asked::Asks;
use crate::fleet::after::{message, said_once, sayable, After};
use crate::fleet::dialog::DialogAnswer;
use crate::fleet::proto::{
    capability, server_capability, FleetSession, SessionInfo, SessionStatus, Snapshot,
};
use crate::fleet::wrote::{reads, Wrote};

/// The one choice under a flag.
pub const DONE: &str = "Done";
/// The yes to a plan as it stands on the page, and as the session's machine knows it for one: that takes only
/// words that say yes and nothing else ([`crate::fleet::plan::approves`]).
pub const YES: &str = "Yes, do it like this";
const APPROVED: &str = "Yes, go ahead with the plan.";

/// What a session waits for, so that an answer never goes to the next thing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Need {
    /// What it asks in its text, by a fingerprint of the words that it is listed with.
    Text(String),
    /// Its flag, by when that was raised.
    Flag(u64),
    /// Its plan, by the id of the call.
    Plan(String),
}

impl Need {
    /// What `i` waits for. `None`: nothing of the sort, or something that only the session itself shows.
    pub fn of(i: &SessionInfo) -> Option<Need> {
        if let Some(plan) = i.plan.as_ref().filter(|_| allow::at_a_plan(i)) {
            return Some(Need::Plan(plan.id.clone()));
        }
        if allow::at_a_prompt(i) {
            return None;
        }
        if let Some(f) = i.needs_you.as_ref().filter(|f| !f.ended) {
            return Some(Need::Flag(f.since));
        }
        Need::in_text(i)
    }

    /// What `i` asks in its text, also beside its flag.
    pub fn in_text(i: &SessionInfo) -> Option<Need> {
        if allow::at_a_prompt(i) {
            return None;
        }
        let dialog = i.dialog.is_some() || i.dialog_hook.is_some() || i.dialogs || i.dialog_ended;
        // At a dialog that isn't known yet it waits too.
        let waiting = i.status == Some(SessionStatus::Waiting);
        if !needs_input(i) || dialog || waiting {
            return None;
        }
        let words = i.needs.as_deref().or(i.detail.as_deref());
        let hash = sha2::Sha256::digest(words.unwrap_or_default().as_bytes());
        Some(Need::Text(hex::encode(&hash[..16])))
    }

    /// Whether `i` still waits for it.
    pub fn stands(&self, i: &SessionInfo) -> bool {
        match self {
            Need::Text(_) => Need::in_text(i).as_ref() == Some(self),
            _ => Need::of(i).as_ref() == Some(self),
        }
    }
}

/// The last thing in a session, as it was read: its last message, and when its owner, or their assistant, last
/// wrote there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Last {
    pub id: String,
    pub owner: Option<u64>,
}

impl Last {
    /// Of a session with no dialog open.
    pub fn of(peek: &Peek) -> Option<Last> {
        let last = peek.last.as_ref().filter(|l| !l.id.is_empty())?;
        peek.question.is_none().then(|| Last {
            id: last.id.clone(),
            owner: peek.last_user_at.max(peek.answered_at).max(peek.asked_at),
        })
    }
}

/// How an answer gets to its session, and what it has to find there.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Way {
    /// Into the dialog that asks just what was shown.
    #[default]
    Dialog,
    /// To the session's last message: its machine refuses it once that isn't the last any more.
    After(After),
    /// As this message, once the session was read again and nothing came after `last`.
    Message { text: String, last: Last },
    /// As this message. With `done` the flag that was raised then goes, once the session has that.
    Flag {
        text: String,
        since: u64,
        done: bool,
    },
    /// To the plan that the answer names: the yes, or what is to be different.
    Plan { text: String },
}

/// An answer that went nowhere, or of which nobody knows that.
#[derive(Debug, PartialEq)]
pub enum Lost {
    /// Nothing was sent: the session went on.
    WentOn,
    /// It was sent before, and the session went on since.
    MayBeThere,
    /// Nothing was sent, as the session couldn't be read now.
    NotNow,
    /// Its session has it, and what goes with that isn't done.
    HalfDone,
    Refused(String),
}

impl Lost {
    /// What it waited for is gone, before this try of an answer that was `tried` so long ago.
    pub fn gone(tried: Option<std::time::Duration>) -> Lost {
        match tried {
            Some(_) => Lost::MayBeThere,
            None => Lost::WentOn,
        }
    }
}

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Lost::WentOn => "its session went on meanwhile",
            Lost::MayBeThere => "its session went on, and may have had it: look there",
            Lost::NotNow => "its session can't be read now",
            Lost::HalfDone => "its session has it, and the flag is still up",
            Lost::Refused(why) => why,
        })
    }
}

impl std::error::Error for Lost {}

/// Why nothing takes an answer from here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shut {
    /// Its machine is offline.
    Offline(String),
    /// It is being moved to another machine.
    Moving,
    /// pooltime on this machine is too old, or (`None`) the fleet server's.
    Old(Option<String>),
    /// It has more to it than can be shown, or its choices can't be told apart.
    More,
    /// What it wrote can't be shown whole.
    Long,
    /// Nothing waits beside it that could take an answer.
    Alone,
}

impl Shut {
    /// The same for the owner; `yes`: a yes is what it wants.
    pub fn says(&self, yes: bool) -> String {
        let why = match self {
            Shut::Offline(m) => {
                return format!(
                    "{} is offline. You can answer here once it is back.",
                    plain(m)
                )
            }
            Shut::Moving => {
                return "Its session is moving to another machine. You can answer here once it is there."
                    .into()
            }
            Shut::Old(Some(m)) => {
                format!("pooltime on {} is too old to take it from here", plain(m))
            }
            Shut::Old(None) => {
                "pooltime on the fleet server is too old to take it from here".into()
            }
            Shut::More => "it has more to it than can be shown here".into(),
            Shut::Long => "it wrote more than can be shown here".into(),
            Shut::Alone => "nothing takes it from here right now".into(),
        };
        let what = if yes { "say yes" } else { "answer" };
        format!("You can {what} only in the session: {why}.")
    }
}

fn can(all: &[String], what: &str) -> bool {
    all.iter().any(|c| c == what)
}

/// Whether the fleet server of `snap` and the machine of `s` can both do it; else who can't.
pub fn able(
    snap: &Snapshot,
    s: &FleetSession,
    server: &str,
    machine: Option<&str>,
) -> Result<(), Shut> {
    if !can(&snap.server_capabilities, server) {
        return Err(Shut::Old(None));
    }
    let its = snap.machines.iter().find(|m| m.name == s.machine);
    let fine = machine.is_none_or(|c| its.is_some_and(|m| can(&m.capabilities, c)));
    fine.then_some(())
        .ok_or_else(|| Shut::Old(Some(s.machine.clone())))
}

/// Why an answer to what `s` waits for can't go from here. A reply that is sent twice has to arrive once.
pub fn shut(snap: &Snapshot, s: &FleetSession) -> Option<Shut> {
    if s.offline_since.is_some() {
        return Some(Shut::Offline(s.machine.clone()));
    }
    if s.info.moving.is_some() {
        return Some(Shut::Moving);
    }
    let once = (server_capability::REPLY_ONCE, capability::REPLY_ONCE);
    able(snap, s, once.0, Some(once.1)).err()
}

/// What `i` is at a prompt for, in Claude Code's own line (`approve Bash: npm install sharp`): what its
/// session wants, and with what.
pub fn wants(i: &SessionInfo) -> Option<(String, Option<String>)> {
    if !allow::at_a_prompt(i) {
        return None;
    }
    let what = i.needs.as_deref()?.trim().strip_prefix("approve ")?;
    if what == "plan" {
        return Some(("has a plan for you to approve".into(), None));
    }
    let (tool, with) = match what.split_once(": ") {
        Some((tool, with)) => (tool, Some(with.trim().to_owned())),
        None => (what, None),
    };
    let one = !tool.is_empty() && !tool.contains(char::is_whitespace);
    one.then(|| (allow::wants_to(tool), with.filter(|w| !w.is_empty())))
}

/// Why the prompt or whatever else `s` is at takes nothing from here.
pub fn prompt_shut(snap: &Snapshot, s: &FleetSession) -> Shut {
    let both = (
        server_capability::PROMPT_ANSWERS,
        capability::PROMPT_ANSWERS,
    );
    able(snap, s, both.0, Some(both.1))
        .err()
        .unwrap_or(Shut::Alone)
}

/// Why the dialog that `s` is at takes nothing from here.
pub fn dialog_shut(snap: &Snapshot, s: &FleetSession) -> Shut {
    if s.offline_since.is_some() {
        return Shut::Offline(s.machine.clone());
    }
    if s.info.moving.is_some() {
        return Shut::Moving;
    }
    let both = (server_capability::REPLY_AS_SHOWN, capability::SHOWN_ANSWERS);
    able(snap, s, both.0, Some(both.1))
        .err()
        .unwrap_or(Shut::Alone)
}

/// Whether the machine of `s` itself sees to it that an answer goes to its last message alone. It does that
/// for a session that runs and waits.
pub fn guards(snap: &Snapshot, s: &FleetSession) -> bool {
    let after = (server_capability::REPLY_AFTER, capability::REPLY_AFTER);
    s.info.status == Some(SessionStatus::Idle) && able(snap, s, after.0, Some(after.1)).is_ok()
}

/// What was read of a [`Need`], for its answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    need: Need,
    last: Option<Last>,
    /// The line of its last message that asks, where just one does and an answer can quote it.
    line: Option<String>,
    /// What it asks, in its own words.
    asks: Option<String>,
}

impl Said {
    pub fn need(&self) -> &Need {
        &self.need
    }

    pub fn asks(&self) -> Option<&str> {
        self.asks.as_deref()
    }

    /// The plan that an answer names.
    pub fn dialog(&self) -> &str {
        match &self.need {
            Need::Plan(id) => id,
            _ => "",
        }
    }

    /// What the owner answers to it: the choice as it stands there, or their words; `guarded` as [`guards`] says.
    pub fn way(
        &self,
        guarded: bool,
        picked: Option<&str>,
        words: Option<&str>,
    ) -> Option<(Way, DialogAnswer)> {
        let says = words.or(picked)?.trim();
        let answer = DialogAnswer {
            question: self.line.clone().unwrap_or_default(),
            picked: match words {
                None => picked.map(str::to_owned).into_iter().collect(),
                Some(_) => Vec::new(),
            },
            words: words.map(|w| w.trim().to_owned()),
            note: None,
        };
        let way = match &self.need {
            Need::Text(_) => {
                let last = self.last.clone()?;
                match &self.line {
                    Some(line) if guarded && sayable(says) => Way::After(After {
                        id: last.id,
                        line: line.clone(),
                    }),
                    line => {
                        let about = line.as_deref().or(self.asks.as_deref());
                        let text = about_it(about, "To what you asked last:", says);
                        Way::Message { text, last }
                    }
                }
            }
            Need::Flag(since) => Way::Flag {
                text: about_it(
                    self.asks.as_deref().map(quotable).as_deref(),
                    "To what you need me for:",
                    says,
                ),
                since: *since,
                done: words.is_none(),
            },
            Need::Plan(_) => Way::Plan {
                // Words under the no never approve it, whatever they are.
                text: match words {
                    None => APPROVED.to_owned(),
                    Some(w) => format!("No, keep planning: {}", w.trim()),
                },
            },
        };
        Some((way, answer))
    }
}

/// `says` with what it is about before it: that in its own words where they can be quoted.
fn about_it(what: Option<&str>, else_: &str, says: &str) -> String {
    match what.map(str::trim).filter(|l| said_once(l, l)) {
        Some(line) => message(line, says),
        None => format!("{else_}\n\n{says}"),
    }
}

/// So much of what a flag says as an answer to it can quote, so that it is never read as one to another.
fn quotable(what: &str) -> String {
    const LONG: usize = 200;
    let plain = |c: char| match c {
        '"' | '@' | '<' | '>' | '`' => None,
        c if c.is_control() || c.is_whitespace() => Some(' '),
        c if c.is_alphanumeric() || c.is_ascii_punctuation() && c != '\'' => Some(c),
        _ => None,
    };
    let all: String = what.chars().filter_map(plain).collect();
    let words = all.split_whitespace().collect::<Vec<_>>().join(" ");
    match words.chars().count() > LONG {
        true => format!(
            "{}…",
            words.chars().take(LONG).collect::<String>().trim_end()
        ),
        false => words,
    }
}

fn option(label: &str) -> QuestionOption {
    QuestionOption {
        label: label.to_owned(),
        description: None,
        preview: None,
    }
}

fn question(asks: &str, options: Vec<QuestionOption>) -> Question {
    Question {
        question: asks.to_owned(),
        header: None,
        multi_select: false,
        options,
    }
}

/// What `s` is listed with of `need`, before anything was read. `None`: that says too little.
pub fn listed(s: &FleetSession, need: &Need) -> Option<Asks> {
    let i = &s.info;
    let said = |asks: Option<String>| Said {
        need: need.clone(),
        last: None,
        line: None,
        asks,
    };
    match need {
        Need::Text(_) => None,
        Need::Flag(_) => {
            let what = i.needs_you.as_ref()?.what.clone();
            let q = question(&what, vec![option(DONE)]);
            Some(Asks::of_need(&i.session_id, q, said(Some(what))))
        }
        Need::Plan(_) => {
            let plan = i.plan.as_ref()?;
            // What isn't all there to read gets no yes.
            let yes = (!plan.cut).then(|| option(YES));
            let q = question("", yes.into_iter().collect());
            let asks = Asks::of_need(&i.session_id, q, said(None));
            Some(asks.with_detail(visible(&plan.text), plan.cut))
        }
    }
}

/// Whether all of a plan is to be read from its machine first: the fleet's list has only its start.
pub fn is_cut(s: &FleetSession, need: &Need) -> bool {
    matches!(need, Need::Plan(_)) && s.info.plan.as_ref().is_some_and(|p| p.cut)
}

/// The plan `need` as its machine showed it: one that is whole there can have its yes.
fn plan(s: &FleetSession, need: &Need, peek: &Peek) -> Option<Asks> {
    let mut s = s.clone();
    let its = s.info.plan.as_mut()?;
    if let Some(all) = peek.plan.as_ref().filter(|p| p.id == its.id && its.cut) {
        (its.text, its.cut) = (all.text.clone(), all.cut);
    }
    Some(listed(&s, need)?.with_belongs(Belongs::default()))
}

/// What `need` of `s` is for its owner, with what its machine showed of it where it was asked.
pub fn asks(snap: &Snapshot, s: &FleetSession, need: &Need, peek: Option<&Peek>) -> Option<Asks> {
    let mut asks = match (need, peek) {
        (Need::Text(_), peek) => read(snap, s, need, peek?),
        (Need::Plan(_), Some(peek)) => plan(s, need, peek)?,
        (_, Some(peek)) => listed(s, need)?.with_belongs(beside(peek)),
        (_, None) => listed(s, need)?,
    };
    asks.here = s.offline_since.is_none() && s.info.moving.is_none();
    asks.shut = shut(snap, s);
    Some(asks)
}

/// What `s` asks in its text, as its machine showed it, or why it can't be answered.
fn read(snap: &Snapshot, s: &FleetSession, need: &Need, peek: &Peek) -> Asks {
    let last = peek.last.as_ref();
    let whole = last.map(|l| Wrote::of(&l.text)).unwrap_or_default();
    // What it said after it asked is shown with that, and an answer isn't to the last message then.
    let before = peek.asks.as_ref().map(|a| a.text.as_str());
    let before = before.filter(|t| whole.asks.is_none() && last.is_none_or(|l| l.text != *t));
    let wrote = match before {
        Some(text) => {
            let its = Wrote::of(text);
            let after = last.map(|l| l.text.trim()).unwrap_or_default();
            Wrote {
                rest: format!("{}\n\n{after}", its.rest).trim().to_owned(),
                line: None,
                ..its
            }
        }
        None => whole,
    };
    let rest = match last.is_none() && wrote.rest.is_empty() {
        true => peek.last_text.clone().unwrap_or_default(),
        false => wrote.rest,
    };
    let belongs = Belongs {
        said: rest,
        at: peek.said_at,
        shown: last.map(|l| l.shown.clone()).unwrap_or_default(),
    };
    let options = wrote.choices.iter().map(|c| option(c)).collect();
    let q = question(wrote.asks.as_deref().unwrap_or_default(), options);
    let said = Said {
        need: need.clone(),
        last: Last::of(peek),
        line: wrote.line,
        asks: wrote.asks,
    };
    // One that says nothing of its last message is an older one, or that is too long to be shown.
    let guard = able(
        snap,
        s,
        server_capability::REPLY_AFTER,
        Some(capability::REPLY_AFTER),
    );
    let why = match (&said.last, guard) {
        (Some(_), _) => None,
        (None, Err(old)) => Some(old),
        (None, Ok(())) => Some(Shut::Long),
    };
    let mut asks = Asks::of_need(&s.info.session_id, q, said).with_belongs(belongs);
    asks.only_there = why;
    asks
}

/// What `s` wrote last, with its pictures, beside what it is listed with.
pub fn beside(peek: &Peek) -> Belongs {
    let last = peek.last.as_ref();
    let text = last.map(|l| l.text.clone()).or(peek.last_text.clone());
    Belongs {
        said: text.unwrap_or_default(),
        at: peek.said_at,
        shown: last.map(|l| l.shown.clone()).unwrap_or_default(),
    }
}

/// What a choice says on the page: without the marks of Markdown.
pub fn label(raw: &str) -> String {
    plain(&visible(&reads(raw)))
}
