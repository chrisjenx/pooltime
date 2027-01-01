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
use crate::fleet::proto::{FlagSource, FleetSession, NeedsYou, SessionInfo, Snapshot};
use crate::fleet::server::covers;
use crate::fleet::server::lists::{asking::Asking, is_ours};

/// A burst of questions is waited out for at most this many times what one is.
const AT_MOST: u32 = 3;

/// What was told of is kept this long: longer than a question is likely to stand.
const KEEP: Duration = Duration::from_secs(90 * 86_400);

/// What is open, to know it again. No words of it: those are never kept here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    /// `Q7` of the list, or the session that waits.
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
}

fn digest(words: &str) -> String {
    let d = Sha256::digest(words.as_bytes());
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// One thing that is open.
#[derive(Clone)]
pub struct Item {
    pub key: Key,
    /// The session that waits; `None` for a question of the list.
    pub session: Option<String>,
    /// The flag it has up: told of with it.
    pub flag: Option<String>,
    /// What it is, as a push may say it.
    says: Option<String>,
    /// Its owner was told of it before it was this assistant's.
    told: bool,
}

/// All that is open at the assistant of `a`, by what `snap` says. `told`: whether a push told of what a
/// session asks now.
pub fn items(a: &Asking, snap: &Snapshot, told: impl Fn(&str) -> bool, now: Instant) -> Vec<Item> {
    let open = (a.whole).open(&a.head.profile, &a.head.project, &snap.sessions);
    let open = open.into_iter().filter(|o| o.kind == Kind::Question);
    let (own, others): (Vec<_>, Vec<_>) = open.partition(|o| o.session.is_none());
    let listed = !own.is_empty();
    let mut out: Vec<Item> = (own.into_iter())
        .map(|o| Item {
            key: Key {
                of: o.key,
                id: None,
                words: String::new(),
            },
            session: None,
            flag: None,
            says: says::asked(&o.text),
            told: false,
        })
        .collect();
    let speaks_for = |s: &&FleetSession| {
        let with = s.info.alerts_with.as_ref();
        with.is_some_and(|w| w.list == a.head.id)
    };
    for s in snap.sessions.iter().filter(speaks_for) {
        let i = &s.info;
        // What the assistant says beside the questions of its list is about them.
        let beside = listed && a.is_its(i);
        let flag = i.needs_you.as_ref().filter(|f| flag_counts(f, beside, now));
        let flag_what = flag.map(|f| f.what.clone());
        let item = |id: Option<String>, words: &str, says: Option<String>, told: bool| Item {
            key: Key {
                of: i.session_id.clone(),
                id,
                words: digest(words),
            },
            session: Some(i.session_id.clone()),
            flag: flag_what.clone(),
            says,
            told,
        };
        if watch::needs_input(s) && (!covers::read_in_text(i) || (a.is_its(i) && !listed)) {
            let words = i.needs.as_deref().unwrap_or_default();
            let its = others
                .iter()
                .filter(|o| o.session.as_ref() == Some(&i.session_id));
            let mut ids: Vec<Option<String>> = its.map(|o| id_in(&o.key, i)).collect();
            if ids.is_empty() {
                ids.push(None);
            }
            let told = told(&i.session_id);
            out.extend((ids.into_iter()).map(|id| item(id, words, says::ask(s), told)));
        } else if let Some(f) = flag {
            let says = says::line(&f.what).map(|w| format!("Needs you: {w}"));
            out.push(item(None, &f.what, says, f.told));
        } else if watch::on_board(s) && !beside {
            out.push(item(None, "board", says::ask(s), told(&i.session_id)));
        }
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

/// The id in `prompt:<session>:<id>` or `dialog:<session>:<id>`.
fn id_in(key: &str, s: &SessionInfo) -> Option<String> {
    let (_, rest) = key.split_once(':')?;
    let id = rest
        .strip_prefix(s.session_id.as_str())?
        .strip_prefix(':')?;
    (!id.is_empty()).then(|| id.to_owned())
}

/// What is open at one assistant, and what its owner was told of.
#[derive(Default)]
struct Desk {
    /// What is open and not told of yet, and since when it was seen.
    new: Vec<(Key, Instant)>,
    told: Vec<Key>,
    /// When the last alert went.
    last: Option<Instant>,
    /// The devices that have not got that one yet.
    owed: HashSet<String>,
    /// The session whose notification it is, while something it told of is open.
    shown_as: Option<String>,
}

/// The alerts of all assistants.
#[derive(Default)]
pub struct Alerts {
    desks: HashMap<String, Desk>,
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
        match Store::open(db).and_then(|s| Ok((s.load()?, s))) {
            Ok((told, store)) => {
                for (list, key) in told {
                    out.desks.entry(list).or_default().told.push(key);
                }
                out.store = Some(store);
            }
            Err(e) => tracing::warn!(
                error = %format!("{e:#}"),
                "an assistant's questions may alert again after a restart: fleet.db"
            ),
        }
        out
    }

    /// `items` are open on `list` now, whose alert is the notification of session `shown_as`. `there`:
    /// whether a session is there to say what it waits for.
    pub fn look(
        &mut self,
        list: &str,
        shown_as: &str,
        items: &[Item],
        there: impl Fn(&str) -> bool,
        now: Instant,
    ) {
        let desk = self.desks.entry(list.to_owned()).or_default();
        let known = |k: &Key| items.iter().any(|i| i.key.is(k));
        // A question of a list that is open again was told of. A session that waits with the same words
        // once more waits anew.
        let over = |k: &Key| there(&k.of) && !known(k);
        let gone: Vec<Key> = desk.told.iter().filter(|k| over(k)).cloned().collect();
        desk.told.retain(|k| !over(k));
        let before: Vec<Key> = (items.iter())
            .filter(|i| i.told && !desk.told.iter().any(|k| k.is(&i.key)))
            .map(|i| i.key.clone())
            .collect();
        desk.told.extend(before.iter().cloned());
        desk.new = (items.iter())
            .filter(|i| !desk.told.iter().any(|k| k.is(&i.key)))
            .map(|i| {
                let was = desk.new.iter().find(|(k, _)| k.is(&i.key));
                (i.key.clone(), was.map_or(now, |(_, at)| *at))
            })
            .collect();
        let stands = desk.shown_as.is_some() && desk.told.iter().any(known);
        desk.shown_as = stands.then(|| shown_as.to_owned());
        if !stands {
            desk.owed.clear();
        }
        self.stored(|s| {
            s.forget(list, &gone)?;
            s.add(list, &before)
        });
    }

    /// Only `lists` are on: no alert of another stands, and what was told of stays told.
    pub fn only(&mut self, lists: &[&str]) {
        for (_, desk) in (self.desks.iter_mut()).filter(|(l, _)| !lists.contains(&l.as_str())) {
            desk.new.clear();
            desk.owed.clear();
            desk.shown_as = None;
        }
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

    /// An alert told of all that is open on `list`; `owed` are the devices it has not reached.
    pub fn told(&mut self, list: &str, shown_as: &str, owed: HashSet<String>, now: Instant) {
        let desk = self.desks.entry(list.to_owned()).or_default();
        let new: Vec<Key> = desk.new.drain(..).map(|(k, _)| k).collect();
        desk.told.extend(new.iter().cloned());
        desk.owed = owed;
        desk.last = Some(now);
        desk.shown_as = Some(shown_as.to_owned());
        self.stored(|s| s.add(list, &new));
    }

    /// The last alert of `list` reached `device`, or will not.
    pub fn settled(&mut self, list: &str, device: &str) {
        if let Some(d) = self.desks.get_mut(list) {
            d.owed.remove(device);
        }
    }

    /// The sessions as whose notification an alert is on the phones that is still true.
    pub fn standing(&self) -> HashSet<String> {
        self.desks
            .values()
            .filter_map(|d| d.shown_as.clone())
            .collect()
    }

    fn stored(&self, f: impl FnOnce(&Store) -> anyhow::Result<()>) {
        if let Some(Err(e)) = self.store.as_ref().map(f) {
            tracing::warn!("what an assistant's owner was told of is not kept: {e:#}");
        }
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
    let count = match items.len() {
        1 => "1 question for you".to_owned(),
        n => format!("{n} questions for you"),
    };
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
                 list TEXT NOT NULL,
                 what TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 PRIMARY KEY (list, what)
             );",
        )?;
        let old = crate::util::now_ms().saturating_sub(KEEP.as_millis() as u64);
        conn.execute("DELETE FROM push_asks WHERE at < ?1", [old as i64])?;
        Ok(Store { conn })
    }

    fn load(&self) -> anyhow::Result<Vec<(String, Key)>> {
        let mut q = self
            .conn
            .prepare("SELECT list, what FROM push_asks ORDER BY at")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let rows = rows.collect::<Result<Vec<_>, _>>()?;
        let read = |(l, k): (String, String)| Some((l, serde_json::from_str(&k).ok()?));
        Ok(rows.into_iter().filter_map(read).collect())
    }

    fn add(&self, list: &str, keys: &[Key]) -> anyhow::Result<()> {
        let now = crate::util::now_ms() as i64;
        for k in keys {
            self.conn.execute(
                "INSERT OR REPLACE INTO push_asks (list, what, at) VALUES (?1, ?2, ?3)",
                params![list, serde_json::to_string(k)?, now],
            )?;
        }
        Ok(())
    }

    fn forget(&self, list: &str, keys: &[Key]) -> anyhow::Result<()> {
        for k in keys {
            self.conn.execute(
                "DELETE FROM push_asks WHERE list = ?1 AND what = ?2",
                params![list, serde_json::to_string(k)?],
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
