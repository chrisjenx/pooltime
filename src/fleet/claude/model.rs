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
//!
//! A change by `fleet_tune` needs no restart where the plugin's hook runs ([`super::tune`]);
//! anywhere else it is one of the above, and waits while a terminal has the session open.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{bail, Result};
use serde_json::Value;

use super::jobfiles::valid_job_id;
use super::state::JobState;
use super::tune::{self, Tuned};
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
/// How long a change may wait for its session's work to end before it fails.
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
    /// The tokens the conversation had with it.
    pub context: Option<u64>,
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
        context: row.get("message").and_then(|m| m.get("usage")).map(|u| {
            [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
                "output_tokens",
            ]
            .iter()
            .filter_map(|k| u.get(*k)?.as_u64())
            .sum()
        }),
    })
}

/// A value that waits to be set.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Want {
    value: String,
    /// The user's choice (in a view), not another session's.
    by_user: bool,
    /// The session's flag when it was asked for: one that differs since is a later pick.
    own: Option<String>,
}

/// A change waiting for its session's turn to end, or the last one that failed.
#[derive(Clone, Debug, Default)]
struct Pending {
    config_dir: PathBuf,
    model: Option<Want>,
    effort: Option<Want>,
    since: u64,
    error: Option<String>,
    failed_at: Option<SystemTime>,
    /// Being applied now (not applied a second time meanwhile).
    applying: bool,
    /// Not tried again before (unix ms).
    not_before: u64,
}

impl Pending {
    fn wants(&self) -> impl Iterator<Item = &Want> {
        self.model.iter().chain(&self.effort)
    }

    /// Without what the user picked in the session itself since.
    fn still_wanted(mut self, flags: &[String]) -> Pending {
        let keep = |w: &Want, flag| !tune::flag_changed(flag, w.own.as_deref(), flags);
        self.model = self.model.filter(|w| keep(w, "--model"));
        self.effort = self.effort.filter(|w| keep(w, "--effort"));
        self
    }
}

/// How long after a try that found the session in use the next one comes.
const AGAIN_MS: u64 = if cfg!(test) { 100 } else { 15_000 };

/// Pending changes by session id (the id the agent reports the session under).
static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(Default::default);

fn pending() -> std::sync::MutexGuard<'static, HashMap<String, Pending>> {
    PENDING.lock().unwrap_or_else(|p| p.into_inner())
}

/// The session's [`ModelInfo`] from its job file, its transcript and what `fleet_tune` set
/// ([`tune::current`]), with its pending change.
pub fn info(
    session_id: &str,
    job: Option<&JobState>,
    transcript: Option<&Path>,
    tuned: Tuned,
) -> ModelInfo {
    let answer = transcript.map(last_answer).unwrap_or_default();
    let flags = job.map(|j| j.respawn_flags.as_slice()).unwrap_or_default();
    let failed = tuned.failed.and_then(tune_failure);
    ModelInfo {
        model: answer.model,
        effort: answer.effort,
        model_flag: tuned.model.or_else(|| flag_value(flags, "--model")),
        effort_flag: tuned.effort.or_else(|| flag_value(flags, "--effort")),
        context_tokens: answer.context,
        effort_fixed_by: job
            .and_then(|j| j.effort_env.as_ref())
            .map(|_| "CLAUDE_CODE_EFFORT_LEVEL".to_owned()),
        pending: pending_of(session_id).or(failed),
    }
}

/// A tuned model that doesn't answer, reported for a while like a change that failed.
fn tune_failure(failed: tune::Failed) -> Option<PendingModel> {
    let age = crate::util::now_ms().saturating_sub(failed.at);
    (age <= FAILED_KEPT.as_millis() as u64).then(|| PendingModel {
        model: Some(failed.model),
        since: failed.at,
        error: Some("that model gives no answer, so the session went back to its own".into()),
        ..PendingModel::default()
    })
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
        model: p.model.as_ref().map(|w| w.value.clone()),
        effort: p.effort.as_ref().map(|w| w.value.clone()),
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

/// Why a restart now would cut something off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Busy {
    /// Nothing runs: restart now.
    No,
    /// A turn runs, it waits for an answer, or one is about to start (a reply just went in, or
    /// the transcript was just written): wait for it to end.
    Turn,
    /// Its turn ended but subagents, background shells, MCP tasks or monitors it started still
    /// run (Claude Code says `done` meanwhile): wait for them.
    Work,
    /// Only a scheduled wake-up (`/loop`, a session cron) is pending, which never stops on its
    /// own. A `claude stop` loses a session-scoped cron; a plain `claude respawn` keeps it
    /// ([`super::refresh`]).
    Wake,
}

/// How long after a reply went in a session counts as starting a turn, whatever `claude agents`
/// says yet (it lags a moment behind the service).
const REPLY_SETTLE_MS: u64 = 15_000;
/// A transcript written this recently means the session is still at it.
const RECENT_WRITE_MS: u64 = 10_000;

/// When a reply last went to each session (by its lock key), for [`busy`].
static REPLIED: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Default::default);

/// Note that a reply was just delivered to session `key` (or queued for its restart).
pub fn note_reply(key: &str) {
    let now = crate::util::now_ms();
    let mut m = REPLIED.lock().unwrap_or_else(|p| p.into_inner());
    m.retain(|_, at| now.saturating_sub(*at) < REPLY_SETTLE_MS);
    m.insert(key.to_owned(), now);
}

/// Whether a reply went to one of these sessions so lately that its turn may not show yet.
pub fn replied_lately(keys: &[&str]) -> bool {
    replied_at_most(keys, crate::util::now_ms())
}

fn replied_at_most(keys: &[&str], now: u64) -> bool {
    let m = REPLIED.lock().unwrap_or_else(|p| p.into_inner());
    keys.iter().any(|k| {
        m.get(*k)
            .is_some_and(|at| now.saturating_sub(*at) < REPLY_SETTLE_MS)
    })
}

/// What a restart of the session in `row` (`running`: its process is alive) would cut off, from
/// the agent's own reading of its activity rather than Claude Code's `working`, which it also
/// says while the session only waits.
pub(super) fn busy(config_dir: &Path, row: &SessionInfo, running: bool, keys: &[&str]) -> Busy {
    use crate::fleet::proto::ActivityKind;
    // Before its process shows, and until one woken for a message has it: a start under way
    // would miss a change made now.
    if keys.iter().any(|k| super::lock::is_restarting(k)) {
        return Busy::Turn;
    }
    if !running {
        return Busy::No;
    }
    if row.state == SessionState::Blocked {
        return Busy::Turn;
    }
    let now = crate::util::now_ms();
    if replied_at_most(keys, now) {
        return Busy::Turn;
    }
    match row.activity.as_ref() {
        Some(a) if a.kind == ActivityKind::Active => return Busy::Turn,
        Some(a) if a.kind == ActivityKind::Background => return Busy::Work,
        Some(a) if a.wake_pending || a.kind == ActivityKind::Scheduled => return Busy::Wake,
        // Idle or stalled: nothing a restart would lose.
        Some(_) => return Busy::No,
        // No reading beyond the state (no job file): trust it.
        None if row.state == SessionState::Working => return Busy::Turn,
        None => {}
    }
    let written = super::state::read(config_dir, &row.job_id)
        .and_then(|j| j.transcript)
        .and_then(|t| std::fs::metadata(t).ok()?.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    if written.is_some_and(|t| now.saturating_sub(t) < RECENT_WRITE_MS) {
        return Busy::Turn;
    }
    Busy::No
}

const WAKE_REFUSAL: &str = "the session has a scheduled wake-up (/loop or a cron) that a restart \
     would lose; stop the loop first, or change the model in a terminal";

impl ClaudeCli {
    /// Change the model and/or effort session `session_id` runs on: a [`model_change`] value
    /// saying when it applies. `tune`: asked for by a session (`fleet_tune`), not the user:
    /// without a restart where the session can, and never over what the user chose.
    pub async fn set_model(
        &self,
        session_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
        tune: bool,
    ) -> Result<&'static str> {
        check(model, effort)?;
        let key = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let _turn = super::lock::wait(&key).await?;
        // Again with the lock: a move may have started while this waited its turn.
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let (row, running) = self.session_row(session_id).await?;
        let dir = self.resolved_config_dir();
        let sid = row.session_id.clone();
        let flags = own_flags(&dir, &row.job_id);
        // What still waits is kept, but for what this sets.
        let waiting = pending().get(&sid).filter(|p| p.error.is_none()).cloned();
        let mut all = waiting.unwrap_or_default().still_wanted(&flags);
        let users = |new: Option<&str>, w: &Option<Want>| {
            new.is_some() && w.as_ref().is_some_and(|w| w.by_user)
        };
        if tune && (users(model, &all.model) || users(effort, &all.effort)) {
            bail!("the user just picked another one for it, which applies once its work has ended");
        }
        if tune && row.pid.is_some_and(|p| tune::hooked(&dir, &row.job_id, p)) {
            tune::set(&dir, &row.job_id, model, effort)?;
            // What a session asked for before is older than this.
            all.model = all.model.filter(|_| model.is_none());
            all.effort = all.effort.filter(|_| effort.is_none());
            wait_for_end(&sid, all);
            tracing::info!(session = %sid, "model change goes out with the next request");
            return Ok(model_change::NEXT_REQUEST);
        }
        let want = |new: Option<&str>, old: Option<Want>, flag| match new {
            Some(v) => Some(Want {
                value: v.to_owned(),
                by_user: !tune,
                own: flag_value(&flags, flag),
            }),
            None => old,
        };
        let all = Pending {
            config_dir: dir.clone(),
            model: want(model, all.model, "--model"),
            effort: want(effort, all.effort, "--effort"),
            since: crate::util::now_ms(),
            ..Pending::default()
        };
        let mut now = match busy(&dir, &row, running, &[session_id, &key, &sid]) {
            Busy::Wake => bail!("{WAKE_REFUSAL}"),
            Busy::Turn | Busy::Work => false,
            Busy::No => true,
        };
        if tune && now && running {
            now = self.unattended(&row).await;
        }
        if !now {
            wait_for_end(&sid, all);
            tracing::info!(session = %sid, "model change waits for the session's work to end");
            return Ok(model_change::AFTER_TURN);
        }
        // A new choice replaces one still waiting, or one that failed.
        pending().remove(&sid);
        self.restart_on(&key, &row.job_id, running, &all).await?;
        tracing::info!(session = %sid, restarted = running, "model change applied");
        Ok(if running {
            model_change::APPLIED
        } else {
            model_change::NEXT_START
        })
    }

    /// Whether no terminal has the session open; not known: as if one had.
    async fn unattended(&self, row: &SessionInfo) -> bool {
        let dir = self.resolved_config_dir();
        super::peek::attached_known(&dir, &row.job_id, &row.session_id).await == Some(false)
    }

    /// Patch job `job`'s restart flags; a running one is stopped first and restarted after
    /// (also when the patch fails, so it is not left stopped). The restart carries on in the
    /// background after [`super::actions::RESTART_WAIT`], with session `key` marked as
    /// restarting ([`super::lock::restarting`]) until it ends, so a move's stop waits for it.
    async fn restart_on(
        &self,
        key: &str,
        job: &str,
        running: bool,
        change: &Pending,
    ) -> Result<()> {
        if !valid_job_id(job) {
            bail!("invalid job id");
        }
        if running {
            self.stop(job).await?;
        }
        let (dir, j) = (self.resolved_config_dir(), job.to_owned());
        let value = |w: &Option<Want>| w.as_ref().map(|w| w.value.clone());
        let (m, e) = (value(&change.model), value(&change.effort));
        let patched = tokio::task::spawn_blocking(move || {
            super::jobfiles::set_flags(&dir, &j, m.as_deref(), e.as_deref())?;
            // The flags say it now, also when they are what they were.
            tune::clear(&dir, &j, m.is_some(), e.is_some())
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r);
        if running {
            let (cli, j) = (self.clone(), job.to_owned());
            // Marked before the session's lock is let go.
            let marked = super::lock::restarting(key);
            let restart = tokio::spawn(async move {
                let _marked = marked;
                cli.respawn(&j).await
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

    /// Apply the pending changes of this profile's sessions in `sessions` whose work has ended
    /// (or which stopped), each in the background. One that fails is kept with its error; one
    /// that waited [`PENDING_KEPT_MS`] in vain fails.
    pub fn apply_pending<'a>(&self, sessions: impl IntoIterator<Item = &'a SessionInfo>) {
        {
            let mut map = pending();
            let now = crate::util::now_ms();
            for p in map.values_mut() {
                if p.error.is_none()
                    && !p.applying
                    && now.saturating_sub(p.since) >= PENDING_KEPT_MS
                {
                    p.error =
                        Some("the session stayed busy for a day, so the change was dropped".into());
                    p.failed_at = Some(SystemTime::now());
                }
            }
            // Failures are shown for a while, then go (also those of sessions that left).
            map.retain(|_, p| {
                p.failed_at
                    .is_none_or(|t| t.elapsed().unwrap_or_default() <= FAILED_KEPT)
            });
            if map.is_empty() {
                return;
            }
        }
        let dir = self.resolved_config_dir();
        let waiting: std::collections::HashSet<String> = pending()
            .iter()
            .filter(|(_, p)| p.config_dir == dir && p.error.is_none() && !p.applying)
            .filter(|(_, p)| crate::util::now_ms() >= p.not_before)
            .map(|(sid, _)| sid.clone())
            .collect();
        // Read outside the lock (it reads job files): those whose work has ended. A wake-up
        // never ends, so applying it says why it can't be done.
        let ready: Vec<&SessionInfo> = sessions
            .into_iter()
            .filter(|s| waiting.contains(&s.session_id))
            .filter(|s| {
                matches!(
                    busy(&dir, s, s.pid.is_some(), &[&s.session_id]),
                    Busy::No | Busy::Wake
                )
            })
            .collect();
        let due: Vec<(String, Pending)> = {
            let mut map = pending();
            ready
                .into_iter()
                .filter_map(|s| {
                    let p = map.get_mut(&s.session_id).filter(|p| !p.applying)?;
                    p.applying = true;
                    Some((s.session_id.clone(), p.clone()))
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
                        tracing::info!(session = %sid, "model change applied after the session's work");
                    }
                    // Busy again (a reply started a new turn), or open in a terminal: a later pass.
                    Ok(false) => {
                        cur.applying = false;
                        cur.not_before = crate::util::now_ms() + AGAIN_MS;
                    }
                    Err(e) => {
                        tracing::warn!(session = %sid, error = %format!("{e:#}"), "model change after the session's work failed");
                        cur.applying = false;
                        cur.error = Some(format!("{e:#}"));
                        cur.failed_at = Some(SystemTime::now());
                    }
                }
            });
        }
    }

    /// Apply `p` to the session; `false` when it is busy again (nothing done).
    async fn apply_one(&self, session_id: &str, p: &Pending) -> Result<bool> {
        let key = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let _turn = super::lock::wait(&key).await?;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let (row, running) = self.session_row(session_id).await?;
        let dir = self.resolved_config_dir();
        match busy(&dir, &row, running, &[session_id, &key]) {
            Busy::Turn | Busy::Work => return Ok(false),
            Busy::Wake => bail!("{WAKE_REFUSAL}"),
            Busy::No => {}
        }
        // As it is now: another change may have taken something out of it, or its place.
        let Some(p) = pending()
            .get(session_id)
            .filter(|c| c.since == p.since)
            .cloned()
        else {
            return Ok(true);
        };
        let p = p.still_wanted(&own_flags(&dir, &row.job_id));
        if p.wants().next().is_none() {
            return Ok(true);
        }
        // The user's own choice in a view doesn't wait for a terminal, a session's does.
        if running && p.wants().any(|w| !w.by_user) && !self.unattended(&row).await {
            return Ok(false);
        }
        self.restart_on(&key, &row.job_id, running, &p).await?;
        Ok(true)
    }
}

/// Keep `change` until the session's work has ended (nothing, when it wants nothing any more).
fn wait_for_end(session_id: &str, change: Pending) {
    let mut map = pending();
    if change.wants().next().is_none() {
        // One that failed stays shown.
        if map.get(session_id).is_some_and(|p| p.error.is_none()) {
            map.remove(session_id);
        }
        return;
    }
    map.insert(session_id.to_owned(), change);
}

/// The flags job `job` restarts with.
pub(super) fn own_flags(dir: &Path, job: &str) -> Vec<String> {
    super::state::read(dir, job)
        .map(|j| j.respawn_flags)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
