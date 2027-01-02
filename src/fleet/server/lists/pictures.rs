//! Copies of a question's pictures, made when it is asked. Their files lie in the worktree of a session,
//! and that may be gone long before its owner looks. They go with their question.

use super::*;

pub(super) const TABLES: &str = "CREATE TABLE IF NOT EXISTS list_pictures (
     list TEXT NOT NULL,
     n INTEGER NOT NULL,
     picture INTEGER NOT NULL,
     size INTEGER NOT NULL,
     body BLOB NOT NULL,
     PRIMARY KEY (list, n, picture)
 );";

/// The most that the copies of all lists take.
pub const IN_ALL: u64 = 500 << 20;

impl ListStore {
    /// Keep `all` as the pictures of question `n` of list `id`, each by its place among them (from 1), with
    /// at most `most` bytes of all questions' pictures: for room those go whose question has been over the
    /// longest. `false`: there is none, as the questions that wait have it all.
    pub fn keep_pictures(
        &self,
        id: &str,
        n: u64,
        all: &[(usize, Vec<u8>)],
        most: u64,
    ) -> Result<bool, ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        drop_left(&tx)?;
        let new: u64 = all.iter().map(|(_, b)| b.len() as u64).sum();
        let had: i64 = tx.query_row(
            "SELECT COALESCE(SUM(size), 0) FROM list_pictures",
            [],
            |r| r.get(0),
        )?;
        let mut over = (had as u64 + new).saturating_sub(most);
        if over > 0 {
            let old: Vec<(String, i64, i64)> = tx
                .prepare(
                    "SELECT p.list, p.n, SUM(p.size), COALESCE(json_extract(i.body, '$.settled_at'),
                            json_extract(i.body, '$.taken_at')) AS ended
                     FROM list_pictures p JOIN list_items i
                          ON i.list = p.list AND i.n = p.n AND i.kind = 'question'
                     GROUP BY p.list, p.n HAVING ended IS NOT NULL ORDER BY ended",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?;
            for (list, n, size) in old {
                if over == 0 {
                    break;
                }
                drop_of(&tx, &list, n as u64)?;
                over = over.saturating_sub(size as u64);
            }
        }
        if over > 0 {
            // Nothing was made room for then.
            return Ok(false);
        }
        for (at, body) in all {
            // Nothing where the question is gone by now.
            tx.execute(
                "INSERT OR REPLACE INTO list_pictures (list, n, picture, size, body)
                 SELECT list, n, ?3, ?4, ?5 FROM list_items
                 WHERE list = ?1 AND kind = 'question' AND n = ?2",
                params![id, n as i64, *at as i64, body.len() as i64, body],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// The copy of picture `at` of question `n`, if one was kept.
    pub fn picture(&self, id: &str, n: u64, at: usize) -> Result<Option<Vec<u8>>, ListError> {
        let conn = self.conn();
        let found = conn.query_row(
            "SELECT body FROM list_pictures WHERE list = ?1 AND n = ?2 AND picture = ?3",
            params![id, n as i64, at as i64],
            |r| r.get(0),
        );
        Ok(found.optional()?)
    }
}

/// Drop the copies whose question is gone: an older server, run again for a while, drops questions and knows
/// nothing of their copies.
pub(super) fn drop_left(tx: &Transaction<'_>) -> Result<(), ListError> {
    tx.execute(
        "DELETE FROM list_pictures AS p WHERE NOT EXISTS (SELECT 1 FROM list_items i
             WHERE i.list = p.list AND i.n = p.n AND i.kind = 'question')",
        [],
    )?;
    Ok(())
}

/// Drop the copies for question `n`.
pub(super) fn drop_of(tx: &Transaction<'_>, id: &str, n: u64) -> Result<(), ListError> {
    tx.execute(
        "DELETE FROM list_pictures WHERE list = ?1 AND n = ?2",
        params![id, n as i64],
    )?;
    Ok(())
}
