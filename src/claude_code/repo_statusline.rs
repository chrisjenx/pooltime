//! The pool line in repos that have their own status line.
//!
//! Claude Code takes `statusLine` from the highest settings scope that sets it: local
//! (`.claude/settings.local.json`) over project (`.claude/settings.json`) over user. A repo whose
//! tracked `.claude/settings.json` sets one therefore hides the user-scope wrapper
//! (`statusline --wrap <profile>`) entirely. So such a repo gets the local-scope wrapper
//! ([`project_command`]: `pooltime statusline --project`) in its `.claude/settings.local.json`,
//! which runs the project's own line (read from the tracked file each time) and adds the pool
//! line as the user-scope wrapper would.
//!
//! The local file goes where Claude Code reads it: the main checkout's root (also for a worktree
//! or a session started in a subfolder). It is never written when git tracks it, and is added to
//! the repo's `.git/info/exclude` when nothing ignores it yet. A file holding a `statusLine` of
//! the user's own is left alone. Once the project drops its line, the wrapper is taken out again
//! (and a file left empty is removed); until then the wrapper itself falls back to what Claude
//! Code would have shown. Repos inside a Claude Code profile dir (`~/.claude*`) are never touched.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::Value;

use super::safe_write::{read_top_key, read_top_key_checked};
use super::statusline::{
    is_pooltime_line, is_project_wrapper, project_command, wrapper_parts, wrapper_value,
};
use super::{patch_json, Profile};

const PROJECT_FILE: &str = ".claude/settings.json";
const LOCAL_FILE: &str = ".claude/settings.local.json";

/// What one repo got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    Installed,
    Removed,
    Unchanged,
    /// Left as it is, and why.
    Skipped(&'static str),
}

/// The project's own status line in `dir` (its tracked `.claude/settings.json`): a command line,
/// not one pooltime wrote. `None` when there is none or the file can't be read.
pub fn project_line(dir: &Path) -> Option<Value> {
    let v = read_top_key(&dir.join(PROJECT_FILE), "statusLine")?;
    let command = (v.get("type").and_then(Value::as_str) == Some("command"))
        .then(|| v.get("command").and_then(Value::as_str))
        .flatten()?;
    (!command.trim().is_empty() && !is_pooltime_line(&v)).then_some(v)
}

fn ours_in(dir: &Path) -> bool {
    read_top_key(&dir.join(LOCAL_FILE), "statusLine").is_some_and(|v| is_project_wrapper(&v))
}

/// The local-scope wrapper for the profile `p` when its own `statusLine` is pooltime's
/// (`connect --statusline`, or one config sync pointed at this machine's pooltime): same binary,
/// same data dir. `None`: the profile shows no pool line, so its repos get none either.
pub fn command_for(p: &Profile) -> Option<String> {
    let line = read_top_key(&p.settings_json, "statusLine")?;
    let parts = wrapper_parts(&line, &p.id)?;
    Some(project_command(&parts.bin, parts.home.as_deref()))
}

/// Keep the local-scope wrapper in step for `p`'s repos: every folder its `.claude.json` has
/// opened, plus `extra` (an agent's repos, a fresh clone). Installed where the project has its
/// own status line and `p` shows the pool line; taken out everywhere else.
pub fn refresh(p: &Profile, home: &Path, extra: &[PathBuf]) -> Vec<(PathBuf, Done)> {
    apply(&candidates(p, extra), home, command_for(p).as_deref())
}

/// [`refresh`] for `dir` alone (a session about to start there, a fresh clone): the hook for
/// whatever brings a repo to this machine.
pub fn refresh_dir(p: &Profile, home: &Path, dir: &Path) {
    let dirs = [dir.to_path_buf()];
    log(&p.id, apply(&dirs, home, command_for(p).as_deref()));
}

/// Take the local-scope wrapper out of `p`'s repos (and `extra`), as `disconnect` does.
pub fn release(p: &Profile, home: &Path, extra: &[PathBuf]) -> Vec<(PathBuf, Done)> {
    apply(&candidates(p, extra), home, None)
}

/// [`refresh`] logged, never failing: what the periodic passes call.
pub fn refresh_logged(p: &Profile, home: &Path, extra: &[PathBuf]) {
    log(&p.id, refresh(p, home, extra));
}

/// [`release`] logged, never failing.
pub fn release_logged(p: &Profile, home: &Path, extra: &[PathBuf]) {
    log(&p.id, release(p, home, extra));
}

fn log(profile: &str, done: Vec<(PathBuf, Done)>) {
    for (root, d) in done {
        let name = root
            .file_name()
            .unwrap_or(root.as_os_str())
            .to_string_lossy();
        match d {
            Done::Installed => {
                tracing::info!(%profile, repo = %name, "status line: pool line added to the repo's own")
            }
            Done::Removed => {
                tracing::info!(%profile, repo = %name, "status line: repo wrapper removed")
            }
            Done::Skipped(why) => {
                tracing::debug!(%profile, repo = %name, why, "status line: repo left alone")
            }
            Done::Unchanged => {}
        }
    }
}

/// The folders `p` has opened (`projects` of its `.claude.json`) and `extra`, those that exist.
fn candidates(p: &Profile, extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = read_top_key(&p.claude_json, "projects")
        .and_then(|v| v.as_object().map(|o| o.keys().map(PathBuf::from).collect()))
        .unwrap_or_default();
    out.extend(extra.iter().cloned());
    out.retain(|d| d.is_dir());
    out.sort();
    out.dedup();
    out
}

/// Where Claude Code reads `dir`'s local settings: the main checkout's root. `None` for a folder
/// pooltime must not write in: the home dir itself or anything inside a profile dir
/// (`~/.claude`, `~/.claude-*`).
fn local_root(dir: &Path, home: &Path) -> Option<PathBuf> {
    // A main checkout is its own root: no git to run (most folders, on every pass).
    let root = match dir.join(".git").is_dir() {
        true => std::fs::canonicalize(dir).ok()?,
        false => crate::fleet::agent::sync::main_root(dir, None),
    };
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    // The home dir, or a git dir (a bare repo's worktrees are keyed at it): nowhere to write.
    if root == home || (!root.join(".git").exists() && root.join("HEAD").is_file()) {
        return None;
    }
    let in_profile = root
        .strip_prefix(&home)
        .ok()
        .and_then(|r| r.components().next())
        .is_some_and(|c| c.as_os_str().to_string_lossy().starts_with(".claude"));
    (!in_profile).then_some(root)
}

/// Install (`command: Some`) or take out the wrapper for `dirs`, one decision per main
/// checkout: it has a project line when its root or any of `dirs` under it has one.
fn apply(dirs: &[PathBuf], home: &Path, command: Option<&str>) -> Vec<(PathBuf, Done)> {
    let mut roots: BTreeMap<PathBuf, Option<Value>> = BTreeMap::new();
    for dir in dirs {
        let line = project_line(dir);
        // Most folders have neither: decided without running git.
        if line.is_none() && !ours_in(dir) {
            continue;
        }
        let Some(root) = local_root(dir, home) else {
            continue;
        };
        let slot = roots
            .entry(root.clone())
            .or_insert_with(|| project_line(&root));
        if slot.is_none() {
            *slot = line;
        }
    }
    roots
        .into_iter()
        .map(|(root, line)| {
            let done = match (line, command) {
                (Some(l), Some(c)) => ensure(&root, &l, c),
                _ => remove(&root),
            };
            let done = done.unwrap_or_else(|e| {
                tracing::debug!(error = %e, "status line: repo not updated");
                Done::Skipped("its local settings can't be read or written")
            });
            (root, done)
        })
        .collect()
}

/// Put the wrapper `command` in `root`'s local settings, keeping the project line's other fields
/// (`padding`, ...).
pub fn ensure(root: &Path, project: &Value, command: &str) -> anyhow::Result<Done> {
    let file = root.join(LOCAL_FILE);
    let desired = wrapper_value(project, command);
    match read_top_key_checked(&file, "statusLine")? {
        Some(v) if v == desired => return Ok(Done::Unchanged),
        Some(v) if !is_project_wrapper(&v) => return Ok(Done::Skipped("own local status line")),
        _ => {}
    }
    if tracked(root) {
        return Ok(Done::Skipped("its settings.local.json is tracked by git"));
    }
    keep_out_of_git(root)?;
    let mut skipped = false;
    patch_json(&file, |o| match o.get("statusLine") {
        Some(v) if !is_project_wrapper(v) => {
            skipped = true;
            false
        }
        Some(v) if *v == desired => false,
        _ => {
            o.insert("statusLine".into(), desired.clone());
            true
        }
    })?;
    Ok(if skipped {
        Done::Skipped("own local status line")
    } else {
        Done::Installed
    })
}

/// Take the wrapper out of `root`'s local settings (anything else stays); a file left as `{}`
/// is removed.
pub fn remove(root: &Path) -> anyhow::Result<Done> {
    let file = root.join(LOCAL_FILE);
    if !read_top_key_checked(&file, "statusLine")?.is_some_and(|v| is_project_wrapper(&v)) {
        return Ok(Done::Unchanged);
    }
    let mut empty = false;
    patch_json(&file, |o| {
        if !o.get("statusLine").is_some_and(is_project_wrapper) {
            return false;
        }
        o.remove("statusLine");
        empty = o.is_empty();
        true
    })?;
    if empty {
        let left: Option<Value> = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        if left
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|o| o.is_empty())
        {
            std::fs::remove_file(&file).with_context(|| format!("removing {}", file.display()))?;
        }
    }
    Ok(Done::Removed)
}

/// Whether git tracks `root`'s local settings file (then it is the repo's, not ours to write).
fn tracked(root: &Path) -> bool {
    crate::fleet::git::git(root, &["ls-files", "--error-unmatch", "--", LOCAL_FILE])
        .is_ok_and(|o| o.status.success())
}

/// Make git ignore `root`'s local settings file: nothing when something ignores it already (as
/// Claude Code's own global exclude does once it wrote one), else a line in the repo's
/// `info/exclude`, which is never committed. Not a git repo: nothing.
fn keep_out_of_git(root: &Path) -> anyhow::Result<()> {
    let ignored = crate::fleet::git::git(root, &["check-ignore", "-q", "--", LOCAL_FILE])
        .ok()
        .and_then(|o| o.status.code());
    // 0: ignored; 1: not ignored; anything else (128: not a repo): leave it.
    if ignored != Some(1) {
        return Ok(());
    }
    let Some(exclude) =
        crate::fleet::git::git_out(root, &["rev-parse", "--git-path", "info/exclude"])
    else {
        return Ok(());
    };
    let exclude = root.join(exclude.trim());
    if let Some(dir) = exclude.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("/.claude/settings.local.json\n");
    std::fs::write(&exclude, text).with_context(|| format!("writing {}", exclude.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::process::Command;

    const WRAP: &str = "/opt/homebrew/bin/pooltime statusline --project";

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A home with a profile dir and a repo whose tracked settings set a status line.
    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        repo: PathBuf,
        profile: Profile,
    }

    fn project_sl() -> Value {
        json!({"type": "command", "command": "bash \"$CLAUDE_PROJECT_DIR/.claude/statusline.sh\"", "padding": 0})
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let repo = home.join("git/app");
        std::fs::create_dir_all(repo.join(".claude")).unwrap();
        git(&repo, &["init", "-q"]);
        // Whatever the machine's global excludes say, this repo ignores nothing yet.
        std::fs::write(home.join("no-excludes"), "").unwrap();
        let none = home.join("no-excludes");
        git(
            &repo,
            &["config", "core.excludesFile", none.to_str().unwrap()],
        );
        std::fs::write(
            repo.join(PROJECT_FILE),
            json!({"statusLine": project_sl()}).to_string(),
        )
        .unwrap();
        git(&repo, &["add", PROJECT_FILE]);
        let pdir = home.join(".claude-personal");
        std::fs::create_dir_all(&pdir).unwrap();
        let profile = Profile::from_dir(&pdir, &home);
        std::fs::write(
            &profile.settings_json,
            json!({"statusLine": {"type": "command", "command": "/opt/homebrew/bin/pooltime statusline --wrap claude-personal"}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            &profile.claude_json,
            json!({"projects": {repo.to_string_lossy(): {}, "/nowhere/gone": {}}}).to_string(),
        )
        .unwrap();
        Fixture {
            _dir: dir,
            home,
            repo,
            profile,
        }
    }

    fn local(repo: &Path) -> Option<Value> {
        read_top_key(&repo.join(LOCAL_FILE), "statusLine")
    }

    fn ignored(repo: &Path) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["check-ignore", "-q", LOCAL_FILE])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap()
            .success()
    }

    #[test]
    fn a_repo_with_its_own_status_line_gets_the_local_wrapper() {
        let f = fixture();
        let done = refresh(&f.profile, &f.home, &[]);
        assert_eq!(done, vec![(f.repo.clone(), Done::Installed)]);
        // The project line's other fields kept, the command ours.
        assert_eq!(
            local(&f.repo),
            Some(json!({"type": "command", "command": WRAP, "padding": 0}))
        );
        // Kept out of git without touching anything tracked.
        assert!(ignored(&f.repo));
        let tracked_before = std::fs::read(f.repo.join(PROJECT_FILE)).unwrap();
        // Idempotent: a second pass changes nothing (and adds no second exclude line).
        assert_eq!(
            refresh(&f.profile, &f.home, &[]),
            vec![(f.repo.clone(), Done::Unchanged)]
        );
        let exclude = std::fs::read_to_string(f.repo.join(".git/info/exclude")).unwrap();
        assert_eq!(exclude.matches("settings.local.json").count(), 1);
        assert_eq!(
            std::fs::read(f.repo.join(PROJECT_FILE)).unwrap(),
            tracked_before
        );
    }

    #[test]
    fn other_local_settings_stay_and_release_puts_the_file_back() {
        let f = fixture();
        // A file Claude Code wrote (approved commands): kept around the wrapper.
        std::fs::write(
            f.repo.join(LOCAL_FILE),
            json!({"permissions": {"allow": ["Bash(ls)"]}}).to_string(),
        )
        .unwrap();
        refresh(&f.profile, &f.home, &[]);
        let v: Value =
            serde_json::from_slice(&std::fs::read(f.repo.join(LOCAL_FILE)).unwrap()).unwrap();
        assert_eq!(v["permissions"], json!({"allow": ["Bash(ls)"]}));
        assert_eq!(v["statusLine"]["command"], WRAP);
        assert_eq!(
            release(&f.profile, &f.home, &[]),
            vec![(f.repo.clone(), Done::Removed)]
        );
        let v: Value =
            serde_json::from_slice(&std::fs::read(f.repo.join(LOCAL_FILE)).unwrap()).unwrap();
        assert_eq!(v, json!({"permissions": {"allow": ["Bash(ls)"]}}));
        // A file that held only the wrapper goes away with it.
        std::fs::remove_file(f.repo.join(LOCAL_FILE)).unwrap();
        refresh(&f.profile, &f.home, &[]);
        release(&f.profile, &f.home, &[]);
        assert!(!f.repo.join(LOCAL_FILE).exists());
    }

    #[test]
    fn the_wrapper_follows_the_project_and_the_profile() {
        let f = fixture();
        refresh(&f.profile, &f.home, &[]);
        // The project drops its line: the wrapper goes.
        std::fs::write(f.repo.join(PROJECT_FILE), "{}").unwrap();
        assert_eq!(
            refresh(&f.profile, &f.home, &[]),
            vec![(f.repo.clone(), Done::Removed)]
        );
        assert_eq!(local(&f.repo), None);
        // A profile with no pool line puts none in its repos.
        std::fs::write(
            f.repo.join(PROJECT_FILE),
            json!({"statusLine": project_sl()}).to_string(),
        )
        .unwrap();
        std::fs::write(&f.profile.settings_json, "{}").unwrap();
        assert!(refresh(&f.profile, &f.home, &[])
            .iter()
            .all(|(_, d)| *d != Done::Installed));
        assert_eq!(local(&f.repo), None);
    }

    #[test]
    fn worktrees_and_subfolders_write_at_the_main_checkout() {
        let f = fixture();
        git(
            &f.repo,
            &[
                "-c",
                "user.email=a@example.com",
                "-c",
                "user.name=a",
                "commit",
                "-qm",
                "x",
            ],
        );
        let wt = f.home.join("wt");
        git(&f.repo, &["worktree", "add", "-q", wt.to_str().unwrap()]);
        let sub = f.repo.join("src");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(
            &f.profile.claude_json,
            json!({"projects": {wt.to_string_lossy(): {}, sub.to_string_lossy(): {}}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            refresh(&f.profile, &f.home, &[]),
            vec![(f.repo.clone(), Done::Installed)]
        );
        assert!(!wt.join(LOCAL_FILE).exists());
        assert!(!sub.join(LOCAL_FILE).exists());
    }

    #[test]
    fn what_is_not_ours_is_never_written() {
        let f = fixture();
        // The user's own local status line wins and stays.
        let own = json!({"type": "command", "command": "my-line"});
        std::fs::write(
            f.repo.join(LOCAL_FILE),
            json!({"statusLine": own}).to_string(),
        )
        .unwrap();
        assert_eq!(
            refresh(&f.profile, &f.home, &[]),
            vec![(f.repo.clone(), Done::Skipped("own local status line"))]
        );
        assert_eq!(local(&f.repo), Some(own.clone()));
        // A tracked local file is the repo's.
        std::fs::write(f.repo.join(LOCAL_FILE), "{}\n").unwrap();
        git(&f.repo, &["add", "-f", LOCAL_FILE]);
        let before = std::fs::read(f.repo.join(LOCAL_FILE)).unwrap();
        assert!(matches!(
            refresh(&f.profile, &f.home, &[])[0].1,
            Done::Skipped(_)
        ));
        assert_eq!(std::fs::read(f.repo.join(LOCAL_FILE)).unwrap(), before);
    }

    #[test]
    fn repos_inside_a_profile_dir_are_never_touched() {
        let f = fixture();
        let inside = f.home.join(".claude-work/repos/app");
        std::fs::create_dir_all(inside.join(".claude")).unwrap();
        git(&inside, &["init", "-q"]);
        std::fs::write(
            inside.join(PROJECT_FILE),
            json!({"statusLine": project_sl()}).to_string(),
        )
        .unwrap();
        let done = refresh(&f.profile, &f.home, std::slice::from_ref(&inside));
        assert_eq!(done, vec![(f.repo.clone(), Done::Installed)]);
        assert!(!inside.join(LOCAL_FILE).exists());
    }

    #[test]
    fn a_project_line_that_is_pooltimes_own_is_no_project_line() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
        for (sl, want) in [
            (project_sl(), true),
            (json!({"type": "command", "command": WRAP}), false),
            (
                json!({"type": "command", "command": "pt statusline --wrap x"}),
                false,
            ),
            (json!({"type": "command", "command": "  "}), false),
            (json!({"type": "static"}), false),
        ] {
            std::fs::write(
                dir.path().join(PROJECT_FILE),
                json!({"statusLine": sl}).to_string(),
            )
            .unwrap();
            assert_eq!(project_line(dir.path()).is_some(), want, "{sl}");
        }
    }
}
