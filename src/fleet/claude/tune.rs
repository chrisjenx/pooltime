//! The model and effort `fleet_tune` sets for a session, without a restart: the pooltime plugin's
//! hook sends the main conversation's requests on them (`plugins/pooltime/hooks/tune.js`; the
//! spike is in docs/spikes.md). Only through that hook: a session whose process runs without it
//! is refused, and no session's own flags are touched.
//!
//! Two files in the session's job folder, each written by one side only: this side's says what
//! was set, when, by whom, and which flags the session had then; the hook's says which process it
//! runs in, what the session ran on before, when the owner last picked a model or an effort in
//! the session, and when what was set went unanswered. Both sides take what was set only while
//! nothing newer says otherwise ([`current`]). The files stay with the job, so a respawn or a
//! wake-up keeps the choice, and go along with a move ([`carry`]).

use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::jobfiles::job_path;
use super::model::{self, flag_value};
use super::state::JobState;
use super::ClaudeCli;
use crate::fleet::proto::{model_change, ModelEffort, Tuned};
use crate::util::now_ms;

const FILE: &str = "pooltime-tune.json";
const HOOK_FILE: &str = "pooltime-tune.hook.json";
/// How long what the owner picked can't be tuned over (ms). `HOLD` in tune.js is the same.
pub(super) const HOLD_MS: u64 = 10 * 60_000;
/// How long after its start a session without the hook may still be loading it (ms).
const STARTING_MS: u64 = 60_000;

const NO_HOOK: &str = "it has run since before pooltime could do this; start a new session on the \
     model you want";
const STARTING: &str = "its process has only just started, or runs without pooltime's plugin: try \
     again in a minute, else start a new session on the model you want";

/// One value that was set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Set {
    value: String,
    /// Unix milliseconds.
    at: u64,
    /// The session's own flag then: one that differs since is the owner's later pick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    own: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Tune {
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<Set>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<Set>,
    /// What the session ran on before.
    from: ModelEffort,
    by: String,
    /// When the owner last picked each in a view, which took back what was set.
    #[serde(skip_serializing_if = "Picked::is_none")]
    picked: Picked,
}

/// When the owner last picked each (unix ms).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Picked {
    model: u64,
    effort: u64,
}

impl Picked {
    fn is_none(&self) -> bool {
        *self == Picked::default()
    }
}

/// What the hook says.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Said {
    pid: u32,
    picked: Picked,
    failed: Option<Failed>,
    /// What the session runs on by itself; known once something was set.
    own: Option<ModelEffort>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(default)]
struct Failed {
    at: u64,
}

/// A file that is missing or can't be read counts as an empty one.
fn load<T: DeserializeOwned + Default>(config_dir: &Path, job: &str, file: &str) -> T {
    job_path(config_dir, job)
        .and_then(|d| std::fs::read(d.join(file)).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Whether the owner picked another `--model` or `--effort` since a session had `then`. Claude
/// Code adds a `--model` by itself to a session that had none, so that says nothing.
fn flag_changed(flag: &str, then: Option<&str>, now: &[String]) -> bool {
    !(flag == "--model" && then.is_none()) && flag_value(now, flag).as_deref() != then
}

/// Whether what was set `at` came before a pick, or within [`HOLD_MS`] of it.
fn within(picked: u64, at: u64) -> bool {
    picked > 0 && at <= picked + HOLD_MS
}

/// What a job's files say together.
struct Files {
    tune: Tune,
    said: Said,
    flags: Vec<String>,
}

impl Files {
    fn read(config_dir: &Path, job: &str, flags: &[String]) -> Files {
        Files {
            tune: load(config_dir, job, FILE),
            said: load(config_dir, job, HOOK_FILE),
            flags: flags.to_vec(),
        }
    }

    /// What was set and not picked over by the owner since. What was set within [`HOLD_MS`] of a
    /// pick crossed with it: this side didn't know of the pick yet.
    fn standing(&self) -> [Option<&Set>; 2] {
        let holds = |s: &&Set, flag, picked: u64| {
            !within(picked, s.at) && !flag_changed(flag, s.own.as_deref(), &self.flags)
        };
        let (t, picked) = (&self.tune, self.said.picked);
        [
            (t.model.as_ref()).filter(|s| holds(s, "--model", picked.model)),
            (t.effort.as_ref()).filter(|s| holds(s, "--effort", picked.effort)),
        ]
    }

    fn failed_at(&self) -> u64 {
        self.said.failed.map_or(0, |f| f.at)
    }

    /// What holds now: `effective` in tune.js is the same. When all of it went unanswered, that
    /// it did.
    fn tuned(&self) -> Option<Tuned> {
        let standing = self.standing();
        let answered = standing.map(|s| s.filter(|s| s.at > self.failed_at()));
        let failed = answered.iter().all(Option::is_none);
        let [model, effort] = if failed { standing } else { answered };
        let at = [model, effort].into_iter().flatten().map(|s| s.at).max()?;
        Some(Tuned {
            model: model.map(|s| s.value.clone()),
            effort: effort.map(|s| s.value.clone()),
            from: self.said.own.clone().unwrap_or(self.tune.from.clone()),
            by: self.tune.by.clone(),
            at,
            failed: failed.then(|| self.failed_at()),
        })
    }

    /// When the owner last picked each, in the session or in a view.
    fn picked(&self) -> Picked {
        let (hook, view) = (self.said.picked, self.tune.picked);
        Picked {
            model: hook.model.max(view.model),
            effort: hook.effort.max(view.effort),
        }
    }

    /// When the owner last picked one that nothing was set over since.
    fn pick_stands(&self) -> Option<u64> {
        let over = self
            .standing()
            .map(|s| s.is_some_and(|s| s.at > self.failed_at()));
        let picked = self.picked();
        let model = (!over[0]).then_some(picked.model);
        let effort = (!over[1]).then_some(picked.effort);
        model.max(effort).filter(|at| *at > 0)
    }

    /// Why nothing can be set at `now`: the owner picked a model or an effort less than
    /// [`HOLD_MS`] ago.
    fn held(&self, now: u64) -> Option<String> {
        let picked = self.picked();
        // One further ahead than that is from before the clock was set back.
        let fresh = |at: u64| at > 0 && now < at + HOLD_MS && at < now + HOLD_MS;
        let own = self.said.own.clone().unwrap_or_default().model;
        let model = flag_value(&self.flags, "--model").or(own);
        let effort = flag_value(&self.flags, "--effort");
        let what = pick_words(
            fresh(picked.model).then_some(model),
            fresh(picked.effort).then_some(effort),
        )?;
        let at = picked.model.max(picked.effort);
        Some(format!(
            "the user picked {what} themselves, which took effect {}: {LEAVE_IT}",
            ago(now.saturating_sub(at))
        ))
    }

    /// What came of earlier choices, for who sets a `model` and/or an `effort` now.
    fn earlier(&self, model: bool, effort: bool) -> Option<String> {
        let mut said = Vec::new();
        if let Some(t) = self.tuned().filter(|t| t.failed.is_some()) {
            said.push(format!(
                "What was set for it before ({}) went unanswered, so it had gone back to its own.",
                words(t.model.as_deref(), t.effort.as_deref())
            ));
        }
        let own = self.said.own.clone().unwrap_or_default();
        let (t, picks) = (&self.tune, self.picked());
        for (flag, set, picked, own, replaces) in [
            ("--model", &t.model, picks.model, own.model, model),
            ("--effort", &t.effort, picks.effort, own.effort, effort),
        ] {
            let since = set.as_ref().map_or(0, |s| s.at);
            let changed = set
                .as_ref()
                .is_some_and(|s| flag_changed(flag, s.own.as_deref(), &self.flags));
            if !within(picked, since) && !changed {
                continue;
            }
            let what = &flag[2..];
            // As picked, else as the hook knows it (`default` has no flag).
            let value = flag_value(&self.flags, flag).or(own).unwrap_or_default();
            let value = if value.is_empty() { "default" } else { &value };
            said.push(match replaces {
                true => {
                    format!(
                        "The user had picked its {what} ({value}) themselves: this replaces it."
                    )
                }
                false => format!("The user picked its {what} ({value}) themselves: that stays."),
            });
        }
        (!said.is_empty()).then(|| said.join(" "))
    }
}

const LEAVE_IT: &str = "leave it unless they ask for a change. fleet_tune can't change it for 10 \
     minutes after that";

/// `its model (opus) and its effort (max)`: what the owner picked, `Some(None)` for a default.
fn pick_words(model: Option<Option<String>>, effort: Option<Option<String>>) -> Option<String> {
    let said = |what, v: Option<Option<String>>| {
        v.map(|v| format!("its {what} ({})", v.as_deref().unwrap_or("default")))
    };
    let both: Vec<String> = [said("model", model), said("effort", effort)]
        .into_iter()
        .flatten()
        .collect();
    (!both.is_empty()).then(|| both.join(" and "))
}

/// `less than a minute ago`, `3 minutes ago`.
fn ago(ms: u64) -> String {
    match ms / 60_000 {
        0 => "less than a minute ago".into(),
        1 => "a minute ago".into(),
        m if m < 120 => format!("{m} minutes ago"),
        m => format!("{} hours ago", m / 60),
    }
}

/// `sonnet at low effort`.
pub fn words(model: Option<&str>, effort: Option<&str>) -> String {
    match (model, effort) {
        (Some(m), Some(e)) => format!("{m} at {e} effort"),
        (Some(m), None) => m.to_owned(),
        (None, e) => format!("{} effort", e.unwrap_or("its own")),
    }
}

/// What was set for job `job`, which has `flags` and runs as process `pid` (or not at all):
/// nothing while it runs without the hook.
pub fn current(config_dir: &Path, job: &str, flags: &[String], pid: Option<u32>) -> Option<Tuned> {
    if pid.is_some_and(|p| !hooked(config_dir, job, p)) {
        return None;
    }
    Files::read(config_dir, job, flags).tuned()
}

/// When the owner last picked a model or an effort for job `job`, which has `flags`, while that stands.
pub fn pick(config_dir: &Path, job: &str, flags: &[String]) -> Option<u64> {
    Files::read(config_dir, job, flags).pick_stands()
}

/// Whether process `pid` of job `job` loaded the hook: not one started before the plugin had it,
/// on a Claude Code without function hooks, or with the plugin off.
fn hooked(config_dir: &Path, job: &str, pid: u32) -> bool {
    load::<Said>(config_dir, job, HOOK_FILE).pid == pid
}

/// Whether a process of job `job` ever loaded the hook.
fn was_hooked(config_dir: &Path, job: &str) -> bool {
    job_path(config_dir, job).is_some_and(|d| d.join(HOOK_FILE).is_file())
}

/// The model job `job` runs on by itself, where something was set over it: its last answer may
/// name another. Without the hook's note, what this side saw when it was set.
pub fn own_model(config_dir: &Path, job: &str) -> Option<String> {
    let said: Said = load(config_dir, job, HOOK_FILE);
    let tune: Tune = load(config_dir, job, FILE);
    said.own
        .and_then(|o| o.model)
        .or(tune.model.and(tune.from.model))
        .filter(|m| !m.is_empty())
}

/// Set the model and/or effort of job `state` (`None` keeps); what came of earlier choices. Refused
/// for [`HOLD_MS`] after the owner's own pick.
fn set(
    config_dir: &Path,
    job: &str,
    state: &JobState,
    model: Option<&str>,
    effort: Option<&str>,
    by: &str,
) -> Result<Option<String>> {
    let mut files = Files::read(config_dir, job, &state.respawn_flags);
    if files.held(now_ms()).is_some() {
        // Picked after `state` was read, maybe: the flag is there before the hook's note.
        if let Some(s) = super::state::read(config_dir, job) {
            files.flags = s.respawn_flags;
        }
        bail!("{}", files.held(now_ms()).unwrap_or_default());
    }
    let new = |value: Option<&str>, flag, picked: u64| {
        value.map(|v| Set {
            value: v.to_owned(),
            // Later than what it is to win over, also when the clock was set back.
            at: now_ms().max((picked + HOLD_MS).max(files.failed_at()) + 1),
            own: match flag {
                "--model" => model::model_flag(&files.flags),
                f => flag_value(&files.flags, f),
            },
        })
    };
    let picked = files.picked();
    let model_set = new(model, "--model", picked.model);
    let effort_set = new(effort, "--effort", picked.effort);
    // Before the first of them, the last answer is still on the session's own.
    let from = files.said.own.clone().unwrap_or_else(|| {
        if files.tune.model.is_some() || files.tune.effort.is_some() {
            return files.tune.from.clone();
        }
        let last = state.transcript.as_deref().map(model::last_answer);
        let last = last.unwrap_or_default();
        ModelEffort {
            model: model::model_flag(&files.flags).or(last.model),
            effort: flag_value(&files.flags, "--effort").or(last.effort),
        }
    });
    let note = files.earlier(model.is_some(), effort.is_some());
    change(config_dir, job, |t| {
        t.model = model_set.or(t.model.take());
        t.effort = effort_set.or(t.effort.take());
        t.from = from;
        t.by = by.to_owned();
    })?;
    Ok(note)
}

/// The owner picked a model and/or an effort for job `job` in a view: its flags say it now.
pub fn picked(config_dir: &Path, job: &str, model: bool, effort: bool) -> Result<()> {
    change(config_dir, job, |t| {
        let now = now_ms();
        if model {
            (t.model, t.picked.model) = (None, now);
        }
        if effort {
            (t.effort, t.picked.effort) = (None, now);
        }
    })
}

fn change(config_dir: &Path, job: &str, f: impl FnOnce(&mut Tune)) -> Result<()> {
    let mut tune: Tune = load(config_dir, job, FILE);
    f(&mut tune);
    let file = job_path(config_dir, job)
        .context("invalid job id")?
        .join(FILE);
    crate::fsutil::atomic_write(&file, &serde_json::to_vec(&tune)?, 0o600)
        .context("setting the session's model")
}

/// Both files of a job, for the machine it moves to ([`carry`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carried {
    pub tune: Value,
    pub hook: Value,
}

/// What a move takes along of job `job`; `None` when nothing was ever set for it or picked in it.
pub fn carry(config_dir: &Path, job: &str) -> Option<Carried> {
    let tune: Value = load(config_dir, job, FILE);
    let mut hook: Value = load(config_dir, job, HOOK_FILE);
    if let Some(h) = hook.as_object_mut() {
        h.remove("pid");
    }
    let is_picked = hook.get("picked").is_some();
    (tune.is_object() || is_picked).then_some(Carried { tune, hook })
}

/// Put what a move brought into the folder of job `job`, before its process starts there; without
/// any, take out what an earlier stay left.
pub fn restore(config_dir: &Path, job: &str, carried: Option<&Carried>) -> Result<()> {
    let dir = job_path(config_dir, job).context("invalid job id")?;
    let Some(c) = carried else {
        for f in [FILE, HOOK_FILE] {
            match std::fs::remove_file(dir.join(f)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        return Ok(());
    };
    std::fs::create_dir_all(&dir)?;
    for (f, v) in [(FILE, &c.tune), (HOOK_FILE, &c.hook)] {
        let v = if v.is_object() {
            v
        } else {
            &Value::Object(Default::default())
        };
        crate::fsutil::atomic_write(&dir.join(f), &serde_json::to_vec(v)?, 0o600)?;
    }
    Ok(())
}

/// Whether the job folder `dir` holds nothing but what [`restore`] put there: no job was started
/// in it.
pub fn alone_in(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let names: Vec<_> = entries.flatten().map(|e| e.file_name()).collect();
    !names.is_empty() && names.iter().all(|n| n == FILE || n == HOOK_FILE)
}

impl ClaudeCli {
    /// Send the requests of session `session_id` on `model` and/or `effort` from the next one on,
    /// as `by` asks: a [`model_change`] value saying when it applies, and what came of earlier
    /// choices. Refused where the hook can't do it, or the owner's own choice still waits.
    pub async fn tune(
        &self,
        session_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
        by: &str,
    ) -> Result<(&'static str, Option<String>)> {
        model::check(model, effort)?;
        if [model, effort].contains(&Some("default")) {
            bail!("name a model or an effort level");
        }
        let key = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let _turn = super::lock::wait(&key).await?;
        // Again with the lock: a move may have started while this waited its turn.
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let (row, _) = self.session_row(session_id).await?;
        let (dir, job) = (self.resolved_config_dir(), row.job_id.clone());
        let hooked = match row.pid {
            Some(p) => hooked(&dir, &job, p),
            None => was_hooked(&dir, &job),
        };
        if !hooked {
            let started = row.started_at.or(row.created_at).unwrap_or(0);
            let new = now_ms().saturating_sub(started) < STARTING_MS;
            let known = row.pid.is_some() && was_hooked(&dir, &job);
            if new || known || super::lock::is_restarting(&key) {
                bail!("{STARTING}");
            }
            bail!("{NO_HOOK}");
        }
        let state = super::state::read(&dir, &job).context("its job file can't be read")?;
        if flag_value(&state.respawn_flags, "--model").as_deref() == Some("opusplan") {
            bail!(
                "it runs on opusplan, which changes the model by itself; start a new session on \
                 the model you want"
            );
        }
        // However long ago: it was never in force.
        if let Some(p) = model::waiting(&row.session_id) {
            let named = |v: Option<String>| v.map(|v| Some(v).filter(|v| v != "default"));
            let what = pick_words(named(p.model), named(p.effort)).unwrap_or_default();
            bail!(
                "the user picked {what} themselves {}, which applies once its work has ended: \
                 {LEAVE_IT}",
                ago(now_ms().saturating_sub(p.since))
            );
        }
        let (m, e, b) = (
            model.map(str::to_owned),
            effort.map(str::to_owned),
            by.to_owned(),
        );
        let note = tokio::task::spawn_blocking(move || {
            set(&dir, &job, &state, m.as_deref(), e.as_deref(), &b)
        })
        .await??;
        tracing::info!(
            session = %row.session_id,
            model = model.unwrap_or("unchanged"),
            effort = effort.unwrap_or("unchanged"),
            %by,
            "a session's model was changed by fleet_tune"
        );
        let when = match row.pid {
            Some(_) => model_change::NEXT_REQUEST,
            None => model_change::NEXT_START,
        };
        Ok((when, note))
    }
}

#[cfg(test)]
mod tests;
