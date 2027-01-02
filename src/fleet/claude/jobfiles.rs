//! Edits to Claude Code's per-job files under `jobs/<id>/`. Internal and unstable, and the
//! session's own process rewrites them, so each edit is a guarded read-modify-write that keeps
//! every field it does not own and refuses a file it cannot understand.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};

use crate::fleet::proto::FOLDER_GONE;
use crate::fsutil::{guarded_patch, Busy, Patch, WriteOutcome};

const RETRIES: u8 = 5;
/// Mode for a sidecar that does not exist yet; an existing file keeps its own.
const NEW_FILE_MODE: u32 = 0o644;

/// A job id Claude Code would write: ASCII letters, digits, `-` and `_`, starting with a letter
/// or digit, so it can never leave `jobs/`.
pub fn valid_job_id(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `jobs/<id>` under `config_dir`, or `None` for an invalid id. Never checks that it exists.
pub fn job_path(config_dir: &Path, job_id: &str) -> Option<PathBuf> {
    valid_job_id(job_id).then(|| config_dir.join("jobs").join(job_id))
}

/// The job's directory, which must already exist: nothing here creates a job.
fn job_dir(config_dir: &Path, job_id: &str) -> Result<PathBuf> {
    let Some(dir) = job_path(config_dir, job_id) else {
        bail!("invalid job id");
    };
    if !dir.is_dir() {
        bail!(
            "job {job_id} has no directory under {}",
            config_dir.display()
        );
    }
    Ok(dir)
}

fn finish(outcome: WriteOutcome, file: &Path) -> Result<()> {
    match outcome {
        WriteOutcome::GaveUp => bail!("{} kept changing; try again", file.display()),
        WriteOutcome::Written | WriteOutcome::Unchanged => Ok(()),
    }
}

/// Apply `edit` to `state.json`'s top-level object. A missing file or one that is not a JSON
/// object is an error and is left as it is.
fn patch_state(
    config_dir: &Path,
    job_id: &str,
    mut edit: impl FnMut(&mut Map<String, Value>),
) -> Result<()> {
    patch_state_if(config_dir, job_id, |obj| {
        edit(obj);
        true
    })
    .map(drop)
}

/// [`patch_state`], where `edit` says whether it changed anything; the file is left untouched
/// (not even its mtime) when it didn't. Whether it was written.
fn patch_state_if(
    config_dir: &Path,
    job_id: &str,
    mut edit: impl FnMut(&mut Map<String, Value>) -> bool,
) -> Result<bool> {
    let file = job_dir(config_dir, job_id)?.join("state.json");
    let outcome = guarded_patch(&file, NEW_FILE_MODE, RETRIES, Busy::WRITE, |current| {
        let Some(bytes) = current else {
            bail!("{} does not exist", file.display());
        };
        let mut v: Value = serde_json::from_slice(bytes)
            .with_context(|| format!("{} is not JSON", file.display()))?;
        let Some(obj) = v.as_object_mut() else {
            bail!("{} is not a JSON object", file.display());
        };
        if !edit(obj) {
            return Ok(Patch::Unchanged);
        }
        let mut out = serde_json::to_vec_pretty(&v)?;
        out.push(b'\n');
        Ok(Patch::Write(out))
    })?;
    finish(outcome, &file)?;
    Ok(outcome == WriteOutcome::Written)
}

/// Rename the session the way Claude Code's own rename does: `name`, with `nameSource: "user"`.
pub fn rename(config_dir: &Path, job_id: &str, name: &str) -> Result<()> {
    patch_state(config_dir, job_id, |obj| {
        obj.insert("name".into(), Value::String(name.to_owned()));
        obj.insert("nameSource".into(), Value::String("user".into()));
    })
}

/// Make the stopped job forget the worktree Claude Code made for it (`worktreePath` and
/// `worktreeBranch`), so that `claude rm` removes the job alone: it would delete the folder too,
/// git-ignored files and all.
pub fn forget_worktree(config_dir: &Path, job_id: &str) -> Result<()> {
    patch_state_if(config_dir, job_id, |obj| {
        let path = obj.remove("worktreePath");
        let branch = obj.remove("worktreeBranch");
        path.is_some() || branch.is_some()
    })
    .map(drop)
}

/// Make a job that has no process able to start again when the folder Claude Code recorded for it is
/// gone: Claude Code refuses that, though the conversation is whole. A removed worktree
/// (`<project>/.claude/worktrees/<name>`, which a moved session is recorded in, and removes once its
/// work is done) gives way to the project's folder, and a folder gone from a worktree that is there to
/// that worktree: that is recorded, and returned. Any other folder
/// is an error that says what to do. `None`: nothing stands in the way, as far as can be told.
pub fn leave_gone_folder(config_dir: &Path, job_id: &str) -> Result<Option<PathBuf>> {
    let recorded = super::state::read(config_dir, job_id).and_then(|s| s.cwd);
    let Some(cwd) = recorded.filter(|c| is_gone(Path::new(c))) else {
        return Ok(None);
    };
    let Some(project) = project_left(&cwd) else {
        bail!(
            "{FOLDER_GONE}. Make it again on the session's machine, then try again: mkdir -p {}",
            crate::util::shell_quote(&cwd)
        );
    };
    patch_state_if(config_dir, job_id, |obj| {
        if obj.get("cwd").and_then(Value::as_str) != Some(cwd.as_str()) {
            return false;
        }
        for key in ["cwd", "originCwd"] {
            let at = obj.get(key).and_then(Value::as_str);
            if at.is_some_and(|at| is_gone(Path::new(at))) {
                obj.insert(key.into(), Value::String(project.to_owned()));
            }
        }
        true
    })?;
    Ok(Some(project.into()))
}

/// Where a job recorded in `cwd` starts: there, or in its project's folder once that worktree is gone
/// ([`leave_gone_folder`]). `None`: nowhere.
pub(crate) fn starts_in(cwd: &str) -> Option<&str> {
    match Path::new(cwd).is_dir() {
        true => Some(cwd),
        false => project_left(cwd),
    }
}

/// Where worktrees are, in the folder they were made in.
const TREES: &str = "/.claude/worktrees/";

/// Whether a job that was in `cwd` and goes on in `at` ([`starts_in`]) may be among others there: always,
/// but where `at` is its own worktree, of which only a folder is gone.
pub(crate) fn left_worktree(cwd: &str, at: &str) -> bool {
    let tree = at
        .rsplit_once(TREES)
        .is_some_and(|(_, name)| !name.is_empty() && !name.contains('/'));
    // Not in one that was made in that.
    let inside = Path::new(cwd)
        .strip_prefix(at)
        .is_ok_and(|rest| !format!("/{}", rest.display()).contains(TREES));
    !(tree && inside)
}

/// Whether nothing is at `folder`. One that can't be looked at (no permission) is not known gone.
pub(crate) fn is_gone(folder: &Path) -> bool {
    folder.is_absolute()
        && std::fs::metadata(folder).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// The nearest folder still there that `cwd` belongs to: its worktree, where only a folder in that is
/// gone, or else what the worktree was made in, which can itself be another worktree.
fn project_left(cwd: &str) -> Option<&str> {
    let mut at = cwd;
    while let Some((project, inside)) = at.rsplit_once(TREES) {
        let name = inside.split('/').next().unwrap_or_default();
        let tree = &cwd[..project.len() + TREES.len() + name.len()];
        if !name.is_empty() && Path::new(tree).is_dir() {
            return Some(tree);
        }
        if Path::new(project).is_dir() {
            return Some(project);
        }
        at = project;
    }
    None
}

/// Give the session the colour `/color NAME` would (`color` in `state.json`, which the agent
/// view tints the name with and the session's prompt bar uses), unless it already has one: a
/// colour the user picked is never replaced. Whether it was written.
pub fn set_color_if_unset(config_dir: &Path, job_id: &str, color: &str) -> Result<bool> {
    patch_state_if(config_dir, job_id, |obj| {
        let has = obj
            .get("color")
            .and_then(Value::as_str)
            .is_some_and(|c| !c.is_empty() && c != "default");
        if !has {
            obj.insert("color".into(), Value::String(color.to_owned()));
        }
        !has
    })
}

/// Queue `text` as the session's next prompt (`queuedPrompt`), which Claude Code sends when the
/// session next starts. Text already queued is kept, with `text` on a new line after it.
pub fn queue_prompt(config_dir: &Path, job_id: &str, text: &str) -> Result<()> {
    patch_state(config_dir, job_id, |obj| {
        let queued = match obj.get("queuedPrompt").and_then(Value::as_str) {
            Some(old) if old == text || old.ends_with(&format!("\n{text}")) => old.to_owned(),
            Some(old) if !old.is_empty() => format!("{old}\n{text}"),
            _ => text.to_owned(),
        };
        obj.insert("queuedPrompt".into(), Value::String(queued));
    })
}

/// Set the session's restart flags (`respawnFlags`) for `--model` and `--effort`: `Some(v)` puts
/// `--flag v` in place of every form of the flag already there, `None` leaves it. `Some("default")`
/// removes `--effort` (the profile's setting applies again), but writes the profile's model, or
/// `default` for Claude Code's: a session without a `--model` starts on the model of its last
/// answer. Every other flag is kept in order.
pub fn set_flags(
    config_dir: &Path,
    job_id: &str,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<()> {
    let settings = config_dir.join("settings.json");
    let model = model.map(|m| match m {
        "default" => crate::fleet::agent::profiles::default_model(&settings)
            .filter(|m| super::actions::valid_model(m))
            .unwrap_or_else(|| m.to_owned()),
        m => m.to_owned(),
    });
    patch_state(config_dir, job_id, |obj| {
        let mut flags: Vec<Value> = obj
            .get("respawnFlags")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(m) = &model {
            // What an earlier `default` was written out from: it would win.
            flags = super::model::with_flag(flags, "--launch-model-request", None);
            flags = super::model::with_flag(flags, "--model", Some(m));
        }
        if let Some(e) = effort {
            flags = super::model::with_flag(flags, "--effort", (e != "default").then_some(e));
        }
        obj.insert("respawnFlags".into(), Value::Array(flags));
    })
}

/// Add [`super::actions::APPROVE_PROJECT_MCP`] to the session's restart flags, unless they have a
/// `--settings` of their own already (it stays as given). Whether it was written.
pub fn approve_project_mcp(config_dir: &Path, job_id: &str) -> Result<bool> {
    patch_state_if(config_dir, job_id, |obj| {
        let mut flags = obj
            .get("respawnFlags")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let has = flags
            .iter()
            .filter_map(Value::as_str)
            .any(|f| f == "--settings" || f.starts_with("--settings="));
        if !has {
            flags.push(super::actions::APPROVE_PROJECT_MCP.into());
            obj.insert("respawnFlags".into(), Value::Array(flags));
        }
        !has
    })
}

/// Give the session's restart flags those of one that can only read, or take them away
/// ([`super::read_only`]).
pub fn set_read_only(config_dir: &Path, job_id: &str, only: Option<&[String]>) -> Result<()> {
    patch_state(config_dir, job_id, |obj| {
        let flags = obj.get("respawnFlags").and_then(Value::as_array).cloned();
        let flags = super::read_only::changed(flags.unwrap_or_default(), only);
        obj.insert("respawnFlags".into(), Value::Array(flags));
    })
}

/// pooltime's file in `jobs/<id>/` of a session that can only read: the flags that make it so. They hold
/// whatever becomes of those in `state.json`, which Claude Code rewrites. It goes with the job.
pub(super) const READ_ONLY: &str = "pooltime-read-only.json";

/// Note that job `job_id` can only read, with the flags `only`; without them, that it no longer is so.
pub fn note_read_only(config_dir: &Path, job_id: &str, only: Option<&[String]>) -> Result<()> {
    let file = job_path(config_dir, job_id).context("invalid job id")?;
    let file = file.join(READ_ONLY);
    let clear = || match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    let is_link = || std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_symlink());
    let done = match only {
        None => clear(),
        // Not through a link, to where that leads.
        Some(_) if is_link() => clear(),
        Some(_) => Ok(()),
    };
    let write = |only| crate::fsutil::atomic_write(&file, &serde_json::to_vec(only)?, 0o600);
    done.and_then(|()| only.map_or(Ok(()), write))
        .with_context(|| format!("noting in {} what the session can do", file.display()))
}

/// The flags that [`note_read_only`] noted; `None`: there is no note, so the session isn't to be held to
/// reading. An error is always of a note that is there: nothing else that goes wrong may hold a session.
pub fn noted_read_only(config_dir: &Path, job_id: &str) -> Result<Option<Vec<String>>> {
    let file = job_path(config_dir, job_id).map(|d| d.join(READ_ONLY));
    let Some(file) = file.filter(|f| std::fs::symlink_metadata(f).is_ok()) else {
        return Ok(None);
    };
    let text = match crate::fsutil::read_own_file(&file) {
        // Let work just now.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        text => text.map_err(anyhow::Error::from),
    };
    text.and_then(|t| Ok(serde_json::from_str(&t)?))
        .map(Some)
        .with_context(|| {
            format!(
                "the session may only read, by {}, and how can't be read there",
                file.display()
            )
        })
}

/// Write `stateOrder`, the millisecond stamp Claude Code sorts a session by (highest first).
pub fn set_order(config_dir: &Path, job_id: &str, order: u64) -> Result<()> {
    let file = job_dir(config_dir, job_id)?.join("stateOrder");
    let outcome = guarded_patch(&file, NEW_FILE_MODE, RETRIES, Busy::WRITE, |_| {
        Ok(Patch::Write(order.to_string().into_bytes()))
    })?;
    finish(outcome, &file)
}

/// pooltime's file in a moved session's `jobs/<id>/`: the ids its conversation had on the
/// machines it left ([`set_former_ids`]). It goes with the job.
const FORMER_IDS: &str = "pooltime-former-ids.json";
/// The most of them kept (the latest).
const FORMER_MAX: usize = 50;

/// Keep `ids`, other ids job `job_id`'s session went by before it moved here, so whoever still
/// has one (the session itself, a view, another session) finds it.
pub fn set_former_ids(config_dir: &Path, job_id: &str, ids: &[String]) -> Result<()> {
    let file = job_dir(config_dir, job_id)?.join(FORMER_IDS);
    let ids = &ids[ids.len().saturating_sub(FORMER_MAX)..];
    crate::fsutil::atomic_write(&file, &serde_json::to_vec(ids)?, 0o600)
        .context("keeping the session's former ids")
}

/// The ids [`set_former_ids`] kept in the job folder `job` (none when there are none).
pub(crate) fn former_ids(job: &Path) -> Vec<String> {
    std::fs::read(job.join(FORMER_IDS))
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|i| valid_job_id(i))
        .collect()
}

/// pooltime's file in `jobs/<id>/`: when the session was last stopped from here. Claude Code notes that
/// nowhere for a session that sleeps.
const STOPPED: &str = "pooltime-stopped";

/// Note that job `job_id` was stopped now.
pub fn set_stopped(config_dir: &Path, job_id: &str) {
    let done = job_dir(config_dir, job_id).and_then(|dir| {
        let now = crate::util::now_ms().to_string();
        crate::fsutil::atomic_write(&dir.join(STOPPED), now.as_bytes(), 0o600)
            .context("noting that the session was stopped")
    });
    if let Err(e) = done {
        tracing::warn!(job = job_id, "{e:#}");
    }
}

/// When it last was (Unix ms), as far as pooltime did it.
pub fn stopped_at(config_dir: &Path, job_id: &str) -> Option<u64> {
    let file = job_path(config_dir, job_id)?.join(STOPPED);
    std::fs::read_to_string(file).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config_with_state(body: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let job = dir.path().join("jobs/abc");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(job.join("state.json"), body).unwrap();
        dir
    }

    fn state(dir: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join("jobs/abc/state.json")).unwrap())
            .unwrap()
    }

    #[test]
    fn rename_sets_name_and_source_and_keeps_every_other_field() {
        let body = json!({
            "name": "old", "nameSource": "auto", "state": "working",
            "updatedAt": "2026-12-01T07:16:09.091Z", "nested": {"a": [1, 2]}, "big": 12345678901234567890u64
        });
        let dir = config_with_state(&body.to_string());
        rename(dir.path(), "abc", "new name").unwrap();
        let mut want = body;
        want["name"] = json!("new name");
        want["nameSource"] = json!("user");
        assert_eq!(state(dir.path()), want);
        // Field order is kept too.
        let keys: Vec<String> = state(dir.path())
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys[..3], ["name", "nameSource", "state"]);
    }

    #[test]
    fn rename_keeps_the_file_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = config_with_state(r#"{"name":"a"}"#);
        let file = dir.path().join("jobs/abc/state.json");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        rename(dir.path(), "abc", "b").unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }

    #[test]
    fn rename_refuses_what_it_cannot_understand_and_leaves_it_alone() {
        for body in ["[1,2]", "{not json", "\"text\""] {
            let dir = config_with_state(body);
            assert!(rename(dir.path(), "abc", "x").is_err(), "{body}");
            let after = std::fs::read_to_string(dir.path().join("jobs/abc/state.json")).unwrap();
            assert_eq!(after, body);
        }
        let dir = config_with_state("{}");
        std::fs::remove_file(dir.path().join("jobs/abc/state.json")).unwrap();
        assert!(rename(dir.path(), "abc", "x").is_err());
        assert!(!dir.path().join("jobs/abc/state.json").exists());
    }

    #[test]
    fn bad_or_unknown_job_ids_are_refused() {
        let dir = config_with_state("{}");
        for id in ["", "../abc", "a/b", "-x", "missing"] {
            assert!(rename(dir.path(), id, "x").is_err(), "{id}");
            assert!(set_order(dir.path(), id, 1).is_err(), "{id}");
        }
        assert!(!dir.path().join("jobs/missing").exists());
    }

    #[test]
    fn restart_flags_approve_the_projects_mcp_servers_once() {
        let approve = super::super::actions::APPROVE_PROJECT_MCP;
        let dir = config_with_state(r#"{"name":"a","respawnFlags":["--name=a","--model","opus"]}"#);
        assert!(approve_project_mcp(dir.path(), "abc").unwrap());
        assert_eq!(
            state(dir.path()),
            json!({"name": "a", "respawnFlags": ["--name=a", "--model", "opus", approve]})
        );
        assert!(!approve_project_mcp(dir.path(), "abc").unwrap());
        for own in [json!(["--settings", "/x.json"]), json!(["--settings={}"])] {
            let body = json!({"respawnFlags": own});
            let dir = config_with_state(&body.to_string());
            assert!(!approve_project_mcp(dir.path(), "abc").unwrap());
            assert_eq!(state(dir.path()), body);
        }
        let dir = config_with_state("{}");
        assert!(approve_project_mcp(dir.path(), "abc").unwrap());
        assert_eq!(state(dir.path()), json!({"respawnFlags": [approve]}));
    }

    #[test]
    fn set_order_writes_a_plain_integer() {
        let dir = config_with_state("{}");
        let file = dir.path().join("jobs/abc/stateOrder");
        set_order(dir.path(), "abc", 1_796_109_369_097).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "1796109369097");
        assert_eq!(
            crate::fleet::claude::state::read_order(dir.path(), "abc"),
            Some(1_796_109_369_097)
        );
        std::fs::write(&file, "17\n").unwrap();
        set_order(dir.path(), "abc", 42).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "42");
        // Atomic: no temp files left behind.
        let names: Vec<_> = std::fs::read_dir(dir.path().join("jobs/abc"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    #[test]
    fn set_color_fills_an_unset_colour_and_never_replaces_one() {
        for body in [
            r#"{"name":"a"}"#,
            r#"{"name":"a","color":null}"#,
            r#"{"name":"a","color":""}"#,
            r#"{"name":"a","color":"default"}"#,
        ] {
            let dir = config_with_state(body);
            assert!(
                set_color_if_unset(dir.path(), "abc", "green").unwrap(),
                "{body}"
            );
            assert_eq!(state(dir.path())["color"], "green", "{body}");
            assert_eq!(state(dir.path())["name"], "a");
        }
        let body = r#"{"name":"a","color":"red"}"#;
        let dir = config_with_state(body);
        let file = dir.path().join("jobs/abc/state.json");
        assert!(!set_color_if_unset(dir.path(), "abc", "green").unwrap());
        // Untouched, byte for byte.
        assert_eq!(std::fs::read_to_string(&file).unwrap(), body);
        assert!(set_color_if_unset(dir.path(), "missing", "green").is_err());
        assert!(set_color_if_unset(dir.path(), "../abc", "green").is_err());
    }

    #[test]
    fn queue_prompt_appends_once() {
        let dir = config_with_state(r#"{"name":"a"}"#);
        queue_prompt(dir.path(), "abc", "first").unwrap();
        assert_eq!(state(dir.path())["queuedPrompt"], "first");
        queue_prompt(dir.path(), "abc", "second").unwrap();
        queue_prompt(dir.path(), "abc", "second").unwrap();
        assert_eq!(state(dir.path())["queuedPrompt"], "first\nsecond");
        assert_eq!(state(dir.path())["name"], "a");
    }

    #[test]
    fn a_job_forgets_its_worktree_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let job = dir.path().join("jobs/abc");
        std::fs::create_dir_all(&job).unwrap();
        let file = job.join("state.json");
        std::fs::write(
            &file,
            r#"{"cwd":"/r/wt","worktreePath":"/r/wt","worktreeBranch":"feat"}"#,
        )
        .unwrap();
        forget_worktree(dir.path(), "abc").unwrap();
        let after = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&after).unwrap(),
            serde_json::json!({"cwd": "/r/wt"})
        );
        // Nothing to forget: not written.
        forget_worktree(dir.path(), "abc").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), after);
    }

    #[test]
    fn a_job_whose_folder_is_gone_goes_to_its_project_or_says_what_to_do() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_str().unwrap();
        std::fs::create_dir_all(tmp.path().join("app/.claude/worktrees/kept")).unwrap();
        let app = format!("{root}/app");
        // The recorded folder; where the job goes: `None` left alone, `Some(None)` can't be told.
        let cases = [
            (app.clone(), None),
            (format!("{app}/.claude/worktrees/kept"), None),
            (
                format!("{app}/.claude/worktrees/gone"),
                Some(Some(app.clone())),
            ),
            (
                format!("{app}/.claude/worktrees/gone/web"),
                Some(Some(app.clone())),
            ),
            // Only a folder in it is gone: the worktree has its work still.
            (
                format!("{app}/.claude/worktrees/kept/web/src"),
                Some(Some(format!("{app}/.claude/worktrees/kept"))),
            ),
            (
                format!("{app}/.claude/worktrees/kept/.claude/worktrees/gone"),
                Some(Some(format!("{app}/.claude/worktrees/kept"))),
            ),
            (
                format!("{app}/.claude/worktrees/gone/.claude/worktrees/x"),
                Some(Some(app.clone())),
            ),
            (format!("{root}/no such/.claude/worktrees/x"), Some(None)),
            (format!("{root}/gone wt"), Some(None)),
        ];
        for (cwd, want) in cases {
            for origin in [None, Some(&cwd), Some(&app)] {
                let mut job = serde_json::json!({"cwd": cwd, "name": "fix", "futureField": 1});
                if let Some(o) = origin {
                    job["originCwd"] = Value::String(o.clone());
                }
                let dir = config_with_state(&job.to_string());
                let got = leave_gone_folder(dir.path(), "abc");
                match &want {
                    None => assert_eq!(got.unwrap(), None, "{cwd}"),
                    Some(Some(to)) => {
                        assert_eq!(got.unwrap(), Some(to.into()), "{cwd}");
                        job["cwd"] = Value::String(to.clone());
                        if origin == Some(&cwd) {
                            job["originCwd"] = Value::String(to.clone());
                        }
                    }
                    Some(None) => {
                        let why = got.unwrap_err().to_string();
                        assert!(why.starts_with("its folder is gone. "), "{why}");
                        assert!(why.ends_with(&format!("mkdir -p '{cwd}'")), "{why}");
                    }
                }
                assert_eq!(state(dir.path()), job, "{cwd}");
            }
        }
        // No such job, or one that can't be read: Claude Code's to say.
        let none = tempfile::tempdir().unwrap();
        assert_eq!(leave_gone_folder(none.path(), "abc").unwrap(), None);
        let odd = config_with_state("[]");
        assert_eq!(leave_gone_folder(odd.path(), "abc").unwrap(), None);
    }

    /// One that is out of its worktree is told, as it would go on in a folder that others use.
    #[test]
    fn a_session_is_in_its_worktree_still_only_inside_of_that() {
        for (cwd, at, left) in [
            (
                "/r/app/.claude/worktrees/a/web",
                "/r/app/.claude/worktrees/a",
                false,
            ),
            ("/r/app/.claude/worktrees/a", "/r/app", true),
            // Worktrees kept in other places.
            ("/r/app-fix", "/r/app", true),
            ("/r/app/.worktrees/fix", "/r/app", true),
            (
                "/r/app/.claude/worktrees/ab",
                "/r/app/.claude/worktrees/a",
                true,
            ),
            // One made in another.
            (
                "/r/app/.claude/worktrees/a/web/.claude/worktrees/b",
                "/r/app/.claude/worktrees/a",
                true,
            ),
        ] {
            assert_eq!(left_worktree(cwd, at), left, "{cwd} in {at}");
        }
    }
}
