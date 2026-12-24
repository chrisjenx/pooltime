//! The fleet's one order of pinned sessions. Claude Code keeps a pin list per machine, which
//! can't say how pins on different machines go together; this list can, and every view gets it as
//! [`SessionInfo::pin_order`](crate::fleet::proto::SessionInfo::pin_order). It is keyed by
//! session id, which a move keeps. A session no view has placed yet goes after those that are,
//! in its machine's order.

use std::collections::HashMap;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, Connection};

use crate::fleet::proto::FleetSession;

/// The most places kept: beyond it, those of sessions not pinned now are forgotten.
const KEPT_MAX: usize = 500;

/// The order in `fleet.db`.
pub struct PinOrderStore {
    conn: Mutex<Connection>,
}

impl PinOrderStore {
    pub fn open(db: &Path) -> anyhow::Result<PinOrderStore> {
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
            "CREATE TABLE IF NOT EXISTS pin_order (
                 place INTEGER PRIMARY KEY,
                 session_id TEXT NOT NULL
             );",
        )?;
        Ok(PinOrderStore {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn load(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut q = conn.prepare("SELECT session_id FROM pin_order ORDER BY place")?;
        let rows = q.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn save(&self, order: &[String]) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM pin_order", [])?;
        for (i, id) in order.iter().enumerate() {
            tx.execute(
                "INSERT INTO pin_order (place, session_id) VALUES (?1, ?2)",
                params![i as i64, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// The pinned ones of `rows`, as their machines reported them, in the fleet's order. Ties go as
/// a view lists them.
fn pinned<'a>(order: &[String], rows: &'a [FleetSession]) -> Vec<&'a FleetSession> {
    let place: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let mut out: Vec<&FleetSession> = rows.iter().filter(|s| s.info.pinned).collect();
    out.sort_by_cached_key(|s| {
        let i = &s.info;
        (
            place
                .get(i.session_id.as_str())
                .copied()
                .unwrap_or(usize::MAX),
            i.pin_order.unwrap_or(u32::MAX),
            std::cmp::Reverse(i.created_at.or(i.started_at)),
            i.name.clone(),
            s.machine.clone(),
            i.session_id.clone(),
        )
    });
    out
}

/// Give each pinned one of `rows` its place in the fleet's order.
pub fn rank(order: &[String], rows: &mut [FleetSession]) {
    let places: HashMap<String, u32> = pinned(order, rows)
        .into_iter()
        .zip(0..)
        .map(|(s, i)| (s.info.session_id.clone(), i))
        .collect();
    for s in rows.iter_mut().filter(|s| s.info.pinned) {
        s.info.pin_order = places.get(&s.info.session_id).copied();
    }
}

/// A pin's move to another place.
#[derive(Debug, PartialEq)]
pub struct Moved {
    /// The fleet's order after it.
    pub order: Vec<String>,
    /// The place in its own machine's pin list that agrees with it, when it passed a session of
    /// the same machine and profile.
    pub on_machine: Option<u32>,
}

/// Move the pinned session `id` to place `to`; `rows` are the sessions listed now, with the
/// places their machines reported. `None` when it is not pinned.
pub fn move_to(order: &[String], rows: &[FleetSession], id: &str, to: usize) -> Option<Moved> {
    let mut now = pinned(order, rows);
    let from = now.iter().position(|s| s.info.session_id == id)?;
    let to = to.min(now.len() - 1);
    let me = now[from];
    let mate = |s: &&&FleetSession| s.machine == me.machine && s.info.profile == me.info.profile;
    // The furthest one of its own list that it passes: it takes that one's place there.
    let on_machine = if to > from {
        now[from + 1..=to].iter().rfind(mate)
    } else {
        now[to..from].iter().find(mate)
    }
    .and_then(|s| s.info.pin_order);
    now.remove(from);
    now.insert(to, me);
    let mut new: Vec<String> = now.iter().map(|s| s.info.session_id.clone()).collect();
    // Those not listed now (their machine is offline) keep their place after the one before them.
    for (i, gone) in order.iter().enumerate() {
        if new.contains(gone) {
            continue;
        }
        if new.len() >= KEPT_MAX {
            break;
        }
        let before = i.checked_sub(1).map(|b| &order[b]);
        let at = before.and_then(|b| new.iter().position(|n| n == b));
        new.insert(at.map_or(0, |a| a + 1), gone.clone());
    }
    Some(Moved {
        order: new,
        on_machine,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::SessionInfo;

    fn row(machine: &str, id: &str, pin_order: Option<u32>) -> FleetSession {
        FleetSession {
            machine: machine.into(),
            info: SessionInfo {
                session_id: id.into(),
                pinned: pin_order.is_some(),
                pin_order,
                ..Default::default()
            },
            placement: None,
            offline_since: None,
        }
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// The pinned ids as a view lists them: by the place each is given.
    fn listed(order: &[String], rows: &[FleetSession]) -> Vec<String> {
        let mut rows = rows.to_vec();
        rank(order, &mut rows);
        rows.retain(|s| s.info.pinned);
        rows.sort_by_key(|s| s.info.pin_order);
        rows.into_iter().map(|s| s.info.session_id).collect()
    }

    #[test]
    fn every_pin_gets_its_own_place_and_new_ones_go_last() {
        let rows = [
            row("a", "a1", Some(0)),
            row("a", "a2", Some(1)),
            row("a", "x", None),
            row("b", "b1", Some(0)),
            row("b", "b2", Some(4)),
        ];
        assert_eq!(listed(&[], &rows), ["a1", "b1", "a2", "b2"]);
        assert_eq!(listed(&ids(&["b2", "a2"]), &rows), ["b2", "a2", "a1", "b1"]);
        let mut ranked = rows.to_vec();
        rank(&[], &mut ranked);
        assert_eq!(ranked[2].info.pin_order, None);
    }

    #[test]
    fn a_pin_moves_past_another_machines() {
        let rows = [
            row("a", "a1", Some(0)),
            row("b", "b1", Some(0)),
            row("a", "a2", Some(3)),
        ];
        let start = ids(&["a1", "b1", "a2"]);
        let m = move_to(&start, &rows, "a1", 1).unwrap();
        assert_eq!(m.order, ["b1", "a1", "a2"]);
        assert_eq!(m.on_machine, None, "its own machine's order is the same");
        // Past its own machine's too: that machine is told, in its own numbers.
        let m = move_to(&start, &rows, "a1", 9).unwrap();
        assert_eq!(m.order, ["b1", "a2", "a1"]);
        assert_eq!(m.on_machine, Some(3));
        let m = move_to(&start, &rows, "a2", 0).unwrap();
        assert_eq!(m.order, ["a2", "a1", "b1"]);
        assert_eq!(m.on_machine, Some(0));
        assert_eq!(move_to(&start, &rows, "gone", 0), None);
    }

    #[test]
    fn an_offline_machines_pins_keep_their_place() {
        let rows = [row("a", "a1", Some(0)), row("a", "a2", Some(1))];
        let order = ids(&["o0", "a1", "o1", "o2", "a2"]);
        let m = move_to(&order, &rows, "a2", 0).unwrap();
        assert_eq!(m.order, ["o0", "a2", "a1", "o1", "o2"]);
    }

    #[test]
    fn the_order_outlasts_the_store() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let s = PinOrderStore::open(&db).unwrap();
        assert!(s.load().unwrap().is_empty());
        s.save(&ids(&["b", "a"])).unwrap();
        s.save(&ids(&["c", "b"])).unwrap();
        drop(s);
        assert_eq!(
            PinOrderStore::open(&db).unwrap().load().unwrap(),
            ["c", "b"]
        );
    }
}
