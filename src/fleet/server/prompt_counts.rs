//! How often each kind of permission prompt came up in a project, and what its owner answered from a
//! view, in `fleet.db`. Of a prompt only its [`Kind`] is kept, which has no value of it.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, Connection};

use crate::fleet::prompt_kind::Kind;
use crate::fleet::proto::PromptCount;

/// How long a kind that doesn't come up any more is kept.
const KEEP: Duration = Duration::from_secs(90 * 24 * 3600);
/// The most kinds kept of a project: those that came up last.
const MAX_KINDS: usize = 1000;

pub struct PromptCountStore {
    conn: Mutex<Connection>,
}

impl PromptCountStore {
    /// Open the counts in `db`, which is there already, private to its user.
    pub fn open(db: &Path) -> anyhow::Result<PromptCountStore> {
        let conn = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS prompt_counts (
                 project TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 asked INTEGER NOT NULL,
                 allowed INTEGER NOT NULL,
                 denied INTEGER NOT NULL,
                 first_at INTEGER NOT NULL,
                 last_at INTEGER NOT NULL,
                 PRIMARY KEY (project, kind)
             );",
        )?;
        Ok(PromptCountStore {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A prompt of `kind` came up in `project` at `now`, or (`allowed`) was answered then.
    pub fn count(
        &self,
        project: &str,
        kind: &Kind,
        allowed: Option<bool>,
        now: u64,
    ) -> anyhow::Result<()> {
        let kind = serde_json::to_string(kind)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let new = tx.execute(
            "INSERT OR IGNORE INTO prompt_counts VALUES (?1, ?2, 0, 0, 0, ?3, ?3)",
            params![project, kind, now as i64],
        )?;
        tx.execute(
            "UPDATE prompt_counts SET asked = asked + ?3, allowed = allowed + ?4,
                 denied = denied + ?5, last_at = ?6
             WHERE project = ?1 AND kind = ?2",
            params![
                project,
                kind,
                allowed.is_none(),
                allowed == Some(true),
                allowed == Some(false),
                now as i64
            ],
        )?;
        let cutoff = now.saturating_sub(KEEP.as_millis() as u64);
        tx.execute(
            "DELETE FROM prompt_counts WHERE last_at < ?1",
            [cutoff as i64],
        )?;
        if new > 0 {
            tx.execute(
                "DELETE FROM prompt_counts WHERE project = ?1 AND kind NOT IN (
                     SELECT kind FROM prompt_counts WHERE project = ?1
                     ORDER BY last_at DESC, kind = ?2 DESC LIMIT ?3)",
                params![project, kind, MAX_KINDS as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// All of them, by project, the most asked first.
    /// Not those that didn't come up for [`KEEP`] before `now`.
    pub fn all(&self, now: u64) -> anyhow::Result<Vec<PromptCount>> {
        let conn = self.conn();
        let cutoff = now.saturating_sub(KEEP.as_millis() as u64);
        let mut q = conn.prepare(
            "SELECT project, kind, asked, allowed, denied, first_at, last_at FROM prompt_counts
             WHERE last_at >= ?1 ORDER BY project, asked DESC, last_at DESC, kind",
        )?;
        let rows = q.query_map([cutoff as i64], |r| {
            let n = |i| r.get::<_, i64>(i).map(|n| n as u64);
            let kind: String = r.get(1)?;
            Ok((
                kind,
                PromptCount {
                    project: r.get(0)?,
                    asked: n(2)?,
                    allowed: n(3)?,
                    denied: n(4)?,
                    first_at: n(5)?,
                    last_at: n(6)?,
                    ..PromptCount::default()
                },
            ))
        })?;
        let mut all = Vec::new();
        for row in rows {
            let (kind, count) = row?;
            // One this build can't read is left out.
            if let Ok(kind) = serde_json::from_str(&kind) {
                all.push(PromptCount { kind, ..count });
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(word: &str) -> Kind {
        Kind {
            tool: "Bash".into(),
            words: vec![word.into()],
            ..Kind::default()
        }
    }

    #[test]
    fn prompts_and_answers_add_up_by_project_and_outlast_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("fleet.db");
        let store = PromptCountStore::open(&db).unwrap();
        for (project, word, allowed, now) in [
            ("a/shop", "make", None, 1),
            ("a/shop", "cargo", None, 2),
            ("a/shop", "cargo", Some(true), 3),
            ("a/shop", "cargo", None, 4),
            ("a/shop", "cargo", Some(false), 5),
            ("a/books", "cargo", None, 6),
        ] {
            store.count(project, &kind(word), allowed, now).unwrap();
        }
        drop(store);
        let all = PromptCountStore::open(&db).unwrap().all(9).unwrap();
        let of = |project: &str, word, asked, allowed, denied, first_at, last_at| PromptCount {
            project: project.into(),
            kind: kind(word),
            asked,
            allowed,
            denied,
            first_at,
            last_at,
        };
        let want = [
            of("a/books", "cargo", 1, 0, 0, 6, 6),
            of("a/shop", "cargo", 2, 1, 1, 2, 5),
            of("a/shop", "make", 1, 0, 0, 1, 1),
        ];
        assert_eq!(all, want);
    }

    #[test]
    fn old_kinds_go_and_a_project_keeps_only_so_many() {
        let dir = tempfile::tempdir().unwrap();
        let store = PromptCountStore::open(&dir.path().join("fleet.db")).unwrap();
        store.count("a/old", &kind("make"), None, 1).unwrap();
        let now = KEEP.as_millis() as u64 + 2;
        for i in 0..=MAX_KINDS as u64 {
            store
                .count("a/shop", &kind(&format!("k{i}")), None, now + i)
                .unwrap();
        }
        let all = store.all(now).unwrap();
        assert_eq!(all.len(), MAX_KINDS);
        assert!(all
            .iter()
            .all(|c| c.project == "a/shop" && c.kind != kind("k0")));
    }
}
