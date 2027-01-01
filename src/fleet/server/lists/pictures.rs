//! Copies of a question's pictures, made when it is asked. Their files lie in the worktree of a session,
//! and that may be gone long before its owner looks.

use super::*;

pub(super) const TABLES: &str = "CREATE TABLE IF NOT EXISTS list_pictures (
     list TEXT NOT NULL,
     n INTEGER NOT NULL,
     picture INTEGER NOT NULL,
     body BLOB NOT NULL,
     PRIMARY KEY (list, n, picture)
 );";

/// How long the copies stay once their question is over.
const KEEP: u64 = 7 * DAY;

impl ListStore {
    /// Keep `all` as the pictures of question `n` of list `id`, each by its place among them (from 1);
    /// nothing where there is no such question any more.
    pub fn keep_pictures(
        &self,
        id: &str,
        n: u64,
        all: &[(usize, Vec<u8>)],
    ) -> Result<(), ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (at, body) in all {
            tx.execute(
                "INSERT OR REPLACE INTO list_pictures (list, n, picture, body)
                 SELECT list, n, ?3, ?4 FROM list_items WHERE list = ?1 AND kind = 'question' AND n = ?2",
                params![id, n as i64, *at as i64, body],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The copy of picture `at` of question `n`, if one was kept.
    pub fn picture(&self, id: &str, n: u64, at: usize) -> Result<Option<Vec<u8>>, ListError> {
        let found = self.conn().query_row(
            "SELECT body FROM list_pictures WHERE list = ?1 AND n = ?2 AND picture = ?3",
            params![id, n as i64, at as i64],
            |r| r.get(0),
        );
        Ok(found.optional()?)
    }
}

/// Drop the copies for question `n`.
pub(super) fn drop_of(tx: &Transaction<'_>, id: &str, n: u64) -> Result<(), ListError> {
    tx.execute(
        "DELETE FROM list_pictures WHERE list = ?1 AND n = ?2",
        params![id, n as i64],
    )?;
    Ok(())
}

/// Drop the copies for the questions of `list` that have been over for [`KEEP`].
pub(super) fn sweep(
    tx: &Transaction<'_>,
    id: &str,
    list: &Whole,
    now: u64,
) -> Result<(), ListError> {
    let ended = |q: &Question| q.settled_at.or(q.answer.as_ref().and(q.taken_at));
    let over = |q: &Question| ended(q).is_some_and(|at| now.saturating_sub(at) >= KEEP);
    for n in list
        .questions
        .iter()
        .filter(|(_, q)| over(q))
        .map(|(n, _)| n)
    {
        drop_of(tx, id, *n)?;
    }
    Ok(())
}
