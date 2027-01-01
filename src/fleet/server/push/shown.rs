//! What each phone shows of each session, as far as this server sent it, in `fleet.db`: so what is over goes
//! from the phones also when the server was restarted since. No words of it are kept.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Context;
use rusqlite::{params, Connection};

use super::asks::EARLY;
use super::{Category, Notice};
use crate::fleet::proto::Snapshot;

/// The kind of a session's notification on a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// Needs input or a reminder of that: removed once the session no longer needs its owner.
    Waiting,
    /// A flag alone, or a reminder of one: removed once the session shows no flag, even while its
    /// machine is offline. It may have replaced a question's, and then stays until that ends too.
    Flag,
    /// Finished: removed when the owner comes to a view.
    Finished,
    /// What is open at an assistant ([`super::asks`]): removed once none of that is, wherever its session is.
    Asks,
    /// What such a session itself waits for, or a move of it, in that alert's place: removed once both are over.
    AsksAndWaiting,
    /// A move: removed only with its session.
    Other,
}

impl Shown {
    pub fn of(n: &Notice) -> Shown {
        match n.category {
            Category::NeedsInput | Category::Reminder => Shown::Waiting,
            Category::Finished => Shown::Finished,
            Category::System => Shown::Other,
        }
    }

    /// Each kind with its name in `fleet.db`.
    const NAMES: [(Shown, &'static str); 6] = [
        (Shown::Waiting, "waiting"),
        (Shown::Flag, "flag"),
        (Shown::Finished, "finished"),
        (Shown::Asks, "asks"),
        (Shown::AsksAndWaiting, "asks_and_waiting"),
        (Shown::Other, "other"),
    ];

    fn name(self) -> &'static str {
        let of = Self::NAMES.iter().find(|(k, _)| *k == self);
        of.map_or("other", |(_, n)| n)
    }

    /// One that a newer server wrote goes with its session.
    fn named(name: &str) -> Shown {
        let of = Self::NAMES.iter().find(|(_, n)| *n == name);
        of.map_or(Shown::Other, |(k, _)| *k)
    }
}

/// (device token, session).
pub type Key = (String, String);

/// What the phones show.
#[derive(Default)]
pub struct Shades {
    shown: HashMap<Key, Shown>,
    /// Those a server before this one sent, and nothing since took the place of.
    left: HashSet<Key>,
    /// The sessions of those that no machine has listed yet, since when.
    unheard: Option<(Instant, HashSet<String>)>,
    store: Option<Store>,
    /// No server before this one kept it.
    first: bool,
}

impl Shades {
    /// With what the server before this one left on the phones.
    pub fn open(db: &Path) -> Shades {
        let opened = Store::open(db).and_then(|(s, first)| Ok((s.load()?, s, first)));
        match opened {
            Ok((shown, store, first)) => {
                let mut out = Shades {
                    store: Some(store),
                    first,
                    ..Shades::default()
                };
                shown.into_iter().for_each(|(k, kind)| out.leave(k, kind));
                out
            }
            Err(e) => {
                tracing::warn!(
                    error = %format!("{e:#}"),
                    "what the phones show won't outlast a restart: fleet.db"
                );
                Shades {
                    first: true,
                    ..Shades::default()
                }
            }
        }
    }

    /// Whether the server before this one kept nothing of what the phones show, as it was older.
    pub fn is_first(&self) -> bool {
        self.first
    }

    /// A server that kept nothing left `kind` there.
    pub fn left_by_older(&mut self, key: Key, kind: Shown) {
        if !self.shown.contains_key(&key) {
            self.stored(|s| s.insert(&key, kind));
            self.leave(key, kind);
        }
    }

    /// The flags of sessions that `knows` is false of are scripts', which only their machines know: each goes
    /// once its session is there and needs nobody, as a question does.
    pub fn flags_known(&mut self, knows: impl Fn(&str) -> bool) {
        for (key, kind) in &mut self.shown {
            if *kind == Shown::Flag && !knows(&key.1) {
                *kind = Shown::Waiting;
            }
        }
    }

    fn leave(&mut self, key: Key, kind: Shown) {
        let (_, unheard) = (self.unheard).get_or_insert_with(|| (Instant::now(), HashSet::new()));
        unheard.insert(key.1.clone());
        self.left.insert(key.clone());
        self.shown.insert(key, kind);
    }

    /// What `snap` lists was heard of. After [`EARLY`] the rest is gone.
    pub fn hear(&mut self, snap: &Snapshot, now: Instant) {
        let Some((since, unheard)) = &mut self.unheard else {
            return;
        };
        for s in snap.sessions.iter().chain(&snap.offline_sessions) {
            unheard.remove(&s.info.session_id);
        }
        if unheard.is_empty() || now.saturating_duration_since(*since) >= EARLY {
            self.unheard = None;
        }
    }

    /// Whether the machine of `session` may still have to report it, as the server just started.
    pub fn is_unheard(&self, session: &str) -> bool {
        (self.unheard.as_ref()).is_some_and(|(_, ids)| ids.contains(session))
    }

    /// Whether `key` shows what a server before this one sent.
    pub fn is_left(&self, key: &Key) -> bool {
        self.left.contains(key)
    }

    /// Whether a phone shows what a server before this one sent of a wait of `session` itself.
    pub fn is_wait_left(&self, session: &str) -> bool {
        let wait = |k: &Key| matches!(self.get(k), Some(Shown::Waiting | Shown::Flag));
        self.left.iter().any(|k| k.1 == session && wait(k))
    }

    pub fn get(&self, key: &Key) -> Option<Shown> {
        self.shown.get(key).copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Key, Shown)> {
        self.shown.iter().map(|(k, kind)| (k, *kind))
    }

    pub fn insert(&mut self, key: Key, kind: Shown) {
        self.left.remove(&key);
        if self.shown.get(&key) != Some(&kind) {
            self.stored(|s| s.insert(&key, kind));
            self.shown.insert(key, kind);
        }
    }

    pub fn remove(&mut self, key: &Key) {
        self.left.remove(key);
        if self.shown.remove(key).is_some() {
            self.stored(|s| s.remove(key));
        }
    }

    /// Forget those that `goes` is true of.
    pub fn drop_where(&mut self, goes: impl Fn(&Key, Shown) -> bool) {
        let gone: Vec<Key> = (self.iter().filter(|(k, kind)| goes(k, *kind)))
            .map(|(k, _)| k.clone())
            .collect();
        gone.iter().for_each(|k| self.remove(k));
    }

    fn stored(&self, f: impl FnOnce(&Store) -> anyhow::Result<()>) {
        if let Some(Err(e)) = self.store.as_ref().map(f) {
            tracing::warn!("what the phones show won't outlast a restart: {e:#}");
        }
    }
}

struct Store {
    conn: Connection,
}

impl Store {
    /// And whether there was none yet.
    fn open(db: &Path) -> anyhow::Result<(Store, bool)> {
        let conn = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let there: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'push_shown')",
            [],
            |r| r.get(0),
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS push_shown (
                 token TEXT NOT NULL,
                 session TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 PRIMARY KEY (token, session)
             );",
        )?;
        Ok((Store { conn }, !there))
    }

    fn load(&self) -> anyhow::Result<Vec<(Key, Shown)>> {
        let mut q = (self.conn).prepare("SELECT token, session, kind FROM push_shown")?;
        let rows = q.query_map([], |r| {
            let kind: String = r.get(2)?;
            Ok(((r.get(0)?, r.get(1)?), Shown::named(&kind)))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn insert(&self, (token, session): &Key, kind: Shown) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO push_shown (token, session, kind) VALUES (?1, ?2, ?3)",
            params![token, session, kind.name()],
        )?;
        Ok(())
    }

    fn remove(&self, (token, session): &Key) -> anyhow::Result<()> {
        self.conn.execute(
            "DELETE FROM push_shown WHERE token = ?1 AND session = ?2",
            params![token, session],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
