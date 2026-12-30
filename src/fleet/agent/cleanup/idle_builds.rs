//! `[cleanup] build_output_hours`: the build output of a linked worktree goes once nothing wrote
//! to it for that long, merged or not, however much of the disk is free. Only what
//! [`super::build_dirs`] finds: git-ignored `target/` and `build/` folders with nothing tracked and
//! no checkout inside.
//!
//! A session that only sits there doesn't keep it: Claude Code's own processes stay in a worktree
//! for days without using what was built. Any other program at work there does, a conversation
//! written to in the last hours does, and so does anything that can't be told.
//!
//! A folder is renamed into the worktree's own git folder first and deleted there, so a session
//! that wakes up meanwhile finds all of its build or none, and git never sees it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use super::headroom::{is_open, last_write};
use super::worktrees::Worktree;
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

/// Delete (or on a dry run, list) the build output nothing wrote to for `age`.
pub fn run(cx: &Setup<'_>, report: &mut PassReport) {
    for wt in cx.worktrees {
        if !wt.has_git || wt.by_hand || locked_by_hand(wt) {
            continue;
        }
        let Some(git_dir) = git_dir(&wt.path) else {
            continue;
        };
        if !cx.dry_run {
            finish_left(&git_dir);
        }
        let old: Vec<PathBuf> = super::build_dirs(&wt.path)
            .into_iter()
            .filter(|d| !report.builds.iter().any(|b| Path::new(&b.path) == d))
            .filter(|d| last_write(d, cx.now, cx.age).is_some())
            .collect();
        if old.is_empty() {
            continue;
        }
        // After the walks, which took a while. Nothing slow comes between this and the renames.
        let Some(open) = cx.live.open() else { return };
        if let Some(why) = why_used(&wt.path, cx) {
            tracing::debug!(path = %wt.path.display(), "its build output stays: {why}");
            continue;
        }
        let mut aside = Vec::new();
        for dir in old {
            let real = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            if is_open(&real, &open) || !super::is_build_dir(&wt.path, &dir) {
                continue;
            }
            if cx.dry_run {
                aside.push((dir.clone(), dir));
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
            let done = Cleanup {
                at: crate::util::now_ms(),
                path: dir.to_string_lossy().into_owned(),
                bytes: dir_size(&at),
                reason: format!("build output not written to for {}", hours(cx.age)),
            };
            if !cx.dry_run {
                if let Err(e) = std::fs::remove_dir_all(&at) {
                    // The next pass finishes it.
                    report
                        .errors
                        .push(format!("build output {}: {e}", at.display()));
                }
                tracing::info!(path = %done.path, bytes = done.bytes, reason = %done.reason, "removed build output");
                report.removed.push(done.clone());
            }
            report.builds.push(done);
        }
    }
}

fn hours(age: Duration) -> String {
    match age.as_secs() / 3600 {
        1 => "an hour".into(),
        n => format!("{n} hours"),
    }
}

/// A lock that names no process: someone set it, and wants the worktree left as it is. Claude
/// Code's own names the session's process.
fn locked_by_hand(wt: &Worktree) -> bool {
    wt.locked
        && wt
            .lock_reason
            .as_deref()
            .map(live::lock_pids)
            .unwrap_or_default()
            .is_empty()
}

/// Why something may be building in the worktree at `path` or using what was built; `None` when
/// nothing does.
fn why_used(path: &Path, cx: &Setup<'_>) -> Option<String> {
    let Some(others) = cx.live.others() else {
        return Some("running processes unknown".into());
    };
    let seen = if cx.dry_run {
        cx.live.snapshot()
    } else {
        cx.live.last_look()
    };
    let seen = live::Snapshot {
        processes: Some(others.cwds),
        commands: Some(others.commands),
        // Being listed there is no use of it; that they could be listed still counts.
        sessions: seen.sessions.map(|_| Vec::new()),
        transcripts: seen.transcripts,
    };
    seen.why_live(path, None, cx.now)
}

/// The git folder of the linked worktree at `wt` (`<repo>/.git/worktrees/<name>`).
fn git_dir(wt: &Path) -> Option<PathBuf> {
    let out = crate::fleet::git::git_out(wt, &["rev-parse", "--absolute-git-dir"])?;
    let dir = PathBuf::from(out.trim_end_matches('\n'));
    let linked = dir.parent()?.file_name()? == "worktrees";
    (linked && dir.is_dir()).then_some(dir)
}

fn aside_name() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    format!("{ASIDE}{}-{n}", std::process::id())
}

/// Finish what a pass that was stopped in the middle left set aside.
fn finish_left(git_dir: &Path) {
    for (name, path) in super::headroom::children(git_dir, true) {
        if name.starts_with(ASIDE) {
            if let Err(e) = std::fs::remove_dir_all(&path) {
                tracing::warn!(path = %path.display(), "cleanup: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests;
