//! The news that waits to reach the owner's devices ([`super::gate::Held`]), in `fleet.db`: it
//! outlasts a restart of the server. The messages are never logged.

use std::collections::HashMap;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Context;
use rusqlite::{params, Connection};

use super::gate::{Message, News, Queue, BEHIND_WAIT, NEWS_KEEP};

/// How long what was kept waits after a start: by then the views have said whether the owner is at
/// one ([`super::presence`] forgets them).
const SETTLE: Duration = Duration::from_secs(60);

pub struct NewsStore {
    conn: Connection,
}

impl NewsStore {
    pub fn open(db: &Path) -> anyhow::Result<NewsStore> {
        if let Some(parent) = db.parent() {
            crate::fsutil::create_private_dir(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(db)
            .with_context(|| format!("create {}", db.display()))?;
        let conn = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS push_news (
                 session_id TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 name TEXT NOT NULL,
                 profile_label TEXT,
                 message TEXT NOT NULL,
                 done TEXT NOT NULL,
                 PRIMARY KEY (session_id, at)
             );",
        )?;
        let cutoff = News::now().saturating_sub(NEWS_KEEP.as_micros() as u64);
        conn.execute("DELETE FROM push_news WHERE at < ?1", [cutoff as i64])?;
        Ok(NewsStore { conn })
    }

    /// Forget all of it: pushes of news are off.
    pub fn clear(&self) -> anyhow::Result<()> {
        self.conn.execute("DELETE FROM push_news", [])?;
        Ok(())
    }

    /// What was waiting when the server stopped, by session. A question told of before then is not
    /// told again, so the news keeps behind any.
    pub fn load(&self) -> anyhow::Result<HashMap<String, Queue>> {
        let mut q = self.conn.prepare(
            "SELECT session_id, at, name, profile_label, message, done FROM push_news ORDER BY at",
        )?;
        let mut rows = q.query([])?;
        let mut out: HashMap<String, Queue> = HashMap::new();
        let now = Instant::now();
        while let Some(r) = rows.next()? {
            let queue = out.entry(r.get(0)?).or_insert_with(|| Queue {
                name: String::new(),
                profile_label: None,
                messages: Vec::new(),
                not_before: Some(now + SETTLE),
                behind_wait: Some(now + BEHIND_WAIT),
                behind: None,
            });
            queue.name = r.get(2)?;
            queue.profile_label = r.get(3)?;
            queue.messages.push(Message {
                at: r.get::<_, i64>(1)? as u64,
                text: r.get(4)?,
                done: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
            });
        }
        Ok(out)
    }

    /// Add the newest message of `session_id`'s `q`.
    pub fn add(&self, session_id: &str, q: &Queue) -> anyhow::Result<()> {
        let Some(m) = q.messages.last() else {
            return Ok(());
        };
        self.conn.execute(
            "INSERT OR REPLACE INTO push_news (session_id, at, name, profile_label, message, done)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session_id,
                m.at as i64,
                q.name,
                q.profile_label,
                m.text,
                serde_json::to_string(&m.done)?
            ],
        )?;
        Ok(())
    }

    /// Note which devices have `messages` of `session_id`.
    pub fn set_done<'a>(
        &self,
        session_id: &str,
        messages: impl Iterator<Item = &'a Message>,
    ) -> anyhow::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for m in messages {
            tx.execute(
                "UPDATE push_news SET done = ?3 WHERE session_id = ?1 AND at = ?2",
                params![session_id, m.at as i64, serde_json::to_string(&m.done)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Forget the messages of `session_id` told at `gone`.
    pub fn delete(&self, session_id: &str, gone: &[u64]) -> anyhow::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for at in gone {
            tx.execute(
                "DELETE FROM push_news WHERE session_id = ?1 AND at = ?2",
                params![session_id, *at as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
