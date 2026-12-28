//! The model and effort `fleet_tune` set for a running session, without a restart: a file in the
//! session's job folder, which the pooltime plugin's hook reads before each model request of the
//! main conversation (`plugins/pooltime/hooks/tune.js`; the spike is in docs/spikes.md). The
//! file stays with the job, so a respawn or a wake-up keeps the choice. The session's own flags
//! are left alone: what it runs on when the hook can't.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::jobfiles::job_path;

const FILE: &str = "pooltime-tune.json";
/// Written by the hook when a session's process starts.
const READY: &str = "pooltime-tune.ready";
/// The hook may load before Claude Code notes that the process started, on a busy machine by more.
const READY_SLACK: Duration = Duration::from_secs(30);

/// What the session was set to; the hook takes out what the owner picked in the session since.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tune {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The model that gave no answer where the session's own did: the hook went back to that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

impl Tune {
    /// The model its requests go to, when that isn't the session's own.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref().filter(|_| !self.model_failed())
    }

    pub fn model_failed(&self) -> bool {
        self.model.is_some() && self.model == self.failed
    }
}

/// Job `job`'s [`Tune`] (an empty one when it has none).
pub fn read(config_dir: &Path, job: &str) -> Tune {
    job_path(config_dir, job)
        .and_then(|d| std::fs::read(d.join(FILE)).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Change job `job`'s [`Tune`]. An empty one is no file.
pub fn update(config_dir: &Path, job: &str, change: impl FnOnce(&mut Tune)) -> Result<()> {
    let file = job_path(config_dir, job)
        .context("invalid job id")?
        .join(FILE);
    let was = read(config_dir, job);
    let mut tune = was.clone();
    change(&mut tune);
    if tune.model.is_none() {
        tune.failed = None;
    }
    if tune == Tune::default() {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).context("clearing the session's tuned model")
            }
            _ => Ok(()),
        };
    }
    if tune != was {
        crate::fsutil::atomic_write(&file, &serde_json::to_vec(&tune)?, 0o600)
            .context("setting the session's model")?;
    }
    Ok(())
}

/// The [`Tune`] job `job` runs on (`pid`: its process, when it runs) and when that last changed;
/// `None` when it has none, or runs without the hook.
pub fn current(config_dir: &Path, job: &str, pid: Option<u32>) -> Option<(Tune, SystemTime)> {
    let changed = modified(&job_path(config_dir, job)?.join(FILE))?;
    let tune = read(config_dir, job);
    let runs = tune != Tune::default() && pid.is_none_or(|p| ready(config_dir, job, p));
    runs.then_some((tune, changed))
}

/// Whether process `pid` of job `job` loaded the hook: not one started before the plugin had it,
/// on a Claude Code without function hooks, or with the plugin off. An earlier process of the job
/// may have left the marker, so it must be from this one's start on.
pub fn ready(config_dir: &Path, job: &str, pid: u32) -> bool {
    let Some(marked) = job_path(config_dir, job).and_then(|d| modified(&d.join(READY))) else {
        return false;
    };
    started_at(config_dir, pid, job).is_some_and(|at| marked + READY_SLACK >= at)
}

fn modified(file: &Path) -> Option<SystemTime> {
    std::fs::metadata(file).ok()?.modified().ok()
}

/// When process `pid` took up job `job`, by Claude Code's own `sessions/<pid>.json`.
fn started_at(config_dir: &Path, pid: u32, job: &str) -> Option<SystemTime> {
    let v = super::refresh::process_record(config_dir, pid, job)?;
    let ms = v.get("startedAt").and_then(Value::as_u64)?;
    Some(UNIX_EPOCH + Duration::from_millis(ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        for name in [FILE, READY] {
            assert!(js.contains(&format!("\"{name}\"")), "{name}");
        }
    }

    #[test]
    fn a_tune_is_kept_merged_and_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path();
        assert!(update(cfg, "../x", |t| t.model = some("sonnet")).is_err());
        std::fs::create_dir_all(cfg.join("jobs/abc")).unwrap();
        let file = cfg.join("jobs/abc").join(FILE);
        assert_eq!(read(cfg, "abc"), Tune::default());
        update(cfg, "abc", |t| t.model = some("sonnet")).unwrap();
        update(cfg, "abc", |t| t.effort = some("low")).unwrap();
        // The names the hook reads.
        let v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(v, json!({"model": "sonnet", "effort": "low"}));
        assert_eq!(read(cfg, "abc").model(), Some("sonnet"));
        // What the hook writes when that model gave no answer.
        std::fs::write(
            &file,
            r#"{"model":"sonnet","effort":"low","failed":"sonnet"}"#,
        )
        .unwrap();
        assert!(read(cfg, "abc").model_failed());
        assert_eq!(read(cfg, "abc").model(), None);
        update(cfg, "abc", |t| t.model = None).unwrap();
        assert_eq!(
            read(cfg, "abc"),
            Tune {
                effort: some("low"),
                ..Tune::default()
            }
        );
        update(cfg, "abc", |t| t.effort = None).unwrap();
        assert!(!file.exists());
        // Half written, or another shape: none.
        for bad in ["{\"mod", "[]", "{\"model\": 3}"] {
            std::fs::write(&file, bad).unwrap();
            assert_eq!(read(cfg, "abc"), Tune::default(), "{bad}");
        }
    }

    #[test]
    fn only_a_process_that_loaded_the_hook_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path();
        std::fs::create_dir_all(cfg.join("jobs/abc")).unwrap();
        std::fs::create_dir_all(cfg.join("sessions")).unwrap();
        let started = |job: &str, at: SystemTime| {
            let ms = at.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
            let v = json!({"pid": 7, "jobId": job, "startedAt": ms});
            std::fs::write(cfg.join("sessions/7.json"), v.to_string()).unwrap();
        };
        let now = SystemTime::now();
        started("abc", now);
        assert!(!ready(cfg, "abc", 7), "no hook");
        std::fs::write(cfg.join("jobs/abc").join(READY), "1").unwrap();
        assert!(ready(cfg, "abc", 7));
        assert!(!ready(cfg, "abc", 8), "an unknown process");
        started("abc", now + Duration::from_secs(60));
        assert!(!ready(cfg, "abc", 7), "left by an earlier process");
        started("other", now);
        assert!(!ready(cfg, "abc", 7), "another job's process");
    }
}
