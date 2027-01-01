//! What the page is made of: a list as the fleet server gives it, the sessions of its project, and
//! what follows from both.

use std::collections::{BTreeMap, HashMap};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use time::{OffsetDateTime, UtcOffset};

use super::super::app::App;
use super::super::model::{needs_owner, plain, row_age, summary};
use super::{Key, Row};
use crate::fleet::claude::unwritten::is_stand_in;
use crate::fleet::list::closing::Closing;
use crate::fleet::list::levels::{Area, Decision, Level};
use crate::fleet::list::open::short;
use crate::fleet::list::setup::Looked;
use crate::fleet::list::state::{Life, Look, Session, Stood, Why};
use crate::fleet::list::work::number;
use crate::fleet::list::{About, Running, Who, Whole};
use crate::fleet::proto::{ActivityKind, FleetSession, SessionState};
use crate::fleet::server::lists::lives;

/// A list, without what is on it.
#[derive(Clone, Debug, PartialEq)]
pub struct Head {
    pub id: String,
    pub profile: String,
    pub rev: u64,
    /// Another one once a request stands otherwise, which a session alone can do: the list keeps its `rev`
    /// then. None from a server before this.
    pub mark: Option<String>,
    pub assistant: Option<String>,
    /// `owner/repo`, with a folder in it where the list is for that.
    pub project: String,
    pub title: String,
    pub running: Running,
    /// How far its set-up is, for one that was set up.
    pub setup: Option<Short>,
    /// The sessions that it started and that are still its own, while it works or is paused. `None` from a
    /// server that doesn't say so.
    pub sessions: Option<Vec<String>>,
    /// What of its list waits for them.
    pub asks: Waits,
}

/// What waits for the owner, as the server counts it ([`Whole::open`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Waits {
    pub questions: u64,
    /// Changes of how the assistant works, for them to approve.
    pub changes: u64,
    /// What it will do for good unless they say no.
    pub announced: u64,
    /// Requests at a step of theirs with more after it.
    pub steps: u64,
    /// What is finished and only wants their yes: nothing stands still for that.
    pub close: u64,
    /// What the first one is.
    pub first: String,
    /// Since when the oldest of them waits, where that is known.
    pub since: Option<u64>,
}

impl Waits {
    pub fn any(&self) -> bool {
        self.to_answer() > 0
    }

    /// What the page calls "to answer".
    pub fn to_answer(&self) -> u64 {
        self.questions + self.changes + self.announced + self.steps
    }
}

impl Head {
    /// It can't go on without them: its page waits for their yes, or something of its list for them.
    pub fn waits(&self) -> bool {
        self.is_ready() || (self.running == Running::On && self.asks.any())
    }

    /// Its page waits for their yes.
    pub fn is_ready(&self) -> bool {
        let ready = self.setup.as_ref().is_some_and(|s| s.is == "ready");
        ready && self.running == Running::SettingUp
    }
}

/// A set-up in short.
#[derive(Clone, Debug, PartialEq)]
pub struct Short {
    /// As the server says it: `reading`, `ready`, `failed` or `approved`.
    pub is: String,
    pub started_at: Option<u64>,
    pub why: Option<String>,
}

/// A list as it was read.
#[derive(Clone, Debug)]
pub struct Read {
    pub profile: String,
    pub project: String,
    pub rev: u64,
    pub mark: Option<String>,
    pub made_at: u64,
    /// The server's clock when it was read, and this computer's.
    pub now: u64,
    pub at: u64,
    pub whole: Whole,
    /// How each request stands, as the server works it out. None from one before it did ([`states`]).
    pub stood: BTreeMap<u64, Stood>,
    /// The sessions' own questions that the assistant closed, the oldest first.
    pub closed: Vec<Closing>,
    /// The levels that the server offers for each area, with what the assistant does at each, in a
    /// sentence and in a few words. None from a server that knows no levels.
    pub offered: BTreeMap<Area, Vec<Offered>>,
    /// The machines that would run its scripts now.
    pub runs_on: Vec<String>,
    /// What else holds in an area at every level, where there is something to say.
    pub notes: BTreeMap<Area, String>,
    /// How far its set-up is, for one that was set up.
    pub setup: Option<super::setup::How>,
    /// When they approved that.
    pub approved_at: Option<u64>,
    /// Since when it reads, and what it looked at so far.
    pub reads_since: Option<u64>,
    pub looked: Option<Looked>,
}

/// A level as the server offers it.
#[derive(Clone, Debug, Deserialize)]
pub struct Offered {
    pub level: Level,
    pub does: String,
    pub brief: String,
}

/// The answer of `GET /lists`. One that this version can't read hides no other.
pub fn heads(v: &Value) -> Vec<Head> {
    // A row of the sessions: nothing in it may change how the rest of it reads.
    let seen = |v: &Value| {
        let text = v.as_str().unwrap_or_default();
        plain(&text.replace(crate::fleet::proto::hides, " "))
    };
    let short = |v: &Value| {
        Some(Short {
            is: v["state"].as_str()?.into(),
            started_at: v["started_at"].as_u64(),
            why: v["why"].as_str().map(plain),
        })
    };
    let one = |v: &Value| {
        Some(Head {
            id: v["id"].as_str()?.into(),
            profile: v["profile"].as_str()?.into(),
            rev: v["rev"].as_u64()?,
            mark: v["mark"].as_str().map(str::to_owned),
            assistant: v["about"]["assistant"].as_str().map(str::to_owned),
            project: v["project"].as_str().unwrap_or_default().into(),
            title: seen(&v["about"]["title"]),
            running: Running::deserialize(&v["about"]["running"]).unwrap_or_default(),
            setup: short(&v["setup"]),
            sessions: Option::deserialize(&v["sessions"]).unwrap_or_default(),
            asks: Waits {
                questions: v["asks"]["open"].as_u64().unwrap_or(0),
                changes: v["asks"]["changes"].as_u64().unwrap_or(0),
                announced: v["asks"]["announced"].as_u64().unwrap_or(0),
                steps: v["asks"]["steps"].as_u64().unwrap_or(0),
                close: v["asks"]["close"].as_u64().unwrap_or(0),
                first: seen(&v["asks"]["first"]),
                since: v["asks"]["since"].as_u64(),
            },
        })
    };
    let all = v["lists"].as_array();
    all.into_iter().flatten().filter_map(one).collect()
}

/// Why there is no list to show.
#[derive(Debug, PartialEq)]
pub struct NotRead {
    pub why: String,
    /// The `rev` of one that came and that this pooltime can't read.
    pub rev: Option<u64>,
}

impl Read {
    /// The answer of `GET /lists/{id}`, `at` this computer's time.
    pub fn of(v: &Value, at: u64) -> Result<Read, NotRead> {
        #[derive(Deserialize)]
        struct Its {
            profile: String,
            project: String,
            rev: u64,
            made_at: u64,
            #[serde(default)]
            now: Option<u64>,
            about: About,
        }
        // Never with what it says: that is the owner's.
        let newer = || NotRead {
            why: "This list was written by a newer pooltime: update this one.".into(),
            rev: v["rev"].as_u64(),
        };
        let its = Its::deserialize(v).map_err(|_| newer())?;
        let whole = Whole {
            about: its.about,
            messages: numbered(&v["messages"], 'M').ok_or_else(newer)?,
            requests: numbered(&v["requests"], 'R').ok_or_else(newer)?,
            questions: numbered(&v["questions"], 'Q').ok_or_else(newer)?,
            // A sort of change that this version doesn't know hides nothing else, and can't be
            // answered here.
            changes: known(&v["changes"], 'C'),
            rules: numbered(&v["rules"], 'L').ok_or_else(newer)?,
            decisions: numbered(&v["decisions"], 'D').ok_or_else(newer)?,
            ..Whole::default()
        };
        // Of all that are open or of none: two ways to tell would put a request at two places.
        let one = |(k, v): (&String, &Value)| {
            let s = Stood::deserialize(&v["stands"]).ok()?;
            s.state?;
            Some((number('R', k).ok()?, s))
        };
        let all = v["requests"].as_object().into_iter().flatten();
        let mut stood: BTreeMap<u64, Stood> = all.filter_map(one).collect();
        let open = whole.requests.iter().filter(|(_, r)| r.closed_at.is_none());
        if !open.clone().all(|(n, _)| stood.contains_key(n)) {
            stood.clear();
        }
        Ok(Read {
            stood,
            profile: its.profile,
            project: its.project,
            rev: its.rev,
            mark: v["mark"].as_str().map(str::to_owned),
            made_at: its.made_at,
            now: its.now.unwrap_or(at),
            at,
            whole,
            // An older server says nothing of them.
            closed: Vec::deserialize(&v["closed"]).unwrap_or_default(),
            offered: offered(&v["areas"]).ok_or_else(newer)?,
            runs_on: Vec::deserialize(&v["runs_on"]).unwrap_or_default(),
            notes: notes(&v["areas"]),
            setup: super::setup::How::of(&v["setup"]),
            approved_at: v["setup"]["approved_at"].as_u64(),
            reads_since: v["setup"]["started_at"].as_u64(),
            looked: Looked::deserialize(&v["setup"]["looked"]).ok(),
        })
    }

    /// The project's name, as the page calls it.
    pub fn title(&self) -> String {
        plain(&self.whole.about.title)
    }

    /// What the assistant does in `area` at `level`, as the server says it.
    pub fn does(&self, area: Area, level: Level) -> Option<&Offered> {
        self.offered.get(&area)?.iter().find(|o| o.level == level)
    }

    /// The dialog of `session` that the assistant closed since `at`.
    pub fn closing(&self, session: &str, at: Option<u64>) -> Option<&Closing> {
        let its = |c: &&Closing| c.session == session && at.is_none_or(|at| c.at >= at);
        self.closed.iter().rev().find(its)
    }

    /// What of `r` the assistant closed.
    pub(super) fn closed_in(&self, r: &Row) -> Option<&Closing> {
        match &r.key {
            Key::Session(s) | Key::Need(s, _) => self.closing(s, r.at),
            Key::Dialog(s, id) => self.closed.iter().rev().find(|c| {
                // Closed under the id of its call, it may have been read before it had that.
                let same = is_stand_in(id) && plain(&c.asked) == r.title;
                c.session == *s && (c.dialog == *id || same)
            }),
            _ => None,
        }
    }

    /// A session's name without the project's before it (`Shop: cart`).
    pub fn short(&self, name: &str) -> String {
        short(&self.whole.about.title, name)
    }
}

fn numbered<T: DeserializeOwned>(v: &Value, letter: char) -> Option<BTreeMap<u64, T>> {
    let Some(all) = v.as_object() else {
        return Some(BTreeMap::new());
    };
    let one = |(k, v): (&String, &Value)| Some((number(letter, k).ok()?, T::deserialize(v).ok()?));
    all.iter().map(one).collect()
}

fn known<T: DeserializeOwned>(v: &Value, letter: char) -> BTreeMap<u64, T> {
    let one = |(k, v): (&String, &Value)| Some((number(letter, k).ok()?, T::deserialize(v).ok()?));
    let all = v.as_object().into_iter().flatten();
    all.filter_map(one).collect()
}

fn offered(v: &Value) -> Option<BTreeMap<Area, Vec<Offered>>> {
    #[derive(Deserialize)]
    struct Its {
        area: Area,
        offered: Vec<Offered>,
    }
    let all = v.as_array().into_iter().flatten();
    all.map(|v| Its::deserialize(v).ok().map(|i| (i.area, i.offered)))
        .collect()
}

fn notes(v: &Value) -> BTreeMap<Area, String> {
    let one = |v: &Value| {
        let area = Area::deserialize(&v["area"]).ok()?;
        Some((area, v["note"].as_str()?.to_owned()))
    };
    v.as_array().into_iter().flatten().filter_map(one).collect()
}

/// The session `id`, as the fleet has it.
pub fn session<'a>(app: &'a App, id: &str) -> Option<&'a FleetSession> {
    app.snap.sessions.iter().find(|s| s.info.is(id))
}

/// The assistant's own session.
pub fn assistant<'a>(app: &'a App, read: &Read) -> Option<&'a FleetSession> {
    session(app, read.whole.about.assistant.as_deref()?)
}

/// The sessions of the list's project, and those on what is open, without the assistant.
pub fn sessions<'a>(app: &'a App, read: &Read) -> Vec<&'a FleetSession> {
    let its = |s: &&FleetSession| {
        (read.whole).has_session(&read.profile, &read.project, &s.info)
            && !app.pending.removed.contains_key(&s.info.session_id)
    };
    app.snap.sessions.iter().filter(its).collect()
}

/// Whether a session waits for its owner, where they can do something about it: by the server's rule, and for
/// a flag of the assistant's too, which its page shows.
pub fn asks(read: Option<&Read>, s: &FleetSession) -> bool {
    s.offline_since.is_none() && asks_something(read, s)
}

/// The same for one whose machine may be offline.
pub fn asks_something(read: Option<&Read>, s: &FleetSession) -> bool {
    match read {
        Some(r) => {
            r.whole.waits_at(s).is_some() || s.info.needs_you.as_ref().is_some_and(|f| !f.ended)
        }
        None => needs_owner(&s.info),
    }
}

/// What a session wants to know, in a line.
fn wants(app: &App, read: &Read, s: &FleetSession, key: &Key) -> String {
    let known = app.lists.page.as_ref().and_then(|p| p.titles.get(key));
    if let Some(known) = known {
        return known.clone();
    }
    if let Key::Prompt(..) = key {
        return format!("{} wants your permission", read.short(&s.info.name));
    }
    let dialog = matches!(key, Key::Dialog(..));
    if !dialog && super::super::allow::at_a_prompt(&s.info) {
        let name = read.short(&s.info.name);
        let plan = super::super::allow::at_a_plan(&s.info);
        return match super::need::wants(&s.info).map(|(what, _)| what) {
            Some(what) if !plan => format!("{name} {what}"),
            None if !plan => format!("{name} wants your permission"),
            _ => format!("{name} has a plan for you to approve"),
        };
    }
    let asked = s.info.asked.as_ref().map(|a| match a.more {
        0 => plain(&a.text),
        n => format!("{} (and {n} more)", plain(&a.text)),
    });
    // What it asks in its text beside its flag is another thing.
    let text = matches!(key, Key::Need(_, super::need::Need::Text(_)));
    let flag = s.info.needs_you.as_ref().filter(|_| !text);
    let flag = flag.map(|f| plain(&f.what));
    let board = (s.info.board.as_ref()).filter(|b| b.live && b.waiting > 0);
    let board = board.filter(|_| read.whole.waits_at(s) == Some(false));
    let board = board.and_then(|b| b.asks.as_deref()).map(plain);
    let said = asked.or(flag).or(board);
    let said = said.unwrap_or_else(|| plain(&summary(s)));
    match said.is_empty() {
        true => format!("{} waits for you", read.short(&s.info.name)),
        false => said,
    }
}

/// All that the sessions of `read` are listed with as waiting for, answered already or not.
pub fn listed(app: &App, read: &Read) -> Vec<Key> {
    let all = assistant(app, read).into_iter().chain(sessions(app, read));
    let waiting = all.filter(|s| asks(Some(read), s));
    waiting.flat_map(|s| app.asked_of(s)).collect()
}

/// Everything that waits for the owner's answer, and the answers that wait for the assistant, the oldest
/// first.
pub fn questions(app: &App, read: &Read) -> Vec<Row> {
    let l = &read.whole;
    let asked = l.questions.iter().filter(|(_, q)| q.open() || q.unread());
    let mut all: Vec<Row> = asked
        .map(|(n, q)| Row {
            key: Key::Asked(*n),
            title: plain(&q.text),
            who: on(app, read, q.request).map_or(String::new(), |s| read.short(&s.info.name)),
            at: Some(q.at),
        })
        .collect();
    let own = assistant(app, read).into_iter();
    let waiting = own
        .chain(sessions(app, read))
        .filter(|s| asks(Some(read), s));
    let waiting = waiting.flat_map(|s| app.asked_of(s).into_iter().map(move |k| (s, k)));
    // One with an answer has its row already.
    let open = waiting.filter(|(_, k)| app.waits(k) || app.held(k).is_some());
    all.extend(open.map(|(s, key)| {
        let its_own = l.about.assistant.as_deref().is_some_and(|a| s.info.is(a));
        Row {
            title: wants(app, read, s, &key),
            key,
            who: match its_own {
                true => String::new(),
                false => read.short(&s.info.name),
            },
            at: row_age(&s.info),
        }
    }));
    all.sort_by_key(|r| r.at.unwrap_or(u64::MAX));
    all
}

/// The session that is on request `n`, or on a part of it.
pub fn on<'a>(app: &'a App, read: &Read, n: Option<u64>) -> Option<&'a FleetSession> {
    let n = n?;
    let r = read.whole.requests.get(&n)?;
    let parts = read.whole.parts(n);
    let who = r.who.iter().chain(parts.iter().flat_map(|p| &p.who));
    who.filter_map(|w| session(app, &w.id)).next()
}

/// The open request that session `s` is on, the whole rather than its part.
pub fn works_on(read: &Read, s: &FleetSession) -> Option<u64> {
    let open = read
        .whole
        .requests
        .iter()
        .filter(|(_, r)| r.closed_at.is_none());
    let mut its = open.filter(|(_, r)| r.who.iter().any(|w| s.info.is(&w.id)));
    its.next().map(|(n, r)| r.parent.unwrap_or(*n))
}

/// When a session last did something, as far as that is known.
pub fn active_at(s: &FleetSession) -> Option<u64> {
    let a = s.info.activity.as_ref().and_then(|a| a.since);
    a.or_else(|| row_age(&s.info))
}

/// `40s ago`, or nothing where no time is known.
pub fn ago(now: u64, at: Option<u64>) -> String {
    match super::super::model::age(now, at).as_str() {
        "" => String::new(),
        "0s" => "now".into(),
        a => format!("{a} ago"),
    }
}

/// Whether a session is there and hasn't ended.
pub fn alive(app: &App, id: &str) -> bool {
    session(app, id).is_some_and(|s| !s.info.finished() && s.info.state != SessionState::Failed)
}

/// How each request of `read` stands: what the server says, else the same worked out here, with what this
/// computer knows of the sessions.
pub fn states(app: &App, read: &Read, now: u64) -> BTreeMap<u64, Stood> {
    if !read.stood.is_empty() {
        return read.stood.clone();
    }
    let all = || app.snap.sessions.iter().chain(&app.snap.offline_sessions);
    let look = |w: &Who| match all().find(|s| s.info.is(&w.id)) {
        // Since when it asks its assistant something only its server knows.
        Some(s) => lives::of(s, None, now),
        None => Session {
            name: w.name.clone(),
            life: Life::Still(Why::Gone, None),
            says: None,
        },
    };
    let sessions = &app.snap.sessions;
    let open = (read.whole).all_open(&read.profile, &read.project, sessions, now);
    let all = Look {
        now,
        night: false,
        open: &open,
        told: &HashMap::new(),
        session: &look,
    };
    read.whole.states(&all, true)
}

/// Whether the server works out how requests stand, and takes what is pressed about them.
pub fn stands_by_server(read: &Read) -> bool {
    !read.stood.is_empty() || read.whole.requests.is_empty()
}

/// How the server calls what waits under `key` ([`Stood::asks`]).
pub fn called(key: &Key) -> String {
    match key {
        Key::Asked(n) => format!("Q{n}"),
        Key::Change(n) => format!("C{n}"),
        Key::Prompt(s, id) => format!("prompt:{s}:{id}"),
        Key::Dialog(s, id) => format!("dialog:{s}:{id}"),
        // The server doesn't tell one of these from the next.
        Key::Session(s) | Key::Need(s, _) => format!("session:{s}"),
    }
}

/// Whether `s` does something right now, and when it last did.
pub fn lively(s: &FleetSession) -> (bool, Option<u64>) {
    use super::super::model::{activity_of, work_group, Group};
    let now = s.offline_since.is_none()
        && work_group(&s.info) == Group::Working
        && activity_of(&s.info).is_none_or(|k| k == ActivityKind::Active);
    (now, active_at(s))
}

/// What was decided without the owner since `since`, in `area` or all, the newest first.
pub fn decided(read: &Read, since: u64, area: Option<Area>) -> Vec<(u64, &Decision)> {
    let its = read.whole.decisions.iter().filter(|(_, d)| {
        let lately = d.gone_at.is_some_and(|at| at > since);
        lately && area.is_none_or(|a| d.areas.contains_key(&a))
    });
    let mut all: Vec<_> = its.map(|(n, d)| (*n, d)).collect();
    all.sort_by_key(|(n, d)| std::cmp::Reverse((d.gone_at, *n)));
    all
}

/// How often the assistant's pick was the owner's, of how many answers to a question with one.
pub fn picks(read: &Read) -> (usize, usize) {
    let answered = read.whole.questions.values().filter_map(|q| {
        let a = q.answer.as_ref().filter(|_| !q.imported())?;
        Some(a.picked == Some(q.pick?))
    });
    answered.fold((0, 0), |(same, all), s| (same + usize::from(s), all + 1))
}

fn local(ms: u64, offset: Option<UtcOffset>) -> Option<OffsetDateTime> {
    let t = OffsetDateTime::from_unix_timestamp((ms / 1000) as i64).ok()?;
    Some(t.to_offset(offset.unwrap_or_else(|| crate::analytics::local_offset(t))))
}

/// The time of day at `ms`: `14:02`.
pub fn clock(ms: u64, offset: Option<UtcOffset>) -> String {
    let at = local(ms, offset);
    at.map_or(String::new(), |t| {
        format!("{:02}:{:02}", t.hour(), t.minute())
    })
}

/// The day at `ms`, seen from `now`: `today`, `yesterday`, `Monday`, `3 December`.
pub fn day(ms: u64, now: u64, offset: Option<UtcOffset>) -> String {
    let (Some(t), Some(n)) = (local(ms, offset), local(now, offset)) else {
        return String::new();
    };
    match (n.date() - t.date()).whole_days() {
        ..=0 => "today".into(),
        1 => "yesterday".into(),
        2..=6 => t.weekday().to_string(),
        _ => format!("{} {}", t.day(), t.month()),
    }
}

/// When something is to come: `in 50m`, `tomorrow, 08:00`, `Monday, 08:00`, `3 January`; `brief`, without
/// the time of day. Empty once that has passed.
pub fn ahead(ms: u64, now: u64, brief: bool, offset: Option<UtcOffset>) -> String {
    const SOON: u64 = 8 * 3600 * 1000;
    if ms <= now {
        return String::new();
    }
    let (Some(t), Some(n)) = (local(ms, offset), local(now, offset)) else {
        return String::new();
    };
    let days = (t.date() - n.date()).whole_days();
    if days == 0 || ms - now < SOON {
        return format!("in {}", super::super::model::age(ms, Some(now)));
    }
    let day = match days {
        1 => "tomorrow".into(),
        2..=6 => t.weekday().to_string(),
        _ => return format!("{} {}", t.day(), t.month()),
    };
    match brief {
        true => day,
        false => format!("{day}, {}", clock(ms, offset)),
    }
}

/// `18:40`, `yesterday, 18:40` or `3 December`.
pub fn when(ms: u64, now: u64, offset: Option<UtcOffset>) -> String {
    match day(ms, now, offset).as_str() {
        "today" => clock(ms, offset),
        day if day.contains(' ') => day.to_owned(),
        day => format!("{day}, {}", clock(ms, offset)),
    }
}
