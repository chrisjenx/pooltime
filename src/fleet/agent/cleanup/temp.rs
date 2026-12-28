//! Old leftovers in the system's temporary folders: `/tmp`, and on macOS this user's own
//! `$TMPDIR` too. An entry directly in one goes only as a whole, and only when everything in it
//! is this user's, unchanged for `temp_days` (and unread, as far as the volume keeps read times),
//! and used by nothing: not open in (or the working folder of) a process of this user, not named
//! on any command line, not a session's folder. Sockets, pipes, lock files, mount points, disk
//! images and git checkouts anywhere inside keep it (a repository with no remote only makes it
//! wait longer, `temp_repo_days`), and so do names that belong to running services. Whatever
//! can't be told keeps it too.
//!
//! Nothing is deleted where it lies. A checked entry is first moved into a private folder next
//! to it ([`ASIDE`]), where no path leads any more; then the machine is sampled again and the
//! entry looked at again, and it is deleted from there or put back. So what is deleted is what
//! was checked, even if something swapped it or opened it meanwhile. All of it works through
//! folder handles and never follows a link.

use std::collections::{BTreeMap, HashSet};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(any(target_os = "linux", test))]
use anyhow::Context;
use rustix::fs::{AtFlags, FileType, FlockOperation, Mode, OFlags, RenameFlags, Stat};

use super::live::{self, Snapshot};
use super::log::{Action, Decision};
#[cfg(any(target_os = "linux", test))]
use super::open_files;
use super::open_files::{timed, Id, OpenFiles};
use super::registry::{Candidate, Cleaner, Outcome, Pass};
use super::CacheTool;
use crate::fleet::agent::config::{AgentConfig, CleanupMode};
use crate::util::human_bytes;

pub const ID: &str = "temp-folders";

/// The folder entries are moved into before they are deleted: `<ASIDE><pid>-<random>`, in the
/// folder they came from. The pass that made it holds it locked (`flock`), so one nobody holds
/// was left by a pass that died, or by an agent that restarted itself (its process id stays).
pub const ASIDE: &str = ".pooltime-cleanup-";

/// What an entry set aside is called once its deletion began (`<DOOMED><random>`): what is left of
/// one that was interrupted is no longer the entry, so it is never put back.
pub const DOOMED: &str = ".pooltime-cleanup-deleting-";

/// Entries moved aside at a time: each batch samples the machine twice.
const BATCH: usize = 1000;
/// And files and folders in them, so that settling one batch stays short.
const BATCH_NODES: u64 = 50_000;
/// How much longer than its time a pass may take to settle what it already moved aside (putting
/// an entry back stamps it, so it would count as changed).
const SETTLE: Duration = Duration::from_secs(30);
/// Folders inside folders; each level holds a folder handle open.
const MAX_DEPTH: usize = 64;

const LATER: &str = "out of time: left for a later pass";

/// Names (lowercase) starting like this belong to services and tools that may be running and
/// come back to them by name.
const SERVICE_NAMES: [&str; 24] = [
    "pooltime",
    "claude",
    "cc-",
    "ssh-",
    "sshd",
    "tmux-",
    "com.apple.",
    "launch-",
    "launchd",
    "temporaryitems",
    "systemd-",
    "snap",
    "dbus-",
    "gpg-",
    "docker",
    "vscode-",
    "hsperfdata",
    "android-",
    "avd",
    "emulator",
    "qemu",
    "coresimulator",
    "simulator",
    "simctl",
];
/// The same, for Gradle and Kotlin: only while one of their daemons runs, since what dead
/// daemons leave is much of what there is to clean.
const GRADLE_NAMES: [&str; 3] = ["gradle", "kotlin", "native_compiler"];

/// Package managers' pinned versions, which only look like lock files.
const MANIFESTS: [&str; 14] = [
    "bun.lock",
    "cargo.lock",
    "composer.lock",
    "deno.lock",
    "flake.lock",
    "gemfile.lock",
    "mix.lock",
    "package.lock",
    "pdm.lock",
    "pipfile.lock",
    "podfile.lock",
    "poetry.lock",
    "uv.lock",
    "yarn.lock",
];

/// The system's temporary folders for `uid`, resolved. Taken from the system, never from
/// `$TMPDIR` in the environment: that may name any folder. None for root, whose entries there
/// are mostly system services'.
pub fn system_roots(uid: u32) -> Vec<PathBuf> {
    if uid == 0 {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    let own = darwin_user_temp_dir();
    #[cfg(not(target_os = "macos"))]
    let own: Option<PathBuf> = None;
    let known = ["/tmp", "/private/tmp", "/private/var/folders"];
    own.into_iter()
        .chain([PathBuf::from("/tmp")])
        .filter_map(|p| p.canonicalize().ok())
        .filter(|p| known.iter().any(|k| p.starts_with(k)))
        .collect()
}

/// What `$TMPDIR` is for this user's sessions, asked from the system.
#[cfg(target_os = "macos")]
fn darwin_user_temp_dir() -> Option<PathBuf> {
    let mut buf = vec![0u8; 1024];
    // SAFETY: `buf` is writable for the length given; confstr writes at most that much.
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if n == 0 || n > buf.len() {
        return None;
    }
    let s = CStr::from_bytes_until_nul(&buf).ok()?;
    Some(PathBuf::from(OsStr::from_bytes(s.to_bytes())))
}

/// How a pass cleans the temporary folders ([`setup`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    pub mode: CleanupMode,
    pub roots: Vec<PathBuf>,
    pub min_age: Duration,
    /// The same for one with git repositories that have no remote; `None` keeps them.
    pub repo_age: Option<Duration>,
    pub keep: Vec<PathBuf>,
}

/// How the temporary folders are cleaned on this machine; `None` when they aren't.
/// `profiles` are the served Claude Code profiles' folders, `state_dir` the agent's own.
pub fn setup(
    cfg: &AgentConfig,
    home: Option<&Path>,
    profiles: Vec<PathBuf>,
    state_dir: &Path,
) -> Option<Setup> {
    let days = |n: u64| Duration::from_secs(n.saturating_mul(86_400));
    let mode = cfg.cleanup.mode_of(ID);
    if mode == CleanupMode::Off {
        return None;
    }
    let mut keep = profiles;
    keep.push(state_dir.to_path_buf());
    keep.extend(state_dir.parent().map(Path::to_path_buf));
    keep.extend(home.map(Path::to_path_buf));
    keep.extend(cfg.all_repos().into_values().map(PathBuf::from));
    keep.extend(cfg.cleanup.sessions_root_in(home));
    keep.extend(cfg.cleanup.caches.iter().map(|c| c.path.clone()));
    keep.extend(std::env::current_exe());
    keep.extend(std::env::current_dir());
    Some(Setup {
        mode,
        roots: system_roots(crate::fsutil::uid()),
        min_age: days(cfg.cleanup.temp_days.max(1)),
        repo_age: match cfg.cleanup.temp_repo_days {
            0 => None,
            n => Some(days(n.max(cfg.cleanup.temp_days))),
        },
        keep,
    })
}

/// How long one pass plans, and how long it deletes.
const PLAN_FOR: Duration = Duration::from_secs(60);
const APPLY_FOR: Duration = Duration::from_secs(120);

impl Setup {
    pub fn cleaner(&self) -> TempFolders<'static> {
        TempFolders {
            roots: self.roots.clone(),
            min_age: self.min_age,
            repo_age: self.repo_age,
            keep: self.keep.clone(),
            probe: &super::open_files::sample,
            plan_for: PLAN_FOR,
            apply_for: APPLY_FOR,
        }
    }
}

/// Removals and failures as one decision per folder and reason: there can be tens of thousands,
/// and the cleanup log holds 2,000. (The agent's own log names each one removed.)
pub(super) fn collapse(ds: Vec<Decision>) -> Vec<Decision> {
    let mut out = Vec::new();
    let mut sums: Vec<Decision> = Vec::new();
    for d in ds {
        if !matches!(d.action, Action::Removed | Action::Failed) {
            out.push(d);
            continue;
        }
        let folder = folder_of(&d);
        match sums
            .iter_mut()
            .find(|s| s.target == folder && s.action == d.action && s.why == d.why)
        {
            Some(s) => {
                s.count = Some(s.count.unwrap_or(0) + 1);
                s.bytes = Some(s.bytes.unwrap_or(0).saturating_add(d.bytes.unwrap_or(0)));
            }
            None => sums.push(Decision {
                target: folder,
                count: Some(1),
                ..d
            }),
        }
    }
    out.extend(sums);
    out
}

/// The temporary folder a decision is about.
fn folder_of(d: &Decision) -> String {
    match (d.count, Path::new(&d.target).parent()) {
        (None, Some(p)) => p.to_string_lossy().into_owned(),
        _ => d.target.clone(),
    }
}

/// Lines for people: counts and sizes per folder and why the rest stays; with `each`, every
/// entry that would go too.
pub(super) fn describe(ds: &[Decision], each: bool) -> Vec<String> {
    #[derive(Default)]
    struct Sum {
        /// Per action: entries and bytes.
        did: BTreeMap<&'static str, (u32, u64)>,
        kept: BTreeMap<String, u32>,
    }
    let mut lines = Vec::new();
    let mut folders: BTreeMap<String, Sum> = BTreeMap::new();
    for d in ds.iter().filter(|d| d.cleaner == ID) {
        let (n, bytes) = (d.count.unwrap_or(1), d.bytes.unwrap_or(0));
        let sum = folders.entry(folder_of(d)).or_default();
        let verb = match d.action {
            Action::Kept => {
                let why = d.why.first().cloned().unwrap_or_default();
                *sum.kept.entry(why).or_default() += n;
                continue;
            }
            Action::Removed => "removed",
            Action::Failed => "failed on",
            _ => "would remove",
        };
        let did = sum.did.entry(verb).or_default();
        *did = (did.0 + n, did.1.saturating_add(bytes));
        if each && d.action == Action::WouldRemove {
            lines.push(format!(
                "would remove  {}  [temporary, {}]",
                d.target,
                human_bytes(bytes, false)
            ));
        }
    }
    for (folder, sum) in folders {
        let mut parts: Vec<String> = sum
            .did
            .iter()
            .map(|(verb, (n, b))| format!("{verb} {n} ({})", human_bytes(*b, false)))
            .collect();
        let mut kept: Vec<_> = sum.kept.into_iter().collect();
        kept.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        if !kept.is_empty() {
            let total: u32 = kept.iter().map(|k| k.1).sum();
            let whys: Vec<String> = kept.iter().map(|(w, n)| format!("{w}: {n}")).collect();
            parts.push(format!("keep {total} ({})", whys.join("; ")));
        }
        lines.push(format!("temporary folder {folder}: {}", parts.join(", ")));
    }
    lines
}

/// The temporary folder cleaner.
pub struct TempFolders<'a> {
    pub roots: Vec<PathBuf>,
    /// How long an entry, and everything in it, must have been left alone.
    pub min_age: Duration,
    /// The same for one with git repositories that have no remote; `None` keeps them.
    pub repo_age: Option<Duration>,
    /// Folders pooltime uses: an entry that is or holds one stays.
    pub keep: Vec<PathBuf>,
    /// Lists what is open now ([`super::open_files::sample`]).
    pub probe: &'a dyn Fn() -> anyhow::Result<OpenFiles>,
    /// Stop planning, and stop deleting, after this long; the rest waits for a later pass.
    pub plan_for: Duration,
    pub apply_for: Duration,
}

/// Spaces and the like are written as `\\040` in `mountinfo`.
fn unescape(field: &str) -> PathBuf {
    let (b, mut out, mut i) = (field.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        let code = (b[i] == b'\\')
            .then(|| b.get(i + 1..i + 4))
            .flatten()
            .and_then(|o| std::str::from_utf8(o).ok())
            .and_then(|o| u8::from_str_radix(o, 8).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 4 } else { 1 };
    }
    PathBuf::from(OsStr::from_bytes(&out))
}

/// One line of `mountinfo`: a folder of a volume and where it is mounted.
struct Mount<'a> {
    volume: &'a str,
    folder: PathBuf,
    at: PathBuf,
}

fn parse_mounts(text: &str) -> impl Iterator<Item = Mount<'_>> {
    text.lines().filter_map(|l| {
        let mut f = l.split(' ').skip(2);
        Some(Mount {
            volume: f.next()?,
            folder: unescape(f.next()?),
            at: unescape(f.next()?),
        })
    })
}

/// Paths of the mount points in `/proc/self/mountinfo`.
pub fn mount_points(text: &str) -> Vec<PathBuf> {
    parse_mounts(text).map(|m| m.at).collect()
}

/// Folders inside `root` that are mounted somewhere else (`docker run -v /tmp/site:/data`), as
/// paths in `root`: `own` is this process' `mountinfo`, `all` every process'. `None` when the
/// volume `root` lies on can't be found.
pub fn mounted_elsewhere(own: &str, all: &str, root: &Path) -> Option<Vec<PathBuf>> {
    // The last of the mounts at the longest path is the one that shows.
    let on = parse_mounts(own)
        .filter(|m| root.starts_with(&m.at))
        .max_by_key(|m| m.at.components().count())?;
    let here = on.folder.join(root.strip_prefix(&on.at).ok()?);
    let mut out: Vec<PathBuf> = parse_mounts(all)
        .filter(|m| m.volume == on.volume)
        .filter_map(|m| Some(root.join(m.folder.strip_prefix(&here).ok()?)))
        .filter(|p| p != root)
        .collect();
    out.sort();
    out.dedup();
    Some(out)
}

/// A mount point is `dir/name` or lies in it.
pub fn in_mounts(mounts: &[PathBuf], dir: &Path, name: &OsStr) -> bool {
    let p = dir.join(name);
    mounts.iter().any(|m| m.starts_with(&p))
}

/// Everything mounted on, or from, a folder in `root`, by this process' `mountinfo` (`own`) and
/// every process' (`all`). A sandbox can have mounts of its own on a folder that looks plain from
/// here, and deleting that folder would take them away; its paths may also mean another folder
/// than ours, which only keeps more.
pub fn mounts_seen<'a>(
    own: &str,
    all: impl IntoIterator<Item = &'a String>,
    root: &Path,
) -> Option<Vec<PathBuf>> {
    let mut out = mount_points(own);
    for text in all {
        out.extend(mount_points(text));
        out.extend(mounted_elsewhere(own, text, root)?);
    }
    out.sort();
    out.dedup();
    Some(out)
}

/// The mount points now, without asking the volumes (one may be dead). A mount of another device
/// shows by its device number too; on Linux a bind mount of the same one shows only here. There
/// it also has the mounts of other processes ([`mounts_seen`]): a container's show only to them.
#[cfg(target_os = "linux")]
fn mounts(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    mounts_in(Path::new("/proc"), root, open_files::ENDING)
}

/// [`mounts`] by `proc`, looking again for `limit` at processes that can't be read.
#[cfg(any(target_os = "linux", test))]
fn mounts_in(proc: &Path, root: &Path, limit: Duration) -> anyhow::Result<Vec<PathBuf>> {
    let own = std::fs::read_to_string(proc.join("self/mountinfo"))?;
    // Most processes share one.
    let mut all: HashSet<String> = HashSet::new();
    open_files::read_all(open_files::process_dirs(proc)?, limit, |dir| {
        all.extend(mountinfo(dir).with_context(|| format!("{}/mountinfo", dir.display()))?);
        Ok(())
    })?;
    mounts_seen(&own, &all, root).context("the folder's own volume isn't listed")
}

/// The `mountinfo` of the process at `dir`, a folder in `/proc`; `None` when it has ended. One
/// that is just ending can't be read either, but doesn't say so yet: that is an error like any
/// other, and passes ([`open_files::read_all`]).
#[cfg(any(target_os = "linux", test))]
fn mountinfo(dir: &Path) -> std::io::Result<Option<String>> {
    let e = match std::fs::read_to_string(dir.join("mountinfo")) {
        Ok(text) => return Ok(Some(text)),
        Err(e) => e,
    };
    let ended = match std::fs::read_to_string(dir.join("status")) {
        Ok(s) => s
            .lines()
            .filter_map(|l| l.strip_prefix("State:"))
            .any(|s| s.trim_start().starts_with(['Z', 'X'])),
        Err(e) => matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)),
    };
    if ended {
        Ok(None)
    } else {
        Err(e)
    }
}

#[cfg(target_os = "macos")]
fn mounts(_: &Path) -> anyhow::Result<Vec<PathBuf>> {
    // Room for mounts that appear meanwhile; a full buffer means it may miss some.
    const SPARE: usize = 16;
    // SAFETY: a null buffer only asks for the number of mounts.
    let n = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    let room = usize::try_from(n).map_err(|_| std::io::Error::last_os_error())? + SPARE;
    let mut buf: Vec<libc::statfs> = Vec::with_capacity(room);
    let size = libc::c_int::try_from(room * std::mem::size_of::<libc::statfs>())
        .map_err(std::io::Error::other)?;
    // SAFETY: `buf` has room for `size` bytes; getfsstat fills at most that much.
    let got = unsafe { libc::getfsstat(buf.as_mut_ptr(), size, libc::MNT_NOWAIT) };
    let got = usize::try_from(got).map_err(|_| std::io::Error::last_os_error())?;
    if got == 0 || got >= room {
        anyhow::bail!("the list of mounts is incomplete");
    }
    // SAFETY: getfsstat wrote `got` whole entries, no more than `room`.
    unsafe { buf.set_len(got) };
    Ok(buf
        .iter()
        .map(|m| {
            let name: Vec<u8> = m
                .f_mntonname
                .iter()
                .take_while(|c| **c != 0)
                .map(|c| *c as u8)
                .collect();
            PathBuf::from(OsStr::from_bytes(&name))
        })
        .collect())
}

/// `dev_t` as the listings of open files write it.
#[allow(clippy::unnecessary_cast)]
fn dev(st: &Stat) -> u64 {
    if cfg!(target_os = "macos") {
        u64::from(st.st_dev as u32)
    } else {
        st.st_dev as u64
    }
}

#[allow(clippy::unnecessary_cast)]
fn id(st: &Stat) -> Id {
    (dev(st), st.st_ino as u64)
}

#[allow(clippy::unnecessary_cast)]
fn kind(st: &Stat) -> FileType {
    FileType::from_raw_mode(st.st_mode as _)
}

fn lstat(dir: BorrowedFd<'_>, name: &CStr) -> rustix::io::Result<Stat> {
    rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
}

const FOLDER: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// Open the folder `name`, which must still be the one `st` describes.
fn open_folder(dir: BorrowedFd<'_>, name: &CStr, st: &Stat) -> std::io::Result<OwnedFd> {
    let fd = rustix::fs::openat(dir, name, FOLDER, Mode::empty())?;
    if id(&rustix::fs::fstat(&fd)?) != id(st) {
        return Err(std::io::Error::other("it was swapped"));
    }
    Ok(fd)
}

fn list(dir: &OwnedFd) -> std::io::Result<Vec<CString>> {
    let mut out = Vec::new();
    for e in rustix::fs::Dir::read_from(dir)? {
        let e = e?;
        let n = e.file_name();
        if n != c"." && n != c".." {
            out.push(n.to_owned());
        }
    }
    Ok(out)
}

fn os(name: &CStr) -> &OsStr {
    OsStr::from_bytes(name.to_bytes())
}

/// The file flags `flags` (macOS) keep it from being changed or deleted. The system puts such
/// marks on its services' own folders in `$TMPDIR`, whether they run or not.
fn marked(flags: u32) -> bool {
    /// Every flag only root can set (`SF_*`: `sunlnk`, `restricted`, `schg`, …).
    const SYSTEM: u32 = 0xffff_0000;
    /// `UF_IMMUTABLE`, `UF_APPEND` and `UF_DATAVAULT`.
    const USER: u32 = 0x2 | 0x4 | 0x80;
    flags & (SYSTEM | USER) != 0
}

#[cfg(target_os = "macos")]
fn protected(st: &Stat) -> bool {
    marked(st.st_flags)
}

#[cfg(not(target_os = "macos"))]
fn protected(_: &Stat) -> bool {
    marked(0)
}

/// `.tmpAb12Cd`: what Rust's `tempfile` crate names its files and folders by default.
fn is_rust_tempfile(name: &str) -> bool {
    name.strip_prefix(".tmp")
        .is_some_and(|r| r.len() == 6 && r.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn is_lock(name: &str) -> bool {
    !MANIFESTS.contains(&name)
        && (matches!(name, "lock" | "lockfile" | "singletonlock")
            || [".lock", ".lck", ".pid", "-lock", "_lock", "-is-running"]
                .iter()
                .any(|e| name.ends_with(e)))
}

fn is_disk_image(name: &str) -> bool {
    [
        ".dmg",
        ".sparseimage",
        ".sparsebundle",
        ".img",
        ".iso",
        ".qcow2",
    ]
    .iter()
    .any(|e| name.ends_with(e))
}

const CHECKOUT: &str = "holds a git (or other) checkout";

/// The git repository whose own folder (`.git`, or a bare one) is `dir`, holding `inside`, has no
/// remote, and no worktree elsewhere needs it. `git`: it is named `.git`, so its files lie beside
/// it. Anything unusual is a no.
fn on_its_own(dir: &OwnedFd, inside: &[CString], git: bool) -> bool {
    let has = |n: &CStr| inside.iter().any(|i| i.as_c_str() == n);
    let empty = |n: &CStr| {
        !has(n)
            || rustix::fs::openat(dir, n, FOLDER, Mode::empty())
                .map_err(std::io::Error::from)
                .and_then(|d| list(&d))
                .is_ok_and(|l| l.is_empty())
    };
    let whole = has(c"HEAD") && has(c"objects") && has(c"refs");
    // `config.worktree` only comes with extra worktrees; old git versions kept remotes in
    // `remotes` and `branches`, and new ones still read them.
    if !whole
        || has(c"config.worktree")
        || ![c"worktrees", c"remotes", c"branches"]
            .into_iter()
            .all(empty)
    {
        return false;
    }
    read_config(dir).is_some_and(|text| {
        let text = text.to_lowercase();
        // Under another name and not bare, its files are somewhere else, and need it.
        let bare = || {
            text.split_whitespace()
                .collect::<String>()
                .contains("bare=true")
        };
        // Also `[svn-remote]`; an included file or a folder elsewhere may say more.
        text.contains("[core]")
            && (git || bare())
            && !["remote", "include", "worktree"]
                .iter()
                .any(|w| text.contains(w))
    })
}

/// The `config` in a repository's folder: a plain file of an ordinary size.
fn read_config(dir: &OwnedFd) -> Option<String> {
    use std::io::Read;
    const MOST: u64 = 64 * 1024;
    // Not blocking, should it be a pipe.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(dir, c"config", flags, Mode::empty()).ok()?;
    if kind(&rustix::fs::fstat(&fd).ok()?) != FileType::RegularFile {
        return None;
    }
    let mut text = String::new();
    let n = std::fs::File::from(fd)
        .take(MOST)
        .read_to_string(&mut text)
        .ok()?;
    ((n as u64) < MOST).then_some(text)
}

/// The checks of an entry's files themselves.
struct Look<'a> {
    now: SystemTime,
    min_age: Duration,
    repo_age: Option<Duration>,
    uid: u32,
    dev: u64,
    open: &'a OpenFiles,
    deadline: Instant,
    /// The entry was moved aside, which stamps its own status change time.
    moved: bool,
}

/// What an entry is, once everything in it was looked at.
#[derive(Debug)]
struct Found {
    id: Id,
    size: Size,
}

#[derive(Debug, Default)]
struct Size {
    /// Disk space deleting it frees.
    bytes: u64,
    /// Files and folders.
    nodes: u64,
    /// It holds a git repository.
    repo: bool,
    /// Something in it was changed or read within [`Look::repo_age`].
    repo_recent: bool,
}

impl Look<'_> {
    /// Why the entry `name` in `dir` must stay, looking at everything in it.
    fn entry(&self, dir: BorrowedFd<'_>, name: &CStr) -> Result<Found, String> {
        let mut size = Size::default();
        let id = self.node(dir, name, 0, false, &mut size)?;
        if size.repo && size.repo_recent {
            return Err(format!(
                "holds a git repository changed in the last {} days",
                self.repo_age.unwrap_or_default().as_secs() / 86_400
            ));
        }
        Ok(Found { id, size })
    }

    /// `config`: a repository's, which only these checks may have read.
    fn node(
        &self,
        dir: BorrowedFd<'_>,
        name: &CStr,
        depth: usize,
        config: bool,
        size: &mut Size,
    ) -> Result<Id, String> {
        if Instant::now() >= self.deadline {
            return Err(LATER.into());
        }
        let st = lstat(dir, name).map_err(|_| "it changed meanwhile".to_owned())?;
        if dev(&st) != self.dev {
            return Err("holds a mount point".into());
        }
        if st.st_uid != self.uid {
            return Err("holds another user's files".into());
        }
        let kind = kind(&st);
        let text = name.to_string_lossy().to_lowercase();
        match kind {
            FileType::RegularFile | FileType::Directory => {}
            // Which name a process used can't be told once it followed the link.
            FileType::Symlink if depth == 0 => return Err("a link".into()),
            FileType::Symlink => {}
            _ => return Err("holds a socket, pipe or device".into()),
        }
        if is_lock(&text) {
            return Err("holds a lock file".into());
        }
        // A `.git` that is a file belongs to a worktree of a repository elsewhere.
        let git = text == ".git";
        if git && kind != FileType::Directory || [".jj", ".hg", ".svn"].contains(&text.as_str()) {
            return Err(CHECKOUT.into());
        }
        if is_disk_image(&text) {
            return Err("holds a disk image, which may be mounted".into());
        }
        if self.open.ids.contains(&id(&st)) {
            return Err("open in a running process".into());
        }
        let read = kind == FileType::RegularFile && !config;
        if !self.old(&st, read, depth, self.min_age) {
            return Err(self.recent());
        }
        if self
            .repo_age
            .is_some_and(|a| !self.old(&st, read, depth, a))
        {
            size.repo_recent = true;
        }
        if protected(&st) {
            return Err("holds something it can't change".into());
        }
        // A file with another name elsewhere frees nothing.
        if kind == FileType::Directory || st.st_nlink <= 1 {
            #[allow(clippy::unnecessary_cast)]
            let b = st.st_blocks as u64;
            size.bytes = size.bytes.saturating_add(b.saturating_mul(512));
        }
        size.nodes += 1;
        if kind == FileType::Directory {
            if depth >= MAX_DEPTH {
                return Err("its folders go too deep".into());
            }
            if st.st_mode & 0o700 != 0o700 {
                return Err("holds a folder it can't change".into());
            }
            let fd = open_folder(dir, name, &st)
                .map_err(|_| "holds a folder it can't read".to_owned())?;
            let inside = list(&fd).map_err(|_| "holds a folder it can't read".to_owned())?;
            let has = |n: &CStr| inside.iter().any(|i| i.as_c_str() == n);
            let repo = git || has(c"HEAD") && has(c"objects") && has(c"refs");
            if repo {
                if self.repo_age.is_none() || !on_its_own(&fd, &inside, git) {
                    return Err(CHECKOUT.into());
                }
                size.repo = true;
            }
            for n in &inside {
                let config = repo && n.as_c_str() == c"config";
                self.node(fd.as_fd(), n, depth + 1, config, size)?;
            }
        }
        Ok(id(&st))
    }

    fn recent(&self) -> String {
        format!(
            "changed in the last {} days",
            self.min_age.as_secs() / 86_400
        )
    }

    /// Neither written nor changed for `age`, nor (with `read`) read. A folder's read time doesn't
    /// count: these checks look into it. Read times say little anyway: macOS and `relatime` stamp
    /// only a read that follows a write, or one a day, and `noatime` none, so they only ever keep
    /// more. A stamp in the future says nothing, so it counts as recent.
    #[allow(clippy::unnecessary_cast)]
    fn old(&self, st: &Stat, read: bool, depth: usize, age: Duration) -> bool {
        let is_old = |secs: i64| {
            let at = UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64);
            self.now.duration_since(at).is_ok_and(|past| past >= age)
        };
        is_old(st.st_mtime as i64)
            && (self.moved && depth == 0 || is_old(st.st_ctime as i64))
            && (!read || is_old(st.st_atime as i64))
    }
}

/// What uses the entries of one temporary folder, by their names.
struct InUse {
    /// Something could not be learned: everything stays.
    unknown: Option<String>,
    /// Entries a process of this user works in or holds open.
    processes: HashSet<OsString>,
    /// Entries a listed or recently active session works in.
    sessions: HashSet<OsString>,
    /// Entries that are, or hold, folders pooltime uses.
    own: HashSet<OsString>,
    /// Every running process' command line, lowercase.
    commands: String,
    gradle: bool,
    /// Project folder names of recently written transcripts.
    projects: Vec<String>,
    /// The root as processes may write it.
    forms: Vec<PathBuf>,
    open: OpenFiles,
    mounts: Vec<PathBuf>,
}

/// `/private/tmp` is `/tmp` too.
fn forms(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![root.to_path_buf()];
    if let Ok(rest) = root.strip_prefix("/private") {
        out.push(Path::new("/").join(rest));
    }
    out
}

/// The entry of the root (written as one of `forms`) that `path` is or lies in; for one moved
/// aside, its own name.
fn entry_of(forms: &[PathBuf], path: &Path) -> Option<OsString> {
    let rel = forms.iter().find_map(|f| path.strip_prefix(f).ok())?;
    let mut names = rel.components().filter_map(|c| match c {
        Component::Normal(n) => Some(n),
        _ => None,
    });
    let first = names.next()?;
    if first.as_bytes().starts_with(ASIDE.as_bytes()) {
        return Some(names.next().unwrap_or(first).to_owned());
    }
    Some(first.to_owned())
}

/// `paths` with their links resolved; those that don't exist are left out. Limited in time: one
/// on a dead network volume may never answer.
fn resolve(paths: Vec<PathBuf>) -> anyhow::Result<Vec<PathBuf>> {
    static STUCK: AtomicUsize = AtomicUsize::new(0);
    timed(&STUCK, Duration::from_secs(20), move || {
        Ok(paths.iter().filter_map(|p| p.canonicalize().ok()).collect())
    })
}

impl InUse {
    fn new(
        root: &Path,
        root_id: Id,
        keep: &[PathBuf],
        snap: &Snapshot,
        open: anyhow::Result<OpenFiles>,
    ) -> InUse {
        let forms = forms(root);
        let mut unknown = None;
        let mut need = |ok: bool, what: &str| {
            if !ok && unknown.is_none() {
                unknown = Some(format!("{what} unknown"));
            }
        };
        let open = match open {
            // This process holds the root open: a listing without it may miss anything.
            Ok(o) if o.ids.contains(&root_id) => o,
            Ok(_) => {
                need(false, "open files");
                OpenFiles::default()
            }
            Err(e) => {
                tracing::debug!("listing open files: {e:#}");
                need(false, "open files");
                OpenFiles::default()
            }
        };
        let mounts = mounts(root).inspect_err(|e| tracing::debug!("listing mount points: {e:#}"));
        need(mounts.is_ok(), "mount points");
        need(snap.processes.is_some(), "running processes");
        need(snap.commands.is_some(), "process command lines");
        need(snap.sessions.is_some(), "sessions");
        let transcripts = snap.transcripts.as_deref();
        need(
            transcripts.is_some_and(|t| t.iter().all(|t| t.cwds.is_some())),
            "transcripts",
        );
        let transcripts = transcripts.unwrap_or_default();
        // Processes' folders come resolved.
        let processes = open
            .paths
            .iter()
            .chain(snap.processes.iter().flatten())
            .filter_map(|p| entry_of(&forms, p))
            .collect();
        let at_work: Vec<PathBuf> = snap
            .sessions
            .iter()
            .flatten()
            .flat_map(|s| [s.cwd.as_str(), s.project_dir.as_str()])
            .map(PathBuf::from)
            .chain(
                transcripts
                    .iter()
                    .flat_map(|t| t.cwds.iter().flatten())
                    .cloned(),
            )
            .collect();
        // As given and resolved: a path may lead here through a link.
        let mut entries = |paths: &[PathBuf], what: &str| -> HashSet<OsString> {
            let real = resolve(paths.to_vec());
            need(real.is_ok(), what);
            paths
                .iter()
                .chain(real.iter().flatten())
                .filter_map(|p| entry_of(&forms, p))
                .collect()
        };
        let sessions = entries(&at_work, "sessions' folders");
        let own = entries(keep, "pooltime's folders");
        let commands = snap.commands.as_deref().unwrap_or_default();
        InUse {
            unknown,
            processes,
            sessions,
            own,
            gradle: commands.iter().any(|c| CacheTool::Gradle.runs_in(c)),
            commands: commands.join("\n").to_lowercase(),
            projects: transcripts.iter().map(|t| t.project_dir.clone()).collect(),
            forms,
            open,
            mounts: mounts.unwrap_or_default(),
        }
    }

    /// Why the entry `name`, which now lies in the folder `at`, must stay.
    fn why(&self, at: &Path, name: &OsStr) -> Option<String> {
        if let Some(why) = &self.unknown {
            return Some(why.clone());
        }
        // Process lists write anything but plain characters in their own way.
        let Some(text) = name
            .to_str()
            .filter(|t| t.bytes().all(|b| (b' '..=b'~').contains(&b) && b != b'\\'))
        else {
            return Some("its name can't be looked for in the process list".into());
        };
        let text = text.to_lowercase();
        if text.starts_with(ASIDE) {
            // Never a candidate: its own name says nothing about what uses the entries in it.
            return Some("set aside by a cleanup, and not put back yet".into());
        } else if text.starts_with('.') && !is_rust_tempfile(&text) {
            return Some("hidden".into());
        }
        let starts = |names: &[&str]| names.iter().any(|n| text.starts_with(n));
        if starts(&SERVICE_NAMES) || self.gradle && starts(&GRADLE_NAMES) {
            return Some("a service's name".into());
        }
        if self.own.contains(name) {
            return Some("holds a folder pooltime uses".into());
        }
        if self.processes.contains(name) {
            return Some("open in a running process".into());
        }
        if self.sessions.contains(name)
            || self.forms.iter().any(|f| {
                let n = live::project_dir_name(&f.join(name));
                self.projects
                    .iter()
                    .any(|p| live::project_dir_matches(p, &n))
            })
        {
            return Some("a session works in it".into());
        }
        // Anywhere, not only behind the folder's path: a relative path, another spelling.
        if self.commands.contains(&text) {
            return Some("a process names it".into());
        }
        if in_mounts(&self.mounts, at, name) {
            return Some("holds a mount point".into());
        }
        None
    }
}

/// A temporary folder, held open.
struct Root {
    path: PathBuf,
    fd: OwnedFd,
    id: Id,
}

impl Root {
    fn open(path: &Path) -> std::io::Result<Root> {
        if path.canonicalize()? != path {
            return Err(std::io::Error::other("it is a link"));
        }
        let fd = rustix::fs::open(path, FOLDER, Mode::empty())?;
        let id = id(&rustix::fs::fstat(&fd)?);
        Ok(Root {
            path: path.to_path_buf(),
            fd,
            id,
        })
    }
}

fn random_first(names: &mut [CString]) {
    use rand::seq::SliceRandom;
    names.shuffle(&mut rand::rng());
}

/// Entries moved out of a root, until each is deleted or put back. Dropping it puts back
/// whatever is left (a panic on the way).
struct Aside<'a> {
    root: &'a Root,
    name: CString,
    path: PathBuf,
    fd: OwnedFd,
    holds: Vec<CString>,
}

impl<'a> Aside<'a> {
    fn new(root: &'a Root, uid: u32) -> std::io::Result<Aside<'a>> {
        let n: u32 = rand::random();
        let text = format!("{ASIDE}{}-{n:08x}", std::process::id());
        let name = CString::new(text.as_str())?;
        rustix::fs::mkdirat(&root.fd, &name, Mode::RWXU)?;
        let st = lstat(root.fd.as_fd(), &name)?;
        let fd = open_folder(root.fd.as_fd(), &name, &st)?;
        if st.st_uid != uid || st.st_mode & 0o077 != 0 || dev(&st) != root.id.0 {
            return Err(std::io::Error::other(
                "the folder made for it isn't private",
            ));
        }
        // Until this handle closes: at the end, or when this process ends or becomes another.
        rustix::fs::flock(&fd, FlockOperation::NonBlockingLockExclusive)?;
        Ok(Aside {
            path: root.path.join(text),
            root,
            name,
            fd,
            holds: Vec::new(),
        })
    }

    /// Move the entry `name` in; it must be the one `id` says.
    fn take(&mut self, name: &CStr, id_seen: Id) -> Result<(), Outcome> {
        // Refusing to replace also proves it can be put back that way.
        rustix::fs::renameat_with(&self.root.fd, name, &self.fd, name, RenameFlags::NOREPLACE)
            .map_err(|e| Outcome::Kept(vec![format!("can't be moved aside: {e}")]))?;
        self.holds.push(name.to_owned());
        match lstat(self.fd.as_fd(), name) {
            Ok(st) if id(&st) == id_seen => Ok(()),
            _ => {
                self.put_back(name).map_err(Outcome::Failed)?;
                Err(Outcome::Kept(vec!["it changed meanwhile".into()]))
            }
        }
    }

    /// Put `name` back where it was, unless something new has its name there.
    fn put_back(&mut self, name: &CStr) -> Result<(), String> {
        self.holds.retain(|n| n.as_c_str() != name);
        put_back(self.fd.as_fd(), self.root.fd.as_fd(), name)
            .map_err(|e| format!("can't be put back ({e}); it is in {}", self.path.display()))
    }

    /// Delete `name`, which was just looked at. When nothing of it could be deleted it goes back
    /// where it was; what is left of one that was partly deleted stays here.
    fn delete(&mut self, name: &CStr) -> Result<(), Outcome> {
        let failed = |e: String| Outcome::Failed(format!("delete: {e}"));
        let n: u64 = rand::random();
        let doomed =
            CString::new(format!("{DOOMED}{n:016x}")).map_err(|e| failed(e.to_string()))?;
        let mut gone = false;
        let rename = |from: &CStr, to: &CStr| {
            rustix::fs::renameat_with(&self.fd, from, &self.fd, to, RenameFlags::NOREPLACE)
        };
        let done = rename(name, &doomed)
            .map_err(std::io::Error::from)
            .and_then(|()| {
                delete(self.fd.as_fd(), &doomed, self.root.id.0, &mut gone).inspect_err(|_| {
                    if !gone && rename(&doomed, name).is_err() {
                        gone = true;
                    }
                })
            });
        match done {
            Ok(()) => {
                self.holds.retain(|n| n.as_c_str() != name);
                Ok(())
            }
            Err(e) if gone => {
                self.holds.retain(|n| n.as_c_str() != name);
                Err(failed(format!(
                    "{e}; what is left of it is in {}",
                    self.path.display()
                )))
            }
            Err(e) => Err(failed(match self.put_back(name) {
                Ok(()) => e.to_string(),
                Err(more) => format!("{e}; {more}"),
            })),
        }
    }
}

impl Drop for Aside<'_> {
    fn drop(&mut self) {
        for n in std::mem::take(&mut self.holds) {
            if let Err(e) = self.put_back(&n) {
                tracing::warn!("cleanup: {}: {e}", os(&n).to_string_lossy());
            }
        }
        // Stays when something in it could not be put back.
        let _ = rustix::fs::unlinkat(&self.root.fd, &self.name, AtFlags::REMOVEDIR);
    }
}

fn put_back(from: BorrowedFd<'_>, to: BorrowedFd<'_>, name: &CStr) -> rustix::io::Result<()> {
    rustix::fs::renameat_with(from, name, to, name, RenameFlags::NOREPLACE)
}

/// Delete `name` in `dir` and everything in it, never following a link nor leaving `device`.
/// `gone` says whether anything of it was deleted, also after an error.
fn delete(dir: BorrowedFd<'_>, name: &CStr, device: u64, gone: &mut bool) -> std::io::Result<()> {
    let st = lstat(dir, name)?;
    if dev(&st) != device {
        return Err(std::io::Error::other("it holds a mount point"));
    }
    if kind(&st) != FileType::Directory {
        rustix::fs::unlinkat(dir, name, AtFlags::empty())?;
        *gone = true;
        return Ok(());
    }
    let fd = open_folder(dir, name, &st)?;
    for n in list(&fd)? {
        delete(fd.as_fd(), &n, device, gone)?;
    }
    rustix::fs::unlinkat(dir, name, AtFlags::REMOVEDIR)?;
    *gone = true;
    Ok(())
}

/// Put back what passes that died left aside in the system's temporary folders, whatever the
/// settings say now. Blocking.
pub fn recover_left() {
    recover_left_in(&system_roots(crate::fsutil::uid()));
}

pub(super) fn recover_left_in(roots: &[PathBuf]) {
    for path in roots {
        if let Ok(root) = Root::open(path) {
            recover(&root, crate::fsutil::uid(), false);
        }
    }
}

/// Put back what a pass that died (the agent was killed) had moved aside in `root`, and
/// with `finish` delete what is left of what it was deleting.
fn recover(root: &Root, uid: u32, finish: bool) {
    for name in list(&root.fd).unwrap_or_default() {
        let text = name.to_string_lossy();
        if !text.starts_with(ASIDE) {
            continue;
        }
        let ours = |st: &Stat| kind(st) == FileType::Directory && st.st_uid == uid;
        let Some(fd) = lstat(root.fd.as_fd(), &name)
            .ok()
            .filter(ours)
            .and_then(|st| open_folder(root.fd.as_fd(), &name, &st).ok())
        else {
            continue;
        };
        // Held by the pass that is using it.
        if rustix::fs::flock(&fd, FlockOperation::NonBlockingLockExclusive).is_err() {
            continue;
        }
        for n in list(&fd).unwrap_or_default() {
            if n.to_bytes().starts_with(DOOMED.as_bytes()) {
                if finish {
                    if let Err(e) = delete(fd.as_fd(), &n, root.id.0, &mut false) {
                        tracing::warn!("cleanup: what is left in {text}: {e}");
                    }
                }
                continue;
            }
            if let Err(e) = put_back(fd.as_fd(), root.fd.as_fd(), &n) {
                tracing::warn!("cleanup: {} stays in {text}: {e}", n.to_string_lossy());
            }
        }
        let _ = rustix::fs::unlinkat(&root.fd, &name, AtFlags::REMOVEDIR);
    }
}

impl TempFolders<'_> {
    /// The other temporary folders count as pooltime's: `/tmp/x` may be one itself.
    fn keep_paths(&self) -> Vec<PathBuf> {
        self.keep.iter().chain(&self.roots).cloned().collect()
    }

    fn look<'a>(
        &self,
        cx: &Pass<'_>,
        root: &Root,
        open: &'a OpenFiles,
        deadline: Instant,
        moved: bool,
    ) -> Look<'a> {
        Look {
            now: cx.now,
            min_age: self.min_age,
            repo_age: self.repo_age,
            uid: crate::fsutil::uid(),
            dev: root.id.0,
            open,
            deadline,
            moved,
        }
    }

    /// Delete those of the first of `names` in `root` that still may go: as many as fit one
    /// batch, at least one. What came of each, in order.
    fn apply_batch(
        &self,
        cx: &Pass<'_>,
        root: &Root,
        names: &[CString],
        deadline: Instant,
    ) -> Vec<Outcome> {
        let keep = self.keep_paths();
        let sample = || InUse::new(&root.path, root.id, &keep, &(cx.fresh)(), (self.probe)());
        let all = |o: Outcome| names.iter().map(|_| o.clone()).collect::<Vec<_>>();
        let used = sample();
        if let Some(why) = &used.unknown {
            return all(Outcome::Kept(vec![why.clone()]));
        }
        let mut aside = match Aside::new(root, crate::fsutil::uid()) {
            Ok(a) => a,
            Err(e) => return all(Outcome::Failed(format!("make a folder to move it to: {e}"))),
        };
        let look = self.look(cx, root, &used.open, deadline, false);
        let kept = |why: String| Outcome::Kept(vec![why]);
        let mut taken: Vec<Result<Found, Outcome>> = Vec::new();
        let mut nodes = 0;
        for n in names {
            let found = match used.why(&root.path, os(n)) {
                Some(why) => Err(kept(why)),
                None => look.entry(root.fd.as_fd(), n).map_err(kept),
            };
            let found = found.and_then(|f| aside.take(n, f.id).map(|()| f));
            nodes += found.as_ref().map_or(0, |f| f.size.nodes);
            taken.push(found);
            if nodes >= BATCH_NODES {
                break;
            }
        }
        // Out of reach now, so a use that isn't in this sample can't begin any more.
        let used = if aside.holds.is_empty() {
            used
        } else {
            sample()
        };
        let settle = deadline.max(Instant::now()) + SETTLE;
        let look = self.look(cx, root, &used.open, settle, true);
        names
            .iter()
            .zip(taken)
            .map(|(n, taken)| {
                let found = match taken {
                    Ok(f) => f,
                    Err(o) => return o,
                };
                let why = used.why(&aside.path, os(n)).or_else(|| {
                    match look.entry(aside.fd.as_fd(), n) {
                        Ok(now) if now.id == found.id => None,
                        Ok(_) => Some("it changed meanwhile".into()),
                        Err(why) => Some(why),
                    }
                });
                if let Some(why) = why {
                    return match aside.put_back(n) {
                        Ok(()) => kept(why),
                        Err(e) => Outcome::Failed(e),
                    };
                }
                match aside.delete(n) {
                    Ok(()) => Outcome::Done(found.size.bytes),
                    Err(o) => o,
                }
            })
            .collect()
    }

    /// Each folder's share of `time`: one that is slow must not starve the next.
    fn share(&self, time: Duration) -> Duration {
        time / u32::try_from(self.roots.len().max(1)).unwrap_or(1)
    }
}

impl Cleaner for TempFolders<'_> {
    fn id(&self) -> &'static str {
        ID
    }

    fn plan(&self, cx: &Pass<'_>) -> Vec<Candidate> {
        let keep = self.keep_paths();
        let mut out = Vec::new();
        let candidate = |target: PathBuf, found: Result<Found, String>| {
            let mut waited = self.min_age;
            let (bytes, keep) = match found {
                Ok(f) => {
                    if f.size.repo {
                        waited = self.repo_age.unwrap_or(waited);
                    }
                    (Some(f.size.bytes), vec![])
                }
                Err(why) => (None, vec![why]),
            };
            Candidate {
                target,
                bytes,
                why: vec![format!(
                    "unchanged for {} days, unused",
                    waited.as_secs() / 86_400
                )],
                keep,
                action: Action::Removed,
            }
        };
        for path in &self.roots {
            let deadline = Instant::now() + self.share(self.plan_for);
            let root = match Root::open(path) {
                Ok(r) => r,
                Err(e) => {
                    out.push(candidate(path.clone(), Err(format!("can't be read: {e}"))));
                    continue;
                }
            };
            let mut names = match list(&root.fd) {
                Ok(n) => n,
                Err(e) => {
                    out.push(candidate(path.clone(), Err(format!("can't be read: {e}"))));
                    continue;
                }
            };
            // So that a pass out of time doesn't always miss the same ones.
            random_first(&mut names);
            let used = InUse::new(&root.path, root.id, &keep, cx.snapshot, (self.probe)());
            let look = self.look(cx, &root, &used.open, deadline, false);
            for n in &names {
                let found = match used.why(&root.path, os(n)) {
                    Some(why) => Err(why),
                    None => look.entry(root.fd.as_fd(), n),
                };
                out.push(candidate(root.path.join(os(n)), found));
            }
        }
        out
    }

    fn apply(&self, cx: &Pass<'_>, c: &Candidate) -> Outcome {
        self.apply_all(cx, &[c])
            .pop()
            .unwrap_or_else(|| Outcome::Failed("nothing came of it".into()))
    }

    fn apply_all(&self, cx: &Pass<'_>, go: &[&Candidate]) -> Vec<Outcome> {
        let mut out: Vec<Outcome> = go
            .iter()
            .map(|_| Outcome::Kept(vec![LATER.into()]))
            .collect();
        for path in &self.roots {
            let deadline = Instant::now() + self.share(self.apply_for);
            let root = match Root::open(path) {
                Ok(r) => r,
                Err(_) => continue,
            };
            recover(&root, crate::fsutil::uid(), true);
            let here: Vec<(usize, CString)> = go
                .iter()
                .enumerate()
                .filter(|(_, c)| c.target.parent() == Some(path.as_path()))
                .filter_map(|(i, c)| {
                    let name = c.target.file_name()?;
                    Some((i, CString::new(name.as_bytes()).ok()?))
                })
                .collect();
            let mut left = &here[..];
            while !left.is_empty() && Instant::now() < deadline {
                let names: Vec<CString> = left.iter().take(BATCH).map(|(_, n)| n.clone()).collect();
                let done = self.apply_batch(cx, &root, &names, deadline);
                let (batch, rest) = left.split_at(done.len());
                for ((i, _), o) in batch.iter().zip(done) {
                    out[*i] = o;
                }
                left = rest;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;
