//! One move of a session as this agent's side of it sees it, kept on disk as
//! `<agent folder>/moves/<move id>.json` so an agent restarted mid-move picks it up again.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::crons::DurableTask;
use super::git::CodeState;
use super::pack::InFlightCmd;
use crate::fleet::claude::activity::LiveCron;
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
    /// Target: another conversation that was here under the session's id, to be kept (or kept)
    /// under a new one; an abort gives it its names back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aside: Option<super::conversation::Aside>,
    /// Target: a resume of the session was started (it may run here even without `started_job`).
    #[serde(default)]
    pub resume_attempted: bool,
    /// Target: its first message was sent a second time, as the process that had it ended first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub told_again: bool,
    /// Target: the session went back to the checkout it left here (not a new worktree): that
    /// checkout as it was left, and what the move changed in it (undone by an abort).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<super::git::Home>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_applied: Option<super::git::HomeApplied>,
    /// Target: the checkout in `home` is the repo's main checkout as it was found (the session
    /// never lived there), not the session's home.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adopted: bool,
    /// Target: the repo's main checkout is on the session's branch but didn't take the session
    /// (why): its worktree is named after the branch, and its note says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_aside: Option<super::git::MainAside>,
    /// Target: the branch the move makes for its worktree when it must be a new one named as
    /// the folder ([`super::git::aside_folder`]), kept so a try cut off makes the same again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_branch: Option<String>,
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
    /// Source: a warning for the owner about what the move leaves here (other branches with
    /// unpushed commits), reported with the move's later steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Source: what the session had running and scheduled before it was told to wind down
    /// (or, forced, before it was stopped); `None` until then (and in older records).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<Snapshot>,
    /// Source: the wind-down message was sent (an agent restarted after it does not send it
    /// again, and a move given up after it tells the session).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wind_down_sent: bool,
    /// Source: the transcript's length when the wind-down message was sent (its answer comes
    /// after).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub wind_down_mark: u64,
    /// Source: the conversation `wind_down_mark` is a place in, and when the message was sent:
    /// one the session went on to since (it compacted while winding down) is read from its
    /// start, for what came after that time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wind_down_in: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wind_down_at: Option<SystemTime>,
    /// Source: the session's durable crons taken out of the main checkout's files at the stop
    /// (so no other session there runs them while it moves), put back if the move fails.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_crons: Vec<HeldCron>,
    /// Target: the existing branch (`ref_name`) the move fast-forwarded, from this commit…
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ff_from: Option<String>,
    /// …to this one (an abort moves it back while it is still there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ff_to: Option<String>,
    /// Source: the server asked for the files to go with rsync over fleet SSH (both ends can,
    /// and the target takes shells from here: [`crate::fleet::proto::capability::MOVE_RSYNC`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rsync: bool,
    /// Source: why they went as the whole pack instead (rsync failed, …), said with the upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rsync_skipped: Option<String>,
    /// Source: what was gathered to send with rsync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<super::pack::Sent>,
    /// Source: rsync copied them into the target's inbox (only the manifest's pack is left to
    /// upload).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rsync_done: bool,
    /// Target: the env keys restored in the checkout, for the resume note (an abort undoes them
    /// from the journal beside the record).
    #[serde(
        default,
        rename = "deps_written",
        skip_serializing_if = "Option::is_none"
    )]
    pub restored: Option<super::restore::Written>,
    /// Source: its cleanup gave up and the session's old copy is kept here: its stopped job's
    /// folder (`kept_job`). Until that is gone the session stays marked (no reply restarts it,
    /// nothing removes it but the owner) and the record is reported and never forgotten.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kept: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_job: Option<PathBuf>,
    /// Source: the session's worktree stays here, locked, whatever becomes of its job: the note
    /// for the owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_stays: Option<String>,
    /// Source: the commits go with git ([`crate::fleet::proto::capability::MOVE_GIT_SSH`] on
    /// both ends: [`super::gitssh`]), first the way this plan says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<crate::fleet::proto::GitPlan>,
    /// Source: the pack carries the commits' bundle, a safety net: the session's commit could
    /// not be seen on the git remote, or no way was known.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub git_bundle: bool,
    /// Source: what it did when the target asked it to put the commits on the git remote
    /// ([`crate::fleet::proto::Command::MoveGitPush`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_pushed: Option<crate::fleet::proto::GitPushed>,
    /// Target: it waits for the source to put the commits on the git remote.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub git_ask: bool,
    /// Source: how the commits went, said with the upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_note: Option<String>,
    /// Target: the repo the move fetched the session's commits into (its
    /// `refs/pooltime/incoming/<move>/` refs go when the move is undone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming_repo: Option<PathBuf>,
    /// When this agent first heard of the move (older records: the epoch).
    #[serde(default = "epoch")]
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
}

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

/// What a source's session had going before the move asked it to wind down.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Commands it had running.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub in_flight: Vec<InFlightCmd>,
    /// Its live crons: session-only ones per its transcript, durable ones per the files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crons: Vec<LiveCron>,
    /// A self-paced loop's wake-up (`ScheduleWakeup`) was pending: it does not move.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wakeup_pending: bool,
}

/// A durable cron held out of the file in the project folder `dir` while its session moves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeldCron {
    pub dir: PathBuf,
    pub task: DurableTask,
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
            aside: None,
            resume_attempted: false,
            told_again: false,
            home: None,
            home_applied: None,
            adopted: false,
            main_aside: None,
            new_branch: None,
            created_branch: false,
            applied: false,
            branches_before: Vec::new(),
            warning: None,
            snapshot: None,
            wind_down_sent: false,
            wind_down_mark: 0,
            wind_down_in: None,
            wind_down_at: None,
            held_crons: Vec::new(),
            restored: None,
            rsync: false,
            rsync_skipped: None,
            sent: None,
            rsync_done: false,
            ff_from: None,
            ff_to: None,
            kept: false,
            kept_job: None,
            folder_stays: None,
            git: None,
            git_bundle: false,
            git_pushed: None,
            git_ask: false,
            git_note: None,
            incoming_repo: None,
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
            kept: self.kept,
            git_ask: self.git_ask,
            git_pushed: self.git_pushed.clone(),
        }
    }
}

/// A move id safe as a file name.
pub(crate) fn valid_id(id: &str) -> bool {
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
pub(crate) fn save(dir: &Path, m: &AgentMove) -> Result<()> {
    let path = path_of(dir, &m.id)?;
    crate::fleet::tls::create_private_dir(dir)?;
    let bytes = serde_json::to_vec_pretty(m)?;
    crate::fsutil::atomic_write(&path, &bytes, 0o600)
        .with_context(|| format!("write {}", path.display()))
}

/// Remove the record of move `id` from `dir`, and answer the folders that go with it, for the
/// caller to remove once it holds no lock (they may be big).
pub(super) fn remove(dir: &Path, id: &str) -> Vec<PathBuf> {
    let Ok(path) = path_of(dir, id) else {
        return Vec::new();
    };
    let _ = std::fs::remove_file(path);
    // What a start that never came to be was to have.
    for ext in ["manifest.json", super::target::NOTE] {
        let _ = std::fs::remove_file(dir.join(format!("{id}.{ext}")));
    }
    let _ = std::fs::remove_file(dir.join(format!("{id}.deps.journal")));
    let _ = std::fs::remove_file(dir.join(format!("{id}.{}", super::target::TREE_JOURNAL)));
    // An older version's list of the home folders it carried.
    let _ = std::fs::remove_file(dir.join(format!("{id}.homes")));
    vec![
        // The files an older version's target replaced, kept until the record goes.
        dir.join(format!("{id}.replaced")),
        dir.join(format!("{id}.{}", super::target::OVERWRITTEN)),
        // Files a source sent with rsync that the move never took.
        dir.join(format!("{id}.{}", super::inbox::EXT)),
    ]
}

/// The record of move `id` in `dir`, when there is one that reads.
pub(super) fn load(dir: &Path, id: &str) -> Option<AgentMove> {
    let bytes = std::fs::read(path_of(dir, id).ok()?).ok()?;
    serde_json::from_slice::<AgentMove>(&bytes)
        .ok()
        .filter(|m| m.id == id)
}

/// Every record in `dir`; one that can't be read is skipped (and said once in the log).
pub(super) fn load_all(dir: &Path) -> Vec<AgentMove> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        // The homes file beside the records is not one.
        if path.extension().is_none_or(|x| x != "json")
            || path.file_name() == Some(std::ffi::OsStr::new(super::home::FILE))
        {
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

/// The folders of the sessions that are on their way from or to this machine, by the records in
/// `state_dir`: a session that moves here has its worktree before it is on any list. Also where its
/// start failed after the move was committed, as that can be tried again while the manifest is kept.
/// `None` when a record can't be read: it may name any folder. An unreadable one that nobody wrote to
/// for longer than a move's record is kept is left out: nothing here can drive that move.
pub(crate) fn folders_held(state_dir: &Path) -> Option<Vec<PathBuf>> {
    use std::io::ErrorKind::NotFound;
    let dir = state_dir.join(super::DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut out = Vec::new();
    for e in entries {
        let path = e.ok()?.path();
        // Beside a record lie the move's other files, `<id>.manifest.json` and the like.
        let id = path.file_stem().and_then(|s| s.to_str());
        if path.extension().is_none_or(|x| x != "json")
            || path.file_name() == Some(std::ffi::OsStr::new(super::home::FILE))
            || id.is_some_and(|id| !valid_id(id))
        {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == NotFound => continue,
            Err(_) => return None,
        };
        let rec: AgentMove = match serde_json::from_slice(&bytes) {
            Ok(rec) => rec,
            Err(e) => {
                tracing::warn!("move record {}: {e:#}", path.display());
                let written = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
                if written.elapsed().unwrap_or_default() > super::KEEP_FINISHED {
                    continue;
                }
                return None;
            }
        };
        let again = rec.side == MoveSide::Target
            && rec.step == MoveStep::Failed
            && dir.join(format!("{}.manifest.json", rec.id)).exists();
        // A step only a newer build knows: it may go on once that is back.
        if !rec.finished() || again || rec.step == MoveStep::Unknown {
            out.extend(rec.workdir);
            out.extend(rec.home.map(|h| h.top));
        }
    }
    Some(out)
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
    fn a_record_an_older_version_wrote_still_reads() {
        // Fields of the version with `.left/` copies: ignored, and no git plan.
        let mut v =
            serde_json::to_value(AgentMove::new("m1", "s1", MoveSide::Source, "mini-1")).unwrap();
        v["tree"] = true.into();
        v["left_files"] = 3.into();
        v.as_object_mut().unwrap().remove("git");
        // Of the versions that carried what the session used outside its checkout.
        v["carry_deps"] = true.into();
        v["deps_summary"] = "carrying ~/.st/ (1.0 MiB)".into();
        v["deps_left_out"] = serde_json::json!([".big"]);
        v["deps_differs"] = serde_json::json!(["A"]);
        v["deps_not_compared"] = true.into();
        v["homes_note"] = "~/.st/ was renamed".into();
        v["deps_written"] = serde_json::json!({
            "kept_newer": 1, "replaced": 2, "copies": ["memory/a.from-laptop.md"],
            "secret_files": [".st/signing"], "env_keys": [[".app.env", ["A"]]],
            "env_skipped": [[".x.env", "a link"]], "checkout_env": [[".env", ["B"]]],
        });
        let m: AgentMove = serde_json::from_value(v).unwrap();
        assert_eq!(m.id, "m1");
        assert!(m.git.is_none());
        assert_eq!(
            m.restored.unwrap().checkout_env,
            [(PathBuf::from(".env"), vec!["B".to_owned()])]
        );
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
