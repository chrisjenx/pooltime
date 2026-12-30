//! What the removed Assistant stored of sessions: its tables in `fleet.db` and `decisions.md` in its
//! folder. Nothing reads or adds to them any more; until they go (#482) their text still ages out
//! after `[fleet.assistant] retention`. Its settings and rules files stay as they are.

use std::path::PathBuf;
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags};

use crate::util::now_ms;

/// Pruning runs this often.
const DAILY: Duration = Duration::from_secs(24 * 3600);

/// Where it is and how long it may stay.
#[derive(Clone, Debug)]
pub struct Stored {
    /// The fleet's database.
    pub db: PathBuf,
    /// The Assistant's folder.
    pub dir: PathBuf,
    pub retention: Duration,
}

/// The tables with text or traces of sessions, and what says how old a row is.
const AGED: &[(&str, &str)] = &[
    ("assistant_items", "created_at"),
    ("assistant_activity", "at"),
    ("assistant_seen", "at"),
    ("assistant_delivered", "at"),
    ("assistant_answers", "at"),
    ("assistant_project_summaries", "at"),
    ("assistant_summary_tries", "not_before"),
];

/// Drop what is past the retention, now and once a day.
pub fn spawn(stored: Stored) {
    tokio::spawn(async move {
        loop {
            let s = stored.clone();
            let retention = u64::try_from(s.retention.as_millis()).unwrap_or(u64::MAX);
            let before = now_ms().saturating_sub(retention);
            match tokio::task::spawn_blocking(move || s.prune(before)).await {
                Ok(Ok(0)) | Err(_) => {}
                Ok(Ok(n)) => tracing::info!(pruned = n, "the removed Assistant's old text dropped"),
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "the removed Assistant's old text not dropped");
                }
            }
            tokio::time::sleep(DAILY).await;
        }
    });
}

impl Stored {
    /// Drop the rows and the lines of `decisions.md` from before `before_ms`. How many rows went.
    /// Makes nothing that isn't there.
    fn prune(&self, before_ms: u64) -> anyhow::Result<usize> {
        if let Err(e) = self.prune_decisions(before_ms) {
            tracing::warn!(error = %e, "the removed Assistant's decisions.md not pruned");
        }
        let conn = Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // Deleted text is overwritten, not left in free pages.
        conn.pragma_update(None, "secure_delete", true)?;
        let mut gone = 0;
        for (table, at) in AGED {
            if !has_column(&conn, table, at)? {
                continue;
            }
            // An item judged again later is as old as that (a column of later versions).
            let at = match has_column(&conn, table, "judged_at")? {
                true => format!("COALESCE(judged_at, {at})"),
                false => (*at).to_owned(),
            };
            let sql = format!("DELETE FROM {table} WHERE {at} < ?1");
            gone += conn.execute(&sql, params![before_ms as i64])?;
        }
        Ok(gone)
    }

    fn prune_decisions(&self, before_ms: u64) -> anyhow::Result<()> {
        let path = self.dir.join("decisions.md");
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let old = |line: &str| {
            let at = line.split(' ').next().and_then(|t| t.parse::<u64>().ok());
            at.is_some_and(|at| at < before_ms)
        };
        let kept: String = text.split_inclusive('\n').filter(|l| !old(l)).collect();
        if kept != text {
            crate::fsutil::atomic_write(&path, kept.as_bytes(), 0o600)?;
        }
        Ok(())
    }
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        [table, column],
        |r| r.get(0),
    )
}

/// The tables as the Assistant's last version made them, in `db`.
#[cfg(test)]
pub(super) fn tables(db: &std::path::Path) -> Connection {
    let conn = Connection::open(db).unwrap();
    conn.execute_batch(
        "CREATE TABLE assistant_items (id INTEGER PRIMARY KEY, session_id TEXT, question TEXT,
             created_at INTEGER NOT NULL, judged_at INTEGER);
         CREATE TABLE assistant_activity (id INTEGER PRIMARY KEY, at INTEGER NOT NULL, text TEXT);
         CREATE TABLE assistant_settings (key TEXT, set_at INTEGER NOT NULL);
         CREATE TABLE assistant_seen (fingerprint TEXT PRIMARY KEY, at INTEGER NOT NULL);
         CREATE TABLE assistant_delivered (session_id TEXT, at INTEGER NOT NULL, line TEXT);
         CREATE TABLE assistant_answers (session_id TEXT, at INTEGER NOT NULL, lines TEXT);
         CREATE TABLE assistant_project_summaries (project TEXT, overall TEXT, at INTEGER NOT NULL);
         CREATE TABLE assistant_summary_tries (project TEXT, not_before INTEGER NOT NULL);",
    )
    .unwrap();
    conn
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn stored(dir: &Path) -> Stored {
        Stored {
            db: dir.join("fleet.db"),
            dir: dir.join("assistant"),
            retention: Duration::from_secs(86400),
        }
    }

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn old_text_goes_and_new_text_settings_and_rules_stay() {
        let d = tempfile::tempdir().unwrap();
        let s = stored(d.path());
        let conn = tables(&s.db);
        for at in [10, 1000] {
            for (table, col) in AGED {
                conn.execute(&format!("INSERT INTO {table} ({col}) VALUES (?1)"), [at])
                    .unwrap();
            }
        }
        // Judged again since.
        conn.execute(
            "INSERT INTO assistant_items (created_at, judged_at) VALUES (10, 1000)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO assistant_settings (set_at) VALUES (5)", [])
            .unwrap();
        std::fs::create_dir_all(s.dir.join("rules")).unwrap();
        let rules = s.dir.join("rules/default.md");
        std::fs::write(&rules, "5 my rule\n").unwrap();
        let decisions = s.dir.join("decisions.md");
        std::fs::write(&decisions, "10 old\n1000 new\nno time\n").unwrap();

        assert_eq!(s.prune(500).unwrap(), AGED.len());
        for (table, _) in AGED {
            let left = 1 + i64::from(*table == "assistant_items");
            assert_eq!(count(&conn, table), left, "{table}");
        }
        assert_eq!(count(&conn, "assistant_settings"), 1);
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        assert_eq!(read(&decisions), "1000 new\nno time\n");
        assert_eq!(read(&rules), "5 my rule\n");
    }

    #[test]
    fn a_database_of_an_early_version_is_pruned_too() {
        let d = tempfile::tempdir().unwrap();
        let s = stored(d.path());
        let conn = Connection::open(&s.db).unwrap();
        conn.execute_batch(
            "CREATE TABLE assistant_items (created_at INTEGER NOT NULL);
             INSERT INTO assistant_items VALUES (10), (1000);",
        )
        .unwrap();
        assert_eq!(s.prune(500).unwrap(), 1);
        assert_eq!(count(&conn, "assistant_items"), 1);
    }

    #[test]
    fn where_it_never_ran_nothing_is_made() {
        let d = tempfile::tempdir().unwrap();
        let s = stored(d.path());
        assert!(s.prune(500).is_err(), "no database");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
        let conn = Connection::open(&s.db).unwrap();
        conn.execute_batch("CREATE TABLE other (x)").unwrap();
        assert_eq!(s.prune(500).unwrap(), 0);
        assert_eq!(count(&conn, "sqlite_master"), 1);
        assert!(!s.dir.exists());
    }
}
