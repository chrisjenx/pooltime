//! Linked git worktrees of the agent's repos: what state each is in, and whether the cleanup
//! policy may remove it. Everything here blocks (it runs git); call it off the async threads.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{bail, Context};

use super::cleanup::claims::By;
use crate::fleet::git::{git, git_out};
use crate::util::human_duration;

mod aside;
mod leftover;
mod lost;

pub use lost::{Lost, LOST};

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
    /// Uncommitted changes or untracked files, but for [`leftover`]s.
    pub dirty: bool,
    /// Commits on HEAD that no remote ref has.
    pub unpushed: bool,
    /// HEAD is in the remote default branch, or the branch's upstream is gone with nothing
    /// unpushed.
    pub merged: bool,
    /// Newest mtime of the worktree root and its git HEAD files.
    pub touched: Option<SystemTime>,
    /// It holds git-ignored files of this machine's own (`.env*`, ...); then it is `dirty` too.
    pub local_files: bool,
    /// It has changes or untracked files that git doesn't ignore, or git couldn't say.
    pub uncommitted: bool,
    /// Newest mtime of its changed, untracked and [`Self::local_files`].
    pub edited: Option<SystemTime>,
    /// Short name of the remote default branch (`main`), never deleted locally.
    pub default_branch: Option<String>,
    /// Changes to tracked files (staged or not); untracked and ignored files don't count.
    pub tracked_changes: bool,
    /// The branch has commits it didn't start from (its reflog's first entry), so "in the
    /// default branch" means its work landed, not that nothing was done yet.
    pub own_commits: bool,
    /// The branch's upstream is gone (deleted after a merge, say).
    pub upstream_gone: bool,
    /// HEAD is in the remote default branch.
    pub in_default: bool,
    /// The commit checked out.
    pub head: Option<String>,
    /// Why it is locked (`git worktree lock --reason`), when it is and one was given.
    pub lock_reason: Option<String>,
    /// It has a `.git` of its own; without one, git would answer for the main checkout.
    pub has_git: bool,
    /// The branch has (or had) an upstream: it was pushed at some point. `None` when git
    /// couldn't say (then it is kept).
    pub has_upstream: Option<bool>,
    /// The newest merged pull request of its branch whose head is exactly this worktree's HEAD
    /// (a squash merge leaves no ancestry to find); filled in by a cleanup pass.
    pub merged_pr: Option<u64>,
    /// Why its git-ignored folders keep it: one holds a repo or worktree of its own (a `.git`)
    /// or a machine-local file (`.env*`, ...), which `git worktree remove` would delete with
    /// it, or one couldn't be searched, or they were too big to search. `None`: nothing found.
    pub ignored_local: Option<&'static str>,
    /// Work `git status` doesn't show: a rebase, merge, cherry-pick, revert or bisect in the
    /// middle, a repository in a folder with tracked files, a ref of its own, or a file git was told
    /// to overlook changes to. Or that couldn't be told.
    pub hidden_work: Option<&'static str>,
    /// Some session on this machine has it, or nobody could tell ([`super::cleanup::claims`],
    /// filled in by a cleanup pass).
    pub claimed: bool,
    /// Who has it, when it is [`Self::claimed`].
    pub by: By,
    /// In a project outside the agent's list, and not in a `.claude/worktrees/`: someone may
    /// have made it by hand for good, so it is never removed.
    pub by_hand: bool,
    /// Not a worktree any more: a folder git no longer knows, and what it holds.
    pub lost: Option<Lost>,
}

impl Worktree {
    /// Its work really landed: commits of its own now in the default branch, or its upstream
    /// deleted with nothing unpushed. A fresh worktree with no commits is not merged here.
    pub fn work_landed(&self) -> bool {
        (self.merged && self.own_commits) || (self.upstream_gone && !self.unpushed)
    }

    /// [`Self::work_landed`], also by a pull request that was squashed.
    pub fn work_done(&self) -> bool {
        self.work_landed() || self.merged_pr.is_some()
    }

    /// When anything in it last changed, deep edits too.
    pub fn changed(&self) -> Option<SystemTime> {
        self.touched.max(self.edited)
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

/// Which removal rule a worktree falls under, from the safest to the least safe; each has its
/// own idle limit. A detached HEAD with commits no ref or remote holds has none: never removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// HEAD is in the default branch, or a merged pull request's head is exactly HEAD.
    Merged,
    /// The branch's upstream was deleted and nothing is unpushed.
    UpstreamGone,
    /// HEAD is on some remote branch (an open pull request may still be worked on here).
    OnRemote,
    /// A subagent's worktree (`agent-<17 hex>`), never pushed; a backup ref keeps its commits.
    Subagent,
    /// A branch with commits only here; a backup ref keeps them.
    LocalBranch,
}

impl Tier {
    /// A backup ref (`refs/pooltime/kept/…`) must be written before removal: always, unless
    /// the work landed. A branch "on a remote" may only be on a stale remote-tracking ref (the
    /// remote branch deleted, never pruned), which the next prune drops with its commits.
    pub fn needs_backup(self) -> bool {
        !matches!(self, Tier::Merged | Tier::UpstreamGone)
    }

    fn label(self) -> &'static str {
        match self {
            Tier::Merged => "merged",
            Tier::UpstreamGone => "upstream gone, nothing unpushed",
            Tier::OnRemote => "on a remote, not merged",
            Tier::Subagent => "subagent worktree, never pushed",
            Tier::LocalBranch => "local commits only",
        }
    }
}

/// How long each tier must sit untouched before removal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub merged: Duration,
    pub on_remote: Duration,
    pub local: Duration,
    pub subagent: Duration,
    /// At most this for one in Claude's worktree folder.
    pub stale: Duration,
    /// One in Claude's worktree folder whose work landed, had only by sessions that are done or by
    /// subagents. One that no session has ([`Worktree::claimed`]) waits
    /// [`UNCLAIMED_QUIET`].
    pub unclaimed: Duration,
}

impl Limits {
    pub fn of(self, tier: Tier) -> Duration {
        match tier {
            Tier::Merged | Tier::UpstreamGone => self.merged,
            Tier::OnRemote => self.on_remote,
            Tier::LocalBranch => self.local,
            Tier::Subagent => self.subagent,
        }
    }

    /// How long `wt` must sit untouched. One of Claude's that no session has goes soon: who has
    /// one is asked, not guessed from the time ([`super::cleanup::claims`]). A subagent's waits longer while
    /// its session is there and may yet take the work over, unless that landed.
    fn for_worktree(self, wt: &Worktree, tier: Tier) -> Duration {
        let limit = self.of(tier);
        if !made_by_claude(&wt.path) {
            return limit;
        }
        let by = match wt.claimed {
            true => wt.by,
            false => By::Nobody,
        };
        let landed = matches!(tier, Tier::Merged | Tier::UpstreamGone);
        let left = match by {
            By::Session => false,
            By::Done => wt.work_done(),
            // Also when nothing was done in it: a reviewer's, say.
            By::Subagent => landed,
            By::Nobody => return UNCLAIMED_QUIET,
        };
        limit.min(if left { self.unclaimed } else { self.stale })
    }

    /// Every tier at `d` (tests, and event passes with no idle wait).
    pub fn all(d: Duration) -> Self {
        Limits {
            merged: d,
            on_remote: d,
            local: d,
            subagent: d,
            stale: d,
            unclaimed: d,
        }
    }
}

/// It lies in a `.claude/worktrees/`, where Claude Code makes them for sessions and subagents.
pub fn made_by_claude(path: &Path) -> bool {
    let parts: Vec<_> = path.iter().collect();
    parts
        .windows(3)
        .any(|w| w[0] == ".claude" && w[1] == "worktrees")
}

/// `agent-` and 17 lowercase hex digits: the folder Claude Code makes for a subagent's worktree.
pub fn subagent_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("agent-"))
        .is_some_and(|h| h.len() == 17 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A subagent's worktree that was never pushed.
fn subagent_unpushed(wt: &Worktree) -> bool {
    subagent_name(&wt.path) && wt.has_upstream == Some(false)
}

/// The worktree's removal tier; `None` for a detached HEAD whose commits nothing else holds.
pub fn tier(wt: &Worktree) -> Option<Tier> {
    if wt.in_default || wt.merged_pr.is_some() {
        Some(Tier::Merged)
    } else if wt.upstream_gone && !wt.unpushed {
        Some(Tier::UpstreamGone)
    } else if !wt.unpushed {
        Some(Tier::OnRemote)
    } else if subagent_unpushed(wt) {
        Some(Tier::Subagent)
    } else if wt.branch.is_some() {
        Some(Tier::LocalBranch)
    } else {
        None
    }
}

/// The lock is one whose process is gone (see [`crate::fleet::agent::cleanup::live::lock_stale`]).
pub fn stale_lock(wt: &Worktree) -> bool {
    wt.locked
        && crate::fleet::agent::cleanup::live::lock_stale(
            wt.lock_reason.as_deref(),
            &crate::fleet::agent::cleanup::live::pid_alive,
        )
}

/// Its session moved to another machine, and something in it didn't go along.
fn left_by_move(wt: &Worktree) -> bool {
    wt.locked && wt.lock_reason.as_deref() == Some(crate::fleet::agent::moves::git::LEFT_LOCK)
}

/// One that no session is known to have goes once nothing in it changed for this long. Claude Code
/// locks the ones it makes, and who works in one is seen; but whoever made one by hand shows only once
/// they work in it, and a name that a script puts together is never in the conversation. A new
/// worktree and a commit in it are all there is to see then, and they say nothing of what comes next:
/// hence a time, as short as a big checkout or a pause between two commands.
pub const UNCLAIMED_QUIET: Duration = Duration::from_secs(10 * 60);

/// Why the policy keeps a worktree; empty means it may be removed.
pub fn keep_reasons(
    wt: &Worktree,
    in_use: bool,
    idle: Option<Duration>,
    limits: &Limits,
) -> Vec<String> {
    let mut why = Vec::new();
    if let Some(holds) = wt.lost {
        if holds == Lost::Files {
            why.push(LOST.to_owned());
        }
        if in_use {
            why.push("in use".to_owned());
        }
        // Also when who has it can't be told.
        let limit = match wt.claimed {
            true => limits.stale,
            false => UNCLAIMED_QUIET,
        };
        match idle {
            None => why.push("idle time unknown".to_owned()),
            Some(d) if d < limit => why.push(format!(
                "idle {} (< {})",
                human_duration(d),
                human_duration(limit)
            )),
            Some(_) => {}
        }
        return why;
    }
    if wt.locked && !stale_lock(wt) {
        let why_locked = match left_by_move(wt) {
            true => LEFT_BY_MOVE,
            false => "locked",
        };
        why.push(why_locked.to_owned());
    }
    if wt.local_files {
        why.push(LOCAL_FILES.to_owned());
    }
    if wt.uncommitted || (wt.dirty && !wt.local_files) {
        why.push("uncommitted changes".to_owned());
    }
    if wt.has_upstream.is_none() {
        why.push("whether it was pushed is unknown".to_owned());
    }
    if let Some(why_ignored) = wt.ignored_local {
        why.push(why_ignored.to_owned());
    }
    if let Some(hidden) = wt.hidden_work {
        why.push(hidden.to_owned());
    }
    if wt.by_hand {
        why.push("outside .claude/worktrees, in a project not in the repos list".to_owned());
    }
    if !wt.has_git {
        why.push("no .git of its own".to_owned());
    }
    let tier = tier(wt);
    if tier.is_none() {
        why.push("detached, with commits on no branch or remote".to_owned());
    }
    if in_use {
        why.push("in use".to_owned());
    }
    let limit = tier.map_or(limits.merged, |t| limits.for_worktree(wt, t));
    match idle {
        None => why.push("idle time unknown".to_owned()),
        Some(d) if d < limit => why.push(match tier {
            Some(t @ (Tier::OnRemote | Tier::Subagent | Tier::LocalBranch)) => format!(
                "idle {} (< {}, {})",
                human_duration(d),
                human_duration(limit),
                t.label()
            ),
            _ => format!("idle {} (< {})", human_duration(d), human_duration(limit)),
        }),
        Some(_) => {}
    }
    why
}

/// `merged, clean, idle 3d`, `merged (PR #12), clean, idle 31m`, `local commits only, clean,
/// idle 31d`.
pub fn removal_reason(wt: &Worktree, idle: Option<Duration>) -> String {
    if wt.lost.is_some() {
        return format!(
            "only {}, which git no longer knows, idle {}",
            match wt.lost {
                Some(Lost::Output) => "build output",
                _ => "empty folders",
            },
            idle.map_or_else(|| "?".to_owned(), human_duration)
        );
    }
    let what = match (tier(wt), wt.merged_pr) {
        (Some(Tier::Merged), Some(n)) if !wt.in_default => format!("merged (PR #{n})"),
        (Some(t), _) => t.label().to_owned(),
        (None, _) => "?".to_owned(),
    };
    format!(
        "{what}, clean, idle {}",
        idle.map_or_else(|| "?".to_owned(), human_duration)
    )
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Entry {
    pub(super) path: PathBuf,
    head: Option<String>,
    branch: Option<String>,
    pub(super) bare: bool,
    locked: bool,
    lock_reason: Option<String>,
    pub(super) prunable: bool,
}

/// `git worktree list --porcelain`: blank-line separated records, main checkout first.
pub(super) fn parse_porcelain(text: &str) -> Vec<Entry> {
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
        } else if let Some(h) = line.strip_prefix("HEAD ") {
            e.head = Some(h.trim().to_owned());
        } else if line == "bare" {
            e.bare = true;
        } else if line == "locked" || line.starts_with("locked ") {
            e.locked = true;
            e.lock_reason = line
                .strip_prefix("locked ")
                .map(|r| r.trim().to_owned())
                .filter(|r| !r.is_empty());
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

/// The linked worktrees of the repo checked out at `repo_path`, and the folders among them that
/// are none any more ([`Worktree::lost`]).
pub fn discover(repo: &str, repo_path: &Path) -> anyhow::Result<Vec<Worktree>> {
    let mut entries = entries(repo_path)?;
    if aside::recover(repo_path, &entries) {
        entries = self::entries(repo_path)?;
    }
    let lost = lost::find(repo, repo_path, &entries);
    let mut out = inspect_all(repo, repo_path, entries, None);
    let now = SystemTime::now();
    for w in &mut out {
        if aside::place_of(&w.path).is_some() {
            // Nobody looks for it there: it stays until it can go back, or somebody has looked.
            w.hidden_work = Some(ASIDE);
        } else if quiet(w, now) && holds(w).is_empty() && unaccounted(&w.path) {
            w.hidden_work = Some(UNACCOUNTED);
        }
    }
    out.extend(lost);
    Ok(out)
}

/// What `git worktree list` says there.
fn entries(repo_path: &Path) -> anyhow::Result<Vec<Entry>> {
    let out = git(repo_path, &["worktree", "list", "--porcelain"])
        .with_context(|| format!("run git in {}", repo_path.display()))?;
    if !out.status.success() {
        bail!(
            "git worktree list in {}: {}",
            repo_path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(parse_porcelain(&String::from_utf8_lossy(&out.stdout)))
}

/// The linked worktrees of `entries`, or just the one at `only`.
fn inspect_all(
    repo: &str,
    repo_path: &Path,
    entries: Vec<Entry>,
    only: Option<&Path>,
) -> Vec<Worktree> {
    let default = default_ref(repo_path);
    let default_branch = default
        .as_deref()
        .and_then(|r| r.strip_prefix("refs/remotes/")?.split_once('/'))
        .map(|(_, b)| b.to_owned());
    entries
        .into_iter()
        .skip(1)
        .filter(|e| only.is_none_or(|p| e.path == p))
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
        .collect()
}

fn inspect(
    repo: &str,
    repo_path: &Path,
    e: Entry,
    default: Option<&str>,
    default_branch: Option<String>,
) -> Worktree {
    let wt = &e.path;
    let status = status(wt);
    let mut budget = Budget::default();
    let uncommitted =
        (status.as_deref()).is_none_or(|s| uncommitted(wt, repo_path, s, &mut budget));
    let local_files =
        (status.as_deref()).is_some_and(|s| local_files(wt, repo_path, s).next().is_some());
    let dirty = uncommitted || local_files;
    let ignored_local = match status.as_deref() {
        Some(s) => ignored_dirs_hold_local(wt, repo_path, s, budget),
        None => Some(IGNORED_UNSEARCHABLE),
    };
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
    let has_upstream = match e.branch.as_deref() {
        None => Some(false),
        Some(b) => git_out(
            wt,
            &[
                "for-each-ref",
                "--format=%(upstream)",
                &format!("refs/heads/{b}"),
            ],
        )
        .map(|s| !s.trim().is_empty()),
    };
    let has_git = std::fs::symlink_metadata(wt.join(".git")).is_ok();
    Worktree {
        ignored_local,
        hidden_work: match has_git && !lost::is_its_own(wt, repo_path) {
            true => Some(OTHER_GIT),
            false => hidden_work(wt).or_else(|| no_history(wt)),
        },
        by_hand: false,
        lost: None,
        claimed: true,
        by: By::Session,
        has_git,
        has_upstream,
        head: e.head.clone(),
        lock_reason: e.lock_reason.clone(),
        merged_pr: None,
        in_default,
        tracked_changes,
        own_commits,
        upstream_gone: gone,
        repo: repo.to_owned(),
        repo_path: repo_path.to_path_buf(),
        touched: last_touched(wt),
        edited: dirty
            .then(|| last_edited(wt, repo_path, status.as_deref().unwrap_or_default()))
            .flatten(),
        local_files,
        uncommitted,
        path: e.path.clone(),
        branch: e.branch,
        locked: e.locked,
        dirty,
        unpushed,
        merged,
        default_branch,
    }
}

/// What git says is changed, untracked or ignored in `wt`.
fn status(wt: &Path) -> Option<String> {
    git_out(
        wt,
        &[
            "status",
            "--porcelain",
            "--ignored=matching",
            "--untracked-files=normal",
        ],
    )
}

/// A name as [`status`] lists it. git puts one with a space in quotes as it is. `None` for one with
/// unusual characters, which it writes in another way: what that is, nobody is to guess.
fn plain(name: &str) -> Option<&str> {
    match name.strip_prefix('"') {
        Some(quoted) => quoted.strip_suffix('"').filter(|n| !n.contains('\\')),
        None => Some(name),
    }
}

/// Whether [`status`] lists a change or an untracked file that is no [`leftover`]. `main` is the
/// main checkout.
fn uncommitted(wt: &Path, main: &Path, status: &str, budget: &mut Budget) -> bool {
    let mut lines = status.lines().filter(|l| !l.trim().is_empty());
    lines.any(|l| match l.strip_prefix("?? ").and_then(plain) {
        Some(rel) => {
            let path = wt.join(rel.trim_end_matches('/'));
            !leftover::only_leftovers(wt, main, &path, budget)
        }
        None => !l.starts_with("!! "),
    })
}

/// The files of this machine's own that git ignores, in that output: `.env*`, local Claude
/// settings, `local.properties`, which removal would lose, unless the main checkout has the same.
fn local_files<'a>(wt: &'a Path, main: &'a Path, status: &'a str) -> impl Iterator<Item = &'a str> {
    let ignored = status.lines().filter_map(|l| l.strip_prefix("!! "));
    let ignored = ignored.map(|name| plain(name).unwrap_or(name));
    ignored.filter(move |p| is_own_file(wt, main, &wt.join(p)))
}

/// `path` in `wt` holds something of this machine's own that is nowhere else.
fn is_own_file(wt: &Path, main: &Path, path: &Path) -> bool {
    is_local_file(&path.to_string_lossy())
        && !only_sdk_paths(path)
        && !leftover::copy_of_main(wt, main, path)
        && !leftover::copy_of_outer(wt, path)
}

/// Keep reasons for work `git status` doesn't show.
pub const LEFT_BY_MOVE: &str =
    "locked, as its session moved away and something here didn't go along \
     (`git worktree unlock` before you remove it)";
pub const LOCAL_FILES: &str = "ignored files of this machine's own (.env or the like)";
pub const HALFWAY: &str = "in the middle of a rebase, merge or bisect";
pub const OVERLOOKED: &str = "git overlooks changes to some of its files";
pub const SUBMODULE: &str = "holds a submodule's checkout";
pub const SUBMODULE_FILES: &str = "holds files in the folder of a submodule";
pub const UNACCOUNTED: &str = "holds files that git says nothing of";
pub const INNER_REPO: &str = "holds another repo in a folder with tracked files";
/// All that git says of such a one is about that repository.
pub const OTHER_GIT: &str = "its .git is another repo's";
pub const NO_HISTORY: &str = "git keeps no history of what was checked out in it";
pub const OWN_REFS: &str = "has refs that go with it (refs/worktree)";
pub const ASIDE: &str = "a cleanup put it aside, and its place was taken";
pub const HIDDEN_UNKNOWN: &str = "whether git hides changes in it is unknown";

/// See [`Worktree::hidden_work`]. A paused rebase has a clean tree with its HEAD detached,
/// maybe on the default branch: it would count as merged.
fn hidden_work(wt: &Path) -> Option<&'static str> {
    let Some(gitdir) = git_out(wt, &["rev-parse", "--absolute-git-dir"]) else {
        return Some(HIDDEN_UNKNOWN);
    };
    let gitdir = Path::new(gitdir.trim_end_matches('\n'));
    let halfway = [
        "rebase-merge",
        "rebase-apply",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
        "sequencer",
    ];
    if halfway
        .iter()
        .any(|f| std::fs::symlink_metadata(gitdir.join(f)).is_ok())
    {
        return Some(HALFWAY);
    }
    // `S`: skip-worktree, lower case: assume-unchanged. A sparse checkout marks the files it
    // leaves out too; those aren't there.
    // `<tag> <mode> <object> <stage>\t<path>`; mode 160000 is a submodule, which git never
    // removes a worktree with, once it is checked out.
    let Some(files) = git_out(wt, &["ls-files", "-v", "-s", "-z"]) else {
        return Some(HIDDEN_UNKNOWN);
    };
    let files = || {
        files.split('\0').filter_map(|l| {
            let (about, path) = l.split_once('\t')?;
            Some((about, path))
        })
    };
    // Its repo stays in the git folder after a `submodule deinit`, and git still refuses.
    let modules = std::fs::symlink_metadata(gitdir.join("modules")).is_ok();
    let submodules = || files().filter(|(about, _)| about.contains(" 160000 "));
    if modules || submodules().any(|(_, f)| wt.join(f).join(".git").exists()) {
        return Some(SUBMODULE);
    }
    // Git says nothing of what is in the folder of one that isn't checked out.
    if submodules().any(|(_, f)| holds_files(&wt.join(f))) {
        return Some(SUBMODULE_FILES);
    }
    let paths = || files().map(|(_, f)| f);
    // A name that isn't text: it would be looked for in the wrong place.
    if paths().any(|f| f.contains(char::REPLACEMENT_CHARACTER)) {
        return Some(HIDDEN_UNKNOWN);
    }
    if inner_repo(wt, paths()) {
        return Some(INNER_REPO);
    }
    let own_refs = ["refs/worktree", "refs/bisect", "refs/rewritten"];
    match git_out(wt, &[&["for-each-ref"], &own_refs[..]].concat()) {
        None => return Some(HIDDEN_UNKNOWN),
        Some(refs) if !refs.trim().is_empty() => return Some(OWN_REFS),
        Some(_) => {}
    }
    files()
        .filter_map(|(about, f)| Some((about.split_once(' ')?.0, f)))
        .filter(|(tag, _)| *tag == "S" || tag.starts_with(|c: char| c.is_ascii_lowercase()))
        .any(|(_, f)| std::fs::symlink_metadata(wt.join(f)).is_ok())
        .then_some(OVERLOOKED)
}

/// With `core.logAllRefUpdates` off, commits made on a detached HEAD and left have no name, and nobody
/// can say whether there are any. (`git log -g` would take the branch's log for it.)
fn no_history(wt: &Path) -> Option<&'static str> {
    let has = git_out(wt, &["reflog", "exists", "HEAD"]).is_some();
    (!has).then_some(NO_HISTORY)
}

/// `dir` has anything in it but folders, or that can't be told.
fn holds_files(dir: &Path) -> bool {
    let Ok(mut rd) = std::fs::read_dir(dir) else {
        return std::fs::symlink_metadata(dir).is_ok();
    };
    let only_folders =
        |e: std::fs::DirEntry| e.file_type().is_ok_and(|t| t.is_dir()) && !holds_files(&e.path());
    rd.any(|e| !e.is_ok_and(only_folders))
}

/// A file in the worktree at `wt` is neither tracked, nor ignored, nor listed as untracked, or that
/// can't be told: whatever git overlooks, removal would delete unseen. Blocking: reads every folder but
/// the ignored ones, which [`ignored_dirs_hold_local`] does.
pub fn unaccounted(wt: &Path) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let args = [
        "--porcelain",
        "-z",
        "--ignored=matching",
        "--untracked-files=normal",
    ];
    let (Some(listed), Some(tracked)) = (
        git_out(wt, &[&["status"], &args[..]].concat()),
        git_out(wt, &["ls-files", "-z"]),
    ) else {
        return true;
    };
    // `!! build/` and `?? .gradle/`; with a change it isn't asked.
    let listed: Option<Vec<&str>> = (listed.split('\0').filter(|l| !l.is_empty()))
        .map(|l| l.strip_prefix("!! ").or_else(|| l.strip_prefix("?? ")))
        .collect();
    let Some(listed) = listed else { return true };
    let id = |p: &Path| {
        std::fs::symlink_metadata(p)
            .ok()
            .map(|m| (m.dev(), m.ino()))
    };
    let ids = |names: &mut dyn Iterator<Item = &str>| {
        let ids = names.filter_map(|n| id(&wt.join(n.trim_end_matches('/'))));
        ids.collect::<std::collections::HashSet<_>>()
    };
    let listed = ids(&mut listed.into_iter());
    let names: std::collections::HashSet<&str> = tracked.split('\0').collect();
    let (mut todo, mut left, mut unknown) = (vec![wt.to_path_buf()], WALK_BUDGET, Vec::new());
    while let Some(dir) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return true;
        };
        for e in rd {
            let Some((path, kind)) = e.ok().and_then(|e| Some((e.path(), e.file_type().ok()?)))
            else {
                return true;
            };
            left -= 1;
            if left == 0 {
                return true;
            }
            let rel = path.strip_prefix(wt).ok().and_then(Path::to_str);
            if rel == Some(".git") || id(&path).is_some_and(|i| listed.contains(&i)) {
                continue;
            }
            match kind.is_dir() {
                true => todo.push(path),
                // Git never lists them, and they hold nothing.
                false if kind.is_socket() || kind.is_fifo() => {}
                false if rel.is_some_and(|r| names.contains(r)) => {}
                false => unknown.push(path),
            }
        }
    }
    // A name can be written in more than one way (accents, upper and lower case): the file is the same.
    let tracked = match unknown.is_empty() {
        true => return false,
        false => ids(&mut names.into_iter().filter(|n| !n.is_empty())),
    };
    let known = |p: &PathBuf| id(p).is_some_and(|i| tracked.contains(&i));
    !unknown.iter().all(known)
}

/// One of the folders that lead to the tracked `files` has a `.git`, whatever that is, or that can't be
/// told. `git status` of the worktree says nothing of a repository there.
fn inner_repo<'a>(wt: &Path, files: impl Iterator<Item = &'a str>) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let mut seen = std::collections::HashSet::new();
    let has_git = |dir: &Path| {
        let found = std::fs::symlink_metadata(wt.join(dir).join(".git"));
        !found.is_err_and(|e| matches!(e.kind(), NotFound | NotADirectory))
    };
    for f in files {
        let above = Path::new(f).ancestors().skip(1);
        let above = above.take_while(|d| !d.as_os_str().is_empty());
        // Those above one that was looked at were too.
        for dir in above.take_while(|d| seen.insert(*d)) {
            if has_git(dir) {
                return true;
            }
        }
    }
    false
}

/// The newest of the commits this worktree had checked out that nothing else has (made on a
/// detached HEAD, say, or on a branch deleted since): only its own HEAD log still names them, and
/// that goes with it. What was amended or dropped on a branch is in that branch's log.
fn stray_commits(wt: &Path) -> anyhow::Result<Vec<String>> {
    let gitdir = git_out(wt, &["rev-parse", "--absolute-git-dir"]).context("no git folder")?;
    let log = match std::fs::read(Path::new(gitdir.trim_end_matches('\n')).join("logs/HEAD")) {
        Ok(l) => String::from_utf8_lossy(&l).into_owned(),
        // It has none, or git keeps its logs in another way.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            git_out(wt, &["log", "-g", "--format=%H %H", "HEAD", "--"])
                .context("read its HEAD log")?
        }
        Err(e) => return Err(e).context("read its HEAD log"),
    };
    let on_branches = git_out(wt, &["log", "-g", "--format=%H", "--branches", "--"])
        .context("read the branches' logs")?;
    let on_branches: std::collections::HashSet<&str> = on_branches.lines().collect();
    // `<old> <new> <who> <when>\t<subject>`
    let mut made: Vec<&str> = log
        .lines()
        .filter_map(|l| l.split(' ').nth(1))
        .filter(|c| !on_branches.contains(c) && c.bytes().any(|b| b != b'0'))
        .collect();
    // The newest first, each once.
    made.reverse();
    let mut seen = std::collections::HashSet::new();
    made.retain(|c| seen.insert(*c));
    let mut left: Vec<String> = Vec::new();
    let mut parents = std::collections::HashSet::new();
    // An argument list has its limits.
    for some in made.chunks(500) {
        let mut args = vec!["rev-list", "--parents", "--ignore-missing"];
        args.extend(some);
        // Not by the HEAD of another worktree, which may go too.
        args.extend(["--not", "--single-worktree", "--all"]);
        let out = git_out(wt, &args).context("look for commits nothing else has")?;
        for line in out.lines() {
            let mut ids = line.split(' ').map(str::to_owned);
            left.extend(ids.next().filter(|c| made.contains(&c.as_str())));
            parents.extend(ids);
        }
    }
    left.retain(|c| !parents.contains(c));
    left.sort_by_cached_key(|c| made.iter().position(|m| m == c));
    left.dedup();
    Ok(left)
}

/// How much the search of a worktree's ignored and untracked folders may look at before it gives
/// up (and keeps the worktree).
#[derive(Clone, Copy, Debug)]
struct Budget {
    entries: usize,
    /// Clones to ask git about, about a tenth of a second each. Apart from the entries: an iOS app's
    /// build folder has some fifty checkouts of Swift packages beside half a million files.
    repos: usize,
}

const WALK_BUDGET: usize = 1_000_000;

impl Default for Budget {
    fn default() -> Self {
        Budget {
            entries: WALK_BUDGET,
            repos: 300,
        }
    }
}

/// Keep reasons from the search of a worktree's git-ignored folders.
pub const IGNORED_HOLDS: &str = "a git-ignored folder holds a repo or local files";
pub const IGNORED_UNSEARCHABLE: &str = "a git-ignored folder can't be searched";
pub const IGNORED_TOO_BIG: &str = "its git-ignored folders are too big to search";

/// Why the git-ignored folders in the `git status --porcelain --ignored=matching` output keep
/// the worktree: one holds a `.git` file or folder (a repo or worktree, whose commits and
/// changes `git worktree remove` would delete unseen) or a machine-local file, at any depth,
/// symlinks not followed; or one can't be read or has a strange name; or more than `budget`
/// would have to be looked at. `None` when nothing was found.
fn ignored_dirs_hold_local(
    wt: &Path,
    main: &Path,
    status: &str,
    mut budget: Budget,
) -> Option<&'static str> {
    for line in status.lines() {
        let Some(rel) = line.strip_prefix("!! ") else {
            continue;
        };
        let Some(rel) = plain(rel) else {
            return Some(IGNORED_UNSEARCHABLE);
        };
        if !rel.ends_with('/') {
            continue;
        }
        let dir = wt.join(rel.trim_end_matches('/'));
        if let Some(why) = holds_local(wt, main, &dir, &mut budget) {
            return Some(why);
        }
    }
    None
}

/// A `.git` or machine-local file in `dir` or below it (see [`ignored_dirs_hold_local`]), but for
/// clones with nothing of their own ([`only_a_clone`]) and what installed packages bring along.
fn holds_local(wt: &Path, main: &Path, dir: &Path, budget: &mut Budget) -> Option<&'static str> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let package = d.iter().any(|c| c == "node_modules");
        if !package && bare_repo(&d) && !fetched_package(&d) {
            return Some(IGNORED_HOLDS);
        }
        let Ok(rd) = std::fs::read_dir(&d) else {
            return Some(IGNORED_UNSEARCHABLE);
        };
        for e in rd {
            let Ok(e) = e else {
                return Some(IGNORED_UNSEARCHABLE);
            };
            if budget.entries == 0 {
                return Some(IGNORED_TOO_BIG);
            }
            budget.entries -= 1;
            let name = e.file_name();
            let Some(name) = name.to_str() else {
                return Some(IGNORED_UNSEARCHABLE);
            };
            let Ok(ft) = e.file_type() else {
                return Some(IGNORED_UNSEARCHABLE);
            };
            let rel = e.path();
            if name == ".git" {
                if budget.repos == 0 {
                    return Some(IGNORED_TOO_BIG);
                }
                budget.repos -= 1;
                if !ft.is_dir() || !only_a_clone(&d) {
                    return Some(IGNORED_HOLDS);
                }
                continue;
            }
            if !package && is_own_file(wt, main, &rel) {
                return Some(IGNORED_HOLDS);
            }
            if ft.is_dir() {
                stack.push(rel);
            }
        }
    }
    None
}

/// Why the git-ignored folder `dir` in the worktree `wt` (of the checkout `main`) isn't only what
/// tools made: it holds a repo with work of its own or a machine-local file, at any depth, or
/// that can't be told. `None` when nothing was found.
pub fn holds_own(wt: &Path, main: &Path, dir: &Path) -> Option<&'static str> {
    holds_local(wt, main, dir, &mut Budget::default())
}

/// The repo at `dir` has no work that its remotes don't: no change or untracked file, no commit
/// (in any ref or its history), stash or worktree of its own. Its remotes are on other machines
/// (one on this disk may go with the worktree), but for the checkouts Swift's package manager
/// makes from its own copies. False when any of it can't be told.
fn only_a_clone(dir: &Path) -> bool {
    let none = |args: &[&str]| git_out(dir, args).is_some_and(|s| s.trim().is_empty());
    let git = dir.join(".git");
    // Git answers for the worktree around it when it can't make sense of this one.
    let own = git_out(dir, &["rev-parse", "--absolute-git-dir"])
        .and_then(|d| Path::new(d.trim_end_matches('\n')).canonicalize().ok());
    if own.is_none() || own != git.canonicalize().ok() {
        return false;
    }
    let package = swift_package(dir);
    // A package's checkout is at a tag, which no branch may have (a tag made there by hand is
    // taken for one of those).
    let refs: &[&str] = match package {
        true => &[
            "HEAD",
            "--branches",
            "--reflog",
            "--not",
            "--remotes",
            "--tags",
        ],
        false => &["HEAD", "--all", "--reflog", "--not", "--remotes"],
    };
    let commits = [&["rev-list", "--max-count=1"], refs].concat();
    (package || remotes_elsewhere(dir))
        && std::fs::symlink_metadata(git.join("worktrees")).is_err()
        && std::fs::symlink_metadata(git.join("modules")).is_err()
        && hidden_work(dir).is_none()
        && none(&["status", "--porcelain", "--untracked-files=all"])
        && none(&["for-each-ref", "refs/stash"])
        && none(&commits)
}

/// `dir` is where Swift's package manager checks a package out: `checkouts/<package>` in
/// `.build`, Xcode's `SourcePackages` or Kotlin's `swiftPMCheckouts`.
fn swift_package(dir: &Path) -> bool {
    let above = dir.parent();
    above.is_some_and(|p| p.file_name().is_some_and(|n| n == "checkouts"))
        && above.is_some_and(in_swifts)
}

/// `dir` is a repository without files around it, or the git folder of one that is elsewhere.
fn bare_repo(dir: &Path) -> bool {
    let has = |name| std::fs::symlink_metadata(dir.join(name)).is_ok();
    has("HEAD") && has("objects") && has("refs")
}

/// `dir` is Swift's package manager's own copy of a package, which it checks out from: it is in
/// `repositories` there ([`swift_package`]), fetched from another machine.
fn fetched_package(dir: &Path) -> bool {
    let above = dir.parent();
    above.is_some_and(|p| p.file_name().is_some_and(|n| n == "repositories"))
        && above.is_some_and(in_swifts)
        && remotes_elsewhere(dir)
}

/// `path` is in a folder of Swift's package manager.
fn in_swifts(path: &Path) -> bool {
    let its = [".build", "SourcePackages", "swiftPMCheckouts"];
    path.iter().any(|c| its.iter().any(|n| c == *n))
}

/// The repo at `dir` has remotes, all by `https://` or `ssh` (`git@host:repo`).
fn remotes_elsewhere(dir: &Path) -> bool {
    // As git uses them, with `insteadOf`: `<name>\t<url> (fetch)`
    let Some(remotes) = git_out(dir, &["remote", "-v"]) else {
        return false;
    };
    let away = |line: &str| {
        let url = line.split('\t').nth(1).unwrap_or_default();
        let host = url.split(':').next().unwrap_or_default();
        ["https://", "ssh://"].iter().any(|s| url.starts_with(s))
            || (host.contains('@') && !host.contains('/') && url.contains(':'))
    };
    !remotes.trim().is_empty() && remotes.lines().all(away)
}

/// A `local.properties` that only says where this machine has its SDKs, as Android's tools write
/// it by themselves.
fn only_sdk_paths(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == "local.properties")
        && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        && std::fs::read_to_string(path).is_ok_and(|text| {
            let mut lines = text.lines().map(str::trim);
            lines.all(|l| {
                let key = l.split('=').next().unwrap_or_default().trim();
                l.is_empty()
                    || (l.starts_with('#') && !l.contains('='))
                    || matches!(key, "sdk.dir" | "ndk.dir")
            })
        })
}

/// Named like a file of this machine's own: not `.env.example` and the like, which show what one
/// looks like.
fn is_local_file(path: &str) -> bool {
    let path = path.trim_end_matches('/');
    let name = path.rsplit('/').next().unwrap_or(path);
    let sample = [".example", ".sample", ".template"];
    (name.starts_with(".env") && !sample.iter().any(|s| name.ends_with(s)))
        || name == "CLAUDE.local.md"
        || name == "local.properties"
        || path.ends_with(".claude/settings.local.json")
}

/// The branch's reflog shows a commit made on it (a commit, amend, cherry-pick or rebase), not
/// just HEAD moving (a fast-forward, pull or reset). Detached, or no reflog: false.
pub(crate) fn own_commits(wt: &Path, branch: Option<&str>) -> bool {
    let Some(b) = branch else { return false };
    let r = format!("refs/heads/{b}");
    git_out(wt, &["reflog", "show", "--format=%gs", &r])
        .is_some_and(|log| log.lines().any(made_a_commit))
}

/// A reflog subject that records a commit made on the branch.
fn made_a_commit(subject: &str) -> bool {
    let s = subject.trim_start();
    ["commit:", "commit (", "cherry-pick", "rebase"]
        .iter()
        .any(|p| s.starts_with(p))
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

/// The newest mtime of its changed and untracked files, and of the ignored ones of this machine's
/// own that `status` names. Of a deleted one that of the folder it was in.
fn last_edited(wt: &Path, main: &Path, status: &str) -> Option<SystemTime> {
    // Not `git diff`: it writes the index, whose time says when the worktree was last used.
    let changed = git_out(wt, &["diff-index", "--name-only", "-z", "HEAD"]);
    let new = git_out(wt, &["ls-files", "-o", "--exclude-standard", "-z"]);
    [changed, new]
        .iter()
        .flatten()
        .flat_map(|l| l.split('\0').filter(|f| !f.is_empty()))
        .chain(local_files(wt, main, status))
        .filter_map(|f| {
            let path = wt.join(f);
            let there = path.ancestors().take_while(|p| p.starts_with(wt));
            let meta = there.map(std::fs::symlink_metadata).find_map(Result::ok)?;
            meta.modified().ok()
        })
        .max()
}

/// How long nobody changed anything in a worktree before it counts as abandoned.
const ABANDONED_AFTER: Duration = Duration::from_secs(86_400);

/// What a worktree that no session has holds, so that cleanup never removes it by itself: someone
/// has to look. Empty when it isn't abandoned (used, locked by anything but a move that left it,
/// touched in the last day, or one that goes by its idle limit).
pub fn abandoned(wt: &Worktree, in_use: bool, now: SystemTime) -> Vec<String> {
    let left = !wt.claimed && !in_use && quiet(wt, now);
    if let Some(holds) = wt.lost {
        let look = left && holds == Lost::Files;
        return look.then(|| LOST.to_owned()).into_iter().collect();
    }
    // Without a `.git` of its own, git would answer whoever looks for the main checkout.
    let locked = wt.locked && !stale_lock(wt) && !left_by_move(wt);
    if !left || wt.by_hand || !wt.has_git || locked {
        return Vec::new();
    }
    holds(wt)
}

/// Nothing in it changed in the last day.
fn quiet(wt: &Worktree, now: SystemTime) -> bool {
    let old = |t| now.duration_since(t).unwrap_or(Duration::ZERO) >= ABANDONED_AFTER;
    wt.touched.is_some() && wt.changed().is_some_and(old)
}

/// The reasons to keep it that are in it: not those that pass by waiting, nor who uses it.
fn holds(wt: &Worktree) -> Vec<String> {
    keep_reasons(wt, false, Some(Duration::MAX), &Limits::all(Duration::ZERO))
}

/// The worktree's state right now, for a last check before removing it.
pub fn recheck(wt: &Worktree) -> Option<Worktree> {
    let entries = entries(&wt.repo_path).ok()?;
    let found = match wt.lost {
        Some(_) => lost::find(&wt.repo, &wt.repo_path, &entries),
        None => inspect_all(&wt.repo, &wt.repo_path, entries, Some(&wt.path)),
    };
    found
        .into_iter()
        .find(|w| w.path == wt.path)
        .map(|w| Worktree {
            by_hand: wt.by_hand,
            claimed: wt.claimed,
            by: wt.by,
            ..w
        })
}

/// What [`remove`] did besides removing the worktree.
#[derive(Debug, Default, PartialEq)]
pub struct Removal {
    /// The backup ref written first (`refs/pooltime/kept/<name>`).
    pub backup: Option<String>,
    /// Those of commits only its own history had.
    pub strays: Vec<String>,
    /// A stale lock was lifted.
    pub unlocked: bool,
}

impl Removal {
    /// Give the commits only `wt`'s own history has, whose folder is `at`, a ref each.
    fn keep_strays(&mut self, wt: &Worktree, at: &Path) -> anyhow::Result<()> {
        for commit in stray_commits(at)? {
            let kept = keep_commit(wt, &commit, "-stray").context("write a backup ref")?;
            self.strays.push(kept);
        }
        Ok(())
    }
}

/// Prefix of the refs that keep a removed worktree's commits. Not under `refs/heads/`, so
/// branch listings (and cleaners of `[gone]` branches) never see or drop them.
pub const KEPT_REFS: &str = "refs/pooltime/kept/";

/// Write `refs/pooltime/kept/<branch or folder name>` at the worktree's HEAD, never moving an
/// existing ref (a second one gets the commit's short id appended), and read it back. Any
/// failure is an error: the worktree is then kept.
pub fn write_backup_ref(wt: &Worktree) -> anyhow::Result<String> {
    keep_commit(wt, wt.head.as_deref().context("HEAD unknown")?, "")
}

/// [`write_backup_ref`] for the commit `head`, with `mark` after the name.
fn keep_commit(wt: &Worktree, head: &str, mark: &str) -> anyhow::Result<String> {
    let name = wt
        .branch
        .clone()
        .or_else(|| {
            wt.path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .context("no name for the backup ref")?
        + mark;
    let short = &head[..head.len().min(12)];
    // A ref `fix` and one `fix/a` can't both exist: the last name has no folders.
    let mut failed = None;
    for candidate in [
        format!("{KEPT_REFS}{name}"),
        format!("{KEPT_REFS}{name}-{short}"),
        format!("{KEPT_REFS}{}-{short}", name.replace('/', "-")),
    ] {
        if let Some(existing) = git_out(&wt.repo_path, &["rev-parse", "--verify", "-q", &candidate])
        {
            if existing.trim() == head {
                return Ok(candidate);
            }
            continue;
        }
        // The empty old value: create only, never overwrite.
        let out = git(&wt.repo_path, &["update-ref", &candidate, head, ""]).context("run git")?;
        if !out.status.success() {
            failed = Some(format!(
                "git update-ref {candidate}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
            continue;
        }
        let back = git_out(&wt.repo_path, &["rev-parse", "--verify", "-q", &candidate]);
        if back.as_deref().map(str::trim) != Some(head) {
            bail!("backup ref {candidate} does not read back as {short}");
        }
        return Ok(candidate);
    }
    match failed {
        Some(why) => bail!("{why}"),
        None => bail!("backup refs for {name} already point elsewhere"),
    }
}

/// The log of branch `b` names commits that nothing else has (amended, or dropped by a reset that
/// may have been a mistake); deleting the branch deletes its log. True when it can't be told.
fn log_has_more(repo: &Path, b: &str) -> bool {
    let r = format!("refs/heads/{b}");
    let Some(log) = git_out(repo, &["reflog", "show", "--format=%H", &r, "--"]) else {
        return true;
    };
    // An argument list has its limits.
    if log.lines().count() > 1000 {
        return true;
    }
    let mut args = vec!["rev-list", "--max-count=1", "--ignore-missing"];
    args.extend(log.lines());
    args.extend(["--not", "--all"]);
    git_out(repo, &args).is_none_or(|s| !s.trim().is_empty())
}

/// Remove the worktree, judged before: a stale lock lifted, and its folder put aside in one step, so
/// that nobody finds it any more. What happened in it until then shows there: it goes only when it is
/// as `wt` says, holds nothing of its own and isn't `taken` (why it is, if so), else it comes back.
/// Before all that its backup ref when its tier needs one, and one for each line of commits only its own
/// history has (no ref, no removal); after it a safe
/// `git branch -d` of its branch unless that is the default branch (refused for unmerged
/// work, which then keeps its branch too) or its log has commits nothing else has. A failed branch delete is not an error.
pub fn remove(
    wt: &Worktree,
    taken: impl FnOnce(&Worktree) -> Option<String>,
) -> anyhow::Result<Removal> {
    let mut done = Removal::default();
    // Nothing here may ask git, which would answer for the main checkout.
    if let Some(holds) = wt.lost {
        if holds == Lost::Files {
            bail!("{LOST}");
        }
        lost::remove(&wt.path, &wt.repo_path)?;
        return Ok(done);
    }
    // Before anything is touched: whatever happens then, these have a name.
    if tier(wt).is_some_and(Tier::needs_backup) {
        done.backup = Some(write_backup_ref(wt).context("write a backup ref")?);
    }
    done.keep_strays(wt, &wt.path)?;
    let path = wt.path.to_string_lossy();
    if wt.locked {
        if !stale_lock(wt) {
            bail!("locked");
        }
        let out = git(&wt.repo_path, &["worktree", "unlock", &path]).context("run git")?;
        if !out.status.success() {
            bail!(
                "git worktree unlock {path}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        done.unlocked = true;
    }
    let aside = aside::Aside::put(&wt.path)?;
    if let Err(e) = remove_aside(wt, &aside.at, taken, &mut done) {
        return Err(
            match aside::bring_back(&wt.repo_path, &aside.at, &wt.path) {
                Ok(()) => e,
                Err(why) => e.context(format!("it is at {} now ({why:#})", aside.at.display())),
            },
        );
    }
    if let Some(b) = wt.branch.as_deref() {
        if wt.default_branch.as_deref() != Some(b) && !log_has_more(&wt.repo_path, b) {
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
    Ok(done)
}

/// The end of [`remove`] for `wt`, whose folder is at `aside` now.
fn remove_aside(
    wt: &Worktree,
    aside: &Path,
    taken: impl FnOnce(&Worktree) -> Option<String>,
    done: &mut Removal,
) -> anyhow::Result<()> {
    let there = Worktree {
        path: aside.to_path_buf(),
        ..wt.clone()
    };
    if let Some(why) = taken(&there) {
        bail!("kept after a last check: {why}");
    }
    // After that, as whoever was in it until now may have left something.
    let mut now = aside::look(wt, aside).context("it changed or vanished before removal")?;
    if now.head != wt.head || now.branch != wt.branch {
        bail!("kept after a last check: another commit or branch is checked out");
    }
    now.merged_pr = wt.merged_pr;
    now.path = wt.path.clone();
    let keep = holds(&now);
    if !keep.is_empty() {
        bail!("kept after a last check: {}", keep.join(", "));
    }
    // What a remote had before may be gone from it.
    if done.backup.is_none() && tier(&now).is_some_and(Tier::needs_backup) {
        done.backup = Some(write_backup_ref(wt).context("write a backup ref")?);
    }
    done.keep_strays(wt, aside)?;
    let leftovers = leftover::find(aside, &wt.repo_path)?;
    leftover::remove(&leftovers).context("remove what tools left")?;
    if !leftover::find(aside, &wt.repo_path)?.is_empty() || unaccounted(aside) {
        bail!("kept after a last check: {UNACCOUNTED}");
    }
    let deleted = std::fs::remove_dir_all(aside);
    let path = wt.path.to_string_lossy();
    // With its folder gone git only forgets it. What somebody made in its place meanwhile is theirs.
    if lost::gone(&wt.path) {
        let out = git(&wt.repo_path, &["worktree", "remove", &path]).context("run git")?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr);
            tracing::warn!("git worktree remove {path}: {}", why.trim());
        }
    }
    deleted.with_context(|| format!("delete {path}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn g(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.test",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn own_commits_means_a_commit_made_on_the_branch_not_head_moving() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("app");
        std::fs::create_dir(&repo).unwrap();
        g(&repo, &["init", "-q"]);
        g(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let wt = repo.parent().unwrap().join("wt");
        g(
            &repo,
            &["worktree", "add", "-q", "-b", "feat", wt.to_str().unwrap()],
        );
        assert!(!own_commits(&wt, Some("feat")), "just created");
        // main moves on; the branch only fast-forwards to it.
        g(&repo, &["commit", "-q", "--allow-empty", "-m", "more"]);
        g(&wt, &["merge", "-q", "--ff-only", "main"]);
        assert!(
            !own_commits(&wt, Some("feat")),
            "a fast-forward is not a commit"
        );
        g(&wt, &["reset", "-q", "--hard", "main~1"]);
        assert!(!own_commits(&wt, Some("feat")), "nor is a reset");
        // A real commit counts, as does an amend.
        g(&wt, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        assert!(own_commits(&wt, Some("feat")));
        g(
            &wt,
            &["commit", "-q", "--amend", "--allow-empty", "-m", "mine2"],
        );
        assert!(own_commits(&wt, Some("feat")));
        // Detached: no branch, nothing of its own.
        assert!(!own_commits(&wt, None));
        // No reflog for the branch: unknown, so no.
        let common = g(&repo, &["rev-parse", "--git-common-dir"]);
        let log = repo.join(common.trim()).join("logs/refs/heads/feat");
        std::fs::remove_file(&log).unwrap();
        assert!(!own_commits(&wt, Some("feat")));
    }

    #[test]
    fn reflog_subjects_that_are_commits() {
        for yes in [
            "commit: add x",
            "commit (amend): add x",
            "commit (merge): Merge main",
            "commit (initial): base",
            "cherry-pick: fix",
            "rebase (finish): refs/heads/feat onto abc",
            "rebase (pick): y",
        ] {
            assert!(made_a_commit(yes), "{yes}");
        }
        for no in [
            "branch: Created from main",
            "merge main: Fast-forward",
            "pull: Fast-forward",
            "reset: moving to main",
            "",
        ] {
            assert!(!made_a_commit(no), "{no}");
        }
    }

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
            local_files: false,
            uncommitted: false,
            edited: None,
            default_branch: Some("main".into()),
            tracked_changes: false,
            own_commits: true,
            upstream_gone: false,
            in_default: true,
            head: Some("abc".into()),
            lock_reason: None,
            has_git: true,
            has_upstream: Some(true),
            merged_pr: None,
            ignored_local: None,
            hidden_work: None,
            by_hand: false,
            lost: None,
            claimed: true,
            by: By::Session,
        }
    }

    /// Whether that output keeps the worktree, by what lies outside its ignored folders.
    fn kept_for(wt: &Path, status: &str) -> bool {
        uncommitted(wt, wt, status, &mut Budget::default())
            || local_files(wt, wt, status).next().is_some()
    }

    const DAY: Duration = Duration::from_secs(86_400);

    fn limits() -> Limits {
        Limits {
            merged: DAY,
            on_remote: 30 * DAY,
            local: 30 * DAY,
            subagent: 2 * DAY,
            stale: 3 * DAY,
            unclaimed: DAY / 8,
        }
    }

    #[test]
    fn only_a_clean_idle_unused_unlocked_worktree_may_go() {
        let idle = Some(2 * DAY);
        assert!(keep_reasons(&safe(), false, idle, &limits()).is_empty());

        let cases: [(&str, Worktree, bool, Option<Duration>); 6] = [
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
                "locked",
                Worktree {
                    locked: true,
                    ..safe()
                },
                false,
                idle,
            ),
            (
                "no .git of its own",
                Worktree {
                    has_git: false,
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
            assert_eq!(
                keep_reasons(&wt, in_use, idle, &limits()),
                vec![why.to_owned()]
            );
        }
    }

    #[test]
    fn removal_tiers_and_their_idle_limits() {
        let unmerged = Worktree {
            in_default: false,
            merged: false,
            ..safe()
        };
        // Pushed, not merged: 30 days.
        assert_eq!(tier(&unmerged), Some(Tier::OnRemote));
        assert_eq!(
            keep_reasons(&unmerged, false, Some(3 * DAY), &limits()),
            ["idle 3d (< 30d, on a remote, not merged)"]
        );
        assert!(keep_reasons(&unmerged, false, Some(31 * DAY), &limits()).is_empty());
        // A merged pull request at HEAD (a squash merge): merged.
        let squashed = Worktree {
            merged_pr: Some(12),
            unpushed: true,
            ..unmerged.clone()
        };
        assert_eq!(tier(&squashed), Some(Tier::Merged));
        assert_eq!(
            removal_reason(&squashed, Some(2 * DAY)),
            "merged (PR #12), clean, idle 2d"
        );
        // Upstream deleted, nothing unpushed.
        let gone = Worktree {
            upstream_gone: true,
            ..unmerged.clone()
        };
        assert_eq!(tier(&gone), Some(Tier::UpstreamGone));
        // Local commits on a branch: 30 days, with a backup ref.
        let local = Worktree {
            unpushed: true,
            ..unmerged.clone()
        };
        assert_eq!(tier(&local), Some(Tier::LocalBranch));
        assert!(Tier::LocalBranch.needs_backup());
        // A subagent's worktree, never pushed: 2 days.
        let sub = Worktree {
            path: "/r/app/.claude/worktrees/agent-a834c138fe4670dd8".into(),
            has_upstream: Some(false),
            ..local.clone()
        };
        assert_eq!(tier(&sub), Some(Tier::Subagent));
        assert!(keep_reasons(&sub, false, Some(3 * DAY), &limits()).is_empty());
        // Pushed once: it counts as a local branch.
        let pushed_once = Worktree {
            has_upstream: Some(true),
            ..sub.clone()
        };
        assert_eq!(tier(&pushed_once), Some(Tier::LocalBranch));
        // Detached with commits nothing else holds: never.
        let detached = Worktree {
            branch: None,
            ..local
        };
        assert_eq!(tier(&detached), None);
        assert!(keep_reasons(&detached, false, Some(400 * DAY), &limits())
            .contains(&"detached, with commits on no branch or remote".to_owned()));
        // Unknown whether it was ever pushed: kept, and never the short subagent limit.
        let unknown = Worktree {
            has_upstream: None,
            ..sub.clone()
        };
        assert_eq!(tier(&unknown), Some(Tier::LocalBranch));
        assert!(keep_reasons(&unknown, false, Some(400 * DAY), &limits())
            .contains(&"whether it was pushed is unknown".to_owned()));
        // Every tier but landed work gets a backup ref first.
        for t in [Tier::OnRemote, Tier::Subagent, Tier::LocalBranch] {
            assert!(t.needs_backup(), "{t:?}");
        }
        for t in [Tier::Merged, Tier::UpstreamGone] {
            assert!(!t.needs_backup(), "{t:?}");
        }
        assert!(!subagent_name(Path::new("/x/agent-a834c138fe4670dd")));
        assert!(!subagent_name(Path::new("/x/agent-a834c138fe4670ddz")));
    }

    #[test]
    fn a_worktree_no_session_has_goes_within_minutes() {
        let own = |name: &str| Worktree {
            path: Path::new("/r/app/.claude/worktrees").join(name),
            claimed: false,
            ..safe()
        };
        let pushed = Worktree {
            in_default: false,
            merged: false,
            ..own("w")
        };
        let local = Worktree {
            unpushed: true,
            ..pushed.clone()
        };
        let hours = |h: u64| Some(Duration::from_secs(h * 3600));
        // A subagent's, never pushed: its session is gone too, or it wrote nothing for days.
        let sub = Worktree {
            path: own("agent-a834c138fe4670dd8").path,
            has_upstream: Some(false),
            ..local.clone()
        };
        for wt in [own("w"), pushed.clone(), local.clone(), sub] {
            assert!(keep_reasons(&wt, false, Some(UNCLAIMED_QUIET), &limits()).is_empty());
            // Just made, or somebody committed.
            assert_eq!(keep_reasons(&wt, false, hours(0), &limits()).len(), 1);
            assert_eq!(keep_reasons(&wt, false, None, &limits()).len(), 1);
            // A session has it, or it was made by hand: the wait of its tier.
            let claimed = Worktree {
                claimed: true,
                ..wt.clone()
            };
            let by_hand = Worktree {
                path: "/r/app-2".into(),
                ..wt
            };
            assert_eq!(keep_reasons(&claimed, false, hours(4), &limits()).len(), 1);
            assert_eq!(keep_reasons(&by_hand, false, hours(4), &limits()).len(), 1);
        }
        // Nothing else about it changes: detached work and changes stay.
        let detached = Worktree {
            branch: None,
            ..local.clone()
        };
        let dirty = Worktree {
            dirty: true,
            ..local
        };
        for wt in [detached, dirty] {
            assert_eq!(keep_reasons(&wt, false, hours(9999), &limits()).len(), 1);
        }
    }

    #[test]
    fn only_one_nobody_has_that_holds_something_is_abandoned() {
        let now = SystemTime::now();
        let dirty = Worktree {
            path: "/r/app/.claude/worktrees/w".into(),
            claimed: false,
            dirty: true,
            touched: Some(now - 2 * DAY),
            edited: Some(now - 2 * DAY),
            ..safe()
        };
        assert_eq!(abandoned(&dirty, false, now), ["uncommitted changes"]);
        let detached = Worktree {
            dirty: false,
            branch: None,
            unpushed: true,
            in_default: false,
            merged: false,
            ..dirty.clone()
        };
        assert_eq!(
            abandoned(&detached, false, now),
            ["detached, with commits on no branch or remote"]
        );
        // Used, just changed, of unknown age, claimed, locked by hand; or one that goes by itself.
        assert!(abandoned(&dirty, true, now).is_empty());
        for wt in [
            Worktree {
                edited: Some(now - DAY / 2),
                ..dirty.clone()
            },
            Worktree {
                touched: None,
                ..dirty.clone()
            },
            Worktree {
                claimed: true,
                ..dirty.clone()
            },
            Worktree {
                locked: true,
                ..dirty.clone()
            },
            Worktree {
                by_hand: true,
                ..dirty.clone()
            },
            Worktree {
                has_git: false,
                ..dirty.clone()
            },
            Worktree {
                dirty: false,
                ..dirty
            },
        ] {
            assert!(abandoned(&wt, false, now).is_empty(), "{wt:?}");
        }
    }

    #[test]
    fn only_claudes_worktree_folder_counts_as_made_by_claude() {
        for (path, yes) in [
            ("/r/app/.claude/worktrees/x", true),
            ("/r/app/.claude/worktrees/feat/x", true),
            ("/r/app/.claude/worktrees", false),
            ("/r/app/.claude/x", false),
            ("/r/app/worktrees/x", false),
            ("/r/app-2", false),
        ] {
            assert_eq!(made_by_claude(Path::new(path)), yes, "{path}");
        }
    }

    #[test]
    fn a_lock_naming_a_dead_process_is_stale() {
        let wt = Worktree {
            locked: true,
            lock_reason: Some("claude agent agent-x (pid 4194303)".into()),
            ..safe()
        };
        assert!(stale_lock(&wt));
        assert!(keep_reasons(&wt, false, Some(2 * DAY), &limits()).is_empty());
        let live = Worktree {
            lock_reason: Some(format!("agent (pid {})", std::process::id())),
            ..wt.clone()
        };
        assert_eq!(
            keep_reasons(&live, false, Some(2 * DAY), &limits()),
            ["locked"]
        );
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
        assert_eq!(
            removal_reason(&safe(), Some(3 * DAY)),
            "merged, clean, idle 3d"
        );
    }

    #[test]
    fn status_lines_decide_kept_for() {
        assert!(!kept_for(Path::new("/r"), ""));
        assert!(!kept_for(Path::new("/r"), "!! target/\n!! node_modules/\n"));
        assert!(kept_for(Path::new("/r"), "!! target/\n!! .env\n"));
        assert!(kept_for(Path::new("/r"), " M src/a.rs\n!! target/\n"));
        assert!(kept_for(Path::new("/r"), "M  src/a.rs"));
        assert!(kept_for(Path::new("/r"), "?? new.txt\n"));
    }

    #[test]
    fn ignored_folders_are_searched_for_repos_and_local_files() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        std::fs::create_dir_all(wt.join("target/debug/deps")).unwrap();
        std::fs::write(wt.join("target/debug/deps/a.rlib"), "x").unwrap();
        let search = |status: &str| ignored_dirs_hold_local(wt, wt, status, Budget::default());
        assert_eq!(search("!! target/\n"), None);
        // Files and untracked lines are not searched here.
        assert_eq!(search("!! a.log\n?? new/\n"), None);
        // A nested worktree (a `.git` file) deep down.
        std::fs::create_dir_all(wt.join("target/x/y/z")).unwrap();
        std::fs::write(wt.join("target/x/y/z/.git"), "gitdir: /elsewhere").unwrap();
        assert_eq!(search("!! target/\n"), Some(IGNORED_HOLDS));
        std::fs::remove_file(wt.join("target/x/y/z/.git")).unwrap();
        // A symlink to a repo is not followed.
        std::fs::create_dir_all(wt.join("other/.git")).unwrap();
        std::os::unix::fs::symlink(wt.join("other"), wt.join("target/link")).unwrap();
        assert_eq!(search("!! target/\n"), None);
        // A folder that can't be read, a quoted name or a vanished folder: kept.
        assert_eq!(search("!! gone/\n"), Some(IGNORED_UNSEARCHABLE));
        assert_eq!(search("!! \"we\\tird/\"\n"), Some(IGNORED_UNSEARCHABLE));
    }

    /// git puts a name with a space in quotes, which says nothing against it.
    #[test]
    fn a_space_in_an_ignored_name_keeps_no_worktree_but_a_local_file_there_does() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().canonicalize().unwrap();
        g(&wt, &["init", "-q"]);
        std::fs::write(wt.join(".git/info/exclude"), "build/\n*.png\n.env\n").unwrap();
        let build = wt.join("My App/build");
        std::fs::create_dir_all(&build).unwrap();
        std::fs::write(build.join("a.o"), "x").unwrap();
        std::fs::write(wt.join("home screen.png"), "x").unwrap();
        std::fs::write(wt.join("My App/app.txt"), "x").unwrap();
        g(&wt, &["add", "."]);
        g(&wt, &["commit", "-qm", "app"]);
        let why = || {
            let now = status(&wt).unwrap();
            assert!(now.contains("\"home screen.png\""), "{now}");
            let local = kept_for(&wt, &now);
            let held = ignored_dirs_hold_local(&wt, &wt, &now, Budget::default());
            (local, held)
        };
        assert_eq!(why(), (false, None));
        // Neither does one that isn't ignored, and it goes with the worktree.
        std::fs::write(wt.join("My App/.metadata_never_index"), "x").unwrap();
        assert_eq!(why(), (false, None));
        let left = leftover::find(&wt, &wt).unwrap();
        leftover::remove(&left).unwrap();
        assert!(!wt.join("My App/.metadata_never_index").exists());
        std::fs::write(build.join(".env"), "KEY=abc").unwrap();
        assert_eq!(why(), (false, Some(IGNORED_HOLDS)));
        std::fs::remove_file(build.join(".env")).unwrap();
        std::fs::write(wt.join("My App/.env"), "KEY=abc").unwrap();
        assert_eq!(why(), (true, None));
    }

    #[test]
    fn what_tools_make_again_is_no_file_of_the_machines_own() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().canonicalize().unwrap();
        let put = |rel: &str, text: &str| {
            std::fs::create_dir_all(wt.join(rel).parent().unwrap()).unwrap();
            std::fs::write(wt.join(rel), text).unwrap();
        };
        let kept = |status: &str| {
            kept_for(&wt, status)
                || ignored_dirs_hold_local(&wt, &wt, status, Budget::default()).is_some()
        };
        put("local.properties", "## by the IDE\n\nsdk.dir=/sdk\n");
        put("x/src/deploy/.env.example", "KEY=");
        put("x/src/local.properties", "sdk.dir = /sdk\nndk.dir=/ndk\n");
        put("x/node_modules/pkg/.claude/settings.local.json", "{}");
        assert!(!kept("!! local.properties\n!! .env.example\n!! x/\n"));
        // With anything else in it, or one that can't be read, it is.
        put("local.properties", "sdk.dir=/sdk\napi.key=abc\n");
        assert!(kept("!! local.properties\n") && kept("!! gone/local.properties\n"));
        put("local.properties", "sdk.dir=/sdk\n#api.key=abc\n");
        assert!(kept("!! local.properties\n"));
        put("x/src/.env", "KEY=abc");
        assert!(kept("!! x/\n"));
        std::fs::remove_file(wt.join("x/src/.env")).unwrap();

        // A clone goes as long as its remote, on another machine, has all there is in it.
        let origin = wt.join("origin");
        std::fs::create_dir(&origin).unwrap();
        g(&origin, &["init", "-q"]);
        std::fs::write(origin.join("a"), "a").unwrap();
        g(&origin, &["add", "a"]);
        g(&origin, &["commit", "-q", "-m", "base"]);
        let made = |n: &str| {
            let dir = wt.join("x/clones").join(n);
            std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
            g(
                &wt,
                &[
                    "clone",
                    "-q",
                    origin.to_str().unwrap(),
                    dir.to_str().unwrap(),
                ],
            );
            let url = "git@example.test:o/r.git";
            g(&dir, &["remote", "set-url", "origin", url]);
            dir
        };
        made("clean");
        assert!(!kept("!! x/\n"));
        // Many clones don't use up what the files may cost, and are limited by themselves.
        let within = |repos| {
            let budget = Budget {
                entries: 100,
                repos,
            };
            ignored_dirs_hold_local(&wt, &wt, "!! x/\n", budget)
        };
        assert_eq!(within(1), None);
        assert_eq!(within(0), Some(IGNORED_TOO_BIG));
        let second = made("clean-too");
        assert_eq!(within(1), Some(IGNORED_TOO_BIG));
        assert_eq!(within(2), None);
        std::fs::remove_dir_all(second).unwrap();
        type Change = (&'static str, fn(&Path));
        let changes: [Change; 10] = [
            ("untracked", |d| std::fs::write(d.join("new"), "n").unwrap()),
            ("changed", |d| std::fs::write(d.join("a"), "b").unwrap()),
            ("local-file", |d| {
                std::fs::write(d.join(".git/info/exclude"), ".env\n").unwrap();
                std::fs::write(d.join(".env"), "KEY=abc").unwrap();
            }),
            ("commit", |d| {
                g(d, &["commit", "-q", "--allow-empty", "-m", "mine"]);
            }),
            ("dropped-commit", |d| {
                g(d, &["commit", "-q", "--allow-empty", "-m", "mine"]);
                g(d, &["reset", "-q", "--hard", "HEAD~1"]);
            }),
            ("stash", |d| {
                std::fs::write(d.join("a"), "b").unwrap();
                g(d, &["stash", "-q"]);
            }),
            ("tag", |d| {
                g(d, &["commit", "-q", "--allow-empty", "-m", "mine"]);
                g(d, &["tag", "mine"]);
                g(d, &["reset", "-q", "--hard", "HEAD~1"]);
                g(d, &["reflog", "expire", "--expire=now", "--all"]);
            }),
            ("kept-ref", |d| {
                g(d, &["commit", "-q", "--allow-empty", "-m", "mine"]);
                g(d, &["update-ref", "refs/pooltime/kept/x", "HEAD"]);
                g(d, &["reset", "-q", "--hard", "HEAD~1"]);
                g(d, &["reflog", "expire", "--expire=now", "--all"]);
            }),
            ("remote-on-this-disk", |d| {
                g(d, &["remote", "set-url", "origin", "../../../origin"]);
            }),
            ("no-remote", |d| {
                g(d, &["remote", "remove", "origin"]);
            }),
        ];
        for (name, change) in changes {
            let d = made(name);
            change(&d);
            assert!(kept("!! x/\n"), "{name}");
            std::fs::remove_dir_all(&d).unwrap();
        }
        // Swift's package manager clones from its own copy on this disk, at a tag.
        g(&origin, &["checkout", "-q", "--detach"]);
        g(&origin, &["commit", "-q", "--allow-empty", "-m", "release"]);
        g(&origin, &["tag", "1.0"]);
        let package = wt.join("x/.build/checkouts/pkg");
        std::fs::create_dir_all(package.parent().unwrap()).unwrap();
        let to = package.to_str().unwrap();
        g(&wt, &["clone", "-q", origin.to_str().unwrap(), to]);
        g(&package, &["checkout", "-q", "1.0"]);
        assert!(!kept("!! x/\n"));
        std::fs::write(package.join("a"), "edited").unwrap();
        assert!(kept("!! x/\n"));
        g(&package, &["checkout", "-q", "a"]);
        // One that git can't read, inside a repo with nothing of its own.
        assert!(!kept("!! x/\n"));
        let broken = made("broken");
        g(&broken, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        std::fs::remove_dir_all(broken.join(".git/refs")).unwrap();
        g(&wt, &["init", "-q"]);
        g(
            &wt,
            &["remote", "add", "origin", "https://example.test/o/r.git"],
        );
        std::fs::write(wt.join(".git/info/exclude"), "*\n").unwrap();
        assert!(kept("!! x/\n"));
        std::fs::remove_dir_all(&broken).unwrap();
        assert!(!kept("!! x/\n"));
        std::fs::create_dir_all(wt.join("x/broken/.git")).unwrap();
        assert!(kept("!! x/\n"));
    }

    #[test]
    fn somebody_hears_of_what_a_move_left_behind() {
        let now = SystemTime::now();
        let locked = |why: Option<&str>| Worktree {
            path: "/r/app/.claude/worktrees/w".into(),
            claimed: false,
            touched: Some(now - 2 * DAY),
            locked: true,
            lock_reason: why.map(str::to_owned),
            ..safe()
        };
        let left = locked(Some(crate::fleet::agent::moves::git::LEFT_LOCK));
        assert_eq!(abandoned(&left, false, now), [LEFT_BY_MOVE]);
        assert_eq!(
            keep_reasons(&left, false, Some(9 * DAY), &limits()),
            [LEFT_BY_MOVE]
        );
        assert!(abandoned(&locked(None), false, now).is_empty());
        assert!(abandoned(&locked(Some("on a usb disk")), false, now).is_empty());
    }

    #[test]
    fn a_finished_subagents_landed_worktree_goes_after_hours() {
        let landed = Worktree {
            path: "/r/app/.claude/worktrees/agent-a834c138fe4670ddf".into(),
            has_upstream: Some(false),
            by: By::Subagent,
            ..safe()
        };
        let hours = |h: u32| Some(DAY / 24 * h);
        assert!(!keep_reasons(&landed, false, hours(2), &limits()).is_empty());
        assert!(keep_reasons(&landed, false, hours(4), &limits()).is_empty());
        // The session itself works with it, or its work hasn't landed.
        let had = Worktree {
            by: By::Session,
            ..landed.clone()
        };
        assert!(!keep_reasons(&had, false, hours(4), &limits()).is_empty());
        let not_landed = Worktree {
            in_default: false,
            merged: false,
            unpushed: true,
            ..landed
        };
        assert!(!keep_reasons(&not_landed, false, hours(47), &limits()).is_empty());
        assert!(keep_reasons(&not_landed, false, hours(49), &limits()).is_empty());
    }

    #[test]
    fn work_with_a_session_sitting_waits_days_and_what_a_done_one_landed_hours() {
        let of = |by: By, landed: bool| Worktree {
            path: "/r/app/.claude/worktrees/w".into(),
            by,
            in_default: landed,
            merged: landed,
            ..safe()
        };
        let wait = |wt: &Worktree| {
            let goes = |h: &u32| keep_reasons(wt, false, Some(DAY / 24 * *h), &limits()).is_empty();
            (0..24 * 40).find(goes)
        };
        assert_eq!(wait(&of(By::Session, false)), Some(72));
        assert_eq!(wait(&of(By::Done, false)), Some(72));
        assert_eq!(wait(&of(By::Session, true)), Some(24));
        assert_eq!(wait(&of(By::Done, true)), Some(3));
        // Nothing was done in it: that isn't work that landed.
        let unused = Worktree {
            own_commits: false,
            ..of(By::Done, true)
        };
        assert_eq!(wait(&unused), Some(24));
        // Made by hand somewhere else.
        let by_hand = Worktree {
            path: "/r/app-2".into(),
            ..of(By::Session, false)
        };
        assert_eq!(wait(&by_hand), Some(30 * 24));
    }

    /// Git can keep its refs and logs in another format, where the worktree's log is no file.
    #[test]
    fn stray_commits_are_found_in_every_format_of_refs() {
        for format in ["files", "reftable"] {
            let tmp = tempfile::tempdir().unwrap();
            let repo = tmp.path().canonicalize().unwrap().join("app");
            std::fs::create_dir(&repo).unwrap();
            let to = format!("--ref-format={format}");
            // Git before 2.45 doesn't know it.
            if !git(&repo, &["init", "-q", &to]).unwrap().status.success() {
                continue;
            }
            g(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
            let wt = repo.join("wt");
            g(
                &repo,
                &["worktree", "add", "-q", "-b", "w", wt.to_str().unwrap()],
            );
            assert_eq!(stray_commits(&wt).unwrap(), Vec::<String>::new());
            g(&wt, &["checkout", "-q", "--detach"]);
            g(&wt, &["commit", "-q", "--allow-empty", "-m", "x"]);
            let sha = g(&wt, &["rev-parse", "HEAD"]).trim().to_owned();
            g(&wt, &["checkout", "-q", "w"]);
            assert_eq!(stray_commits(&wt).unwrap(), [sha], "{format}");
        }
    }

    /// A repository without a folder of its own around it. Tools keep such copies too.
    #[test]
    fn a_bare_repository_is_one_but_for_what_tools_fetched() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path().canonicalize().unwrap();
        g(&wt, &["init", "-q"]);
        for (at, remote, holds) in [
            ("build/r.git", None, true),
            ("build/r.git", Some("https://example.com/r.git"), true),
            (
                ".build/repositories/r-1",
                Some("https://example.com/r.git"),
                false,
            ),
            (".build/repositories/r-1", Some("/srv/r.git"), true),
            (".build/repositories/r-1", None, true),
            ("node_modules/r/test.git", None, false),
        ] {
            let dir = wt.join(at);
            g(&wt, &["init", "-q", "--bare", at]);
            if let Some(url) = remote {
                g(&dir, &["remote", "add", "origin", url]);
            }
            let top = wt.join(at.split('/').next().unwrap());
            assert_eq!(
                holds_own(&wt, &wt, &top).is_some(),
                holds,
                "{at} {remote:?}"
            );
            std::fs::remove_dir_all(top).unwrap();
        }
    }

    #[test]
    fn untracked_folders_too_big_to_search_count_as_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        for i in 0..5 {
            std::fs::create_dir_all(wt.join(format!("a/{i}"))).unwrap();
            std::fs::write(wt.join(format!("a/{i}/.DS_Store")), "x").unwrap();
        }
        let changed = |entries| {
            let mut budget = Budget {
                entries,
                ..Budget::default()
            };
            uncommitted(wt, wt, "?? a/\n", &mut budget)
        };
        // 5 folders and 5 files.
        assert!(!changed(10));
        assert!(changed(9));
    }

    #[test]
    fn ignored_folders_too_big_to_search_say_so() {
        let tmp = tempfile::tempdir().unwrap();
        let wt = tmp.path();
        std::fs::create_dir_all(wt.join("target/a/b")).unwrap();
        let entries = |entries| Budget {
            entries,
            ..Budget::default()
        };
        for i in 0..5 {
            std::fs::write(wt.join(format!("target/a/b/{i}.o")), "x").unwrap();
        }
        // 2 folders and 5 files: a budget of 7 searches it all, 6 doesn't.
        assert_eq!(
            ignored_dirs_hold_local(wt, wt, "!! target/\n", entries(7)),
            None
        );
        assert_eq!(
            ignored_dirs_hold_local(wt, wt, "!! target/\n", entries(6)),
            Some(IGNORED_TOO_BIG)
        );
        // The budget spans every ignored folder.
        std::fs::create_dir_all(wt.join("build")).unwrap();
        std::fs::write(wt.join("build/out"), "x").unwrap();
        assert_eq!(
            ignored_dirs_hold_local(wt, wt, "!! target/\n!! build/\n", entries(7)),
            Some(IGNORED_TOO_BIG)
        );
        let wtree = Worktree {
            ignored_local: Some(IGNORED_TOO_BIG),
            ..safe()
        };
        assert_eq!(
            keep_reasons(&wtree, false, Some(2 * DAY), &limits()),
            ["its git-ignored folders are too big to search"]
        );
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
            "deploy/.env.example",
        ] {
            assert!(!is_local_file(drop), "{drop}");
        }
    }
}
