//! Question dialogs that an assistant closed as no longer needed ([`super::super::routes`]'
//! `close_dialog`), for its owner to see; and the dialogs that the owner began to answer, which stay
//! theirs. The begun ones are kept by id, never with what was picked or typed.

use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

use super::{load, ListError, ListStore, DAY};
use crate::fleet::claude::unwritten;
use crate::fleet::list::closing::Closing;
use crate::fleet::list::Running;

pub(super) const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS list_closings (
        list TEXT NOT NULL,
        session TEXT NOT NULL,
        dialog TEXT NOT NULL,
        name TEXT NOT NULL,
        asked TEXT NOT NULL,
        why TEXT NOT NULL,
        at INTEGER NOT NULL,
        sure INTEGER NOT NULL,
        PRIMARY KEY (list, session, dialog)
    );
    CREATE TABLE IF NOT EXISTS dialogs_begun (
        session TEXT NOT NULL,
        dialog TEXT NOT NULL,
        at INTEGER NOT NULL,
        PRIMARY KEY (session, dialog)
    );";

/// How long one that was closed is shown.
const KEEP: u64 = 30 * DAY;
/// How long a dialog stays the owner's that they began to answer: it may stand open for long.
const KEEP_BEGUN: u64 = 365 * DAY;

pub(super) fn sweep(tx: &Transaction<'_>, now: u64) -> Result<(), ListError> {
    let old = |keep: u64| now.saturating_sub(keep) as i64;
    tx.execute("DELETE FROM list_closings WHERE at < ?1", [old(KEEP)])?;
    let sql = "DELETE FROM dialogs_begun WHERE at < ?1";
    tx.execute(sql, [old(KEEP_BEGUN)])?;
    Ok(())
}

/// How much earlier than a dialog its owner's first pick may seem to be: the clocks are of two machines.
const CLOCKS: u64 = 60 * 1000;

/// Whether the owner began to answer `dialog` of `session`, which `opened` then. One that isn't written
/// goes by another id than it has later: where one of the two is such an id, the time tells.
fn is_begun(
    tx: &Transaction<'_>,
    (session, dialog): (&str, &str),
    opened: Option<u64>,
) -> Result<bool, ListError> {
    let mut q = tx.prepare("SELECT dialog, at FROM dialogs_begun WHERE session = ?1")?;
    let all = q.query_map([session], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
    })?;
    for row in all {
        let (begun, at) = row?;
        let other = unwritten::is_stand_in(&begun) || unwritten::is_stand_in(dialog);
        let since = opened.is_none_or(|o| at.saturating_add(CLOCKS) >= o);
        if begun == dialog || (other && since) {
            return Ok(true);
        }
    }
    Ok(false)
}

impl ListStore {
    /// The owner began to answer `dialog` of `session`: no assistant closes it any more.
    pub fn begun(&self, session: &str, dialog: &str, now: u64) -> Result<(), ListError> {
        let sql = "INSERT OR IGNORE INTO dialogs_begun (session, dialog, at) VALUES (?1, ?2, ?3)";
        (self.conn()).execute(sql, params![session, dialog, now as i64])?;
        Ok(())
    }

    /// Note that list `id`'s assistant closes a dialog, which `opened` then, before it does. Refused, with
    /// nothing noted, unless the list is on, `is_it` its assistant, and the owner began no answer. Of one
    /// that it tried to close before, or is closing right now, that try is answered, and `true`: with the
    /// same words the session's machine can tell.
    pub fn closing(
        &self,
        id: &str,
        is_it: impl Fn(&str) -> bool,
        c: Closing,
        opened: Option<u64>,
    ) -> Result<(Closing, bool), ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (head, list) = load(&tx, id)?;
        self.allowed(&head.profile)?;
        let bad = |why: &str| Err(ListError::Bad(why.into()));
        match list.about.running {
            Running::On => {}
            Running::Off => return bad("your user turned this assistant off"),
            Running::Paused => return bad("your user paused this assistant"),
            Running::SettingUp => return bad("your user has not turned this assistant on yet"),
        }
        if !list.about.assistant.as_deref().is_some_and(is_it) {
            return bad("another session is this project's assistant now");
        }
        if is_begun(&tx, (&c.session, &c.dialog), opened)? {
            return bad("your user began to answer that question, so it is theirs");
        }
        let sql = format!("{READ} WHERE list = ?1 AND session = ?2 AND dialog = ?3");
        let before = tx.query_row(&sql, params![id, c.session, c.dialog], read);
        if let Some(before) = before.optional()? {
            return Ok((before, true));
        }
        tx.execute(
            "INSERT INTO list_closings (list, session, dialog, name, asked, why, at, sure)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id,
                c.session,
                c.dialog,
                c.name,
                c.asked,
                c.why,
                c.at as i64,
                c.sure
            ],
        )?;
        renew(&tx, id)?;
        tx.commit()?;
        Ok((c, false))
    }

    /// What came of `c` of list `id`: it is closed, or (`Some(false)`) nothing was done for sure, or nobody
    /// knows: then it is on the list too, also where another call for it took it off. One that is
    /// closed is on the list whatever another call for it noted meanwhile, and stays there.
    pub fn closed(&self, id: &str, c: &Closing, is: Option<bool>) -> Result<(), ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if is != Some(false) {
            // Not for a list that is gone by now.
            load(&tx, id)?;
            let sure = is.is_some();
            let or = if sure { "REPLACE" } else { "IGNORE" };
            tx.execute(
                &format!(
                    "INSERT OR {or} INTO list_closings (list, session, dialog, name, asked, why, at, sure)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
                ),
                params![id, c.session, c.dialog, c.name, c.asked, c.why, c.at as i64, sure],
            )?;
        } else {
            tx.execute(
                "DELETE FROM list_closings
                 WHERE list = ?1 AND session = ?2 AND dialog = ?3 AND at = ?4 AND sure = 0",
                params![id, c.session, c.dialog, c.at as i64],
            )?;
        }
        renew(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    /// `dialog` of `session` has its owner's answer, so a try to close it that nobody confirmed did not.
    pub fn not_closed(&self, session: &str, dialog: &str) -> Result<(), ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let its = "FROM list_closings WHERE session = ?1 AND dialog = ?2 AND sure = 0";
        let of = params![session, dialog];
        tx.execute(
            &format!("UPDATE lists SET rev = rev + 1 WHERE id IN (SELECT list {its})"),
            of,
        )?;
        tx.execute(&format!("DELETE {its}"), of)?;
        tx.commit()?;
        Ok(())
    }

    /// The dialogs that list `id`'s assistant closed, the oldest first.
    pub fn closings(&self, id: &str) -> Result<Vec<Closing>, ListError> {
        let conn = self.conn();
        let mut q = conn.prepare(&format!("{READ} WHERE list = ?1 ORDER BY at"))?;
        let all = q.query_map([id], read)?;
        Ok(all.collect::<Result<_, _>>()?)
    }
}

const READ: &str = "SELECT session, name, dialog, asked, why, at, sure FROM list_closings";

fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Closing> {
    Ok(Closing {
        session: r.get(0)?,
        name: r.get(1)?,
        dialog: r.get(2)?,
        asked: r.get(3)?,
        why: r.get(4)?,
        at: r.get::<_, i64>(5)? as u64,
        sure: r.get(6)?,
    })
}

/// A view reads a list again once its number is another.
fn renew(tx: &Transaction<'_>, id: &str) -> Result<(), ListError> {
    tx.execute("UPDATE lists SET rev = rev + 1 WHERE id = ?1", [id])?;
    Ok(())
}
