//! The moves of sessions this agent is part of, either side ([`AgentMove`]), kept on disk so
//! a restarted agent reports them again (the server re-sends its commands and expects every
//! move an agent holds in its report) and carries on.
//!
//! While a source's move of a session is unfinished the session is marked as moving
//! ([`crate::fleet::claude::lock::set_moving`]): stops, removals and rewinds are refused, replies
//! still go through. While any move here is unfinished, updates of the agent wait
//! ([`super::update::Shared::hold_move`]).

pub mod conversation;
pub mod crons;
pub mod git;
pub mod ignored;
pub mod pack;
pub mod record;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};

pub use record::AgentMove;

use super::update::{MoveGuard, Shared};
use crate::fleet::claude::lock;
use crate::fleet::proto::{MoveProgress, MoveSide};

/// How long a finished move is kept (and reported) before it is forgotten.
pub const KEEP_FINISHED: Duration = Duration::from_secs(7 * 24 * 3600);

/// `p` is relative and has only plain components (no `..`, no root, not empty).
pub(crate) fn clean_rel(p: &Path) -> bool {
    !p.as_os_str().is_empty()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Create `dir` and its missing parents 0700, leaving existing folders as they are (unlike
/// [`crate::fleet::tls::create_private_dir`], which also tightens them: wrong for folders of
/// Claude Code's config dir).
pub(crate) fn create_dirs(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

/// The records' folder in the agent's folder.
const DIR: &str = "moves";

struct Held {
    rec: AgentMove,
    /// Holds updates while the move is unfinished.
    _hold: Option<MoveGuard>,
}

pub struct Moves {
    dir: PathBuf,
    updates: Arc<Shared>,
    held: Mutex<BTreeMap<String, Held>>,
}

impl Moves {
    /// The records in `state_dir` (the agent's folder): the finished ones older than
    /// [`KEEP_FINISHED`] are forgotten, the unfinished ones mark their session and hold updates
    /// again.
    pub fn load(state_dir: &Path, updates: Arc<Shared>) -> Moves {
        let moves = Moves {
            dir: state_dir.join(DIR),
            updates,
            held: Mutex::new(BTreeMap::new()),
        };
        {
            let mut held = moves.lock();
            for rec in record::load_all(&moves.dir) {
                moves.apply(&mut held, rec);
            }
        }
        moves.prune(KEEP_FINISHED, SystemTime::now());
        moves
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Held>> {
        self.held.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Keep `m` (replacing the move's earlier record): in memory at once, then on disk (and
    /// forget the finished moves past [`KEEP_FINISHED`]); the error says when the disk write failed (or the id is not one a move has).
    pub fn put(&self, m: &AgentMove) -> Result<()> {
        if !record::valid_id(&m.id) {
            anyhow::bail!("not a move id");
        }
        {
            let mut held = self.lock();
            self.apply(&mut held, m.clone());
        }
        let saved = record::save(&self.dir, m);
        self.prune(KEEP_FINISHED, SystemTime::now());
        saved
    }

    /// Hold `rec`, and mark its session and hold updates as its step says.
    fn apply(&self, held: &mut BTreeMap<String, Held>, rec: AgentMove) {
        let hold = (!rec.finished()).then(|| self.updates.hold_move());
        let sid = rec.session_id.clone();
        held.insert(rec.id.clone(), Held { rec, _hold: hold });
        match marked_peer(held, &sid) {
            Some(peer) => lock::set_moving(&sid, &peer),
            None => lock::clear_moving(&sid),
        }
    }

    pub fn get(&self, id: &str) -> Option<AgentMove> {
        self.lock().get(id).map(|h| h.rec.clone())
    }

    /// The machine `session_id` is being moved to from here, while it is.
    pub fn moving(&self, session_id: &str) -> Option<String> {
        marked_peer(&self.lock(), session_id)
    }

    /// Every move held, for the report (by move id, so an unchanged set reads the same).
    pub fn progress(&self) -> Vec<MoveProgress> {
        self.lock().values().map(|h| h.rec.progress()).collect()
    }

    /// Forget the finished moves last changed more than `keep` before `now`.
    pub fn prune(&self, keep: Duration, now: SystemTime) {
        let mut held = self.lock();
        let old: Vec<String> = held
            .values()
            .filter(|h| {
                h.rec.finished() && now.duration_since(h.rec.updated_at).unwrap_or_default() > keep
            })
            .map(|h| h.rec.id.clone())
            .collect();
        for id in old {
            held.remove(&id);
            record::remove(&self.dir, &id);
        }
    }
}

/// Where an unfinished source move of `session_id` takes it.
fn marked_peer(held: &BTreeMap<String, Held>, session_id: &str) -> Option<String> {
    held.values()
        .map(|h| &h.rec)
        .find(|r| r.side == MoveSide::Source && r.session_id == session_id && !r.finished())
        .map(|r| r.peer.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::MoveStep;

    fn source(id: &str, sid: &str, step: MoveStep) -> AgentMove {
        let mut m = AgentMove::new(id, sid, MoveSide::Source, "mini-1");
        m.step = step;
        m
    }

    #[test]
    fn records_survive_reload_and_rebuild_marker() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "moves-test-reload";
        let updates = Arc::new(Shared::default());
        let moves = Moves::load(dir.path(), updates.clone());
        moves
            .put(&source("m-reload", sid, MoveStep::WindingDown))
            .unwrap();
        assert_eq!(moves.moving(sid).as_deref(), Some("mini-1"));
        assert_eq!(lock::moving_to(sid).as_deref(), Some("mini-1"));
        assert!(updates.busy(true).is_some());
        drop(moves);
        assert!(updates.busy(true).is_none());

        // A restart: the process-wide marker is gone, the record brings it back.
        lock::clear_moving(sid);
        let updates = Arc::new(Shared::default());
        let moves = Moves::load(dir.path(), updates.clone());
        assert_eq!(lock::moving_to(sid).as_deref(), Some("mini-1"));
        assert_eq!(moves.moving(sid).as_deref(), Some("mini-1"));
        assert_eq!(
            moves.get("m-reload").map(|m| m.step),
            Some(MoveStep::WindingDown)
        );
        assert!(updates.busy(true).is_some());
        let p = moves.progress();
        assert_eq!(p.len(), 1);
        assert_eq!(
            (p[0].move_id.as_str(), p[0].side),
            ("m-reload", MoveSide::Source)
        );

        // Finishing unmarks the session and lets updates go, but the record stays reported.
        moves.put(&source("m-reload", sid, MoveStep::Done)).unwrap();
        assert_eq!(lock::moving_to(sid), None);
        assert_eq!(moves.moving(sid), None);
        assert!(updates.busy(true).is_none());
        assert_eq!(moves.progress()[0].step, MoveStep::Done);
    }

    #[test]
    fn a_target_move_holds_updates_without_marking() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "moves-test-target";
        let updates = Arc::new(Shared::default());
        let moves = Moves::load(dir.path(), updates.clone());
        let mut m = AgentMove::new("m-target", sid, MoveSide::Target, "laptop");
        m.step = MoveStep::Cloning;
        moves.put(&m).unwrap();
        assert_eq!(moves.moving(sid), None);
        assert_eq!(lock::moving_to(sid), None);
        assert!(updates.busy(true).is_some());
        // A bad id is refused, and not held.
        assert!(moves
            .put(&source("../m", "moves-test-bad", MoveStep::Packing))
            .is_err());
        assert_eq!(moves.progress().len(), 1);
        assert_eq!(lock::moving_to("moves-test-bad"), None);
    }

    #[test]
    fn finished_records_pruned_after_seven_days() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let old = now - KEEP_FINISHED - Duration::from_secs(60);
        let moves = Moves::load(dir.path(), Arc::new(Shared::default()));
        let mut done = source("m-done-old", "moves-test-prune-1", MoveStep::Done);
        done.updated_at = old;
        let mut fresh = source("m-done-new", "moves-test-prune-2", MoveStep::Failed);
        fresh.updated_at = now - Duration::from_secs(60);
        // Unfinished: kept however old (its driver carries it on or fails it).
        let mut stuck = source("m-stuck", "moves-test-prune-3", MoveStep::Packing);
        stuck.updated_at = old;
        for m in [&done, &fresh, &stuck] {
            moves.put(m).unwrap();
        }
        moves.prune(KEEP_FINISHED, now);
        let ids: Vec<String> = moves.progress().into_iter().map(|p| p.move_id).collect();
        assert_eq!(ids, ["m-done-new", "m-stuck"]);
        assert!(!dir.path().join("moves/m-done-old.json").exists());

        // Loading prunes too (a record left by an agent stopped for a week).
        let mut older = source("m-done-older", "moves-test-prune-4", MoveStep::Aborted);
        older.updated_at = old;
        drop(moves);
        record::save(&dir.path().join(DIR), &older).unwrap();
        let again = Moves::load(dir.path(), Arc::new(Shared::default()));
        assert_eq!(again.get("m-done-older"), None);
        assert!(!dir.path().join("moves/m-done-older.json").exists());
        assert!(again.get("m-stuck").is_some());
        lock::clear_moving("moves-test-prune-3");
    }
}
