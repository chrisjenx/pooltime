//! Untracked files that hold nothing of a worktree's own: what a tool keeps there and makes again,
//! and copies of the main checkout's setup files. They don't keep a worktree, and go with it.

use super::*;

/// What tells a folder of files that its tool makes again, whatever it is called
/// (<https://bford.info/cachedir/>): Swift's package manager, cargo and uv write one.
const TAG: &str = "CACHEDIR.TAG";
const TAG_STARTS: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// Folders only a tool makes, under a name no one else uses. Not `build` or `target`: untracked and
/// not ignored, one may be anybody's. Nor `node_modules`: test data of JavaScript tools has some
/// written by hand, which the project then tells git not to ignore.
const TOOL_DIRS: [&str; 3] = [".gradle", ".kotlin", "__pycache__"];
const TOOL_FILES: [&str; 2] = [".DS_Store", ".metadata_never_index"];

/// A setup file is never larger.
const COPY_MAX: u64 = 1 << 20;

/// `file`, in the worktree `wt`, is one of this machine's own (`.env`, …) and the checkout at
/// `main` has the same, byte for byte, at the same place.
pub(super) fn copy_of_main(wt: &Path, main: &Path, file: &Path) -> bool {
    let Ok(rel) = file.strip_prefix(wt) else {
        return false;
    };
    let plain =
        |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.len() <= COPY_MAX);
    let theirs = main.join(rel);
    if !is_local_file(&rel.to_string_lossy()) || !plain(file) || !plain(&theirs) {
        return false;
    }
    // One that a link leads to in the worktree itself goes with it.
    let apart = match (wt.canonicalize(), theirs.canonicalize()) {
        (Ok(wt), Ok(theirs)) => !theirs.starts_with(wt),
        _ => false,
    };
    let same = || Some(std::fs::read(file).ok()? == std::fs::read(&theirs).ok()?);
    apart && same() == Some(true)
}

/// `file`, in the worktree `wt`, is the same, byte for byte, as one further up, which a build packed:
/// `app/build/assets/.env` of `app/assets/.env` or `app/.env`. That one is judged by itself.
pub(super) fn copy_of_outer(wt: &Path, file: &Path) -> bool {
    let plain =
        |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.len() <= COPY_MAX);
    let (Ok(rel), Ok(real)) = (file.strip_prefix(wt), wt.canonicalize()) else {
        return false;
    };
    if !plain(file) {
        return false;
    }
    let names: Vec<_> = rel.iter().collect();
    // Without some of the folders that lead to it. No link may lead to it: that isn't another file.
    let mut outer = (0..names.len()).flat_map(|from| {
        let names = &names;
        (from + 1..names.len()).map(move |to| -> std::path::PathBuf {
            names[..from].iter().chain(&names[to..]).collect()
        })
    });
    outer.any(|rel| {
        let other = wt.join(&rel);
        is_local_file(&rel.to_string_lossy())
            && plain(&other)
            && other.canonicalize().is_ok_and(|p| p == real.join(&rel))
            && matches!((std::fs::read(file), std::fs::read(&other)), (Ok(a), Ok(b)) if a == b)
    })
}

/// `path`, which git doesn't track in the worktree `wt`, is nothing but that. False when it can't
/// be told.
pub(super) fn only_leftovers(wt: &Path, main: &Path, path: &Path, budget: &mut Budget) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let name = path.file_name().and_then(|n| n.to_str());
    let named = |names: &[&str]| name.is_some_and(|n| names.contains(&n));
    if meta.is_file() {
        return named(&TOOL_FILES) || copy_of_main(wt, main, path);
    }
    if !meta.is_dir() {
        return false;
    }
    if named(&TOOL_DIRS) || tagged(path) {
        return holds_local(wt, main, path, budget).is_none();
    }
    // Git names only the topmost folder without a tracked file.
    let Ok(rd) = std::fs::read_dir(path) else {
        return false;
    };
    for e in rd {
        let Some(left) = budget.entries.checked_sub(1) else {
            return false;
        };
        budget.entries = left;
        if !e.is_ok_and(|e| only_leftovers(wt, main, &e.path(), budget)) {
            return false;
        }
    }
    true
}

fn tagged(dir: &Path) -> bool {
    let tag = dir.join(TAG);
    std::fs::symlink_metadata(&tag).is_ok_and(|m| m.is_file() && m.len() <= COPY_MAX)
        && std::fs::read(&tag).is_ok_and(|t| t.starts_with(TAG_STARTS))
}

/// The untracked files and folders of `wt`, as they are now, all of them leftovers; an error when
/// there is any other change.
pub(super) fn find(wt: &Path, main: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let status = status(wt).context("git status")?;
    let mut budget = Budget::default();
    if uncommitted(wt, main, &status, &mut budget) {
        bail!("uncommitted changes");
    }
    let untracked = status
        .lines()
        .filter_map(|l| super::plain(l.strip_prefix("?? ")?));
    Ok(untracked
        .map(|p| wt.join(p.trim_end_matches('/')))
        .collect())
}

/// Delete them. [`super::remove`] then has git look again, which refuses when anything else came up.
pub(super) fn remove(all: &[PathBuf]) -> std::io::Result<()> {
    for path in all {
        // Links in it are removed, never followed.
        match std::fs::symlink_metadata(path)?.is_dir() {
            true => std::fs::remove_dir_all(path)?,
            false => std::fs::remove_file(path)?,
        }
    }
    Ok(())
}
