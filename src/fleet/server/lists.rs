//! The assistants' lists ([`crate::fleet::list`]) in `fleet.db`: one row for each list and one for
//! each thing on it, with a history. Nothing is cached, so two generations of the server never
//! disagree. The text is the owner's own: it is in no log, and an error never repeats it.

pub(super) mod asking;
mod checks;
mod closings;
mod heard;
pub mod lives;
pub(super) mod news;
mod pictures;
mod pulls;
mod reads;
mod takeover;

pub(super) use checks::runs_on;
pub use heard::{Deed, Pressed, Speaker, Told};
pub(super) use lives::{asks, listed, standing, Known};
pub(super) use news::{assistants, at_work, in_turn, is_ours};
pub(super) use pictures::IN_ALL as PICTURES_IN_ALL;
pub use takeover::{TakenOver, Wish};

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::de::DeserializeOwned;
use serde::Serialize;

use super::mcp::WORK_PROFILE;
use super::FleetState;
use crate::config::ListsCfg;
use crate::fleet::list::levels::{Change, Decision, Rule};
use crate::fleet::list::{About, Message, Question, Request, Whole};

const DAY: u64 = 24 * 3600 * 1000;
/// How long a message is kept that no request comes from, once it is sorted.
const KEEP_MESSAGES: u64 = 30 * DAY;
/// How long a list stays, shut, whose profile must not keep text any more.
const KEEP_SHUT: u64 = 7 * DAY;
const SWEEP_EVERY: Duration = Duration::from_secs(3600);

/// The kinds of thing on a list, as their rows name them.
const MESSAGE: &str = "message";
const REQUEST: &str = "request";
const QUESTION: &str = "question";
const CHANGE: &str = "change";
const RULE: &str = "rule";
const DECISION: &str = "decision";

/// Why a list isn't read or changed.
#[derive(Debug)]
pub enum ListError {
    Unknown,
    /// The profile's text must not be kept.
    Refused(String),
    /// There is one for that profile and project.
    Taken,
    /// Something else was said with that id.
    Said,
    /// The question isn't what the owner was shown.
    NotShown,
    /// The assistant has read already what the owner would change.
    Read(String),
    /// Not as the rules of a list have it; said to whoever asked, as it is.
    Bad(String),
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for ListError {
    fn from(e: E) -> ListError {
        ListError::Failed(e.into())
    }
}

/// Which list, and what the server alone sets of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Head {
    pub id: String,
    pub profile: String,
    /// `owner/repo[/subfolder]`, or as [`crate::fleet::proto::SessionInfo::project`] has it; empty
    /// for an assistant of no project.
    pub project: String,
    /// The machine of the assistant's session.
    pub machine: Option<String>,
    /// Higher after each change.
    pub rev: u64,
    pub made_at: u64,
}

pub struct ListStore {
    conn: Mutex<Connection>,
    cfg: ListsCfg,
}

impl ListStore {
    pub fn open(db: &Path, cfg: ListsCfg) -> anyhow::Result<ListStore> {
        let conn = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // Deleted text is overwritten, not left in free pages.
        conn.pragma_update(None, "secure_delete", true)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS lists (
                 id TEXT PRIMARY KEY,
                 profile TEXT NOT NULL,
                 project TEXT NOT NULL,
                 machine TEXT,
                 about TEXT NOT NULL,
                 rev INTEGER NOT NULL,
                 last TEXT NOT NULL,
                 made_at INTEGER NOT NULL,
                 shut_at INTEGER,
                 UNIQUE (profile, project)
             );
             CREATE TABLE IF NOT EXISTS list_items (
                 list TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 n INTEGER NOT NULL,
                 body TEXT NOT NULL,
                 PRIMARY KEY (list, kind, n)
             );
             CREATE TABLE IF NOT EXISTS list_history (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 list TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 n INTEGER NOT NULL,
                 at INTEGER NOT NULL,
                 who TEXT NOT NULL,
                 what TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS list_history_of ON list_history (list, kind, n);",
        )?;
        conn.execute_batch(closings::TABLES)?;
        conn.execute_batch(heard::TABLES)?;
        conn.execute_batch(news::TABLES)?;
        news::add_columns(&conn)?;
        conn.execute_batch(pictures::TABLES)?;
        conn.execute_batch(pulls::TABLES)?;
        conn.execute_batch(takeover::TABLES)?;
        Ok(ListStore {
            conn: Mutex::new(conn),
            cfg,
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether nothing of `profile` may be kept.
    pub fn refuses(&self, profile: &str) -> bool {
        profile == WORK_PROFILE || self.cfg.refuse_profiles.iter().any(|p| p == profile)
    }

    fn allowed(&self, profile: &str) -> Result<(), ListError> {
        match self.refuses(profile) {
            true => Err(ListError::Refused(format!(
                "no text of the profile {profile} may be kept, so it can't have an assistant's list \
                 (`[fleet.lists] refuse_profiles`)"
            ))),
            false => Ok(()),
        }
    }

    /// A new list, which nobody has yet.
    pub fn make(
        &self,
        profile: &str,
        project: &str,
        title: &str,
        now: u64,
    ) -> Result<Head, ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let head = self.make_in(&tx, profile, project, title, now)?;
        tx.commit()?;
        Ok(head)
    }

    /// [`ListStore::make`] as a part of `tx`.
    fn make_in(
        &self,
        tx: &Transaction<'_>,
        profile: &str,
        project: &str,
        title: &str,
        now: u64,
    ) -> Result<Head, ListError> {
        self.allowed(profile)?;
        let head = Head {
            id: crate::util::random_hex(8),
            profile: profile.into(),
            project: project.into(),
            machine: None,
            rev: 1,
            made_at: now,
        };
        let about = About {
            title: title.into(),
            ..About::default()
        };
        let made = tx.execute(
            "INSERT OR IGNORE INTO lists (id, profile, project, about, rev, last, made_at)
             VALUES (?1, ?2, ?3, ?4, 1, '{}', ?5)",
            params![head.id, profile, project, json(&about)?, now as i64],
        )?;
        if made == 0 {
            return Err(ListError::Taken);
        }
        let sql = "INSERT INTO list_noting (list, at) VALUES (?1, ?2)";
        tx.execute(sql, params![head.id, now as i64])?;
        Ok(head)
    }

    /// Every list that may be read, by profile and project.
    pub fn all(&self) -> Result<Vec<(Head, About)>, ListError> {
        let conn = self.conn();
        let mut q = conn.prepare(&format!("{HEAD} ORDER BY profile, project"))?;
        let rows = q.query_map([], head_of)?.collect::<Result<Vec<_>, _>>()?;
        let kept = rows.into_iter().filter(|(h, ..)| !self.refuses(&h.profile));
        // One that a newer version wrote, which this one can't read, hides no other.
        let read =
            |(h, about, _): (Head, String, String)| Some((h, serde_json::from_str(&about).ok()?));
        Ok(kept.filter_map(read).collect())
    }

    /// Whether the owner answered the flag raised at `since` on one of the lists.
    pub fn flag_answered(&self, since: u64) -> Result<bool, ListError> {
        for (h, _) in self.all()? {
            // One that this build can't read hides no flag either.
            if self.read(&h.id).is_ok_and(|(_, l)| l.flag_answered(since)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether [`ListStore::all`] leaves one out that it can't read.
    fn hides_any(&self) -> Result<bool, ListError> {
        let conn = self.conn();
        let mut q = conn.prepare("SELECT about FROM lists")?;
        let all = q.query_map([], |r| r.get::<_, String>(0))?;
        let all = all.collect::<Result<Vec<_>, _>>()?;
        Ok(all
            .iter()
            .any(|a| serde_json::from_str::<About>(a).is_err()))
    }

    pub fn read(&self, id: &str) -> Result<(Head, Whole), ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let read = load(&tx, id)?;
        self.allowed(&read.0.profile)?;
        Ok(read)
    }

    /// Change list `id` with `apply`, all of it or nothing; `who` did `what`, which the history says
    /// of each thing that changed. `what` is the name of a deed, never the owner's words.
    pub fn change<T>(
        &self,
        id: &str,
        (who, what): (&str, &str),
        now: u64,
        apply: impl FnOnce(&mut Head, &mut Whole) -> Result<T, ListError>,
    ) -> Result<(T, u64), ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let done = self.change_in(&tx, id, (who, what), now, apply)?;
        tx.commit()?;
        Ok(done)
    }

    /// [`ListStore::change`] as a part of `tx`.
    fn change_in<T>(
        &self,
        tx: &Transaction<'_>,
        id: &str,
        (who, what): (&str, &str),
        now: u64,
        apply: impl FnOnce(&mut Head, &mut Whole) -> Result<T, ListError>,
    ) -> Result<(T, u64), ListError> {
        let (was_head, was) = load(tx, id)?;
        self.allowed(&was_head.profile)?;
        let (mut head, mut list) = (was_head.clone(), was.clone());
        let out = apply(&mut head, &mut list)?;
        if (&head, &list) == (&was_head, &was) {
            return Ok((out, head.rev));
        }
        let rev = was_head.rev + 1;
        write(tx, id, MESSAGE, &was.messages, &list.messages)?;
        write(tx, id, REQUEST, &was.requests, &list.requests)?;
        write(tx, id, QUESTION, &was.questions, &list.questions)?;
        write(tx, id, CHANGE, &was.changes, &list.changes)?;
        write(tx, id, RULE, &was.rules, &list.rules)?;
        write(tx, id, DECISION, &was.decisions, &list.decisions)?;
        tx.execute(
            "UPDATE lists SET machine = ?2, about = ?3, rev = ?4, last = ?5 WHERE id = ?1",
            params![
                id,
                head.machine,
                json(&list.about)?,
                rev as i64,
                json(&list.last)?
            ],
        )?;
        if was.about.assistant != list.about.assistant {
            news::begins_anew(tx, id)?;
        }
        let note = |kind: &str, n: u64| {
            tx.execute(
                "INSERT INTO list_history (list, kind, n, at, who, what)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, kind, n as i64, now as i64, who, what],
            )
        };
        let all = [
            (MESSAGE, changed(&was.messages, &list.messages)),
            (REQUEST, changed(&was.requests, &list.requests)),
            (QUESTION, changed(&was.questions, &list.questions)),
            (CHANGE, changed(&was.changes, &list.changes)),
            (RULE, changed(&was.rules, &list.rules)),
            (DECISION, changed(&was.decisions, &list.decisions)),
        ];
        for (kind, n) in all
            .iter()
            .flat_map(|(k, all)| all.iter().map(move |n| (k, n)))
        {
            note(kind, *n)?;
        }
        if was.about != list.about || was_head.machine != head.machine {
            note("list", 0)?;
        }
        Ok((out, rev))
    }

    /// Delete list `id` and all that is on it, also one that is shut.
    pub fn delete(&self, id: &str) -> Result<(), ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let there = erase(&tx, id)?;
        tx.commit()?;
        there.then_some(()).ok_or(ListError::Unknown)
    }

    /// Drop what is over: old requests and messages, and the lists of profiles that must not keep text
    /// (shut at once, gone after [`KEEP_SHUT`]).
    pub fn sweep(&self, now: u64) -> Result<(), ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows: Vec<(String, String, Option<i64>)> = tx
            .prepare("SELECT id, profile, shut_at FROM lists")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        pictures::drop_left(&tx)?;
        closings::sweep(&tx, now)?;
        heard::sweep(&tx, now)?;
        news::sweep(&tx, now)?;
        for (id, profile, shut_at) in rows {
            match (self.refuses(&profile), shut_at) {
                (true, None) => {
                    tracing::warn!(%profile, "an assistant's list is shut: its profile must keep no text. It is deleted in 7 days");
                    tx.execute(
                        "UPDATE lists SET shut_at = ?2 WHERE id = ?1",
                        params![id, now as i64],
                    )?;
                }
                (true, Some(at)) if now.saturating_sub(at as u64) >= KEEP_SHUT => {
                    tracing::warn!(%profile, "an assistant's list is deleted: its profile must keep no text");
                    erase(&tx, &id)?;
                }
                (false, Some(_)) => {
                    tx.execute("UPDATE lists SET shut_at = NULL WHERE id = ?1", [&id])?;
                }
                _ => {}
            }
            if self.refuses(&profile) {
                continue;
            }
            let (_, mut list) = match load(&tx, &id) {
                Ok(l) => l,
                Err(e) => {
                    // One that this build can't read is left as it is, and the others go on.
                    tracing::warn!(list = %id, error = ?kind_of(&e), "an assistant's list can't be read");
                    continue;
                }
            };
            let keep = match self.cfg.keep_days {
                0 => u64::MAX,
                days => u64::from(days) * DAY,
            };
            let gone = list.forget(now, keep, KEEP_MESSAGES);
            let gone = [
                (REQUEST, gone.requests),
                (MESSAGE, gone.messages),
                (QUESTION, gone.questions),
                (CHANGE, gone.changes),
                (RULE, gone.rules),
                (DECISION, gone.decisions),
            ];
            if gone.iter().any(|(_, all)| !all.is_empty()) {
                tx.execute("UPDATE lists SET rev = rev + 1 WHERE id = ?1", [&id])?;
            }
            for (kind, gone) in gone {
                for n in gone {
                    drop_item(&tx, &id, kind, n)?;
                    tx.execute(
                        "DELETE FROM list_history WHERE list = ?1 AND kind = ?2 AND n = ?3",
                        params![id, kind, n as i64],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

/// What went wrong, without what the list says.
pub(super) fn kind_of(e: &ListError) -> &'static str {
    match e {
        ListError::Failed(e) if e.is::<serde_json::Error>() => "not as this version writes it",
        ListError::Failed(_) => "the database",
        _ => "refused",
    }
}

const HEAD: &str = "SELECT id, profile, project, machine, rev, made_at, about, last FROM lists";

fn head_of(r: &rusqlite::Row<'_>) -> rusqlite::Result<(Head, String, String)> {
    let head = Head {
        id: r.get(0)?,
        profile: r.get(1)?,
        project: r.get(2)?,
        machine: r.get(3)?,
        rev: r.get::<_, i64>(4)? as u64,
        made_at: r.get::<_, i64>(5)? as u64,
    };
    Ok((head, r.get(6)?, r.get(7)?))
}

fn load(tx: &Transaction<'_>, id: &str) -> Result<(Head, Whole), ListError> {
    let (head, about, last) = tx
        .query_row(&format!("{HEAD} WHERE id = ?1"), [id], head_of)
        .optional()?
        .ok_or(ListError::Unknown)?;
    let whole = Whole {
        about: serde_json::from_str(&about)?,
        messages: items::<Message>(tx, id, MESSAGE)?,
        requests: items::<Request>(tx, id, REQUEST)?,
        questions: items::<Question>(tx, id, QUESTION)?,
        changes: items::<Change>(tx, id, CHANGE)?,
        rules: items::<Rule>(tx, id, RULE)?,
        decisions: items::<Decision>(tx, id, DECISION)?,
        last: serde_json::from_str(&last)?,
    };
    Ok((head, whole))
}

fn items<T: DeserializeOwned>(
    tx: &Transaction<'_>,
    id: &str,
    kind: &str,
) -> Result<BTreeMap<u64, T>, ListError> {
    let mut q = tx.prepare("SELECT n, body FROM list_items WHERE list = ?1 AND kind = ?2")?;
    let rows = q.query_map([id, kind], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?)))?;
    rows.map(|row| {
        let (n, body): (i64, String) = row?;
        Ok((n as u64, serde_json::from_str(&body)?))
    })
    .collect()
}

fn json(v: &impl Serialize) -> Result<String, ListError> {
    Ok(serde_json::to_string(v)?)
}

/// The numbers that are new in `now`, changed or gone.
fn changed<T: PartialEq>(was: &BTreeMap<u64, T>, now: &BTreeMap<u64, T>) -> Vec<u64> {
    let gone = was.keys().filter(|n| !now.contains_key(n));
    let new = now.iter().filter(|(n, v)| was.get(n) != Some(v));
    gone.chain(new.map(|(n, _)| n)).copied().collect()
}

fn write<T: PartialEq + Serialize>(
    tx: &Transaction<'_>,
    id: &str,
    kind: &str,
    was: &BTreeMap<u64, T>,
    now: &BTreeMap<u64, T>,
) -> Result<(), ListError> {
    for n in changed(was, now) {
        match now.get(&n) {
            Some(v) => {
                tx.execute(
                    "INSERT OR REPLACE INTO list_items (list, kind, n, body) VALUES (?1, ?2, ?3, ?4)",
                    params![id, kind, n as i64, json(v)?],
                )?;
            }
            None => drop_item(tx, id, kind, n)?,
        }
    }
    Ok(())
}

fn drop_item(tx: &Transaction<'_>, id: &str, kind: &str, n: u64) -> Result<(), ListError> {
    tx.execute(
        "DELETE FROM list_items WHERE list = ?1 AND kind = ?2 AND n = ?3",
        params![id, kind, n as i64],
    )?;
    match kind {
        QUESTION => pictures::drop_of(tx, id, n),
        _ => Ok(()),
    }
}

/// Whether there was one.
fn erase(tx: &Transaction<'_>, id: &str) -> Result<bool, ListError> {
    for table in [
        "list_items",
        "list_history",
        "list_closings",
        "list_heard",
        "list_sessions",
        "list_noting",
        "list_news",
        "list_news_times",
        "list_desk",
        "list_pictures",
        "list_pulls",
        "list_taken",
    ] {
        tx.execute(&format!("DELETE FROM {table} WHERE list = ?1"), [id])?;
    }
    Ok(tx.execute("DELETE FROM lists WHERE id = ?1", [id])? > 0)
}

/// Write down where the assistants' sessions moved to: the records of the moves go after some days.
pub(super) fn follow(state: &FleetState, lists: &ListStore) -> Result<(), ListError> {
    for (head, about) in lists.all()? {
        let to = (about.assistant.as_deref())
            .and_then(|s| state.registry().moved_to(s).map(str::to_owned));
        if to.is_none() || to == head.machine {
            continue;
        }
        let moved = lists.change(
            &head.id,
            ("server", "moved"),
            crate::util::now_ms(),
            |h, l| {
                // Not when the owner chose another session just now.
                if l.about.assistant == about.assistant {
                    h.machine = to;
                }
                Ok(())
            },
        );
        // One that can't be read keeps no other from being followed.
        if let Err(e) = moved {
            tracing::warn!(list = %head.id, error = ?kind_of(&e), "a list did not follow its assistant");
        }
    }
    Ok(())
}

/// Drop what is over, and note the moves, now and once an hour; and tell the assistants their news
/// ([`news`]). Needs a tokio runtime.
pub fn spawn(state: &Arc<FleetState>) {
    news::spawn(state);
    asking::spawn(state);
    super::routes::setup::spawn(state);
    let weak: Weak<FleetState> = Arc::downgrade(state);
    tokio::spawn(async move {
        while let Some((state, lists)) = weak
            .upgrade()
            .and_then(|s| Some((s.clone(), s.lists.clone()?)))
        {
            let work = move || follow(&state, &lists).and(lists.sweep(crate::util::now_ms()));
            let swept = tokio::task::spawn_blocking(work).await;
            if let Ok(Err(e)) = swept {
                tracing::warn!(error = ?kind_of(&e), "the assistants' lists were not swept");
            }
            tokio::time::sleep(SWEEP_EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::list::Source;

    fn store(db: &Path, refuse: &[&str]) -> ListStore {
        let cfg = ListsCfg {
            refuse_profiles: refuse.iter().map(|s| s.to_string()).collect(),
            ..ListsCfg::default()
        };
        ListStore::open(db, cfg).unwrap()
    }

    fn said(text: &str) -> Message {
        serde_json::from_value(serde_json::json!({"text": text, "at": 1, "source": "pressed"}))
            .unwrap()
    }

    fn hear(s: &ListStore, id: &str, text: &str) -> u64 {
        let add = |_: &mut Head, l: &mut Whole| Ok(l.hear(said(text)).0);
        s.change(id, ("view phone", "said"), 5, add).unwrap().0
    }

    fn in_file(db: &Path, text: &str) -> bool {
        let bytes = std::fs::read(db).unwrap();
        bytes.windows(text.len()).any(|w| w == text.as_bytes())
    }

    #[test]
    fn a_list_outlives_the_server_and_deleting_it_leaves_no_text() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let id = {
            let s = store(&db, &[]);
            let h = s.make("claude", "o/shop", "Shop", 1).unwrap();
            assert_eq!(hear(&s, &h.id, "Paint the shed green"), 1);
            h.id
        };
        let s = store(&db, &[]);
        let (h, l) = s.read(&id).unwrap();
        assert_eq!((h.rev, l.last.message), (2, 1));
        assert_eq!(l.messages[&1].text, "Paint the shed green");
        assert_eq!(l.messages[&1].source, Source::Pressed);
        assert!(in_file(&db, "Paint the shed green"));
        s.delete(&id).unwrap();
        assert!(!in_file(&db, "Paint the shed green"), "still in the file");
        assert!(matches!(s.read(&id), Err(ListError::Unknown)));
        assert!(matches!(s.delete(&id), Err(ListError::Unknown)));
    }

    /// The copies of pictures go with their question, and are never more than there is room for: those of a
    /// question that is over make room, never those of one that waits.
    #[test]
    fn a_questions_pictures_have_an_end_and_a_limit() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let s = store(&db, &[]);
        let id = s.make("claude", "o/shop", "Shop", 1).unwrap().id;
        let set = |n: u64, ended: serde_json::Value| {
            let mut q = serde_json::json!({"text": "This one?", "kind": "look", "at": 1});
            q.as_object_mut()
                .unwrap()
                .extend(ended.as_object().unwrap().clone());
            let q: Question = serde_json::from_value(q).unwrap();
            let add = |_: &mut Head, l: &mut Whole| {
                l.questions.insert(n, q);
                Ok(())
            };
            s.change(&id, ("assistant", "asked"), 5, add).unwrap();
        };
        let open = || serde_json::json!({});
        let keep = |n: u64, text: &str| {
            let all = [(1, text.as_bytes().to_vec())];
            s.keep_pictures(&id, n, &all, 30).unwrap()
        };
        let has = |n: u64| s.picture(&id, n, 1).unwrap().is_some();
        (1..=4).for_each(|n| set(n, open()));
        assert!(keep(1, "ten bytes1") && keep(2, "ten bytes2") && keep(3, "ten bytes3"));
        assert_eq!(s.picture(&id, 1, 1).unwrap().unwrap(), b"ten bytes1");
        assert_eq!(s.picture(&id, 1, 2).unwrap(), None);
        // All of them wait: there is no room, and nothing of theirs goes.
        assert!(!keep(4, "ten bytes4"));
        assert_eq!([1, 2, 3, 4].map(has), [true, true, true, false]);
        // One that is over makes room, the one that has been the longest.
        set(3, serde_json::json!({"settled_at": 7, "settled": "over"}));
        let answer = serde_json::json!({"picked": 1, "at": 2, "source": "pressed"});
        set(1, serde_json::json!({"answer": answer, "taken_at": 6}));
        assert!(keep(4, "ten bytes4"));
        assert_eq!([1, 2, 3, 4].map(has), [false, true, true, true]);
        // No question, no copy.
        assert!(s.keep_pictures(&id, 9, &[(1, vec![1])], 90).unwrap() && !has(9));
        // Left by an older server, which knows nothing of them: the next sweep takes them.
        s.conn()
            .execute(
                "DELETE FROM list_items WHERE kind = 'question' AND n = 4",
                [],
            )
            .unwrap();
        s.sweep(5).unwrap();
        assert!(!has(4) && !in_file(&db, "ten bytes4"));
        // They go with their question, and with the list.
        let keep_answers = KEEP_MESSAGES;
        s.sweep(7 + keep_answers).unwrap();
        assert_eq!([2, 3].map(has), [true, false]);
        assert!(in_file(&db, "ten bytes2") && !in_file(&db, "ten bytes3"));
        s.delete(&id).unwrap();
        assert!(!has(2) && !in_file(&db, "ten bytes2"));
    }

    #[test]
    fn a_profile_has_one_list_for_each_project() {
        let d = tempfile::tempdir().unwrap();
        let s = store(&d.path().join("fleet.db"), &[]);
        for (profile, project) in [("a", "o/shop"), ("b", "o/shop"), ("a", ""), ("a", "o/bar")] {
            s.make(profile, project, "x", 1).unwrap();
        }
        assert!(matches!(
            s.make("a", "o/shop", "y", 1),
            Err(ListError::Taken)
        ));
        assert!(matches!(s.make("a", "", "y", 1), Err(ListError::Taken)));
        assert_eq!(s.all().unwrap().len(), 4);
    }

    /// All of a change or nothing, and one that changes nothing isn't one.
    #[test]
    fn a_change_is_whole() {
        let d = tempfile::tempdir().unwrap();
        let s = store(&d.path().join("fleet.db"), &[]);
        let id = s.make("a", "", "x", 1).unwrap().id;
        let refused = s.change(&id, ("x", "y"), 2, |_, l| {
            l.hear(said("half"));
            Err::<(), _>(ListError::Bad("no".into()))
        });
        assert!(matches!(refused, Err(ListError::Bad(_))));
        assert!(s.read(&id).unwrap().1.messages.is_empty());
        assert_eq!(s.change(&id, ("x", "y"), 2, |_, _| Ok(())).unwrap().1, 1);
        let history = |s: &ListStore| -> Vec<(String, i64, String)> {
            let conn = s.conn();
            let mut q = conn
                .prepare("SELECT kind, n, who FROM list_history ORDER BY seq")
                .unwrap();
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
            rows.unwrap().map(Result::unwrap).collect()
        };
        assert!(history(&s).is_empty());
        hear(&s, &id, "one");
        s.change(&id, ("view", "handed over"), 3, |h, _| {
            h.machine = Some("m1".into());
            Ok(())
        })
        .unwrap();
        let want = [("message", 1, "view phone"), ("list", 0, "view")];
        let want = want.map(|(k, n, w)| (k.to_string(), n, w.to_string()));
        assert_eq!(history(&s), want);
        assert_eq!(s.read(&id).unwrap().0.machine.as_deref(), Some("m1"));
    }

    #[test]
    fn a_profile_that_keeps_no_text_gets_no_list_and_loses_the_one_it_had() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let s = store(&db, &[]);
        let refused = |r| matches!(r, Err(ListError::Refused(_)));
        assert!(refused(s.make(WORK_PROFILE, "", "x", 1)), "always");
        let id = s.make("client", "o/shop", "x", 1).unwrap().id;
        hear(&s, &id, "Paint the shed green");
        let s = store(&db, &["client"]);
        assert!(s.all().unwrap().is_empty(), "before any sweep");
        assert!(matches!(s.read(&id), Err(ListError::Refused(_))));
        let change = s.change(&id, ("x", "y"), 2, |_, _| Ok(()));
        assert!(matches!(change, Err(ListError::Refused(_))));
        s.sweep(DAY).unwrap();
        s.sweep(DAY + KEEP_SHUT - 1).unwrap();
        assert!(in_file(&db, "Paint the shed green"));
        // A slip of the pen: nothing is lost, and the days begin anew.
        store(&db, &[]).sweep(DAY + KEEP_SHUT).unwrap();
        assert_eq!(store(&db, &[]).read(&id).unwrap().1.messages.len(), 1);
        s.sweep(30 * DAY).unwrap();
        s.sweep(30 * DAY + KEEP_SHUT).unwrap();
        assert!(!in_file(&db, "Paint the shed green"), "still in the file");
    }

    #[test]
    fn what_is_over_goes_with_its_history() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let s = store(&db, &[]);
        let id = s.make("a", "", "x", 1).unwrap().id;
        hear(&s, &id, "keep this one");
        hear(&s, &id, "nothing to do here");
        s.change(&id, ("x", "sorted"), 6, |_, l| {
            l.messages.get_mut(&2).unwrap().sorted_at = Some(6);
            Ok(())
        })
        .unwrap();
        s.sweep(KEEP_MESSAGES + 5).unwrap();
        assert_eq!(s.read(&id).unwrap().1.messages.len(), 2);
        let rev = |s: &ListStore| s.read(&id).unwrap().0.rev;
        let was = rev(&s);
        s.sweep(KEEP_MESSAGES + 6).unwrap();
        assert_eq!(rev(&s), was + 1);
        let left: Vec<u64> = s.read(&id).unwrap().1.messages.into_keys().collect();
        assert_eq!(left, [1]);
        assert!(!in_file(&db, "nothing to do here"));
        let of_2: i64 = s
            .conn()
            .query_row("SELECT COUNT(*) FROM list_history WHERE n = 2", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(of_2, 0);
        assert_eq!(hear(&s, &id, "a third"), 3, "its number isn't given again");

        let old = serde_json::json!({"title": "x", "words": "an old wish", "asked_at": 1, "closed_at": 1});
        s.change(&id, ("x", "y"), 7, |_, l| {
            l.requests.insert(1, serde_json::from_value(old).unwrap());
            Ok(())
        })
        .unwrap();
        let kept = |keep_days: u32, now: u64| {
            let cfg = ListsCfg {
                keep_days,
                ..ListsCfg::default()
            };
            let s = ListStore::open(&db, cfg).unwrap();
            s.sweep(now).unwrap();
            s.read(&id).unwrap().1.requests.len()
        };
        assert_eq!(kept(0, 9999 * DAY), 1, "0 keeps them");
        assert_eq!(kept(5, 5 * DAY), 1);
        assert_eq!(kept(5, 5 * DAY + 1), 0);
        assert!(!in_file(&db, "an old wish"));
    }

    /// As after going back to an older version.
    #[test]
    fn a_list_that_cant_be_read_hides_no_other_and_stays() {
        let d = tempfile::tempdir().unwrap();
        let s = store(&d.path().join("fleet.db"), &[]);
        let new = s.make("a", "", "x", 1).unwrap().id;
        s.make("b", "", "y", 1).unwrap();
        let sql = "UPDATE lists SET about = replace(about, 'setting_up', 'dreaming') WHERE id = ?1";
        assert_eq!(s.conn().execute(sql, [&new]).unwrap(), 1);
        assert_eq!(s.all().unwrap().len(), 1);
        assert!(matches!(s.read(&new), Err(ListError::Failed(_))));
        s.sweep(9999 * DAY).unwrap();
        assert!(in_file(&d.path().join("fleet.db"), "dreaming"));
    }
}
