//! The model and effort `fleet_tune` set for a running session, without a restart: the pooltime
//! plugin's hook sends the main conversation's requests on them
//! (`plugins/pooltime/hooks/tune.js`; the spike is in docs/spikes.md). Two files in the session's
//! job folder, each written by one side only: this side's says what was set, when, and which flags
//! the session had then; the hook's says which process it runs in, when the owner last picked a
//! model or an effort in the session, and a model that doesn't answer. Both sides take what was
//! set only while nothing newer says otherwise ([`effective`]).
//!
//! The files stay with the job, so a respawn or a wake-up keeps the choice. The session's own
//! flags are left alone.

use std::path::Path;

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::jobfiles::job_path;
use super::model::{flag_value, own_flags};

const FILE: &str = "pooltime-tune.json";
const HOOK_FILE: &str = "pooltime-tune.hook.json";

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
}

/// What the hook says.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Said {
    pid: u32,
    picked: Picked,
    failed: Option<Failed>,
}

/// When the owner last picked each in the session (unix ms).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Picked {
    model: u64,
    effort: u64,
}

/// A model that gave no answer where the session's own did.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Failed {
    pub model: String,
    pub at: u64,
}

/// What a session's requests go out on, where that isn't its own choice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tuned {
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The model that was set last doesn't answer: the session is back on its own.
    pub failed: Option<Failed>,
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
pub fn flag_changed(flag: &str, then: Option<&str>, now: &[String]) -> bool {
    !(flag == "--model" && then.is_none()) && flag_value(now, flag).as_deref() != then
}

/// What `fleet_tune` set for job `job` and still holds: `tuned` in tune.js is the same.
pub fn effective(config_dir: &Path, job: &str) -> Tuned {
    let tune: Tune = load(config_dir, job, FILE);
    if tune == Tune::default() {
        return Tuned::default();
    }
    let said: Said = load(config_dir, job, HOOK_FILE);
    let flags = own_flags(config_dir, job);
    let holds =
        |s: &Set, flag, picked| s.at > picked && !flag_changed(flag, s.own.as_deref(), &flags);
    let model = tune
        .model
        .filter(|s| holds(s, "--model", said.picked.model));
    let effort = tune
        .effort
        .filter(|s| holds(s, "--effort", said.picked.effort));
    let failed = said.failed.filter(|f| {
        model
            .as_ref()
            .is_some_and(|s| s.value == f.model && f.at >= s.at)
    });
    Tuned {
        model: model.map(|s| s.value).filter(|_| failed.is_none()),
        effort: effort.map(|s| s.value),
        failed,
    }
}

/// [`effective`] for a job that runs as process `pid`, or not at all: nothing while it runs
/// without the hook.
pub fn current(config_dir: &Path, job: &str, pid: Option<u32>) -> Tuned {
    if pid.is_some_and(|p| !hooked(config_dir, job, p)) {
        return Tuned::default();
    }
    effective(config_dir, job)
}

/// Whether process `pid` of job `job` loaded the hook: not one started before the plugin had it,
/// on a Claude Code without function hooks, or with the plugin off.
pub fn hooked(config_dir: &Path, job: &str, pid: u32) -> bool {
    load::<Said>(config_dir, job, HOOK_FILE).pid == pid
}

/// Set job `job`'s model and/or effort from now on (`None` keeps).
pub fn set(config_dir: &Path, job: &str, model: Option<&str>, effort: Option<&str>) -> Result<()> {
    let flags = own_flags(config_dir, job);
    let said: Said = load(config_dir, job, HOOK_FILE);
    let new = |value: Option<&str>, flag, picked: u64| {
        value.map(|v| Set {
            value: v.to_owned(),
            // Later than what it is to win over, also when the clock was set back.
            at: crate::util::now_ms().max(picked + 1),
            own: flag_value(&flags, flag),
        })
    };
    let failed = said.failed.map_or(0, |f| f.at);
    let model = new(model, "--model", said.picked.model.max(failed));
    let effort = new(effort, "--effort", said.picked.effort);
    change(config_dir, job, |t| {
        t.model = model.or(t.model.take());
        t.effort = effort.or(t.effort.take());
    })
}

/// Take back what was set for job `job`: its flags say it now.
pub fn clear(config_dir: &Path, job: &str, model: bool, effort: bool) -> Result<()> {
    change(config_dir, job, |t| {
        t.model = t.model.take().filter(|_| !model);
        t.effort = t.effort.take().filter(|_| !effort);
    })
}

fn change(config_dir: &Path, job: &str, f: impl FnOnce(&mut Tune)) -> Result<()> {
    let was: Tune = load(config_dir, job, FILE);
    let mut tune = was.clone();
    f(&mut tune);
    if tune == was {
        return Ok(());
    }
    let file = job_path(config_dir, job)
        .context("invalid job id")?
        .join(FILE);
    crate::fsutil::atomic_write(&file, &serde_json::to_vec(&tune)?, 0o600)
        .context("setting the session's model")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// A job `abc` with `flags`.
    fn job(flags: Value) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("jobs/abc")).unwrap();
        put(&dir, "state.json", json!({ "respawnFlags": flags }));
        dir
    }

    fn put(dir: &tempfile::TempDir, file: &str, v: Value) {
        std::fs::write(dir.path().join("jobs/abc").join(file), v.to_string()).unwrap();
    }

    fn tuned(dir: &tempfile::TempDir) -> (Option<String>, Option<String>) {
        let t = effective(dir.path(), "abc");
        (t.model, t.effort)
    }

    fn some(s: &str) -> Option<String> {
        Some(s.to_owned())
    }

    /// The hook itself is tested with `claude plugin test plugins/pooltime`.
    #[test]
    fn the_plugin_loads_a_hook_that_uses_these_files() {
        let hooks = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/pooltime/hooks");
        let v: Value =
            serde_json::from_slice(&std::fs::read(hooks.join("hooks.json")).unwrap()).unwrap();
        assert_eq!(v["modules"], json!(["./tune.js"]));
        let js = std::fs::read_to_string(hooks.join("tune.js")).unwrap();
        for name in [FILE, HOOK_FILE] {
            assert!(js.contains(&format!("\"{name}\"")), "{name}");
        }
    }

    #[test]
    fn what_was_set_is_kept_merged_and_taken_back() {
        let dir = job(json!(["--model", "opus"]));
        let cfg = dir.path();
        assert!(set(cfg, "../x", Some("sonnet"), None).is_err());
        assert_eq!(effective(cfg, "abc"), Tuned::default());
        set(cfg, "abc", Some("sonnet"), None).unwrap();
        set(cfg, "abc", None, Some("low")).unwrap();
        assert_eq!(tuned(&dir), (some("sonnet"), some("low")));
        // As the hook reads it.
        let v: Value =
            serde_json::from_slice(&std::fs::read(cfg.join("jobs/abc").join(FILE)).unwrap())
                .unwrap();
        assert_eq!(v["model"]["value"], "sonnet");
        assert_eq!(v["model"]["own"], "opus");
        assert!(v["model"]["at"].as_u64().unwrap() > 1_700_000_000_000);
        assert_eq!(v["effort"]["value"], "low");
        assert!(v["effort"].get("own").is_none());
        clear(cfg, "abc", true, false).unwrap();
        assert_eq!(tuned(&dir), (None, some("low")));
        for bad in ["{\"mod", "[]", "{\"model\": 3}"] {
            std::fs::write(cfg.join("jobs/abc").join(FILE), bad).unwrap();
            assert_eq!(effective(cfg, "abc"), Tuned::default(), "{bad}");
        }
    }

    #[test]
    fn a_later_pick_wins_and_a_still_later_tune_wins_over_that() {
        let dir = job(json!(["--model", "opus", "--effort=high"]));
        let cfg = dir.path();
        let both = || set(cfg, "abc", Some("sonnet"), Some("low")).unwrap();
        both();
        // Picked in the session, as the hook notes it; its clock may be ahead.
        let later = crate::util::now_ms() + 60_000;
        put(
            &dir,
            HOOK_FILE,
            json!({"pid": 7, "picked": {"model": later}}),
        );
        assert_eq!(tuned(&dir), (None, some("low")));
        both();
        assert_eq!(tuned(&dir), (some("sonnet"), some("low")));
        // Picked while the hook was off: only the flags tell.
        put(
            &dir,
            "state.json",
            json!({"respawnFlags": ["--model", "opus", "--effort", "max"]}),
        );
        assert_eq!(tuned(&dir), (some("sonnet"), None));
        put(
            &dir,
            "state.json",
            json!({"respawnFlags": ["--model", "fable", "--effort", "high"]}),
        );
        assert_eq!(tuned(&dir), (None, some("low")));
    }

    #[test]
    fn a_model_that_claude_code_adds_is_no_pick() {
        let dir = job(json!([]));
        set(dir.path(), "abc", Some("sonnet"), Some("low")).unwrap();
        put(
            &dir,
            "state.json",
            json!({"respawnFlags": ["--model", "opus", "--effort", "max"]}),
        );
        assert_eq!(tuned(&dir), (some("sonnet"), None));
    }

    #[test]
    fn a_model_that_does_not_answer_is_left_until_it_is_set_again() {
        let dir = job(json!([]));
        set(dir.path(), "abc", Some("sonnet"), Some("low")).unwrap();
        let failed = |model: &str| {
            let at = crate::util::now_ms() + 60_000;
            put(
                &dir,
                HOOK_FILE,
                json!({"pid": 7, "failed": {"model": model, "at": at}}),
            );
        };
        failed("haiku");
        assert_eq!(tuned(&dir), (some("sonnet"), some("low")));
        failed("sonnet");
        assert_eq!(tuned(&dir), (None, some("low")));
        assert!(effective(dir.path(), "abc").failed.is_some());
        set(dir.path(), "abc", Some("sonnet"), None).unwrap();
        assert_eq!(tuned(&dir), (some("sonnet"), some("low")));
    }

    #[test]
    fn only_the_process_that_loaded_the_hook_runs_on_it() {
        let dir = job(json!([]));
        let cfg = dir.path();
        set(cfg, "abc", Some("sonnet"), None).unwrap();
        let on = |pid| current(cfg, "abc", pid).model;
        assert_eq!(on(None), some("sonnet"), "stopped: from its next start");
        assert_eq!(on(Some(7)), None, "no hook");
        put(&dir, HOOK_FILE, json!({"pid": 7}));
        assert_eq!(on(Some(7)), some("sonnet"));
        assert_eq!(on(Some(8)), None, "a later process without it");
    }
}
