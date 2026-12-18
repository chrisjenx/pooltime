//! Linked git worktrees of the agent's repos: what state each is in, and whether the cleanup
//! policy may remove it. Everything here blocks (it runs git); call it off the async threads.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{bail, Context};

use crate::fleet::git::{git, git_out};
use crate::util::human_duration;

/// One linked worktree (never a repo's main checkout). Anything git could not answer is set to
/// the value that keeps the worktree.
#[derive(Clone, Debug, PartialEq)]
pub struct Worktree {
    pub repo: String,
    /// The repo's main checkout, where `git worktree remove` runs.
    pub repo_path: PathBuf,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub locked: bool,
    /// Uncommitted changes or untracked files.
    pub dirty: bool,
    /// Commits on HEAD that no remote ref has.
    pub unpushed: bool,
    /// HEAD is in the remote default branch, or the branch's upstream is gone with nothing
    /// unpushed.
    pub merged: bool,
    /// Newest mtime of the worktree root and its git HEAD files.
    pub touched: Option<SystemTime>,
    /// Short name of the remote default branch (`main`), never deleted locally.
    pub default_branch: Option<String>,
    /// Changes to tracked files (staged or not); untracked and ignored files don't count.
    pub tracked_changes: bool,
    /// The branch has commits it didn't start from (its reflog's first entry), so "in the
    /// default branch" means its work landed, not that nothing was done yet.
    pub own_commits: bool,
    /// The branch's upstream is gone (deleted after a merge, say).
    pub upstream_gone: bool,
}

impl Worktree {
    /// Its work really landed: commits of its own now in the default branch, or its upstream
    /// deleted with nothing unpushed. A fresh worktree with no commits is not merged here.
    pub fn work_landed(&self) -> bool {
        (self.merged && self.own_commits) || (self.upstream_gone && !self.unpushed)
    }

    pub fn idle(&self, now: SystemTime) -> Option<Duration> {
        self.touched
            .map(|t| now.duration_since(t).unwrap_or(Duration::ZERO))
    }

    /// Whether a session or process working directory lies inside this worktree.
    pub fn contains_any(&self, cwds: &[PathBuf]) -> bool {
        let canon = self.path.canonicalize().ok();
        cwds.iter()
            .any(|c| c.starts_with(&self.path) || canon.as_ref().is_some_and(|p| c.starts_with(p)))
    }
}

/// Why the policy keeps a worktree; empty means it may be removed.
pub fn keep_reasons(
    wt: &Worktree,
    in_use: bool,
    idle: Option<Duration>,
    min_idle: Duration,
) -> Vec<String> {
    let mut why = Vec::new();
    if wt.locked {
        why.push("locked".to_owned());
    }
    if wt.dirty {
        why.push("uncommitted changes".to_owned());
    }
    if wt.unpushed {
        why.push("unpushed commits".to_owned());
    }
    if !wt.merged {
        why.push("not merged".to_owned());
    }
    if in_use {
        why.push("in use".to_owned());
    }
    match idle {
        None => why.push("idle time unknown".to_owned()),
        Some(d) if d < min_idle => why.push(format!(
            "idle {} (< {})",
            human_duration(d),
            human_duration(min_idle)
        )),
        Some(_) => {}
    }
    why
}

/// `merged, clean, idle 3d`.
pub fn removal_reason(idle: Option<Duration>) -> String {
    format!(
        "merged, clean, idle {}",
        idle.map_or_else(|| "?".to_owned(), human_duration)
    )
}

#[derive(Debug, Default, PartialEq)]
struct Entry {
    path: PathBuf,
    branch: Option<String>,
    bare: bool,
    locked: bool,
    prunable: bool,
}

/// `git worktree list --porcelain`: blank-line separated records, main checkout first.
fn parse_porcelain(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut cur: Option<Entry> = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            out.extend(cur.take());
            cur = Some(Entry {
                path: PathBuf::from(p),
                ..Default::default()
            });
            continue;
        }
        let Some(e) = cur.as_mut() else { continue };
        if let Some(b) = line.strip_prefix("branch ") {
            e.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_owned());
        } else if line == "bare" {
            e.bare = true;
        } else if line == "locked" || line.starts_with("locked ") {
            e.locked = true;
        } else if line == "prunable" || line.starts_with("prunable ") {
            e.prunable = true;
        }
    }
    out.extend(cur);
    out
}

/// `refs/remotes/origin/main` for the repo's main remote (`origin`, else the first one), from
/// its `HEAD`, else `main` or `master`.
fn default_ref(repo: &Path) -> Option<String> {
    let remotes = git_out(repo, &["remote"])?;
    let remote = remotes
        .lines()
        .find(|r| *r == "origin")
        .or_else(|| remotes.lines().next())?
        .trim()
        .to_owned();
    let head = format!("refs/remotes/{remote}/HEAD");
    if let Some(r) = git_out(repo, &["symbolic-ref", "-q", &head]) {
        let r = r.trim();
        if !r.is_empty() {
            return Some(r.to_owned());
        }
    }
    ["main", "master"].into_iter().find_map(|b| {
        let r = format!("refs/remotes/{remote}/{b}");
        git_out(repo, &["rev-parse", "--verify", "-q", &r]).map(|_| r)
    })
}

/// The linked worktrees of the repo checked out at `repo_path`.
pub fn discover(repo: &str, repo_path: &Path) -> anyhow::Result<Vec<Worktree>> {
    let out = git(repo_path, &["worktree", "list", "--porcelain"])
        .with_context(|| format!("run git in {}", repo_path.display()))?;
    if !out.status.success() {
        bail!(
            "git worktree list in {}: {}",
            repo_path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let entries = parse_porcelain(&String::from_utf8_lossy(&out.stdout));
    let default = default_ref(repo_path);
    let default_branch = default
        .as_deref()
        .and_then(|r| r.strip_prefix("refs/remotes/")?.split_once('/'))
        .map(|(_, b)| b.to_owned());
    Ok(entries
        .into_iter()
        .skip(1)
        .filter(|e| !e.bare && !e.prunable && e.path.is_dir())
        .map(|e| {
            inspect(
                repo,
                repo_path,
                e,
                default.as_deref(),
                default_branch.clone(),
            )
        })
        .collect())
}

fn inspect(
    repo: &str,
    repo_path: &Path,
    e: Entry,
    default: Option<&str>,
    default_branch: Option<String>,
) -> Worktree {
    let wt = &e.path;
    let dirty = git_out(
        wt,
        &[
            "status",
            "--porcelain",
            "--ignored=matching",
            "--untracked-files=normal",
        ],
    )
    .is_none_or(|s| dirty_or_local(&s));
    let unpushed = git_out(
        wt,
        &["rev-list", "--max-count=1", "HEAD", "--not", "--remotes"],
    )
    .is_none_or(|s| !s.trim().is_empty());
    let in_default = default.is_some_and(|d| {
        git(wt, &["merge-base", "--is-ancestor", "HEAD", d]).is_ok_and(|o| o.status.success())
    });
    let gone = upstream_gone(wt, e.branch.as_deref());
    let merged = in_default || (!unpushed && gone);
    let tracked_changes = git_out(wt, &["status", "--porcelain", "--untracked-files=no"])
        .is_none_or(|s| !s.trim().is_empty());
    let own_commits = own_commits(wt, e.branch.as_deref());
    Worktree {
        tracked_changes,
        own_commits,
        upstream_gone: gone,
        repo: repo.to_owned(),
        repo_path: repo_path.to_path_buf(),
        touched: last_touched(wt),
        path: e.path.clone(),
        branch: e.branch,
        locked: e.locked,
        dirty,
        unpushed,
        merged,
        default_branch,
    }
}

/// Whether `git status --porcelain --ignored=matching` output means the worktree must be kept:
/// any change or untracked file, or a git-ignored file that holds this machine's own setup or
/// secrets (`.env*`, local Claude settings, `local.properties`), which removal would lose.
fn dirty_or_local(status: &str) -> bool {
    status
        .lines()
        .filter(|l| !l.trim().is_empty())
        .any(|l| l.strip_prefix("!! ").is_none_or(is_local_file))
}

fn is_local_file(path: &str) -> bool {
    let path = path.trim_end_matches('/');
    let name = path.rsplit('/').next().unwrap_or(path);
    name.starts_with(".env")
        || name == "CLAUDE.local.md"
        || name == "local.properties"
        || path.ends_with(".claude/settings.local.json")
}

/// HEAD is not where the branch started (the oldest entry of its reflog). Unknown: false.
fn own_commits(wt: &Path, branch: Option<&str>) -> bool {
    let Some(b) = branch else { return false };
    let r = format!("refs/heads/{b}");
    let Some(log) = git_out(wt, &["reflog", "show", "--format=%H", &r]) else {
        return false;
    };
    let Some(start) = log.lines().map(str::trim).rfind(|l| !l.is_empty()) else {
        return false;
    };
    git_out(wt, &["rev-parse", "HEAD"]).is_some_and(|h| h.trim() != start)
}

/// How long ago the worktree's tracked files and its index last changed (their newest mtime).
/// `None` when git can't list them. Blocking: stats every tracked file.
pub fn tracked_idle(wt: &Path, now: SystemTime) -> Option<Duration> {
    let files = git_out(wt, &["ls-files", "-z"])?;
    let index = git_out(wt, &["rev-parse", "--git-path", "index"]).map(|p| wt.join(p.trim()))?;
    let newest = files
        .split('\0')
        .filter(|f| !f.is_empty())
        .map(|f| wt.join(f))
        .chain([index, wt.to_path_buf()])
        .filter_map(|p| std::fs::symlink_metadata(p).ok()?.modified().ok())
        .max()?;
    Some(now.duration_since(newest).unwrap_or(Duration::ZERO))
}

fn upstream_gone(wt: &Path, branch: Option<&str>) -> bool {
    let Some(b) = branch else { return false };
    let r = format!("refs/heads/{b}");
    git_out(
        wt,
        &["for-each-ref", "--format=%(upstream)|%(upstream:track)", &r],
    )
    .is_some_and(|s| {
        let (up, track) = s.trim().split_once('|').unwrap_or(("", ""));
        !up.is_empty() && track.contains("gone")
    })
}

/// Newest mtime among the worktree root, its `.git` file and the HEAD files in its git dir: a
/// commit, checkout or new top-level file all move it; a deep edit leaves the tree dirty instead.
fn last_touched(wt: &Path) -> Option<SystemTime> {
    let dot_git = wt.join(".git");
    let mut paths = vec![wt.to_path_buf(), dot_git.clone()];
    if let Some(gitdir) = std::fs::read_to_string(&dot_git).ok().and_then(|s| {
        s.trim()
            .strip_prefix("gitdir:")
            .map(|g| g.trim().to_owned())
    }) {
        let gitdir = wt.join(gitdir);
        paths.push(gitdir.join("HEAD"));
        paths.push(gitdir.join("logs").join("HEAD"));
    }
    paths
        .iter()
        .filter_map(|p| std::fs::symlink_metadata(p).ok()?.modified().ok())
        .max()
}

/// The worktree's state right now, for a last check before removing it.
pub fn recheck(wt: &Worktree) -> Option<Worktree> {
    discover(&wt.repo, &wt.repo_path)
        .ok()?
        .into_iter()
        .find(|w| w.path == wt.path)
}

/// `git worktree remove` (which itself refuses a dirty tree), then a safe `git branch -d` of its
/// branch unless that is the default branch. A failed branch delete is not an error.
pub fn remove(wt: &Worktree) -> anyhow::Result<()> {
    let path = wt.path.to_string_lossy();
    let out = git(&wt.repo_path, &["worktree", "remove", &path]).context("run git")?;
    if !out.status.success() {
        bail!(
            "git worktree remove {path}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    if let Some(b) = wt.branch.as_deref() {
        if wt.default_branch.as_deref() != Some(b) {
            match git(&wt.repo_path, &["branch", "-d", b]) {
                Ok(o) if o.status.success() => {}
                Ok(o) => tracing::debug!(
                    branch = b,
                    "kept branch: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                ),
                Err(e) => tracing::debug!(branch = b, "kept branch: {e}"),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn porcelain_records() {
        let text = "worktree /r/app\nHEAD abc\nbranch refs/heads/main\n\n\
                    worktree /r/app/.wt/a\nHEAD def\nbranch refs/heads/feat/a\nlocked on usb\n\n\
                    worktree /r/app/.wt/b\nHEAD 123\ndetached\nprunable gitdir file points to non-existent location\n\n";
        let e = parse_porcelain(text);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].branch.as_deref(), Some("main"));
        assert_eq!(e[1].path, PathBuf::from("/r/app/.wt/a"));
        assert_eq!(e[1].branch.as_deref(), Some("feat/a"));
        assert!(e[1].locked && !e[1].prunable);
        assert!(e[2].branch.is_none() && e[2].prunable);
    }

    pub(crate) fn safe() -> Worktree {
        Worktree {
            repo: "app".into(),
            repo_path: "/r/app".into(),
            path: "/r/app/.wt/a".into(),
            branch: Some("feat/a".into()),
            locked: false,
            dirty: false,
            unpushed: false,
            merged: true,
            touched: None,
            default_branch: Some("main".into()),
            tracked_changes: false,
            own_commits: true,
            upstream_gone: false,
        }
    }

    const DAY: Duration = Duration::from_secs(86_400);

    #[test]
    fn only_a_merged_clean_pushed_idle_unused_unlocked_worktree_may_go() {
        let idle = Some(2 * DAY);
        assert!(keep_reasons(&safe(), false, idle, DAY).is_empty());

        let cases: [(&str, Worktree, bool, Option<Duration>); 7] = [
            (
                "uncommitted changes",
                Worktree {
                    dirty: true,
                    ..safe()
                },
                false,
                idle,
            ),
            (
                "unpushed commits",
                Worktree {
                    unpushed: true,
                    ..safe()
                },
                false,
                idle,
            ),
            (
                "not merged",
                Worktree {
                    merged: false,
                    ..safe()
                },
                false,
                idle,
            ),
            (
                "locked",
                Worktree {
                    locked: true,
                    ..safe()
                },
                false,
                idle,
            ),
            ("in use", safe(), true, idle),
            (
                "idle 5h (< 1d)",
                safe(),
                false,
                Some(Duration::from_secs(5 * 3600)),
            ),
            ("idle time unknown", safe(), false, None),
        ];
        for (why, wt, in_use, idle) in cases {
            assert_eq!(keep_reasons(&wt, in_use, idle, DAY), vec![why.to_owned()]);
        }
    }

    #[test]
    fn cwd_inside_the_worktree_is_in_use() {
        let wt = safe();
        assert!(wt.contains_any(&["/r/app/.wt/a/src".into()]));
        assert!(wt.contains_any(&["/r/app/.wt/a".into()]));
        assert!(!wt.contains_any(&["/r/app/.wt/ab".into(), "/r/app".into()]));
    }

    #[test]
    fn durations_and_reasons() {
        assert_eq!(human_duration(Duration::from_secs(40)), "40s");
        assert_eq!(human_duration(Duration::from_secs(600)), "10m");
        assert_eq!(human_duration(Duration::from_secs(7200)), "2h");
        assert_eq!(removal_reason(Some(3 * DAY)), "merged, clean, idle 3d");
    }

    #[test]
    fn status_lines_decide_dirty_or_local() {
        assert!(!dirty_or_local(""));
        assert!(!dirty_or_local("!! target/\n!! node_modules/\n"));
        assert!(dirty_or_local("!! target/\n!! .env\n"));
        assert!(dirty_or_local(" M src/a.rs\n!! target/\n"));
        assert!(dirty_or_local("M  src/a.rs"));
        assert!(dirty_or_local("?? new.txt\n"));
    }

    #[test]
    fn machine_local_ignored_files_keep_a_worktree() {
        for keep in [
            ".env",
            "app/.env.local",
            "CLAUDE.local.md",
            "android/local.properties",
            ".claude/settings.local.json",
        ] {
            assert!(is_local_file(keep), "{keep}");
        }
        for drop in [
            "target/",
            "node_modules/",
            "build/out.env.txt",
            ".claude/settings.json",
        ] {
            assert!(!is_local_file(drop), "{drop}");
        }
    }
}
