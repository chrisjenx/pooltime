//! Folders in a `.claude/worktrees/` that git no longer knows: empty ones that a build tool made
//! again after the removal, or a leftover whose `.git` leads nowhere. Empty folders and those with
//! nothing but build output go by themselves; of any with another file in it somebody has to hear.

use super::*;

/// The keep reason of one with files, which the server's notice knows it by.
pub const LOST: &str = "git no longer knows it, and it still has files";

/// Folders that hold what a build or an IDE writes and makes again, once the project's own rules
/// ignore them too.
const OUTPUT: [&str; 8] = [
    "build",
    "target",
    ".build",
    ".gradle",
    ".kotlin",
    "DerivedData",
    "node_modules",
    "__pycache__",
];

/// What such a folder holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    /// Folders only.
    Empty,
    /// Nothing but build output ([`is_output`]) that the main checkout's rules ignore.
    Output,
    /// Another file, or something in it couldn't be read.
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
        .filter(|p| !known(p) && (git_leads_nowhere(p) || replaced(p)))
        .map(|path| {
            let (touched, holds) = look(&path, repo_path);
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

/// There is nothing at `p`.
pub(super) fn gone(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Git's folder for the worktree at `dir`, which its `.git` file names.
fn record(dir: &Path) -> Option<PathBuf> {
    let file = dir.join(".git");
    let plain = std::fs::symlink_metadata(&file).ok()?.is_file();
    let text = plain.then(|| std::fs::read_to_string(&file).ok())??;
    let to = text.strip_prefix("gitdir:")?.trim();
    dir.join(to).canonicalize().ok()
}

/// Where the worktree is whose folder in git is `record`.
fn place(record: &Path) -> Option<PathBuf> {
    let file = std::fs::read_to_string(record.join("gitdir")).ok()?;
    let file = record.join(file.trim_end_matches(['\n', '\r']));
    file.ends_with(".git")
        .then(|| file.parent().map(Path::to_path_buf))?
}

/// The same path; there needn't be anything.
fn same(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| Some(p.parent()?.canonicalize().ok()?.join(p.file_name()?));
    a == b || real(a).is_some_and(|a| Some(a) == real(b))
}

/// Another worktree has the folder in git that `dir` names: made where this one was, or copied.
pub(super) fn replaced(dir: &Path) -> bool {
    let Some(record) = record(dir) else {
        return false;
    };
    place(&record).is_some_and(|p| !same(&p, dir) && self::record(&p) == Some(record))
}

/// The `.git` of the worktree at `dir`, or put aside there, is the one that the checkout at `repo` made
/// for it. Git itself takes any other for it too, and then says what is so in that repository.
pub(super) fn is_its_own(dir: &Path, repo: &Path) -> bool {
    let Some(record) = record(dir) else {
        return false;
    };
    let all = git_out(repo, &["rev-parse", "--git-common-dir"])
        .map(|d| repo.join(d.trim_end_matches('\n')).join("worktrees"))
        .and_then(|d| d.canonicalize().ok());
    let here = |p: PathBuf| same(&p, dir) || aside::place_of(dir).is_some_and(|d| same(&p, &d));
    all.is_some()
        && record.parent() == all.as_deref()
        && place(&record).is_some_and(here)
        && !replaced(dir)
}

/// `dir` has no `.git`, or one that names a folder which is gone.
pub(super) fn git_leads_nowhere(dir: &Path) -> bool {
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

/// `rel`, a file's path in the folder, is what a build or an IDE writes by its place and name.
fn is_output(rel: &Path) -> bool {
    let names: Option<Vec<&str>> = rel.iter().map(|c| c.to_str()).collect();
    let Some((name, folders)) = names.as_deref().and_then(|n| n.split_last()) else {
        return false;
    };
    // `.env` and the like; and anything in a repository, or that repository itself.
    if is_local_file(&rel.to_string_lossy()) || *name == ".git" || folders.contains(&".git") {
        return false;
    }
    // Not what lies deeper in `.idea`: shelved changes do.
    if folders.last() == Some(&".idea") {
        return name.ends_with(".xml") || name.ends_with(".iml");
    }
    // Below `src` it may be a package of that name.
    let at = folders.iter().position(|f| OUTPUT.contains(f));
    at.is_some_and(|at| !folders[..at].contains(&"src"))
}

/// The checkout at `main` ignores and doesn't track any of `files`, paths in it that needn't exist.
/// False when that can't be told.
fn all_ignored(main: &Path, files: &[PathBuf]) -> bool {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    let child = crate::fleet::git::command()
        .arg("-C")
        .arg(main)
        .args(["check-ignore", "--stdin", "-z"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return false };
    let Some(mut to) = child.stdin.take() else {
        return false;
    };
    let mut names = Vec::new();
    for f in files {
        names.extend_from_slice(f.as_os_str().as_bytes());
        names.push(0);
    }
    // It answers while it reads: neither may wait for the other.
    let (sent, out) = std::thread::scope(|s| {
        let sending = s.spawn(move || to.write_all(&names).is_ok());
        let out = child.wait_with_output();
        (sending.join().unwrap_or(false), out)
    });
    let Ok(out) = out else { return false };
    let answered: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
    // Each ignored one, in their order, and what follows the last.
    sent && out.status.success()
        && answered.len() == files.len() + 1
        && (files.iter().zip(&answered)).all(|(f, a)| f.as_os_str().as_bytes() == *a)
}

/// When anything in `dir` was last written, `None` when that can't be told, and what it holds.
fn look(dir: &Path, main: &Path) -> (Option<SystemTime>, Lost) {
    let (newest, output) = walk(dir);
    let holds = match output {
        Some(files) if files.is_empty() => Lost::Empty,
        Some(files) if all_ignored(main, &files) => Lost::Output,
        _ => Lost::Files,
    };
    (newest, holds)
}

/// When anything in `dir` was last written, `None` when that can't be told; and its files, by their
/// paths in it, when all of them are build output by their names.
fn walk(dir: &Path) -> (Option<SystemTime>, Option<Vec<PathBuf>>) {
    let mut files = Some(Vec::new());
    let mut newest = None;
    let mut left = WALK_BUDGET;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let time = |p: &Path| std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok();
        let (Some(at), Ok(rd)) = (time(&d), std::fs::read_dir(&d)) else {
            return (None, None);
        };
        newest = newest.max(Some(at));
        for e in rd {
            left = left.saturating_sub(1);
            let Some((path, kind)) = (e.ok()).and_then(|e| Some((e.path(), e.file_type().ok()?)))
            else {
                return (None, None);
            };
            if left == 0 {
                return (None, None);
            }
            if kind.is_dir() {
                todo.push(path);
                continue;
            }
            let Some(at) = time(&path) else {
                return (None, None);
            };
            newest = newest.max(Some(at));
            let rel = path.strip_prefix(dir).ok().filter(|r| is_output(r));
            match (rel, &mut files) {
                (Some(rel), Some(files)) => files.push(rel.to_path_buf()),
                _ => files = None,
            }
        }
    }
    (newest, files)
}

/// Remove `dir`, which holds nothing but folders and build output, as it is now. Only those files
/// go: one that appeared meanwhile stays, with the folders that lead to it.
pub(super) fn remove(dir: &Path, main: &Path) -> anyhow::Result<()> {
    let files = walk(dir).1.filter(|f| f.is_empty() || all_ignored(main, f));
    let Some(files) = files else { bail!("{LOST}") };
    for f in files {
        std::fs::remove_file(dir.join(&f)).with_context(|| format!("remove {}", f.display()))?;
    }
    remove_empty(dir).context("remove empty folders")
}

/// Remove the folders in `dir` and `dir` itself, and nothing else: a file that appeared meanwhile
/// stays with the folders that lead to it.
fn remove_empty(dir: &Path) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            remove_empty(&e.path())?;
        }
    }
    std::fs::remove_dir(dir)
}
