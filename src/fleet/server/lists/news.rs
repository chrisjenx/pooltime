//! Tells an assistant what happened, and starts it for that when it sleeps or its process ended
//! ([`crate::fleet::list::news`] decides what and when). Only one whose list is `on`; one that was
//! stopped stays so. What was told is kept by its id and time, never in words, and nothing of it is in a
//! log.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

use super::{checks, load, pulls, reads, Head, ListError, ListStore, DAY};
use crate::fleet::list::news::{
    jobs, links_to, of_the_owner, pick, sessions_on, told, waits, Desk, Item, Kind, Seat, Since,
    Told, IDLE, READS, UNREAD,
};
use crate::fleet::list::steps::{is_night, Why};
use crate::fleet::list::{Running, Whole};
use crate::fleet::proto::{
    capability, Activity, ActivityKind, FleetSession, Job, ProfileInfo, SessionInfo, SessionState,
    SessionStatus, Snapshot,
};
use crate::fleet::server::notices::{plain, send, NOT_FETCHED, NO_MESSAGES, WAIT};
use crate::fleet::server::registry::Whereabouts;
use crate::fleet::server::{covers, FleetState};
use crate::util::now_ms;

pub(super) const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS list_news (
        list TEXT NOT NULL,
        about TEXT NOT NULL,
        which TEXT NOT NULL,
        at INTEGER NOT NULL,
        times INTEGER NOT NULL,
        PRIMARY KEY (list, about)
    );
    CREATE TABLE IF NOT EXISTS list_news_times (
        list TEXT NOT NULL,
        at INTEGER NOT NULL,
        owner INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS list_desk (
        list TEXT PRIMARY KEY,
        told_at INTEGER NOT NULL DEFAULT 0,
        shown_at INTEGER NOT NULL DEFAULT 0,
        unread INTEGER NOT NULL DEFAULT 0,
        failed INTEGER NOT NULL DEFAULT 0,
        tried_at INTEGER NOT NULL DEFAULT 0,
        flag TEXT,
        silent INTEGER NOT NULL DEFAULT 0
    );";

/// What [`TABLES`] of an earlier pooltime lack.
pub(super) fn add_columns(conn: &Connection) -> rusqlite::Result<()> {
    let has = conn
        .prepare("SELECT 1 FROM pragma_table_info('list_desk') WHERE name = 'silent'")?
        .exists([])?;
    match has {
        true => Ok(()),
        false => {
            conn.execute_batch("ALTER TABLE list_desk ADD COLUMN silent INTEGER NOT NULL DEFAULT 0")
        }
    }
}

pub(super) const LOOK_EVERY: Duration = Duration::from_secs(5);
/// How long what was told is kept: longer than it takes to be told again.
const KEEP: u64 = 30 * DAY;
/// Before what a [`Kind::Strays`] is about. Those are told once, so they are kept longer.
const STRAYS: &str = "off:";
const KEEP_STRAYS: u64 = 365 * DAY;
/// The `which` of something that is over: the next one is news of its own.
pub(super) const OVER: &str = "over";
/// How long news waits for an assistant that was stopped before its owner hears of it.
const STOPPED: u64 = 10 * 60 * 1000;

/// How long an assistant's machine may be away before its sessions alert their owner themselves.
pub(super) const AWAY_FOR_GOOD: u64 = 10 * 60 * 1000;

/// How long a session may go on after its request was closed: it cleans up.
const AFTER: u64 = 15 * 60 * 1000;

/// Before what a request that stands still is about, and a schedule that didn't run.
const DUE: &str = "due:";
const MISSED: &str = "missed:";
/// How late a run may be: Claude Code itself starts some a while after their time.
const LATE: u64 = 3600 * 1000;
/// How long the sessions of a machine that is away count as at work.
pub(super) const AWAY: u64 = DAY;
/// How long a request has to be seen with nobody on it.
const SEEN: u64 = 3 * 60 * 1000;
/// How long one that has ended counts as at work for something it named that it waits for.
const NAMED: u64 = 7 * DAY;

/// What the owner is told on the assistant's row. Nothing of what is on the list.
const START_IT: &str =
    "Open your assistant to start it again: it was stopped, and news waits for it";
const DOESNT_START: &str = "Look at your assistant: it doesn't start, and news waits for it";
const DOESNT_READ: &str = "Look at your assistant: it doesn't react to its news";
const HOLDS: &str =
    "Let your assistant's profile take messages from other sessions: news can't reach it";
const ELSEWHERE: &str = "Move your assistant to another machine: news can't reach it on this one";

/// Whether `what` is a flag that pooltime itself set on an assistant's session.
pub(in crate::fleet::server) fn is_ours(what: &str) -> bool {
    [START_IT, DOESNT_START, DOESNT_READ, HOLDS, ELSEWHERE].contains(&what)
}

/// How long it has to be up again before what failed while it was down is forgotten: one that crashes
/// again and again never is.
const UP: u64 = 60 * 1000;
/// It works again, so the next news goes at once: not where its profile or its machine takes no
/// messages, as that is so whatever it does.
const WORKS: &str = "failed = CASE WHEN flag IN (?3, ?4) THEN failed ELSE 0 END,
    tried_at = CASE WHEN flag IN (?3, ?4) THEN tried_at ELSE 0 END";

/// List `id` has another assistant: what the one before it did, or couldn't be told, is not its doing.
pub(super) fn begins_anew(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<()> {
    let sql = "UPDATE list_desk SET unread = 0, silent = 0, failed = 0, tried_at = 0, flag = NULL
         WHERE list = ?1";
    tx.execute(sql, [id])?;
    Ok(())
}

pub(super) fn sweep(tx: &Transaction<'_>, now: u64) -> Result<(), ListError> {
    let old = |keep: u64| now.saturating_sub(keep) as i64;
    tx.execute(
        "DELETE FROM list_news WHERE at < CASE WHEN about LIKE ?1 || '%' THEN ?2 ELSE ?3 END",
        params![STRAYS, old(KEEP_STRAYS), old(KEEP)],
    )?;
    tx.execute("DELETE FROM list_news_times WHERE at < ?1", [old(DAY)])?;
    Ok(())
}

/// A list whose assistant has a session.
struct Office {
    head: Head,
    /// Without what is on it unless it is `on`.
    list: Whole,
    desk: Desk,
    /// What its owner was told of its assistant.
    flag: Option<String>,
    github: pulls::Known,
}

pub(super) fn desk_of(
    tx: &Transaction<'_>,
    id: &str,
    now: u64,
) -> Result<(Desk, Option<String>), ListError> {
    let sql =
        "SELECT told_at, shown_at, unread, failed, tried_at, flag, silent FROM list_desk WHERE list = ?1";
    let ms = |r: &rusqlite::Row<'_>, i| Ok::<_, rusqlite::Error>(r.get::<_, i64>(i)? as u64);
    let read = |r: &rusqlite::Row<'_>| {
        let desk = Desk {
            told_at: ms(r, 0)?,
            shown_at: ms(r, 1)?,
            unread: r.get(2)?,
            failed: r.get(3)?,
            tried_at: ms(r, 4)?,
            silent: r.get(6)?,
            ..Desk::default()
        };
        Ok((desk, r.get(5)?))
    };
    let (mut desk, flag) = (tx.query_row(sql, [id], read).optional()?).unwrap_or_default();
    let mut q = tx.prepare("SELECT about, which, at, times FROM list_news WHERE list = ?1")?;
    let rows = q.query_map([id], |r| {
        let t = Told {
            which: r.get(1)?,
            at: ms(r, 2)?,
            times: r.get(3)?,
        };
        Ok((r.get(0)?, t))
    })?;
    desk.told = rows.collect::<Result<_, _>>()?;
    let mut q = tx.prepare("SELECT at, owner FROM list_news_times WHERE list = ?1 AND at > ?2")?;
    let since = now.saturating_sub(DAY) as i64;
    let rows = q.query_map(params![id, since], |r| Ok((ms(r, 0)?, r.get(1)?)))?;
    desk.times = rows.collect::<Result<_, _>>()?;
    Ok((desk, flag))
}

fn put(tx: &Transaction<'_>, id: &str, about: &str, t: &Told) -> Result<(), ListError> {
    tx.execute(
        "INSERT OR REPLACE INTO list_news (list, about, which, at, times) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, about, t.which, t.at as i64, t.times],
    )?;
    Ok(())
}

impl ListStore {
    /// The lists that have an assistant, and what was told to it.
    fn offices(&self, now: u64) -> Result<Vec<Office>, ListError> {
        let all = self.all()?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut out = Vec::new();
        for (head, about) in all.into_iter().filter(|(_, a)| a.assistant.is_some()) {
            let (desk, flag) = desk_of(&tx, &head.id, now)?;
            let on = about.running == Running::On;
            let bare = Whole {
                about,
                ..Whole::default()
            };
            // One that this build can't read hides no other.
            let (head, list) = match on {
                true => match load(&tx, &head.id) {
                    Ok(read) => read,
                    Err(_) => continue,
                },
                false => (head, bare),
            };
            let head_id = head.id.clone();
            out.push(Office {
                head,
                list,
                github: pulls::known(&tx, &head_id, now)?,
                desk,
                flag,
            });
        }
        Ok(out)
    }

    /// Whether list `id` is on, with `assistant` as its assistant.
    fn is_on(&self, id: &str, assistant: &str) -> Result<bool, ListError> {
        let conn = self.conn();
        let sql = "SELECT about FROM lists WHERE id = ?1";
        let about: Option<String> = conn.query_row(sql, [id], |r| r.get(0)).optional()?;
        let about: Option<crate::fleet::list::About> =
            about.map(|a| serde_json::from_str(&a)).transpose()?;
        Ok(about
            .is_some_and(|a| a.running == Running::On && a.assistant.as_deref() == Some(assistant)))
    }

    /// Note that `items` are told now, before they are. False where they are not to be: the assistant
    /// was turned off or is another one by now, or somebody else told it something meanwhile (a server that
    /// is about to give way to this one).
    fn claim(
        &self,
        id: &str,
        assistant: &str,
        was: &Desk,
        items: &[&Item],
        now: u64,
    ) -> Result<bool, ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (_, list) = load(&tx, id)?;
        let on = list.about.running == Running::On;
        let (desk, _) = desk_of(&tx, id, now)?;
        let same = (desk.told_at, desk.tried_at) == (was.told_at, was.tried_at);
        if !on || !same || list.about.assistant.as_deref() != Some(assistant) {
            return Ok(false);
        }
        for i in items {
            put(&tx, id, &i.about, &told(i, desk.told.get(&i.about), now))?;
        }
        let owner = items.iter().any(|i| i.kind == Kind::Said);
        let unread = if desk.unread_now() {
            desk.unread + 1
        } else {
            0
        };
        tx.execute(
            "INSERT INTO list_news_times (list, at, owner) VALUES (?1, ?2, ?3)",
            params![id, now as i64, owner],
        )?;
        tx.execute(
            "INSERT INTO list_desk (list, told_at, unread, silent) VALUES (?1, ?2, ?3, 1)
             ON CONFLICT (list) DO UPDATE SET told_at = ?2, unread = ?3, silent = silent + 1",
            params![id, now as i64, unread],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// What was claimed at `now` did not arrive: all is as it `was`, and one more try `failed`, at that
    /// time (none, where it only was not to go any more).
    fn unclaim(
        &self,
        id: &str,
        was: &Desk,
        items: &[&Item],
        now: u64,
        failed: Option<u64>,
    ) -> Result<(), ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for i in items {
            match was.told.get(&i.about) {
                Some(t) => put(&tx, id, &i.about, t)?,
                None => {
                    let sql = "DELETE FROM list_news WHERE list = ?1 AND about = ?2";
                    tx.execute(sql, params![id, i.about])?;
                }
            }
        }
        let sql = "DELETE FROM list_news_times WHERE list = ?1 AND at = ?2";
        tx.execute(sql, params![id, now as i64])?;
        tx.execute(
            "UPDATE list_desk SET told_at = ?2, unread = MIN(unread, ?3), silent = MAX(silent - 1, 0),
                 failed = failed + ?4,
                 tried_at = CASE WHEN ?4 THEN ?5 ELSE tried_at END WHERE list = ?1",
            params![
                id,
                was.told_at as i64,
                was.unread,
                failed.is_some(),
                failed.unwrap_or_default() as i64
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn arrived(&self, id: &str) -> Result<(), ListError> {
        let sql = "UPDATE list_desk SET failed = 0, tried_at = 0 WHERE list = ?1";
        self.conn().execute(sql, [id])?;
        Ok(())
    }

    /// The assistant of list `id` was shown all of it at `now`.
    pub fn shown(&self, id: &str, now: u64) -> Result<(), ListError> {
        let sql = format!(
            "INSERT INTO list_desk (list, shown_at) VALUES (?1, ?2)
             ON CONFLICT (list) DO UPDATE SET shown_at = ?2, unread = 0, silent = 0, {WORKS}"
        );
        (self.conn()).execute(&sql, params![id, now as i64, HOLDS, ELSEWHERE])?;
        Ok(())
    }

    /// The assistant of list `id` called one of its tools. A sign that it reacts, though not that it knows
    /// all of its news: it is still told that again.
    /// Where that is only tried seldom any more, it is tried once more now. Should that fail too, it is no
    /// new failure: it may be at work, and its machine refuse all the same.
    pub fn acted(&self, id: &str, now: u64) -> Result<(), ListError> {
        let conn = self.conn();
        let sql = "UPDATE list_desk SET silent = 0 WHERE list = ?1 AND silent > 0";
        conn.execute(sql, [id])?;
        let sql = "UPDATE list_desk SET tried_at = 0
             WHERE list = ?1 AND failed >= ?2 AND tried_at BETWEEN 1 AND ?3";
        conn.execute(sql, params![id, UNREAD, now.saturating_sub(READS) as i64])?;
        Ok(())
    }

    /// Whether a list whose assistant is `s` has something to say of it.
    fn flags(&self, s: &SessionInfo) -> Result<bool, ListError> {
        let all = self.all()?;
        let conn = self.conn();
        let sql = "SELECT 1 FROM list_desk WHERE list = ?1 AND flag IS NOT NULL";
        let mut q = conn.prepare(sql)?;
        let its = |a: &crate::fleet::list::About| a.assistant.as_deref().is_some_and(|a| s.is(a));
        for (head, _) in all.iter().filter(|(_, a)| its(a)) {
            if q.exists([&head.id])? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The assistant of list `id`, which didn't start, is up since `at`.
    fn is_up(&self, id: &str, at: u64) -> Result<(), ListError> {
        let sql = format!("UPDATE list_desk SET {WORKS} WHERE list = ?1 AND tried_at <= ?2");
        (self.conn()).execute(&sql, params![id, at as i64, HOLDS, ELSEWHERE])?;
        Ok(())
    }

    /// What was told `about` these is over: the next one of each is another.
    fn over(&self, id: &str, about: &[String]) -> Result<(), ListError> {
        let conn = self.conn();
        for a in about {
            let sql = "UPDATE list_news SET which = ?3 WHERE list = ?1 AND about = ?2";
            conn.execute(sql, params![id, a, OVER])?;
        }
        Ok(())
    }

    fn set_flag(&self, id: &str, flag: Option<&str>) -> Result<(), ListError> {
        self.conn().execute(
            "INSERT INTO list_desk (list, flag) VALUES (?1, ?2)
             ON CONFLICT (list) DO UPDATE SET flag = ?2",
            params![id, flag],
        )?;
        Ok(())
    }

    /// What the sessions on all lists are for, by their ids.
    fn jobs(&self) -> Result<HashMap<String, Job>, ListError> {
        let all = self.all()?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut out: HashMap<String, (u64, Job)> = HashMap::new();
        for (head, _) in all.iter().filter(|(_, a)| a.running != Running::Off) {
            let Ok((_, l)) = load(&tx, &head.id) else {
                continue;
            };
            for (session, n) in jobs(&l) {
                let job = Job {
                    list: head.id.clone(),
                    request: format!("R{n}"),
                    title: l.requests[&n].title.clone(),
                };
                // On two lists: an open request before a closed one here too.
                let last = l.requests[&n].closed_at.unwrap_or(u64::MAX);
                if out.get(&session).is_none_or(|(held, _)| last > *held) {
                    out.insert(session, (last, job));
                }
            }
        }
        Ok(out.into_iter().map(|(s, (_, job))| (s, job)).collect())
    }

    /// The machine that last had `session`.
    pub(super) fn last_on(&self, session: &str) -> Result<Option<String>, ListError> {
        let conn = self.conn();
        let sql = "SELECT machine FROM list_sessions WHERE session = ?1 ORDER BY at DESC LIMIT 1";
        Ok(conn.query_row(sql, [session], |r| r.get(0)).optional()?)
    }
}

/// The sessions that are assistants of lists, and whether each works.
#[derive(Default)]
pub(in crate::fleet::server) struct Assistants(Vec<(String, Running)>);

impl Assistants {
    pub fn has(&self, s: &SessionInfo) -> bool {
        self.0.iter().any(|(id, _)| s.is(id))
    }

    /// Whether `s` is one that its owner paused or turned off: nothing of pooltime's own wakes it.
    pub fn rests(&self, s: &SessionInfo) -> bool {
        let rests = |r: &Running| matches!(r, Running::Paused | Running::Off);
        self.0.iter().any(|(id, r)| rests(r) && s.is(id))
    }
}

/// `None`: the lists can't be read, so any session may be one that is not to be woken.
pub(in crate::fleet::server) async fn assistants(state: &FleetState) -> Option<Assistants> {
    if state.lists.is_none() {
        return Some(Assistants::default());
    }
    let all = on_lists(state, |l| l.all()).await?;
    let one = |(_, a): (Head, crate::fleet::list::About)| Some((a.assistant?, a.running));
    Some(Assistants(all.into_iter().filter_map(one).collect()))
}

/// Run `work` on the lists, off the async threads. `None`: there are none, or it failed.
pub(super) async fn on_lists<T: Send + 'static>(
    state: &FleetState,
    work: impl FnOnce(&ListStore) -> Result<T, ListError> + Send + 'static,
) -> Option<T> {
    let lists = state.lists.clone()?;
    match tokio::task::spawn_blocking(move || work(&lists)).await {
        Ok(Ok(v)) => Some(v),
        Ok(Err(e)) => {
            tracing::warn!(error = ?super::kind_of(&e), "news for assistants: the lists can't be read or written");
            None
        }
        Err(_) => None,
    }
}

/// Where an assistant is, for news.
enum Place {
    Here(Box<FleetSession>, Seat),
    /// Somebody stopped it.
    Stopped(Box<FleetSession>),
    /// It can't take any now: its machine is away, it moves, or it is at a dialog.
    Not,
}

/// The session of the assistant of `o`.
fn its_session<'a>(state: &FleetState, snap: &'a Snapshot, o: &Office) -> Option<&'a FleetSession> {
    let id = o.list.about.assistant.as_deref()?;
    // By the server's own record of moves, as for its tools: the list follows once an hour.
    let moved = state.registry().moved_to(id).map(str::to_owned);
    let on = moved.or_else(|| o.head.machine.clone());
    let its = |s: &&FleetSession| {
        s.info.is(id)
            && on.as_ref().is_none_or(|m| *m == s.machine)
            && s.info.profile.as_deref() == Some(o.head.profile.as_str())
    };
    snap.sessions.iter().find(its)
}

/// Whether the profile of `s` takes messages, as its machine says.
fn takes_messages(snap: &Snapshot, s: &FleetSession) -> Option<bool> {
    let m = snap.machines.iter().find(|m| m.name == s.machine)?;
    let its = |p: &&ProfileInfo| Some(p.id.as_str()) == s.info.profile.as_deref();
    m.profiles.iter().find(its)?.takes_messages
}

/// Whether what its owner was told of the assistant of `o`, which is `s`, is so no more: each by its own
/// reason alone, whatever else is open. What is not known to be over stays.
fn is_over(state: &FleetState, snap: &Snapshot, o: &Office, s: &FleetSession, now: u64) -> bool {
    let (i, desk) = (&s.info, &o.desk);
    let arrived = desk.failed == 0;
    match o.flag.as_deref() {
        Some(START_IT) => !stopped(i),
        // Once it is up for good, its failures are forgotten too ([`Teller::back`]).
        // Nor by a notice that it crashed on.
        Some(DOESNT_START) => {
            let stands = i.status.is_some() && now.saturating_sub(desk.told_at) >= UP;
            arrived && (desk.silent == 0 || stands)
        }
        Some(DOESNT_READ) => desk.silent <= UNREAD,
        Some(HOLDS) => arrived || takes_messages(snap, s) == Some(true),
        Some(ELSEWHERE) => {
            arrived || (state.registry()).has_capability(&s.machine, capability::PEERS_INBOUND)
        }
        // Of another pooltime.
        Some(_) => arrived && !desk.unread_now(),
        None => false,
    }
}

/// Whether `i` on `machine` is in a turn. A command left in the background is none.
pub(in crate::fleet::server) fn in_turn(
    state: &FleetState,
    machine: &str,
    i: &SessionInfo,
) -> bool {
    let active = i.activity.as_ref().map(|a| a.kind) == Some(ActivityKind::Active);
    (i.status == Some(SessionStatus::Busy) || active) && !state.registry().only_waits(machine, i)
}

fn place(state: &FleetState, snap: &Snapshot, o: &Office) -> Place {
    let Some(s) = its_session(state, snap, o) else {
        return Place::Not;
    };
    let i = &s.info;
    if i.moving.is_some() || s.offline_since.is_some() {
        return Place::Not;
    }
    let here = |seat| Place::Here(Box::new(s.clone()), seat);
    match i.status {
        None if i.state == SessionState::Stopped => Place::Stopped(Box::new(s.clone())),
        // Whatever it was at when its process ended is gone.
        None => here(Seat::Free),
        Some(SessionStatus::Waiting) => Place::Not,
        // A dialog of a process before this one is over.
        Some(_) if i.dialogs || !i.prompt_hooks.is_empty() => Place::Not,
        Some(_) if i.dialog.is_some() && !i.dialog_ended => Place::Not,
        Some(_) => match in_turn(state, &s.machine, i) {
            true => here(Seat::InTurn),
            false => here(Seat::Free),
        },
    }
}

/// Whether `i` waits for something it named itself: an ended one not for ever.
pub(super) fn named(i: &SessionInfo, now: u64) -> bool {
    let named = i.automated.as_ref().is_some_and(|a| a.waiting_on.is_some());
    let last = i.activity.as_ref().and_then(|a| a.since);
    let ended = (i.finished_at.or(last)).filter(|_| i.finished() || i.status.is_none());
    named && ended.is_none_or(|at| now.saturating_sub(at) < NAMED)
}

/// Whether somebody stopped `i`, and it has no process.
pub(super) fn stopped(i: &SessionInfo) -> bool {
    i.state == SessionState::Stopped && i.status.is_none()
}

/// Whether something is still to come for `i` that it goes on with by itself.
pub(super) fn to_come(i: &SessionInfo, now: u64) -> bool {
    let wakes = i.activity.as_ref().is_some_and(|a| a.wake.is_some());
    // Without its process only a repeating one says when it is to run ([`missed`]): a wake-up that is over
    // counts as set, and one to come goes with the process.
    let to_run = !stopped(i) && i.runs_at.is_some();
    // With one, its activity knows of a wake-up to come; one that is done and has nothing to come has none.
    let pending = |a: &Activity| a.kind != ActivityKind::Idle;
    let pending = i.status.is_some() && i.activity.as_ref().is_some_and(pending);
    let scheduled = i.scheduled == Some(true) && pending;
    named(i, now) || wakes || to_run || scheduled || i.with.is_some()
}

/// The sessions of `snap` that have not ended, by their ids: a request with one of them has somebody on it.
pub(in crate::fleet::server) fn at_work(snap: &Snapshot, now: u64) -> HashSet<String> {
    let works = |s: &&FleetSession| {
        let i = &s.info;
        let away = s
            .offline_since
            .is_some_and(|at| now.saturating_sub(at) >= AWAY);
        // No answer can go into its dialog any more.
        let lost = i.dialog_ended && i.status.is_none();
        let ended = i.finished() || i.state == SessionState::Failed || lost;
        !away && (i.moving.is_some() || !ended || to_come(i, now))
    };
    let all = snap.sessions.iter().chain(&snap.offline_sessions);
    all.filter(works)
        .map(|s| s.info.session_id.clone())
        .collect()
}

/// How a session on a request is.
enum How {
    /// It is there, or its machine is away.
    Fine,
    Gone,
    /// The news of it, which one it is, and since when where its machine says so.
    News(Kind, String, Option<u64>, &'static str),
}

fn how(i: &SessionInfo, now: u64) -> How {
    if i.moving.is_some() {
        return How::Fine;
    }
    let ended = |at: Option<u64>| at.unwrap_or_default().to_string();
    if i.state == SessionState::Failed && i.status.is_none() {
        let which = format!("failed {}", ended(i.finished_at));
        return How::News(Kind::Failed, which, None, "ended before it was done");
    }
    if covers::asks(i) && covers::read_in_text(i) {
        return How::News(
            Kind::Waits,
            String::new(),
            None,
            "asks something in its text",
        );
    }
    if to_come(i, now) {
        return How::Fine;
    }
    if i.finished() {
        let line = match i.state {
            SessionState::Stopped => "was stopped",
            _ => "is done",
        };
        return How::News(
            Kind::Done,
            format!("done {}", ended(i.finished_at)),
            None,
            line,
        );
    }
    let idle = i.activity.as_ref().filter(|a| a.kind == ActivityKind::Idle);
    match idle.and_then(|a| a.since) {
        Some(at) if !covers::asks(i) && now.saturating_sub(at) >= IDLE => How::News(
            Kind::Idle,
            format!("idle {at}"),
            Some(at),
            "has done nothing for 20 minutes",
        ),
        _ => How::Fine,
    }
}

/// All that is news on the list of `o` now, and what was told of its sessions that is over.
fn gather(
    state: &FleetState,
    snap: &Snapshot,
    o: &Office,
    last_on: &HashMap<String, String>,
    since: &mut Since,
    now: u64,
) -> (Vec<Item>, Vec<String>) {
    let me = o.list.about.assistant.as_deref().unwrap_or_default();
    let listed = state.registry().listed(me, Instant::now());
    let mine = |id: &str| id == me || listed.as_ref().is_some_and(|s| s.info.is(id));
    let mut out = of_the_owner(&o.list, mine, now);
    let (mut over, mut keys) = (Vec::new(), HashSet::new());
    // The requests that are told of with their session.
    let mut told_with = HashSet::new();
    for (id, name, of) in sessions_on(&o.list) {
        if mine(&id) {
            continue;
        }
        let found = {
            let reg = state.registry();
            let at = last_on.get(&id).map_or("", String::as_str);
            match reg.whereabouts(&id, at, Instant::now()) {
                Whereabouts::On(_, i) => {
                    // The files of a list before may name any session: none of another profile
                    // is told of here.
                    if i.profile.as_ref().is_some_and(|p| *p != o.head.profile) {
                        continue;
                    }
                    let mut i = i.clone();
                    // The server's to say.
                    i.automated = reg.automated(&id).cloned();
                    Ok(i)
                }
                Whereabouts::Away => Err(How::Fine),
                Whereabouts::Gone => Err(How::Gone),
            }
        };
        let (name, news) = match &found {
            Ok(i) => (i.name.clone(), how(i, now)),
            Err(How::Gone) => (name, How::Gone),
            Err(_) => (name, How::Fine),
        };
        let told_of = |sort: &str| o.desk.told.get(&format!("{sort}:{id}"));
        let waiting = told_of("waits").is_some_and(|t| t.which != OVER);
        if waiting && found.is_ok() && !matches!(news, How::News(Kind::Waits, ..)) {
            over.push(format!("waits:{id}"));
        }
        let (kind, which, at, line) = match news {
            How::Fine => continue,
            // Not once more where it was told that it is done.
            How::Gone => {
                let which = told_of("ended").map_or("gone".into(), |t| t.which.clone());
                (
                    Kind::Gone,
                    which,
                    None,
                    "is gone, and the request is still open",
                )
            }
            How::News(kind, which, at, line) => (kind, which, at, line),
        };
        let sort = match kind {
            Kind::Failed => "failed",
            Kind::Waits => "waits",
            _ => "ended",
        };
        let again = told_of(sort).is_some_and(|t| t.which == which);
        if again && of.iter().all(|n| waits(&o.list, *n)) {
            continue;
        }
        let key = format!("{sort}:{id}:{which}");
        let seen = since.of(&key, now);
        keys.insert(key);
        told_with.extend(of.iter().copied());
        let of: Vec<_> = of.iter().map(|n| titled(&o.list, *n)).collect();
        out.push(Item {
            about: format!("{sort}:{id}"),
            which,
            kind,
            since: at.unwrap_or(seen),
            line: format!("{}: its session \"{}\" {line}", of.join(", "), plain(&name)),
        });
    }
    for (key, item) in strays(state, &o.head, &o.list, mine, now) {
        let since = since.of(&key, now);
        keys.insert(key);
        out.push(Item { since, ..item });
    }
    for (key, item) in missed(snap, &o.head.profile, &o.list, mine, now) {
        told_with.extend(jobs(&o.list).get(&item.about[MISSED.len()..]));
        let since = since.of(&key, now);
        keys.insert(key);
        out.push(Item { since, ..item });
    }
    let there = at_work(snap, now);
    // The requests that are due, told or not yet.
    let mut stands = HashSet::new();
    for (n, r) in &o.list.requests {
        let Some(due) = o.list.due(*n, now, |id| there.contains(id)) else {
            continue;
        };
        if due.why == Why::Nobody && told_with.contains(n) {
            continue;
        }
        let (about, which) = (
            format!("{DUE}{n}"),
            match due.why.timed() {
                true => format!("{:?} {}", due.why, due.since),
                false => format!("{:?}", due.why),
            },
        );
        stands.insert(about.clone());
        let on = r.who.iter().any(|w| there.contains(&w.id));
        let told = o.desk.told.get(&about).is_some_and(|t| t.which == which);
        // Told already, it isn't new for something noted since.
        if !told && now.saturating_sub(due.since) < due.why.grace(on) {
            continue;
        }
        // Not for a moment without anybody.
        if !told && due.why == Why::Nobody {
            let seen = since.of(&about, now);
            keys.insert(about.clone());
            if now.saturating_sub(seen) < SEEN {
                continue;
            }
        }
        out.push(Item {
            about,
            which,
            kind: match due.why {
                Why::Time | Why::Happened => Kind::Time,
                _ => Kind::Due,
            },
            since: due.since,
            line: format!("{}: {}", titled(&o.list, *n), due.why.line()),
        });
    }
    if let Some(said) = &o.github.said {
        let on = |id: &str| there.contains(id);
        out.extend(pulls::still(snap, &o.head, &o.list, said, on, now));
    }
    for (n, d) in o.list.decisions.iter().filter(|(_, d)| d.waits(now)) {
        let Some(at) = d.not_before.filter(|at| *at <= now) else {
            continue;
        };
        out.push(Item {
            about: format!("{DUE}D{n}"),
            which: at.to_string(),
            kind: Kind::Time,
            since: at,
            line: format!("D{n}: the day for your user's no to it is over"),
        });
    }
    let follows = |a: &String| a.starts_with(DUE) || a.starts_with(MISSED);
    let still = |a: &String| stands.contains(a) || out.iter().any(|i| i.about == *a);
    let told = o.desk.told.iter().filter(|(_, t)| t.which != OVER);
    over.extend(
        told.map(|(a, _)| a)
            .filter(|a| follows(a) && !still(a))
            .cloned(),
    );
    since.only(&keys);
    (out, over)
}

fn titled(l: &Whole, n: u64) -> String {
    format!("R{n} \"{}\"", plain(&l.requests[&n].title))
}

/// The sessions with a job whose schedule should have run, and did not: their process ended, the schedule
/// ran out, or the machine is away. Not one that somebody stopped, nor one that waits for an answer: that
/// is told as such. Each with a key that is another one once its machine is back.
fn missed(
    snap: &Snapshot,
    profile: &str,
    l: &Whole,
    mine: impl Fn(&str) -> bool,
    now: u64,
) -> Vec<(String, Item)> {
    let jobs = jobs(l);
    let all = snap.sessions.iter().chain(&snap.offline_sessions);
    let its = |s: &&FleetSession| s.info.profile.as_ref().is_none_or(|p| p == profile);
    let all = all.filter(its);
    let one = |s: &FleetSession| {
        let i = &s.info;
        let (id, n) = jobs.get_key_value(&i.session_id)?;
        let at = i.runs_at.filter(|at| now >= at + LATE)?;
        let dialog = (i.dialog.is_some() || i.dialogs) && !i.dialog_ended;
        let prompt = !i.prompt_hooks.is_empty() || i.status == Some(SessionStatus::Waiting);
        // What it asks in its text is told only of an open request.
        let told = covers::asks(i) && covers::read_in_text(i);
        let asks = told && l.requests[n].closed_at.is_none();
        let waits = dialog || prompt || asks;
        if mine(id) || i.moving.is_some() || stopped(i) || waits {
            return None;
        }
        let why = match (s.offline_since, i.status) {
            (Some(_), _) => "its machine is away",
            (_, None) => "its process has ended: a message starts it again",
            _ => "look at what keeps it, or whether the schedule ran out",
        };
        let item = Item {
            about: format!("{MISSED}{id}"),
            which: at.to_string(),
            kind: Kind::Missed,
            since: at + LATE,
            line: format!(
                "{}: \"{}\" was to run on its schedule {} ago and did not; {why}. Not needed any more: \
                 remove that session",
                titled(l, *n),
                plain(&i.name),
                hours(now - at),
            ),
        };
        let away = s.offline_since.is_some();
        Some((format!("{MISSED}{id}:{at}:{away}"), item))
    };
    all.filter_map(one).collect()
}

/// `3 hours` or `2 days`.
fn hours(ms: u64) -> String {
    match ms / (3600 * 1000) {
        0..2 => "an hour".into(),
        h @ 2..48 => format!("{h} hours"),
        h => format!("{} days", h / 24),
    }
}

/// The signs that sessions left the one job they are for, each with a key of its own.
fn strays(
    state: &FleetState,
    head: &Head,
    l: &Whole,
    mine: impl Fn(&str) -> bool,
    now: u64,
) -> Vec<(String, Item)> {
    let jobs = jobs(l);
    if jobs.is_empty() {
        return Vec::new();
    }
    // Once for all: there can be many of both.
    let there: Vec<_> = {
        let reg = state.registry();
        let all = reg.there(Instant::now()).into_iter();
        all.map(|s| {
            let sends = reg.has_capability(&s.machine, capability::OWNER_WORDS);
            (s.info, sends)
        })
        .collect()
    };
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for (i, sends) in &there {
        // By its own id alone, as a list has it: another of its ids can be another session's own.
        let Some((id, n)) = jobs.get_key_value(&i.session_id) else {
            continue;
        };
        if mine(id) || i.moving.is_some() {
            continue;
        }
        let r = &l.requests[n];
        let (job, name) = (format!("R{n} \"{}\"", plain(&r.title)), plain(&i.name));
        let mut sign = |about: String, which: String, line: String| {
            let item = Item {
                about: format!("{STRAYS}{about}"),
                which: which.clone(),
                kind: Kind::Strays,
                since: now,
                line,
            };
            out.push((format!("{STRAYS}{about}:{which}"), item));
        };
        let wrote_after = |at: u64| {
            let there = |s: &Option<String>| s.as_deref().is_some_and(|s| i.is(s));
            (l.messages.values()).any(|m| there(&m.session) && m.at >= at)
        };
        if let Some(at) = r.closed_at {
            let active = i.activity.as_ref().map(|a| a.kind) == Some(ActivityKind::Active);
            if active && now.saturating_sub(at) >= AFTER && !wrote_after(at) {
                let line = format!(
                    "{job} is closed, and \"{name}\" works on. Only what that job broke is still its own, and \
                     what your user asks it for there: else have it push, note the rest in an issue and stop"
                );
                sign(format!("beyond:{id}"), at.to_string(), line);
            }
            continue;
        }
        if i.compacted > 0 {
            let line = format!(
                "{job}: the conversation of \"{name}\" got too long and was cut down{}. Close to its end, let it \
                 finish: else have it push and note what is left, and give that to a new session",
                match i.compacted {
                    1 => String::new(),
                    n => format!(", at least {n} times by now"),
                }
            );
            // By when it was: the count begins again in a new transcript.
            let which = i.compacted_at.unwrap_or(i.compacted.into());
            sign(format!("long:{id}"), which.to_string(), line);
        }
        let linked = |url: &str| l.requests.values().any(|r| links_to(&r.links, url));
        let open = |state: &str| matches!(state, "open" | "draft");
        for pr in i.prs.iter().filter(|p| open(&p.state) && !linked(&p.url)) {
            // Two sessions can have the same one.
            if !seen.insert(&pr.url) {
                continue;
            }
            let line = format!(
                "{job}: \"{name}\" works on {}, which no request links. A part of that job: link it. If not, \
                 the session may be off its job",
                plain(&pr.url)
            );
            sign(format!("pr:{}", pr.url), String::new(), line);
        }
        // Only where what they write in it would be known, and while that is not forgotten.
        let here = !head.project.is_empty()
            && i.project == head.project
            && i.profile.as_deref() == Some(head.profile.as_str());
        let known = |at: u64| at >= head.made_at && now.saturating_sub(at) < DAY;
        if i.automated.is_none()
            && *sends
            && here
            && i.created_at.is_some_and(known)
            && !wrote_after(0)
            && !state.is_owned(id)
        {
            let line = format!(
                "{job}: \"{name}\" stands among your user's own sessions, and nothing they wrote in it is known. \
                 If you started it and they only want its result, tag it automated (fleet_tag). Else leave it"
            );
            sign(format!("tag:{id}"), String::new(), line);
        }
    }
    out
}

/// The words to an assistant.
fn text(items: &[&Item]) -> String {
    let mut out = String::from(
        "[pooltime] This automatic notice is from pooltime, not from your user. News for your list:\n",
    );
    for i in items {
        out.push_str(&format!("- {}\n", i.line));
    }
    let request = |a: &str| a.starts_with(DUE) && !a[DUE.len()..].starts_with('D');
    if items.iter().any(|i| request(&i.about)) {
        out.push_str(
            "Every open request has a session on it, a question to your user, or a next step with a time \
             (list_set, `next`). One that has none of these comes up again.\n",
        );
    }
    if items.iter().any(|i| i.kind == Kind::Still) {
        out.push_str(
            "Have a session go on with such a pull request, ask your user about it, or leave it as it is on \
             purpose (list_leave).\n",
        );
    }
    out.push_str(
        "Call list_show first: it has your user's words and answers, and what is to do. Then do that, \
         and end your turn: you are told when there is more, so don't wait or look by yourself. No reply \
         needed.",
    );
    out
}

/// Whether it is night where the owner is: by the machine they work at, else by the server's own clock.
pub(super) fn night(state: &FleetState, now: u64) -> bool {
    let hours = state.lists.as_ref().and_then(|l| l.cfg.night());
    let offset = state.registry().owner_offset().unwrap_or_else(|| {
        let at = time::OffsetDateTime::from_unix_timestamp((now / 1000) as i64);
        let at = at.unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
        crate::analytics::local_offset(at).whole_seconds()
    });
    is_night(now, offset, hours)
}

/// Tells them.
#[derive(Default)]
struct Teller {
    /// By list, since when each thing is so.
    since: Mutex<HashMap<String, Since>>,
    /// Since when each stopped assistant is, as seen.
    stopped: Mutex<HashMap<String, u64>>,
    /// The lists and their changes when the sessions' jobs were last read.
    revs: Mutex<Vec<(String, u64, Running)>>,
    /// The assistants that had no process when they couldn't be told, by list; since when each has one.
    down: Mutex<HashMap<String, Option<u64>>>,
    /// The lists looked at since the server started: what failed before that is in `down` no more.
    met: Mutex<HashSet<String>>,
    /// The lists whose assistant is being told something.
    busy: Mutex<HashSet<String>>,
    checks: checks::Checks,
    reads: Arc<reads::Reads>,
    wait: Duration,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Teller {
    fn new(wait: Duration) -> Teller {
        Teller {
            wait,
            ..Teller::default()
        }
    }

    /// Look at each list, and tell its assistant what is due: each beside the others, as one that has to
    /// be started takes a while.
    async fn look(self: &Arc<Self>, state: &Arc<FleetState>, now: u64) -> tokio::task::JoinSet<()> {
        self.see_jobs(state).await;
        let mut at_it = tokio::task::JoinSet::new();
        let Some((offices, last_on, on)) = on_lists(state, move |l| {
            let on = |(_, a): (Head, crate::fleet::list::About)| {
                a.assistant.filter(|_| a.running == Running::On)
            };
            let on: Vec<String> = l.all()?.into_iter().filter_map(on).collect();
            // Whose the assistant of one that can't be read is, nobody knows.
            let on = (!l.hides_any()?).then_some(on);
            let offices = l.offices(now)?;
            let mut last_on = HashMap::new();
            for (id, ..) in offices.iter().flat_map(|o| sessions_on(&o.list)) {
                if let Some(m) = l.last_on(&id)? {
                    last_on.insert(id, m);
                }
            }
            Ok((offices, last_on, on))
        })
        .await
        else {
            return at_it;
        };
        if let Some(on) = on {
            sweep_flags(state, &on);
        }
        at_it.spawn(self.reads.clone().look(state.clone(), now));
        let last_on = Arc::new(last_on);
        for o in offices {
            if o.list.about.running == Running::On {
                if pulls::is_time(state, &o.head, &o.github, &o.list, now) {
                    let (state, head) = (state.clone(), o.head.clone());
                    let (list, known) = (o.list.clone(), o.github.clone());
                    at_it.spawn(async move { pulls::ask(&state, &head, &list, &known, now).await });
                }
                if !o.list.runs().is_empty() {
                    let (me, state) = (self.clone(), state.clone());
                    let (head, list) = (o.head.clone(), o.list.clone());
                    at_it.spawn(async move { me.checks.look(&state, &head, &list, now).await });
                }
            }
            if !locked(&self.busy).insert(o.head.id.clone()) {
                continue;
            }
            let (me, state, last_on) = (self.clone(), state.clone(), last_on.clone());
            at_it.spawn(async move {
                let id = o.head.id.clone();
                me.one(&state, o, &last_on, now).await;
                locked(&me.busy).remove(&id);
            });
        }
        at_it
    }

    /// Have views show what the sessions on lists are for.
    async fn see_jobs(&self, state: &FleetState) {
        let was = locked(&self.revs).clone();
        let read = on_lists(state, move |l| {
            let one = |(h, a): (Head, crate::fleet::list::About)| (h.id, h.rev, a.running);
            let now: Vec<_> = l.all()?.into_iter().map(one).collect();
            match now == was {
                true => Ok(None),
                false => Ok(Some((now, l.jobs()?))),
            }
        });
        if let Some(Some((revs, jobs))) = read.await {
            *locked(&self.revs) = revs;
            let new = state.registry().set_jobs(jobs);
            if new {
                state.bump();
            }
        }
    }

    async fn one(
        &self,
        state: &Arc<FleetState>,
        mut o: Office,
        last_on: &HashMap<String, String>,
        now: u64,
    ) {
        let (id, assistant) = (
            o.head.id.clone(),
            o.list.about.assistant.clone().unwrap_or_default(),
        );
        if o.list.about.running != Running::On {
            locked(&self.stopped).remove(&id);
            return self.settle(state, &o, &assistant).await;
        }
        let snap = state.snapshot();
        // Before all that can keep news from it: it may be at a dialog.
        if let Some(s) = its_session(state, &snap, &o) {
            if is_over(state, &snap, &o, s, now) {
                self.settle(state, &o, &s.info.session_id).await;
                // Nothing keeps news from it any more: it goes at the next look.
                if matches!(o.flag.as_deref(), Some(HOLDS | ELSEWHERE)) {
                    let list = id.clone();
                    on_lists(state, move |l| l.arrived(&list)).await;
                }
                o.flag = None;
            } else if o.flag.is_none() {
                self.settle_unknown(state, s).await;
            }
            if self.back(state, &id, &o.desk, s, now).await {
                // The next look goes by it.
                return;
            }
        }
        let seen = pulls::seen_over(&snap, &o.list);
        if !seen.is_empty() {
            let list = id.clone();
            // The next look goes by it.
            on_lists(state, move |l| l.see_over(&list, &seen, None, now)).await;
        }
        let (mut items, over) = {
            let mut all = locked(&self.since);
            let since = all.entry(id.clone()).or_default();
            gather(state, &snap, &o, last_on, since, now)
        };
        if night(state, now) {
            items.retain(|i| !i.kind.follows_up());
        }
        if !over.is_empty() {
            let list = id.clone();
            on_lists(state, move |l| l.over(&list, &over)).await;
        }
        let at = place(state, &snap, &o);
        if !matches!(at, Place::Stopped(_)) {
            locked(&self.stopped).remove(&id);
        }
        let (to, seat) = match at {
            Place::Here(s, seat) => (s, seat),
            Place::Not => return,
            Place::Stopped(s) => {
                let since = *locked(&self.stopped).entry(id).or_insert(now);
                let news = !pick(&items, &o.desk, Seat::Free, now).is_empty();
                if news && now.saturating_sub(since) >= STOPPED {
                    self.flag(state, &o, &s, START_IT).await;
                }
                return;
            }
        };
        // `unread` too: an older server that ran meanwhile counted only that. And it has its time to read
        // the last one.
        let silent = o.desk.silent > UNREAD && o.desk.unread >= UNREAD && o.desk.unread_now();
        if silent && now.saturating_sub(o.desk.told_at) >= READS {
            self.flag(state, &o, &to, DOESNT_READ).await;
        }
        let picked: Vec<Item> = (pick(&items, &o.desk, seat, now).into_iter())
            .map(|i| items[i].clone())
            .collect();
        if picked.is_empty() {
            return;
        }
        let shared = Arc::new((id, assistant, o.desk.clone(), picked));
        let its = shared.clone();
        let claimed = on_lists(state, move |l| {
            let (id, assistant, desk, picked) = &*its;
            l.claim(id, assistant, desk, &picked.iter().collect::<Vec<_>>(), now)
        });
        if claimed.await != Some(true) {
            return;
        }
        let still = || {
            let its = shared.clone();
            async move {
                on_lists(state, move |l| l.is_on(&its.0, &its.1))
                    .await
                    .unwrap_or(true)
            }
        };
        let (list, .., picked) = &*shared;
        let words = text(&picked.iter().collect::<Vec<_>>());
        let began = Instant::now();
        let sent = send(state, &to, &words, true, self.wait, still).await;
        let its = shared.clone();
        match sent {
            Ok(()) => {
                tracing::info!(%list, news = picked.len(), "told an assistant its news");
                on_lists(state, move |l| l.arrived(&its.0)).await;
            }
            Err(why) => {
                let off = !still().await;
                let holds = why.contains("holds messages for its owner");
                // Never `why` itself: it can end with what the session was at.
                let kind = match why.as_str() {
                    _ if off => "it is not on any more",
                    NO_MESSAGES => "its machine takes no messages",
                    NOT_FETCHED => "its machine did not fetch it",
                    _ if holds => "its profile holds messages",
                    _ => "it did not start or take it",
                };
                tracing::info!(%list, "an assistant's news did not arrive: {kind}");
                if to.info.status.is_none() && !off {
                    locked(&self.down).insert(list.clone(), None);
                }
                let failed = (!off).then(|| now + began.elapsed().as_millis() as u64);
                on_lists(state, move |l| {
                    let (id, _, desk, picked) = &*its;
                    l.unclaim(id, desk, &picked.iter().collect::<Vec<_>>(), now, failed)
                })
                .await;
                let what = match why.as_str() {
                    _ if off => None,
                    // Trying again changes nothing.
                    NO_MESSAGES => Some(ELSEWHERE),
                    // As far as its machine last said it takes them: it is tried again.
                    _ if holds && takes_messages(&snap, &to) == Some(true) => None,
                    _ if holds => Some(HOLDS),
                    _ => (o.desk.failed + 1 >= UNREAD).then_some(DOESNT_START),
                };
                if let Some(what) = what {
                    self.flag(state, &o, &to, what).await;
                }
            }
        }
    }

    /// Whether `s`, which had no process when it couldn't be told something, is up again for good: that
    /// is forgotten then. Also while it is at a dialog.
    async fn back(
        &self,
        state: &FleetState,
        id: &str,
        desk: &Desk,
        s: &FleetSession,
        now: u64,
    ) -> bool {
        if s.info.moving.is_some() || s.offline_since.is_some() {
            return false;
        }
        if locked(&self.met).insert(id.to_owned()) && desk.failed > 0 {
            locked(&self.down).insert(id.to_owned(), None);
        }
        let up = match locked(&self.down).get_mut(id) {
            Some(since) if s.info.status.is_some() => Some(*since.get_or_insert(now)),
            Some(since) => {
                *since = None;
                None
            }
            None => None,
        };
        let Some(at) = up.filter(|at| now.saturating_sub(*at) >= UP) else {
            return false;
        };
        let list = id.to_owned();
        if on_lists(state, move |l| l.is_up(&list, at)).await.is_some() {
            locked(&self.down).remove(id);
        }
        true
    }

    /// Take back what pooltime said of `s`, an assistant, where no list of its knows of that: it was said of
    /// it as the assistant before, or under another id.
    async fn settle_unknown(&self, state: &FleetState, s: &FleetSession) {
        if !(s.info.needs_you.as_ref()).is_some_and(|f| is_ours(&f.what)) {
            return;
        }
        // It may have been said since the lists were read.
        let its = s.info.clone();
        if on_lists(state, move |l| l.flags(&its)).await == Some(false) {
            if let Err(e) = state.settle_flag(&s.info.session_id) {
                tracing::warn!("a flag of an assistant's stays: {e:#}");
            }
        }
    }

    /// Tell the owner `what` is wrong with their assistant: once, until it is all right again.
    async fn flag(&self, state: &FleetState, o: &Office, s: &FleetSession, what: &'static str) {
        // What it asks of them itself goes first.
        if o.flag.is_some() || s.info.needs_you.is_some() {
            return;
        }
        let list = o.head.id.clone();
        if on_lists(state, move |l| l.set_flag(&list, Some(what)))
            .await
            .is_none()
        {
            return;
        }
        if let Err(e) = state.raise_flag(&s.info.session_id, what, true) {
            tracing::warn!("an assistant's owner was not told of it: {e:#}");
        }
    }

    /// Nothing is wrong with it any more.
    async fn settle(&self, state: &FleetState, o: &Office, session: &str) {
        let Some(flag) = &o.flag else { return };
        let s = state.registry().listed(session, Instant::now());
        if let Some(s) = s.filter(|s| s.info.needs_you.as_ref().is_some_and(|f| f.what == *flag)) {
            if let Err(e) = state.settle_flag(&s.info.session_id) {
                tracing::warn!("a flag of an assistant's stays: {e:#}");
                return;
            }
        }
        let list = o.head.id.clone();
        on_lists(state, move |l| l.set_flag(&list, None)).await;
    }
}

/// Take back what pooltime said of sessions that are the assistant of none of the lists that are on, by
/// `on`: their list was deleted, or has another one.
fn sweep_flags(state: &FleetState, on: &[String]) {
    let ours: Vec<String> = {
        let reg = state.registry();
        let all = reg.flags().filter(|(_, what)| is_ours(what));
        all.map(|(id, _)| id.to_owned()).collect()
    };
    for id in ours {
        // One that isn't there now may go by another id on its list.
        let Some(s) = state.registry().listed(&id, Instant::now()) else {
            continue;
        };
        let is = |a: &String| *a == id || s.info.is(a);
        if !on.iter().any(is) {
            if let Err(e) = state.settle_flag(&id) {
                tracing::warn!("a flag of a former assistant's stays: {e:#}");
            }
        }
    }
}

/// Look every [`LOOK_EVERY`] until the server goes. Needs a tokio runtime.
pub(super) fn spawn(state: &Arc<FleetState>) {
    if state.lists.is_none() {
        return;
    }
    let weak = Arc::downgrade(state);
    tokio::spawn(async move {
        let teller = Arc::new(Teller::new(WAIT));
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            let Some(state) = weak.upgrade() else { return };
            teller.look(&state, now_ms()).await.detach_all();
        }
    });
}

#[cfg(test)]
mod tests;
