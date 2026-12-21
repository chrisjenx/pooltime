//! Sessions pick up a newly installed Claude Code: a background session runs the version it
//! started on until `claude respawn` restarts it, and nobody sits at a remote machine to do that
//! (docs/superpowers/specs/2026-12-21-session-respawn-design.md).
//!
//! [`ClaudeCli::respawn_pass`] runs with every listing. It respawns the sessions someone asked for
//! ([`ClaudeCli::respawn_session`]) once their work ends, and by itself those on an older version
//! once they are idle, one at a time per machine. Each session is tried once per installed
//! version, and the first automatic respawn that fails stops the others on that profile until a
//! newer version is installed, so a broken release can't take every session down.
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
use crate::fleet::proto::{model_change, ClaudeInfo, SessionInfo};
use crate::version::Version;

/// How long an asked-for respawn may wait for its session's work to end before it fails.
const ASKED_KEPT_MS: u64 = 24 * 60 * 60 * 1000;
/// How long a failed one is reported before it is dropped.
const FAILED_KEPT_MS: u64 = 15 * 60 * 1000;
/// A session found busy or attached when its automatic respawn was due is left this long.
const LOOK_AGAIN_MS: u64 = 60_000;
/// A session still on its old version this long after its respawn did not take the new one.
const SETTLE_MS: u64 = 2 * 60_000;

/// A respawn someone asked for, waiting for the session's work to end, or failed.
#[derive(Clone, Debug)]
struct Asked {
    since: u64,
    /// Why it failed, and when.
    failed: Option<(String, u64)>,
}

/// Automatic respawns: what was tried and what stopped them.
#[derive(Default)]
struct Auto {
    /// Session → the installed version its respawn was tried for, and when.
    tried: HashMap<String, (String, u64)>,
    /// Session → not looked at before this time.
    later: HashMap<String, u64>,
    /// Profile folder → the installed version its respawns stopped at, and why.
    halted: HashMap<PathBuf, (String, String)>,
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
        (!RUNNING.swap(true, Ordering::AcqRel)).then_some(Slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

/// How a respawn went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Went {
    Restarted,
    /// It doesn't run: its next start is on the installed version anyway.
    Stopped,
    /// Busy again, or a terminal has it open (an automatic one leaves it): nothing done.
    NotNow,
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

/// Whether nothing runs that a respawn would cut off (a schedule survives it).
fn free(b: Busy) -> bool {
    matches!(b, Busy::No | Busy::Wake)
}

impl ClaudeCli {
    /// Respawn session `session_id` on the installed Claude Code, whatever version it runs: a
    /// [`model_change`] value saying when.
    pub async fn respawn_session(&self, session_id: &str) -> Result<&'static str> {
        let (row, _) = self.session_row(session_id).await?;
        Ok(match self.respawn_now(&row.session_id, false).await? {
            Went::Restarted => {
                asked().remove(&row.session_id);
                model_change::APPLIED
            }
            Went::Stopped => model_change::NEXT_START,
            Went::NotNow => {
                let wait = Asked {
                    since: crate::util::now_ms(),
                    failed: None,
                };
                asked().insert(row.session_id, wait);
                model_change::AFTER_TURN
            }
        })
    }

    /// Say in `sessions` (this profile's) which run an older Claude Code than `installed`, and
    /// start at most one respawn that is due, in the background: one asked for whose session's
    /// work has ended, else (with `idle`) an outdated session idle for that long.
    pub fn respawn_pass<'a>(
        &self,
        sessions: impl IntoIterator<Item = &'a mut SessionInfo>,
        installed: Option<&str>,
        idle: Option<Duration>,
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
        let (mut by_hand, mut by_itself) = (None, None);
        for s in sessions {
            let Some(info) = s.claude.as_mut() else {
                continue;
            };
            let (running, id) = (info.version.clone(), s.session_id.clone());
            let newer = installed.filter(|i| is_older(&running, i));
            info.update = newer.map(str::to_owned);
            let want = asked().get(&id).cloned();
            info.pending = want.as_ref().is_some_and(|a| a.failed.is_none());
            info.error = want.as_ref().and_then(|a| Some(a.failed.clone()?.0));
            let waiting = info.pending;
            if waiting {
                if by_hand.is_none() && free(busy(&dir, s, true, &[&id])) {
                    by_hand = Some(id);
                }
                continue;
            }
            let Some(newer) = newer else {
                auto().tried.remove(&id);
                continue;
            };
            let why = self.auto_halted(&dir, &id, newer, now);
            if let Some(info) = s.claude.as_mut().filter(|i| i.error.is_none()) {
                info.error = why.clone();
            }
            let Some(idle) = idle.filter(|_| why.is_none() && by_itself.is_none()) else {
                continue;
            };
            let due = {
                let a = auto();
                !a.tried.contains_key(&id) && a.later.get(&id).is_none_or(|at| now >= *at)
            };
            if due
                && s.moving.is_none()
                && Path::new(&s.cwd).is_dir()
                && last_active(&dir, &s.job_id)
                    .is_some_and(|t| u128::from(now.saturating_sub(t)) >= idle.as_millis())
                && free(busy(&dir, s, true, &[&id]))
            {
                by_itself = Some((id, newer.to_owned()));
            }
        }
        if by_hand.is_none() && by_itself.is_none() {
            return;
        }
        let Some(slot) = Slot::take() else {
            return;
        };
        let cli = self.clone();
        tokio::spawn(async move {
            let _slot = slot;
            match (by_hand, by_itself) {
                (Some(id), _) => cli.respawn_asked(&id).await,
                (None, Some((id, newer))) => cli.respawn_auto(&dir, &id, &newer).await,
                (None, None) => {}
            }
        });
    }

    /// Why automatic respawns to `newer` stopped in this profile, if they did: one failed, or
    /// session `id`, still on its old version, was respawned a while ago.
    fn auto_halted(&self, dir: &Path, id: &str, newer: &str, now: u64) -> Option<String> {
        let mut a = auto();
        // A version installed since: start over.
        if a.halted.get(dir).is_some_and(|(v, _)| v != newer) {
            a.halted.remove(dir);
        }
        if a.tried.get(id).is_some_and(|(v, _)| v != newer) {
            a.tried.remove(id);
        }
        let stuck = a
            .tried
            .get(id)
            .is_some_and(|(_, at)| now.saturating_sub(*at) > SETTLE_MS);
        if stuck && !a.halted.contains_key(dir) {
            let why = format!("a respawn did not bring a session to Claude Code {newer}");
            tracing::warn!(session = %id, "{why}: no more automatic respawns to it");
            a.halted.insert(dir.to_owned(), (newer.to_owned(), why));
        }
        a.halted.get(dir).map(|(_, why)| why.clone())
    }

    async fn respawn_asked(&self, id: &str) {
        match self.respawn_now(id, false).await {
            Ok(Went::NotNow) => {}
            Ok(_) => {
                asked().remove(id);
                tracing::info!(session = %id, "session respawned after its work");
            }
            Err(e) => {
                let why = format!("{e:#}");
                tracing::warn!(session = %id, error = %why, "respawn after the session's work failed");
                if let Some(a) = asked().get_mut(id) {
                    a.failed = Some((why, crate::util::now_ms()));
                }
            }
        }
    }

    async fn respawn_auto(&self, dir: &Path, id: &str, newer: &str) {
        let went = self.respawn_now(id, true).await;
        let now = crate::util::now_ms();
        let mut a = auto();
        a.later.retain(|_, at| *at > now);
        match went {
            Ok(Went::NotNow) => {
                a.later.insert(id.to_owned(), now + LOOK_AGAIN_MS);
            }
            Ok(Went::Stopped) => {}
            Ok(Went::Restarted) => {
                tracing::info!(session = %id, version = %newer, "idle session respawned on the installed Claude Code");
                a.tried.insert(id.to_owned(), (newer.to_owned(), now));
            }
            Err(e) => {
                let why = format!("a respawn to Claude Code {newer} failed: {e:#}");
                tracing::warn!(session = %id, "{why}: no more automatic respawns to it");
                a.tried.insert(id.to_owned(), (newer.to_owned(), now));
                a.halted.insert(dir.to_owned(), (newer.to_owned(), why));
            }
        }
    }

    /// `claude respawn` the session unless something would be cut off; with `unasked`, neither
    /// while a terminal has it open. The session's lock is let go after
    /// [`super::actions::RESTART_WAIT`] so replies are not held up by a long restart; it stays
    /// marked as restarting to the end, so a move waits for it.
    async fn respawn_now(&self, session_id: &str, unasked: bool) -> Result<Went> {
        let key = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let turn = super::lock::wait(&key).await?;
        // Again with the lock: a move may have started while this waited its turn.
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let (row, running) = self.session_row(session_id).await?;
        if !running {
            return Ok(Went::Stopped);
        }
        let dir = self.resolved_config_dir();
        if !free(busy(&dir, &row, true, &[session_id, &key, &row.session_id])) {
            return Ok(Went::NotNow);
        }
        let job = row.job_id;
        if !valid_job_id(&job) {
            bail!("invalid job id");
        }
        if unasked && super::peek::attached(&dir, &job, &row.session_id).await {
            return Ok(Went::NotNow);
        }
        let marked = super::lock::restarting(&key);
        let args = ["respawn", job.as_str()];
        let restart = self.run_for(&args, None, super::actions::RESTART_TIMEOUT);
        tokio::pin!(restart);
        let done = tokio::time::timeout(super::actions::RESTART_WAIT, &mut restart).await;
        drop(turn);
        match done {
            Ok(r) => r?,
            Err(_) => restart.await?,
        };
        drop(marked);
        if !self.session_row(session_id).await?.1 {
            bail!("the session did not come back; it starts with its next message");
        }
        Ok(Went::Restarted)
    }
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
