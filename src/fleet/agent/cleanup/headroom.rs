//! Keeps part of the disk free (`[cleanup] keep_free_percent`, half by default): once less is
//! free, builds and caches that nothing wrote to for `old_days` go, then those older than a day,
//! until enough is free again. Only what its tool makes again by itself, always a whole entry,
//! nothing its tool downloaded in the last month ([`FETCHED_KEPT`]), and nothing a process has open, a tool may be filling, or a session's worktree uses. It never
//! holds sessions or builds back: when nothing old is left, the disk stays as full as it is.
//!
//! Also measures what takes the space ([`measure`]).

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use super::open_files::OpenFiles;
use super::worktrees::{self, Worktree};
use super::{check_cache_dir, live, CacheTool, Live, PassReport};
use crate::fleet::agent::config::{CleanupConfig, CleanupMode};
use crate::fleet::agent::resources::dir_size;
use crate::fleet::proto::{Cleanup, DiskUse};

/// Nothing younger than this ever goes for the sake of free space.
pub const NEWEST_KEPT: Duration = Duration::from_secs(86_400);

/// How long downloads and toolchains stay that nothing wrote to: fetching them again takes a
/// while, and most tools don't leave a trace when they only read them.
pub const FETCHED_KEPT: Duration = Duration::from_secs(30 * 86_400);

/// `keep_free_percent` counts up to this.
const MAX_PERCENT: u64 = 90;

/// A folder on its way out is renamed to this and a number first, so its tool finds it whole or
/// not at all.
const ASIDE: &str = ".pooltime-old-";

/// `(free, total)` bytes of the volume holding the home folder.
pub type Disk = (u64, u64);

/// How many bytes are missing until `percent` of the disk is free; 0 when enough is.
pub fn missing((free, total): Disk, percent: u64) -> u64 {
    (total / 100)
        .saturating_mul(percent.min(MAX_PERCENT))
        .saturating_sub(free)
}

/// What must be true for an entry to go, besides its age and nothing having it open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Guard {
    None,
    /// None of the tool's programs runs.
    Tool(CacheTool),
    /// No command line names this Gradle version.
    Gradle(String),
    /// Homebrew isn't running.
    Brew,
    /// Neither Xcode nor a `swift` command is running.
    Swift,
    /// Yarn isn't running.
    Yarn,
    /// The process is gone.
    Pid(u32),
}

/// One entry of a cache: a file, or a folder that goes as a whole.
#[derive(Clone, Debug)]
pub(super) struct Unit {
    pub path: PathBuf,
    /// The cache it is in, which the log names.
    pub cache: PathBuf,
    pub guard: Guard,
}

/// The real folder at `home`/`rel`, when it is a plain folder.
pub(super) fn cache_dir(home: &Path, rel: &str) -> Option<PathBuf> {
    let dir = home.join(rel);
    check_cache_dir(&dir, Some(home)).ok()?;
    dir.canonicalize().ok()
}

/// The names in `dir`, folders or plain files only (never links).
pub(super) fn children(dir: &Path, folders: bool) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| {
            e.file_type()
                .is_ok_and(|t| if folders { t.is_dir() } else { t.is_file() })
        })
        .filter_map(|e| Some((e.file_name().to_str()?.to_owned(), e.path())))
        .collect()
}

/// An entry of Gradle's build cache: one file named by its key's 32 hex digits, written once.
fn build_cache_entry(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `dir` is Gradle's build cache, whose entries are single files that never change: one
/// that goes while Gradle runs is only a cache miss.
pub fn is_build_cache(dir: &Path) -> bool {
    dir.ends_with(".gradle/caches/build-cache-1")
}

/// Everything that may go once it is old.
fn units(home: &Path) -> Vec<Unit> {
    let mut out = Vec::new();
    let mut add = |cache: &Path, path: PathBuf, guard: Guard| {
        out.push(Unit {
            path,
            cache: cache.to_path_buf(),
            guard,
        });
    };
    if let Some(dir) = cache_dir(home, ".gradle/caches/build-cache-1") {
        for (name, path) in children(&dir, false) {
            if build_cache_entry(&name) {
                add(&dir, path, Guard::None);
            }
        }
    }
    // What one Gradle version unpacked and compiled. Every build with it writes there.
    if let Some(dir) = cache_dir(home, ".gradle/caches") {
        for (name, path) in children(&dir, true) {
            if name.starts_with(|c: char| c.is_ascii_digit()) && name.contains('.') {
                add(&dir, path, Guard::Gradle(name));
            }
        }
    }
    if let Some(dir) = cache_dir(home, "Library/Developer/Xcode/DerivedData") {
        for (name, path) in children(&dir, true) {
            if !name.starts_with('.') {
                add(&dir, path, Guard::Tool(CacheTool::Xcode));
            }
        }
    }
    if let Some(dir) = cache_dir(home, "Library/Caches/Homebrew/downloads") {
        for (_, path) in children(&dir, false) {
            add(&dir, path, Guard::Brew);
        }
    }
    out
}

/// Where the packages lie that SwiftPM fetched. Projects have copies of their own.
const SWIFTPM: [&str; 2] = [
    "Library/Caches/org.swift.swiftpm",
    ".cache/org.swift.swiftpm",
];
/// The cache of Yarn 1, a folder per version of its layout (`v6`). Projects have copies.
const YARN: [&str; 2] = ["Library/Caches/Yarn", ".cache/yarn"];

/// What tools downloaded and fetch again by themselves, which goes after [`FETCHED_KEPT`]. Not
/// what programs run from: one that `npx` installed may have none of its files open, and a title of
/// its own instead of a command line.
fn downloads(home: &Path) -> Vec<Unit> {
    let mut out = Vec::new();
    let mut add = |rel: &str, folders: bool, fits: fn(&str) -> bool, guard: Guard| {
        let Some(dir) = cache_dir(home, rel) else {
            return;
        };
        for (name, path) in children(&dir, folders) {
            if fits(&name) {
                out.push(Unit {
                    path,
                    cache: dir.clone(),
                    guard: guard.clone(),
                });
            }
        }
    };
    let any = |name: &str| !name.starts_with('.');
    for swiftpm in SWIFTPM {
        add(&format!("{swiftpm}/repositories"), true, any, Guard::Swift);
        // An archive is a file; one unpacked is a folder.
        for folders in [false, true] {
            add(&format!("{swiftpm}/artifacts"), folders, any, Guard::Swift);
        }
    }
    let version = |name: &str| {
        name.strip_prefix('v')
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
    };
    for yarn in YARN {
        add(yarn, true, version, Guard::Yarn);
    }
    out
}

/// When `path` or anything in it was last written (links not followed), if that is at least
/// `age` ago. `None` when it is more recent (found out from the top down, so a folder in use is
/// not walked whole) or some of it can't be read. A time in the future is recent.
pub(super) fn last_write(path: &Path, now: SystemTime, age: Duration) -> Option<SystemTime> {
    let old = |m: &std::fs::Metadata| m.modified().ok().filter(|t| older_than(*t, now, age));
    let meta = std::fs::symlink_metadata(path).ok()?;
    let mut newest = old(&meta)?;
    let mut dirs = VecDeque::new();
    if meta.is_dir() {
        dirs.push_back(path.to_path_buf());
    }
    while let Some(dir) = dirs.pop_front() {
        for e in std::fs::read_dir(&dir).ok()? {
            let e = e.ok()?;
            let meta = std::fs::symlink_metadata(e.path()).ok()?;
            newest = newest.max(old(&meta)?);
            if meta.is_dir() {
                dirs.push_back(e.path());
            }
        }
    }
    Some(newest)
}

fn older_than(written: SystemTime, now: SystemTime, age: Duration) -> bool {
    now.duration_since(written).is_ok_and(|d| d >= age)
}

/// A process has `path`, or something in it, open.
pub(super) fn is_open(path: &Path, open: &OpenFiles) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => {
            open.ids.contains(&(m.dev(), m.ino())) || open.paths.iter().any(|p| p.starts_with(path))
        }
        Ok(m) => open.ids.contains(&(m.dev(), m.ino())) || open.paths.contains(path),
        Err(_) => true,
    }
}

fn brew_runs(cmd: &str) -> bool {
    ["/brew.sh", "/brew.rb", "/bin/brew"]
        .iter()
        .any(|b| cmd.contains(b))
}

fn swift_runs(cmd: &str) -> bool {
    let program = super::argv0(cmd);
    let name = program.rsplit('/').next().unwrap_or(program);
    // `swift build`, `swift-package`, an editor's `sourcekit-lsp`, …
    name == "swift"
        || ["swift-", "sourcekit"].iter().any(|s| name.starts_with(s))
        || CacheTool::Xcode.runs_in(cmd)
}

/// Yarn is a script that `node` runs, by its path or a link's: `yarn`, `yarn.js`, a project's own
/// `yarn-1.22.22.cjs`.
fn yarn_runs(cmd: &str) -> bool {
    let script = |n: &str| [".js", ".cjs", ".mjs"].iter().any(|e| n.ends_with(e));
    cmd.split_whitespace()
        .filter_map(|w| w.rsplit('/').next())
        .any(|n| matches!(n, "yarn" | "yarnpkg") || n.starts_with("yarn") && script(n))
}

/// Why an entry stays although it is old.
fn blocked(unit: &Unit, cmds: &[String], open: &OpenFiles) -> bool {
    let guarded = match &unit.guard {
        Guard::None => false,
        Guard::Tool(t) => cmds.iter().any(|c| t.runs_in(c)),
        Guard::Gradle(v) => cmds.iter().any(|c| c.contains(v.as_str())),
        Guard::Brew => cmds.iter().any(|c| brew_runs(c)),
        Guard::Swift => cmds.iter().any(|c| swift_runs(c)),
        Guard::Yarn => cmds.iter().any(|c| yarn_runs(c)),
        Guard::Pid(p) => live::pid_alive(*p),
    };
    // A file by its name alone: a command may spell the way to it otherwise (`/tmp`, `$TMPDIR`).
    let name = (unit.path.file_name().and_then(|n| n.to_str())).filter(|_| !unit.path.is_dir());
    let named = |c: &String| match name {
        Some(n) => c.contains(n),
        None => live::mentions(c, &unit.path),
    };
    guarded || is_open(&unit.path, open) || cmds.iter().any(named)
}

/// Delete a folder as a whole: out of its tool's sight first.
fn remove_folder(path: &Path) -> std::io::Result<()> {
    static N: AtomicU32 = AtomicU32::new(0);
    let aside = path.with_file_name(format!(
        "{ASIDE}{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::rename(path, &aside)?;
    std::fs::remove_dir_all(&aside)
}

/// Finish what an agent that was stopped in the middle left set aside.
pub fn finish_left(home: &Path) {
    let swiftpm = SWIFTPM
        .iter()
        .flat_map(|s| ["repositories", "artifacts"].map(|d| format!("{s}/{d}")));
    let others = [
        ".gradle/caches",
        "Library/Developer/Xcode/DerivedData",
        super::leftovers::KONAN,
    ];
    let others = others.iter().chain(&YARN).map(|r| (*r).to_owned());
    for rel in others.chain(swiftpm) {
        let Some(dir) = cache_dir(home, &rel) else {
            continue;
        };
        for (name, path) in children(&dir, true) {
            if name.starts_with(ASIDE) {
                if let Err(e) = std::fs::remove_dir_all(&path) {
                    tracing::warn!(path = %path.display(), "cleanup: {e}");
                }
            }
        }
    }
}

/// What a trim of one cache came to.
#[derive(Default)]
struct Sum {
    count: usize,
    bytes: u64,
}

/// Delete `go`, oldest first, until `want` bytes went, none written to within `age`. One line per
/// cache.
#[allow(clippy::too_many_arguments)]
pub(super) fn trim_units(
    mut go: Vec<(SystemTime, Unit)>,
    want: u64,
    age: Duration,
    why: &str,
    dry_run: bool,
    now: SystemTime,
    live: &dyn Live,
    report: &mut PassReport,
) -> (Vec<Cleanup>, HashSet<PathBuf>) {
    let mut gone = HashSet::new();
    if go.is_empty() || want == 0 {
        return (Vec::new(), gone);
    }
    go.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.path.cmp(&b.1.path)));
    let look = || Some((live.commands()?, live.open()?));
    let Some(mut seen) = look() else {
        report
            .skipped
            .push("old caches: what runs or has files open is unknown".into());
        return (Vec::new(), gone);
    };
    let mut sums: BTreeMap<PathBuf, Sum> = BTreeMap::new();
    let mut freed = 0u64;
    for (written, unit) in go {
        if freed >= want {
            break;
        }
        let folder = unit.path.is_dir();
        let bytes = dir_size(&unit.path);
        if last_write(&unit.path, now, age) != Some(written) {
            continue;
        }
        if folder && !dry_run {
            // The walks took a while: what runs now, with nothing slow before the rename.
            match look() {
                Some(s) => seen = s,
                None => break,
            }
        }
        if blocked(&unit, &seen.0, &seen.1) {
            continue;
        }
        if !dry_run {
            let done = if folder {
                remove_folder(&unit.path)
            } else {
                super::keeping_time(unit.path.parent(), || std::fs::remove_file(&unit.path))
            };
            if let Err(e) = done {
                report
                    .errors
                    .push(format!("cache entry {}: {e}", unit.path.display()));
                continue;
            }
        }
        freed = freed.saturating_add(bytes);
        let s = sums.entry(unit.cache).or_default();
        s.count += 1;
        s.bytes += bytes;
        gone.insert(unit.path);
    }
    let out = sums
        .into_iter()
        .map(|(cache, s)| Cleanup {
            at: crate::util::now_ms(),
            path: cache.to_string_lossy().into_owned(),
            bytes: s.bytes,
            reason: format!("{} {why}", entries(s.count)),
        })
        .collect();
    (out, gone)
}

fn entries(n: usize) -> String {
    match n {
        1 => "1 entry".into(),
        n => format!("{n} entries"),
    }
}

/// Gradle's build cache is over its cap and a Gradle runs, as on a busy machine one always does:
/// its oldest entries go all the same, but for the last day's. `None` when it is under its cap.
pub fn trim_build_cache(
    dir: &Path,
    max_bytes: u64,
    dry_run: bool,
    now: SystemTime,
    live: &dyn Live,
    report: &mut PassReport,
) -> Option<Cleanup> {
    let dir = dir.canonicalize().ok()?;
    let all: Vec<(SystemTime, u64, PathBuf)> = children(&dir, false)
        .into_iter()
        .filter(|(name, _)| build_cache_entry(name))
        .filter_map(|(_, path)| {
            let m = std::fs::symlink_metadata(&path).ok()?;
            Some((m.modified().ok()?, m.blocks() * 512, path))
        })
        .collect();
    let over = all
        .iter()
        .map(|(_, b, _)| b)
        .sum::<u64>()
        .checked_sub(max_bytes)?;
    let go = all
        .into_iter()
        .filter(|(t, _, _)| older_than(*t, now, NEWEST_KEPT))
        .map(|(t, _, path)| {
            let unit = Unit {
                path,
                cache: dir.clone(),
                guard: Guard::None,
            };
            (t, unit)
        })
        .collect();
    let why = format!("over {}", crate::util::human_bytes(max_bytes, false));
    trim_units(go, over, NEWEST_KEPT, &why, dry_run, now, live, report)
        .0
        .pop()
}

/// What [`run`] works with.
pub struct Setup<'a> {
    pub home: Option<&'a Path>,
    /// The worktrees that stay, whose build output may still go.
    pub worktrees: &'a [Worktree],
    pub live: &'a dyn Live,
    pub now: SystemTime,
    pub dry_run: bool,
}

/// Free space until `keep_free_percent` of the disk is free, or nothing old is left.
pub fn run(policy: &CleanupConfig, disk: Disk, cx: &Setup<'_>, report: &mut PassReport) {
    let mut want = missing(disk, policy.keep_free_percent);
    if want == 0 {
        return;
    }
    let caches = policy.mode_of("caches");
    let builds = policy.mode_of("build-output");
    let old = Duration::from_secs(policy.old_days.max(1).saturating_mul(86_400));
    let fetched = FETCHED_KEPT.max(old);
    let mut ages = vec![old];
    if old > NEWEST_KEPT {
        ages.push(NEWEST_KEPT);
    }
    let mut units: Vec<(SystemTime, Unit)> = match cx.home {
        Some(home) if policy.builtin_caches && caches != CleanupMode::Off => {
            // A cache with a cap of its own keeps to that, and so does what holds one.
            let own: Vec<PathBuf> = policy
                .caches
                .iter()
                .filter_map(|c| super::expand(&c.path, cx.home).canonicalize().ok())
                .collect();
            let all = units(home).into_iter().map(|u| (u, NEWEST_KEPT));
            all.chain(downloads(home).into_iter().map(|u| (u, fetched)))
                .filter(|(u, _)| {
                    !own.iter()
                        .any(|o| u.path.starts_with(o) || o.starts_with(&u.path))
                })
                .filter_map(|(u, least)| Some((last_write(&u.path, cx.now, least)?, u)))
                .collect()
        }
        _ => Vec::new(),
    };
    let mut seen: HashSet<PathBuf> = report.builds.iter().map(|b| (&b.path).into()).collect();
    for age in ages {
        let days = age.as_secs() / 86_400;
        let dry = cx.dry_run || caches == CleanupMode::Report;
        let go = units
            .iter()
            .filter(|(t, _)| older_than(*t, cx.now, age))
            .cloned()
            .collect();
        let why = format!("not written to for {}", days_label(days));
        let (done, gone) = trim_units(go, want, NEWEST_KEPT, &why, dry, cx.now, cx.live, report);
        units.retain(|(_, u)| !gone.contains(&u.path));
        for c in done {
            // What a cleaner in report mode only lists frees nothing.
            if !dry || cx.dry_run {
                want = want.saturating_sub(c.bytes);
            }
            if !dry {
                tracing::info!(path = %c.path, bytes = c.bytes, reason = %c.reason, "trimmed cache");
                report.removed.push(c.clone());
            }
            report.old_caches.push(c);
        }
        if policy.build_output && builds != CleanupMode::Off {
            let dry = cx.dry_run || builds == CleanupMode::Report;
            for wt in cx.worktrees.iter().filter(|w| same_disk(&w.path, cx.home)) {
                if want == 0 {
                    return;
                }
                let freed = old_builds(wt, age, dry, cx, &mut seen, report);
                if !dry || cx.dry_run {
                    want = want.saturating_sub(freed);
                }
            }
        }
        if want == 0 {
            return;
        }
    }
}

/// `path` is on the volume that holds the home folder, whose space this is about.
fn same_disk(path: &Path, home: Option<&Path>) -> bool {
    let dev = |p: &Path| std::fs::metadata(p).ok().map(|m| m.dev());
    home.and_then(dev)
        .is_some_and(|home| dev(path) == Some(home))
}

fn days_label(days: u64) -> String {
    match days {
        1 => "a day".into(),
        n => format!("{n} days"),
    }
}

/// Delete the build output of `wt` that nothing wrote to for `age`, merged or not, unless a
/// session or process uses the worktree. The bytes it freed.
fn old_builds(
    wt: &Worktree,
    age: Duration,
    dry_run: bool,
    cx: &Setup<'_>,
    seen: &mut HashSet<PathBuf>,
    report: &mut PassReport,
) -> u64 {
    if !wt.has_git || (wt.locked && !worktrees::stale_lock(wt)) {
        return 0;
    }
    let old = |d: &Path| last_write(d, cx.now, age).is_some();
    let dirs: Vec<PathBuf> = super::build_dirs(&wt.path)
        .into_iter()
        .filter(|d| !seen.contains(d) && old(d))
        .collect();
    let mut freed = 0u64;
    for dir in dirs {
        if !super::is_build_dir(&wt.path, &dir) || !old(&dir) {
            continue;
        }
        if worktrees::holds_own(&wt.path, &wt.repo_path, &dir).is_some() {
            continue;
        }
        // Again for each: the one before may have taken minutes.
        let snap = if dry_run {
            cx.live.snapshot()
        } else {
            cx.live.last_look()
        };
        if snap.why_live(&wt.path, None, cx.now).is_some() {
            break;
        }
        let Some(open) = cx.live.open() else { break };
        let real = dir.canonicalize().unwrap_or_else(|_| dir.clone());
        if is_open(&real, &open) {
            continue;
        }
        let bytes = if dry_run {
            dir_size(&dir)
        } else {
            match super::remove_counting(&dir) {
                Ok(n) => n,
                Err(e) => {
                    report
                        .errors
                        .push(format!("build output {}: {e}", dir.display()));
                    continue;
                }
            }
        };
        freed = freed.saturating_add(bytes);
        let c = Cleanup {
            at: crate::util::now_ms(),
            path: dir.to_string_lossy().into_owned(),
            bytes,
            reason: format!(
                "build output not written to for {}",
                days_label(age.as_secs() / 86_400)
            ),
        };
        if !dry_run {
            tracing::info!(path = %c.path, bytes = c.bytes, reason = %c.reason, "removed build output");
            report.removed.push(c.clone());
        }
        seen.insert(dir);
        report.builds.push(c);
    }
    freed
}

/// What is measured for the report: a name, folders below the home folder, and whether the
/// cleanup trims it by itself.
const MEASURED: &[(&str, &[&str], bool)] = &[
    (
        "Gradle",
        &[".gradle/caches", ".gradle/daemon", ".gradle/wrapper"],
        true,
    ),
    (
        "Xcode builds",
        &["Library/Developer/Xcode/DerivedData"],
        true,
    ),
    ("Homebrew downloads", &["Library/Caches/Homebrew"], true),
    ("Android emulators", &[".android/avd"], false),
    (
        "Android SDK",
        &["Library/Android/sdk", "Android/Sdk"],
        false,
    ),
    (
        "iOS simulators",
        &["Library/Developer/CoreSimulator"],
        false,
    ),
    (
        "Xcode device support",
        &["Library/Developer/Xcode/iOS DeviceSupport"],
        false,
    ),
    ("Kotlin/Native", &[".konan"], true),
    ("Rust", &[".cargo", ".rustup"], false),
    (
        "Node",
        &[".npm", ".bun/install/cache", "Library/pnpm"],
        false,
    ),
    (
        "Swift packages",
        &["Library/Caches/org.swift.swiftpm"],
        true,
    ),
    ("pooltime", &[".pooltime"], false),
];

/// The sizes of the folders builds and tools fill under `home`, of the worktrees in `repos` and
/// of the conversations in `profiles`, largest first; those of nothing are left out. Slow: it
/// walks them all.
pub fn measure(
    home: &Path,
    repos: &[PathBuf],
    profiles: &[PathBuf],
    policy: &CleanupConfig,
) -> Vec<DiskUse> {
    // Nothing is trimmed by itself where its cleaner is off or only reports.
    let cleans = |id: &str| policy.enabled && policy.mode_of(id) == CleanupMode::On;
    let caps: Vec<PathBuf> = super::effective_caches(policy, Some(home))
        .iter()
        .map(|(c, _)| super::expand(&c.path, Some(home)))
        .collect();
    // By a cap of its own, or below the free space this pass keeps.
    let trims = |rels: &[&str]| {
        cleans("caches")
            && (policy.builtin_caches
                && (policy.keep_free_percent > 0 || rels.contains(&super::leftovers::KONAN))
                || rels
                    .iter()
                    .any(|r| caps.iter().any(|c| c.starts_with(home.join(r)))))
    };
    let sum = |dirs: Vec<PathBuf>| -> u64 {
        dirs.iter()
            .filter(|p| p.is_dir())
            .map(|p| dir_size(p))
            .sum()
    };
    let inside = |dirs: &[PathBuf], rel: &str| dirs.iter().map(|d| d.join(rel)).collect();
    let mut out: Vec<DiskUse> = MEASURED
        .iter()
        .map(|(name, rels, trimmed)| DiskUse {
            name: (*name).into(),
            bytes: sum(rels.iter().map(|r| home.join(r)).collect()),
            trimmed: *trimmed && trims(rels),
        })
        .collect();
    out.push(DiskUse {
        name: "Worktrees".into(),
        bytes: sum(inside(repos, ".claude/worktrees")),
        // Their builds go even where the worktrees themselves stay.
        trimmed: cleans("worktrees") || policy.build_output && cleans("build-output"),
    });
    out.push(DiskUse {
        name: "Claude Code conversations".into(),
        bytes: sum(inside(profiles, "projects")),
        trimmed: cleans(super::conversations::ID),
    });
    out.retain(|u| u.bytes > 0);
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    out
}

#[cfg(test)]
pub(super) mod tests;
