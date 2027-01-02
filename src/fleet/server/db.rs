//! How the server's stores open their database file.

use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use rusqlite::Connection;

/// Open the database `db` in a folder that only its owner can enter (0700, made where there is none). A new
/// file is made 0600 before SQLite sees it; one that exists keeps its rights. A lock somebody else holds is
/// waited for, 5 s at most.
pub(super) fn open_private(db: &Path) -> anyhow::Result<Connection> {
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
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn only_its_owner_can_read_it_and_what_is_there_stays() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet").join("fleet.db");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let conn = open_private(&db).unwrap();
        conn.execute_batch("CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (7);")
            .unwrap();
        assert_eq!((mode(db.parent().unwrap()), mode(&db)), (0o700, 0o600));
        drop(conn);
        let n: i64 = open_private(&db)
            .unwrap()
            .query_row("SELECT n FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 7);
    }
}
