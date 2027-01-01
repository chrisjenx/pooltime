//! What the page is made of: a list as the fleet server gives it, the sessions of its project, and
//! what follows from both.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use time::{OffsetDateTime, UtcOffset};

use super::super::app::App;
use super::super::model::{needs_owner, plain, row_age, summary};
use super::{Key, Row};
use crate::fleet::list::closing::Closing;
use crate::fleet::list::levels::{Area, Decision, Level};
use crate::fleet::list::setup::Looked;
use crate::fleet::list::work::number;
use crate::fleet::list::{About, Group, Request, Running, Source, Whole};
use crate::fleet::proto::{FleetSession, SessionState};

/// A list, without what is on it.
#[derive(Clone, Debug, PartialEq)]
pub struct Head {
    pub id: String,
    pub profile: String,
    pub rev: u64,
    pub assistant: Option<String>,
    /// `owner/repo`, with a folder in it where the list is for that.
    pub project: String,
    pub title: String,
    pub running: Running,
    /// How far its set-up is, for one that was set up.
    pub setup: Option<Short>,
}

impl Head {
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
    pub made_at: u64,
    /// The server's clock when it was read, and this computer's.
    pub now: u64,
    pub at: u64,
    pub whole: Whole,
    /// The sessions' own questions that the assistant closed, the oldest first.
    pub closed: Vec<Closing>,
    /// The levels that the server offers for each area, with what the assistant does at each, in a
    /// sentence and in a few words. None from a server that knows no levels.
    pub offered: BTreeMap<Area, Vec<Offered>>,
    /// What else holds in an area at every level, where there is something to say.
    pub notes: BTreeMap<Area, String>,
    /// How far its set-up is, for one that was set up.
    pub setup: Option<super::setup::How>,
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
            assistant: v["about"]["assistant"].as_str().map(str::to_owned),
            project: v["project"].as_str().unwrap_or_default().into(),
            title: plain(v["about"]["title"].as_str().unwrap_or_default()),
            running: Running::deserialize(&v["about"]["running"]).unwrap_or_default(),
            setup: short(&v["setup"]),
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
        Ok(Read {
            profile: its.profile,
            project: its.project,
            rev: its.rev,
            made_at: its.made_at,
            now: its.now.unwrap_or(at),
            at,
            whole,
            // An older server says nothing of them.
            closed: Vec::deserialize(&v["closed"]).unwrap_or_default(),
            offered: offered(&v["areas"]).ok_or_else(newer)?,
            notes: notes(&v["areas"]),
            setup: super::setup::How::of(&v["setup"]),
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

    /// A session's name without the project's before it (`Shop: cart`).
    pub fn short(&self, name: &str) -> String {
        let name = plain(name);
        let title = self.title();
        let rest = name
            .split_once(':')
            .filter(|(p, rest)| p.trim().eq_ignore_ascii_case(&title) && !rest.trim().is_empty());
        rest.map_or(name.clone(), |(_, rest)| rest.trim().to_owned())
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
    let on = |s: &FleetSession| {
        let open = read
            .whole
            .requests
            .values()
            .filter(|r| r.closed_at.is_none());
        open.flat_map(|r| &r.who).any(|w| s.info.is(&w.id))
    };
    let its = |s: &&FleetSession| {
        let here = !read.project.is_empty() && s.info.project == read.project;
        s.info.profile.as_deref() == Some(read.profile.as_str())
            && (here || on(s))
            && !(read.whole.about.assistant.as_deref()).is_some_and(|a| s.info.is(a))
            && !app.pending.removed.contains_key(&s.info.session_id)
    };
    app.snap.sessions.iter().filter(its).collect()
}

/// Whether a session waits for its owner, where they can do something about it.
pub fn asks(s: &FleetSession) -> bool {
    s.offline_since.is_none() && needs_owner(&s.info)
}

/// What a session wants to know, in a line.
fn wants(app: &App, read: &Read, s: &FleetSession, key: &Key) -> String {
    if let Key::Prompt(_, id) = key {
        let known = app.lists.page.as_ref().and_then(|p| p.titles.get(id));
        let unread = || format!("{} wants your permission", read.short(&s.info.name));
        return known.cloned().unwrap_or_else(unread);
    }
    let dialog = matches!(key, Key::Dialog(..));
    if !dialog && super::super::allow::at_a_prompt(&s.info) {
        return match super::super::allow::at_a_plan(&s.info) {
            true => format!("{} has a plan for you to approve", read.short(&s.info.name)),
            false => format!("{} wants your permission", read.short(&s.info.name)),
        };
    }
    let asked = s.info.asked.as_ref().map(|a| match a.more {
        0 => plain(&a.text),
        n => format!("{} (and {n} more)", plain(&a.text)),
    });
    let flag = s.info.needs_you.as_ref().map(|f| plain(&f.what));
    let said = asked.or(flag).unwrap_or_else(|| plain(&summary(s)));
    match said.is_empty() {
        true => format!("{} waits for you", read.short(&s.info.name)),
        false => said,
    }
}

/// All that the sessions of `read` are listed with as waiting for, answered already or not.
pub fn listed(app: &App, read: &Read) -> Vec<Key> {
    let all = assistant(app, read).into_iter().chain(sessions(app, read));
    let waiting = all.filter(|s| asks(s));
    waiting.flat_map(|s| app.asked_of(s)).collect()
}

/// Everything that waits for the owner's answer, the oldest first.
pub fn questions(app: &App, read: &Read) -> Vec<Row> {
    let l = &read.whole;
    let asked = l.questions.iter().filter(|(_, q)| q.open());
    let mut all: Vec<Row> = asked
        .map(|(n, q)| Row {
            key: Key::Asked(*n),
            title: plain(&q.text),
            who: on(app, read, q.request).map_or(String::new(), |s| read.short(&s.info.name)),
            at: Some(q.at),
        })
        .collect();
    let own = assistant(app, read).into_iter();
    let waiting = own.chain(sessions(app, read)).filter(|s| asks(s));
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

/// Whether a session is there and hasn't ended.
pub fn alive(app: &App, id: &str) -> bool {
    session(app, id).is_some_and(|s| !s.info.finished() && s.info.state != SessionState::Failed)
}

/// Where a request stands on the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// It should move, and nothing moves it.
    Still,
    /// A stage of the project's.
    Stage(String),
    /// No stage says where it is.
    InWork,
    /// Everything passed.
    Closing,
    Waits,
    NotStarted,
    Done,
    /// The assistant came across it by itself, and nobody is on it.
    Found,
}

impl Place {
    /// Whether it is counted as in work.
    pub fn in_work(&self) -> bool {
        use Place::*;
        matches!(self, Still | Stage(_) | InWork | Closing)
    }
}

/// Where request `n` stands.
pub fn place(app: &App, read: &Read, n: u64, now: u64) -> Place {
    let l = &read.whole;
    let r = &l.requests[&n];
    if r.closed_at.is_some() {
        return Place::Done;
    }
    let parts: Vec<(u64, &Request)> = (l.requests.iter())
        .filter(|(_, p)| p.parent == Some(n) && p.closed_at.is_none())
        .map(|(p, r)| (*p, r))
        .collect();
    let its: Vec<u64> = parts.iter().map(|(p, _)| *p).chain([n]).collect();
    let asked = |n: &u64| l.asked_about(*n).iter().any(|(_, q)| q.open());
    let who = parts.iter().flat_map(|(_, p)| &p.who).chain(&r.who);
    let mut who = who.filter_map(|w| session(app, &w.id));
    if its.iter().any(asked) || who.any(asks) {
        return Place::Waits;
    }
    let stage = l.stage(n);
    let begun = |r: &Request| r.begun_at.is_some() || !r.who.is_empty() || !r.passed.is_empty();
    let begun = begun(r) || l.parts(n).iter().any(|p| begun(p));
    let waiting = match stage {
        Some(s) => s.group == Group::Waiting,
        None => l.about.stages.is_empty() && !begun,
    };
    if waiting {
        return match r.own {
            Some(_) => Place::Found,
            None => Place::NotStarted,
        };
    }
    if stage.is_none() && !l.about.stages.is_empty() {
        return Place::Closing;
    }
    let due = |n: &u64| l.due(*n, now, |id| alive(app, id)).is_some();
    // Somebody on it, or on a part of it, moves all of it.
    let moves = its.iter().any(|m| {
        let r = &l.requests[m];
        r.who.iter().any(|w| alive(app, &w.id))
    });
    let still = !moves && its.iter().any(due);
    match stage {
        _ if still => Place::Still,
        Some(s) => Place::Stage(s.name.clone()),
        None => Place::InWork,
    }
}

/// What happens with a request, in a line: what its assistant says, or what is known without it.
pub fn line(app: &App, read: &Read, n: u64, place: &Place) -> String {
    let l = &read.whole;
    let r = &l.requests[&n];
    let said = plain(&r.line);
    let next = r.next.as_ref().map(|n| plain(&n.what));
    let parts = l.parts(n);
    let done = parts.iter().filter(|p| p.closed_at.is_some()).count();
    let counted = (!parts.is_empty()).then(|| format!("{done} of {} parts done", parts.len()));
    match place {
        Place::Done => {
            let note = r.note.as_deref().map(plain).unwrap_or_default();
            match r.dropped {
                true => format!("dropped: {note}"),
                false => note,
            }
        }
        Place::NotStarted | Place::Found => next
            .or_else(|| Some(said).filter(|s| !s.is_empty()))
            .or_else(|| r.own.as_deref().map(plain))
            .unwrap_or_default(),
        Place::Still => {
            let ended = !r.who.is_empty() && !r.who.iter().any(|w| alive(app, &w.id));
            let what = next.or_else(|| Some(said).filter(|s| !s.is_empty()));
            match (ended, what) {
                (true, Some(w)) => format!("its session ended · {w}"),
                (true, None) => "its session ended".into(),
                (false, Some(w)) => w,
                (false, None) => "nobody is on it".into(),
            }
        }
        _ if !said.is_empty() => said,
        _ => next.or(counted).unwrap_or_else(|| match r.who.first() {
            Some(_) => "started".into(),
            None => String::new(),
        }),
    }
}

/// Since when it is so.
pub fn since(r: &Request) -> u64 {
    r.closed_at.or(r.line_at).unwrap_or(r.asked_at)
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

/// The messages that the owner typed for the assistant, and hasn't seen what became of.
pub fn told(read: &Read) -> impl Iterator<Item = u64> + '_ {
    let l = &read.whole;
    let its = l.messages.iter().filter(|(_, m)| {
        m.source == Source::Pressed && m.session.is_none() && m.to.is_none() && m.seen_at.is_none()
    });
    its.map(|(n, _)| *n)
}

/// What became of a message, one thing after the other as the owner wrote them.
#[derive(Clone, Debug, PartialEq)]
pub enum Became {
    Request(u64),
    /// Words that ask for no work, and what the assistant says to them.
    Said {
        quote: String,
        answer: String,
    },
}

pub fn became(read: &Read, n: u64) -> Vec<Became> {
    let l = &read.whole;
    let m = &l.messages[&n];
    let at = |quote: &str| m.text.find(quote.trim()).unwrap_or(usize::MAX);
    let requests = l.requests.iter().filter(|(_, r)| r.from == Some(n));
    let mut all: Vec<(usize, Became)> = requests
        .map(|(n, r)| (at(&r.words), Became::Request(*n)))
        .collect();
    all.extend(m.left_out.iter().map(|o| {
        let said = Became::Said {
            quote: plain(&o.quote),
            answer: o.why.trim().to_owned(),
        };
        (at(&o.quote), said)
    }));
    all.sort_by_key(|(at, _)| *at);
    all.into_iter().map(|(_, b)| b).collect()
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

/// `18:40`, `yesterday, 18:40` or `3 December`.
pub fn when(ms: u64, now: u64, offset: Option<UtcOffset>) -> String {
    match day(ms, now, offset).as_str() {
        "today" => clock(ms, offset),
        day if day.contains(' ') => day.to_owned(),
        day => format!("{day}, {}", clock(ms, offset)),
    }
}
