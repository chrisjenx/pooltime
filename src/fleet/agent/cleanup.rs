//! Resource reporting and the safe automatic cleanup: worktrees whose work is already on the
//! remote, the build output (untracked, git-ignored `target/` and `build/` folders) of merged
//! worktrees, caches over their size cap (configured ones and the usual build caches), the
//! folders of sessions with no project once they are done with them, and old leftovers in the
//! system's temporary folders ([`temp`]), and the conversations of sessions that are gone, their
//! text kept ([`conversations`]). Nothing else is ever deleted.
//!
//! Since Part 1 of the cleanup design (`docs/superpowers/specs/2026-12-19-fleet-cleanup-design.md`):
//! every cleaner has a mode ([`registry`]), every deletion asks the shared fail-closed
//! liveness check ([`live`]), unmerged worktrees go by removal tiers with backup refs first,
//! a squash merge counts through `gh` ([`prs`]), session events queue a pass at once
//! ([`events`]), and every pass is logged ([`log`]).

pub mod claims;
pub mod conversations;
pub mod events;
pub mod folders;
pub mod headroom;
pub mod idle_builds;
/// What ended builds left behind.
pub mod leftovers;
pub mod live;
pub mod log;
pub mod open_files;
#[cfg(any(target_os = "linux", test))]
mod proc_fs;
pub mod processes;
pub mod projects;
pub mod prs;
pub mod registry;
pub mod subscriptions;
pub mod temp;
pub mod times;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::bail;

use super::config::{CacheConfig, CleanupConfig, CleanupMode};
use super::resources::{dir_size, disk_usage, mem_total};
use super::worktrees::{self, keep_reasons, removal_reason, Worktree};
use crate::fleet::claude::ClaudeCli;
use crate::fleet::proto::{Cleanup, DiskUse, Resources, SessionInfo, WorktreeInfo};
use crate::util::human_bytes;

/// Removals kept for the report, newest first.
pub const MAX_CLEANED: usize = 20;

/// Notes on sessions kept for the report ([`SessionInfo::cleaned`]).
const MAX_NOTES: usize = 200;

/// What the agent last learned about its worktrees and what it removed; read on every report.
#[derive(Default)]
pub struct Tracker {
    session_folders: Vec<PathBuf>,
    /// As the last cleanup pass found them; `None`: each counts as claimed.
    claims: Option<claims::Claims>,
    commands: Vec<crate::fleet::proto::CommandInfo>,
    share: Option<crate::fleet::proto::ShareStatus>,
    secrets_login: Option<crate::fleet::proto::SecretsLoginStatus>,
    worktrees: Vec<Worktree>,
    sizes: HashMap<PathBuf, u64>,
    scanned: bool,
    cleaned: VecDeque<Cleanup>,
    profile_commands: HashMap<String, Vec<crate::fleet::proto::CommandInfo>>,
    /// Sessions' no-project folders and their sizes.
    folder_sizes: HashMap<PathBuf, u64>,
    sessions_root: Option<PathBuf>,
    /// What cleanup did to a session's folder, by session id.
    notes: VecDeque<(String, String)>,
    events: events::Events,
    pending: Vec<events::Event>,
    disk_use: Vec<DiskUse>,
    times: crate::fleet::proto::CleanupTimes,
}

impl Tracker {
    /// The cleanup times the fleet server sets ([`times`]); whether they are other ones now.
    pub fn set_times(&mut self, times: crate::fleet::proto::CleanupTimes) -> bool {
        std::mem::replace(&mut self.times, times) != times
    }

    /// `own` with the times the fleet server sets.
    pub fn policy(&self, own: &CleanupConfig) -> CleanupConfig {
        times::apply(own, &self.times)
    }

    /// Where no-project folders are, for [`Tracker::decorate`].
    pub fn set_sessions_root(&mut self, root: Option<PathBuf>) {
        self.sessions_root = root;
    }

    pub fn sessions_root(&self) -> Option<PathBuf> {
        self.sessions_root.clone()
    }

    /// What takes the disk's space ([`headroom::measure`]).
    pub fn set_disk_use(&mut self, uses: Vec<DiskUse>) {
        self.disk_use = uses;
    }

    pub fn set_folder_sizes(&mut self, sizes: HashMap<PathBuf, u64>) {
        self.folder_sizes = sizes;
    }

    pub fn folder_sizes(&self) -> HashMap<PathBuf, u64> {
        self.folder_sizes.clone()
    }

    /// Remember what cleanup did for `session_id` (`worktree removed (PR #12 merged)`).
    pub fn note(&mut self, session_id: &str, text: String) {
        self.notes.retain(|(id, _)| id != session_id);
        self.notes.push_front((session_id.to_owned(), text));
        self.notes.truncate(MAX_NOTES);
    }

    /// Compare this listing with the last (see [`events::Events::observe`]); the events wait
    /// for [`Tracker::take_events`].
    pub fn observe(
        &mut self,
        sessions: &[SessionInfo],
        complete: bool,
        now: SystemTime,
        settle: Duration,
    ) {
        self.session_folders = sessions.iter().map(|s| PathBuf::from(&s.cwd)).collect();
        let ev = self.events.observe(sessions, complete, now, settle);
        self.pending.extend(ev);
    }

    /// Where the sessions of the last listing work.
    pub fn session_folders(&self) -> Vec<PathBuf> {
        self.session_folders.clone()
    }

    pub fn take_events(&mut self) -> Vec<events::Event> {
        std::mem::take(&mut self.pending)
    }

    /// Fill in each session's no-project folder size and cleanup note.
    pub fn decorate(&self, sessions: &mut [SessionInfo]) {
        for s in sessions.iter_mut() {
            if let Some(root) = &self.sessions_root {
                let dir = [&s.cwd, &s.project_dir]
                    .into_iter()
                    .filter(|p| !p.is_empty())
                    .find_map(|p| folders::folder_of(root, Path::new(p)));
                if let Some(dir) = dir {
                    s.folder_bytes = Some(self.folder_sizes.get(&dir).copied().unwrap_or(0));
                }
            }
            if let Some((_, n)) = self.notes.iter().find(|(id, _)| *id == s.session_id) {
                s.cleaned = Some(n.clone());
            }
        }
    }

    pub fn set_share(&mut self, s: crate::fleet::proto::ShareStatus) {
        self.share = Some(s);
    }

    pub fn set_secrets_login(&mut self, s: Option<crate::fleet::proto::SecretsLoginStatus>) {
        self.secrets_login = s;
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

    pub fn set_claims(&mut self, c: Option<claims::Claims>) {
        self.claims = c;
    }

    pub fn set_worktrees(&mut self, mut wts: Vec<Worktree>) {
        for w in &mut wts {
            mark_claimed(w, self.claims.as_ref());
        }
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
        let limits = policy.limits();
        let worktrees: Vec<WorktreeInfo> = self
            .worktrees
            .iter()
            .map(|w| {
                let in_use = w.contains_any(&cwds);
                let idle = w.idle(now);
                let abandoned = worktrees::abandoned(w, in_use, now);
                let left = !abandoned.is_empty();
                WorktreeInfo {
                    project: left
                        .then(|| crate::fleet::claude::prs::origin_cached(w.repo_path.to_str()?))
                        .flatten(),
                    changed_at: w.changed().filter(|_| left).and_then(|t| {
                        let since = t.duration_since(UNIX_EPOCH).ok()?;
                        u64::try_from(since.as_millis()).ok()
                    }),
                    abandoned,
                    repo: w.repo.clone(),
                    path: w.path.to_string_lossy().into_owned(),
                    branch: w.branch.clone(),
                    bytes: self.sizes.get(&w.path).copied(),
                    merged: w.merged,
                    dirty: w.dirty,
                    unpushed: w.unpushed,
                    in_use,
                    idle_secs: idle.map(|d| d.as_secs()),
                    removable: keep_reasons(w, in_use, idle, &limits).is_empty(),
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
            disk_use: self.disk_use.clone(),
            disk_free_bytes: disk.map(|d| d.0),
            disk_total_bytes: disk.map(|d| d.1),
            mem_total_bytes: mem_total(),
            worktrees,
            cleaned: self.cleaned.iter().cloned().collect(),
            reclaimable_bytes,
            commands: self.commands.clone(),
            share: self.share.clone(),
            secrets_login: self.secrets_login.clone(),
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

/// The linked worktrees of `more` ([`projects::find`]), checkouts outside the list: what lies
/// outside a `.claude/worktrees/` is marked [`Worktree::by_hand`].
pub fn scan_more(more: &[(String, PathBuf)]) -> Vec<Worktree> {
    let mut out = Vec::new();
    for (name, path) in more {
        match worktrees::discover(name, path) {
            Ok(wts) => out.extend(wts.into_iter().map(|w| Worktree {
                by_hand: !worktrees::made_by_claude(&w.path),
                ..w
            })),
            Err(e) => tracing::debug!(repo = %name, "worktree scan failed: {e:#}"),
        }
    }
    out
}

/// The worktrees a pass judges: the listed repos', and with `[cleanup] every_repo` those of
/// `more` too.
pub fn scan_all(
    repos: &BTreeMap<String, String>,
    more: &[(String, PathBuf)],
    policy: &CleanupConfig,
) -> Vec<Worktree> {
    let mut wts = scan(repos);
    if policy.every_repo {
        wts.extend(scan_more(&other_repos(repos, more)));
    }
    wts
}

/// Working directories of this user's running processes. An error means they could not be
/// listed, so nothing may be treated as unused.
/// Limited in time: a dead network volume may never answer.
pub fn process_cwds() -> anyhow::Result<Vec<PathBuf>> {
    static STUCK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    open_files::timed(&STUCK, Duration::from_secs(40), list_process_cwds)
}

fn list_process_cwds() -> anyhow::Result<Vec<PathBuf>> {
    Ok(list_processes_at()?.into_iter().map(|(_, c)| c).collect())
}

/// This user's processes and where each works.
fn list_processes_at() -> anyhow::Result<Vec<(u32, PathBuf)>> {
    let found = platform_process_cwds()?;
    let cwds: Vec<PathBuf> = found.iter().map(|(_, c)| c.clone()).collect();
    let own = std::env::current_dir()?;
    if !probe_ok(&cwds, &own) {
        bail!(
            "the process list doesn't show this agent's own working directory {}: it can't be trusted",
            own.display()
        );
    }
    Ok(found)
}

/// What uses the machine besides the served profiles' sessions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Others {
    /// Where each program works, but for Claude Code itself.
    pub cwds: Vec<PathBuf>,
    /// Their command lines.
    pub commands: Vec<String>,
    /// The conversations of the profiles the agent doesn't serve, written in the activity window.
    pub transcripts: Vec<live::TranscriptHit>,
}

/// [`Others`] now. A process that started between the two looks counts as another program.
fn other_processes() -> anyhow::Result<Others> {
    static STUCK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let all = processes_by_id()?;
    let at = open_files::timed(&STUCK, Duration::from_secs(40), list_processes_at)?;
    Ok(others_of(all, at))
}

/// `all` (process ids and command lines) and `at` (process ids and where each works) without
/// Claude Code's own.
fn others_of(all: Vec<(u32, String)>, at: Vec<(u32, PathBuf)>) -> Others {
    let (claude, others): (Vec<_>, Vec<_>) = all.into_iter().partition(|(_, c)| is_claude(c));
    let claude: std::collections::HashSet<u32> = claude.into_iter().map(|(p, _)| p).collect();
    Others {
        cwds: at
            .into_iter()
            .filter(|(p, _)| !claude.contains(p))
            .map(|(_, c)| c)
            .collect(),
        commands: others.into_iter().map(|(_, c)| c).collect(),
        transcripts: Vec::new(),
    }
}

/// `cmd` runs Claude Code itself: `claude`, or its versioned program
/// (`~/.local/share/claude/versions/2.1.0`).
fn is_claude(cmd: &str) -> bool {
    let program = Path::new(argv0(cmd));
    program.file_name().is_some_and(|n| n == "claude")
        || program
            .parent()
            .is_some_and(|d| d.ends_with("claude/versions"))
}

/// The probe works: it lists `own`, the agent's own working directory (as given or resolved).
/// A listing that misses it may miss anything.
pub fn probe_ok(cwds: &[PathBuf], own: &Path) -> bool {
    // As given first: resolving a folder on a dead network volume may never return.
    if cwds.iter().any(|c| c == own) {
        return true;
    }
    let canon = own.canonicalize().ok();
    if cwds.iter().any(|c| canon.as_deref() == Some(c.as_path())) {
        return true;
    }
    cwds.iter().any(|c| {
        c.canonicalize()
            .ok()
            .zip(canon.as_ref())
            .is_some_and(|(a, b)| &a == b)
    })
}

#[cfg(target_os = "linux")]
fn platform_process_cwds() -> anyhow::Result<Vec<(u32, PathBuf)>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc")?.flatten() {
        if let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() {
            // Other users' processes are unreadable, and are not ours to protect.
            if let Ok(cwd) = std::fs::read_link(e.path().join("cwd")) {
                if !open_files::only_started_there(&e.path()) {
                    out.push((pid, cwd));
                }
            }
        }
    }
    if out.is_empty() {
        bail!("no process working directories readable under /proc");
    }
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn platform_process_cwds() -> anyhow::Result<Vec<(u32, PathBuf)>> {
    let uid = crate::fsutil::uid();
    let out = std::process::Command::new("lsof")
        .args(["-w", "-a", "-u", &uid.to_string(), "-d", "cwd", "-Fpcn"])
        .stdin(std::process::Stdio::null())
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let cwds = cwds_in(&text, &open_files::only_started_there(&text));
    if cwds.is_empty() {
        bail!(
            "lsof listed no working directories: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(cwds)
}

/// The working folders in `lsof -Fpcn` output, but for those of the processes `elsewhere`.
#[cfg(not(target_os = "linux"))]
fn cwds_in(text: &str, elsewhere: &std::collections::HashSet<u32>) -> Vec<(u32, PathBuf)> {
    let mut cwds = Vec::new();
    // No process has the id 0: one that can't be read counts as just any.
    let mut pid = 0;
    for l in text.lines() {
        if let Some(p) = l.strip_prefix('p') {
            pid = p.parse().unwrap_or(0);
        } else if let Some(cwd) = l.strip_prefix('n').filter(|_| !elsewhere.contains(&pid)) {
            cwds.push((pid, PathBuf::from(cwd)));
        }
    }
    cwds
}

/// One worktree as a cleanup pass judged it.
#[derive(Debug)]
pub struct Verdict {
    pub worktree: Worktree,
    pub idle: Option<Duration>,
    /// Empty when the policy removes it.
    pub keep: Vec<String>,
    pub bytes: Option<u64>,
    /// The worktree cleaner is in report mode: it would have gone, but stays.
    pub report_only: bool,
    /// The backup ref written before it went.
    pub backup: Option<String>,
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

impl CacheReport {
    /// All that went as one, and how many entries that was; the agent's own log names each. One
    /// entry goes by its own path, without a number. `None` when nothing went.
    fn as_one(&self) -> Option<(Cleanup, Option<u32>)> {
        let last = self.removals.last()?;
        if self.removals.len() == 1 {
            return Some((last.clone(), None));
        }
        let one = Cleanup {
            at: last.at,
            path: self.path.to_string_lossy().into_owned(),
            bytes: self.removals.iter().map(|r| r.bytes).sum(),
            reason: last.reason.clone(),
        };
        Some((one, u32::try_from(self.removals.len()).ok()))
    }

    /// What the pass decided: as one what went, and each entry that only would go.
    fn decided(&self, removed: &std::collections::HashSet<&str>) -> Vec<(Cleanup, Option<u32>)> {
        match self.as_one() {
            Some(one) if removed.contains(one.0.path.as_str()) => vec![one],
            _ => self.removals.iter().map(|r| (r.clone(), None)).collect(),
        }
    }
}

/// What one pass found and did.
#[derive(Debug, Default)]
pub struct PassReport {
    pub worktrees: Vec<Verdict>,
    /// The worktrees sessions have, as the pass found them ([`claims`]).
    pub claims: Option<claims::Claims>,
    /// Build output of merged worktrees deleted (or, on a dry run, that would be).
    pub builds: Vec<Cleanup>,
    pub caches: Vec<CacheReport>,
    /// Old cache entries that went (or would) to keep part of the disk free, one per cache.
    pub old_caches: Vec<Cleanup>,
    /// Caches left alone this pass because the tool that fills them is running (or running
    /// processes are unknown).
    pub skipped: Vec<String>,
    /// Removals actually made (none on a dry run).
    pub removed: Vec<Cleanup>,
    pub errors: Vec<String>,
    /// Every target and what was done with it, for the cleanup log.
    pub decisions: Vec<log::Decision>,
    /// What cleanup did for a session (session id, note), from an event pass.
    pub notes: Vec<(String, String)>,
}

/// What runs on the machine right now, asked again just before something is deleted.
pub trait Live {
    /// Working directories of the running sessions and processes; `None` when unknown.
    fn cwds(&self) -> Option<Vec<PathBuf>>;
    /// Command lines of the running processes; `None` when unknown.
    fn commands(&self) -> Option<Vec<String>>;
    /// Everything the shared liveness check reads, sampled now ([`live::Snapshot`]).
    fn snapshot(&self) -> live::Snapshot;
    /// The worktrees sessions have ([`claims`]); `None` when unknown (each counts as claimed).
    fn claims(&self) -> Option<claims::Claims> {
        None
    }
    /// The same for the last look just before a delete: nothing reused from earlier samples.
    fn last_look(&self) -> live::Snapshot {
        self.snapshot()
    }
    /// What uses the machine besides the served profiles' sessions; `None` when unknown.
    fn others(&self) -> Option<Others> {
        None
    }
    /// What the running processes hold open; `None` when unknown.
    fn open(&self) -> Option<open_files::OpenFiles> {
        None
    }
    /// Every session each profile lists, terminal ones too; `None` when a listing failed. A
    /// profile whose list proves nothing (empty, or with a row without an id) is left out.
    fn listed(&self) -> Option<Vec<conversations::Listed>> {
        None
    }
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
    fn snapshot(&self) -> live::Snapshot {
        live::Snapshot::default()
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
    let only_builds = |d: &Path| worktrees::holds_own(&wt.path, &wt.repo_path, d).is_none();
    let dirs: Vec<PathBuf> = build_dirs(&wt.path)
        .into_iter()
        .filter(|d| idle(d) && only_builds(d))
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
        if !is_build_dir(&fresh.path, &dir) || !idle(&dir) || !only_builds(&dir) {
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

use live::mentions;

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
    keeping_time(dir.parent(), || {
        dirs.iter().rev().try_for_each(std::fs::remove_dir)
    })?;
    Ok(freed)
}

/// Delete something in `folder` with `f`: the time of a folder says when somebody last worked there,
/// and that isn't now.
fn keeping_time<T>(folder: Option<&Path>, f: impl FnOnce() -> T) -> T {
    let written = folder.and_then(|p| std::fs::metadata(p).ok()?.modified().ok());
    let done = f();
    if let (Some(p), Some(t)) = (folder, written) {
        if let Err(e) = std::fs::File::open(p).and_then(|d| d.set_modified(t)) {
            tracing::debug!(path = %p.display(), "cleanup: its time can't be set back: {e}");
        }
    }
    done
}

/// What a pass needs besides the repos and the policy.
pub struct Extras<'a> {
    /// Merged pull requests by branch (squash merges); [`prs::NoPrs`] for git ancestry only.
    pub prs: &'a dyn prs::PrLookup,
    /// Where no-project folders are; `None` skips their cleaner.
    pub sessions_root: Option<PathBuf>,
    /// The system's temporary folders; `None` skips their cleaner.
    pub temp: Option<temp::Setup>,
    /// Checkouts beside the configured ones ([`projects::find`]). Without `[cleanup]
    /// every_repo` their worktrees stay, and only lose old build output when the disk fills up.
    pub more_repos: Vec<(String, PathBuf)>,
    /// The agent's state folder; `None` skips the conversations' cleaner.
    pub state_dir: Option<PathBuf>,
    /// The disk now; `None` doesn't look at it.
    pub disk: Option<&'a dyn Fn() -> Option<headroom::Disk>>,
}

impl Default for Extras<'_> {
    fn default() -> Self {
        Extras {
            prs: &prs::NoPrs,
            sessions_root: None,
            temp: None,
            more_repos: Vec::new(),
            state_dir: None,
            disk: None,
        }
    }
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
    run_pass_with(
        repos,
        policy,
        cwds,
        known_sizes,
        dry_run,
        now,
        home,
        live,
        &Extras::default(),
    )
}

/// Ask `prs` whether a merged pull request's head is exactly the worktree's HEAD (a branch that
/// isn't the default one, with a HEAD git doesn't already find merged).
fn fill_merged_pr(wt: &mut Worktree, prs: &dyn prs::PrLookup) {
    let (Some(branch), Some(head)) = (wt.branch.as_deref(), wt.head.as_deref()) else {
        return;
    };
    if wt.in_default || wt.dirty || wt.default_branch.as_deref() == Some(branch) {
        return;
    }
    if let Some(n) = prs
        .merged(&wt.repo_path, branch, head)
        .and_then(|list| prs::merged_at_head(&list, head))
    {
        wt.merged_pr = Some(n);
        wt.merged = true;
    }
}

/// [`fill_merged_pr`] for all, those asked about longest ago first: a pass asks about only so
/// many, and the same ones must not always be left out.
fn fill_merged_prs(wts: &mut [Worktree], prs: &dyn prs::PrLookup) {
    let mut order: Vec<&mut Worktree> = wts.iter_mut().collect();
    order.sort_by_cached_key(|w| {
        w.branch
            .as_deref()
            .and_then(|b| prs.last_asked(&w.repo_path, b))
    });
    for wt in order {
        fill_merged_pr(wt, prs);
    }
}

/// Fill in who has `wt`; `None` when that can't be told.
fn mark_claimed(wt: &mut Worktree, claims: Option<&claims::Claims>) {
    wt.claimed = claims.is_none_or(|c| c.has(&wt.path));
    wt.by = claims.map_or(claims::By::Session, |c| c.by(&wt.path));
    // A session can work in one from elsewhere (`git -C`) and leave no trace in its folder.
    let used = claims.and_then(|c| c.last_used(&wt.path));
    if wt.claimed && wt.touched.is_some() {
        wt.touched = wt.touched.max(used);
    }
}

/// The machine as it counts for `wt`, when that is another than `seen`: one whose work landed isn't
/// used by a session that is over, and one that no session has not by one that is gone.
fn without_ended(
    wt: &Worktree,
    seen: &live::Snapshot,
    claims: Option<&claims::Claims>,
) -> Option<live::Snapshot> {
    let claims = claims?;
    if !wt.claimed {
        return Some(seen.without_gone(&claims.gone));
    }
    let over = &claims.over;
    let there = |s: &SessionInfo| {
        live::over(s) && over.contains(&s.session_id) && live::inside(Path::new(&s.cwd), &wt.path)
    };
    let any = seen.sessions.as_ref().is_some_and(|l| l.iter().any(there));
    (wt.work_done() && any).then(|| seen.without(over))
}

/// A session or process of `seen` works in `wt`, or that can't be told.
fn works_in(wt: &Worktree, seen: &live::Snapshot) -> bool {
    let sessions = seen.sessions.as_ref().map(|s| session_cwds(s));
    let any = |cwds: &Option<Vec<PathBuf>>| cwds.as_ref().is_none_or(|c| wt.contains_any(c));
    any(&seen.processes) || any(&sessions)
}

/// Another listed worktree lies inside `wt` (made from inside it): it goes first.
fn holds_worktree(wt: &Worktree, all: &[PathBuf]) -> bool {
    all.iter().any(|p| p != &wt.path && p.starts_with(&wt.path))
}

fn decision(
    cleaner: &str,
    target: &Path,
    bytes: Option<u64>,
    action: log::Action,
    why: Vec<String>,
) -> log::Decision {
    log::Decision {
        at: crate::util::now_ms(),
        cleaner: cleaner.into(),
        target: target.to_string_lossy().into_owned(),
        bytes,
        count: None,
        action,
        why,
    }
}

/// [`run_pass`] with merge lookups and the no-project folder cleaner. Every cleaner runs as
/// `[cleanup] mode`, `off` and `report_only` say.
#[allow(clippy::too_many_arguments)]
pub fn run_pass_with(
    repos: &BTreeMap<String, String>,
    policy: &CleanupConfig,
    cwds: Option<&[PathBuf]>,
    known_sizes: &HashMap<PathBuf, u64>,
    dry_run: bool,
    now: SystemTime,
    home: Option<&Path>,
    live: &dyn Live,
    extras: &Extras<'_>,
) -> PassReport {
    let mut report = PassReport::default();
    let limits = policy.limits();
    let wt_mode = policy.mode_of("worktrees");
    let build_mode = policy.mode_of("build-output");
    let cache_mode = policy.mode_of("caches");
    let snap = live.snapshot();
    let mut staying: Vec<Worktree> = Vec::new();
    if wt_mode != CleanupMode::Off || build_mode != CleanupMode::Off {
        let mut wts = scan_all(repos, &extras.more_repos, policy);
        // A worktree made from inside another goes first.
        wts.sort_by_key(|w| std::cmp::Reverse(w.path.components().count()));
        let all: Vec<PathBuf> = wts.iter().map(|w| w.path.clone()).collect();
        let mut open = None;
        fill_merged_prs(&mut wts, extras.prs);
        let claims = wts
            .iter()
            .any(|w| worktrees::made_by_claude(&w.path))
            .then(|| live.claims())
            .flatten();
        for w in &mut wts {
            mark_claimed(w, claims.as_ref());
        }
        report.claims = claims;
        for wt in wts {
            let idle = wt.idle(now);
            let quieter = without_ended(&wt, &snap, report.claims.as_ref());
            let in_use = match &quieter {
                Some(seen) => works_in(&wt, seen),
                None => cwds.is_none_or(|c| wt.contains_any(c)),
            };
            let mut keep = keep_reasons(&wt, in_use, idle, &limits);
            if cwds.is_none() {
                keep.retain(|r| r != "in use");
                keep.push("running processes unknown".to_owned());
            }
            if holds_worktree(&wt, &all) {
                keep.push("holds another worktree".to_owned());
            }
            if keep.is_empty() {
                let seen = quieter.as_ref().unwrap_or(&snap);
                if let Some(why) = seen.why_live(&wt.path, None, now) {
                    keep.push(why);
                }
            }
            if keep.is_empty() {
                let open = open.get_or_insert_with(|| live.open());
                keep.extend(why_open(&wt, open.as_ref(), idle, &limits));
            }
            if keep.is_empty() && wt.lost.is_none() && worktrees::unaccounted(&wt.path) {
                keep.push(worktrees::UNACCOUNTED.to_owned());
            }
            let report_only = wt_mode != CleanupMode::On;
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
            let mut backup = None;
            if keep.is_empty() && !dry_run && !report_only {
                match remove_worktree(&wt, live, &limits, None) {
                    Ok(done) => {
                        let reason = removal_reason(&wt, idle);
                        for r in done.backup.iter().chain(&done.strays) {
                            report.decisions.push(decision(
                                "worktrees",
                                &wt.path,
                                None,
                                log::Action::BackedUp,
                                vec![r.clone()],
                            ));
                        }
                        if done.unlocked {
                            report.decisions.push(decision(
                                "worktrees",
                                &wt.path,
                                None,
                                log::Action::Unlocked,
                                vec!["its lock's process is gone".into()],
                            ));
                        }
                        report.decisions.push(decision(
                            "worktrees",
                            &wt.path,
                            bytes,
                            log::Action::Removed,
                            vec![reason.clone()],
                        ));
                        let c = Cleanup {
                            at: crate::util::now_ms(),
                            path: wt.path.to_string_lossy().into_owned(),
                            bytes: bytes.unwrap_or(0),
                            reason: match &done.backup {
                                Some(r) => format!("{reason}; commits kept in {r}"),
                                None => reason,
                            },
                        };
                        tracing::info!(
                            path = %c.path,
                            bytes = c.bytes,
                            reason = %c.reason,
                            "removed worktree"
                        );
                        report.removed.push(c);
                        backup = done.backup;
                    }
                    Err(e) => {
                        report.decisions.push(decision(
                            "worktrees",
                            &wt.path,
                            bytes,
                            log::Action::Failed,
                            vec![format!("{e:#}")],
                        ));
                        keep.push(format!("removal failed: {e:#}"));
                        report.errors.push(format!("{}: {e:#}", wt.path.display()));
                    }
                }
            } else if wt_mode != CleanupMode::Off {
                let (action, why) = if keep.is_empty() {
                    (log::Action::WouldRemove, vec![removal_reason(&wt, idle)])
                } else {
                    (log::Action::Kept, keep.clone())
                };
                report
                    .decisions
                    .push(decision("worktrees", &wt.path, bytes, action, why));
            }
            // A worktree that stays (for now) loses its build output once its work has landed
            // and it sits idle, clean and unused. One about to be removed takes its build
            // output along.
            let stays = !keep.is_empty() || report_only;
            let builds = policy.build_output && build_mode != CleanupMode::Off;
            if builds && stays && !wt.by_hand {
                let dry = dry_run || build_mode == CleanupMode::Report;
                clean_build_output(&wt, cwds, live, dry, now, &mut report);
            }
            if stays && wt.lost.is_none() {
                staying.push(wt.clone());
            }
            if wt_mode != CleanupMode::Off {
                report.worktrees.push(Verdict {
                    worktree: wt,
                    idle,
                    keep,
                    bytes,
                    report_only: report_only && !dry_run,
                    backup,
                });
            }
        }
    }
    if build_mode == CleanupMode::On && !dry_run {
        idle_builds::finish_left(&staying, &mut report);
    }
    if policy.build_output && policy.build_output_hours > 0 && build_mode != CleanupMode::Off {
        let cx = idle_builds::Setup {
            worktrees: &staying,
            live,
            now,
            dry_run: dry_run || build_mode == CleanupMode::Report,
            age: Duration::from_secs(policy.build_output_hours.saturating_mul(3600)),
        };
        idle_builds::run(&cx, &mut report);
    }
    if cache_mode != CleanupMode::Off {
        let dry = dry_run || cache_mode == CleanupMode::Report;
        if let (Some(home), false, true) = (home, dry, policy.builtin_caches) {
            headroom::finish_left(home);
        }
        trim_caches(policy, home, dry, now, live, &mut report);
        if let (Some(home), true) = (home, policy.builtin_caches) {
            let cx = leftovers::Setup {
                home,
                temp: (extras.temp.as_ref())
                    .filter(|t| dry || t.mode == CleanupMode::On)
                    .map_or(&[], |t| &t.roots),
                worktrees: &staying,
                live,
                now,
                dry_run: dry,
            };
            leftovers::run(&cx, &mut report);
        }
    }
    if let Some(root) = &extras.sessions_root {
        let cleaner = folders::SessionFolders {
            root: root.clone(),
            finished: Duration::from_secs(policy.folder_finished_days.saturating_mul(86_400)),
            trash: Duration::from_secs(policy.folder_trash_days.saturating_mul(86_400)),
            quiet: Duration::from_secs(policy.merged_settle_minutes.saturating_mul(60)),
        };
        let fresh = || live.last_look();
        let cx = registry::Pass {
            now,
            dry_run,
            tier: registry::Tier::Normal,
            snapshot: &snap,
            fresh: &fresh,
        };
        for d in registry::run(&cleaner, &cx, policy.mode_of(cleaner_id(&cleaner))) {
            if matches!(d.action, log::Action::Trashed | log::Action::Removed) {
                report.removed.push(Cleanup {
                    at: d.at,
                    path: d.target.clone(),
                    bytes: d.bytes.unwrap_or(0),
                    reason: d.why.join(", "),
                });
            }
            if d.action == log::Action::Failed {
                report
                    .errors
                    .push(format!("{}: {}", d.target, d.why.join(", ")));
            }
            report.decisions.push(d);
        }
    }
    if let Some(setup) = &extras.temp {
        clean_temp(setup, now, dry_run, &snap, live, &mut report);
    }
    if let Some(state_dir) = &extras.state_dir {
        let cx = conversations::Setup::new(state_dir, live, now, dry_run);
        conversations::run(policy, &cx, &mut report);
    }
    // Last, with what the rest freed: whether enough of the disk is free.
    if let Some(disk) = extras
        .disk
        .and_then(|d| d())
        .filter(|d| headroom::missing(*d, policy.keep_free_percent) > 0)
    {
        if build_mode != CleanupMode::Off && !policy.every_repo {
            staying.extend(scan_more(&other_repos(repos, &extras.more_repos)));
        }
        let cx = headroom::Setup {
            home,
            worktrees: &staying,
            live,
            now,
            dry_run,
        };
        headroom::run(policy, disk, &cx, &mut report);
    }
    // Build output and caches, as their own decisions.
    let removed: std::collections::HashSet<&str> =
        report.removed.iter().map(|c| c.path.as_str()).collect();
    let mut more = Vec::new();
    let builds = report.builds.iter().cloned();
    let trimmed = report.caches.iter().flat_map(|c| c.decided(&removed));
    let old = report.old_caches.iter().cloned();
    for (cleaner, c, count) in (builds.map(|c| ("build-output", c, None)))
        .chain(trimmed.map(|(c, n)| ("caches", c, n)))
        .chain(old.map(|c| ("caches", c, None)))
    {
        let action = if removed.contains(c.path.as_str()) {
            log::Action::Removed
        } else {
            log::Action::WouldRemove
        };
        more.push(log::Decision {
            at: c.at,
            cleaner: cleaner.into(),
            target: c.path,
            bytes: Some(c.bytes),
            count,
            action,
            why: vec![c.reason],
        });
    }
    report.decisions.extend(more);
    report
}

/// Old leftovers in the system's temporary folders ([`temp`]).
fn clean_temp(
    setup: &temp::Setup,
    now: SystemTime,
    dry_run: bool,
    snap: &live::Snapshot,
    live: &dyn Live,
    report: &mut PassReport,
) {
    if !dry_run {
        temp::recover_left_in(&setup.roots);
    }
    let fresh = || live.last_look();
    let cx = registry::Pass {
        now,
        dry_run,
        tier: registry::Tier::Normal,
        snapshot: snap,
        fresh: &fresh,
    };
    let ds = temp::collapse(registry::run(&setup.cleaner(), &cx, setup.mode));
    if !dry_run {
        for line in temp::describe(&ds, false) {
            tracing::info!("cleanup: {line}");
        }
    }
    for d in ds {
        let n = d.count.unwrap_or(1);
        match d.action {
            log::Action::Removed => report.removed.push(Cleanup {
                at: d.at,
                path: d.target.clone(),
                bytes: d.bytes.unwrap_or(0),
                reason: format!("{n} old leftovers: {}", d.why.join(", ")),
            }),
            log::Action::Failed => {
                report
                    .errors
                    .push(format!("{}: {n} entries: {}", d.target, d.why.join(", ")))
            }
            _ => {}
        }
        report.decisions.push(d);
    }
}

/// The repos in `more` that aren't one of `repos` under another name.
pub fn other_repos(
    repos: &BTreeMap<String, String>,
    more: &[(String, PathBuf)],
) -> Vec<(String, PathBuf)> {
    let known: Vec<PathBuf> = repos
        .values()
        .filter_map(|p| Path::new(p).canonicalize().ok())
        .collect();
    more.iter()
        .filter(|(_, p)| {
            p.canonicalize()
                .is_ok_and(|r| !known.contains(&r) && r.join(".git").is_dir())
        })
        .cloned()
        .collect()
}

fn cleaner_id(c: &dyn registry::Cleaner) -> &'static str {
    c.id()
}

fn folders_id() -> &'static str {
    "session-folders"
}

/// Trim every effective cache over its cap.
fn trim_caches(
    policy: &CleanupConfig,
    home: Option<&Path>,
    dry_run: bool,
    now: SystemTime,
    live: &dyn Live,
    report: &mut PassReport,
) {
    for (cache, builtin) in effective_caches(policy, home) {
        if builtin && !expand(&cache.path, home).is_dir() {
            continue;
        }
        let dir = expand(&cache.path, home);
        if let Some(why) = cache_tool(&dir).and_then(|t| tool_blocks(t, live)) {
            // On a busy machine some Gradle always runs; this cache can be trimmed all the same.
            if headroom::is_build_cache(&dir) && check_cache_dir(&dir, home).is_ok() {
                let max = (cache.max_gb.max(0.0) * f64::from(1u32 << 30)) as u64;
                let done = headroom::trim_build_cache(&dir, max, dry_run, now, live, report);
                if let Some(c) = done {
                    if !dry_run {
                        tracing::info!(path = %c.path, bytes = c.bytes, reason = %c.reason, "trimmed cache");
                        report.removed.push(c.clone());
                    }
                    report.old_caches.push(c);
                }
                continue;
            }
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
                    report.removed.extend(c.as_one().map(|(one, _)| one));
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
}

/// A pass for session events ([`events::Event`]): the worktree each event's session worked in
/// goes at once (no idle wait) when its work is merged (in the default branch, a merged pull
/// request at its HEAD, or its upstream deleted with nothing unpushed), it is clean, and nothing
/// uses it; the event's own session counts only while active, pinned, or its transcript was
/// written within the settle time. Anything else waits for the scheduled pass. Blocking.
pub fn run_event_pass(
    repos: &BTreeMap<String, String>,
    more: &[(String, PathBuf)],
    policy: &CleanupConfig,
    evs: &[events::Event],
    live: &dyn Live,
    prs: &dyn prs::PrLookup,
    dry_run: bool,
) -> PassReport {
    let mut report = PassReport::default();
    let mode = policy.mode_of("worktrees");
    if mode == CleanupMode::Off || evs.is_empty() {
        return report;
    }
    let now = SystemTime::now();
    let settle = Duration::from_secs(policy.merged_settle_minutes.saturating_mul(60));
    let snap = live.snapshot();
    let wts = scan_all(repos, more, policy);
    let all: Vec<PathBuf> = wts.iter().map(|w| w.path.clone()).collect();
    let no_wait = worktrees::Limits::all(Duration::ZERO);
    let mut done: Vec<PathBuf> = Vec::new();
    for ev in evs {
        let Some(wt) = wts
            .iter()
            .find(|w| w.contains_any(std::slice::from_ref(&ev.cwd)))
        else {
            continue;
        };
        if done.contains(&wt.path) {
            continue;
        }
        done.push(wt.path.clone());
        let mut wt = wt.clone();
        fill_merged_pr(&mut wt, prs);
        let owner = live::Owner {
            session_id: ev.session_id.clone(),
            quiet: settle,
        };
        let idle = wt.idle(now);
        let mut keep = keep_reasons(&wt, false, idle, &no_wait);
        if !matches!(
            worktrees::tier(&wt),
            Some(worktrees::Tier::Merged | worktrees::Tier::UpstreamGone)
        ) {
            keep.push("not merged: waits for its idle limit".into());
        }
        if holds_worktree(&wt, &all) {
            keep.push("holds another worktree".into());
        }
        if keep.is_empty() && taken_by_another(&wt, live, &owner) {
            keep.push(TAKEN.into());
        }
        if keep.is_empty() {
            if let Some(why) = snap.why_live(&wt.path, Some(&owner), now) {
                keep.push(why);
            }
        }
        if keep.is_empty() && wt.lost.is_none() && worktrees::unaccounted(&wt.path) {
            keep.push(worktrees::UNACCOUNTED.to_owned());
        }
        let size = dir_size(&wt.path);
        let bytes = Some(size);
        if !keep.is_empty() {
            report.decisions.push(decision(
                "worktrees",
                &wt.path,
                bytes,
                log::Action::Kept,
                keep,
            ));
            continue;
        }
        let pr = ev.pr.or(wt.merged_pr);
        let why = format!(
            "{} ({}), clean",
            match pr {
                Some(n) => format!("PR #{n} merged"),
                None => "merged".to_owned(),
            },
            ev.cause.as_str()
        );
        if dry_run || mode == CleanupMode::Report {
            report.decisions.push(decision(
                "worktrees",
                &wt.path,
                bytes,
                log::Action::WouldRemove,
                vec![why],
            ));
            continue;
        }
        match remove_worktree(&wt, live, &no_wait, Some(&owner)) {
            Ok(done) => {
                tracing::info!(path = %wt.path.display(), why = %why, "removed worktree on a session event");
                for r in done.backup.iter().chain(&done.strays) {
                    report.decisions.push(decision(
                        "worktrees",
                        &wt.path,
                        None,
                        log::Action::BackedUp,
                        vec![r.clone()],
                    ));
                }
                report.decisions.push(decision(
                    "worktrees",
                    &wt.path,
                    bytes,
                    log::Action::Removed,
                    vec![why.clone()],
                ));
                report.removed.push(Cleanup {
                    at: crate::util::now_ms(),
                    path: wt.path.to_string_lossy().into_owned(),
                    bytes: size,
                    reason: why,
                });
                let note = match pr {
                    Some(n) => format!("worktree removed (PR #{n} merged)"),
                    None => "worktree removed (merged)".to_owned(),
                };
                report.notes.push((ev.session_id.clone(), note));
            }
            Err(e) => {
                report.decisions.push(decision(
                    "worktrees",
                    &wt.path,
                    bytes,
                    log::Action::Failed,
                    vec![format!("{e:#}")],
                ));
                report.errors.push(format!("{}: {e:#}", wt.path.display()));
            }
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

/// A program (an editor, say) has something in the worktree open. When that can't be told, it is
/// only kept if it goes early because no session has it.
fn why_open(
    wt: &Worktree,
    open: Option<&open_files::OpenFiles>,
    idle: Option<Duration>,
    limits: &worktrees::Limits,
) -> Option<String> {
    let Some(open) = open else {
        let claimed = Worktree {
            claimed: true,
            by: claims::By::Session,
            ..wt.clone()
        };
        let early = wt.lost.is_some() || !keep_reasons(&claimed, false, idle, limits).is_empty();
        return early.then(|| "whether a program has it open is unknown".to_owned());
    };
    let real = wt.path.canonicalize().ok();
    std::iter::once(&wt.path)
        .chain(&real)
        .any(|p| headroom::is_open(p, open))
        .then(|| "a program has it open".to_owned())
}

/// Why an event leaves a worktree to the scheduled pass and its idle limits.
const TAKEN: &str = "another session may have it";

/// A session other than the one the removal is for has a worktree of Claude's, or that can't be
/// told.
fn taken_by_another(wt: &Worktree, live: &dyn Live, owner: &live::Owner) -> bool {
    worktrees::made_by_claude(&wt.path)
        && live
            .claims()
            .is_none_or(|c| c.has_besides(&wt.path, Some(&owner.session_id)))
}

/// Judge the worktree again from fresh git state, and the machine as it is now, just before
/// removing it. `owner` is the session an event pass removes it for (see [`live::Owner`]); a
/// scheduled pass has none and every session counts.
fn remove_worktree(
    wt: &Worktree,
    live: &dyn Live,
    limits: &worktrees::Limits,
    owner: Option<&live::Owner>,
) -> anyhow::Result<worktrees::Removal> {
    if owner.is_none() && live.cwds().is_none() {
        bail!("running processes unknown at a last check");
    }
    let Some(mut now) = worktrees::recheck(wt) else {
        bail!("it changed or vanished before removal");
    };
    if now.head == wt.head && wt.merged_pr.is_some() {
        now.merged_pr = wt.merged_pr;
        now.merged = true;
    }
    // A session may have taken it up since.
    if owner.is_some_and(|o| taken_by_another(&now, live, o)) {
        bail!("kept after a last check: {TAKEN}");
    }
    let claims = live.claims();
    mark_claimed(&mut now, claims.as_ref());
    if wt.claimed && !now.claimed {
        (now.claimed, now.by) = (true, wt.by);
    }
    let mut seen = live.last_look();
    let in_use = match owner {
        // The snapshot below judges the sessions, the owner discounted.
        Some(_) => false,
        None => match without_ended(&now, &seen, claims.as_ref()) {
            Some(quieter) => {
                seen = quieter;
                works_in(&now, &seen)
            }
            None => live.cwds().is_none_or(|c| now.contains_any(&c)),
        },
    };
    let at = SystemTime::now();
    let mut keep = keep_reasons(&now, in_use, now.idle(at), limits);
    keep.extend(why_open(&now, live.open().as_ref(), now.idle(at), limits));
    if let Some(why) = seen.why_live(&now.path, owner, at) {
        keep.push(why);
    }
    if !keep.is_empty() {
        bail!("kept after a last check: {}", keep.join(", "));
    }
    worktrees::remove(&now, |aside| {
        let open = || why_open(aside, live.open().as_ref(), aside.idle(at), limits);
        // As above, the sessions of an event's owner don't count.
        let inside = || owner.is_none() && live.cwds().is_none_or(|c| aside.contains_any(&c));
        open().or_else(|| inside().then(|| "in use".to_owned()))
    })
}

/// How long a transcript scan is reused within a pass.
const TRANSCRIPT_TTL: Duration = Duration::from_secs(120);

/// The machine as it is now: sessions of every profile plus process working directories, and
/// process command lines. Called on a blocking thread.
struct Fresh {
    clis: Vec<ClaudeCli>,
    home: Option<PathBuf>,
    /// The agent's state folder, with the records of its moves.
    state_dir: Option<PathBuf>,
    /// When the machine started.
    booted: Option<SystemTime>,
    rt: tokio::runtime::Handle,
    transcripts: std::sync::Mutex<Option<(std::time::Instant, Vec<live::TranscriptHit>)>>,
}

impl Fresh {
    fn new(clis: &[ClaudeCli], state_dir: Option<PathBuf>) -> Self {
        Fresh {
            clis: clis.to_vec(),
            state_dir,
            booted: (super::resume::this_boot().1).map(|ms| UNIX_EPOCH + Duration::from_millis(ms)),
            home: crate::config::home_dir(),
            rt: tokio::runtime::Handle::current(),
            transcripts: std::sync::Mutex::new(None),
        }
    }

    fn sessions(&self) -> Option<Vec<SessionInfo>> {
        let mut all = Vec::new();
        for cli in &self.clis {
            all.extend(self.rt.block_on(cli.list()).ok()?);
        }
        Some(all)
    }

    /// The transcripts written in the activity window: a scan up to [`TRANSCRIPT_TTL`] old,
    /// unless `rescan`.
    fn transcripts(&self, rescan: bool) -> Option<Vec<live::TranscriptHit>> {
        let mut cached = self.transcripts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, hits)) = cached.as_ref() {
            if !rescan && at.elapsed() < TRANSCRIPT_TTL {
                return Some(hits.clone());
            }
        }
        let dirs: Vec<PathBuf> = self.clis.iter().map(|c| c.resolved_config_dir()).collect();
        let hits = live::scan_transcripts(&dirs, SystemTime::now(), live::ACTIVITY_WINDOW)?;
        *cached = Some((std::time::Instant::now(), hits.clone()));
        Some(hits)
    }
}

impl Live for Fresh {
    fn cwds(&self) -> Option<Vec<PathBuf>> {
        let mut cwds = process_cwds().ok()?;
        cwds.extend(session_cwds(&self.sessions()?));
        Some(cwds)
    }

    fn commands(&self) -> Option<Vec<String>> {
        process_commands().ok()
    }

    fn others(&self) -> Option<Others> {
        let served: Vec<PathBuf> = self.clis.iter().map(|c| c.resolved_config_dir()).collect();
        let unserved = claims::unserved(self.home.as_deref()?, &served)?;
        let transcripts =
            live::scan_transcripts(&unserved, SystemTime::now(), live::ACTIVITY_WINDOW)?;
        // Last, as it says what runs right now.
        let programs = other_processes()
            .map_err(|e| tracing::debug!("cleanup: other programs unknown: {e:#}"))
            .ok()?;
        Some(Others {
            transcripts,
            ..programs
        })
    }

    fn snapshot(&self) -> live::Snapshot {
        self.sample(false)
    }

    fn last_look(&self) -> live::Snapshot {
        self.sample(true)
    }

    fn claims(&self) -> Option<claims::Claims> {
        // Before the sessions: a move that ends meanwhile has started its session by then.
        let moving = match &self.state_dir {
            Some(dir) => super::moves::record::folders_held(dir)?,
            None => Vec::new(),
        };
        let served: Vec<PathBuf> = self.clis.iter().map(|c| c.resolved_config_dir()).collect();
        let unserved = claims::unserved(self.home.as_deref()?, &served)?;
        // Done, and it wrote nothing for a while: `done` alone only means that a turn ended.
        let wrote: std::collections::HashSet<String> = self
            .transcripts(true)?
            .into_iter()
            .map(|t| t.session_id)
            .collect();
        // Every id of theirs: the conversation goes on under another one after a `/clear`.
        let mut listed: HashMap<String, String> = HashMap::new();
        let sessions = self.sessions()?;
        let quiet = |s: &&SessionInfo| {
            !wrote.contains(&s.session_id) && !s.other_ids.iter().any(|id| wrote.contains(id))
        };
        // A move stops its session and takes the worktree along.
        let moves = |s: &SessionInfo| {
            let mut ids = s.other_ids.iter().chain([&s.session_id]);
            ids.any(|id| crate::fleet::claude::lock::moving_to(id).is_some())
        };
        let over = sessions.iter().filter(|s| live::over(s) && !moves(s));
        let over = over.filter(quiet);
        let over: std::collections::BTreeSet<String> = over.map(|s| s.session_id.clone()).collect();
        for s in &sessions {
            for id in &s.other_ids {
                listed.insert(id.clone(), s.session_id.clone());
            }
        }
        // A session's own id is its own, whoever else went by it.
        for s in sessions {
            listed.insert(s.session_id.clone(), s.session_id);
        }
        // Those open in a terminal too, which `sessions` leaves out.
        let mut unsure = std::collections::BTreeSet::new();
        let mut terminals = std::collections::BTreeSet::new();
        for cli in &self.clis {
            let everyone = cli.listed();
            if everyone.is_empty() || everyone.iter().any(|l| l.id.is_empty()) {
                unsure.insert(cli.resolved_config_dir());
            }
            let in_terminals = everyone.iter().filter(|l| l.terminal);
            terminals.extend(in_terminals.map(|l| l.id.clone()));
            for id in everyone.into_iter().map(|l| l.id) {
                listed.entry(id.clone()).or_insert(id);
            }
        }
        let listing = claims::Listing {
            ids: listed,
            unsure,
            terminals,
            booted: self.booted,
        };
        let mut claims = claims::find(&served, &listing, &unserved, SystemTime::now())?;
        claims.moving = moving;
        claims.over = over.difference(&claims.asked).cloned().collect();
        Some(claims)
    }

    fn listed(&self) -> Option<Vec<conversations::Listed>> {
        let served: Vec<PathBuf> = self.clis.iter().map(|c| c.resolved_config_dir()).collect();
        let mut profiles = claims::unserved(self.home.as_deref()?, &served)?;
        profiles.extend(served);
        let mut out = Vec::new();
        for cli in &self.clis {
            let profile = cli.resolved_config_dir();
            let sessions = self.rt.block_on(cli.list()).ok()?;
            let everyone = cli.listed();
            let unsure = everyone.is_empty() || everyone.iter().any(|l| l.id.is_empty());
            if unsure || conversations::shared(&profile, &profiles) {
                tracing::info!(
                    profile = %profile.display(),
                    unsure,
                    "cleanup: old conversations stay, whose they are can't be told"
                );
                continue;
            }
            let mut ids: std::collections::BTreeSet<String> =
                everyone.into_iter().map(|l| l.id).collect();
            for s in sessions {
                ids.extend(s.other_ids);
                ids.insert(s.session_id);
            }
            out.push(conversations::Listed { profile, ids });
        }
        Some(out)
    }

    fn open(&self) -> Option<open_files::OpenFiles> {
        open_files::sample()
            .map_err(|e| tracing::debug!("cleanup: open files unknown: {e:#}"))
            .ok()
    }
}

impl Fresh {
    fn sample(&self, rescan: bool) -> live::Snapshot {
        live::Snapshot {
            processes: process_cwds().ok(),
            commands: process_commands().ok(),
            sessions: self.sessions(),
            transcripts: self.transcripts(rescan),
        }
    }
}

/// What [`run_once`] needs besides the repos and the policy.
#[derive(Clone, Default)]
pub struct Options {
    pub prs: Option<std::sync::Arc<dyn prs::PrLookup>>,
    pub sessions_root: Option<PathBuf>,
    pub temp: Option<temp::Setup>,
    /// Folders to look for checkouts in ([`projects::find`]); those the sessions work in are
    /// found without.
    pub roots: Vec<PathBuf>,
    /// The agent's state folder: with it, old conversations go ([`conversations`]).
    pub state_dir: Option<PathBuf>,
    /// Where the cleanup log is written (never on a dry run).
    pub log: Option<PathBuf>,
}

/// Run a pass now: lists sessions (of every profile in `clis`; any listing failing keeps every
/// worktree) and processes, then scans and removes off the async threads.
pub async fn run_once(
    repos: BTreeMap<String, String>,
    policy: CleanupConfig,
    clis: &[ClaudeCli],
    known_sizes: HashMap<PathBuf, u64>,
    dry_run: bool,
    opts: Options,
) -> PassReport {
    let mut sessions: anyhow::Result<Vec<SessionInfo>> = Ok(Vec::new());
    for cli in clis {
        match (cli.list().await, &mut sessions) {
            (Ok(more), Ok(all)) => all.extend(more),
            (Err(e), Ok(_)) => sessions = Err(e),
            (_, Err(_)) => {}
        }
    }
    let mut at: Vec<PathBuf> = Vec::new();
    if let Ok(s) = &sessions {
        at.extend(s.iter().map(|s| PathBuf::from(&s.cwd)));
    }
    let served: Vec<PathBuf> = clis.iter().map(|c| c.resolved_config_dir()).collect();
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
    let live = Fresh::new(clis, opts.state_dir.clone());
    tokio::task::spawn_blocking(move || {
        let no = prs::NoPrs;
        let home = crate::config::home_dir();
        let disk = || home.as_deref().and_then(disk_usage);
        let used = |home| projects::used(home, &served);
        at.extend(home.as_deref().map(used).unwrap_or_default());
        let extras = Extras {
            prs: opts.prs.as_deref().unwrap_or(&no),
            sessions_root: opts.sessions_root.clone(),
            temp: opts.temp.clone(),
            more_repos: projects::find(&opts.roots, &at),
            state_dir: opts.state_dir.clone(),
            disk: Some(&disk),
        };
        let report = run_pass_with(
            &repos,
            &policy,
            cwds.as_deref(),
            &known_sizes,
            dry_run,
            SystemTime::now(),
            home.as_deref(),
            &live,
            &extras,
        );
        if let (Some(path), false) = (&opts.log, dry_run) {
            write_log(path, &report, None);
        }
        report
    })
    .await
    .unwrap_or_else(|e| PassReport {
        errors: vec![format!("cleanup pass panicked: {e}")],
        ..Default::default()
    })
}

/// Run an event pass now ([`run_event_pass`]) off the async threads, and log it.
pub async fn run_events(
    repos: BTreeMap<String, String>,
    policy: CleanupConfig,
    clis: &[ClaudeCli],
    evs: Vec<events::Event>,
    opts: Options,
) -> PassReport {
    let live = Fresh::new(clis, opts.state_dir.clone());
    tokio::task::spawn_blocking(move || {
        let no = prs::NoPrs;
        // The session itself may be gone from the list: its event still says where it was.
        let at: Vec<PathBuf> = evs.iter().map(|e| e.cwd.clone()).collect();
        let report = run_event_pass(
            &repos,
            &projects::find(&[], &at),
            &policy,
            &evs,
            &live,
            opts.prs.as_deref().unwrap_or(&no),
            false,
        );
        if let Some(path) = &opts.log {
            let cause = evs.first().map(|e| e.cause.as_str());
            if !report.decisions.is_empty() {
                write_log(path, &report, cause);
            }
        }
        report
    })
    .await
    .unwrap_or_else(|e| PassReport {
        errors: vec![format!("cleanup event pass panicked: {e}")],
        ..Default::default()
    })
}

/// Append a pass to the cleanup log; a failure is only logged.
fn write_log(path: &Path, report: &PassReport, event: Option<&str>) {
    let now = crate::util::now_ms();
    let mut decisions = report.decisions.clone();
    for e in &report.errors {
        if !decisions
            .iter()
            .any(|d| d.action == log::Action::Failed && e.starts_with(&d.target))
        {
            decisions.push(log::Decision {
                at: now,
                cleaner: "cleanup".into(),
                target: String::new(),
                bytes: None,
                count: None,
                action: log::Action::Failed,
                why: vec![e.clone()],
            });
        }
    }
    let summary = log::PassSummary::of(now, false, event, &decisions);
    if let Err(e) = log::Log::append(path, &decisions, summary, now) {
        tracing::warn!("cleanup log {}: {e}", path.display());
    }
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
    Ok(processes_by_id()?.into_iter().map(|(_, c)| c).collect())
}

/// The running processes' ids and command lines.
fn processes_by_id() -> anyhow::Result<Vec<(u32, String)>> {
    let out = std::process::Command::new("ps")
        .args(["-axww", "-o", "pid=,args="])
        .output()?;
    if !out.status.success() {
        bail!("ps failed");
    }
    let cmds: Vec<(u32, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let (pid, cmd) = l.trim().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, cmd.trim().to_owned()))
        })
        .filter(|(_, c)| !c.is_empty())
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
    let removed: std::collections::HashSet<&str> =
        report.removed.iter().map(|c| c.path.as_str()).collect();
    let verb_of = |path: &str| {
        if !dry_run && removed.contains(path) {
            "removed"
        } else {
            "would remove"
        }
    };
    for v in &report.worktrees {
        let w = &v.worktree;
        let size = v
            .bytes
            .map(|b| human_bytes(b, false))
            .unwrap_or_else(|| "?".into());
        let branch = match w.lost {
            Some(_) => "(no worktree)",
            None => w.branch.as_deref().unwrap_or("(detached)"),
        };
        if v.keep.is_empty() {
            let path = w.path.to_string_lossy();
            let backup = v
                .backup
                .as_deref()
                .map(|r| format!(" (commits kept in {r})"))
                .unwrap_or_default();
            let report_only = if v.report_only { " [report mode]" } else { "" };
            lines.push(format!(
                "{}  {}  [{} {branch}, {size}]: {}{backup}{report_only}",
                verb_of(&path),
                w.path.display(),
                w.repo,
                removal_reason(w, v.idle)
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
            "{}  {}  [{}]: {}",
            verb_of(&b.path),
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
        let went = c.as_one().map(|(one, _)| one.path).unwrap_or_default();
        for r in &c.removals {
            lines.push(format!(
                "{}  {}  [{}]: {}",
                verb_of(&went),
                r.path,
                human_bytes(r.bytes, false),
                r.reason
            ));
        }
    }
    for c in &report.old_caches {
        lines.push(format!(
            "{}  {}  [{}]: {}",
            verb_of(&c.path),
            c.path,
            human_bytes(c.bytes, false),
            c.reason
        ));
    }
    for d in report
        .decisions
        .iter()
        .filter(|d| d.cleaner == folders_id())
    {
        let size = d
            .bytes
            .map(|b| human_bytes(b, false))
            .unwrap_or_else(|| "?".into());
        let verb = match d.action {
            log::Action::Kept => "keep         ",
            log::Action::Trashed => "trashed      ",
            log::Action::Removed => "removed      ",
            log::Action::Failed => "failed       ",
            _ => "would remove ",
        };
        lines.push(format!(
            "{verb} {}  [no-project folder, {size}]: {}",
            d.target,
            d.why.join(", ")
        ));
    }
    lines.extend(temp::describe(&report.decisions, dry_run));
    lines.extend(conversations::describe(&report.decisions));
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
        fn snapshot(&self) -> live::Snapshot {
            // Only the caches look at the command lines here.
            live::Snapshot {
                processes: Some(vec![]),
                commands: Some(vec![]),
                sessions: Some(vec![]),
                transcripts: Some(vec![]),
            }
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
        fn snapshot(&self) -> live::Snapshot {
            live::Snapshot {
                processes: self.0.clone(),
                commands: self.1.clone(),
                sessions: Some(vec![]),
                transcripts: Some(vec![]),
            }
        }
    }

    fn sh_git(dir: &Path, args: &[&str]) {
        git_says(dir, args);
    }

    fn git_says(dir: &Path, args: &[&str]) -> String {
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
                // It goes on behind a commit, and its lock file comes and goes while a test compares
                // what is there.
                "-c",
                "maintenance.auto=false",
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

    fn commit(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), file).unwrap();
        sh_git(dir, &["add", file]);
        sh_git(dir, &["commit", "-qm", file]);
    }

    /// Backdate everything the idle clock reads.
    fn age(wt: &Path, by: Duration) {
        let t = filetime::FileTime::from_system_time(SystemTime::now() - by);
        let gitdir = match std::fs::read_to_string(wt.join(".git")) {
            Ok(to) => wt.join(to.trim().strip_prefix("gitdir:").unwrap().trim()),
            // A repository of its own.
            Err(_) => wt.join(".git"),
        };
        for p in [wt.to_path_buf(), wt.join(".git"), gitdir.join("HEAD")] {
            filetime::set_file_times(&p, t, t).unwrap();
        }
        let log = gitdir.join("logs/HEAD");
        if log.exists() {
            filetime::set_file_times(&log, t, t).unwrap();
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
        // Commits only on its local branch: kept for 30 days (then a backup ref keeps them).
        assert_eq!(
            by_name(&f, &pass, "unpushed").keep,
            ["idle 3d (< 30d, local commits only)"]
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
    fn a_trimmed_cache_is_one_line_in_the_log_with_all_that_went() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cache");
        std::fs::create_dir(&dir).unwrap();
        for i in 0..7 {
            file(&dir.join(format!("e{i}")), MIB, 1000 - i);
        }
        let policy = CleanupConfig {
            caches: vec![cache(&dir, 1.5)],
            builtin_caches: false,
            ..CleanupConfig::default()
        };
        let state = tmp.path().join("log.json");
        let pass = |dry_run| {
            run_pass(
                &BTreeMap::new(),
                &policy,
                Some(&[]),
                &HashMap::new(),
                dry_run,
                SystemTime::now(),
                None,
                &nobody(),
            )
        };
        let said = |r: &PassReport, dry_run, verb: &str| {
            let lines = describe(r, dry_run);
            let of = lines.iter().filter(|l| l.contains("/cache/e"));
            assert_eq!(of.clone().count(), 6, "{lines:?}");
            assert!(of.clone().all(|l| l.starts_with(verb)), "{lines:?}");
        };
        // A dry run names each.
        let dry = pass(true);
        assert_eq!(dry.decisions.len(), 6);
        assert!((dry.decisions.iter())
            .all(|d| d.action == log::Action::WouldRemove && d.count.is_none()));
        assert!(dry.removed.is_empty() && dir.join("e0").exists());
        said(&dry, true, "would remove");
        let done = pass(false);
        assert_eq!(done.decisions.len(), 1, "{:?}", done.decisions);
        let d = &done.decisions[0];
        assert_eq!(d.target, dir.to_string_lossy());
        assert_eq!((d.action, d.count), (log::Action::Removed, Some(6)));
        assert!(d.bytes.unwrap() >= 6 * MIB as u64);
        assert_eq!(done.removed.len(), 1);
        said(&done, false, "removed");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        write_log(&state, &done, None);
        let log = log::Log::load(&state);
        assert_eq!(log.decisions.len(), 1);
        assert_eq!(log.passes[0].cleaners["caches"].removed, 6);
        assert!(log::describe(&log)[0].contains("(6 entries)"));
        // Under its cap by now: nothing to say.
        assert!(pass(false).decisions.is_empty());
        // One, the older, by its own name.
        file(&dir.join("late"), MIB, 5);
        let one = pass(false);
        assert_eq!(one.decisions.len(), 1);
        assert!(one.decisions[0].target.ends_with("/cache/e6"));
        assert_eq!(one.decisions[0].count, None);
        assert!(describe(&one, false)
            .iter()
            .any(|l| l.starts_with("removed") && l.contains("/e6")));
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

    // Part 1: removal tiers, merge detection, modes, events.

    /// Merged pull requests a test says there are, by branch.
    struct FakePrs(HashMap<String, Vec<prs::MergedPr>>);

    impl prs::PrLookup for FakePrs {
        fn merged(&self, _: &Path, branch: &str, _: &str) -> Option<Vec<prs::MergedPr>> {
            Some(self.0.get(branch).cloned().unwrap_or_default())
        }
    }

    fn head(dir: &Path) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// A repo with a remote and one worktree per name, each with a commit of its own.
    fn tier_fixture(names: &[&'static str]) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let remote = root.join("remote.git");
        sh_git(&root, &["init", "-q", "--bare", "remote.git"]);
        sh_git(&root, &["clone", "-q", remote.to_str().unwrap(), "app"]);
        let repo = root.join("app");
        commit(&repo, "base");
        sh_git(&repo, &["push", "-q", "-u", "origin", "main"]);
        let mut wt = BTreeMap::new();
        for name in names {
            let p = root.join(format!("wt-{name}"));
            sh_git(
                &repo,
                &["worktree", "add", "-q", "-b", name, p.to_str().unwrap()],
            );
            commit(&p, name);
            wt.insert(*name, p);
        }
        Fixture {
            _tmp: tmp,
            repo,
            wt,
        }
    }

    fn pass_with_prs(f: &Fixture, policy: &CleanupConfig, prs: &dyn prs::PrLookup) -> PassReport {
        run_pass_with(
            &f.repos(),
            policy,
            Some(&[]),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &nobody(),
            &Extras {
                prs,
                sessions_root: None,
                temp: None,
                ..Extras::default()
            },
        )
    }

    #[test]
    fn a_squash_merged_branch_goes_only_when_the_pr_head_is_its_head() {
        let f = tier_fixture(&["squashed", "reused"]);
        for p in f.wt.values() {
            sh_git(p, &["push", "-q", "-u", "origin", "HEAD"]);
            age(p, 2 * DAY);
        }
        // `squashed` merged at exactly its HEAD; `reused` merged once, at another commit.
        let prs = FakePrs(HashMap::from([
            (
                "squashed".to_owned(),
                vec![prs::MergedPr {
                    number: 12,
                    head_oid: head(&f.wt["squashed"]),
                }],
            ),
            (
                "reused".to_owned(),
                vec![prs::MergedPr {
                    number: 7,
                    head_oid: "0000000000000000000000000000000000000000".into(),
                }],
            ),
        ]));
        let pass = pass_with_prs(&f, &CleanupConfig::default(), &prs);
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(!f.wt["squashed"].exists());
        assert!(pass.removed[0].reason.starts_with("merged (PR #12), clean"));
        assert!(f.wt["reused"].is_dir());
        assert_eq!(
            by_name(&f, &pass, "reused").keep,
            ["idle 2d (< 30d, on a remote, not merged)"]
        );
        // Without gh's answer nothing is merged.
        let f = tier_fixture(&["squashed"]);
        sh_git(&f.wt["squashed"], &["push", "-q", "-u", "origin", "HEAD"]);
        age(&f.wt["squashed"], 2 * DAY);
        let pass = pass_with_prs(&f, &CleanupConfig::default(), &prs::NoPrs);
        assert!(f.wt["squashed"].is_dir() && pass.removed.is_empty());
    }

    #[test]
    fn local_only_work_goes_after_its_limit_with_a_backup_ref_first() {
        let f = tier_fixture(&["local"]);
        let wt = f.wt["local"].clone();
        let sha = head(&wt);
        age(&wt, 31 * DAY);
        let pass = pass_with_prs(&f, &CleanupConfig::default(), &prs::NoPrs);
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(!wt.exists());
        let kept = Command::new("git")
            .arg("-C")
            .arg(&f.repo)
            .args(["rev-parse", "refs/pooltime/kept/local"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&kept.stdout).trim(), sha);
        assert!(pass
            .decisions
            .iter()
            .any(|d| d.action == log::Action::BackedUp));
        assert!(pass.removed[0]
            .reason
            .contains("commits kept in refs/pooltime/kept/local"));
        // Its unmerged branch stays too (`git branch -d` refuses it).
        let branches = Command::new("git")
            .arg("-C")
            .arg(&f.repo)
            .args(["branch", "--list", "local"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&branches.stdout).contains("local"));
    }

    #[test]
    fn a_backup_ref_that_cannot_be_written_keeps_the_worktree() {
        let f = tier_fixture(&["local"]);
        let wt = f.wt["local"].clone();
        let sha = head(&wt);
        // Both names it could use already hold other commits.
        let base = head(&f.repo);
        sh_git(&f.repo, &["update-ref", "refs/pooltime/kept/local", &base]);
        sh_git(
            &f.repo,
            &[
                "update-ref",
                &format!("refs/pooltime/kept/local-{}", &sha[..12]),
                &base,
            ],
        );
        age(&wt, 31 * DAY);
        let pass = pass_with_prs(&f, &CleanupConfig::default(), &prs::NoPrs);
        assert!(wt.is_dir());
        let v = by_name(&f, &pass, "local");
        assert!(
            v.keep[0].starts_with("removal failed: write a backup ref"),
            "{:?}",
            v.keep
        );
    }

    #[test]
    fn a_repo_or_local_file_in_an_ignored_folder_keeps_a_merged_worktree() {
        let f = tier_fixture(&["nested", "envs", "plain"]);
        std::fs::write(f.repo.join(".git/info/exclude"), "scratch/\nbuild/\n").unwrap();
        // A repo of its own, with a commit only it has, in an ignored folder.
        let inner = f.wt["nested"].join("scratch/inner");
        std::fs::create_dir_all(&inner).unwrap();
        sh_git(&inner, &["init", "-q"]);
        commit(&inner, "only-here");
        // A secret deep in an ignored build folder.
        let deep = f.wt["envs"].join("build/a/b/c/d/e");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join(".env.local"), "KEY=placeholder").unwrap();
        // Only build output: fine to go.
        std::fs::create_dir_all(f.wt["plain"].join("build/out")).unwrap();
        std::fs::write(f.wt["plain"].join("build/out/app.bin"), "bin").unwrap();
        // A symlink out of an ignored folder is not followed.
        std::os::unix::fs::symlink(&inner, f.wt["plain"].join("build/link")).unwrap();
        let mut merged = HashMap::new();
        for (name, p) in &f.wt {
            merged.insert(
                (*name).to_owned(),
                vec![prs::MergedPr {
                    number: 1,
                    head_oid: head(p),
                }],
            );
            age(p, 2 * DAY);
        }
        let pass = pass_with_prs(&f, &CleanupConfig::default(), &FakePrs(merged));
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        for name in ["nested", "envs"] {
            assert_eq!(
                by_name(&f, &pass, name).keep,
                ["a git-ignored folder holds a repo or local files"],
                "{name}"
            );
            assert!(f.wt[name].is_dir(), "{name} was removed");
        }
        assert!(inner.join(".git").is_dir());
        assert!(
            !f.wt["plain"].exists(),
            "{:?}",
            by_name(&f, &pass, "plain").keep
        );
    }

    #[test]
    fn a_branch_only_on_a_stale_remote_ref_is_backed_up_before_removal() {
        let f = tier_fixture(&["stale"]);
        let wt = f.wt["stale"].clone();
        let sha = head(&wt);
        sh_git(&wt, &["push", "-q", "-u", "origin", "HEAD"]);
        // The remote branch is deleted elsewhere; nobody prunes here.
        let remote = f.repo.parent().unwrap().join("remote.git");
        sh_git(&remote, &["branch", "-q", "-D", "stale"]);
        age(&wt, 31 * DAY);
        let pass = pass_with_prs(&f, &CleanupConfig::default(), &prs::NoPrs);
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(!wt.exists());
        let kept = Command::new("git")
            .arg("-C")
            .arg(&f.repo)
            .args(["rev-parse", "refs/pooltime/kept/stale"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&kept.stdout).trim(), sha);
        // The prune that would have dropped the commits now leaves them reachable.
        sh_git(&f.repo, &["fetch", "-q", "--prune"]);
        sh_git(&f.repo, &["cat-file", "-e", &sha]);
    }

    /// A project outside the list, with a worktree per name in its `.claude/worktrees/`: each
    /// has a commit of its own that is merged into the remote default branch.
    fn unlisted(names: &[&'static str]) -> Fixture {
        let mut f = tier_fixture(&[]);
        std::fs::write(f.repo.join(".git/info/exclude"), ".claude/\nbuild/\n").unwrap();
        for name in names {
            let p = f.repo.join(".claude/worktrees").join(name);
            sh_git(
                &f.repo,
                &["worktree", "add", "-q", "-b", name, p.to_str().unwrap()],
            );
            commit(&p, name);
            sh_git(&f.repo, &["merge", "-q", "--no-edit", name]);
            f.wt.insert(name, p);
        }
        sh_git(&f.repo, &["push", "-q", "origin", "main"]);
        f
    }

    /// A pass over `f`'s project, which is not in the list, with its worktrees unused for long.
    fn unlisted_pass(f: &Fixture, policy: &CleanupConfig, live: &dyn Live) -> PassReport {
        for p in f.wt.values() {
            age(p, 400 * DAY);
        }
        pass_as_is(f, policy, live)
    }

    fn pass_as_is(f: &Fixture, policy: &CleanupConfig, live: &dyn Live) -> PassReport {
        run_pass_with(
            &BTreeMap::new(),
            policy,
            live.cwds().as_deref(),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            live,
            &Extras {
                more_repos: vec![("app".into(), f.repo.clone())],
                ..Extras::default()
            },
        )
    }

    #[test]
    fn finished_worktrees_of_a_project_outside_the_list_go_too() {
        let mut f = unlisted(&["done", "built"]);
        std::fs::create_dir(f.wt["built"].join("build")).unwrap();
        std::fs::write(f.wt["built"].join("build/app.bin"), "bin").unwrap();
        // Merged too, but someone made it by hand beside the project.
        let by_hand = f.repo.parent().unwrap().join("app-2");
        sh_git(
            &f.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "by-hand",
                by_hand.to_str().unwrap(),
            ],
        );
        std::fs::create_dir(by_hand.join("build")).unwrap();
        std::fs::write(by_hand.join("build/app.bin"), "bin").unwrap();
        f.wt.insert("by-hand", by_hand.clone());
        // Turned off: nothing goes.
        let off = CleanupConfig {
            every_repo: false,
            ..CleanupConfig::default()
        };
        let pass = unlisted_pass(&f, &off, &nobody());
        assert!(pass.removed.is_empty() && pass.worktrees.is_empty());
        assert!(f.wt.values().all(|p| p.is_dir()));

        let pass = unlisted_pass(&f, &CleanupConfig::default(), &nobody());
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(!f.wt["done"].exists() && !f.wt["built"].exists());
        assert_eq!(
            by_name(&f, &pass, "by-hand").keep,
            ["outside .claude/worktrees, in a project not in the repos list"]
        );
        assert!(by_hand.join("build/app.bin").is_file());
        assert!(f.repo.join("base").is_file(), "the main checkout stays");
        // In the list, it goes like any other.
        let pass = pass_with_prs(&f, &CleanupConfig::default(), &prs::NoPrs);
        assert!(!by_hand.exists(), "{:?}", pass.worktrees);
    }

    /// The part that can't be undone: merged into the default branch and untouched for a year,
    /// yet each still holds something nobody else has.
    #[test]
    fn a_worktree_with_work_of_its_own_always_stays() {
        type Do = fn(&Path);
        let cases: [(&'static str, Do, &str); 15] = [
            (
                "edited",
                |p| std::fs::write(p.join("base"), "x").unwrap(),
                "uncommitted changes",
            ),
            (
                "staged",
                |p| {
                    std::fs::write(p.join("base"), "x").unwrap();
                    sh_git(p, &["add", "base"]);
                },
                "uncommitted changes",
            ),
            (
                "untracked",
                |p| std::fs::write(p.join("n.txt"), "x").unwrap(),
                "uncommitted changes",
            ),
            // git puts these names in quotes.
            (
                "untracked-space",
                |p| std::fs::write(p.join("my notes.txt"), "x").unwrap(),
                "uncommitted changes",
            ),
            (
                "untracked-folder-space",
                |p| {
                    std::fs::create_dir(p.join("my work")).unwrap();
                    std::fs::write(p.join("my work/n.txt"), "x").unwrap();
                },
                "uncommitted changes",
            ),
            (
                "untracked-letters",
                |p| std::fs::write(p.join("n\tö.txt"), "x").unwrap(),
                "uncommitted changes",
            ),
            (
                "untracked-hidden",
                |p| {
                    sh_git(p, &["config", "status.showUntrackedFiles", "no"]);
                    std::fs::write(p.join("n.txt"), "x").unwrap();
                },
                "uncommitted changes",
            ),
            (
                "deleted",
                |p| std::fs::remove_file(p.join("base")).unwrap(),
                "uncommitted changes",
            ),
            (
                "detached",
                |p| {
                    sh_git(p, &["checkout", "-q", "--detach"]);
                    commit(p, "more");
                },
                "detached, with commits on no branch or remote",
            ),
            (
                "paused-rebase",
                |p| {
                    commit(p, "more");
                    // Stops right away, on the default branch's own commit, with a clean tree.
                    sh_git(
                        p,
                        &[
                            "-c",
                            "sequence.editor=printf 'break\\n' >",
                            "rebase",
                            "-q",
                            "-i",
                            "origin/main",
                        ],
                    );
                },
                "in the middle of a rebase, merge or bisect",
            ),
            (
                "bisecting",
                |p| sh_git(p, &["bisect", "start"]),
                "in the middle of a rebase, merge or bisect",
            ),
            (
                "skip-worktree",
                |p| {
                    sh_git(p, &["update-index", "--skip-worktree", "base"]);
                    std::fs::write(p.join("base"), "x").unwrap();
                },
                "git overlooks changes to some of its files",
            ),
            (
                "assume-unchanged",
                |p| {
                    sh_git(p, &["update-index", "--assume-unchanged", "base"]);
                    std::fs::write(p.join("base"), "x").unwrap();
                },
                "git overlooks changes to some of its files",
            ),
            (
                "secrets",
                |p| {
                    std::fs::create_dir(p.join("build")).unwrap();
                    std::fs::write(p.join("build/.env"), "x").unwrap();
                },
                "a git-ignored folder holds a repo or local files",
            ),
            (
                "broken",
                |p| std::fs::write(p.join(".git"), "gitdir: /gone").unwrap(),
                "",
            ),
        ];
        // `broken` comes first by itself: the idle clock can't be set back once `.git` is gone.
        let names: Vec<&'static str> = cases.iter().map(|c| c.0).collect();
        let f = unlisted(&names);
        for (name, change, _) in cases.iter().filter(|c| c.0 != "broken") {
            eprintln!("{name}");
            change(&f.wt[name]);
        }
        let mut f = f;
        let broken = f.wt.remove("broken").unwrap();
        age(&broken, 400 * DAY);
        std::fs::write(broken.join(".git"), "gitdir: /gone").unwrap();
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(pass.removed.is_empty(), "{:?}", pass.removed);
        assert!(broken.join("broken").is_file());
        for (name, _, why) in cases.iter().filter(|c| c.0 != "broken") {
            let keep = &by_name(&f, &pass, name).keep;
            assert!(keep.iter().any(|k| k == why), "{name}: {keep:?}");
            assert!(f.wt[name].is_dir(), "{name} was removed");
        }
        // The same worktrees of a listed project, and on a session's end, without idle waits.
        let pass = pass_with_prs(&f, &CleanupConfig::default(), &prs::NoPrs);
        assert!(pass.removed.is_empty(), "{:?}", pass.removed);
        let evs: Vec<events::Event> =
            f.wt.values()
                .map(|p| events::Event {
                    session_id: "s1".into(),
                    cwd: p.clone(),
                    cause: events::Cause::Removed,
                    pr: Some(1),
                })
                .collect();
        let pass = run_event_pass(
            &BTreeMap::new(),
            &[("app".into(), f.repo.clone())],
            &CleanupConfig::default(),
            &evs,
            &Has(&[]),
            &prs::NoPrs,
            false,
        );
        assert_eq!(pass.decisions.len(), evs.len());
        assert!(pass.removed.is_empty(), "{:?}", pass.removed);
        for (name, _, why) in cases.iter().filter(|c| c.0 != "broken") {
            let at = f.wt[name].to_string_lossy();
            let d = pass.decisions.iter().find(|d| d.target == at).unwrap();
            assert!(d.why.iter().any(|k| k == why), "{name}: {:?}", d.why);
        }
        assert!(f.wt.values().all(|p| p.is_dir()));
    }

    /// A space in an ignored file's name keeps no worktree. Commits that are on no remote stay in the
    /// repository all the same: under a ref of their own, and on their branch.
    #[test]
    fn commits_on_no_remote_outlive_a_worktree_with_a_space_in_an_ignored_name() {
        let f = unlisted(&["w"]);
        std::fs::write(f.repo.join(".git/info/exclude"), "*.png\n").unwrap();
        let wt = &f.wt["w"];
        commit(wt, "only-here");
        std::fs::write(wt.join("home screen.png"), "x").unwrap();
        let sha = head(wt);
        age(wt, 31 * DAY);
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(!wt.exists(), "{:?}", by_name(&f, &pass, "w").keep);
        for r in ["refs/pooltime/kept/w", "refs/heads/w"] {
            assert_eq!(git_says(&f.repo, &["rev-parse", r]).trim(), sha, "{r}");
        }
    }

    impl Fixture {
        /// `name`'s commits are in the remote default branch.
        fn lands_over(&self, name: &str) {
            // Without a look at what is in them: their submodules' commits don't match.
            sh_git(
                &self.repo,
                &["merge", "-q", "--no-edit", "-s", "ours", name],
            );
            sh_git(&self.repo, &["push", "-q", "origin", "main"]);
        }
    }

    /// `git status` of the worktree says nothing of a repository in a folder that has tracked files.
    #[test]
    fn a_repository_anywhere_in_a_worktree_keeps_it() {
        fn repo_in(dir: PathBuf) {
            std::fs::create_dir_all(&dir).unwrap();
            sh_git(&dir, &["init", "-q"]);
            sh_git(&dir, &["add", "."]);
            commit(&dir, "only-here");
            sh_git(&dir, &["mv", "only-here", "clean"]);
            sh_git(&dir, &["commit", "-qm", "moved"]);
        }
        type Do = fn(&Path);
        let cases: [(&'static str, Do); 12] = [
            ("in-tracked", |p| repo_in(p.join("a/b"))),
            // Git takes the folder for the worktree all the same, and answers for that repository.
            ("at-the-top", |p| {
                std::fs::remove_file(p.join(".git")).unwrap();
                repo_in(p.to_path_buf());
            }),
            ("a-clones-git-folder", |p| {
                let (app, to) = (p.ancestors().nth(3).unwrap(), p.join("../../../../clone"));
                let remote = app.parent().unwrap().join("remote.git");
                let to = to.to_str().unwrap();
                sh_git(app, &["clone", "-q", remote.to_str().unwrap(), to]);
                sh_git(Path::new(to), &["checkout", "-q", "-b", "side"]);
                commit(Path::new(to), "only-here");
                sh_git(Path::new(to), &["checkout", "-q", "main"]);
                std::fs::remove_file(p.join(".git")).unwrap();
                std::fs::rename(Path::new(to).join(".git"), p.join(".git")).unwrap();
                sh_git(p, &["reset", "-q", "--hard"]);
                sh_git(p, &["clean", "-fdq"]);
            }),
            ("a-worktree-of-another", |p| {
                let other = p.ancestors().nth(4).unwrap().join("other");
                std::fs::create_dir(&other).unwrap();
                repo_in(other.clone());
                std::fs::remove_dir_all(p).unwrap();
                let to = p.to_str().unwrap();
                sh_git(&other, &["worktree", "add", "-q", "--detach", to]);
                commit(p, "detached");
            }),
            ("above-tracked", |p| repo_in(p.join("a"))),
            ("git-folder-elsewhere", |p| {
                let to = p.ancestors().nth(4).unwrap().join("elsewhere.git");
                let to = to.to_str().unwrap();
                sh_git(&p.join("a/b"), &["init", "-q", "--separate-git-dir", to]);
            }),
            ("git-by-link", |p| {
                let to = p.ancestors().nth(4).unwrap().join("linked.git");
                sh_git(p, &["init", "-q", "--bare", to.to_str().unwrap()]);
                std::os::unix::fs::symlink(&to, p.join("a/b/.git")).unwrap();
            }),
            ("in-untracked", |p| repo_in(p.join("new/inner"))),
            ("in-ignored", |p| repo_in(p.join("build/x/inner"))),
            ("bare-in-ignored", |p| {
                std::fs::create_dir(p.join("build")).unwrap();
                sh_git(&p.join("build"), &["init", "-q", "--bare", "r.git"]);
            }),
            // Git makes no sense of it, and says nothing.
            ("broken", |p| {
                repo_in(p.join("new/inner"));
                std::fs::remove_file(p.join("new/inner/.git/HEAD")).unwrap();
                std::fs::remove_file(p.join("new/inner/clean")).unwrap();
            }),
            ("in-a-submodules-folder", |p| repo_in(p.join("lib/inner"))),
        ];
        let names: Vec<&'static str> = cases.iter().map(|c| c.0).collect();
        let f = unlisted(&names);
        for (name, put) in &cases {
            let p = &f.wt[name];
            std::fs::create_dir_all(p.join("a/b")).unwrap();
            commit(p, &format!("a/b/{name}"));
            // A submodule that isn't checked out: an empty folder.
            let link = format!("160000,{},lib", head(p));
            sh_git(p, &["update-index", "--add", "--cacheinfo", &link]);
            sh_git(p, &["commit", "-qm", "a submodule"]);
            std::fs::create_dir(p.join("lib")).unwrap();
            f.lands_over(name);
            put(p);
        }
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        let gone: Vec<_> = names.iter().filter(|n| !f.wt[*n].is_dir()).collect();
        assert!(gone.is_empty(), "removed: {gone:?}");
        for name in names {
            assert!(!by_name(&f, &pass, name).keep.is_empty(), "{name}");
        }
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
    }

    /// A commit that nothing but a ref of the worktree's own holds: git deletes that with it.
    #[test]
    fn a_ref_of_the_worktrees_own_keeps_it() {
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        let tree = git_says(wt, &["rev-parse", "HEAD^{tree}"]);
        let sha = git_says(wt, &["commit-tree", "-m", "only here", tree.trim()]);
        sh_git(wt, &["update-ref", "refs/worktree/keep", sha.trim()]);
        unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(wt.is_dir());
    }

    /// The machine at rest, but that `what` happens at the `at`th look at what is open.
    struct Late<'a> {
        at: usize,
        looks: std::cell::Cell<usize>,
        what: &'a dyn Fn() -> open_files::OpenFiles,
    }

    impl<'a> Late<'a> {
        fn new(at: usize, what: &'a dyn Fn() -> open_files::OpenFiles) -> Self {
            let looks = Default::default();
            Late { at, looks, what }
        }
    }

    impl Live for Late<'_> {
        fn cwds(&self) -> Option<Vec<PathBuf>> {
            Has(&[]).cwds()
        }
        fn commands(&self) -> Option<Vec<String>> {
            Has(&[]).commands()
        }
        fn snapshot(&self) -> live::Snapshot {
            Has(&[]).snapshot()
        }
        fn claims(&self) -> Option<claims::Claims> {
            Has(&[]).claims()
        }
        fn open(&self) -> Option<open_files::OpenFiles> {
            self.looks.set(self.looks.get() + 1);
            Some(match self.looks.get() == self.at {
                true => (self.what)(),
                false => Default::default(),
            })
        }
    }

    /// git knows the worktree at `wt`, and its folder has no neighbour.
    fn in_its_place(f: &Fixture, wt: &Path) {
        let all = git_says(&f.repo, &["worktree", "list", "--porcelain"]);
        let line = format!("worktree {}", wt.display());
        assert!(all.lines().any(|l| l == line), "{all}");
        let there = std::fs::read_dir(wt.parent().unwrap()).unwrap();
        let there: Vec<PathBuf> = there.map(|e| e.unwrap().path()).collect();
        assert_eq!(there, [wt]);
    }

    /// Git was asked about the worktree, and then something happens in it, before it is removed.
    #[test]
    fn what_happens_right_before_the_removal_keeps_a_worktree() {
        type Do = fn(&Path);
        let cases: [(&str, Do); 11] = [
            ("a commit on a branch", |p| commit(p, "late")),
            ("another repository in its place", |p| {
                std::fs::remove_file(p.join(".git")).unwrap();
                sh_git(p, &["init", "-q"]);
                sh_git(p, &["add", "."]);
                sh_git(p, &["commit", "-qm", "only here"]);
            }),
            ("a commit on a detached HEAD", |p| {
                sh_git(p, &["checkout", "-q", "--detach"]);
                commit(p, "late");
            }),
            ("a change", |p| std::fs::write(p.join("base"), "x").unwrap()),
            ("a file", |p| std::fs::write(p.join("n.md"), "x").unwrap()),
            ("a local file in an ignored folder", |p| {
                std::fs::create_dir(p.join("build")).unwrap();
                std::fs::write(p.join("build/.env"), "KEY=x").unwrap();
            }),
            ("a repository in an ignored folder", |p| {
                let inner = p.join("build/inner");
                std::fs::create_dir_all(&inner).unwrap();
                sh_git(&inner, &["init", "-q"]);
                commit(&inner, "only-here");
            }),
            ("a change git overlooks", |p| {
                sh_git(p, &["update-index", "--skip-worktree", "base"]);
                std::fs::write(p.join("base"), "x").unwrap();
            }),
            ("a bisect", |p| sh_git(p, &["bisect", "start"])),
            ("a ref of its own", |p| {
                sh_git(p, &["update-ref", "refs/worktree/keep", "HEAD"])
            }),
            ("a lock", |p| sh_git(p, &["worktree", "lock", "."])),
        ];
        for (name, happens) in cases {
            for event in [false, true] {
                let f = unlisted(&["w"]);
                let wt = &f.wt["w"];
                let what = || {
                    happens(wt);
                    Default::default()
                };
                let removed = match event {
                    // The first look is the pass's own, the second the last one.
                    false => {
                        let late = Late::new(2, &what);
                        unlisted_pass(&f, &CleanupConfig::default(), &late).removed
                    }
                    true => removed_on_an_event(&f, wt, &Late::new(1, &what)),
                };
                assert!(removed.is_empty(), "{name}, event: {event}: {removed:?}");
                assert!(wt.is_dir(), "{name}, event: {event}");
                in_its_place(&f, wt);
            }
        }
    }

    /// The session in `wt` ends, its work merged.
    fn removed_on_an_event(f: &Fixture, wt: &Path, live: &dyn Live) -> Vec<Cleanup> {
        let ev = events::Event {
            session_id: "s1".into(),
            cwd: wt.to_path_buf(),
            cause: events::Cause::Removed,
            pr: Some(1),
        };
        let more = [("app".into(), f.repo.clone())];
        let (none, policy) = (BTreeMap::new(), CleanupConfig::default());
        run_event_pass(&none, &more, &policy, &[ev], live, &prs::NoPrs, false).removed
    }

    /// Made on a detached HEAD in the last moment, and the branch checked out again.
    #[test]
    fn a_commit_made_right_before_the_removal_is_kept_though_the_worktree_goes() {
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        let sha = std::cell::RefCell::new(String::new());
        let what = || {
            sh_git(wt, &["checkout", "-q", "--detach"]);
            commit(wt, "late");
            *sha.borrow_mut() = head(wt);
            sh_git(wt, &["checkout", "-q", "w"]);
            Default::default()
        };
        unlisted_pass(&f, &CleanupConfig::default(), &Late::new(2, &what));
        assert!(!sha.borrow().is_empty());
        let held = git_says(&f.repo, &["for-each-ref", "--contains", &sha.borrow()]);
        assert!(
            wt.is_dir() || held.contains("refs/pooltime/kept/w-stray"),
            "{held}"
        );
    }

    /// Git forgets a worktree of which it can't delete a folder: what is left is where it was.
    #[test]
    fn what_a_failed_removal_leaves_is_in_its_place() {
        use std::os::unix::fs::PermissionsExt;
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        let fixed = wt.join("build/fixed");
        std::fs::create_dir_all(&fixed).unwrap();
        std::fs::write(fixed.join("a.o"), "x").unwrap();
        let mode = |m| std::fs::set_permissions(&fixed, std::fs::Permissions::from_mode(m));
        mode(0o555).unwrap();
        // Nothing stops root.
        let root = std::fs::write(fixed.join("b.o"), "x").is_ok();
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        if root {
            return;
        }
        assert!(pass.removed.is_empty(), "{:?}", pass.removed);
        assert_eq!(pass.errors.len(), 1, "{:?}", pass.errors);
        let there = std::fs::read_dir(wt.parent().unwrap()).unwrap();
        let there: Vec<PathBuf> = there.map(|e| e.unwrap().path()).collect();
        assert_eq!(there, [wt.as_path()]);
        mode(0o755).unwrap();
        assert!(fixed.join("a.o").is_file());
    }

    /// The remote's default branch was set back in the last moment: no remote has the commits any more.
    #[test]
    fn commits_that_a_remote_loses_right_before_the_removal_are_kept() {
        let f = unlisted(&["w"]);
        let sha = head(&f.wt["w"]);
        let what = || {
            let back = [
                "update-ref",
                "refs/remotes/origin/main",
                &format!("{sha}~1"),
            ];
            sh_git(&f.repo, &back);
            Default::default()
        };
        unlisted_pass(&f, &CleanupConfig::default(), &Late::new(2, &what));
        assert!(!f.wt["w"].exists());
        let kept = git_says(
            &f.repo,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/pooltime/kept/w",
            ],
        );
        assert_eq!(kept.trim(), sha);
    }

    /// Another worktree stands at a commit, which goes with that one: no reason not to keep it.
    #[test]
    fn a_commit_that_only_another_worktrees_head_has_is_kept() {
        let f = unlisted(&["a", "b"]);
        sh_git(&f.wt["a"], &["checkout", "-q", "--detach"]);
        commit(&f.wt["a"], "x");
        let sha = head(&f.wt["a"]);
        sh_git(&f.wt["b"], &["checkout", "-q", "--detach", &sha]);
        sh_git(&f.wt["a"], &["checkout", "-q", "a"]);
        unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(!f.wt["a"].exists() && f.wt["b"].is_dir());
        let held = git_says(&f.repo, &["for-each-ref", "--contains", &sha]);
        assert!(held.contains("refs/pooltime/kept/a-stray"), "{held}");
    }

    /// Somebody came into the worktree before it was put aside, and goes on writing there.
    #[test]
    fn a_worktree_somebody_is_in_when_it_is_put_aside_comes_back() {
        for (event, at) in [(false, 3), (true, 2)] {
            for taken in [false, true] {
                let f = unlisted(&["w"]);
                let wt = &f.wt["w"];
                let folder = wt.parent().unwrap();
                let aside = std::cell::RefCell::new(PathBuf::new());
                let what = || {
                    let there: Vec<_> = std::fs::read_dir(folder).unwrap().flatten().collect();
                    assert_eq!(there.len(), 1, "{there:?}");
                    assert!(!wt.exists(), "put aside");
                    *aside.borrow_mut() = there[0].path();
                    if taken {
                        std::fs::create_dir(wt).unwrap();
                        std::fs::write(wt.join("new.md"), "x").unwrap();
                    }
                    open_files::OpenFiles {
                        paths: [there[0].path().join("log")].into(),
                        ..Default::default()
                    }
                };
                let late = Late::new(at, &what);
                let removed = match event {
                    false => unlisted_pass(&f, &CleanupConfig::default(), &late).removed,
                    true => removed_on_an_event(&f, wt, &late),
                };
                assert_eq!(late.looks.get(), at, "looked once more");
                assert!(removed.is_empty(), "{removed:?}");
                if !taken {
                    assert!(wt.join("w").is_file());
                    in_its_place(&f, wt);
                    continue;
                }
                // Its place is taken: both are there, and git knows where.
                assert!(wt.join("new.md").is_file());
                let aside = aside.borrow();
                assert!(aside.join("w").is_file());
                // Nobody removes it there, and somebody hears of it.
                let pass = pass_as_is(&f, &CleanupConfig::default(), &Has(&[]));
                let keep = |v: &&Verdict| v.worktree.path == *aside;
                let v = pass.worktrees.iter().find(keep).expect("git knows it");
                assert!(
                    v.keep.contains(&worktrees::ASIDE.to_owned()),
                    "{:?}",
                    v.keep
                );
                assert!(aside.join("w").is_file());
                // Once its place is free it is there again.
                std::fs::remove_dir_all(wt).unwrap();
                scan_all(
                    &BTreeMap::new(),
                    &[("app".into(), f.repo.clone())],
                    &CleanupConfig::default(),
                );
                in_its_place(&f, wt);
            }
        }
    }

    /// While the worktree was aside somebody let git forget it, and made another one in its place, which
    /// git keeps under the same name.
    #[test]
    fn a_new_worktree_in_the_place_of_one_put_aside_is_no_part_of_it() {
        for (name, killed) in [("removed", false), ("killed", true)] {
            let f = unlisted(&["w"]);
            let wt = &f.wt["w"];
            let (folder, to) = (wt.parent().unwrap(), wt.to_str().unwrap());
            let again = || {
                sh_git(&f.repo, &["worktree", "prune"]);
                sh_git(&f.repo, &["worktree", "add", "-q", to, "w"]);
                std::fs::create_dir(wt.join("build")).unwrap();
                std::fs::write(wt.join("build/notes"), "x").unwrap();
                Default::default()
            };
            if killed {
                let aside = format!("{to}.removing-{}-0a1b2c", ended());
                std::fs::rename(wt, aside).unwrap();
                again();
                pass_as_is(&f, &CleanupConfig::default(), &Has(&[]));
            } else {
                let late = Late::new(3, &again);
                unlisted_pass(&f, &CleanupConfig::default(), &late);
                assert_eq!(late.looks.get(), 3, "while it was aside");
            }
            assert!(wt.join("build/notes").is_file(), "{name}");
            let all = git_says(&f.repo, &["worktree", "list", "--porcelain"]);
            let line = format!("worktree {to}");
            assert!(all.lines().any(|l| l == line), "{name}: {all}");
            // The first one is no worktree any more, but somebody hears of it.
            let wts = scan_more(&[("app".into(), f.repo.clone())]);
            let other = wts.iter().find(|w| w.path != *wt).expect("it is seen");
            assert!(other.path.starts_with(folder) && other.path.join("w").is_file());
            assert_eq!(other.lost, Some(worktrees::Lost::Files), "{name}");
        }
    }

    /// The agent was killed while the worktree was aside, and somebody had locked it there.
    #[test]
    fn a_locked_worktree_left_aside_comes_back() {
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        let to = wt.to_str().unwrap();
        sh_git(&f.repo, &["worktree", "lock", to]);
        std::fs::rename(wt, format!("{to}.removing-{}-0a1b2c", ended())).unwrap();
        pass_as_is(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(wt.join("w").is_file());
        in_its_place(&f, wt);
    }

    /// Git can write the paths between a worktree and its folder in git relative, or by way of a link.
    #[test]
    fn a_worktree_git_names_in_another_way_goes_too() {
        let f = unlisted(&[]);
        let link = f.repo.parent().unwrap().join("link");
        std::os::unix::fs::symlink(&f.repo, &link).unwrap();
        let mut paths = Vec::new();
        for (name, by, relative) in [("rel", &f.repo, "true"), ("linked", &link, "false")] {
            let p = by.join(".claude/worktrees").join(name);
            // An older git knows only the other way.
            let how = format!("worktree.useRelativePaths={relative}");
            let to = p.to_str().unwrap();
            sh_git(by, &["-c", &how, "worktree", "add", "-q", "-b", name, to]);
            commit(&p, name);
            f.lands_over(name);
            age(&p, 400 * DAY);
            paths.push(p);
        }
        let pass = pass_as_is(&f, &CleanupConfig::default(), &Has(&[]));
        let keep: Vec<_> = pass.worktrees.iter().map(|v| &v.keep).collect();
        assert!(paths.iter().all(|p| !p.exists()), "{keep:?}");
        let all = git_says(&f.repo, &["worktree", "list", "--porcelain"]);
        assert_eq!(all.matches("worktree ").count(), 1, "{all}");
    }

    /// Git says nothing of them, and nothing is in them.
    #[test]
    fn a_named_pipe_keeps_no_worktree() {
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        // A named pipe: a socket's path can be too long here.
        let made = Command::new("mkfifo").arg(wt.join("o.pipe")).status();
        assert!(made.unwrap().success());
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(!wt.exists(), "{:?}", by_name(&f, &pass, "w").keep);
    }

    /// A file git says nothing of keeps its worktree: somebody hears of it, as of any other work.
    #[test]
    fn a_worktree_with_files_git_says_nothing_of_is_reported() {
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        let inner = wt.join("new/inner");
        std::fs::create_dir_all(&inner).unwrap();
        sh_git(&inner, &["init", "-q"]);
        commit(&inner, "only-here");
        std::fs::remove_file(inner.join(".git/HEAD")).unwrap();
        std::fs::remove_file(inner.join("only-here")).unwrap();
        age(wt, 400 * DAY);
        let mut wts = scan_more(&[("app".into(), f.repo.clone())]);
        wts[0].claimed = false;
        let why = worktrees::abandoned(&wts[0], false, SystemTime::now());
        assert_eq!(why, [worktrees::UNACCOUNTED]);
    }

    /// With git's logs switched off nobody can tell what was made on a detached HEAD and left.
    #[test]
    fn a_worktree_whose_history_git_does_not_keep_stays() {
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        sh_git(&f.repo, &["config", "core.logAllRefUpdates", "false"]);
        std::fs::remove_file(f.repo.join(".git/worktrees/w/logs/HEAD")).unwrap();
        sh_git(wt, &["checkout", "-q", "--detach"]);
        commit(wt, "only-here");
        sh_git(wt, &["checkout", "-q", "w"]);
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(wt.is_dir());
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
    }

    /// A pid that nobody has any more.
    fn ended() -> u32 {
        let mut c = Command::new("true").spawn().unwrap();
        c.wait().unwrap();
        c.id()
    }

    /// The agent was killed while the worktree was put aside.
    #[test]
    fn a_worktree_left_aside_comes_back_and_is_judged_as_any_other() {
        let f = unlisted(&["empty", "holds"]);
        let env = f.wt["holds"].join("build/.env");
        std::fs::create_dir(env.parent().unwrap()).unwrap();
        std::fs::write(&env, "KEY=x").unwrap();
        let named = |p: &Path, pid| PathBuf::from(format!("{}.removing-{pid}-0a1b2c", p.display()));
        for p in f.wt.values() {
            age(p, 400 * DAY);
            std::fs::rename(p, named(p, 1)).unwrap();
        }
        let go = || pass_as_is(&f, &CleanupConfig::default(), &Has(&[]));
        // Another agent that is still there has them in hand.
        go();
        assert!(f.wt.values().all(|p| named(p, 1).is_dir() && !p.exists()));
        let gone = ended();
        for p in f.wt.values() {
            std::fs::rename(named(p, 1), named(p, gone)).unwrap();
        }
        // A build tool made its folder again.
        std::fs::create_dir(&f.wt["holds"]).unwrap();
        let pass = go();
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(!f.wt["empty"].exists() && env.is_file());
        in_its_place(&f, &f.wt["holds"]);
        let keep = &by_name(&f, &pass, "holds").keep;
        assert_eq!(keep, &[worktrees::IGNORED_HOLDS]);
    }

    /// Putting it aside and back leaves git's own files, and the time it was last used, as they were.
    #[test]
    fn a_worktree_that_comes_back_is_as_it_was() {
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        std::fs::create_dir(wt.join("build")).unwrap();
        let what = || {
            std::fs::write(wt.join("build/.env"), "KEY=x").unwrap();
            Default::default()
        };
        age(wt, 400 * DAY);
        let about = || {
            let git = f.repo.join(".git/worktrees/w");
            let all = [
                wt.clone(),
                wt.join(".git"),
                git.join("gitdir"),
                git.join("HEAD"),
            ];
            all.map(|p| {
                let time = std::fs::metadata(&p).unwrap().modified().unwrap();
                (time, std::fs::read(&p).unwrap_or_default())
            })
        };
        let before = about();
        let late = Late::new(2, &what);
        let pass = pass_as_is(&f, &CleanupConfig::default(), &late);
        assert_eq!((late.looks.get(), pass.removed.len()), (3, 0));
        assert!(wt.join("build/.env").is_file());
        assert_eq!(about(), before);
    }

    /// Build output goes from a worktree that stays, but not a file of this machine's own in it.
    #[test]
    fn a_local_file_in_build_output_keeps_that() {
        let f = unlisted(&["w"]);
        let ignored = ".claude/\nbuild/\ntarget/\n*.log\n";
        std::fs::write(f.repo.join(".git/info/exclude"), ignored).unwrap();
        let wt = &f.wt["w"];
        std::fs::create_dir(wt.join("app")).unwrap();
        commit(wt, "app/main.kt");
        f.lands_over("w");
        make_builds(wt);
        let env = wt.join("target/.env");
        std::fs::write(&env, "KEY=x").unwrap();
        age_tracked(wt, 2 * DAY);
        age_builds(wt, 2 * DAY);
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(wt.is_dir());
        assert!(!pass.builds.is_empty(), "the other ones go");
        assert!(env.is_file(), "{:?}", pass.builds);
    }

    /// A build packs the project's setup file (Flutter does, when it is an asset): that one is still
    /// where it was.
    #[test]
    fn a_copy_of_a_local_file_in_build_output_goes() {
        let f = unlisted(&["same", "other", "link"]);
        let ignored = ".claude/\nbuild/\n.env\n";
        std::fs::write(f.repo.join(".git/info/exclude"), ignored).unwrap();
        for (name, wt) in &f.wt {
            std::fs::create_dir_all(wt.join("app/assets")).unwrap();
            commit(wt, &format!("app/{name}.kt"));
            f.lands_over(name);
            make_builds(wt);
            let packed = wt.join("app/build/flutter_assets/assets/.env");
            std::fs::create_dir_all(packed.parent().unwrap()).unwrap();
            std::fs::write(&packed, "KEY=x").unwrap();
            let own = wt.join("app/assets/.env");
            match *name {
                "same" => std::fs::write(&own, "KEY=x").unwrap(),
                "other" => std::fs::write(&own, "KEY=y").unwrap(),
                _ => std::os::unix::fs::symlink(&packed, &own).unwrap(),
            }
            age_tracked(wt, 2 * DAY);
            age_builds(wt, 2 * DAY);
        }
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        for (name, wt) in &f.wt {
            let there = wt.join("app/build").is_dir();
            assert_eq!(there, *name != "same", "{name}: {:?}", pass.builds);
            assert!(wt.join("app/assets/.env").exists(), "{name}");
        }
    }

    /// Claude Code's settings count by their folder too: the same file without it is none, and keeps nothing.
    #[test]
    fn a_setting_is_no_copy_of_a_file_that_counts_for_nothing() {
        let f = unlisted(&["w"]);
        let ignored = ".claude/\nsettings.local.json\n";
        std::fs::write(f.repo.join(".git/info/exclude"), ignored).unwrap();
        let wt = &f.wt["w"];
        std::fs::create_dir(wt.join(".claude")).unwrap();
        for at in [".claude/settings.local.json", "settings.local.json"] {
            std::fs::write(wt.join(at), "{}").unwrap();
        }
        unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(wt.join(".claude/settings.local.json").is_file());
    }

    /// A commit dropped long ago: only the far end of the branch's long log has it.
    #[test]
    fn a_branch_with_a_long_log_stays() {
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        let now = head(wt);
        commit(wt, "dropped");
        let sha = head(wt);
        sh_git(wt, &["reset", "-q", "--hard", &now]);
        let line =
            |id: &str| format!("{now} {id} a <user@example.com> 1700000000 +0000\tcommit: x\n");
        let log = line(&sha) + &line(&now).repeat(1001);
        std::fs::write(f.repo.join(".git/logs/refs/heads/w"), log).unwrap();
        unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(!wt.exists());
        assert_eq!(git_says(&f.repo, &["rev-parse", "w"]).trim(), now);
    }

    /// macOS keeps the name of a file as it was written, and git may know it in another form.
    #[test]
    fn a_tracked_file_with_an_accent_keeps_no_worktree() {
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        commit(wt, "re\u{301}sume\u{301}.txt");
        commit(wt, "d\u{e9}j\u{e0}.txt");
        f.lands_over("w");
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(!wt.exists(), "{:?}", by_name(&f, &pass, "w").keep);
    }

    /// What tools make again, and copies of the main checkout's setup files, go with a worktree.
    /// Beside anything else, or when it only looks like that, everything stays as it was.
    #[test]
    fn what_tools_left_keeps_no_worktree_and_anything_else_does() {
        const TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# by a tool\n";
        const SETTINGS: &str = ".claude/settings.local.json";
        fn put(p: &Path, rel: &str, text: &str) {
            let file = p.join(rel);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        fn link(p: &Path, rel: &str, to: &Path) {
            std::os::unix::fs::symlink(to, p.join(rel)).unwrap();
        }
        fn main_of(p: &Path) -> &Path {
            p.ancestors().nth(3).unwrap()
        }
        type Do = fn(&Path);
        let go: [(&'static str, Do); 7] = [
            ("tagged", |p| {
                put(p, ".build/CACHEDIR.TAG", TAG);
                put(p, ".build/debug/a.o", "x");
                // Only the link goes.
                link(p, ".build/out", &main_of(p).join("precious"));
            }),
            ("tagged-deeper", |p| {
                put(p, "tools/gen/.build/CACHEDIR.TAG", TAG);
                put(p, "tools/gen/.build/a.o", "x");
            }),
            ("named", |p| {
                put(p, "app/.gradle/9.9/lock", "x");
                put(p, ".DS_Store", "x");
            }),
            ("settings-copy", |p| put(p, SETTINGS, "{\"main\":1}")),
            ("env-copy", |p| put(p, "app/.env", "KEY=main")),
            ("env-copy-in-ignored", |p| put(p, "build/x/.env", "KEY=x")),
            ("all", |p| {
                put(p, ".build/CACHEDIR.TAG", TAG);
                put(p, SETTINGS, "{\"main\":1}");
                put(p, "app/.env", "KEY=main");
                put(p, "build/out.bin", "x");
            }),
        ];
        let stay: [(&'static str, Do); 20] = [
            ("node-modules-by-hand", |p| {
                put(p, "fixtures/a/node_modules/dep/index.js", "mine")
            }),
            ("node-modules-env", |p| {
                put(p, "fixtures/b/node_modules/dep/.env", "KEY=mine")
            }),
            ("settings-edited", |p| put(p, SETTINGS, "{\"main\":2}")),
            ("env-edited", |p| put(p, "app/.env", "KEY=mine")),
            ("env-only-here", |p| put(p, "web/.env", "KEY=main")),
            ("env-in-ignored-edited", |p| put(p, "build/x/.env", "KEY=y")),
            ("env-main-links-here", |p| {
                put(p, "linked/.env", "KEY=only");
                std::fs::create_dir(main_of(p).join("linked")).unwrap();
                link(main_of(p), "linked/.env", &p.join("linked/.env"));
            }),
            ("folder-main-links-here", |p| {
                put(p, "linked-dir/.env", "KEY=only");
                link(main_of(p), "linked-dir", &p.join("linked-dir"));
            }),
            ("other-copy", |p| put(p, "notes.md", "same in main")),
            ("no-tag", |p| put(p, ".build/debug/a.o", "x")),
            ("wrong-tag", |p| put(p, "qa/CACHEDIR.TAG", "my notes")),
            ("tag-by-link", |p| {
                put(p, "qa/shot.png", "x");
                put(main_of(p), "tag", TAG);
                link(p, "qa/CACHEDIR.TAG", &main_of(p).join("tag"));
            }),
            ("tag-beside", |p| {
                put(p, "qa/.build/CACHEDIR.TAG", TAG);
                put(p, "qa/shot.png", "x");
            }),
            ("tagged-with-env", |p| {
                put(p, ".build/CACHEDIR.TAG", TAG);
                put(p, ".build/a/.env", "KEY=mine");
            }),
            ("tagged-with-repo", |p| {
                put(p, ".build/CACHEDIR.TAG", TAG);
                std::fs::create_dir_all(p.join(".build/r")).unwrap();
                sh_git(&p.join(".build/r"), &["init", "-q"]);
                commit(&p.join(".build/r"), "only-here");
            }),
            ("named-is-a-file", |p| put(p, ".gradle", "my notes")),
            ("named-is-a-link", |p| {
                link(p, "node_modules", &main_of(p).join("precious"))
            }),
            ("plain-build", |p| put(p, "target/a.o", "x")),
            ("beside-an-edit", |p| {
                put(p, ".build/CACHEDIR.TAG", TAG);
                put(p, "base", "edited");
            }),
            ("beside-a-script", |p| {
                put(p, ".build/CACHEDIR.TAG", TAG);
                put(p, "hook.py", "x");
            }),
        ];
        let all: Vec<_> = go.iter().chain(&stay).collect();
        let names: Vec<&'static str> = all.iter().map(|c| c.0).collect();
        let f = unlisted(&names);
        let ignored =
            ".claude/worktrees/\nbuild/\n.env\nnode_modules/\n!fixtures/**/node_modules/\n";
        std::fs::write(f.repo.join(".git/info/exclude"), ignored).unwrap();
        put(&f.repo, SETTINGS, "{\"main\":1}");
        put(&f.repo, "app/.env", "KEY=main");
        put(&f.repo, "build/x/.env", "KEY=x");
        put(&f.repo, "notes.md", "same in main");
        put(&f.repo, "precious/a", "x");
        for (name, change) in all {
            change(&f.wt[name]);
        }
        // Every file and link in `dir`, with what it holds.
        fn held(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
            let mut out = BTreeMap::new();
            let mut todo = vec![dir.to_path_buf()];
            while let Some(d) = todo.pop() {
                for e in std::fs::read_dir(d).unwrap().flatten() {
                    let kind = e.file_type().unwrap();
                    if kind.is_dir() {
                        todo.push(e.path());
                    } else if kind.is_symlink() {
                        out.insert(e.path(), b"link".to_vec());
                    } else {
                        out.insert(e.path(), std::fs::read(e.path()).unwrap());
                    }
                }
            }
            out
        }
        let main_files = || {
            let mut all = BTreeMap::new();
            for d in ["app", "build", "precious", "linked", "linked-dir"] {
                all.extend(held(&f.repo.join(d)));
            }
            all.extend(
                held(&f.repo.join(".claude"))
                    .into_iter()
                    .filter(|(p, _)| !p.starts_with(f.repo.join(".claude/worktrees"))),
            );
            all
        };
        let (main_before, before): (_, Vec<_>) = (
            main_files(),
            stay.iter().map(|(n, _)| held(&f.wt[n])).collect(),
        );
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        for (name, _) in &go {
            let keep = &by_name(&f, &pass, name).keep;
            assert!(!f.wt[name].exists(), "{name} stayed: {keep:?}");
        }
        for ((name, _), before) in stay.iter().zip(before) {
            assert!(f.wt[name].is_dir(), "{name} was removed");
            assert!(!by_name(&f, &pass, name).keep.is_empty(), "{name}");
            assert_eq!(held(&f.wt[name]), before, "{name}");
        }
        assert_eq!(main_files(), main_before);
        assert!(f.repo.join("tag").exists() && f.repo.join("notes.md").exists());
    }

    /// Between the last look and the removal somebody writes a file.
    #[test]
    fn a_file_that_comes_up_at_the_last_moment_keeps_the_worktree_and_all_in_it() {
        let f = unlisted(&["w"]);
        let p = &f.wt["w"];
        std::fs::create_dir(p.join(".gradle")).unwrap();
        std::fs::write(p.join(".gradle/lock"), "x").unwrap();
        let wts = scan(&f.repos());
        assert!(!wts[0].dirty, "{:?}", wts[0]);
        std::fs::write(p.join("new.md"), "x").unwrap();
        let e = worktrees::remove(&wts[0], |_| None).unwrap_err();
        assert!(format!("{e:#}").contains("uncommitted changes"), "{e:#}");
        assert!(p.join("new.md").exists() && p.join(".gradle/lock").exists());
        std::fs::remove_file(p.join("new.md")).unwrap();
        worktrees::remove(&wts[0], |_| None).unwrap();
        assert!(!p.exists());
    }

    /// A folder git no longer knows, with nothing but what a build or an IDE writes and the
    /// project's own rules ignore, goes like an empty one. With any other file all of it stays.
    #[test]
    fn a_lost_folder_with_only_build_output_goes_and_any_other_file_keeps_it() {
        let f = unlisted(&[]);
        let rules = ".claude/\nbuild/\n.idea/\n.env\nscratch/\n*.log\n";
        std::fs::write(f.repo.join(".git/info/exclude"), rules).unwrap();
        // Tracked in the project although its rules ignore it.
        std::fs::create_dir_all(f.repo.join("ci/build")).unwrap();
        std::fs::write(f.repo.join("ci/build/run.sh"), "x").unwrap();
        sh_git(&f.repo, &["add", "-f", "ci/build/run.sh"]);
        sh_git(&f.repo, &["commit", "-qm", "ci"]);
        let folder = f.repo.join(".claude/worktrees");
        let make = |name: &str, files: &[&str]| {
            for file in files {
                let p = folder.join(name).join(file);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, "x").unwrap();
            }
            age_all(&folder.join(name), 4 * DAY);
            folder.join(name)
        };
        let marker = "build-logic/build/.metadata_never_index";
        let go = [
            make("marker", &[marker]),
            make("log", &["build/evidence/test.log", "app/build/a b\tc\n.o"]),
            make("ide", &[".idea/workspace.xml", ".idea/app.iml"]),
        ];
        let linked = make("linked", &[marker]);
        let link = linked.join("build-logic/build/ci");
        std::os::unix::fs::symlink(f.repo.join("ci"), &link).unwrap();
        let old = filetime::FileTime::from_system_time(SystemTime::now() - 4 * DAY);
        for p in [&link, &linked.join("build-logic/build")] {
            filetime::set_symlink_file_times(p, old, old).unwrap();
        }
        let stay = [
            make("source", &[marker, "app/Main.kt"]),
            make("not-ignored", &[marker, "target/a.o"]),
            make("ignored-notes", &[marker, "scratch/plan.md"]),
            make("ignored-log", &[marker, "run.log"]),
            make("shelved", &[".idea/workspace.xml", ".idea/shelf/a.patch"]),
            make("shelved-xml", &[".idea/shelf/a.xml"]),
            make("env", &["build/.env"]),
            make("tracked", &["ci/build/run.sh"]),
            make("package", &["app/src/com/build/Plan.java"]),
            make("repo", &["build/r/.git/HEAD"]),
            make("own-git", &[".git/build/x"]),
        ];
        let not_utf8 = folder.join("not-utf8");
        std::fs::create_dir_all(not_utf8.join("build")).unwrap();
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            let name = std::ffi::OsStr::from_bytes(b"a\xff");
            std::fs::write(not_utf8.join("build").join(name), "x").unwrap();
        }
        let new = make("new", &[marker]);
        std::fs::write(new.join(marker), "y").unwrap();
        let pass = |live: &dyn Live| {
            run_pass_with(
                &f.repos(),
                &CleanupConfig::default(),
                live.cwds().as_deref(),
                &HashMap::new(),
                false,
                SystemTime::now(),
                None,
                live,
                &Extras::default(),
            )
        };
        let blind = headroom::tests::Machine {
            open: None,
            ..headroom::tests::quiet()
        };
        assert!(pass(&blind).removed.is_empty(), "what is open is unknown");
        let done = pass(&headroom::tests::quiet());
        assert!(done.errors.is_empty(), "{:?}", done.errors);
        for d in go.iter().chain([&linked]) {
            assert!(!d.exists(), "{}", d.display());
        }
        assert!(f.repo.join("ci/build/run.sh").exists());
        for d in stay.iter().chain([&new]) {
            assert!(d.is_dir(), "{} was removed", d.display());
        }
        #[cfg(target_os = "linux")]
        assert!(not_utf8.is_dir());
        let files = |d: &Path| crate::fleet::agent::resources::dir_size(d);
        assert!(stay.iter().all(|d| files(d) > 0));
        assert!(stay[0].join(marker).exists() && stay[2].join(marker).exists());

        // Somebody puts a file there after it was judged.
        let late = make("late", &[marker]);
        let judged = worktrees::discover("app", &f.repo).unwrap();
        let judged = judged.iter().find(|w| w.path == late).unwrap();
        assert_eq!(judged.lost, Some(worktrees::Lost::Output));
        std::fs::write(late.join("notes.md"), "x").unwrap();
        assert!(worktrees::remove(judged, |_| None).is_err());
        assert!(late.join("notes.md").exists() && late.join(marker).exists());
    }

    /// An entry of [`claims::Claims`].
    fn had(name: &str, by: &str) -> (String, std::collections::BTreeSet<String>) {
        (name.to_owned(), [by.to_owned()].into())
    }

    /// The machine at rest, where the sessions have the worktrees `named`.
    struct Has(&'static [&'static str]);

    impl Live for Has {
        fn cwds(&self) -> Option<Vec<PathBuf>> {
            Some(vec![])
        }
        fn commands(&self) -> Option<Vec<String>> {
            Some(vec![])
        }
        fn snapshot(&self) -> live::Snapshot {
            nobody().snapshot()
        }
        fn claims(&self) -> Option<claims::Claims> {
            Some(claims::Claims {
                own: self.0.iter().map(|n| had(n, "s1")).collect(),
                ..Default::default()
            })
        }
        fn open(&self) -> Option<open_files::OpenFiles> {
            Some(Default::default())
        }
    }

    #[test]
    fn a_worktree_no_session_has_goes_at_once_and_its_commits_are_kept() {
        const NAMES: [&str; 4] = ["merged", "pushed", "local", "pushed-then-more"];
        let f = unlisted(&NAMES);
        commit(&f.wt["pushed"], "more");
        sh_git(&f.wt["pushed"], &["push", "-q", "-u", "origin", "HEAD"]);
        commit(&f.wt["local"], "more");
        let p = &f.wt["pushed-then-more"];
        commit(p, "more");
        sh_git(p, &["push", "-q", "-u", "origin", "HEAD"]);
        commit(p, "yet-more");
        let heads: Vec<String> = NAMES.iter().map(|n| head(&f.wt[n])).collect();
        let pass = |live: &dyn Live, idle: Duration| {
            for p in f.wt.values().filter(|p| p.is_dir()) {
                age(p, idle);
            }
            run_pass_with(
                &f.repos(),
                &CleanupConfig::default(),
                Some(&[]),
                &HashMap::new(),
                false,
                SystemTime::now(),
                None,
                live,
                &Extras::default(),
            )
        };
        let hours = |h: u64| Duration::from_secs(h * 3600);
        // Some session has them, or nobody can tell.
        for live in [&Has(&NAMES) as &dyn Live, &nobody()] {
            let r = pass(live, hours(5));
            assert!(r.removed.is_empty(), "{:?}", r.removed);
        }
        let r = pass(&Has(&["pushed"]), hours(1));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        for (name, sha) in NAMES.iter().zip(&heads) {
            let kept = Command::new("git")
                .arg("-C")
                .arg(&f.repo)
                .args(["rev-parse", "-q", "--verify"])
                .arg(format!("refs/pooltime/kept/{name}"))
                .output()
                .unwrap();
            let kept = String::from_utf8_lossy(&kept.stdout).trim().to_owned();
            match *name {
                "pushed" => assert!(f.wt[name].is_dir(), "a session has it"),
                "merged" => assert!(!f.wt[name].exists() && kept.is_empty()),
                _ => assert!(!f.wt[name].exists() && kept == *sha, "{name}"),
            }
        }
    }

    /// A machine as [`Fresh`] reads it: one profile, whose `claude` lists `list`.
    struct Machine {
        f: Fixture,
        profile: PathBuf,
        rt: tokio::runtime::Runtime,
    }

    impl Machine {
        /// A worktree per name, merged, clean and last touched 20 minutes ago.
        fn new(names: &[&'static str]) -> Machine {
            let f = unlisted(names);
            for p in f.wt.values() {
                age(p, Duration::from_secs(20 * 60));
            }
            let profile = f.repo.parent().unwrap().join("home/.claude");
            std::fs::create_dir_all(&profile).unwrap();
            // `Fresh` blocks on its handle, which a current-thread runtime never drives.
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let m = Machine { f, profile, rt };
            m.lists("[{\"kind\":\"interactive\",\"sessionId\":\"other\",\"cwd\":\"/\"}]");
            m
        }

        fn state_dir(&self) -> PathBuf {
            self.profile.parent().unwrap().join("fleet")
        }

        fn lists(&self, list: &str) {
            use std::os::unix::fs::PermissionsExt;
            let to = self.profile.with_file_name("claude");
            std::fs::write(&to, format!("#!/bin/sh\ncat <<'E'\n{list}\nE\n")).unwrap();
            std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// The conversation `id`, started in the main checkout, that went to work in `wt`.
        fn talked(&self, id: &str, background: bool, wt: &str, ago: Duration) {
            let mut row = serde_json::json!({"type": "user", "cwd": self.f.wt[wt],
                "message": {"content": "go on"}});
            if background {
                row["sessionKind"] = "bg".into();
            }
            let to = self.profile.join(format!("projects/-app/{id}.jsonl"));
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::write(&to, format!("{row}\n")).unwrap();
            filetime::set_file_mtime(&to, (SystemTime::now() - ago).into()).unwrap();
        }

        fn job(&self, id: &str, state: &str) {
            let dir = self.profile.join("jobs").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("state.json"), state).unwrap();
        }

        /// Which worktrees are left after the next cleanup run.
        fn left(&self) -> Vec<&'static str> {
            let mut cli = ClaudeCli::new(vec![self
                .profile
                .with_file_name("claude")
                .to_string_lossy()
                .into_owned()]);
            cli.config_dir = Some(self.profile.clone());
            let _in = self.rt.enter();
            let live = Fresh {
                home: self.profile.parent().map(Path::to_path_buf),
                // Not this machine's own: it may have started just now.
                booted: Some(SystemTime::now() - 9 * DAY),
                ..Fresh::new(&[cli], Some(self.state_dir()))
            };
            let pass = run_pass_with(
                &self.f.repos(),
                &CleanupConfig::default(),
                live.cwds().as_deref(),
                &HashMap::new(),
                false,
                SystemTime::now(),
                None,
                &live,
                &Extras::default(),
            );
            assert!(pass.errors.is_empty(), "{:?}", pass.errors);
            let there = self.f.wt.iter().filter(|(_, p)| p.is_dir());
            there.map(|(n, _)| *n).collect()
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn the_worktree_of_a_removed_session_goes_on_the_next_run() {
        let m = Machine::new(&["removed", "never-had"]);
        // It wrote until a moment ago; Claude Code keeps the conversation of a removed session.
        m.talked("aaaaaaaa-1", true, "removed", MINUTE);
        assert_eq!(m.left(), [""; 0]);
        // Also as the machine's last session: nothing is listed then.
        let m = Machine::new(&["removed"]);
        m.talked("aaaaaaaa-1", true, "removed", MINUTE);
        m.lists("[]");
        assert_eq!(m.left(), [""; 0]);
    }

    /// The worktree is there before the session is on any list.
    #[test]
    fn the_worktree_of_a_starting_session_stays() {
        let m = Machine::new(&["job", "just-made", "other"]);
        // Claude Code writes the job's file before the session is listed.
        let at = serde_json::json!({"sessionId": "bbbbbbbb-1", "cwd": m.f.wt["job"]});
        m.job("bbbbbbbb", &at.to_string());
        // Nothing says yet who made it, or a script did and somebody just committed there.
        age(&m.f.wt["just-made"], 2 * MINUTE);
        assert_eq!(m.left(), ["job", "just-made"]);
    }

    #[test]
    fn the_worktree_of_a_moving_session_stays_until_its_move_is_over() {
        use crate::fleet::agent::moves::record::{save, AgentMove};
        use crate::fleet::proto::{MoveSide, MoveStep};
        let m = Machine::new(&["arrives", "leaves", "retry", "gave-up", "over"]);
        let dir = m.state_dir().join(crate::fleet::agent::moves::DIR);
        for (name, side, step) in [
            ("arrives", MoveSide::Target, MoveStep::Unpacking),
            ("leaves", MoveSide::Source, MoveStep::CleaningUp),
            ("retry", MoveSide::Target, MoveStep::Failed),
            ("gave-up", MoveSide::Target, MoveStep::Failed),
            ("over", MoveSide::Source, MoveStep::Done),
        ] {
            let mut rec = AgentMove::new(name, "cccccccc-1", side, "elsewhere");
            rec.step = step;
            rec.workdir = Some(m.f.wt[name].join("src"));
            save(&dir, &rec).unwrap();
        }
        // Its start failed once the session had left the other machine: it can be tried again.
        std::fs::write(dir.join("retry.manifest.json"), "{}").unwrap();
        assert_eq!(m.left(), ["arrives", "leaves", "retry"]);
        // A record that can't be read may name any.
        std::fs::write(dir.join("odd.json"), "{").unwrap();
        assert_eq!(m.left(), ["arrives", "leaves", "retry"]);
        let fresh = Machine::new(&["w"]);
        let dir = fresh.state_dir().join(crate::fleet::agent::moves::DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("odd.json"), "{").unwrap();
        assert_eq!(fresh.left(), ["w"]);
        // Not for good: nobody goes on with a move that old.
        let month = SystemTime::now() - 30 * DAY;
        filetime::set_file_mtime(dir.join("odd.json"), month.into()).unwrap();
        assert_eq!(fresh.left(), [""; 0]);
    }

    /// After a restart of the machine, or of the terminal session itself.
    #[test]
    fn the_worktree_of_a_session_that_is_resumed_stays() {
        let m = Machine::new(&["cleared", "damaged", "nobodys", "sleeps", "terminal"]);
        // Asleep: only its job's file is left of it, and the listing is not back yet.
        let job = serde_json::json!({"sessionId": "dddddddd-1", "resumeSessionId": "dddddddd-2"});
        m.job("dddddddd", &job.to_string());
        m.talked("dddddddd-2", true, "sleeps", 200 * MINUTE);
        // The power went while Claude Code wrote the file.
        m.job("eeeeeeee", "");
        m.talked("eeeeeeee-1", true, "damaged", 200 * MINUTE);
        // It may be this one's, which went on under another id after a `/clear`.
        m.talked("ffffffff-1", true, "cleared", 20 * MINUTE);
        // Closed to be started again.
        m.talked("99999999-1", false, "terminal", 2 * MINUTE);
        m.lists("[]");
        assert_eq!(m.left(), ["cleared", "damaged", "sleeps", "terminal"]);
    }

    #[test]
    fn the_worktree_of_a_closed_terminal_session_goes_minutes_later() {
        let m = Machine::new(&["closed"]);
        m.talked("99999999-1", false, "closed", 15 * MINUTE);
        // The list has a session that it can't name.
        m.lists("[{\"kind\":\"interactive\",\"cwd\":\"/\"}]");
        assert_eq!(m.left(), ["closed"]);
        m.lists("[{\"kind\":\"interactive\",\"sessionId\":\"other\",\"cwd\":\"/\"}]");
        assert_eq!(m.left(), [""; 0]);
    }

    /// Done, quiet, and its work landed: its worktree goes. One with other work is asked instead.
    #[test]
    fn a_done_sessions_own_worktree_goes_once_its_work_landed() {
        struct Sits(live::Snapshot, claims::Claims);
        impl Live for Sits {
            fn cwds(&self) -> Option<Vec<PathBuf>> {
                Some(session_cwds(self.0.sessions.as_ref()?))
            }
            fn commands(&self) -> Option<Vec<String>> {
                Some(vec![])
            }
            fn snapshot(&self) -> live::Snapshot {
                self.0.clone()
            }
            fn claims(&self) -> Option<claims::Claims> {
                Some(self.1.clone())
            }
            fn open(&self) -> Option<open_files::OpenFiles> {
                Some(Default::default())
            }
        }
        const NAMES: [&str; 2] = ["landed", "open"];
        let f = unlisted(&NAMES);
        commit(&f.wt["open"], "more");
        sh_git(&f.wt["open"], &["push", "-q", "-u", "origin", "HEAD"]);
        let sits = |pinned: bool| {
            let session = |n: &&str| SessionInfo {
                session_id: (*n).into(),
                cwd: f.wt[*n].to_string_lossy().into_owned(),
                state: crate::fleet::proto::SessionState::Done,
                scheduled: Some(false),
                pinned,
                ..SessionInfo::default()
            };
            let seen = live::Snapshot {
                sessions: Some(NAMES.iter().map(session).collect()),
                ..nobody().snapshot()
            };
            let over = NAMES.iter().filter(|_| !pinned);
            let claims = claims::Claims {
                own: NAMES.iter().map(|n| had(n, n)).collect(),
                over: over.map(|n| (*n).to_owned()).collect(),
                ..Default::default()
            };
            Sits(seen, claims)
        };
        let r = unlisted_pass(&f, &CleanupConfig::default(), &sits(true));
        assert!(r.removed.is_empty(), "{:?}", r.removed);
        let r = unlisted_pass(&f, &CleanupConfig::default(), &sits(false));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let there = NAMES.map(|n| f.wt[n].exists());
        assert_eq!(there, [false, true], "{:?}", r.removed);
    }

    /// Its session works in it by path (`git -C`), which leaves no trace in its folder.
    #[test]
    fn a_worktree_a_session_used_lately_stays() {
        struct Used(SystemTime);
        impl Live for Used {
            fn cwds(&self) -> Option<Vec<PathBuf>> {
                Some(vec![])
            }
            fn commands(&self) -> Option<Vec<String>> {
                Some(vec![])
            }
            fn snapshot(&self) -> live::Snapshot {
                nobody().snapshot()
            }
            fn claims(&self) -> Option<claims::Claims> {
                let ms = self.0.duration_since(UNIX_EPOCH).unwrap().as_millis();
                Some(claims::Claims {
                    own: [had("w", "s1")].into(),
                    used: [("w".to_owned(), ms as u64)].into(),
                    ..Default::default()
                })
            }
            fn open(&self) -> Option<open_files::OpenFiles> {
                Some(Default::default())
            }
        }
        let f = unlisted(&["w"]);
        commit(&f.wt["w"], "more");
        let pass = |ago: Duration| {
            let live = Used(SystemTime::now() - ago);
            unlisted_pass(&f, &CleanupConfig::default(), &live)
        };
        let r = pass(2 * DAY);
        assert!(f.wt["w"].exists(), "{:?}", r.removed);
        let r = pass(4 * DAY);
        assert!(!f.wt["w"].exists(), "{:?}", by_name(&f, &r, "w").keep);
    }

    /// What cleanup itself deletes in a worktree doesn't count as somebody working there.
    #[test]
    fn a_removed_build_folder_leaves_the_idle_clock_alone() {
        let f = unlisted(&["w"]);
        let wt = &f.wt["w"];
        std::fs::create_dir_all(wt.join("build/out")).unwrap();
        std::fs::write(wt.join("build/out/a"), "x").unwrap();
        age(wt, 5 * DAY);
        let idle = || {
            let wts = worktrees::discover("app", &f.repo).unwrap();
            let w = wts.iter().find(|w| w.path == *wt).unwrap();
            w.idle(SystemTime::now()).unwrap()
        };
        assert!(idle() > 4 * DAY);
        remove_counting(&wt.join("build")).unwrap();
        assert!(!wt.join("build").exists() && idle() > 4 * DAY);
    }

    /// Merged, clean and old, but a session or process uses it, or nobody can tell.
    #[test]
    fn a_worktree_in_use_always_stays() {
        let f = unlisted(&["w"]);
        let wt = f.wt["w"].clone();
        let session = SessionInfo {
            session_id: "s1".into(),
            cwd: wt.join("src").to_string_lossy().into_owned(),
            state: crate::fleet::proto::SessionState::Done,
            ..SessionInfo::default()
        };
        let quiet = live::Snapshot {
            processes: Some(vec![]),
            commands: Some(vec![]),
            sessions: Some(vec![]),
            transcripts: Some(vec![]),
        };
        let with = |change: fn(&mut live::Snapshot, &Path, &SessionInfo)| {
            let mut s = quiet.clone();
            change(&mut s, &wt, &session);
            Sampled(s)
        };
        let uses = [
            with(|s, wt, _| s.processes = Some(vec![wt.join("src")])),
            with(|s, wt, _| s.commands = Some(vec![format!("cargo -C {}", wt.display())])),
            with(|s, _, session| s.sessions = Some(vec![session.clone()])),
            with(|s, wt, _| {
                s.transcripts = Some(vec![live::TranscriptHit {
                    session_id: "s2".into(),
                    project_dir: "-elsewhere".into(),
                    cwds: Some(vec![wt.to_path_buf()]),
                    written: SystemTime::now(),
                }])
            }),
            with(|s, _, _| s.processes = None),
            with(|s, _, _| s.commands = None),
            with(|s, _, _| s.sessions = None),
            with(|s, _, _| s.transcripts = None),
        ];
        for (i, live) in uses.iter().enumerate() {
            let pass = unlisted_pass(&f, &CleanupConfig::default(), live);
            assert!(wt.is_dir() && pass.removed.is_empty(), "case {i}");
            assert!(!by_name(&f, &pass, "w").keep.is_empty(), "case {i}");
        }
        // Nobody uses it: it goes.
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &with(|_, _, _| {}));
        assert!(!wt.exists(), "{:?}", pass.worktrees);
    }

    /// The machine exactly as sampled.
    struct Sampled(live::Snapshot);

    impl Live for Sampled {
        fn cwds(&self) -> Option<Vec<PathBuf>> {
            self.0.processes.clone()
        }
        fn commands(&self) -> Option<Vec<String>> {
            self.0.commands.clone()
        }
        fn snapshot(&self) -> live::Snapshot {
            self.0.clone()
        }
    }

    #[test]
    fn a_worktree_with_a_submodule_stays() {
        let mut f = unlisted(&["w"]);
        let wt = f.wt["w"].clone();
        let lib = f.repo.parent().unwrap().join("lib");
        sh_git(f.repo.parent().unwrap(), &["init", "-q", "lib"]);
        commit(&lib, "lib");
        sh_git(
            &wt,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "--quiet",
                "add",
                lib.to_str().unwrap(),
                "sub",
            ],
        );
        sh_git(&wt, &["commit", "-qm", "sub"]);
        sh_git(&f.repo, &["merge", "-q", "--no-edit", "w"]);
        sh_git(&f.repo, &["push", "-q", "origin", "main"]);
        // A commit only the submodule has, which the project is told not to look at.
        commit(&wt.join("sub"), "only-here");
        sh_git(&wt, &["config", "submodule.sub.ignore", "all"]);
        f.wt.insert("w", wt.clone());
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &nobody());
        assert!(pass.removed.is_empty(), "{:?}", pass.removed);
        assert!(wt.join("sub/only-here").is_file());
        assert_eq!(
            by_name(&f, &pass, "w").keep,
            ["holds a submodule's checkout"]
        );
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
    }

    #[test]
    fn every_branch_is_asked_about_in_turn() {
        /// Answers about two branches in a pass, like [`prs::Gh`] about more.
        #[derive(Default)]
        struct Turns(std::sync::Mutex<(usize, HashMap<String, std::time::Instant>)>);
        impl prs::PrLookup for Turns {
            fn merged(&self, _: &Path, branch: &str, _: &str) -> Option<Vec<prs::MergedPr>> {
                let mut t = self.0.lock().unwrap();
                t.0 = t.0.checked_sub(1)?;
                t.1.insert(branch.into(), std::time::Instant::now());
                Some(vec![])
            }
            fn last_asked(&self, _: &Path, branch: &str) -> Option<std::time::Instant> {
                self.0.lock().unwrap().1.get(branch).copied()
            }
        }
        let names = ["a", "b", "c", "d", "e"];
        let f = tier_fixture(&names);
        for p in f.wt.values() {
            sh_git(p, &["push", "-q", "-u", "origin", "HEAD"]);
        }
        let turns = Turns::default();
        for _ in 0..3 {
            turns.0.lock().unwrap().0 = 2;
            pass_with_prs(&f, &CleanupConfig::default(), &turns);
        }
        assert_eq!(turns.0.lock().unwrap().1.len(), names.len());
    }

    /// Whatever was done with no branch checked out, its last version is kept; what a branch
    /// replaced or dropped is not.
    #[test]
    fn commits_only_the_worktrees_own_history_has_are_kept_too() {
        type Do = fn(&Path);
        let amend: Do = |p| sh_git(p, &["commit", "-q", "--amend", "-m", "amended"]);
        let detached: [(&'static str, Vec<Do>); 5] = [
            ("commits", vec![|p| commit(p, "x"), |p| commit(p, "y")]),
            ("amended", vec![|p| commit(p, "x"), amend]),
            (
                "reverted",
                vec![|p| commit(p, "x"), |p| {
                    sh_git(p, &["revert", "--no-edit", "HEAD"])
                }],
            ),
            (
                "merged",
                vec![
                    |p| commit(p, "x"),
                    |p| sh_git(p, &["merge", "-q", "--no-edit", "side"]),
                    amend,
                ],
            ),
            (
                "rebased",
                vec![|p| commit(p, "x"), |p| {
                    sh_git(p, &["rebase", "-q", "--onto", "side", "HEAD~1"])
                }],
            ),
        ];
        let names: Vec<&'static str> = detached.iter().map(|d| d.0).chain(["on-branch"]).collect();
        let f = unlisted(&names);
        sh_git(&f.repo, &["checkout", "-q", "-b", "side"]);
        commit(&f.repo, "side");
        sh_git(&f.repo, &["checkout", "-q", "main"]);
        let mut last = Vec::new();
        for (name, steps) in &detached {
            let wt = &f.wt[name];
            sh_git(wt, &["checkout", "-q", "--detach"]);
            for step in steps {
                step(wt);
            }
            last.push((*name, head(wt)));
            sh_git(wt, &["checkout", "-q", name]);
        }
        // Amended, rebased and dropped on a branch: nothing to keep but what the branch has.
        let wt = &f.wt["on-branch"];
        sh_git(wt, &["checkout", "-q", "-b", "other"]);
        commit(wt, "a");
        amend(wt);
        sh_git(wt, &["rebase", "-q", "side"]);
        commit(wt, "dropped");
        sh_git(wt, &["reset", "-q", "--hard", "HEAD~1"]);
        sh_git(wt, &["checkout", "-q", "on-branch"]);
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(f.wt.values().all(|p| !p.exists()));
        for (name, sha) in &last {
            let kept = format!("refs/pooltime/kept/{name}-stray");
            let found = git_says(&f.repo, &["for-each-ref", "--format=%(objectname)", &kept]);
            assert_eq!(found.trim(), sha, "{name}");
            assert!(pass
                .decisions
                .iter()
                .any(|d| d.action == log::Action::BackedUp && d.why == [kept.clone()]));
        }
        let all = git_says(&f.repo, &["for-each-ref", "refs/pooltime/kept/on-branch*"]);
        assert_eq!(all, "");
    }

    #[test]
    fn a_commit_dropped_from_the_worktrees_branch_stays_in_the_branchs_log() {
        let f = unlisted(&["reset", "plain"]);
        let wt = &f.wt["reset"];
        commit(wt, "precious");
        let precious = head(wt);
        sh_git(wt, &["reset", "-q", "--hard", "HEAD~1"]);
        let pass = unlisted_pass(&f, &CleanupConfig::default(), &Has(&[]));
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(f.wt.values().all(|p| !p.exists()));
        let log = git_says(
            &f.repo,
            &["reflog", "show", "--format=%H", "refs/heads/reset", "--"],
        );
        assert!(log.contains(&precious), "{log}");
        // With nothing more in its log, a merged branch goes along.
        assert_eq!(git_says(&f.repo, &["branch", "--list", "plain"]), "");
    }

    #[test]
    fn a_backup_ref_finds_a_name_beside_one_that_is_in_its_way() {
        let f = tier_fixture(&["fix"]);
        sh_git(
            &f.repo,
            &["update-ref", "refs/pooltime/kept/fix", &head(&f.repo)],
        );
        sh_git(&f.wt["fix"], &["branch", "-q", "-m", "fix", "old-fix"]);
        sh_git(&f.wt["fix"], &["checkout", "-q", "-b", "fix/a"]);
        let sha = head(&f.wt["fix"]);
        age(&f.wt["fix"], 31 * DAY);
        let pass = pass_with_prs(&f, &CleanupConfig::default(), &prs::NoPrs);
        assert!(!f.wt["fix"].exists(), "{:?}", pass.errors);
        let name = format!("refs/pooltime/kept/fix-a-{}", &sha[..12]);
        assert_eq!(git_says(&f.repo, &["rev-parse", &name]).trim(), sha);
    }

    /// The machine at rest with no session on it, but for what `open` says, and a session that
    /// takes up `taken` once the pass has judged.
    struct Program {
        open: Option<open_files::OpenFiles>,
        taken: Option<&'static str>,
        asked: std::cell::Cell<usize>,
    }

    impl Live for Program {
        fn cwds(&self) -> Option<Vec<PathBuf>> {
            Some(vec![])
        }
        fn commands(&self) -> Option<Vec<String>> {
            Some(vec![])
        }
        fn snapshot(&self) -> live::Snapshot {
            nobody().snapshot()
        }
        fn claims(&self) -> Option<claims::Claims> {
            let n = self.asked.replace(self.asked.get() + 1);
            let taken = self.taken.filter(|_| n > 0);
            Some(claims::Claims {
                own: taken.into_iter().map(|n| had(n, "s1")).collect(),
                ..Default::default()
            })
        }
        fn open(&self) -> Option<open_files::OpenFiles> {
            self.open.clone()
        }
    }

    #[test]
    fn one_open_in_a_program_or_taken_up_meanwhile_stays() {
        let f = unlisted(&["w"]);
        let wt = f.wt["w"].clone();
        let pass = |open, taken, idle| {
            age(&wt, idle);
            let live = Program {
                open,
                taken,
                asked: Default::default(),
            };
            let r = run_pass_with(
                &f.repos(),
                &CleanupConfig::default(),
                Some(&[]),
                &HashMap::new(),
                false,
                SystemTime::now(),
                None,
                &live,
                &Extras::default(),
            );
            r.worktrees[0].keep.join(", ")
        };
        let hours = |h: u64| Duration::from_secs(h * 3600);
        let has_open = open_files::OpenFiles {
            ids: Default::default(),
            paths: [wt.join("base")].into(),
        };
        let nothing = Some(open_files::OpenFiles::default());
        assert_eq!(
            pass(Some(has_open), None, 400 * DAY),
            "a program has it open"
        );
        // Unknown keeps only one that would go early.
        assert_eq!(
            pass(None, None, hours(5)),
            "whether a program has it open is unknown"
        );
        let why = pass(nothing.clone(), Some("w"), hours(5));
        assert!(why.contains("after a last check: idle 5h (< 1d)"), "{why}");
        assert!(wt.is_dir());
        assert_eq!(pass(nothing, None, hours(5)), "");
        assert!(!wt.exists());
    }

    #[test]
    fn an_abandoned_worktree_is_reported_until_somebody_edits_in_it() {
        let f = unlisted(&["w", "clean"]);
        for wt in f.wt.values() {
            std::fs::create_dir(wt.join("src")).unwrap();
        }
        let deep = f.wt["w"].join("src/new.rs");
        std::fs::write(&deep, "x").unwrap();
        let old = SystemTime::now() - 5 * DAY;
        filetime::set_file_mtime(&deep, old.into()).unwrap();
        for wt in f.wt.values() {
            age(wt, 9 * DAY);
        }
        let mut t = Tracker::default();
        let mut look = |claims| {
            t.set_claims(claims);
            t.set_worktrees(scan(&f.repos()));
            let r = t.resources(&[], &CleanupConfig::default(), SystemTime::now());
            let of = |n: &str| {
                let path = f.wt[n].to_string_lossy();
                r.worktrees.iter().find(|w| w.path == path).unwrap().clone()
            };
            (of("w"), of("clean"))
        };
        let nobody_has = Some(claims::Claims::default());
        let (w, clean) = look(nobody_has.clone());
        assert_eq!(w.abandoned, ["uncommitted changes"]);
        let ms = old.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        assert_eq!(
            w.changed_at.unwrap() / 1000,
            ms / 1000,
            "the deep edit's time"
        );
        assert!(clean.abandoned.is_empty() && clean.changed_at.is_none());
        assert!(look(None).0.abandoned.is_empty(), "who has it is unknown");
        std::fs::write(&deep, "y").unwrap();
        assert!(look(nobody_has).0.abandoned.is_empty());
    }

    /// Every folder and file in `dir` was last written `by` ago.
    fn age_all(dir: &Path, by: Duration) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                age_all(&e.path(), by);
            } else {
                filetime::set_file_mtime(e.path(), (SystemTime::now() - by).into()).unwrap();
            }
        }
        filetime::set_file_mtime(dir, (SystemTime::now() - by).into()).unwrap();
    }

    #[test]
    fn folders_git_no_longer_knows_go_when_empty_and_are_reported_with_files() {
        let f = unlisted(&["pruned"]);
        let folder = f.repo.join(".claude/worktrees");
        let nested = folder.join("feat/nested");
        let to = nested.to_str().unwrap();
        sh_git(&f.repo, &["worktree", "add", "-q", "-b", "nested", to]);
        let make = |rel: &str| {
            std::fs::create_dir_all(folder.join(rel)).unwrap();
            folder.join(rel.split('/').next().unwrap())
        };
        let skeleton = make("skeleton/app/build");
        let new = make("new/app");
        let busy = make("busy/app");
        let open = make("open/app");
        let notes = make("notes/.scratch");
        std::fs::write(notes.join(".scratch/a.md"), "x").unwrap();
        let own = make("own");
        sh_git(&own, &["init", "-q"]);
        let of_another = make("of-another");
        let elsewhere = f.repo.parent().unwrap().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let to = format!("gitdir: {}\n", elsewhere.display());
        std::fs::write(of_another.join(".git"), to).unwrap();
        // Git forgot this one, as after a prune while its disk was away.
        let pruned = f.wt["pruned"].clone();
        std::fs::remove_dir_all(f.repo.join(".git/worktrees/pruned")).unwrap();
        for d in [&skeleton, &busy, &open, &notes, &own, &of_another, &pruned] {
            age_all(d, 4 * DAY);
        }
        // A session may have these: who has one can't be told in this pass.
        let maybe_had = make("maybe-had/app");
        age_all(&maybe_had, 2 * DAY);
        age_all(&new, 2 * MINUTE);
        // Somebody's own folder behind a link.
        let mine = f.repo.parent().unwrap().join("mine");
        std::fs::create_dir_all(mine.join("app/src")).unwrap();
        age_all(&mine, 9 * DAY);
        let by_link = f.repo.parent().unwrap().join("by-link");
        sh_git(f.repo.parent().unwrap(), &["init", "-q", "by-link"]);
        std::fs::create_dir(by_link.join(".claude")).unwrap();
        std::os::unix::fs::symlink(&mine, by_link.join(".claude/worktrees")).unwrap();
        assert_eq!(worktrees::discover("x", &by_link).unwrap(), []);

        let mut t = Tracker::default();
        t.set_claims(Some(claims::Claims::default()));
        t.set_worktrees(scan(&f.repos()));
        let now = SystemTime::now();
        let r = t.resources(&[], &CleanupConfig::default(), now);
        let goes = |p: &Path| {
            r.worktrees
                .iter()
                .any(|w| Path::new(&w.path) == p && w.removable)
        };
        assert!(goes(&maybe_had) && !goes(&new), "known that nobody has it");
        let mut told: Vec<&str> = (r.worktrees.iter())
            .filter(|w| w.abandoned == [worktrees::LOST])
            .map(|w| w.path.rsplit('/').next().unwrap())
            .collect();
        told.sort_unstable();
        assert_eq!(told, ["notes", "pruned"]);
        assert!(r.worktrees.iter().all(|w| !w.path.ends_with("/feat")
            && !w.path.ends_with("/own")
            && !w.path.ends_with("/of-another")));

        let mut live = headroom::tests::quiet();
        live.cwds = vec![busy.join("app")];
        let files = live.open.as_mut().unwrap();
        files.paths.insert(open.join("app"));
        let pass = |live: &dyn Live, dry_run| {
            run_pass_with(
                &f.repos(),
                &CleanupConfig::default(),
                live.cwds().as_deref(),
                &HashMap::new(),
                dry_run,
                now,
                None,
                live,
                &Extras::default(),
            )
        };
        assert!(pass(&live, true).removed.is_empty() && skeleton.is_dir());
        let blind = headroom::tests::Machine {
            open: None,
            ..headroom::tests::quiet()
        };
        pass(&blind, false);
        assert!(skeleton.is_dir(), "what is open is unknown");
        let done = pass(&live, false);
        let removed: Vec<&str> = done.removed.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(removed, [skeleton.to_str().unwrap()], "{:?}", done.errors);
        assert!(!skeleton.exists());
        for d in [&new, &maybe_had, &busy, &open, &own, &of_another, &nested] {
            assert!(d.is_dir(), "{}", d.display());
        }
        assert!(notes.join(".scratch/a.md").exists() && pruned.join(".git").exists());
    }

    #[test]
    fn an_abandoned_worktree_says_that_it_holds_an_ignored_env_file() {
        let f = unlisted(&["env", "both", "gone"]);
        for repo in f.repos().values() {
            std::fs::write(
                Path::new(repo).join(".git/info/exclude"),
                ".claude/\n.env\n",
            )
            .unwrap();
        }
        let old = SystemTime::now() - 5 * DAY;
        let put = |wt: &str, file: &str| {
            let p = f.wt[wt].join(file);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "x").unwrap();
            filetime::set_file_mtime(&p, old.into()).unwrap();
            p
        };
        let env = put("env", "app/.env");
        put("both", "app/.env");
        put("both", "app/new.rs");
        // A tracked file deleted from a folder deep in it.
        let tracked = put("gone", "app/a.rs");
        sh_git(&f.wt["gone"], &["add", "app/a.rs"]);
        sh_git(&f.wt["gone"], &["commit", "-q", "-m", "a"]);
        std::fs::remove_file(&tracked).unwrap();
        std::fs::write(f.wt["gone"].join("app/keep"), "").unwrap();
        std::fs::remove_file(f.wt["gone"].join("app/keep")).unwrap();
        let app = |n: &str| f.wt[n].join("app");
        for wt in f.wt.values() {
            age(wt, 9 * DAY);
        }
        let mut t = Tracker::default();
        let mut look = |n: &str| {
            t.set_claims(Some(claims::Claims::default()));
            t.set_worktrees(scan(&f.repos()));
            let r = t.resources(&[], &CleanupConfig::default(), SystemTime::now());
            let path = f.wt[n].to_string_lossy();
            let w = r.worktrees.iter().find(|w| w.path == path).unwrap();
            w.abandoned.clone()
        };
        assert_eq!(look("env"), [worktrees::LOCAL_FILES]);
        assert_eq!(
            look("both"),
            [worktrees::LOCAL_FILES, "uncommitted changes"]
        );
        assert!(look("gone").is_empty(), "deleted just now");
        filetime::set_file_mtime(app("gone"), old.into()).unwrap();
        assert_eq!(look("gone"), ["uncommitted changes"]);
        std::fs::write(&env, "y").unwrap();
        assert!(look("env").is_empty(), "somebody changed it");
    }

    #[test]
    fn a_sessions_end_leaves_a_worktree_another_session_has() {
        let f = unlisted(&["w"]);
        let wt = f.wt["w"].clone();
        struct By(Option<&'static str>);
        impl Live for By {
            fn cwds(&self) -> Option<Vec<PathBuf>> {
                Some(vec![])
            }
            fn commands(&self) -> Option<Vec<String>> {
                Some(vec![])
            }
            fn snapshot(&self) -> live::Snapshot {
                nobody().snapshot()
            }
            fn claims(&self) -> Option<claims::Claims> {
                Some(claims::Claims {
                    own: [had("w", self.0?)].into(),
                    ..Default::default()
                })
            }
        }
        let end = |live: &dyn Live| {
            run_event_pass(
                &BTreeMap::new(),
                &[("app".into(), f.repo.clone())],
                &CleanupConfig::default(),
                &[events::Event {
                    session_id: "s1".into(),
                    cwd: wt.clone(),
                    cause: events::Cause::Removed,
                    pr: None,
                }],
                live,
                &prs::NoPrs,
                false,
            )
        };
        for live in [By(Some("s2")), By(None)] {
            assert_eq!(end(&live).decisions[0].why, [TAKEN]);
            assert!(wt.is_dir());
        }
        let pass = end(&By(Some("s1")));
        assert!(!wt.exists(), "{:?}", pass.decisions);
    }

    /// From Claude Code's own listing on: a session open in a terminal has its worktrees too.
    #[tokio::test(flavor = "multi_thread")]
    async fn sessions_in_a_terminal_and_former_ids_claim_worktrees() {
        let d = tempfile::tempdir().unwrap();
        let profile = d.path().join(".claude");
        let project = profile.join("projects/-r-app");
        std::fs::create_dir_all(&project).unwrap();
        for id in ["term", "bg", "gone"] {
            std::fs::write(
                project.join(format!("{id}.jsonl")),
                format!(
                    "{{\"type\":\"user\",\"sessionKind\":\"bg\",\
                     \"cwd\":\"/r/app/.claude/worktrees/of-{id}\"}}\n"
                ),
            )
            .unwrap();
        }
        let list = r#"[{"sessionId":"term","kind":"interactive","cwd":"/r/app"},{"sessionId":"bg","id":"abc","cwd":"/r/app"}]"#;
        let mut cli = ClaudeCli::new(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("echo '{list}'"),
        ]);
        cli.config_dir = Some(profile);
        let home = d.path().to_path_buf();
        let claims = tokio::task::spawn_blocking(move || {
            let mut fresh = Fresh::new(&[cli], None);
            fresh.home = Some(home);
            fresh.claims()
        })
        .await
        .unwrap()
        .unwrap();
        let has = |n: &str| claims.has(&Path::new("/r/app/.claude/worktrees").join(n));
        assert!(has("of-term") && has("of-bg") && !has("of-gone"));
    }

    /// `done` only says that a turn ended.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_done_session_counts_as_one_until_it_is_quiet() {
        let d = tempfile::tempdir().unwrap();
        let profile = d.path().join(".claude");
        let project = profile.join("projects/-r-app");
        std::fs::create_dir_all(&project).unwrap();
        let log = project.join("bg.jsonl");
        std::fs::write(&log, "{\"cwd\":\"/r/app/.claude/worktrees/w\"}\n").unwrap();
        std::fs::create_dir_all(profile.join("jobs/abc")).unwrap();
        let job = serde_json::json!({"sessionId": "bg", "state": "done", "cwd": "/r/app",
            "linkScanPath": log, "worktreePath": "/r/app/.claude/worktrees/w"});
        std::fs::write(profile.join("jobs/abc/state.json"), job.to_string()).unwrap();
        let list = r#"[{"sessionId":"bg","id":"abc","state":"done","cwd":"/r/app"}]"#;
        let mut cli = ClaudeCli::new(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("echo '{list}'"),
        ]);
        cli.config_dir = Some(profile);
        let home = d.path().to_path_buf();
        let by = tokio::task::spawn_blocking(move || {
            [Duration::ZERO, DAY].map(|ago| {
                let at = SystemTime::now() - ago;
                filetime::set_file_mtime(&log, at.into()).unwrap();
                let mut fresh = Fresh::new(std::slice::from_ref(&cli), None);
                fresh.home = Some(home.clone());
                let w = Path::new("/r/app/.claude/worktrees/w");
                fresh.claims().unwrap().by(w)
            })
        })
        .await
        .unwrap();
        assert_eq!(by, [claims::By::Session, claims::By::Done]);
    }

    #[test]
    fn a_nested_worktree_pins_its_parent_and_goes_first() {
        let f = tier_fixture(&[]);
        let outer = f.repo.parent().unwrap().join("wt-outer");
        sh_git(
            &f.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "outer",
                outer.to_str().unwrap(),
            ],
        );
        let inner = outer.join("inner");
        sh_git(
            &f.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "inner",
                inner.to_str().unwrap(),
            ],
        );
        // The outer one ignores the inner folder, so only the nesting keeps it.
        std::fs::write(outer.join(".gitignore"), "inner/\n").unwrap();
        sh_git(&outer, &["add", ".gitignore"]);
        sh_git(&outer, &["commit", "-qm", "ignore"]);
        sh_git(&outer, &["push", "-q", "-u", "origin", "HEAD"]);
        age(&outer, 40 * DAY);
        age(&inner, 3 * DAY);
        let mut f = f;
        f.wt.insert("outer", outer.clone());
        f.wt.insert("inner", inner.clone());
        let pass = pass_with_prs(&f, &CleanupConfig::default(), &prs::NoPrs);
        assert_eq!(pass.worktrees[0].worktree.path, inner, "deepest first");
        assert!(by_name(&f, &pass, "outer")
            .keep
            .contains(&"holds another worktree".to_owned()));
        assert!(outer.is_dir());
    }

    #[test]
    fn report_mode_deletes_nothing_and_an_off_cleaner_is_skipped() {
        let f = fixture();
        let report = CleanupConfig {
            mode: CleanupMode::Report,
            ..CleanupConfig::default()
        };
        let pass = pass_with_prs(&f, &report, &prs::NoPrs);
        assert!(pass.removed.is_empty());
        for p in f.wt.values() {
            assert!(p.is_dir());
        }
        let merged = by_name(&f, &pass, "merged");
        assert!(merged.keep.is_empty() && merged.report_only);
        assert!(pass
            .decisions
            .iter()
            .any(|d| d.action == log::Action::WouldRemove && d.cleaner == "worktrees"));
        assert!(describe(&pass, false)
            .iter()
            .any(|l| l.starts_with("would remove") && l.contains("[report mode]")));
        let one = CleanupConfig {
            report_only: vec!["worktrees".into()],
            ..CleanupConfig::default()
        };
        assert!(pass_with_prs(&f, &one, &prs::NoPrs).removed.is_empty());
        let off = CleanupConfig {
            off: vec!["worktrees".into()],
            ..CleanupConfig::default()
        };
        let pass = pass_with_prs(&f, &off, &prs::NoPrs);
        assert!(pass.worktrees.is_empty() && pass.removed.is_empty());
        assert!(f.wt["merged"].is_dir());
    }

    #[test]
    fn a_transcript_naming_a_worktree_keeps_it() {
        let f = tier_fixture(&[]);
        let wt = f.repo.parent().unwrap().join("wt-done");
        sh_git(
            &f.repo,
            &["worktree", "add", "-q", "-b", "done", wt.to_str().unwrap()],
        );
        age(&wt, 3 * DAY);
        struct Wrote(PathBuf);
        impl Live for Wrote {
            fn cwds(&self) -> Option<Vec<PathBuf>> {
                Some(vec![])
            }
            fn commands(&self) -> Option<Vec<String>> {
                Some(vec![])
            }
            fn snapshot(&self) -> live::Snapshot {
                live::Snapshot {
                    processes: Some(vec![]),
                    commands: Some(vec![]),
                    sessions: Some(vec![]),
                    transcripts: Some(vec![live::TranscriptHit {
                        session_id: "s9".into(),
                        project_dir: "-elsewhere".into(),
                        cwds: Some(vec![self.0.join("src")]),
                        written: SystemTime::now(),
                    }]),
                }
            }
        }
        let pass = run_pass(
            &f.repos(),
            &CleanupConfig::default(),
            Some(&[]),
            &HashMap::new(),
            false,
            SystemTime::now(),
            None,
            &Wrote(wt.clone()),
        );
        assert!(wt.is_dir());
        assert!(pass.worktrees[0].keep[0].starts_with("a session wrote to its transcript"));
    }

    /// A machine whose sessions a test lists; nothing else runs.
    struct Listed(Vec<SessionInfo>);

    impl Live for Listed {
        fn cwds(&self) -> Option<Vec<PathBuf>> {
            Some(session_cwds(&self.0))
        }
        fn commands(&self) -> Option<Vec<String>> {
            Some(vec![])
        }
        fn snapshot(&self) -> live::Snapshot {
            live::Snapshot {
                processes: Some(vec![]),
                commands: Some(vec![]),
                sessions: Some(self.0.clone()),
                transcripts: Some(vec![]),
            }
        }
    }

    #[test]
    fn an_event_removes_a_merged_worktree_at_once_unless_its_session_still_needs_it() {
        let f = fixture();
        let wt = f.wt["fresh"].clone();
        let session = |state, pinned| SessionInfo {
            session_id: "s1".into(),
            name: "fresh".into(),
            cwd: wt.to_string_lossy().into_owned(),
            state,
            pinned,
            ..SessionInfo::default()
        };
        let ev = events::Event {
            session_id: "s1".into(),
            cwd: wt.clone(),
            cause: events::Cause::PrMerged,
            pr: Some(12),
        };
        let policy = CleanupConfig::default();
        // Working again, or pinned: kept (and a scheduled pass would keep it too: it is fresh).
        for s in [
            session(crate::fleet::proto::SessionState::Working, false),
            session(crate::fleet::proto::SessionState::Done, true),
        ] {
            let pass = run_event_pass(
                &f.repos(),
                &[],
                &policy,
                std::slice::from_ref(&ev),
                &Listed(vec![s]),
                &prs::NoPrs,
                false,
            );
            assert!(wt.is_dir() && pass.removed.is_empty());
            assert_eq!(pass.decisions[0].action, log::Action::Kept);
        }
        // Another session in it: kept.
        let mut other = session(crate::fleet::proto::SessionState::Done, false);
        other.session_id = "s2".into();
        let pass = run_event_pass(
            &f.repos(),
            &[],
            &policy,
            std::slice::from_ref(&ev),
            &Listed(vec![other]),
            &prs::NoPrs,
            false,
        );
        assert!(wt.is_dir() && pass.removed.is_empty());
        // An unmerged worktree waits for its idle limit.
        let unpushed = events::Event {
            cwd: f.wt["unpushed"].clone(),
            ..ev.clone()
        };
        let pass = run_event_pass(
            &f.repos(),
            &[],
            &policy,
            &[unpushed],
            &Listed(vec![]),
            &prs::NoPrs,
            false,
        );
        assert!(f.wt["unpushed"].is_dir() && pass.removed.is_empty());
        // Done and quiet: gone at once, without the 24 h idle wait; the session gets a note.
        let pass = run_event_pass(
            &f.repos(),
            &[],
            &policy,
            std::slice::from_ref(&ev),
            &Listed(vec![session(
                crate::fleet::proto::SessionState::Done,
                false,
            )]),
            &prs::NoPrs,
            false,
        );
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert!(!wt.exists());
        assert_eq!(
            pass.notes,
            [(
                "s1".to_owned(),
                "worktree removed (PR #12 merged)".to_owned()
            )]
        );
        let mut t = Tracker::default();
        for (id, n) in pass.notes {
            t.note(&id, n);
        }
        let mut rows = vec![session(crate::fleet::proto::SessionState::Done, false)];
        t.decorate(&mut rows);
        assert_eq!(
            rows[0].cleaned.as_deref(),
            Some("worktree removed (PR #12 merged)")
        );
    }

    #[test]
    fn no_project_folders_are_sized_on_their_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("pooltime-sessions");
        let dir = folders::create(&root, "sketch", "default", SystemTime::now()).unwrap();
        std::fs::write(dir.join("a.txt"), vec![0u8; 10_000]).unwrap();
        let mut t = Tracker::default();
        t.set_sessions_root(Some(root.clone()));
        t.set_folder_sizes(HashMap::from([(dir.clone(), 12_288)]));
        let mut rows = vec![
            SessionInfo {
                session_id: "s1".into(),
                cwd: dir.join("sub").to_string_lossy().into_owned(),
                ..SessionInfo::default()
            },
            SessionInfo {
                session_id: "s2".into(),
                cwd: "/r/app".into(),
                ..SessionInfo::default()
            },
        ];
        t.decorate(&mut rows);
        assert_eq!(rows[0].folder_bytes, Some(12_288));
        assert_eq!(rows[1].folder_bytes, None);
    }

    #[test]
    fn the_last_look_before_a_delete_rescans_the_transcripts() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("projects").join("-w");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("s1.jsonl"), "{\"cwd\":\"/w/a\"}\n").unwrap();
        let mut cli = ClaudeCli::new(vec!["true".into()]);
        cli.config_dir = Some(tmp.path().to_path_buf());
        // Multi-threaded: `Fresh` blocks on its handle, which a current-thread runtime never
        // drives.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let _in = rt.enter();
        let f = Fresh::new(&[cli], None);
        assert_eq!(f.transcripts(false).unwrap().len(), 1);
        // A session starts writing here after the pass's scan.
        std::fs::write(proj.join("s2.jsonl"), "{\"cwd\":\"/w/b\"}\n").unwrap();
        assert_eq!(
            f.transcripts(false).unwrap().len(),
            1,
            "the pass reuses its scan"
        );
        let last = f.last_look();
        let hits = last.transcripts.unwrap();
        assert_eq!(hits.len(), 2, "the last look does not");
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_working_folder_that_says_nothing_is_not_listed() {
        let text = "p12\ncadb\nfcwd\nn/w/a\np13\nczsh\nfcwd\nn/w/b\n";
        let of = |elsewhere: &[u32]| cwds_in(text, &elsewhere.iter().copied().collect());
        assert_eq!(of(&[12]), [(13, PathBuf::from("/w/b"))]);
        assert_eq!(of(&[]).len(), 2);
    }

    #[test]
    fn claude_codes_own_processes_are_told_from_what_it_runs() {
        let own = [
            "claude bg-spare --bg-spare /tmp/cc-daemon-501/a/spare/b.sock",
            "/home/user/.local/bin/claude --resume",
            "/home/user/.local/share/claude/versions/2.1.0 --bg-pty-host x",
        ];
        let others = [
            "/bin/zsh -c source /home/user/.claude/shell-snapshots/snapshot-zsh-1.sh",
            "node /home/user/claude/server.js",
            "vim claude",
            "claude-helper",
        ];
        let all = own.iter().chain(&others).enumerate();
        let all: Vec<(u32, String)> = all.map(|(i, c)| (i as u32 + 1, c.to_string())).collect();
        let at = |pid: u32| (pid, PathBuf::from(format!("/w/{pid}")));
        // 99 started after the command lines were read.
        let left = others_of(all, vec![at(1), at(4), at(99)]);
        assert_eq!(left.commands, others);
        assert_eq!(left.cwds, [PathBuf::from("/w/4"), PathBuf::from("/w/99")]);
    }

    #[test]
    fn the_programs_that_run_now_can_be_listed() {
        let now = other_processes().unwrap();
        let own = std::env::current_dir().unwrap();
        assert!(probe_ok(&now.cwds, &own) && !now.commands.is_empty());
    }

    #[test]
    fn the_probe_must_list_the_agents_own_folder() {
        let own = std::env::current_dir().unwrap();
        assert!(probe_ok(&[PathBuf::from("/x"), own.clone()], &own));
        assert!(!probe_ok(&[PathBuf::from("/x")], &own));
        assert!(!probe_ok(&[], &own));
    }
}
