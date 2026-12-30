//! The removed Assistant's tables in `fleet.db`, which older versions made: they go when the server
//! starts (#482). Its folder beside the database is never touched: the rules files and
//! `decisions.md` in it are the owner's words.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

/// Every table it ever had. By name, so that nothing else can go.
const TABLES: &[&str] = &[
    "assistant_items",
    "assistant_activity",
    "assistant_settings",
    "assistant_driving",
    "assistant_seen",
    "assistant_delivered",
    "assistant_answers",
    "assistant_kv",
    "assistant_project_summaries",
    "assistant_summary_tries",
];

/// Drop the tables from the fleet's database `db`. One that can't go now goes at the next start.
pub fn clear(db: &Path) {
    match drop_tables(db) {
        Ok(0) => {}
        Ok(n) => tracing::info!(tables = n, "the removed Assistant's tables dropped"),
        Err(e) => tracing::warn!(error = %e, "the removed Assistant's tables not dropped"),
    }
}

/// How many went. Makes nothing that isn't there.
fn drop_tables(db: &Path) -> rusqlite::Result<usize> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    // Deleted text is overwritten, not left in free pages.
    conn.pragma_update(None, "secure_delete", true)?;
    let mut gone = 0;
    for table in TABLES {
        let there: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [table],
            |r| r.get(0),
        )?;
        if there {
            conn.execute_batch(&format!("DROP TABLE IF EXISTS {table}"))?;
            gone += 1;
        }
    }
    Ok(gone)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A database that 1.82.0 made, in `db`, with a row in each table.
    pub(in crate::fleet::server) fn of_1_82_0(db: &Path) -> Connection {
        let conn = Connection::open(db).unwrap();
        conn.execute_batch(include_str!("../../../tests/fixtures/fleet-1.82.0.sql"))
            .unwrap();
        conn
    }

    pub(in crate::fleet::server) fn tables(conn: &Connection) -> Vec<String> {
        let mut all = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap();
        let all = all.query_map([], |r| r.get(0)).unwrap();
        all.map(Result::unwrap).collect()
    }

    fn is_old(table: &str) -> bool {
        table.starts_with("assistant_")
    }

    /// What everything but the Assistant has: each table and index, and each row.
    fn the_rest(conn: &Connection) -> Vec<String> {
        let rows = |sql: &str| -> Vec<String> {
            let mut st = conn.prepare(sql).unwrap();
            let n = st.column_count();
            let mut rows = st.query([]).unwrap();
            let mut out = Vec::new();
            while let Some(r) = rows.next().unwrap() {
                let row: Vec<rusqlite::types::Value> = (0..n).map(|i| r.get_unwrap(i)).collect();
                out.push(format!("{row:?}"));
            }
            out
        };
        let mut all = rows(
            "SELECT type, name, sql FROM sqlite_master WHERE tbl_name NOT LIKE 'assistant\\_%' \
             ESCAPE '\\' ORDER BY type, name",
        );
        for t in tables(conn).iter().filter(|t| !is_old(t)) {
            if t == "sqlite_sequence" {
                continue;
            }
            let of = rows(&format!("SELECT * FROM {t}"));
            assert_eq!(of.len(), 1, "{t}");
            all.extend(of);
        }
        all
    }

    #[test]
    fn its_tables_go_with_their_text_and_everything_else_stays() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let conn = of_1_82_0(&db);
        let old: Vec<String> = tables(&conn).into_iter().filter(|t| is_old(t)).collect();
        let mut named = TABLES.to_vec();
        named.sort_unstable();
        assert_eq!(old, named, "every table of 1.82.0's is known");
        let rest = the_rest(&conn);

        assert_eq!(drop_tables(&db).unwrap(), TABLES.len());
        assert!(!tables(&conn).iter().any(|t| is_old(t)));
        assert_eq!(the_rest(&conn), rest);
        let bytes = std::fs::read(&db).unwrap();
        let has = |text: &str| bytes.windows(text.len()).any(|w| w == text.as_bytes());
        assert!(!has("assistant_items question"), "still in the file");
        assert!(has("needs_you"));

        assert_eq!(drop_tables(&db).unwrap(), 0, "once");
        assert_eq!(the_rest(&conn), rest);
    }

    /// After a start of an older version, which makes its tables again, or half of a clearing.
    #[test]
    fn what_is_there_goes_and_nothing_is_made() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        assert!(drop_tables(&db).is_err(), "no database");
        assert!(!db.exists());
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE assistant_kv (key TEXT); CREATE TABLE assistants (x);")
            .unwrap();
        assert_eq!(drop_tables(&db).unwrap(), 1);
        assert_eq!(tables(&conn), ["assistants"]);
    }
}
