//! Sessions pick up a newly installed Claude Code: a background session runs the version it
//! started on until `claude respawn` restarts it, and nobody sits at a remote machine to do that
//! (docs/superpowers/specs/2026-12-21-session-respawn-design.md).
//!
//! [`ClaudeCli::respawn_pass`] runs with every listing. It respawns the sessions someone asked for
//! ([`ClaudeCli::respawn_session`]) once their work ends, and by itself those on an older version
//! once they are idle. The automatic ones go one by one: each is a [`Trial`], and the profile's
//! next waits until that session has been seen on the new version for [`SETTLE_MS`]. One that
//! can't be restarted, dies or stays on its old version stops them until a newer version is
//! installed, so a broken release costs one session at most.
//!
//! `claude respawn` alone, with no `claude stop` first: when it can't restart a session it leaves
//! it running. Session crons and `/loop` wake-ups survive it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::Value;

use super::jobfiles::valid_job_id;
use super::model::{busy, Busy};
use super::{state, ClaudeCli};
use crate::fleet::proto::{model_change, ClaudeInfo, SessionInfo, SessionStatus};
use crate::version::Version;

/// How long an asked-for respawn may wait for its session's work to end before it fails.
const ASKED_KEPT_MS: u64 = 24 * 60 * 60 * 1000;
/// How long a failed one is reported before it is dropped.
const FAILED_KEPT_MS: u64 = 15 * 60 * 1000;
/// A session found busy or attached when its automatic respawn was due is left this long.
const LOOK_AGAIN_MS: u64 = 60_000;
/// How long an automatically respawned session must run the new version before the next one is.
const SETTLE_MS: u64 = if cfg!(test) { 400 } else { 60_000 };

/// A respawn someone asked for, waiting for the session's work to end, or failed.
#[derive(Clone, Debug)]
struct Asked {
    since: u64,
    /// Why it failed, and when.
    failed: Option<(String, u64)>,
}

/// The last automatic respawn of a profile, watched until it proved good.
#[derive(Clone, Debug)]
struct Trial {
    session: String,
    job: String,
    /// The installed version it should run now.
    version: String,
    /// When its respawn ended.
    since: u64,
}

/// Automatic respawns, by profile folder but for `later`.
#[derive(Default)]
struct Auto {
    trials: HashMap<PathBuf, Trial>,
    /// The installed version they stopped at, and why.
    halted: HashMap<PathBuf, (String, String)>,
    /// Session → not looked at before this time.
    later: HashMap<String, u64>,
}

static ASKED: LazyLock<Mutex<HashMap<String, Asked>>> = LazyLock::new(Default::default);
static AUTO: LazyLock<Mutex<Auto>> = LazyLock::new(Default::default);
/// A respawn of [`ClaudeCli::respawn_pass`] is running (one at a time).
static RUNNING: AtomicBool = AtomicBool::new(false);

fn asked() -> std::sync::MutexGuard<'static, HashMap<String, Asked>> {
    ASKED.lock().unwrap_or_else(|p| p.into_inner())
}

fn auto() -> std::sync::MutexGuard<'static, Auto> {
    AUTO.lock().unwrap_or_else(|p| p.into_inner())
}

/// Lets the next respawn run, whatever way the running one ends.
struct Slot;

impl Slot {
    fn take() -> Option<Slot> {
        // Built only when it was free: a `Slot` made and dropped here would free the one held.
        if RUNNING.swap(true, Ordering::AcqRel) {
            return None;
        }
        Some(Slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

/// What came of trying to respawn a session. An `Err` beside it is something that kept it from
/// being tried (a move, a listing that failed) and says nothing about the installed version.
enum Tried {
    /// `claude respawn` runs, holding the session's lock to its end; its result.
    Respawning {
        job: String,
        task: tokio::task::JoinHandle<Result<()>>,
    },
    /// It doesn't run: its next start is on the installed version anyway.
    Stopped,
    /// Something would be cut off, or (for an automatic one) it isn't due after all.
    NotNow,
}

/// What an automatic respawn needs beyond a free session, checked again under its lock.
#[derive(Clone, Debug)]
struct Due {
    installed: String,
    idle: Duration,
}

/// The Claude Code version process `pid` of job `job` runs, by Claude Code's own
/// `sessions/<pid>.json`. The job's `cliVersion` is no use here: it changes only with the
/// session's next turn, so an idle session would look outdated after its respawn too.
pub(super) fn running_version(config_dir: &Path, pid: u32, job: &str) -> Option<String> {
    let file = config_dir.join("sessions").join(format!("{pid}.json"));
    let v: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    // Not a leftover of another process that had this pid.
    if v.get("jobId").and_then(Value::as_str) != Some(job) {
        return None;
    }
    v.get("version")?.as_str().map(str::to_owned)
}

fn is_older(running: &str, installed: &str) -> bool {
    matches!(
        (Version::parse(running), Version::parse(installed)),
        (Some(r), Some(i)) if r < i
    )
}

/// When the session last did anything (unix ms): its transcript's last write or its job file's
/// `updatedAt`. `None` when neither can be read.
fn last_active(config_dir: &Path, job: &str) -> Option<u64> {
    let j = state::read(config_dir, job)?;
    let written = j
        .transcript
        .and_then(|t| std::fs::metadata(t).ok()?.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    written.max(j.updated_at)
}

/// Whether nothing runs in the (running) session that a respawn would cut off; a schedule
/// survives it. Claude Code's own word that it is busy or asks something counts too, whatever
/// state it lists.
fn free(dir: &Path, row: &SessionInfo, keys: &[&str]) -> bool {
    !matches!(
        row.status,
        Some(SessionStatus::Busy | SessionStatus::Waiting)
    ) && matches!(busy(dir, row, true, keys), Busy::No | Busy::Wake)
}

impl Due {
    /// Whether the session still runs an older version and has done nothing for long enough.
    fn holds(&self, dir: &Path, row: &SessionInfo) -> bool {
        let old = |c: &ClaudeInfo| is_older(&c.version, &self.installed);
        let quiet =
            |t: u64| u128::from(crate::util::now_ms().saturating_sub(t)) >= self.idle.as_millis();
        row.claude.as_ref().is_some_and(old)
            && row.needs.is_none()
            // Its folder gone, it would be taken to another one, and nobody asked for that.
            && Path::new(&row.cwd).is_dir()
            && last_active(dir, &row.job_id).is_some_and(quiet)
    }
}

impl ClaudeCli {
    /// Respawn session `session_id` on the installed Claude Code, whatever version it runs: a
    /// [`model_change`] value saying when. A long restart carries on in the background; one that
    /// fails then shows in the session's [`ClaudeInfo::error`].
    pub async fn respawn_session(&self, session_id: &str) -> Result<&'static str> {
        let (row, _) = self.session_row(session_id).await?;
        let id = row.session_id;
        match self.try_respawn(&id, None).await? {
            Tried::Stopped => Ok(model_change::NEXT_START),
            Tried::NotNow => {
                let wait = Asked {
                    since: crate::util::now_ms(),
                    failed: None,
                };
                asked().insert(id, wait);
                Ok(model_change::AFTER_TURN)
            }
            Tried::Respawning { mut task, .. } => {
                asked().remove(&id);
                match tokio::time::timeout(super::actions::RESTART_WAIT, &mut task).await {
                    Ok(done) => done??,
                    Err(_) => {
                        tokio::spawn(async move {
                            if let Err(e) = task.await.map_err(Into::into).and_then(|r| r) {
                                asked_failed(&id, &e);
                            }
                        });
                    }
                }
                Ok(model_change::APPLIED)
            }
        }
    }

    /// Say in `sessions` (all of this profile's) which run an older Claude Code than `installed`,
    /// and start at most one respawn that is due, in the background: one asked for whose
    /// session's work has ended, else (with `idle`) an outdated session idle for that long. What
    /// `hold` gives is kept until it ends. Rows that are not `fresh` (an earlier listing, this one
    /// failed) are only marked: nothing is judged or started by them.
    pub fn respawn_pass<'a, G: Send + 'static>(
        &self,
        sessions: impl IntoIterator<Item = &'a mut SessionInfo>,
        installed: Option<&str>,
        idle: Option<Duration>,
        fresh: bool,
        hold: impl FnOnce() -> G,
    ) {
        let dir = self.resolved_config_dir();
        let now = crate::util::now_ms();
        asked().retain(|_, a| match &mut a.failed {
            Some((_, at)) => now.saturating_sub(*at) <= FAILED_KEPT_MS,
            None => {
                if now.saturating_sub(a.since) >= ASKED_KEPT_MS {
                    a.failed = Some(("the session stayed busy for a day".into(), now));
                }
                true
            }
        });
        let sessions: Vec<&mut SessionInfo> = sessions.into_iter().collect();
        // Not known now (its `--version` failed): nothing is judged or started by itself.
        let halted = installed.and_then(|v| judge(&dir, v, fresh.then_some(&sessions[..]), now));
        let watching = auto().trials.contains_key(&dir);
        let auto_due = idle
            .filter(|_| halted.is_none() && !watching)
            .zip(installed)
            .map(|(idle, v)| Due {
                idle,
                installed: v.to_owned(),
            });
        let (mut by_hand, mut by_itself) = (None, None);
        for s in sessions {
            let id = s.session_id.clone();
            if s.pid.is_none() && fresh {
                // Stopped: its next start is on the installed version, nothing left to do.
                asked().retain(|k, a| *k != id || a.failed.is_some());
                continue;
            }
            let Some(info) = s.claude.as_mut() else {
                continue;
            };
            let want = asked().get(&id).cloned();
            info.update = installed
                .filter(|i| is_older(&info.version, i))
                .map(str::to_owned);
            info.pending = want.as_ref().is_some_and(|a| a.failed.is_none());
            info.error = want
                .and_then(|a| Some(a.failed?.0))
                .or_else(|| halted.clone().filter(|_| info.update.is_some()));
            let pending = info.pending;
            if super::lock::moving_to(&id).is_some() || super::lock::is_restarting(&id) {
                continue;
            }
            if pending {
                if by_hand.is_none() && free(&dir, s, &[&id]) {
                    by_hand = Some(id);
                }
            } else if let Some(due) = auto_due.as_ref().filter(|_| by_itself.is_none()) {
                let wait = auto().later.get(&id).is_some_and(|at| now < *at);
                if !wait && due.holds(&dir, s) && free(&dir, s, &[&id]) {
                    by_itself = Some((id, due.clone()));
                }
            }
        }
        if !fresh || (by_hand.is_none() && by_itself.is_none()) {
            return;
        }
        let Some(slot) = Slot::take() else {
            return;
        };
        // One that ended since the sessions were looked at: its trial comes first.
        if by_hand.is_none() {
            let a = auto();
            if a.trials.contains_key(&dir) || a.halted.contains_key(&dir) {
                return;
            }
        }
        let (cli, held) = (self.clone(), hold());
        tokio::spawn(async move {
            let _held = (slot, held);
            match (by_hand, by_itself) {
                (Some(id), _) => cli.respawn_asked(&id).await,
                (None, Some((id, due))) => cli.respawn_auto(&dir, &id, due).await,
                (None, None) => {}
            }
        });
    }

    async fn respawn_asked(&self, id: &str) {
        let res = match self.try_respawn(id, None).await {
            Ok(Tried::NotNow) => return,
            Ok(Tried::Stopped) => Ok(()),
            Ok(Tried::Respawning { task, .. }) => task.await.map_err(Into::into).and_then(|r| r),
            // Kept from being tried (a listing or a lock that took too long): a later pass.
            Err(e) => {
                tracing::debug!(session = %id, error = %format!("{e:#}"), "asked-for respawn not tried now");
                return;
            }
        };
        match res {
            Ok(()) => {
                asked().remove(id);
                tracing::info!(session = %id, "session respawned after its work");
            }
            Err(e) => asked_failed(id, &e),
        }
    }

    async fn respawn_auto(&self, dir: &Path, id: &str, due: Due) {
        let version = due.installed.clone();
        let (job, task) = match self.try_respawn(id, Some(due)).await {
            Ok(Tried::Respawning { job, task }) => (job, task),
            Ok(Tried::Stopped) => return,
            other => {
                if let Err(e) = other {
                    tracing::debug!(session = %id, error = %format!("{e:#}"), "automatic respawn not tried now");
                }
                let now = crate::util::now_ms();
                let mut a = auto();
                a.later.retain(|_, at| *at > now);
                a.later.insert(id.to_owned(), now + LOOK_AGAIN_MS);
                return;
            }
        };
        match task.await.map_err(Into::into).and_then(|r| r) {
            Ok(()) => {
                tracing::info!(session = %id, %version, "idle session respawned on the installed Claude Code");
                let trial = Trial {
                    session: id.to_owned(),
                    job,
                    version,
                    since: crate::util::now_ms(),
                };
                auto().trials.insert(dir.to_owned(), trial);
            }
            Err(e) => halt(
                &mut auto(),
                dir,
                &version,
                format!("a respawn to Claude Code {version} failed: {e:#}"),
            ),
        }
    }

    /// `claude respawn` the session unless something would be cut off or, for an automatic one,
    /// `due` no longer holds or a terminal has it open. It runs in a task of its own, which holds
    /// the session's lock to the end: a reply meanwhile waits for it (or is refused) rather than
    /// being queued on a job that is just starting, which can lose it.
    async fn try_respawn(&self, session_id: &str, due: Option<Due>) -> Result<Tried> {
        let key = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let turn = super::lock::wait(&key).await?;
        // Again with the lock: a move may have started while this waited its turn.
        super::lock::refuse_if_moving(&[session_id, &key])?;
        // A reply or a model change is still bringing it back.
        if super::lock::is_restarting(&key) {
            return Ok(Tried::NotNow);
        }
        let (row, running) = self.session_row(session_id).await?;
        if !running {
            return Ok(Tried::Stopped);
        }
        let dir = self.resolved_config_dir();
        let job = row.job_id.clone();
        if !valid_job_id(&job) {
            bail!("invalid job id");
        }
        if !free(&dir, &row, &[session_id, &key, &row.session_id]) {
            return Ok(Tried::NotNow);
        }
        if let Some(due) = &due {
            // Not known whether one has it open: as if one had.
            if !due.holds(&dir, &row)
                || super::peek::attached_known(&dir, &job, &row.session_id).await != Some(false)
            {
                return Ok(Tried::NotNow);
            }
            // That one may only read and can't be held to it says nothing about the new version.
            if let Err(e) = self.before_start(&job).await {
                tracing::debug!(session = %session_id, error = %format!("{e:#}"), "not respawned");
                return Ok(Tried::NotNow);
            }
        }
        let (cli, marked) = (self.clone(), super::lock::restarting(&key));
        let of = job.clone();
        let task = tokio::spawn(async move {
            let _held = (turn, marked);
            cli.respawn(&job).await
        });
        Ok(Tried::Respawning { job: of, task })
    }
}

/// Watch the profile's trial (in `sessions`, all of its; not without them), and say why automatic respawns to
/// `installed` are stopped there, if they are.
fn judge(
    dir: &Path,
    installed: &str,
    sessions: Option<&[&mut SessionInfo]>,
    now: u64,
) -> Option<String> {
    let mut a = auto();
    // Another version is installed since: start over.
    if a.halted.get(dir).is_some_and(|(v, _)| v != installed) {
        a.halted.remove(dir);
    }
    let settled = a
        .trials
        .get(dir)
        .filter(|t| sessions.is_some() && now.saturating_sub(t.since) >= SETTLE_MS)
        .cloned();
    let row = |t: &Trial| sessions?.iter().find(|s| s.session_id == t.session);
    // Can't be told now (stopped by a move or for a model change, or its process's record can't
    // be read): judged once it can, or in the end as it is.
    let unclear = settled.as_ref().is_some_and(|t| {
        now.saturating_sub(t.since) < SETTLE_MS * 10
            && (super::lock::moving_to(&t.session).is_some()
                || super::lock::is_restarting(&t.session)
                || row(t).is_some_and(|s| s.pid.is_some() && s.claude.is_none()))
    });
    if let Some(t) = settled.filter(|_| !unclear) {
        a.trials.remove(dir);
        // Not listed any more: removed since, which says nothing.
        if let Some(s) = row(&t) {
            let why = match &s.claude {
                Some(c) if !is_older(&c.version, &t.version) => None,
                Some(_) => Some("left a session on its old version"),
                None => Some("left a session not running"),
            };
            if let Some(why) = why.filter(|_| t.version == installed) {
                let why = format!("a respawn to Claude Code {installed} {why}");
                halt(&mut a, dir, installed, why);
            }
        }
    }
    a.halted.get(dir).map(|(_, why)| why.clone())
}

/// Job `job` is being stopped on purpose: that it doesn't run says nothing about the version it was
/// respawned on.
pub(super) fn stopping(config_dir: &Path, job: &str) {
    let mut a = auto();
    if a.trials.get(config_dir).is_some_and(|t| t.job == job) {
        a.trials.remove(config_dir);
    }
}

fn halt(a: &mut Auto, dir: &Path, version: &str, why: String) {
    tracing::warn!("{why}: no more automatic respawns to it");
    a.halted.insert(dir.to_owned(), (version.to_owned(), why));
}

/// Keep why an asked-for respawn of session `id` failed, to show it.
fn asked_failed(id: &str, e: &anyhow::Error) {
    let why = format!("{e:#}");
    tracing::warn!(session = %id, error = %why, "respawn failed");
    let now = crate::util::now_ms();
    asked().insert(
        id.to_owned(),
        Asked {
            since: now,
            failed: Some((why, now)),
        },
    );
}

/// The session's [`ClaudeInfo`] from its process; `None` for one that doesn't run.
pub(super) fn info(config_dir: &Path, pid: Option<u32>, job: &str) -> Option<ClaudeInfo> {
    Some(ClaudeInfo {
        version: running_version(config_dir, pid?, job)?,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests;
