//! A session's model and effort: what it answered with (its transcript's last answer), what it
//! restarts with (`respawnFlags` in its job's `state.json`, where Claude Code also keeps the
//! session's own `/model` and `/effort` picks), and changing them.
//!
//! A change patches the restart flags and restarts the session on them (`claude stop`, then
//! `claude respawn`). A peek `/model` would block the session on Claude Code's "Switch model?"
//! dialog whenever its prompt cache is warm, with no way to answer it from here, and `/model` and
//! `/effort` also save the profile's default (docs/superpowers/specs/2026-12-19-app-model-effort-design.md,
//! "Task 0 spike"). A stopped session is only patched: it starts on the new flags with its next
//! message. A session mid-turn keeps the change pending until the turn ends
//! ([`ClaudeCli::apply_pending`]).

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{bail, Result};
use serde_json::Value;

use super::jobfiles::valid_job_id;
use super::state::JobState;
use super::ClaudeCli;
use crate::fleet::proto::{
    model_change, valid_effort, ModelInfo, PendingModel, SessionInfo, SessionState,
};

/// The end of a transcript read for its last answer; widened once when it holds none.
const TAIL: u64 = 256 * 1024;
const WIDE_TAIL: u64 = 2 * 1024 * 1024;
/// Transcripts whose last answer is remembered (by length and mtime) before the cache is reset.
const CACHE_MAX: usize = 512;
/// How long a failed pending change is reported before it is dropped.
const FAILED_KEPT: Duration = Duration::from_secs(15 * 60);
/// How long a change may wait for its session's turn to end before it lapses (its session left
/// this machine, say).
const PENDING_KEPT_MS: u64 = 24 * 60 * 60 * 1000;

/// `flags` with every form of `flag` (`--flag v`, `--flag=v`) taken out, then `--flag value`
/// appended when `value` is given. Other entries keep their order.
pub fn with_flag(flags: Vec<Value>, flag: &str, value: Option<&str>) -> Vec<Value> {
    let eq = format!("{flag}=");
    let mut out = Vec::with_capacity(flags.len() + 2);
    let mut skip_value = false;
    for f in flags {
        let s = f.as_str();
        if skip_value {
            skip_value = false;
            if s.is_some_and(|s| !s.starts_with('-')) {
                continue;
            }
        }
        match s {
            Some(s) if s == flag => skip_value = true,
            Some(s) if s.starts_with(&eq) => {}
            _ => out.push(f),
        }
    }
    if let Some(v) = value {
        out.push(Value::String(flag.to_owned()));
        out.push(Value::String(v.to_owned()));
    }
    out
}

/// The value of `flag` in `flags` (`--flag v` or `--flag=v`, the last one winning).
pub fn flag_value(flags: &[String], flag: &str) -> Option<String> {
    let eq = format!("{flag}=");
    let mut found = None;
    for (i, a) in flags.iter().enumerate() {
        if a == flag {
            found = flags.get(i + 1).cloned();
        } else if let Some(v) = a.strip_prefix(&eq) {
            found = Some(v.to_owned());
        }
    }
    found.filter(|v| !v.is_empty() && !v.starts_with('-'))
}

/// The model and effort of a transcript's last answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub model: Option<String>,
    pub effort: Option<String>,
}

type Cache = HashMap<PathBuf, (u64, Option<SystemTime>, Answer)>;
static ANSWERS: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

/// The last answer in `transcript`: the newest assistant row that is not a subagent's or one of
/// Claude Code's placeholders (`<synthetic>`), its `message.model` and top-level `effort`. Only
/// the file's end is read, and a file that has not changed is not read again.
pub fn last_answer(transcript: &Path) -> Answer {
    let Ok(meta) = std::fs::metadata(transcript) else {
        return Answer::default();
    };
    let (len, mtime) = (meta.len(), meta.modified().ok());
    {
        let cache = ANSWERS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((l, m, a)) = cache.get(transcript) {
            if *l == len && *m == mtime {
                return a.clone();
            }
        }
    }
    let answer = read_tail(transcript, len, TAIL)
        .filter(|a| a.model.is_some() || len <= TAIL)
        .or_else(|| read_tail(transcript, len, WIDE_TAIL))
        .unwrap_or_default();
    let mut cache = ANSWERS.lock().unwrap_or_else(|p| p.into_inner());
    if cache.len() >= CACHE_MAX {
        cache.clear();
    }
    cache.insert(transcript.to_path_buf(), (len, mtime, answer.clone()));
    answer
}

/// [`last_answer`] from the last `tail` bytes of the `len`-byte file; `None` when it can't be
/// read.
fn read_tail(path: &Path, len: u64, tail: u64) -> Option<Answer> {
    let mut f = std::fs::File::open(path).ok()?;
    let start = len.saturating_sub(tail);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(tail).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        // Starts mid-line.
        lines.remove(0);
    }
    Some(
        lines
            .iter()
            .rev()
            .filter(|l| l.contains("\"assistant\""))
            .find_map(|l| answer_of(l))
            .unwrap_or_default(),
    )
}

fn answer_of(line: &str) -> Option<Answer> {
    let row: Value = serde_json::from_str(line).ok()?;
    if row.get("type").and_then(Value::as_str) != Some("assistant")
        || row.get("isSidechain").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let model = row
        .get("message")
        .and_then(|m| m.get("model"))
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty() && !m.starts_with('<'))?;
    Some(Answer {
        model: Some(model.to_owned()),
        effort: row
            .get("effort")
            .and_then(Value::as_str)
            .filter(|e| !e.is_empty())
            .map(str::to_owned),
    })
}

/// A change waiting for its session's turn to end, or the last one that failed.
#[derive(Clone, Debug)]
struct Pending {
    config_dir: PathBuf,
    model: Option<String>,
    effort: Option<String>,
    since: u64,
    error: Option<String>,
    failed_at: Option<SystemTime>,
    /// Being applied now (not applied a second time meanwhile).
    applying: bool,
}

/// Pending changes by session id (the id the agent reports the session under).
static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(Default::default);

fn pending() -> std::sync::MutexGuard<'static, HashMap<String, Pending>> {
    PENDING.lock().unwrap_or_else(|p| p.into_inner())
}

/// The session's [`ModelInfo`] from its job file and transcript, with its pending change.
pub fn info(session_id: &str, job: Option<&JobState>, transcript: Option<&Path>) -> ModelInfo {
    let answer = transcript.map(last_answer).unwrap_or_default();
    let flags = job.map(|j| j.respawn_flags.as_slice()).unwrap_or_default();
    ModelInfo {
        model: answer.model,
        effort: answer.effort,
        model_flag: flag_value(flags, "--model"),
        effort_flag: flag_value(flags, "--effort"),
        effort_fixed_by: job
            .and_then(|j| j.effort_env.as_ref())
            .map(|_| "CLAUDE_CODE_EFFORT_LEVEL".to_owned()),
        pending: pending_of(session_id),
    }
}

fn pending_of(session_id: &str) -> Option<PendingModel> {
    let mut map = pending();
    let p = map.get(session_id)?;
    if p.failed_at
        .is_some_and(|t| t.elapsed().unwrap_or_default() > FAILED_KEPT)
    {
        map.remove(session_id);
        return None;
    }
    Some(PendingModel {
        model: p.model.clone(),
        effort: p.effort.clone(),
        since: p.since,
        error: p.error.clone(),
    })
}

/// The values of a change, checked: at least one, a model name Claude Code takes (or `default`),
/// an effort level (or `default`).
pub fn check(model: Option<&str>, effort: Option<&str>) -> Result<()> {
    if model.is_none() && effort.is_none() {
        bail!("give a model, an effort or both");
    }
    if let Some(m) = model {
        if m != "default" && !super::actions::valid_model(m) {
            bail!("invalid model name {m:?}");
        }
    }
    if let Some(e) = effort {
        if !valid_effort(e) {
            bail!("invalid effort {e:?}: low, medium, high, xhigh, max or default");
        }
    }
    Ok(())
}

/// Whether a session in `state` is mid-turn, so a restart would cut it off.
fn mid_turn(state: SessionState) -> bool {
    matches!(state, SessionState::Working | SessionState::Blocked)
}

impl ClaudeCli {
    /// Change the model and/or effort session `session_id` runs on: a [`model_change`] value
    /// saying when it applies.
    pub async fn set_model(
        &self,
        session_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<&'static str> {
        check(model, effort)?;
        let key = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let _turn = super::lock::wait(&key).await?;
        let (row, running) = self.session_row(session_id).await?;
        if running && mid_turn(row.state) {
            pending().insert(
                row.session_id.clone(),
                Pending {
                    config_dir: self.resolved_config_dir(),
                    model: model.map(str::to_owned),
                    effort: effort.map(str::to_owned),
                    since: crate::util::now_ms(),
                    error: None,
                    failed_at: None,
                    applying: false,
                },
            );
            tracing::info!(session = %row.session_id, "model change waits for the turn to end");
            return Ok(model_change::AFTER_TURN);
        }
        // A new choice replaces one still waiting, or one that failed.
        pending().remove(&row.session_id);
        self.restart_on(&row.job_id, running, model, effort).await?;
        tracing::info!(session = %row.session_id, restarted = running, "model change applied");
        Ok(if running {
            model_change::APPLIED
        } else {
            model_change::NEXT_START
        })
    }

    /// Patch job `job`'s restart flags; a running one is stopped first and restarted after
    /// (also when the patch fails, so it is not left stopped). The restart carries on in the
    /// background after [`super::actions::RESTART_WAIT`].
    async fn restart_on(
        &self,
        job: &str,
        running: bool,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<()> {
        if !valid_job_id(job) {
            bail!("invalid job id");
        }
        if running {
            self.stop(job).await?;
        }
        let (dir, j) = (self.resolved_config_dir(), job.to_owned());
        let (m, e) = (model.map(str::to_owned), effort.map(str::to_owned));
        let patched = tokio::task::spawn_blocking(move || {
            super::jobfiles::set_flags(&dir, &j, m.as_deref(), e.as_deref())
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r);
        if running {
            let (cli, j) = (self.clone(), job.to_owned());
            let restart = tokio::spawn(async move {
                cli.run_for(&["respawn", &j], None, super::actions::RESTART_TIMEOUT)
                    .await
                    .map(drop)
            });
            match tokio::time::timeout(super::actions::RESTART_WAIT, restart).await {
                Ok(Ok(Err(e))) => {
                    patched?;
                    bail!("the session did not restart ({e:#}); it starts on the new choice with its next message");
                }
                Ok(Err(e)) => bail!("restarting the session: {e}"),
                // Restarted, or still restarting.
                Ok(Ok(Ok(()))) | Err(_) => {}
            }
        }
        patched
    }

    /// Apply the pending changes of this profile's sessions in `sessions` whose turn has ended
    /// (or which stopped), each in the background. One that fails is kept with its error.
    pub fn apply_pending<'a>(&self, sessions: impl IntoIterator<Item = &'a SessionInfo>) {
        {
            let mut map = pending();
            // Changes for sessions that left this machine (a move) or were removed lapse.
            let cutoff = crate::util::now_ms().saturating_sub(PENDING_KEPT_MS);
            map.retain(|_, p| p.since >= cutoff);
            if map.is_empty() {
                return;
            }
        }
        let dir = self.resolved_config_dir();
        let due: Vec<(String, Pending)> = {
            let mut map = pending();
            sessions
                .into_iter()
                .filter(|s| !mid_turn(s.state) || s.pid.is_none())
                .filter_map(|s| {
                    let p = map.get_mut(&s.session_id)?;
                    (p.config_dir == dir && p.error.is_none() && !p.applying).then(|| {
                        p.applying = true;
                        (s.session_id.clone(), p.clone())
                    })
                })
                .collect()
        };
        for (sid, p) in due {
            let cli = self.clone();
            tokio::spawn(async move {
                let res = cli.apply_one(&sid, &p).await;
                let mut map = pending();
                // Unless a newer choice replaced it meanwhile.
                let Some(cur) = map.get_mut(&sid).filter(|c| c.since == p.since) else {
                    return;
                };
                match res {
                    Ok(true) => {
                        map.remove(&sid);
                        tracing::info!(session = %sid, "model change applied after the turn");
                    }
                    // Busy again (a reply started a new turn): a later pass.
                    Ok(false) => cur.applying = false,
                    Err(e) => {
                        tracing::warn!(session = %sid, error = %format!("{e:#}"), "model change after the turn failed");
                        cur.applying = false;
                        cur.error = Some(format!("{e:#}"));
                        cur.failed_at = Some(SystemTime::now());
                    }
                }
            });
        }
    }

    /// Apply `p` to the session; `false` when it is mid-turn again (nothing done).
    async fn apply_one(&self, session_id: &str, p: &Pending) -> Result<bool> {
        let key = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let _turn = super::lock::wait(&key).await?;
        let (row, running) = self.session_row(session_id).await?;
        if running && mid_turn(row.state) {
            return Ok(false);
        }
        self.restart_on(
            &row.job_id,
            running,
            p.model.as_deref(),
            p.effort.as_deref(),
        )
        .await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
