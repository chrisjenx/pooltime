//! Folders in a `.claude/worktrees/` that git no longer knows: empty ones that a build tool made
//! again after the removal, or a leftover whose `.git` leads nowhere. Empty folders go by
//! themselves; of any with a file in it somebody has to hear.

use super::*;

/// The keep reason of one with files, which the server's notice knows it by.
pub const LOST: &str = "git no longer knows it, and it still has files";

/// Files and folders looked through in one of them.
const WALK_BUDGET: usize = IGNORED_WALK_BUDGET;

/// What such a folder holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    /// Folders only.
    Empty,
    /// A file, or something in it couldn't be read.
    Files,
}

/// Those of the checkout at `repo_path`, whose `git worktree list` has `entries`. One with a
/// repository of its own, or a worktree of another, isn't lost, nor one that holds a worktree
/// (`feat/a`).
pub(super) fn find(repo: &str, repo_path: &Path, entries: &[Entry]) -> Vec<Worktree> {
    // Behind a link it is somebody's own folder, not Claude Code's.
    let plain = |rel| std::fs::symlink_metadata(repo_path.join(rel)).is_ok_and(|m| m.is_dir());
    if !plain(".claude") || !plain(".claude/worktrees") {
        return Vec::new();
    }
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let folder = real(&repo_path.join(".claude/worktrees"));
    let theirs = entries.iter().filter(|e| !e.prunable);
    let theirs: Vec<PathBuf> = theirs.map(|e| real(&e.path)).collect();
    let known = |p: &Path| theirs.iter().any(|t| t.starts_with(p));
    let Ok(rd) = std::fs::read_dir(&folder) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|p| !known(p) && git_leads_nowhere(p))
        .map(|path| {
            let (touched, holds) = look(&path);
            Worktree {
                repo: repo.to_owned(),
                repo_path: repo_path.to_path_buf(),
                path,
                branch: None,
                locked: false,
                dirty: true,
                unpushed: true,
                merged: false,
                touched,
                local_files: false,
                uncommitted: true,
                edited: None,
                default_branch: None,
                tracked_changes: true,
                own_commits: false,
                upstream_gone: false,
                in_default: false,
                head: None,
                lock_reason: None,
                has_git: false,
                has_upstream: None,
                merged_pr: None,
                ignored_local: None,
                hidden_work: None,
                claimed: true,
                by: By::Session,
                by_hand: false,
                lost: Some(holds),
            }
        })
        .collect()
}

/// `dir` has no `.git`, or one that names a folder which is gone.
fn git_leads_nowhere(dir: &Path) -> bool {
    let gone = |p: &Path| {
        std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    };
    let dot_git = dir.join(".git");
    if gone(&dot_git) {
        return true;
    }
    let file = std::fs::symlink_metadata(&dot_git).is_ok_and(|m| m.is_file());
    let text = file
        .then(|| std::fs::read_to_string(&dot_git).ok())
        .flatten();
    let to = text
        .as_deref()
        .and_then(|t| t.trim().strip_prefix("gitdir:"));
    to.is_some_and(|to| gone(&dir.join(to.trim())))
}

/// When anything in `dir` was last written, `None` when that can't be told, and what it holds.
fn look(dir: &Path) -> (Option<SystemTime>, Lost) {
    let mut holds = Lost::Empty;
    let mut newest = None;
    let mut left = WALK_BUDGET;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let time = |p: &Path| std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok();
        let (Some(at), Ok(rd)) = (time(&d), std::fs::read_dir(&d)) else {
            return (None, Lost::Files);
        };
        newest = newest.max(Some(at));
        for e in rd {
            left = left.saturating_sub(1);
            let Some((path, kind)) = (e.ok()).and_then(|e| Some((e.path(), e.file_type().ok()?)))
            else {
                return (None, Lost::Files);
            };
            if left == 0 {
                return (None, Lost::Files);
            }
            if kind.is_dir() {
                todo.push(path);
                continue;
            }
            holds = Lost::Files;
            let Some(at) = time(&path) else {
                return (None, Lost::Files);
            };
            newest = newest.max(Some(at));
        }
    }
    (newest, holds)
}

/// Remove the folders in `dir` and `dir` itself, and nothing else: a file that appeared meanwhile
/// stays with the folders that lead to it.
pub(super) fn remove_empty(dir: &Path) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            remove_empty(&e.path())?;
        }
    }
    std::fs::remove_dir(dir)
}
