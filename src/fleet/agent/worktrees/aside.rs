//! A worktree waits for its end beside its place, under a name nobody has: renamed in one step, so that
//! whoever finds it by its path has it whole or not at all, and looked at once more there. Git's own files
//! still name its place meanwhile: should the agent end here, it takes another rename to have all as it was.

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::*;
use crate::fleet::agent::cleanup::live::pid_alive;

/// What follows its name then, before the agent's process id and something random.
const MARK: &str = ".removing-";

/// Those this process has in hand.
static ONGOING: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn ongoing() -> MutexGuard<'static, Option<HashSet<PathBuf>>> {
    ONGOING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One that is put aside, until dropped.
pub(super) struct Aside {
    pub(super) at: PathBuf,
}

impl Aside {
    pub(super) fn put(place: &Path) -> anyhow::Result<Aside> {
        let mut name = place.file_name().context("no name")?.to_owned();
        let (pid, random) = (std::process::id(), crate::util::random_hex(6));
        name.push(format!("{MARK}{pid}-{random}"));
        let aside = Aside {
            at: place.with_file_name(name),
        };
        ongoing().get_or_insert_default().insert(aside.at.clone());
        std::fs::rename(place, &aside.at).context("put it aside")?;
        Ok(aside)
    }
}

impl Drop for Aside {
    fn drop(&mut self) {
        ongoing().get_or_insert_default().remove(&self.at);
    }
}

/// Where the worktree belongs that is put aside at `path`, and the process that did it; `None` for any
/// other path.
fn parts(path: &Path) -> Option<(PathBuf, u32)> {
    let (name, rest) = path.file_name()?.to_str()?.rsplit_once(MARK)?;
    let (pid, random) = rest.split_once('-')?;
    let hex = !random.is_empty() && random.bytes().all(|b| b.is_ascii_hexdigit());
    (hex && !name.is_empty()).then_some((path.with_file_name(name), pid.parse().ok()?))
}

pub(super) fn place_of(path: &Path) -> Option<PathBuf> {
    parts(path).map(|(place, _)| place)
}

/// The worktree `wt` as it is now, with its folder at `aside`.
pub(super) fn look(wt: &Worktree, aside: &Path) -> Option<Worktree> {
    let mut entries = entries(&wt.repo_path).ok()?;
    for e in entries.iter_mut().filter(|e| e.path == wt.path) {
        (e.path, e.prunable) = (aside.to_path_buf(), false);
    }
    let found = inspect_all(&wt.repo, &wt.repo_path, entries, Some(aside));
    found.into_iter().next()
}

/// Put the one at `aside` in its `place` again. Where there is something else by now, it stays, and git
/// is told where it is.
pub(super) fn bring_back(repo: &Path, aside: &Path, place: &Path) -> anyhow::Result<()> {
    // Over an empty folder too, and over nothing else.
    let back = std::fs::rename(aside, place);
    let at = if back.is_ok() { place } else { aside };
    let known = || {
        let all = entries(repo).unwrap_or_default();
        all.iter().any(|e| e.path == at && !e.prunable)
    };
    // What a removal left that failed in the middle is no worktree any more, nor is one whose folder in
    // git somebody's new one has: a repair would take it from that.
    if !lost::git_leads_nowhere(at) && !lost::replaced(at) && !known() {
        let out = git(repo, &["worktree", "repair", &at.to_string_lossy()]);
        if !known() {
            let why = out.map(|o| String::from_utf8_lossy(&o.stderr).trim().to_owned());
            tracing::warn!("git doesn't know the worktree {}: {why:?}", at.display());
        }
    }
    back.context("its place is taken")
}

/// How long a process may have one in hand: its id can be another's by then.
const LONGEST: Duration = Duration::from_secs(86_400);

/// Nobody has the one at `aside` in hand, which the process `pid` put there.
fn left(aside: &Path, pid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    if pid == std::process::id() {
        return !ongoing().as_ref().is_some_and(|o| o.contains(aside));
    }
    let moved = std::fs::symlink_metadata(aside).map(|m| m.ctime());
    let moved = moved.ok().and_then(|t| u64::try_from(t).ok());
    let now = crate::util::now_ms() / 1000;
    !pid_alive(pid) || moved.is_some_and(|t| now.saturating_sub(t) > LONGEST.as_secs())
}

/// Bring back those of the checkout at `repo`, whose `git worktree list` has `entries`, that an agent
/// left aside when it ended, or couldn't bring back. Whether anything changed.
pub(super) fn recover(repo: &Path, entries: &[Entry]) -> bool {
    let mut changed = false;
    for e in entries.iter().skip(1) {
        let (place, aside) = match place_of(&e.path) {
            Some(place) => (place, Some(e.path.clone())),
            // Git calls a locked one never prunable.
            None if e.prunable || lost::gone(&e.path) => (e.path.clone(), beside(&e.path)),
            None => continue,
        };
        let aside = aside.filter(|a| a.is_dir());
        let Some(aside) = aside.filter(|a| parts(a).is_some_and(|(_, pid)| left(a, pid))) else {
            continue;
        };
        match bring_back(repo, &aside, &place) {
            Ok(()) => tracing::info!("the worktree {} is in its place again", place.display()),
            Err(why) => tracing::debug!("the worktree {} stays: {why:#}", aside.display()),
        }
        changed = true;
    }
    changed
}

/// The one that is put aside from `place`.
fn beside(place: &Path) -> Option<PathBuf> {
    let all = std::fs::read_dir(place.parent()?).ok()?;
    let mut all = all.flatten().map(|e| e.path());
    all.find(|p| place_of(p).is_some_and(|its| its == place))
}
