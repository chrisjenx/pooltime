//! `[cleanup] build_output_hours`: the build output of a linked worktree goes once nothing wrote
//! to it for that long, merged or not, however much of the disk is free.
//!
//! This takes from work that isn't finished, so it takes only what is sure to be build output:
//! what [`super::build_dirs`] finds (git-ignored `target/` and `build/` folders with nothing
//! tracked inside), beside a file of the tool that fills it ([`MADE_BESIDE`]), with no checkout
//! or machine-local file at any depth ([`worktrees::holds_own`]).
//!
//! A session that only sits there doesn't keep it: Claude Code's own processes stay in a worktree
//! for days without using what was built. Any other program at work there does, a conversation
//! written to in the last hours does, and so does anything that can't be told.
//!
//! A folder is renamed into the worktree's own git folder first and deleted there, so a session
//! that wakes up meanwhile finds all of its build or none, and git never sees it.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use super::headroom::{is_open, last_write};
use super::worktrees::{self, Worktree};
use super::{dir_size, keeping_time, live, Live, PassReport};
use crate::fleet::proto::Cleanup;

/// The start of a folder's name on its way out, in the worktree's git folder.
const ASIDE: &str = "pooltime-old-build-";

/// What [`run`] works with.
pub struct Setup<'a> {
    /// The worktrees that stay.
    pub worktrees: &'a [Worktree],
    pub live: &'a dyn Live,
    pub now: SystemTime,
    pub dry_run: bool,
    /// How long nothing may have written to a folder.
    pub age: Duration,
}

/// Build folders by name, and the files beside which they are one: elsewhere `build` may be a
/// package of sources that an ignore rule happens to match.
const MADE_BESIDE: [(&str, &[&str]); 2] = [
    ("target", &["Cargo.toml", "pom.xml", "build.sbt"]),
    (
        "build",
        &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
            "CMakeLists.txt",
            "package.json",
        ],
    ),
];

fn beside_its_tool(dir: &Path) -> bool {
    let (Some(name), Some(parent)) = (dir.file_name(), dir.parent()) else {
        return false;
    };
    let mut made = MADE_BESIDE.iter().filter(|(n, _)| name == *n);
    made.any(|(_, files)| files.iter().any(|f| parent.join(f).is_file()))
}

/// Delete (or on a dry run, list) the build output nothing wrote to for `age`.
pub fn run(cx: &Setup<'_>, report: &mut PassReport) {
    let mut first = None;
    for wt in cx.worktrees {
        if !wt.has_git || wt.by_hand || held(wt) {
            continue;
        }
        let Some(git_dir) = git_dir(&wt.path).filter(|g| same_volume(g, &wt.path)) else {
            continue;
        };
        // Most are in use, which one look for all of them tells before any walk.
        let seen = first.get_or_insert_with(|| look(cx, false));
        if why_used(&wt.path, seen.as_ref(), cx.now).is_some() {
            continue;
        }
        let old: Vec<PathBuf> = super::build_dirs(&wt.path)
            .into_iter()
            .filter(|d| beside_its_tool(d))
            .filter(|d| !report.builds.iter().any(|b| Path::new(&b.path) == d))
            .filter(|d| last_write(d, cx.now, cx.age).is_some())
            .filter(|d| deletable(d) && only_builds(wt, d))
            .collect();
        if old.is_empty() {
            continue;
        }
        // Again, as the walks took a while.
        let seen = look(cx, !cx.dry_run);
        if let Some(why) = why_used(&wt.path, seen.as_ref(), cx.now) {
            tracing::debug!(path = %wt.path.display(), "its build output stays: {why}");
            continue;
        }
        let Some(open) = cx.live.open() else { return };
        let mut aside = Vec::new();
        for dir in old {
            let real = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            // A build that began and ended since then wrote to it.
            if is_open(&real, &open) || last_write(&dir, cx.now, cx.age).is_none() {
                continue;
            }
            if cx.dry_run {
                report.builds.push(cleaned(&dir, &dir, cx.age));
                continue;
            }
            let to = git_dir.join(aside_name());
            match keeping_time(dir.parent(), || std::fs::rename(&dir, &to)) {
                Ok(()) => aside.push((dir, to)),
                Err(e) => report
                    .errors
                    .push(format!("build output {}: {e}", dir.display())),
            }
        }
        for (dir, at) in aside {
            let done = cleaned(&dir, &at, cx.age);
            if let Err(e) = remove_tree(&at) {
                // The next pass tries again.
                report
                    .errors
                    .push(format!("build output {}: {e}", at.display()));
                continue;
            }
            tracing::info!(path = %done.path, bytes = done.bytes, reason = %done.reason, "removed build output");
            report.removed.push(done.clone());
            report.builds.push(done);
        }
    }
}

/// The build folder `dir`, now at `at`, as the report has it.
fn cleaned(dir: &Path, at: &Path, age: Duration) -> Cleanup {
    Cleanup {
        at: crate::util::now_ms(),
        path: dir.to_string_lossy().into_owned(),
        bytes: dir_size(at),
        reason: format!("build output not written to for {}", hours(age)),
    }
}

/// Nothing in `dir` but what tools made.
fn only_builds(wt: &Worktree, dir: &Path) -> bool {
    match worktrees::holds_own(&wt.path, &wt.repo_path, dir) {
        None => true,
        Some(why) => {
            tracing::debug!(path = %dir.display(), "build output stays: {why}");
            false
        }
    }
}

fn same_volume(a: &Path, b: &Path) -> bool {
    let dev = |p: &Path| std::fs::metadata(p).ok().map(|m| m.dev());
    dev(a).is_some() && dev(a) == dev(b)
}

/// Every folder in `dir` is this user's own: what a container left there as another user can be
/// renamed, but not deleted.
fn deletable(dir: &Path) -> bool {
    let me = crate::fsutil::uid();
    let own = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.uid() == me);
    folders(dir).is_ok_and(|all| all.iter().all(|d| own(d)))
}

/// `dir` and the folders in it, each before what it holds; links are not followed.
fn folders(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = vec![dir.to_path_buf()];
    let mut i = 0;
    while let Some(d) = out.get(i).cloned() {
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            if e.file_type()?.is_dir() {
                out.push(e.path());
            }
        }
        i += 1;
    }
    Ok(out)
}

/// Delete `dir`, read-only folders in it too (Go's module cache is made of those).
fn remove_tree(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for d in folders(dir)? {
        let mode = std::fs::symlink_metadata(&d)?.permissions().mode();
        if mode & 0o700 != 0o700 {
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode | 0o700))?;
        }
    }
    std::fs::remove_dir_all(dir)
}

fn hours(age: Duration) -> String {
    match age.as_secs() / 3600 {
        1 => "an hour".into(),
        n => format!("{n} hours"),
    }
}

/// A lock that names no process: someone set it and wants the worktree left as it is, or a move
/// did, because something in there is nowhere else. Claude Code's own names the session's process.
fn held(wt: &Worktree) -> bool {
    let reason = wt.lock_reason.as_deref();
    wt.locked && reason.map(live::lock_pids).unwrap_or_default().is_empty()
}

/// What runs and was written to lately, as far as it counts for build output; `None` when unknown.
fn look(cx: &Setup<'_>, last: bool) -> Option<live::Snapshot> {
    let seen = match last {
        true => cx.live.last_look(),
        false => cx.live.snapshot(),
    };
    // Being listed in a worktree is no use of it; that the sessions could be listed still counts.
    seen.sessions?;
    let mut transcripts = seen.transcripts?;
    let others = cx.live.others()?;
    transcripts.extend(others.transcripts);
    Some(live::Snapshot {
        processes: Some(others.cwds),
        commands: Some(others.commands),
        sessions: Some(Vec::new()),
        transcripts: Some(transcripts),
    })
}

/// Why something may be building in the worktree at `path` or using what was built; `None` when
/// nothing does.
fn why_used(path: &Path, seen: Option<&live::Snapshot>, now: SystemTime) -> Option<String> {
    match seen {
        Some(s) => s.why_live(path, None, now),
        None => Some("what runs is unknown".into()),
    }
}

/// The git folder of the linked worktree at `wt` (`<repo>/.git/worktrees/<name>`), as its `.git`
/// file names it.
fn git_dir(wt: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(wt.join(".git")).ok()?;
    let dir = wt.join(text.trim().strip_prefix("gitdir:")?.trim());
    let dir = dir.canonicalize().ok()?;
    (dir.parent()?.file_name()? == "worktrees").then_some(dir)
}

fn aside_name() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    format!("{ASIDE}{}-{n}", std::process::id())
}

/// Finish what a pass that was stopped in the middle left set aside, also where
/// `build_output_hours` is off by now.
pub fn finish_left(worktrees: &[Worktree], report: &mut PassReport) {
    for git_dir in worktrees.iter().filter_map(|w| git_dir(&w.path)) {
        for (name, path) in super::headroom::children(&git_dir, true) {
            if !name.starts_with(ASIDE) {
                continue;
            }
            if let Err(e) = remove_tree(&path) {
                report
                    .errors
                    .push(format!("build output {}: {e}", path.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests;
