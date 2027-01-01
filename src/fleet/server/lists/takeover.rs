//! Taking over a try-out assistant's files ([`crate::fleet::list::takeover`]): first what it would do,
//! then, for just that, the owner's yes. All of it or nothing.

use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

use super::{ListError, ListStore, DAY, KEEP_MESSAGES};
use crate::fleet::list::takeover::{Files, Plan, Taken, Took, With};

/// What of the files a list has taken, and which files they were (`from`). Names and digests, no text.
pub(super) const TABLES: &str = "CREATE TABLE IF NOT EXISTS list_taken (
         list TEXT NOT NULL,
         what TEXT NOT NULL,
         n INTEGER NOT NULL,
         was TEXT NOT NULL,
         PRIMARY KEY (list, what)
     );";
/// Its `n` is 1 where the take-over made the list.
const FROM: &str = "from";

/// What the owner says with the files.
pub struct Wish<'a> {
    pub profile: &'a str,
    pub project: &'a str,
    pub title: &'a str,
    pub areas: &'a std::collections::BTreeMap<String, String>,
    pub without: &'a [String],
    /// The digest of the plan that they said yes to; without one nothing is changed.
    pub shown: Option<&'a str>,
}

/// What became of it.
#[derive(Debug)]
pub struct TakenOver {
    pub plan: Plan,
    /// A yes is to these files and this plan.
    pub digest: String,
    /// It makes the list.
    pub new: bool,
    /// Whether there is anything to do.
    pub changes: bool,
    /// The list and its `rev`, once it is done.
    pub done: Option<(String, u64)>,
}

fn taken(tx: &Transaction<'_>, list: &str) -> Result<Taken, ListError> {
    let mut q = tx.prepare("SELECT what, n, was FROM list_taken WHERE list = ?1")?;
    let rows = q.query_map([list], |r| {
        let (what, n): (String, i64) = (r.get(0)?, r.get(1)?);
        let was: String = r.get(2)?;
        Ok((what, Took { n: n as u64, was }))
    })?;
    let mut items: std::collections::BTreeMap<_, _> = rows.collect::<Result<_, _>>()?;
    let from = items.remove(FROM).map(|t| t.was);
    Ok(Taken { from, items })
}

fn note(tx: &Transaction<'_>, list: &str, taken: Taken, new: bool) -> Result<(), ListError> {
    let sql = "SELECT n FROM list_taken WHERE list = ?1 AND what = ?2";
    let made: Option<i64> = tx.query_row(sql, [list, FROM], |r| r.get(0)).optional()?;
    let n = made.map_or(u64::from(new), |n| n as u64);
    tx.execute("DELETE FROM list_taken WHERE list = ?1", [list])?;
    let from = taken.from.map(|was| (FROM.to_owned(), Took { n, was }));
    for (what, t) in taken.items.into_iter().chain(from) {
        tx.execute(
            "INSERT INTO list_taken (list, what, n, was) VALUES (?1, ?2, ?3, ?4)",
            params![list, what, t.n as i64, t.was],
        )?;
    }
    Ok(())
}

impl ListStore {
    /// Whose files list `id` has taken over ([`Files::from`]), and whether that made the list.
    pub fn taken_from(&self, id: &str) -> Result<Option<(String, bool)>, ListError> {
        let sql = "SELECT was, n FROM list_taken WHERE list = ?1 AND what = ?2";
        let conn = self.conn();
        let its = conn.query_row(sql, [id, FROM], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? == 1))
        });
        Ok(its.optional()?)
    }

    /// List `id` was emptied for another: nothing of any files is on it.
    pub fn forget_taken(&self, id: &str) -> Result<(), ListError> {
        let sql = "DELETE FROM list_taken WHERE list = ?1";
        self.conn().execute(sql, [id])?;
        Ok(())
    }

    /// What taking over `files` does to the list of that profile and project, or to a new one; and do it,
    /// when `wish.shown` is just that. `who` is the view that asks.
    pub fn take_over(
        &self,
        files: &Files,
        wish: &Wish<'_>,
        who: &str,
        now: u64,
    ) -> Result<TakenOver, ListError> {
        self.allowed(wish.profile)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = "SELECT id FROM lists WHERE profile = ?1 AND project = ?2";
        let there: Option<String> = tx
            .query_row(sql, [wish.profile, wish.project], |r| r.get(0))
            .optional()?;
        let new = there.is_none();
        let id = match there {
            Some(id) => id,
            None => {
                self.make_in(&tx, wish.profile, wish.project, wish.title, now)?
                    .id
            }
        };
        let was = taken(&tx, &id)?;
        let mut taken = was.clone();
        let keep = match self.cfg.keep_days {
            0 => u64::MAX,
            days => u64::from(days) * DAY,
        };
        let with = With {
            areas: wish.areas,
            without: wish.without,
            salt: &id,
            keep: (keep, KEEP_MESSAGES),
            now,
        };
        let deed = (who, "took over a list");
        let ((plan, changes), rev) = self.change_in(&tx, &id, deed, now, |_, l| {
            let before = l.clone();
            let plan = l
                .take_over(&mut taken, files, &with)
                .map_err(ListError::Bad)?;
            Ok((plan, before != *l))
        })?;
        let changes = new || changes || taken != was;
        let all = serde_json::to_string(&(files, wish.profile, wish.project, new, &plan))?;
        let digest = crate::release::sha256_hex(all.as_bytes());
        let done = match wish.shown {
            // The transaction ends here, and nothing of it stays.
            None => None,
            Some(shown) if shown != digest => return Err(ListError::NotShown),
            Some(_) => {
                note(&tx, &id, taken, new)?;
                tx.commit()?;
                Some((id, rev))
            }
        };
        Ok(TakenOver {
            plan,
            digest,
            new,
            changes,
            done,
        })
    }
}
