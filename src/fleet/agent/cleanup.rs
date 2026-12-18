//! Resource reporting and the safe automatic cleanup: worktrees whose work is already on the
//! remote, the build output (untracked, git-ignored `target/` and `build/` folders) of merged
//! worktrees, and caches over their size cap (configured ones and the usual build caches).
//! Nothing else is ever deleted.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::bail;

use super::config::{CacheConfig, CleanupConfig};
use super::resources::{dir_size, disk_usage, mem_total};
use super::worktrees::{self, keep_reasons, removal_reason, Worktree};
use crate::fleet::claude::ClaudeCli;
use crate::fleet::proto::{Cleanup, Resources, SessionInfo, WorktreeInfo};
use crate::util::human_bytes;

/// Removals kept for the report, newest first.
pub const MAX_CLEANED: usize = 20;

pub fn min_idle(policy: &CleanupConfig) -> Duration {
    Duration::from_secs(policy.worktree_idle_hours.saturating_mul(3600))
}

/// What the agent last learned about its worktrees and what it removed; read on every report.
#[derive(Default)]
pub struct Tracker {
    commands: Vec<crate::fleet::proto::CommandInfo>,
    share: Option<crate::fleet::proto::ShareStatus>,
    worktrees: Vec<Worktree>,
    sizes: HashMap<PathBuf, u64>,
    scanned: bool,
    cleaned: VecDeque<Cleanup>,
    profile_commands: HashMap<String, Vec<crate::fleet::proto::CommandInfo>>,
}

impl Tracker {
    pub fn set_share(&mut self, s: crate::fleet::proto::ShareStatus) {
        self.share = Some(s);
    }

    pub fn set_commands(&mut self, c: Vec<crate::fleet::proto::CommandInfo>) {
        self.commands = c;
    }

    /// The commands and skills of each profile, by profile id.
    pub fn set_profile_commands(
        &mut self,
        c: HashMap<String, Vec<crate::fleet::proto::CommandInfo>>,
    ) {
        self.profile_commands = c;
    }

    pub fn profile_commands(&self) -> &HashMap<String, Vec<crate::fleet::proto::CommandInfo>> {
        &self.profile_commands
    }

    pub fn set_worktrees(&mut self, wts: Vec<Worktree>) {
        self.sizes.retain(|p, _| wts.iter().any(|w| &w.path == p));
        self.worktrees = wts;
        self.scanned = true;
    }

    /// Worktree paths, and whether each already has a size.
    pub fn paths(&self) -> Vec<(PathBuf, bool)> {
        self.worktrees
            .iter()
            .map(|w| (w.path.clone(), self.sizes.contains_key(&w.path)))
            .collect()
    }

    pub fn sizes(&self) -> HashMap<PathBuf, u64> {
        self.sizes.clone()
    }

    pub fn set_sizes(&mut self, sizes: impl IntoIterator<Item = (PathBuf, u64)>) {
        self.sizes.extend(sizes);
    }

    pub fn record(&mut self, c: Cleanup) {
        self.cleaned.push_front(c);
        self.cleaned.truncate(MAX_CLEANED);
    }

    /// Disk and memory now, plus the last worktree scan judged against the current sessions.
    pub fn resources(
        &self,
        sessions: &[SessionInfo],
        policy: &CleanupConfig,
        now: SystemTime,
    ) -> Resources {
        let disk = crate::config::home_dir().and_then(|h| disk_usage(&h));
        let cwds = session_cwds(sessions);
        let min_idle = min_idle(policy);
        let worktrees: Vec<WorktreeInfo> = self
            .worktrees
            .iter()
            .map(|w| {
                let in_use = w.contains_any(&cwds);
                let idle = w.idle(now);
                WorktreeInfo {
                    repo: w.repo.clone(),
                    path: w.path.to_string_lossy().into_owned(),
                    branch: w.branch.clone(),
                    bytes: self.sizes.get(&w.path).copied(),
                    merged: w.merged,
                    dirty: w.dirty,
                    unpushed: w.unpushed,
                    in_use,
                    idle_secs: idle.map(|d| d.as_secs()),
                    removable: keep_reasons(w, in_use, idle, min_idle).is_empty(),
                }
            })
            .collect();
        let reclaimable_bytes = self.scanned.then(|| {
            worktrees
                .iter()
                .filter(|w| w.removable)
                .filter_map(|w| w.bytes)
                .sum()
        });
        Resources {
            disk_free_bytes: disk.map(|d| d.0),
            disk_total_bytes: disk.map(|d| d.1),
            mem_total_bytes: mem_total(),
            worktrees,
            cleaned: self.cleaned.iter().cloned().collect(),
            reclaimable_bytes,
            commands: self.commands.clone(),
            share: self.share.clone(),
        }
    }
}

/// Session working directories, raw and resolved (a symlinked home must still match).
pub fn session_cwds(sessions: &[SessionInfo]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for s in sessions.iter().filter(|s| !s.cwd.is_empty()) {
        let p = PathBuf::from(&s.cwd);
        if let Ok(c) = p.canonicalize() {
            out.push(c);
        }
        out.push(p);
    }
    out
}

/// Every configured repo's linked worktrees; a repo git cannot read is skipped.
pub fn scan(repos: &BTreeMap<String, String>) -> Vec<Worktree> {
    let mut out = Vec::new();
    for (name, path) in repos {
        let path = Path::new(path);
        if !path.is_dir() {
            continue;
        }
        match worktrees::discover(name, path) {
            Ok(w) => out.extend(w),
            Err(e) => tracing::debug!(repo = %name, "worktree scan failed: {e:#}"),
        }
    }
    out
}

/// Working directories of this user's running processes. An error means they could not be
/// listed, so nothing may be treated as unused.
pub fn process_cwds() -> anyhow::Result<Vec<PathBuf>> {
    platform_process_cwds()
}

#[cfg(target_os = "linux")]
fn platform_process_cwds() -> anyhow::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc")?.flatten() {
        if e.file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            // Other users' processes are unreadable, and are not ours to protect.
            if let Ok(cwd) = std::fs::read_link(e.path().join("cwd")) {
                out.push(cwd);
            }
        }
    }
    if out.is_empty() {
        bail!("no process working directories readable under /proc");
    }
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn platform_process_cwds() -> anyhow::Result<Vec<PathBuf>> {
    let uid = crate::fsutil::uid();
    let out = std::process::Command::new("lsof")
        .args(["-w", "-a", "-u", &uid.to_string(), "-d", "cwd", "-Fn"])
        .stdin(std::process::Stdio::null())
        .output()?;
    let cwds: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix('n'))
        .map(PathBuf::from)
        .collect();
    if cwds.is_empty() {
        bail!(
            "lsof listed no working directories: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(cwds)
}

/// One worktree as a cleanup pass judged it.
#[derive(Debug)]
pub struct Verdict {
    pub worktree: Worktree,
    pub idle: Option<Duration>,
    /// Empty when the policy removes it.
    pub keep: Vec<String>,
    pub bytes: Option<u64>,
}

/// A cache entry over the cap (removed, or would be on a dry run).
#[derive(Debug, Default)]
pub struct CacheReport {
    pub path: PathBuf,
    pub bytes: u64,
    pub max_bytes: u64,
    pub removals: Vec<Cleanup>,
    /// Why trimming stopped before the cache got under its cap (its tool started meanwhile).
    pub stopped: Option<String>,
}

/// What one pass found and did.
#[derive(Debug, Default)]
pub struct PassReport {
    pub worktrees: Vec<Verdict>,
    /// Build output of merged worktrees deleted (or, on a dry run, that would be).
    pub builds: Vec<Cleanup>,
    pub caches: Vec<CacheReport>,
    /// Caches left alone this pass because the tool that fills them is running (or running
    /// processes are unknown).
    pub skipped: Vec<String>,
    /// Removals actually made (none on a dry run).
    pub removed: Vec<Cleanup>,
    pub errors: Vec<String>,
}

/// What runs on the machine right now, asked again just before something is deleted.
pub trait Live {
    /// Working directories of the running sessions and processes; `None` when unknown.
    fn cwds(&self) -> Option<Vec<PathBuf>>;
    /// Command lines of the running processes; `None` when unknown.
    fn commands(&self) -> Option<Vec<String>>;
}

/// Nothing known: deletes that need a fresh look are skipped.
pub struct Unknown;

impl Live for Unknown {
    fn cwds(&self) -> Option<Vec<PathBuf>> {
        None
    }
    fn commands(&self) -> Option<Vec<String>> {
        None
    }
}

/// A worktree's build output may go only after this long without a change to its tracked
/// files or index.
pub const BUILD_OUTPUT_IDLE: Duration = Duration::from_secs(3600);

/// Why a worktree keeps its build output; empty when it may go.
pub fn build_output_keep(
    wt: &Worktree,
    in_use: bool,
    tracked_idle: Option<Duration>,
) -> Vec<&'static str> {
    let mut why = Vec::new();
    if wt.locked {
        why.push("locked");
    }
    if !wt.work_landed() {
        why.push("its work has not landed");
    }
    if wt.tracked_changes {
        why.push("changes to tracked files");
    }
    if in_use {
        why.push("in use");
    }
    if tracked_idle.is_none_or(|d| d < BUILD_OUTPUT_IDLE) {
        why.push("touched in the last hour");
    }
    why
}

/// Delete (or on a dry run, list) `wt`'s build output when [`build_output_keep`] allows,
/// asking `live` again and re-reading git just before deleting.
fn clean_build_output(
    wt: &Worktree,
    cwds: Option<&[PathBuf]>,
    live: &dyn Live,
    dry_run: bool,
    now: SystemTime,
    report: &mut PassReport,
) {
    let Some(cwds) = cwds else { return };
    let ok = |w: &Worktree, cwds: &[PathBuf], cmds: &[String]| {
        let in_use = w.contains_any(cwds) || cmds.iter().any(|c| mentions(c, &w.path));
        build_output_keep(w, in_use, worktrees::tracked_idle(&w.path, now)).is_empty()
    };
    let Some(cmds) = live.commands() else { return };
    if !ok(wt, cwds, &cmds) {
        return;
    }
    // A folder something wrote to in the last hour is still being built into.
    let idle = |dir: &Path| {
        now.duration_since(newest_inside(dir, NEWEST_DEPTH))
            .is_ok_and(|d| d >= BUILD_OUTPUT_IDLE)
    };
    let dirs: Vec<PathBuf> = build_dirs(&wt.path)
        .into_iter()
        .filter(|d| idle(d))
        .collect();
    if dirs.is_empty() {
        return;
    }
    let reason = "build output of a merged worktree";
    if dry_run {
        for dir in dirs {
            report.builds.push(Cleanup {
                at: crate::util::now_ms(),
                bytes: dir_size(&dir),
                path: dir.to_string_lossy().into_owned(),
                reason: reason.into(),
            });
        }
        return;
    }
    // A last look: what runs now, and the worktree as git sees it now.
    let Some(fresh_cwds) = live.cwds() else {
        return;
    };
    let Some(fresh_cmds) = live.commands() else {
        return;
    };
    let Some(fresh) = worktrees::recheck(wt) else {
        return;
    };
    if !ok(&fresh, &fresh_cwds, &fresh_cmds) {
        return;
    }
    for dir in dirs {
        if !is_build_dir(&fresh.path, &dir) || !idle(&dir) {
            continue;
        }
        match remove_counting(&dir) {
            Ok(bytes) => {
                let c = Cleanup {
                    at: crate::util::now_ms(),
                    path: dir.to_string_lossy().into_owned(),
                    bytes,
                    reason: reason.into(),
                };
                tracing::info!(path = %c.path, bytes = c.bytes, "removed build output");
                report.removed.push(c.clone());
                report.builds.push(c);
            }
            Err(e) => report
                .errors
                .push(format!("build output {}: {e}", dir.display())),
        }
    }
}

/// `cmd` names `path` (or something inside it) as a whole path, not a prefix of another name.
fn mentions(cmd: &str, path: &Path) -> bool {
    let p = path.to_string_lossy();
    let p = p.trim_end_matches('/');
    !p.is_empty()
        && cmd.match_indices(p).any(|(i, _)| {
            matches!(
                cmd[i + p.len()..].chars().next(),
                None | Some('/' | ' ' | '"' | '\'' | ':' | '=')
            )
        })
}

/// Delete `dir` without following symlinks, counting the disk space its files held. The whole
/// tree is walked first: a `.git` anywhere in it (a checkout someone keeps there) refuses the
/// delete, as does a folder that can't be read, and nothing is removed.
fn remove_counting(dir: &Path) -> std::io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    let mut freed = 0u64;
    let mut dirs = vec![dir.to_path_buf()];
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            if e.file_name() == ".git" {
                return Err(std::io::Error::other(format!(
                    "holds a git checkout at {}",
                    e.path().display()
                )));
            }
            let p = e.path();
            let meta = std::fs::symlink_metadata(&p)?;
            if meta.is_dir() {
                freed = freed.saturating_add(meta.blocks().saturating_mul(512));
                dirs.push(p.clone());
                stack.push(p);
            } else {
                if meta.nlink() <= 1 {
                    freed = freed.saturating_add(meta.blocks().saturating_mul(512));
                }
                files.push(p);
            }
        }
    }
    for f in &files {
        std::fs::remove_file(f)?;
    }
    for d in dirs.iter().rev() {
        std::fs::remove_dir(d)?;
    }
    Ok(freed)
}

/// Scan, judge and (unless `dry_run`) remove. `cwds` are the working directories of running
/// sessions and processes; `None` (unknown) keeps every worktree. `home` expands `~/` in cache
/// paths and locates the built-in caches. `live` is asked again just before build output goes
/// and before a tool's cache is trimmed. Blocking.
#[allow(clippy::too_many_arguments)]
pub fn run_pass(
    repos: &BTreeMap<String, String>,
    policy: &CleanupConfig,
    cwds: Option<&[PathBuf]>,
    known_sizes: &HashMap<PathBuf, u64>,
    dry_run: bool,
    now: SystemTime,
    home: Option<&Path>,
    live: &dyn Live,
) -> PassReport {
    let mut report = PassReport::default();
    let min_idle = min_idle(policy);
    for wt in scan(repos) {
        let idle = wt.idle(now);
        let in_use = cwds.is_none_or(|c| wt.contains_any(c));
        let mut keep = keep_reasons(&wt, in_use, idle, min_idle);
        if cwds.is_none() {
            keep.retain(|r| r != "in use");
            keep.push("running processes unknown".to_owned());
        }
        // A dry run is someone reading the list: every size, kept worktrees' too.
        let bytes = if keep.is_empty() || dry_run {
            Some(
                known_sizes
                    .get(&wt.path)
                    .copied()
                    .unwrap_or_else(|| dir_size(&wt.path)),
            )
        } else {
            known_sizes.get(&wt.path).copied()
        };
        if keep.is_empty() && !dry_run {
            match remove_worktree(&wt, live, min_idle) {
                Ok(()) => {
                    let c = Cleanup {
                        at: crate::util::now_ms(),
                        path: wt.path.to_string_lossy().into_owned(),
                        bytes: bytes.unwrap_or(0),
                        reason: removal_reason(idle),
                    };
                    tracing::info!(
                        path = %c.path,
                        bytes = c.bytes,
                        reason = %c.reason,
                        "removed worktree"
                    );
                    report.removed.push(c);
                }
                Err(e) => {
                    keep.push(format!("removal failed: {e:#}"));
                    report.errors.push(format!("{}: {e:#}", wt.path.display()));
                }
            }
        }
        // A worktree that stays (for now) loses its build output once its work has landed and
        // it sits idle, clean and unused. One about to be removed takes its build output along.
        if policy.build_output && !keep.is_empty() {
            clean_build_output(&wt, cwds, live, dry_run, now, &mut report);
        }
        report.worktrees.push(Verdict {
            worktree: wt,
            idle,
            keep,
            bytes,
        });
    }
    for (cache, builtin) in effective_caches(policy, home) {
        if builtin && !expand(&cache.path, home).is_dir() {
            continue;
        }
        let dir = expand(&cache.path, home);
        if let Some(why) = cache_tool(&dir).and_then(|t| tool_blocks(t, live)) {
            report
                .skipped
                .push(format!("cache {}: {why}", dir.display()));
            continue;
        }
        match trim_cache(&cache, home, dry_run, live) {
            Ok(Some(c)) => {
                if let Some(why) = &c.stopped {
                    report
                        .skipped
                        .push(format!("cache {}: stopped early, {why}", c.path.display()));
                }
                if !dry_run {
                    for r in &c.removals {
                        tracing::info!(path = %r.path, bytes = r.bytes, reason = %r.reason, "removed cache entry");
                    }
                    report.removed.extend(c.removals.iter().cloned());
                }
                report.caches.push(c);
            }
            Ok(None) => {}
            // A built-in cache that isn't a plain folder here (a symlink, say) is left alone.
            Err(e) if builtin => {
                tracing::debug!(path = %cache.path.display(), "built-in cache skipped: {e:#}")
            }
            Err(e) => report
                .errors
                .push(format!("cache {}: {e:#}", cache.path.display())),
        }
    }
    report
}

/// Names of the build output folders cleanup deletes from merged worktrees.
pub const BUILD_DIR_NAMES: [&str; 2] = ["target", "build"];

/// The untracked, git-ignored `target/` and `build/` folders in the worktree at `wt` (at any
/// depth git lists them) that [`is_build_dir`] accepts. Blocking.
pub fn build_dirs(wt: &Path) -> Vec<PathBuf> {
    let Some(out) = crate::fleet::git::git_out(
        wt,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
            "-z",
        ],
    ) else {
        return Vec::new();
    };
    out.split('\0')
        .filter_map(|rel| rel.strip_suffix('/'))
        .map(|rel| wt.join(rel))
        .filter(|dir| is_build_dir(wt, dir))
        .collect()
}

/// `dir` is a `target` or `build` folder inside the worktree `wt` (no symlink), git still calls
/// it ignored, it holds no tracked file, and no git checkout lies within it.
pub fn is_build_dir(wt: &Path, dir: &Path) -> bool {
    let Ok(rel) = dir.strip_prefix(wt) else {
        return false;
    };
    let rel = rel.to_string_lossy();
    if !dir
        .file_name()
        .is_some_and(|n| BUILD_DIR_NAMES.iter().any(|b| n == *b))
    {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return false;
    }
    let inside = wt
        .canonicalize()
        .ok()
        .zip(dir.canonicalize().ok())
        .is_some_and(|(root, d)| d.starts_with(root));
    if !inside || holds_git(dir, NESTED_GIT_DEPTH) {
        return false;
    }
    let tracked = crate::fleet::git::git_out(wt, &["ls-files", "--", &rel]);
    if tracked.is_none_or(|t| !t.trim().is_empty()) {
        return false;
    }
    crate::fleet::git::git(wt, &["check-ignore", "-q", "--", &rel])
        .is_ok_and(|o| o.status.success())
}

/// How deep below a build folder a `.git` is looked for.
const NESTED_GIT_DEPTH: usize = 4;

/// A `.git` file or folder in `dir` or a folder below it, `depth` levels down (symlinks not
/// followed), looking no deeper; an unreadable folder counts as holding one.
fn holds_git(dir: &Path, depth: usize) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return true;
    };
    for e in rd.flatten() {
        if e.file_name() == ".git" {
            return true;
        }
        if depth > 0 && e.file_type().is_ok_and(|t| t.is_dir()) && holds_git(&e.path(), depth - 1) {
            return true;
        }
    }
    false
}

/// The caches a pass trims: the configured ones, then (with `builtin_caches`) each built-in
/// one no configured cache names. `true` marks a built-in.
pub fn effective_caches(policy: &CleanupConfig, home: Option<&Path>) -> Vec<(CacheConfig, bool)> {
    let mut out: Vec<(CacheConfig, bool)> =
        policy.caches.iter().map(|c| (c.clone(), false)).collect();
    if policy.builtin_caches {
        for b in builtin_caches(home) {
            let path = expand(&b.path, home);
            if !out.iter().any(|(c, _)| expand(&c.path, home) == path) {
                out.push((b, true));
            }
        }
    }
    out
}

/// The usual build caches, where they are on this machine: Xcode's DerivedData (40 GB),
/// Gradle's build cache and each transforms folder (20 GB each), and cargo's downloaded crates
/// per registry (10 GB).
pub fn builtin_caches(home: Option<&Path>) -> Vec<CacheConfig> {
    let cache = |path: PathBuf, max_gb: f64| CacheConfig { path, max_gb };
    let mut out = vec![
        cache("~/Library/Developer/Xcode/DerivedData".into(), 40.0),
        cache("~/.gradle/caches/build-cache-1".into(), 20.0),
    ];
    let Some(home) = home else { return out };
    let subdirs = |dir: PathBuf| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    };
    // `transforms-4` (older Gradle) and `<version>/transforms` (Gradle 8.8 and later).
    for name in subdirs(home.join(".gradle/caches")) {
        if name.starts_with("transforms-") {
            out.push(cache(format!("~/.gradle/caches/{name}").into(), 20.0));
        } else if name.starts_with(|c: char| c.is_ascii_digit())
            && home
                .join(".gradle/caches")
                .join(&name)
                .join("transforms")
                .is_dir()
        {
            out.push(cache(
                format!("~/.gradle/caches/{name}/transforms").into(),
                20.0,
            ));
        }
    }
    for name in subdirs(home.join(".cargo/registry/cache")) {
        out.push(cache(
            format!("~/.cargo/registry/cache/{name}").into(),
            10.0,
        ));
    }
    out
}

/// Judge the worktree again from fresh git state just before removing it.
fn remove_worktree(wt: &Worktree, live: &dyn Live, min_idle: Duration) -> anyhow::Result<()> {
    let Some(cwds) = live.cwds() else {
        bail!("running processes unknown at a last check");
    };
    let cwds = cwds.as_slice();
    let Some(now) = worktrees::recheck(wt) else {
        bail!("it changed or vanished before removal");
    };
    let keep = keep_reasons(
        &now,
        now.contains_any(cwds),
        now.idle(SystemTime::now()),
        min_idle,
    );
    if !keep.is_empty() {
        bail!("kept after a last check: {}", keep.join(", "));
    }
    worktrees::remove(&now)
}

/// The machine as it is now: sessions of every profile plus process working directories, and
/// process command lines. Called on a blocking thread.
struct Fresh {
    clis: Vec<ClaudeCli>,
    rt: tokio::runtime::Handle,
}

impl Live for Fresh {
    fn cwds(&self) -> Option<Vec<PathBuf>> {
        let mut cwds = process_cwds().ok()?;
        for cli in &self.clis {
            let sessions = self.rt.block_on(cli.list()).ok()?;
            cwds.extend(session_cwds(&sessions));
        }
        Some(cwds)
    }

    fn commands(&self) -> Option<Vec<String>> {
        process_commands().ok()
    }
}

/// Run a pass now: lists sessions (of every profile in `clis`; any listing failing keeps every
/// worktree) and processes, then scans and removes off the async threads.
pub async fn run_once(
    repos: BTreeMap<String, String>,
    policy: CleanupConfig,
    clis: &[ClaudeCli],
    known_sizes: HashMap<PathBuf, u64>,
    dry_run: bool,
) -> PassReport {
    let mut sessions: anyhow::Result<Vec<SessionInfo>> = Ok(Vec::new());
    for cli in clis {
        match (cli.list().await, &mut sessions) {
            (Ok(more), Ok(all)) => all.extend(more),
            (Err(e), Ok(_)) => sessions = Err(e),
            (_, Err(_)) => {}
        }
    }
    let procs = tokio::task::spawn_blocking(process_cwds).await;
    let cwds = match (sessions, procs) {
        (Ok(s), Ok(Ok(mut p))) => {
            p.extend(session_cwds(&s));
            Some(p)
        }
        (Err(e), _) => {
            tracing::warn!("cleanup keeps every worktree: listing sessions failed: {e:#}");
            None
        }
        (_, Ok(Err(e))) => {
            tracing::warn!("cleanup keeps every worktree: listing processes failed: {e:#}");
            None
        }
        (_, Err(e)) => {
            tracing::warn!("cleanup keeps every worktree: {e}");
            None
        }
    };
    let live = Fresh {
        clis: clis.to_vec(),
        rt: tokio::runtime::Handle::current(),
    };
    tokio::task::spawn_blocking(move || {
        run_pass(
            &repos,
            &policy,
            cwds.as_deref(),
            &known_sizes,
            dry_run,
            SystemTime::now(),
            crate::config::home_dir().as_deref(),
            &live,
        )
    })
    .await
    .unwrap_or_else(|e| PassReport {
        errors: vec![format!("cleanup pass panicked: {e}")],
        ..Default::default()
    })
}

/// `~/x` against the home directory.
fn expand(path: &Path, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~"), home) {
        (Ok(rest), Some(h)) => h.join(rest),
        _ => path.to_path_buf(),
    }
}

/// A cache dir must be a real directory that is not `/`, the home dir or one of its parents.
fn check_cache_dir(dir: &Path, home: Option<&Path>) -> anyhow::Result<()> {
    if !dir.is_absolute() {
        bail!("not an absolute path");
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() {
        bail!("is a symlink; configure the directory it points to");
    }
    if !meta.is_dir() {
        bail!("not a directory");
    }
    let canon = dir.canonicalize()?;
    if canon.parent().is_none() {
        bail!("refusing to trim the root directory");
    }
    if let Some(h) = home {
        let h = h.canonicalize().unwrap_or_else(|_| h.to_path_buf());
        if h.starts_with(&canon) {
            bail!("refusing to trim the home directory or one of its parents");
        }
    }
    Ok(())
}

fn gb_label(gb: f64) -> String {
    if gb.fract() == 0.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb} GB")
    }
}

/// How deep inside a cache entry [`newest_inside`] looks.
const NEWEST_DEPTH: usize = 4;

/// The newest modification time of `path` and anything within `depth` levels below it
/// (symlinks not followed), so an entry still being written to counts as recent.
fn newest_inside(path: &Path, depth: usize) -> SystemTime {
    let mut newest = std::fs::symlink_metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(UNIX_EPOCH);
    let mut stack = vec![(path.to_path_buf(), depth)];
    while let Some((dir, left)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(e.path()) else {
                continue;
            };
            if let Ok(m) = meta.modified() {
                newest = newest.max(m);
            }
            if meta.is_dir() && left > 0 {
                stack.push((e.path(), left - 1));
            }
        }
    }
    newest
}

/// The tool family that fills a well-known cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheTool {
    Xcode,
    Gradle,
    Cargo,
}

impl CacheTool {
    pub fn name(self) -> &'static str {
        match self {
            CacheTool::Xcode => "Xcode",
            CacheTool::Gradle => "Gradle",
            CacheTool::Cargo => "cargo",
        }
    }

    /// Whether the command line `cmd` (program and arguments) is one of this family's tools.
    pub fn runs_in(self, cmd: &str) -> bool {
        let argv0 = argv0(cmd);
        let base = argv0.rsplit('/').next().unwrap_or(argv0);
        match self {
            CacheTool::Xcode => {
                base == "xcodebuild"
                    || argv0.ends_with(".app/Contents/MacOS/Xcode")
                    || (base.ends_with("BuildService") && argv0.contains("Xcode"))
            }
            CacheTool::Gradle => {
                matches!(base, "gradle" | "gradlew")
                    || cmd.contains("GradleDaemon")
                    || cmd.contains("org.gradle.launcher")
                    || cmd.contains("KotlinCompileDaemon")
                    || cmd.contains("gradle-wrapper.jar")
            }
            CacheTool::Cargo => matches!(base, "cargo" | "rustc"),
        }
    }
}

/// The program of a `ps` command line, whose arguments are joined by spaces: the shortest
/// space-delimited prefix that is a file (a path may hold spaces), else the first word.
fn argv0(cmd: &str) -> &str {
    let cmd = cmd.trim();
    if cmd.starts_with('/') {
        let ends = cmd
            .match_indices(' ')
            .map(|(i, _)| i)
            .chain(std::iter::once(cmd.len()));
        for end in ends {
            if Path::new(&cmd[..end]).is_file() {
                return &cmd[..end];
            }
        }
    }
    cmd.split_whitespace().next().unwrap_or("")
}

/// Why a cache `tool` fills must be left alone now: it is running, or nobody knows.
fn tool_blocks(tool: CacheTool, live: &dyn Live) -> Option<String> {
    match live.commands() {
        None => Some("running processes unknown".into()),
        Some(cmds) if cmds.iter().any(|c| tool.runs_in(c)) => {
            Some(format!("{} is running", tool.name()))
        }
        Some(_) => None,
    }
}

/// The tool that fills the cache at `dir`, by where it lives.
pub fn cache_tool(dir: &Path) -> Option<CacheTool> {
    let s = dir.to_string_lossy();
    if s.contains("/Xcode/DerivedData") {
        Some(CacheTool::Xcode)
    } else if s.contains("/.gradle/") || s.ends_with("/.gradle") {
        Some(CacheTool::Gradle)
    } else if s.contains("/.cargo/") || s.ends_with("/.cargo") {
        Some(CacheTool::Cargo)
    } else {
        None
    }
}

/// Command lines of the running processes. Blocking.
pub fn process_commands() -> anyhow::Result<Vec<String>> {
    let out = std::process::Command::new("ps")
        .args(["-axww", "-o", "args="])
        .output()?;
    if !out.status.success() {
        bail!("ps failed");
    }
    let cmds: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    if cmds.is_empty() {
        bail!("ps listed no processes");
    }
    Ok(cmds)
}

/// Delete the entries of `cache` that were least recently written to (by the newest time
/// anywhere near the top of each) until it is under its cap (or, on a dry run, list them).
/// `None` when it is already under. Symlinks are removed, never followed.
pub fn trim_cache(
    cache: &CacheConfig,
    home: Option<&Path>,
    dry_run: bool,
    live: &dyn Live,
) -> anyhow::Result<Option<CacheReport>> {
    if !(cache.max_gb.is_finite() && cache.max_gb >= 0.0) {
        bail!("max_gb must be a non-negative number");
    }
    let dir = expand(&cache.path, home);
    check_cache_dir(&dir, home)?;
    let max_bytes = (cache.max_gb * f64::from(1u32 << 30)) as u64;
    let mut entries = Vec::new();
    for e in std::fs::read_dir(&dir)?.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(e.path()) else {
            continue;
        };
        let (bytes, mtime) = if meta.is_dir() {
            (dir_size(&e.path()), newest_inside(&e.path(), NEWEST_DEPTH))
        } else {
            (
                std::os::unix::fs::MetadataExt::blocks(&meta).saturating_mul(512),
                meta.modified().unwrap_or(UNIX_EPOCH),
            )
        };
        entries.push((mtime, e.path(), bytes, meta.is_dir()));
    }
    let total: u64 = entries.iter().map(|e| e.2).sum();
    if total <= max_bytes {
        return Ok(None);
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let reason = format!("cache over {}", gb_label(cache.max_gb));
    let mut left = total;
    let mut removals = Vec::new();
    let mut stopped = None;
    let tool = cache_tool(&dir);
    for (_, path, bytes, is_dir) in entries {
        if left <= max_bytes {
            break;
        }
        if !dry_run {
            // Sizing took a while: the tool may have started since.
            if let Some(why) = tool.and_then(|t| tool_blocks(t, live)) {
                stopped = Some(why);
                break;
            }
            let res = if is_dir {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(e) = res {
                tracing::warn!(path = %path.display(), "cache trim failed: {e}");
                continue;
            }
        }
        left = left.saturating_sub(bytes);
        removals.push(Cleanup {
            at: crate::util::now_ms(),
            path: path.to_string_lossy().into_owned(),
            bytes,
            reason: reason.clone(),
        });
    }
    Ok(Some(CacheReport {
        path: dir,
        bytes: total,
        max_bytes,
        removals,
        stopped,
    }))
}

/// Human-readable lines for `pooltime agent cleanup`.
pub fn describe(report: &PassReport, dry_run: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let verb = if dry_run { "would remove" } else { "removed" };
    for v in &report.worktrees {
        let w = &v.worktree;
        let size = v
            .bytes
            .map(|b| human_bytes(b, false))
            .unwrap_or_else(|| "?".into());
        let branch = w.branch.as_deref().unwrap_or("(detached)");
        if v.keep.is_empty() {
            lines.push(format!(
                "{verb}  {}  [{} {branch}, {size}]: {}",
                w.path.display(),
                w.repo,
                removal_reason(v.idle)
            ));
        } else {
            lines.push(format!(
                "keep          {}  [{} {branch}, {size}]: {}",
                w.path.display(),
                w.repo,
                v.keep.join(", ")
            ));
        }
    }
    for b in &report.builds {
        lines.push(format!(
            "{verb}  {}  [{}]: {}",
            b.path,
            human_bytes(b.bytes, false),
            b.reason
        ));
    }
    for c in &report.caches {
        lines.push(format!(
            "cache {}: {} over its {} cap",
            c.path.display(),
            human_bytes(c.bytes, false),
            human_bytes(c.max_bytes, false)
        ));
        for r in &c.removals {
            lines.push(format!(
                "{verb}  {}  [{}]: {}",
                r.path,
                human_bytes(r.bytes, false),
                r.reason
            ));
        }
    }
    for s in &report.skipped {
        lines.push(format!("skipped {s}"));
    }
    for e in &report.errors {
        lines.push(format!("error: {e}"));
    }
    if lines.is_empty() {
        lines.push("nothing to clean".into());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::agent::worktrees::tests::safe;
    use std::process::Command;

    const DAY: Duration = Duration::from_secs(86_400);

    /// The machine as a test describes it: fixed working directories and command lines.
    struct Same(Option<Vec<PathBuf>>, Option<Vec<String>>);

    impl Same {
        fn of(cwds: Option<&[PathBuf]>) -> Self {
            Same(cwds.map(<[PathBuf]>::to_vec), Some(Vec::new()))
        }
    }

    /// Nothing runs.
    fn nobody() -> Same {
        Same(Some(Vec::new()), Some(Vec::new()))
    }

    /// Nothing runs for the first `quiet` looks at the command lines; then `cmd` does.
    struct Starts {
        quiet: std::cell::Cell<usize>,
        cmd: String,
    }

    impl Live for Starts {
        fn cwds(&self) -> Option<Vec<PathBuf>> {
            Some(Vec::new())
        }
        fn commands(&self) -> Option<Vec<String>> {
            match self.quiet.get() {
                0 => Some(vec![self.cmd.clone()]),
                n => {
                    self.quiet.set(n - 1);
                    Some(Vec::new())
                }
            }
        }
    }

    impl Live for Same {
        fn cwds(&self) -> Option<Vec<PathBuf>> {
            self.0.clone()
        }
        fn commands(&self) -> Option<Vec<String>> {
            self.1.clone()
        }
    }

    fn sh_git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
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
    }

    fn commit(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), file).unwrap();
        sh_git(dir, &["add", file]);
        sh_git(dir, &["commit", "-qm", file]);
    }

    /// Backdate everything the idle clock reads.
    fn age(wt: &Path, by: Duration) {
        let t = filetime::FileTime::from_system_time(SystemTime::now() - by);
        let gitdir = std::fs::read_to_string(wt.join(".git")).unwrap();
        let gitdir = wt.join(gitdir.trim().strip_prefix("gitdir:").unwrap().trim());
        for p in [
            wt.to_path_buf(),
            wt.join(".git"),
            gitdir.join("HEAD"),
            gitdir.join("logs/HEAD"),
        ] {
            filetime::set_file_times(&p, t, t).unwrap();
        }
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        repo: PathBuf,
        wt: BTreeMap<&'static str, PathBuf>,
    }

    impl Fixture {
        fn repos(&self) -> BTreeMap<String, String> {
            BTreeMap::from([("app".into(), self.repo.to_string_lossy().into_owned())])
        }
    }

    /// A bare remote, a clone with `main` pushed, and one worktree per case.
    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let remote = root.join("remote.git");
        sh_git(&root, &["init", "-q", "--bare", "remote.git"]);
        sh_git(&root, &["clone", "-q", remote.to_str().unwrap(), "app"]);
        let repo = root.join("app");
        commit(&repo, "base");
        sh_git(&repo, &["push", "-q", "-u", "origin", "main"]);

        let mut wt = BTreeMap::new();
        let mut add = |name: &'static str| {
            let p = root.join(format!("wt-{name}"));
            sh_git(
                &repo,
                &["worktree", "add", "-q", "-b", name, p.to_str().unwrap()],
            );
            wt.insert(name, p.clone());
            p
        };
        // Merged by fast-forward into main.
        let p = add("merged");
        commit(&p, "m");
        sh_git(&repo, &["merge", "-q", "--ff-only", "merged"]);
        sh_git(&repo, &["push", "-q", "origin", "main"]);
        // Squash-merged: its upstream was deleted, its commit is still on another remote ref.
        let p = add("squashed");
        commit(&p, "s");
        sh_git(&p, &["push", "-q", "-u", "origin", "squashed"]);
        sh_git(&p, &["push", "-q", "origin", "squashed:archive/squashed"]);
        sh_git(&p, &["push", "-q", "origin", "--delete", "squashed"]);
        // Merged, but with an untracked file.
        let p = add("dirty");
        std::fs::write(p.join("notes.txt"), "wip").unwrap();
        // A local commit nobody else has.
        let p = add("unpushed");
        commit(&p, "u");
        // Merged and clean, but a session works there; and one touched just now.
        add("busy");
        add("fresh");
        for (name, p) in &wt {
            if *name != "fresh" {
                age(p, 3 * DAY);
            }
        }
        Fixture {
            _tmp: tmp,
            repo,
            wt,
        }
    }

    fn by_name<'a>(f: &Fixture, pass: &'a PassReport, name: &str) -> &'a Verdict {
        pass.worktrees
            .iter()
            .find(|v| v.worktree.path == f.wt[name])
            .unwrap_or_else(|| panic!("{name} not listed"))
    }

    #[test]
    fn real_worktrees_are_classified_and_a_dry_run_deletes_nothing() {
        let f = fixture();
        let busy_cwd = vec![f.wt["busy"].join("sub")];
        let pass = run_pass(
            &f.repos(),
            &CleanupConfig::default(),
            Some(&busy_cwd),
            &HashMap::new(),
            true,
            SystemTime::now(),
            None,
            &Same::of(Some(&busy_cwd)),
        );
        assert_eq!(pass.worktrees.len(), 6, "the main checkout is never listed");
        assert!(pass.removed.is_empty() && pass.errors.is_empty());

        let merged = by_name(&f, &pass, "merged");
        assert!(merged.keep.is_empty(), "{:?}", merged.keep);
        assert!(merged.worktree.merged && !merged.worktree.dirty && !merged.worktree.unpushed);
        assert!(merged.bytes.is_some_and(|b| b > 0));
        let squashed = by_name(&f, &pass, "squashed");
        assert!(squashed.keep.is_empty(), "{:?}", squashed.keep);

        assert_eq!(by_name(&f, &pass, "dirty").keep, ["uncommitted changes"]);
        assert_eq!(
            by_name(&f, &pass, "unpushed").keep,
            ["unpushed commits", "not merged"]
        );
        assert_eq!(by_name(&f, &pass, "busy").keep, ["in use"]);
        let fresh = &by_name(&f, &pass, "fresh").keep;
        assert!(
            fresh.len() == 1 && fresh[0].starts_with("idle "),
            "{fresh:?}"
        );

        for p in f.wt.values() {
            assert!(p.is_dir(), "dry run removed {}", p.display());
        }
        // A dry run sizes kept worktrees too: no `?` in its list.
        assert!(by_name(&f, &pass, "dirty").bytes.is_some_and(|b| b > 0));
        let lines = describe(&pass, true);
        assert!(lines
            .iter()
            .any(|l| l.starts_with("would remove") && l.contains("merged, clean, idle 3d")));
        assert!(!lines.iter().any(|l| l.contains(", ?]")), "{lines:?}");
    }

    #[test]
    fn a_pass_removes_only_the_safe_worktrees_and_their_merged_branch() {
        let f = fixture();
        let busy_cwd = vec![f.wt["busy"].clone()];
        let pass = run_pass(
            &f.repos(),
            &CleanupConfig::default(),
            Some(&busy_cwd),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Same::of(Some(&busy_cwd)),
        );
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        let mut removed: Vec<&str> = pass.removed.iter().map(|c| c.path.as_str()).collect();
        removed.sort();
        let want = [&f.wt["merged"], &f.wt["squashed"]].map(|p| p.to_string_lossy().into_owned());
        assert_eq!(removed, want.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(pass.removed[0].reason.starts_with("merged, clean, idle "));
        assert!(!f.wt["merged"].exists() && !f.wt["squashed"].exists());
        for name in ["dirty", "unpushed", "busy", "fresh"] {
            assert!(f.wt[name].is_dir(), "{name} was removed");
        }
        let branches = Command::new("git")
            .arg("-C")
            .arg(&f.repo)
            .args(["branch", "--list", "merged", "unpushed"])
            .output()
            .unwrap();
        let branches = String::from_utf8_lossy(&branches.stdout);
        assert!(!branches.contains("merged") && branches.contains("unpushed"));
    }

    #[test]
    fn unknown_running_processes_keep_every_worktree() {
        let f = fixture();
        let pass = run_pass(
            &f.repos(),
            &CleanupConfig::default(),
            None,
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Same::of(None),
        );
        assert!(pass.removed.is_empty());
        let merged = by_name(&f, &pass, "merged");
        assert_eq!(merged.keep, ["running processes unknown"]);
        assert!(f.wt["merged"].is_dir());
    }

    #[test]
    fn tracker_reports_worktrees_against_current_sessions() {
        let mut t = Tracker::default();
        assert_eq!(
            t.resources(&[], &CleanupConfig::default(), SystemTime::now())
                .reclaimable_bytes,
            None,
            "nothing scanned yet"
        );
        let now = SystemTime::now();
        let old = Worktree {
            touched: Some(now - 2 * DAY),
            ..safe()
        };
        let other = Worktree {
            path: "/r/app/.wt/b".into(),
            ..old.clone()
        };
        t.set_worktrees(vec![old.clone(), other.clone()]);
        t.set_sizes([(old.path.clone(), 100), (other.path.clone(), 50)]);
        let session = SessionInfo {
            cwd: "/r/app/.wt/b/src".into(),
            ..Default::default()
        };
        let r = t.resources(&[session], &CleanupConfig::default(), now);
        assert!(r.worktrees[0].removable && !r.worktrees[0].in_use);
        assert_eq!(r.worktrees[0].idle_secs, Some(2 * 86_400));
        assert!(r.worktrees[1].in_use && !r.worktrees[1].removable);
        assert_eq!(r.reclaimable_bytes, Some(100));
        assert!(r.mem_total_bytes.is_some());

        for i in 0..25 {
            t.record(Cleanup {
                at: i,
                ..Default::default()
            });
        }
        let cleaned = t.resources(&[], &CleanupConfig::default(), now).cleaned;
        assert_eq!(cleaned.len(), MAX_CLEANED);
        assert_eq!(cleaned[0].at, 24, "newest first");
    }

    fn file(path: &Path, len: usize, age_secs: u64) {
        std::fs::write(path, vec![7u8; len]).unwrap();
        let t =
            filetime::FileTime::from_system_time(SystemTime::now() - Duration::from_secs(age_secs));
        filetime::set_file_times(path, t, t).unwrap();
    }

    const MIB: usize = 1 << 20;

    fn cache(dir: &Path, max_mib: f64) -> CacheConfig {
        CacheConfig {
            path: dir.to_path_buf(),
            max_gb: max_mib / 1024.0,
        }
    }

    #[test]
    fn cache_loses_its_oldest_entries_until_under_the_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cache");
        std::fs::create_dir(&dir).unwrap();
        file(&dir.join("old"), MIB, 300);
        std::fs::create_dir(dir.join("mid")).unwrap();
        file(&dir.join("mid/inner"), MIB, 10);
        let t = filetime::FileTime::from_system_time(SystemTime::now() - Duration::from_secs(200));
        filetime::set_file_times(dir.join("mid"), t, t).unwrap();
        file(&dir.join("new"), MIB, 0);

        let dry = trim_cache(&cache(&dir, 1.5), None, true, &nobody())
            .unwrap()
            .unwrap();
        assert_eq!(dry.removals.len(), 2);
        assert!(dir.join("old").exists() && dir.join("mid").exists());

        let done = trim_cache(&cache(&dir, 1.5), None, false, &nobody())
            .unwrap()
            .unwrap();
        let gone: Vec<&str> = done.removals.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(
            gone,
            [dir.join("old"), dir.join("mid")].map(|p| p.to_string_lossy().into_owned())
        );
        assert!(done.removals[0].bytes >= MIB as u64);
        assert!(done.removals[0].reason.starts_with("cache over "));
        assert!(!dir.join("old").exists() && !dir.join("mid").exists());
        assert!(dir.join("new").exists());
        assert!(trim_cache(&cache(&dir, 1.5), None, false, &nobody())
            .unwrap()
            .is_none());
    }

    #[test]
    fn cache_symlinks_are_removed_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        file(&outside.join("keep"), MIB, 0);
        let dir = tmp.path().join("cache");
        std::fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        let t = filetime::FileTime::from_system_time(SystemTime::now() - Duration::from_secs(900));
        filetime::set_symlink_file_times(dir.join("link"), t, t).unwrap();
        file(&dir.join("big"), 2 * MIB, 0);
        trim_cache(&cache(&dir, 1.0), None, false, &nobody())
            .unwrap()
            .unwrap();
        assert!(!dir.join("link").exists() && std::fs::symlink_metadata(dir.join("link")).is_err());
        assert!(
            outside.join("keep").exists(),
            "followed a symlink out of the cache"
        );
        assert!(!dir.join("big").exists());
    }

    #[test]
    fn cache_paths_that_are_not_a_plain_cache_dir_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let f = home.join("file");
        std::fs::write(&f, "x").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        for bad in [
            PathBuf::from("/"),
            home.clone(),
            tmp.path().to_path_buf(),
            f,
            link,
            PathBuf::from("relative/cache"),
            PathBuf::from("~"),
        ] {
            assert!(
                trim_cache(&cache(&bad, 0.0), Some(&home), false, &nobody()).is_err(),
                "{} was accepted",
                bad.display()
            );
        }
        assert!(home.join("file").exists());
        let neg = CacheConfig {
            path: home.clone(),
            max_gb: -1.0,
        };
        assert!(trim_cache(&neg, Some(&home), false, &nobody()).is_err());
    }

    #[test]
    fn home_relative_cache_paths_expand() {
        let tmp = tempfile::tempdir().unwrap();
        let c = tmp.path().join("c");
        std::fs::create_dir(&c).unwrap();
        file(&c.join("a"), MIB, 0);
        let cfg = CacheConfig {
            path: "~/c".into(),
            max_gb: 0.0,
        };
        let r = trim_cache(&cfg, Some(tmp.path()), true, &nobody())
            .unwrap()
            .unwrap();
        assert_eq!(r.path, c);
        assert_eq!(r.removals.len(), 1);
    }

    /// Backdate the tracked files, the index and the root of the worktree at `wt`.
    fn age_tracked(wt: &Path, by: Duration) {
        let t = filetime::FileTime::from_system_time(SystemTime::now() - by);
        let files = crate::fleet::git::git_out(wt, &["ls-files", "-z"]).unwrap();
        let index = crate::fleet::git::git_out(wt, &["rev-parse", "--git-path", "index"]).unwrap();
        for p in files
            .split('\0')
            .filter(|f| !f.is_empty())
            .map(|f| wt.join(f))
            .chain([wt.join(index.trim()), wt.to_path_buf()])
        {
            filetime::set_file_times(&p, t, t).unwrap();
        }
    }

    /// Backdate everything under the build folders of the worktree at `wt`.
    fn age_builds(wt: &Path, by: Duration) {
        let t = filetime::FileTime::from_system_time(SystemTime::now() - by);
        let mut stack: Vec<PathBuf> = ["target", "app/build", "tools/build"]
            .iter()
            .map(|d| wt.join(d))
            .filter(|d| d.exists())
            .collect();
        while let Some(p) = stack.pop() {
            if p.is_dir() {
                stack.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
            }
            filetime::set_file_times(&p, t, t).unwrap();
        }
    }

    /// Build output in the worktree at `wt`, plus a log file.
    fn make_builds(wt: &Path) {
        for d in ["target/debug", "app/build/out", "tools/build/gen"] {
            std::fs::create_dir_all(wt.join(d)).unwrap();
            std::fs::write(wt.join(d).join("blob"), vec![1u8; 4096]).unwrap();
        }
        std::fs::write(wt.join("run.log"), "x").unwrap();
    }

    struct Builds {
        _tmp: tempfile::TempDir,
        repo: PathBuf,
        wt: BTreeMap<&'static str, PathBuf>,
    }

    impl Builds {
        fn repos(&self) -> BTreeMap<String, String> {
            BTreeMap::from([("app".into(), self.repo.to_string_lossy().into_owned())])
        }
    }

    /// A repo ignoring `target/` and `build/` with build output in a worktree per case:
    /// `merged` (its own commit is in main; clean; idle for hours), `gone` (the same and old
    /// enough to be removed whole), `new` (a branch with no commits of its own), `dirty`
    /// (merged, with a changed tracked file), `fresh` (merged, touched just now) and `open`
    /// (not merged).
    fn build_fixture() -> Builds {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        sh_git(&root, &["init", "-q", "--bare", "remote.git"]);
        sh_git(
            &root,
            &[
                "clone",
                "-q",
                root.join("remote.git").to_str().unwrap(),
                "app",
            ],
        );
        let repo = root.join("app");
        std::fs::write(repo.join(".gitignore"), "target/\nbuild/\n*.log\n").unwrap();
        sh_git(&repo, &["add", ".gitignore"]);
        // A tracked `build/` folder (ignored rules notwithstanding) must never go.
        std::fs::create_dir_all(repo.join("tools/build")).unwrap();
        std::fs::write(repo.join("tools/build/keep.sh"), "x").unwrap();
        sh_git(&repo, &["add", "-f", "tools/build/keep.sh"]);
        std::fs::create_dir_all(repo.join("app")).unwrap();
        std::fs::write(repo.join("app/main.kt"), "x").unwrap();
        sh_git(&repo, &["add", "app/main.kt"]);
        commit(&repo, "base");
        sh_git(&repo, &["push", "-q", "-u", "origin", "main"]);
        let mut wt = BTreeMap::new();
        let mut add = |name: &'static str, merge: bool| {
            let p = root.join(format!("wt-{name}"));
            sh_git(
                &repo,
                &["worktree", "add", "-q", "-b", name, p.to_str().unwrap()],
            );
            if merge {
                commit(&p, name);
                sh_git(&repo, &["merge", "-q", "--ff-only", name]);
                sh_git(&repo, &["push", "-q", "origin", "main"]);
            }
            make_builds(&p);
            wt.insert(name, p.clone());
            p
        };
        let merged = add("merged", true);
        // An untracked folder named `target` that is not ignored: someone's work.
        std::fs::create_dir_all(merged.join("docs/target")).unwrap();
        std::fs::write(merged.join("docs/.gitignore"), "!target/\n").unwrap();
        std::fs::write(merged.join("docs/target/notes.md"), "mine").unwrap();
        add("gone", true);
        add("new", false);
        let dirty = add("dirty", true);
        std::fs::write(dirty.join("app/main.kt"), "changed").unwrap();
        add("fresh", true);
        let open = add("open", false);
        commit(&open, "wip");
        for (name, p) in &wt {
            if *name != "fresh" {
                age_builds(p, 3 * 3600 * Duration::from_secs(1));
                age_tracked(p, 3 * 3600 * Duration::from_secs(1));
            }
        }
        age(&wt["gone"], 3 * DAY);
        age_tracked(&wt["gone"], 3 * DAY);
        Builds {
            _tmp: tmp,
            repo,
            wt,
        }
    }

    fn has_builds(wt: &Path) -> bool {
        wt.join("target/debug/blob").is_file() && wt.join("app/build/out/blob").is_file()
    }

    #[test]
    fn only_landed_clean_idle_unused_worktrees_lose_their_build_output() {
        let f = build_fixture();
        let merged = &f.wt["merged"];
        let found = build_dirs(merged);
        assert!(found.contains(&merged.join("target")), "{found:?}");
        assert!(found.contains(&merged.join("app/build")), "{found:?}");
        assert!(
            !found.iter().any(|d| d.starts_with(merged.join("tools"))),
            "a folder with tracked files: {found:?}"
        );
        assert!(!found.contains(&merged.join("docs/target")), "not ignored");

        let policy = CleanupConfig::default();
        let elsewhere = vec![PathBuf::from("/nowhere")];
        // A dry run deletes nothing but lists them, and not twice for a worktree that goes whole.
        let dry = run_pass(
            &f.repos(),
            &policy,
            Some(&elsewhere),
            &HashMap::new(),
            true,
            SystemTime::now(),
            None,
            &Same::of(Some(&elsewhere)),
        );
        let mut listed: Vec<&str> = dry.builds.iter().map(|b| b.path.as_str()).collect();
        listed.sort();
        let want = [merged.join("app/build"), merged.join("target")]
            .map(|p| p.to_string_lossy().into_owned());
        assert_eq!(listed, want.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(dry.builds.iter().all(|b| b.bytes > 0));
        let gone = dry
            .worktrees
            .iter()
            .find(|v| v.worktree.path == f.wt["gone"])
            .unwrap();
        assert!(gone.keep.is_empty(), "{:?}", gone.keep);
        assert!(has_builds(merged));

        // Not knowing what runs by the time of deleting keeps everything.
        let unknown = run_pass(
            &f.repos(),
            &policy,
            Some(&elsewhere),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Same(None, None),
        );
        assert!(unknown.builds.is_empty() && has_builds(merged));
        assert!(
            f.wt["gone"].is_dir(),
            "kept: processes unknown at a last check"
        );

        // A process in the merged worktree keeps it all.
        let inside = vec![merged.join("app")];
        let busy = run_pass(
            &f.repos(),
            &policy,
            Some(&inside),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Same::of(Some(&inside)),
        );
        assert!(busy.builds.is_empty() && has_builds(merged));

        // A process whose command line names the worktree (an editor, a build) keeps it.
        let editing = Same(
            Some(elsewhere.clone()),
            Some(vec![format!("vim {}/app/main.kt", merged.display())]),
        );
        let named = run_pass(
            &f.repos(),
            &policy,
            Some(&elsewhere),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &editing,
        );
        assert!(named.builds.is_empty() && has_builds(merged));

        // A session that starts there between the scan and the delete keeps it too.
        let raced = run_pass(
            &f.repos(),
            &policy,
            Some(&elsewhere),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Same::of(Some(&inside)),
        );
        assert!(raced.builds.is_empty() && has_builds(merged));
        let pass = run_pass(
            &f.repos(),
            &policy,
            Some(&elsewhere),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Same::of(Some(&elsewhere)),
        );
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert_eq!(pass.builds.len(), 2, "{:?}", pass.builds);
        assert!(pass.builds.iter().all(|c| c.bytes > 0));
        assert!(pass
            .builds
            .iter()
            .all(|c| c.reason == "build output of a merged worktree"));
        assert!(!merged.join("target").exists() && !merged.join("app/build").exists());
        assert!(!f.wt["gone"].exists(), "removed whole");
        // The worktree itself stays, with its sources, logs and the rest.
        assert!(merged.join("merged").is_file() && merged.join("run.log").is_file());
        assert!(merged.join("tools/build/keep.sh").is_file());
        assert!(merged.join("tools/build/gen/blob").is_file());
        assert!(merged.join("docs/target/notes.md").is_file());
        // A branch with nothing of its own, a changed tracked file, a fresh touch or unmerged
        // work: all keep their build output.
        for name in ["new", "dirty", "fresh", "open"] {
            assert!(has_builds(&f.wt[name]), "{name} lost its build output");
        }

        // Turned off, nothing goes.
        make_builds(merged);
        age_builds(merged, 3 * DAY);
        age_tracked(merged, 3 * DAY);
        let off = CleanupConfig {
            build_output: false,
            ..CleanupConfig::default()
        };
        let pass = run_pass(
            &f.repos(),
            &off,
            Some(&elsewhere),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Same::of(Some(&elsewhere)),
        );
        assert!(pass.builds.is_empty() && has_builds(merged));
        // Unknown processes at the scan: nothing goes either.
        let pass = run_pass(
            &f.repos(),
            &policy,
            None,
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Same::of(Some(&elsewhere)),
        );
        assert!(pass.builds.is_empty() && has_builds(merged));
        // A checkout nested in the build folder keeps that folder.
        std::fs::create_dir_all(merged.join("target/vendor/dep/.git")).unwrap();
        age_builds(merged, 3 * DAY);
        age_tracked(merged, 3 * DAY);
        let pass = run_pass(
            &f.repos(),
            &policy,
            Some(&elsewhere),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Same::of(Some(&elsewhere)),
        );
        assert!(merged.join("target/debug/blob").is_file());
        assert!(!merged.join("app/build").exists(), "{:?}", pass.builds);
        // A build folder written to in the last hour is still in use.
        std::fs::remove_dir_all(merged.join("target/vendor")).unwrap();
        std::fs::create_dir_all(merged.join("app/build/out")).unwrap();
        age_builds(merged, 3 * DAY);
        std::fs::write(merged.join("app/build/out/blob"), "new").unwrap();
        age_tracked(merged, 3 * DAY);
        let pass = run_pass(
            &f.repos(),
            &policy,
            Some(&elsewhere),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Same::of(Some(&elsewhere)),
        );
        assert!(
            merged.join("app/build/out/blob").is_file(),
            "{:?}",
            pass.builds
        );
        assert!(!merged.join("target").exists(), "the idle one goes");
    }

    #[test]
    fn a_git_checkout_anywhere_inside_refuses_the_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("target");
        let deep = dir.join("a/b/c/d/e/f/g");
        std::fs::create_dir_all(deep.join(".git")).unwrap();
        std::fs::write(dir.join("a/blob"), "x").unwrap();
        assert!(remove_counting(&dir).is_err());
        assert!(
            dir.join("a/blob").is_file() && deep.join(".git").is_dir(),
            "nothing removed"
        );
        std::fs::remove_dir_all(deep.join(".git")).unwrap();
        assert!(remove_counting(&dir).unwrap() > 0);
        assert!(!dir.exists());
    }

    #[test]
    fn a_command_mentions_a_worktree_only_by_its_whole_path() {
        let wt = Path::new("/r/wt-a");
        assert!(mentions("vim /r/wt-a/src/x.rs", wt));
        assert!(mentions("cd /r/wt-a", wt));
        assert!(mentions("make -C /r/wt-a all", wt));
        assert!(!mentions("vim /r/wt-ab/x", wt));
        assert!(!mentions("vim /r/other", wt));
    }

    #[test]
    fn the_build_output_rules() {
        let landed = safe();
        assert!(build_output_keep(&landed, false, Some(2 * BUILD_OUTPUT_IDLE)).is_empty());
        let fresh_branch = Worktree {
            own_commits: false,
            ..safe()
        };
        assert_eq!(
            build_output_keep(&fresh_branch, false, Some(2 * BUILD_OUTPUT_IDLE)),
            ["its work has not landed"]
        );
        let squashed = Worktree {
            merged: false,
            own_commits: false,
            upstream_gone: true,
            ..safe()
        };
        assert!(build_output_keep(&squashed, false, Some(2 * BUILD_OUTPUT_IDLE)).is_empty());
        let edited = Worktree {
            tracked_changes: true,
            ..safe()
        };
        assert_eq!(
            build_output_keep(&edited, true, Some(BUILD_OUTPUT_IDLE / 2)),
            [
                "changes to tracked files",
                "in use",
                "touched in the last hour"
            ]
        );
        assert_eq!(
            build_output_keep(&landed, false, None),
            ["touched in the last hour"]
        );
    }

    #[test]
    fn caches_are_left_alone_while_their_tool_runs() {
        let home = Path::new("/Users/u");
        let derived = home.join("Library/Developer/Xcode/DerivedData");
        let gradle = home.join(".gradle/caches/transforms-4");
        let cargo = home.join(".cargo/registry/cache/index.crates.io-0000");
        assert_eq!(cache_tool(&derived), Some(CacheTool::Xcode));
        assert_eq!(cache_tool(&gradle), Some(CacheTool::Gradle));
        assert_eq!(cache_tool(&cargo), Some(CacheTool::Cargo));
        assert_eq!(cache_tool(Path::new("/var/cache/thing")), None);
        let x = CacheTool::Xcode;
        assert!(x.runs_in("/Applications/Xcode.app/Contents/MacOS/Xcode"));
        assert!(x.runs_in("/Applications/Xcode-beta.app/Contents/MacOS/Xcode -psn_0"));
        assert!(x.runs_in("/Applications/Xcode-16.2.0.app/Contents/MacOS/Xcode"));
        assert!(x.runs_in(
            "/Applications/Xcode-beta.app/Contents/SharedFrameworks/SwiftBuild.framework/Versions/A/PlugIns/SWBBuildService.bundle/Contents/MacOS/SWBBuildService"
        ));
        assert!(x.runs_in(
            "/Applications/Xcode.app/Contents/SharedFrameworks/XCBuild.framework/Versions/A/PlugIns/XCBBuildService.bundle/Contents/MacOS/XCBBuildService"
        ));
        assert!(!x.runs_in("/usr/libexec/SomeBuildService"));
        assert!(x.runs_in("/usr/bin/xcodebuild -scheme App build"));
        assert!(!x.runs_in("vim xcodebuild.log"));
        let g = CacheTool::Gradle;
        assert!(g.runs_in("/usr/bin/java -Xmx2g -cp gradle.jar org.gradle.launcher.daemon.bootstrap.GradleDaemon 8.10"));
        assert!(g.runs_in("java -cp kotlin.jar org.jetbrains.kotlin.daemon.KotlinCompileDaemon"));
        assert!(g.runs_in("./gradlew build"));
        assert!(!g.runs_in("less gradle.properties"));
        // A program whose path holds spaces keeps its name.
        let tmp = tempfile::tempdir().unwrap();
        let tools = tmp.path().join("My Tools");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::write(tools.join("cargo"), "").unwrap();
        let spaced = format!("{} build --release", tools.join("cargo").display());
        assert!(CacheTool::Cargo.runs_in(&spaced));
        let xc = tmp.path().join("Xcode 16.app/Contents/MacOS");
        std::fs::create_dir_all(&xc).unwrap();
        std::fs::write(xc.join("Xcode"), "").unwrap();
        assert!(x.runs_in(&format!(
            "{} -ApplePersistenceIgnoreState YES",
            xc.join("Xcode").display()
        )));
        let c = CacheTool::Cargo;
        assert!(c.runs_in("/Users/u/.cargo/bin/cargo test"));
        assert!(c.runs_in("rustc --crate-name x"));
        assert!(!c.runs_in("cargo-watch-notes"));

        // In a pass: a running cargo keeps its cache whole; unknown processes too.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let cache = home.join(".cargo/registry/cache/index.crates.io-0000");
        std::fs::create_dir_all(&cache).unwrap();
        file(&cache.join("old.crate"), MIB, 3_600);
        file(&cache.join("new.crate"), MIB, 0);
        let policy = CleanupConfig {
            caches: vec![CacheConfig {
                path: cache.clone(),
                max_gb: 1.5 / 1024.0,
            }],
            ..CleanupConfig::default()
        };
        let pass_with = |live: &dyn Live| {
            run_pass(
                &BTreeMap::new(),
                &policy,
                Some(&[]),
                &HashMap::new(),
                false,
                SystemTime::now(),
                Some(home),
                live,
            )
        };
        let running = Same(Some(Vec::new()), Some(vec!["/opt/bin/cargo build".into()]));
        let pass = pass_with(&running);
        assert!(pass.caches.is_empty() && cache.join("old.crate").exists());
        assert_eq!(pass.skipped.len(), 1, "{:?}", pass.skipped);
        assert!(describe(&pass, false)
            .iter()
            .any(|l| l.contains("cargo is running")));
        let pass = pass_with(&Same(Some(Vec::new()), None));
        assert!(pass.caches.is_empty() && cache.join("old.crate").exists());
        // cargo starting after the check, while the cache is sized, stops the trim.
        let late = Starts {
            quiet: std::cell::Cell::new(1),
            cmd: "cargo build".into(),
        };
        let pass = pass_with(&late);
        assert!(cache.join("old.crate").exists() && cache.join("new.crate").exists());
        assert!(pass.caches[0].removals.is_empty());
        assert!(
            pass.skipped
                .iter()
                .any(|s| s.contains("stopped early, cargo is running")),
            "{:?}",
            pass.skipped
        );
        let idle = Same(Some(Vec::new()), Some(vec!["/bin/zsh".into()]));
        let pass = pass_with(&idle);
        assert!(pass.skipped.is_empty());
        assert!(!cache.join("old.crate").exists() && cache.join("new.crate").exists());
    }

    #[test]
    fn a_cache_entry_written_to_inside_counts_as_recent() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cache");
        let old = filetime::FileTime::from_system_time(SystemTime::now() - DAY);
        // `busy` was made long ago but a file deep inside was written just now.
        std::fs::create_dir_all(dir.join("busy/a/b")).unwrap();
        file(&dir.join("busy/a/b/now.bin"), MIB, 0);
        for d in ["busy/a/b", "busy/a", "busy"] {
            filetime::set_file_times(dir.join(d), old, old).unwrap();
        }
        // `stale` was touched an hour ago, top to bottom.
        std::fs::create_dir_all(dir.join("stale/x")).unwrap();
        file(&dir.join("stale/x/old.bin"), MIB, 3_600);
        let hour =
            filetime::FileTime::from_system_time(SystemTime::now() - Duration::from_secs(3_600));
        for d in ["stale/x", "stale"] {
            filetime::set_file_times(dir.join(d), hour, hour).unwrap();
        }
        let r = trim_cache(&cache(&dir, 1.5), None, false, &nobody())
            .unwrap()
            .unwrap();
        let gone: Vec<&str> = r.removals.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(gone, [dir.join("stale").to_string_lossy()]);
        assert!(dir.join("busy/a/b/now.bin").exists());
    }

    #[test]
    fn built_in_caches_are_found_and_a_configured_one_overrides_them() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        for d in [
            ".gradle/caches/transforms-4",
            ".gradle/caches/8.10/transforms",
            ".gradle/caches/8.9/kotlin-dsl",
            ".gradle/caches/modules-2",
            ".cargo/registry/cache/index.crates.io-0000",
        ] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        let paths: Vec<(String, f64)> = builtin_caches(Some(home))
            .into_iter()
            .map(|c| (c.path.to_string_lossy().into_owned(), c.max_gb))
            .collect();
        assert_eq!(
            paths,
            [
                ("~/Library/Developer/Xcode/DerivedData".to_owned(), 40.0),
                ("~/.gradle/caches/build-cache-1".to_owned(), 20.0),
                ("~/.gradle/caches/8.10/transforms".to_owned(), 20.0),
                ("~/.gradle/caches/transforms-4".to_owned(), 20.0),
                (
                    "~/.cargo/registry/cache/index.crates.io-0000".to_owned(),
                    10.0
                ),
            ]
        );
        let mut policy = CleanupConfig {
            caches: vec![CacheConfig {
                path: home.join(".gradle/caches/transforms-4"),
                max_gb: 5.0,
            }],
            ..CleanupConfig::default()
        };
        let eff = effective_caches(&policy, Some(home));
        let transforms: Vec<_> = eff
            .iter()
            .filter(|(c, _)| {
                expand(&c.path, Some(home)) == home.join(".gradle/caches/transforms-4")
            })
            .collect();
        assert_eq!(transforms.len(), 1);
        assert_eq!((transforms[0].0.max_gb, transforms[0].1), (5.0, false));
        policy.builtin_caches = false;
        assert_eq!(effective_caches(&policy, Some(home)).len(), 1);

        // A pass trims a built-in cache over its cap and skips the ones that aren't there.
        let cache = home.join(".cargo/registry/cache/index.crates.io-0000");
        file(&cache.join("old.crate"), MIB, 3_600);
        file(&cache.join("new.crate"), MIB, 0);
        policy.builtin_caches = true;
        policy.caches = vec![CacheConfig {
            path: cache.clone(),
            max_gb: 1.5 / 1024.0,
        }];
        let pass = run_pass(
            &BTreeMap::new(),
            &policy,
            Some(&[]),
            &HashMap::new(),
            false,
            SystemTime::now(),
            Some(home),
            &Same::of(Some(&[])),
        );
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(!cache.join("old.crate").exists() && cache.join("new.crate").exists());
    }
}
