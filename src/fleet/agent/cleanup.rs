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
}

/// What one pass found and did.
#[derive(Debug, Default)]
pub struct PassReport {
    pub worktrees: Vec<Verdict>,
    /// Build output of merged worktrees deleted (or, on a dry run, that would be).
    pub builds: Vec<Cleanup>,
    pub caches: Vec<CacheReport>,
    /// Removals actually made (none on a dry run).
    pub removed: Vec<Cleanup>,
    pub errors: Vec<String>,
}

/// Scan, judge and (unless `dry_run`) remove. `cwds` are the working directories of running
/// sessions and processes; `None` (unknown) keeps every worktree. `home` expands `~/` in cache
/// paths and locates the built-in caches. Blocking.
pub fn run_pass(
    repos: &BTreeMap<String, String>,
    policy: &CleanupConfig,
    cwds: Option<&[PathBuf]>,
    known_sizes: &HashMap<PathBuf, u64>,
    dry_run: bool,
    now: SystemTime,
    home: Option<&Path>,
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
            match remove_worktree(&wt, cwds.unwrap_or(&[]), min_idle) {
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
        // A merged worktree that stays (for now) loses its build output: nothing in it is
        // anyone's work. Never while a process or session is in it.
        let removed = keep.is_empty() && !dry_run;
        if policy.build_output
            && !removed
            && wt.merged
            && !wt.locked
            && cwds.is_some_and(|c| !wt.contains_any(c))
        {
            for (dir, bytes) in build_dirs(&wt.path) {
                if !dry_run {
                    if let Err(e) = std::fs::remove_dir_all(&dir) {
                        report
                            .errors
                            .push(format!("build output {}: {e}", dir.display()));
                        continue;
                    }
                }
                let c = Cleanup {
                    at: crate::util::now_ms(),
                    path: dir.to_string_lossy().into_owned(),
                    bytes,
                    reason: "build output of a merged worktree".into(),
                };
                if !dry_run {
                    tracing::info!(path = %c.path, bytes = c.bytes, "removed build output");
                    report.removed.push(c.clone());
                }
                report.builds.push(c);
            }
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
        match trim_cache(&cache, home, dry_run) {
            Ok(Some(c)) => {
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
/// depth git lists them), with their sizes. Each is checked to be a real folder inside the
/// worktree holding no tracked file and no git checkout of its own. Blocking.
pub fn build_dirs(wt: &Path) -> Vec<(PathBuf, u64)> {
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
    let Ok(root) = wt.canonicalize() else {
        return Vec::new();
    };
    out.split('\0')
        .filter_map(|rel| rel.strip_suffix('/'))
        .filter(|rel| {
            Path::new(rel)
                .file_name()
                .is_some_and(|n| BUILD_DIR_NAMES.iter().any(|b| n == *b))
        })
        .filter_map(|rel| {
            let dir = wt.join(rel);
            let meta = std::fs::symlink_metadata(&dir).ok()?;
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return None;
            }
            if !dir.canonicalize().ok()?.starts_with(&root) || dir.join(".git").exists() {
                return None;
            }
            // No tracked file under it, and git still calls it ignored.
            let tracked = crate::fleet::git::git_out(wt, &["ls-files", "--", rel])?;
            if !tracked.trim().is_empty() {
                return None;
            }
            let ignored = crate::fleet::git::git(wt, &["check-ignore", "-q", "--", rel]).ok()?;
            if !ignored.status.success() {
                return None;
            }
            let bytes = dir_size(&dir);
            Some((dir, bytes))
        })
        .collect()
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
fn remove_worktree(wt: &Worktree, cwds: &[PathBuf], min_idle: Duration) -> anyhow::Result<()> {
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
    tokio::task::spawn_blocking(move || {
        run_pass(
            &repos,
            &policy,
            cwds.as_deref(),
            &known_sizes,
            dry_run,
            SystemTime::now(),
            crate::config::home_dir().as_deref(),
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

/// Delete the oldest top-level entries of `cache` until it is under its cap (or, on a dry run,
/// list them). `None` when it is already under. Symlinks are removed, never followed.
pub fn trim_cache(
    cache: &CacheConfig,
    home: Option<&Path>,
    dry_run: bool,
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
        let bytes = if meta.is_dir() {
            dir_size(&e.path())
        } else {
            std::os::unix::fs::MetadataExt::blocks(&meta).saturating_mul(512)
        };
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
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
    for (_, path, bytes, is_dir) in entries {
        if left <= max_bytes {
            break;
        }
        if !dry_run {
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

        let dry = trim_cache(&cache(&dir, 1.5), None, true).unwrap().unwrap();
        assert_eq!(dry.removals.len(), 2);
        assert!(dir.join("old").exists() && dir.join("mid").exists());

        let done = trim_cache(&cache(&dir, 1.5), None, false).unwrap().unwrap();
        let gone: Vec<&str> = done.removals.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(
            gone,
            [dir.join("old"), dir.join("mid")].map(|p| p.to_string_lossy().into_owned())
        );
        assert!(done.removals[0].bytes >= MIB as u64);
        assert!(done.removals[0].reason.starts_with("cache over "));
        assert!(!dir.join("old").exists() && !dir.join("mid").exists());
        assert!(dir.join("new").exists());
        assert!(trim_cache(&cache(&dir, 1.5), None, false)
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
        trim_cache(&cache(&dir, 1.0), None, false).unwrap().unwrap();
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
                trim_cache(&cache(&bad, 0.0), Some(&home), false).is_err(),
                "{} was accepted",
                bad.display()
            );
        }
        assert!(home.join("file").exists());
        let neg = CacheConfig {
            path: home.clone(),
            max_gb: -1.0,
        };
        assert!(trim_cache(&neg, Some(&home), false).is_err());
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
        let r = trim_cache(&cfg, Some(tmp.path()), true).unwrap().unwrap();
        assert_eq!(r.path, c);
        assert_eq!(r.removals.len(), 1);
    }

    /// A repo ignoring `target/` and `build/`, with a merged worktree and an unmerged one.
    fn build_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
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
        let merged = root.join("wt-merged");
        sh_git(
            &repo,
            &["worktree", "add", "-q", "-b", "m", merged.to_str().unwrap()],
        );
        let open = root.join("wt-open");
        sh_git(
            &repo,
            &["worktree", "add", "-q", "-b", "o", open.to_str().unwrap()],
        );
        commit(&open, "wip");
        for wt in [&merged, &open] {
            for d in ["target/debug", "app/build/out", "tools/build/gen"] {
                std::fs::create_dir_all(wt.join(d)).unwrap();
                std::fs::write(wt.join(d).join("blob"), vec![1u8; 4096]).unwrap();
            }
            std::fs::write(wt.join("run.log"), "x").unwrap();
        }
        // An untracked folder named `target` that is not ignored: someone's work.
        std::fs::create_dir_all(merged.join("docs/target")).unwrap();
        std::fs::write(merged.join("docs/.gitignore"), "!target/\n").unwrap();
        std::fs::write(merged.join("docs/target/notes.md"), "mine").unwrap();
        (tmp, repo, merged, open)
    }

    #[test]
    fn build_output_of_merged_worktrees_goes_and_nothing_else() {
        let (_tmp, repo, merged, open) = build_fixture();
        let found: Vec<PathBuf> = build_dirs(&merged).into_iter().map(|d| d.0).collect();
        assert!(found.contains(&merged.join("target")), "{found:?}");
        assert!(found.contains(&merged.join("app/build")), "{found:?}");
        assert!(
            !found.iter().any(|d| d.starts_with(merged.join("tools"))),
            "a folder with tracked files: {found:?}"
        );
        assert!(!found.contains(&merged.join("docs/target")), "not ignored");

        let repos = BTreeMap::from([("app".into(), repo.to_string_lossy().into_owned())]);
        let policy = CleanupConfig::default();
        let elsewhere = vec![PathBuf::from("/nowhere")];
        // A dry run deletes nothing but lists them.
        let dry = run_pass(
            &repos,
            &policy,
            Some(&elsewhere),
            &HashMap::new(),
            true,
            SystemTime::now(),
            None,
        );
        assert_eq!(dry.builds.len(), 2, "{:?}", dry.builds);
        assert!(merged.join("target").is_dir());

        // A process in the merged worktree keeps it all.
        let inside = vec![merged.join("app")];
        let busy = run_pass(
            &repos,
            &policy,
            Some(&inside),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
        );
        assert!(busy.builds.is_empty() && merged.join("target").is_dir());

        let pass = run_pass(
            &repos,
            &policy,
            Some(&elsewhere),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
        );
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert_eq!(pass.builds.len(), 2);
        assert!(pass
            .removed
            .iter()
            .all(|c| c.reason == "build output of a merged worktree"));
        assert!(!merged.join("target").exists() && !merged.join("app/build").exists());
        // The worktree itself stays (it is fresh), with its sources, logs and the rest.
        assert!(merged.join("base").is_file() && merged.join("run.log").is_file());
        assert!(merged.join("tools/build/keep.sh").is_file());
        assert!(merged.join("tools/build/gen/blob").is_file());
        assert!(merged.join("docs/target/notes.md").is_file());
        // The unmerged worktree keeps its build output.
        assert!(open.join("target/debug/blob").is_file());
        assert!(open.join("app/build/out/blob").is_file());

        // Turned off, nothing goes.
        std::fs::create_dir_all(merged.join("target")).unwrap();
        let off = CleanupConfig {
            build_output: false,
            ..CleanupConfig::default()
        };
        let pass = run_pass(
            &repos,
            &off,
            Some(&elsewhere),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
        );
        assert!(pass.builds.is_empty() && merged.join("target").is_dir());
        // Unknown processes: nothing goes either.
        let pass = run_pass(
            &repos,
            &policy,
            None,
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
        );
        assert!(pass.builds.is_empty() && merged.join("target").is_dir());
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
        );
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(!cache.join("old.crate").exists() && cache.join("new.crate").exists());
    }
}
