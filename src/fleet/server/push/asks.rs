//! The one alert for all that is open for the owner at an assistant: the questions of its list, and what
//! the sessions it looks after wait for that only the owner can settle. Those send none themselves
//! ([`crate::fleet::proto::SessionInfo::alerts_with`]).
//!
//! Each thing is told of once, also after a restart of the server. What comes close together is one alert.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Context;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::watch;
use super::{says, Category, Notice, NAME_MAX};
use crate::config::{PushCfg, PushEvent};
use crate::fleet::claude::unwritten::is_stand_in;
use crate::fleet::list::open::Kind;
use crate::fleet::proto::{FlagSource, FleetSession, NeedsYou, Snapshot};
use crate::fleet::server::covers;
use crate::fleet::server::lists::{asking::Asking, is_ours};

/// A burst of questions is waited out for at most this many times what one is.
const AT_MOST: u32 = 3;

/// After a start the machines report one by one: this long a session that is listed nowhere may still come.
pub(super) const EARLY: Duration = Duration::from_secs(10 * 60);

/// What was told of is kept this long: longer than a question is likely to stand.
const KEEP: Duration = Duration::from_secs(90 * 86_400);

/// Something the owner can be told of, to know it again. No words of it: those are never kept here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    /// `<list>:Q7`, or the session that waits.
    of: String,
    /// The id of its dialog or permission prompt, where that is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    /// A digest of what the session waits with.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    words: String,
}

impl Key {
    /// Whether both are one thing. A dialog's id shows a little after it came up, and may be another one
    /// once its call is written: then it goes by the words.
    fn is(&self, other: &Key) -> bool {
        let ids = self.id.as_deref().zip(other.id.as_deref());
        self.of == other.of
            && match ids {
                Some((a, b)) if is_stand_in(a) == is_stand_in(b) => a == b,
                _ => self.words == other.words,
            }
    }

    fn asked(list: &str, q: &str) -> Key {
        Key {
            of: format!("{list}:{q}"),
            id: None,
            words: String::new(),
        }
    }

    /// Whether it is what stands on a session's own board.
    fn is_board(&self) -> bool {
        self.id.is_none() && self.words == digest(BOARD)
    }

    /// Whether it is a question of a list, and not what a session waits for.
    fn is_listed(&self) -> bool {
        self.of.contains(':')
    }
}

/// The words of the key for the questions on a session's own board.
const BOARD: &str = "board";

/// What a session waits for now, each thing apart.
#[derive(Default)]
struct Waits {
    /// Its dialog or permission prompts, or what it only wrote.
    questions: Vec<Key>,
    flag: Option<Key>,
    /// Its owner was told of that one.
    flag_told: bool,
    board: Option<Key>,
    /// It has no live board: whether one still asks nobody knows.
    boardless: bool,
    /// What it asks that is on another session's board now.
    covered: Vec<Key>,
}

impl Waits {
    fn of(s: &FleetSession) -> Waits {
        let i = &s.info;
        let key = |id: Option<&String>, words: &str| Key {
            of: i.session_id.clone(),
            id: id.cloned(),
            words: digest(words),
        };
        let (mut questions, mut covered) = (Vec::new(), Vec::new());
        if covers::asks(i) || watch::needs_input(s) {
            let words = i.needs.as_deref().unwrap_or_default();
            let dialog = covers::dialog(i);
            let ids = i.prompt_hooks.iter().chain(&dialog);
            questions = ids.map(|id| key(Some(id), words)).collect();
            if questions.is_empty() {
                questions.push(key(None, words));
            }
            if !watch::needs_input(s) {
                covered = std::mem::take(&mut questions);
            }
        }
        let flag = i.needs_you.as_ref().filter(|f| !f.ended);
        Waits {
            questions,
            flag: flag.map(|f| key(None, &format!("flag {}", f.what))),
            flag_told: flag.is_some_and(|f| f.told),
            board: watch::on_board(s).then(|| key(None, BOARD)),
            boardless: i.board.as_ref().is_none_or(|b| !b.live),
            covered,
        }
    }

    fn all(&self) -> impl Iterator<Item = &Key> {
        self.questions.iter().chain(&self.flag).chain(&self.board)
    }
}

fn digest(words: &str) -> String {
    let d = Sha256::digest(words.as_bytes());
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// One thing that is open, as it is counted.
#[derive(Clone)]
pub struct Item {
    /// What its owner knows once they were told of it: with a session's question its flag and board too.
    keys: Vec<Key>,
    /// The session that waits; `None` for a question of the list.
    pub session: Option<String>,
    /// The flag it has up: told of with it.
    pub flag: Option<String>,
    /// What it is, as a push may say it.
    says: Option<String>,
}

/// All that is open at the assistant of `a`, by what `snap` says.
pub fn items(a: &Asking, snap: &Snapshot, now: Instant) -> Vec<Item> {
    let open = (a.whole).open(&a.head.profile, &a.head.project, &snap.sessions);
    let own = (open.into_iter()).filter(|o| o.kind == Kind::Question && o.session.is_none());
    let mut out: Vec<Item> = own
        .map(|o| Item {
            keys: vec![Key::asked(&a.head.id, &o.key)],
            session: None,
            flag: None,
            says: says::asked(&o.text),
        })
        .collect();
    let listed = !out.is_empty();
    let speaks_for = |s: &&FleetSession| {
        let with = s.info.alerts_with.as_ref();
        with.is_some_and(|w| w.list == a.head.id)
    };
    for s in snap.sessions.iter().filter(speaks_for) {
        let i = &s.info;
        // What the assistant says beside the questions of its list is about them.
        let beside = listed && a.is_its(i);
        let mut waits = Waits::of(s);
        if covers::read_in_text(i) && (!a.is_its(i) || listed) {
            waits.questions.clear();
        }
        let flag = i.needs_you.as_ref().filter(|f| flag_counts(f, beside, now));
        waits.flag = waits.flag.filter(|_| flag.is_some());
        waits.board = waits.board.filter(|_| !beside);
        let says = match flag {
            Some(f) if waits.questions.is_empty() => {
                says::line(&f.what).map(|w| format!("Needs you: {w}"))
            }
            _ => says::ask(s),
        };
        let flag = flag.map(|f| f.what.clone());
        let item = |keys: Vec<Key>, flag: Option<String>| Item {
            keys,
            session: Some(i.session_id.clone()),
            flag,
            says: says.clone(),
        };
        let mut questions = waits.questions.drain(..);
        let mut first: Vec<Key> = questions.next().into_iter().collect();
        first.extend(waits.flag.into_iter().chain(waits.board));
        if !first.is_empty() {
            out.push(item(first, flag));
        }
        out.extend(questions.map(|k| item(vec![k], None)));
    }
    out
}

/// Whether a flag asks the owner for something now. `beside`: it is the assistant's own, while questions
/// of its list are open.
fn flag_counts(f: &NeedsYou, beside: bool, now: Instant) -> bool {
    let early = f.not_before.is_some_and(|t| now < t);
    let points_there = beside && f.source == FlagSource::Agent && !is_ours(&f.what);
    !f.ended && !early && !points_there
}

/// What one look of the push loop knows of all that its owner may have been told of.
pub struct Look<'a> {
    /// What each session that is there waits for.
    sessions: HashMap<&'a str, Waits>,
    /// The sessions of machines that are offline: nobody knows.
    away: HashSet<&'a str>,
    /// The open questions of the lists that are on or paused.
    asked: HashSet<String>,
    /// The sessions whose board was there a moment ago.
    boards_away: HashSet<String>,
    /// The server just started ([`EARLY`]).
    early: bool,
}

impl<'a> Look<'a> {
    pub fn of(snap: &'a Snapshot, lists: &[Asking]) -> Look<'a> {
        let asked = lists.iter().flat_map(|a| {
            let open = a.whole.questions.iter().filter(|(_, q)| q.open());
            open.map(|(n, _)| Key::asked(&a.head.id, &format!("Q{n}")).of)
        });
        let id = |s: &'a FleetSession| s.info.session_id.as_str();
        Look {
            sessions: snap
                .sessions
                .iter()
                .map(|s| (id(s), Waits::of(s)))
                .collect(),
            away: snap.offline_sessions.iter().map(id).collect(),
            asked: asked.collect(),
            boards_away: HashSet::new(),
            early: false,
        }
    }

    /// The sessions whose board was there a moment ago, that their owner was told of.
    pub fn boards_away(&self) -> &HashSet<String> {
        &self.boards_away
    }

    /// Whether `k` is known to be settled: answered, done, or its session is gone.
    fn is_over(&self, k: &Key) -> bool {
        match self.sessions.get(k.of.as_str()) {
            _ if k.is_listed() => !self.asked.contains(&k.of),
            Some(_) if k.is_board() && self.boards_away.contains(&k.of) => false,
            // On another session's board it is still open.
            Some(w) => !w.all().chain(&w.covered).any(|now| now.is(k)),
            None => !self.early && !self.away.contains(k.of.as_str()),
        }
    }
}

/// What is open at one assistant that is on, and the alert that tells of it.
#[derive(Default)]
struct Desk {
    /// What is open and not told of yet, and since when it was seen.
    new: Vec<(Key, Instant)>,
    /// How many things are open.
    open: usize,
    /// When the last alert went.
    last: Option<Instant>,
    /// The devices that have not got that one yet.
    owed: HashSet<String>,
    /// That alert, while anything it told of may still be open: also once its list is paused or off.
    alert: Option<Alert>,
}

/// An alert on the phones.
struct Alert {
    /// The session whose notification it is.
    shown_as: String,
    keys: Vec<Key>,
}

/// The alerts of all assistants, and what their owner was told of, by them or by a session itself.
#[derive(Default)]
pub struct Alerts {
    desks: HashMap<String, Desk>,
    told: Vec<Key>,
    /// Since when a board that its owner was told of is away, by its session.
    boards_away: HashMap<String, Instant>,
    /// When what was told of was read, by a server that started then.
    opened: Option<Instant>,
    store: Option<Store>,
}

/// What an alert waits for: with `each` after the last thing that came, and `between` two alerts.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    pub each: Duration,
    pub between: Duration,
}

impl Pace {
    pub fn of(cfg: &PushCfg) -> Pace {
        Pace {
            each: cfg.min_interval,
            between: cfg.idle_after,
        }
    }
}

impl Alerts {
    /// With what was told of before this server started.
    pub fn open(db: Option<&Path>) -> Alerts {
        let mut out = Alerts::default();
        let Some(db) = db else { return out };
        match Store::open(db).and_then(|s| Ok((s.load()?, s.alerts()?, s))) {
            Ok((told, alerts, store)) => {
                for (list, alert) in alerts {
                    out.desks.entry(list).or_default().alert = Some(alert);
                }
                (out.told, out.store) = (told, Some(store));
                out.opened = Some(Instant::now());
            }
            Err(e) => tracing::warn!(
                error = %format!("{e:#}"),
                "an assistant's questions may alert again after a restart: fleet.db"
            ),
        }
        out
    }

    /// The sessions whose owner was told of something they wait for, and when last (Unix milliseconds).
    pub fn sessions_told(&self) -> HashMap<String, u64> {
        let all = self.store.as_ref().map(Store::told_at);
        let all = all.unwrap_or_else(|| Ok(Vec::new()));
        let mut out = HashMap::new();
        match all {
            Ok(all) => {
                for (k, at) in all.into_iter().filter(|(k, _)| !k.is_listed()) {
                    let last = out.entry(k.of).or_insert(at);
                    *last = at.max(*last);
                }
            }
            Err(e) => tracing::warn!("what the phones show from before is not known: {e:#}"),
        }
        out
    }

    fn knows(&self, k: &Key) -> bool {
        self.told.iter().any(|t| t.is(k))
    }

    /// Its owner was told of `keys`.
    fn add(&mut self, keys: impl IntoIterator<Item = Key>) {
        let mut new: Vec<Key> = Vec::new();
        for k in keys {
            if !self.knows(&k) {
                self.told.push(k.clone());
                new.push(k);
            }
        }
        if !new.is_empty() {
            self.stored(|s| s.add(&new));
        }
    }

    /// What is there now, with what is open at each assistant that is on, by its list.
    pub fn look(&mut self, look: &mut Look<'_>, open: &[(&str, &[Item])], now: Instant) {
        look.early = self
            .opened
            .is_some_and(|at| now.saturating_duration_since(at) < EARLY);
        let boards = self.told.iter().filter(|k| k.is_board());
        let away = boards.filter(|k| {
            look.sessions
                .get(k.of.as_str())
                .is_some_and(|w| w.boardless)
        });
        self.boards_away = away
            .map(|k| (k.of.clone(), *self.boards_away.get(&k.of).unwrap_or(&now)))
            .collect();
        let short = |at: &Instant| now.saturating_duration_since(*at) < watch::BOARD_AWAY;
        let short = self.boards_away.iter().filter(|(_, at)| short(at));
        look.boards_away = short.map(|(id, _)| id.clone()).collect();
        let look = &*look;
        let flags = look.sessions.values().filter(|w| w.flag_told);
        self.add(flags.filter_map(|w| w.flag.clone()));
        // A session that waits with the same words once more waits anew. A question of a list that is open
        // again was told of, and of a session that isn't there nobody knows.
        let over = |k: &Key| look.sessions.contains_key(k.of.as_str()) && look.is_over(k);
        let gone: Vec<Key> = self.told.iter().filter(|k| over(k)).cloned().collect();
        if !gone.is_empty() {
            self.told.retain(|k| !over(k));
            self.stored(|s| s.forget(&gone));
        }
        for (list, _) in open {
            self.desks.entry((*list).to_owned()).or_default();
        }
        let mut changed: Vec<String> = Vec::new();
        for (list, desk) in &mut self.desks {
            let items = open.iter().find(|(l, _)| l == list).map(|(_, i)| *i);
            let keys = items.unwrap_or_default().iter().flat_map(|i| &i.keys);
            desk.new = keys
                .filter(|k| !self.told.iter().any(|t| t.is(k)))
                .map(|k| {
                    let was = desk.new.iter().find(|(n, _)| n.is(k));
                    (k.clone(), was.map_or(now, |(_, at)| *at))
                })
                .collect();
            desk.open = items.map_or(0, <[Item]>::len);
            if let Some(a) = &mut desk.alert {
                let had = a.keys.len();
                a.keys.retain(|k| !look.is_over(k));
                if a.keys.len() != had {
                    changed.push(list.clone());
                }
            }
            desk.alert = desk.alert.take().filter(|a| !a.keys.is_empty());
            if desk.alert.is_none() || items.is_none() {
                desk.owed.clear();
            }
        }
        for list in changed {
            self.keep(&list);
        }
    }

    /// Keep the alert of `list` as it is now for the next server.
    fn keep(&self, list: &str) {
        let alert = self.desks.get(list).and_then(|d| d.alert.as_ref());
        self.stored(|s| s.keep(list, alert));
    }

    /// A push told of what session `id` asks.
    pub fn told_itself(&mut self, look: &Look<'_>, id: &str) {
        if let Some(w) = look.sessions.get(id) {
            self.add(w.questions.iter().chain(&w.board).cloned());
        }
    }

    /// The sessions whose questions their owner was told of, also before this server started.
    pub fn told_of<'a>(&self, look: &Look<'a>) -> Vec<&'a str> {
        let all = look.sessions.iter().filter(|(_, w)| {
            let mut asks = w.questions.iter().chain(&w.board).peekable();
            asks.peek().is_some() && asks.all(|k| self.knows(k))
        });
        all.map(|(id, _)| *id).collect()
    }

    /// Whether an alert of `list` is due, its owner being away.
    pub fn due(&self, list: &str, pace: Pace, now: Instant) -> bool {
        let Some(desk) = self.desks.get(list) else {
            return false;
        };
        let ago = |at: Instant| now.saturating_duration_since(at);
        let (Some(newest), Some(oldest)) = (
            desk.new.iter().map(|(_, at)| *at).max(),
            desk.new.iter().map(|(_, at)| *at).min(),
        ) else {
            return false;
        };
        let settled = ago(newest) >= pace.each || ago(oldest) >= pace.each * AT_MOST;
        settled && desk.last.is_none_or(|at| ago(at) >= pace.between)
    }

    /// The devices that still need the last alert of `list`.
    pub fn owed(&self, list: &str) -> HashSet<String> {
        self.desks
            .get(list)
            .map_or_else(HashSet::new, |d| d.owed.clone())
    }

    /// An alert told of `items`, all that is open on `list`; `owed` are the devices it has not reached.
    pub fn told(
        &mut self,
        list: &str,
        shown_as: &str,
        items: &[Item],
        owed: HashSet<String>,
        now: Instant,
    ) {
        let mut keys: Vec<Key> = items.iter().flat_map(|i| i.keys.clone()).collect();
        self.add(keys.iter().cloned());
        let desk = self.desks.entry(list.to_owned()).or_default();
        // It takes the place of the last one, and so stands for what that told of too.
        let before = desk.alert.take().map_or_else(Vec::new, |a| a.keys);
        for k in before {
            if !keys.iter().any(|n| n.is(&k)) {
                keys.push(k);
            }
        }
        desk.new.clear();
        desk.owed = owed;
        desk.last = Some(now);
        desk.alert = Some(Alert {
            shown_as: shown_as.to_owned(),
            keys,
        });
        self.keep(list);
    }

    /// The last alert of `list` reached `device`, or will not.
    pub fn settled(&mut self, list: &str, device: &str) {
        if let Some(d) = self.desks.get_mut(list) {
            d.owed.remove(device);
        }
    }

    /// The alerts on the phones that are still true: how many things are open, by the session whose
    /// notification each is.
    pub fn standing(&self) -> HashMap<String, String> {
        let all = self.desks.values().filter_map(|d| {
            let a = d.alert.as_ref()?;
            let n = if d.open > 0 { d.open } else { a.keys.len() };
            Some((a.shown_as.clone(), for_you(n)))
        });
        all.collect()
    }

    fn stored(&self, f: impl FnOnce(&Store) -> anyhow::Result<()>) {
        if let Some(Err(e)) = self.store.as_ref().map(f) {
            tracing::warn!("what an assistant's owner was told of is not kept: {e:#}");
        }
    }
}

fn for_you(n: usize) -> String {
    match n {
        1 => "1 question for you".to_owned(),
        n => format!("{n} questions for you"),
    }
}

/// The alert for `items`, the notification of session `shown_as`: how many they are, and with names the
/// words of a single one.
pub fn notice(
    a: &Asking,
    shown_as: &str,
    items: &[Item],
    include_names: bool,
    profile: Option<String>,
) -> Notice {
    let count = for_you(items.len());
    let title = says::line(&a.whole.about.title).map(|t| super::cut_name(&t));
    let name = title.filter(|_| include_names);
    let only = (items.len() == 1 && name.is_some()).then(|| items[0].says.clone());
    debug_assert!(name.as_ref().is_none_or(|n| n.chars().count() <= NAME_MAX));
    Notice {
        title: name.clone().unwrap_or_else(|| "pooltime".into()),
        body: only.flatten().unwrap_or(count),
        event: PushEvent::NeedsInput.as_str().into(),
        category: Category::NeedsInput,
        session: Some(shown_as.to_owned()),
        silent: false,
        profile: profile.filter(|_| name.is_some()),
        name,
        clear: false,
    }
}

/// What was told of, in `fleet.db`: by its key, so with no words of it.
struct Store {
    conn: Connection,
}

impl Store {
    fn open(db: &Path) -> anyhow::Result<Store> {
        let conn = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS push_asks (
                 what TEXT PRIMARY KEY NOT NULL,
                 at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS push_alerts (
                 list TEXT PRIMARY KEY NOT NULL,
                 session TEXT NOT NULL,
                 what TEXT NOT NULL
             );",
        )?;
        let old = crate::util::now_ms().saturating_sub(KEEP.as_millis() as u64);
        conn.execute("DELETE FROM push_asks WHERE at < ?1", [old as i64])?;
        Ok(Store { conn })
    }

    fn load(&self) -> anyhow::Result<Vec<Key>> {
        Ok(self.told_at()?.into_iter().map(|(k, _)| k).collect())
    }

    /// What was told of and when (Unix milliseconds), the oldest first.
    fn told_at(&self) -> anyhow::Result<Vec<(Key, u64)>> {
        let mut q = (self.conn).prepare("SELECT what, at FROM push_asks ORDER BY at")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?;
        let rows = rows.collect::<Result<Vec<(String, u64)>, _>>()?;
        let read = |(k, at): (String, u64)| Some((serde_json::from_str(&k).ok()?, at));
        Ok(rows.into_iter().filter_map(read).collect())
    }

    /// The alerts that are on the phones, by their lists.
    fn alerts(&self) -> anyhow::Result<Vec<(String, Alert)>> {
        let mut q = (self.conn).prepare("SELECT list, session, what FROM push_alerts")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)))?;
        let rows = rows.collect::<Result<Vec<(String, String, String)>, _>>()?;
        let read = |(list, shown_as, what): (String, String, String)| {
            let keys = serde_json::from_str(&what).ok()?;
            Some((list, Alert { shown_as, keys }))
        };
        Ok(rows.into_iter().filter_map(read).collect())
    }

    fn keep(&self, list: &str, alert: Option<&Alert>) -> anyhow::Result<()> {
        match alert {
            Some(a) => self.conn.execute(
                "INSERT OR REPLACE INTO push_alerts (list, session, what) VALUES (?1, ?2, ?3)",
                params![list, a.shown_as, serde_json::to_string(&a.keys)?],
            )?,
            None => (self.conn).execute("DELETE FROM push_alerts WHERE list = ?1", [list])?,
        };
        Ok(())
    }

    fn add(&self, keys: &[Key]) -> anyhow::Result<()> {
        let now = crate::util::now_ms() as i64;
        for k in keys {
            self.conn.execute(
                "INSERT OR REPLACE INTO push_asks (what, at) VALUES (?1, ?2)",
                params![serde_json::to_string(k)?, now],
            )?;
        }
        Ok(())
    }

    fn forget(&self, keys: &[Key]) -> anyhow::Result<()> {
        for k in keys {
            let what = serde_json::to_string(k)?;
            self.conn
                .execute("DELETE FROM push_asks WHERE what = ?1", [what])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
