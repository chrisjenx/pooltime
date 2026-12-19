//! One move of a session as this agent's side of it sees it, kept on disk as
//! `<agent folder>/moves/<move id>.json` so an agent restarted mid-move picks it up again.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::git::CodeState;
use crate::fleet::proto::{MoveProgress, MoveSide, MoveStep, PackRef, Skipped};

/// This agent's end of one move.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentMove {
    pub id: String,
    pub session_id: String,
    pub side: MoveSide,
    pub step: MoveStep,
    /// The other machine: where the session goes (source), or where it comes from (target).
    pub peer: String,
    /// Progress for people; never prompt or transcript content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<PackRef>,
    /// The session's Claude Code job on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// The session was running when the move began (the source restarts it on a failure).
    #[serde(default)]
    pub was_running: bool,
    /// The session's folder on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<PathBuf>,
    /// A ref the move made (the source's WIP commit, the target's branch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<Skipped>,
    /// The target started the session's Claude Code job (it needs stopping to abort).
    #[serde(default)]
    pub started_job: bool,
    /// The profile the session is in here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Source: move it without waiting for it to wind down.
    #[serde(default)]
    pub force: bool,
    /// Source: the session's handover after the wind-down (kept for the pack; never reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover: Option<String>,
    /// Source: the checkout as packed (its `top` is found again from `workdir`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<CodeState>,
    /// Source: the ids of the durable crons moved (removed here at cleanup).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cron_ids: Vec<String>,
    /// Source: the session was started again here after the move stopped it.
    #[serde(default)]
    pub respawned: bool,
    /// Target: the conversation files written, relative to the profile's folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub installed: Vec<PathBuf>,
    /// Target: a resume of the session was started (it may run here even without `started_job`).
    #[serde(default)]
    pub resume_attempted: bool,
    /// Target: the worktree's branch (`ref_name`) was made by the move.
    #[serde(default)]
    pub created_branch: bool,
    /// Target: the code was put in the worktree (`workdir`) whole; until then a worktree there
    /// is a half-made one (an agent restarted during it) and is made again.
    #[serde(default)]
    pub applied: bool,
    /// Target: the repo's local branches before the worktree was made (kept while it is made,
    /// so a half-made one's new branch is told from the owner's).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches_before: Vec<String>,
    /// Source: how many ignored files the pack did not carry were kept in
    /// `<agent folder>/moves/<id>.left/` before the session's worktree was removed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub left_files: usize,
    /// Source: a warning for the owner about what the move leaves here (other branches with
    /// unpushed commits), reported with the move's later steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// When this agent first heard of the move (older records: the epoch).
    #[serde(default = "epoch")]
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn epoch() -> SystemTime {
    SystemTime::UNIX_EPOCH
}

impl AgentMove {
    /// A move just asked for: `peer` is the other machine.
    pub fn new(id: &str, session_id: &str, side: MoveSide, peer: &str) -> AgentMove {
        AgentMove {
            id: id.to_owned(),
            session_id: session_id.to_owned(),
            side,
            step: MoveStep::Requested,
            peer: peer.to_owned(),
            detail: None,
            error: None,
            pack: None,
            job_id: None,
            was_running: false,
            workdir: None,
            ref_name: None,
            skipped: Vec::new(),
            started_job: false,
            profile: None,
            force: false,
            handover: None,
            code: None,
            cron_ids: Vec::new(),
            respawned: false,
            installed: Vec::new(),
            resume_attempted: false,
            created_branch: false,
            applied: false,
            branches_before: Vec::new(),
            left_files: 0,
            warning: None,
            created_at: SystemTime::now(),
            updated_at: SystemTime::now(),
        }
    }

    /// Nothing more happens to it here: done, given up, or failed. A step this build doesn't
    /// know (a record a newer build left before a downgrade) counts too: nothing here can
    /// drive it, and it must not keep the session marked or hold updates for ever. So does a
    /// target running the session: its part is over.
    pub fn finished(&self) -> bool {
        matches!(
            self.step,
            MoveStep::Done | MoveStep::Aborted | MoveStep::Failed | MoveStep::Unknown
        ) || (self.side == MoveSide::Target && self.step == MoveStep::Running)
    }

    /// Target: the session was started here, or may have been (a resume began).
    pub fn resumed_here(&self) -> bool {
        self.side == MoveSide::Target
            && (self.started_job
                || self.resume_attempted
                || matches!(
                    self.step,
                    MoveStep::Resuming | MoveStep::Running | MoveStep::Done
                ))
    }

    /// What the report says about it.
    pub fn progress(&self) -> MoveProgress {
        MoveProgress {
            move_id: self.id.clone(),
            session_id: self.session_id.clone(),
            side: self.side,
            step: self.step,
            detail: self.detail.clone(),
            error: self.error.clone(),
            pack: self.pack.clone(),
            skipped: self.skipped.clone(),
            started_job: self.started_job,
        }
    }
}

/// A move id safe as a file name.
pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn path_of(dir: &Path, id: &str) -> Result<PathBuf> {
    if !valid_id(id) {
        bail!("not a move id");
    }
    Ok(dir.join(format!("{id}.json")))
}

/// Write `m` into `dir` (made private if missing).
pub(super) fn save(dir: &Path, m: &AgentMove) -> Result<()> {
    let path = path_of(dir, &m.id)?;
    crate::fleet::tls::create_private_dir(dir)?;
    let bytes = serde_json::to_vec_pretty(m)?;
    crate::fsutil::atomic_write(&path, &bytes, 0o600)
        .with_context(|| format!("write {}", path.display()))
}

pub(super) fn remove(dir: &Path, id: &str) {
    if let Ok(path) = path_of(dir, id) {
        let _ = std::fs::remove_file(path);
    }
}

/// Every record in `dir`; one that can't be read is skipped (and said once in the log).
pub(super) fn load_all(dir: &Path) -> Vec<AgentMove> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let read = std::fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(serde_json::from_slice::<AgentMove>(&b)?));
        match read {
            // A file renamed by hand does not get to name another move.
            Ok(m) if path_of(dir, &m.id).is_ok_and(|p| p == path) => out.push(m),
            Ok(_) => tracing::warn!("move record {}: id does not match", path.display()),
            Err(e) => tracing::warn!("move record {}: {e:#}", path.display()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_round_trips_and_odd_ids_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let moves = dir.path().join("moves");
        let mut m = AgentMove::new("m0123456789abcdef", "s1", MoveSide::Target, "laptop");
        m.step = MoveStep::Cloning;
        m.workdir = Some("/Users/me/src/app".into());
        save(&moves, &m).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&moves), 0o700);
            assert_eq!(mode(&moves.join("m0123456789abcdef.json")), 0o600);
        }
        assert_eq!(load_all(&moves), vec![m.clone()]);
        assert!(!m.finished());
        assert_eq!(m.progress().step, MoveStep::Cloning);
        for bad in ["", "../x", "a/b", "a.json"] {
            let mut odd = m.clone();
            odd.id = bad.into();
            assert!(save(&moves, &odd).is_err(), "{bad:?}");
        }
        // Junk and a record under another move's name are skipped.
        std::fs::write(moves.join("junk.json"), "{").unwrap();
        std::fs::copy(
            moves.join("m0123456789abcdef.json"),
            moves.join("other.json"),
        )
        .unwrap();
        assert_eq!(load_all(&moves), vec![m.clone()]);
        remove(&moves, &m.id);
        assert!(!moves.join("m0123456789abcdef.json").exists());
    }

    #[test]
    fn terminal_and_unknown_steps_are_finished() {
        let mut m = AgentMove::new("m1", "s1", MoveSide::Source, "mini-1");
        for (step, done) in [
            (MoveStep::Requested, false),
            (MoveStep::WindingDown, false),
            (MoveStep::Committed, false),
            (MoveStep::Done, true),
            (MoveStep::Aborted, true),
            (MoveStep::Failed, true),
            (MoveStep::Unknown, true),
        ] {
            m.step = step;
            assert_eq!(m.finished(), done, "{step:?}");
        }
        m.step = MoveStep::Running;
        assert!(!m.finished());
        m.side = MoveSide::Target;
        assert!(m.finished());
    }
}
