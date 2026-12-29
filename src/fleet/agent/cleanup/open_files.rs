//! What this user's running processes hold open: files, working folders, running programs and
//! mapped files, by device and inode (a file has many names) and by path. macOS asks `lsof`,
//! Linux reads `/proc`. Fail closed: when any process of this user can't be read, the answer is
//! an error, and nothing may be taken as unused. Other users' processes can't be seen.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::bail;

/// A file whatever its name: device and inode.
pub type Id = (u64, u64);

#[derive(Clone, Debug, Default)]
pub struct OpenFiles {
    pub ids: HashSet<Id>,
    pub paths: HashSet<PathBuf>,
}

/// A process with these arguments (after its program's name, `adb`) is `adb`'s own server: it stays
/// for good in whatever folder the first `adb` command was run in, and does nothing there. The
/// commands themselves, which end, count as any other process.
fn is_adb_server<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    let args: Vec<&str> = args.collect();
    args.windows(2).any(|w| w == ["fork-server", "server"])
}

/// The process at `proc` (`/proc/<pid>`) only happens to have its working folder: [`is_adb_server`].
#[cfg(target_os = "linux")]
pub(super) fn only_started_there(proc: &std::path::Path) -> bool {
    let Ok(cmd) = std::fs::read(proc.join("cmdline")) else {
        return false;
    };
    let cmd = String::from_utf8_lossy(&cmd);
    let mut args = cmd.split('\0');
    let program = args.next().unwrap_or_default();
    program.rsplit('/').next() == Some("adb") && is_adb_server(args)
}

/// The processes in `lsof -Fpc…` output that only happen to have their working folder:
/// [`is_adb_server`]. None when `ps` can't tell.
#[cfg(not(target_os = "linux"))]
pub(super) fn only_started_there(lsof: &str) -> HashSet<u32> {
    let mut pid = None;
    let mut named = Vec::new();
    for line in lsof.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse::<u32>().ok();
        } else if line == "cadb" {
            named.extend(pid);
        }
    }
    if named.is_empty() {
        return HashSet::new();
    }
    let list: Vec<String> = named.iter().map(u32::to_string).collect();
    let out = std::process::Command::new("ps")
        .args(["-ww", "-o", "pid=,args=", "-p", &list.join(",")])
        .stdin(std::process::Stdio::null())
        .output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let mut servers = HashSet::new();
    for line in text.unwrap_or_default().lines() {
        let mut words = line.split_whitespace();
        let pid = words.next().and_then(|p| p.parse().ok());
        if let Some(pid) = pid.filter(|p| named.contains(p) && is_adb_server(words)) {
            servers.insert(pid);
        }
    }
    servers
}

/// Listing normally takes a second at most.
const LIMIT: Duration = Duration::from_secs(40);

/// Everything this user's processes hold open now. Blocking, for [`LIMIT`] at most: asking about
/// a file on a dead network volume may never return.
pub fn sample() -> anyhow::Result<OpenFiles> {
    static STUCK: AtomicUsize = AtomicUsize::new(0);
    timed(&STUCK, LIMIT, platform::sample)
}

/// What the processes `pids` hold open, and no others: for tests about what a cleanup does with
/// a listing. [`sample`] lists the whole machine, where it rightly gives up when processes come
/// and go too fast, and where an indexer may just have a test's file open.
#[cfg(test)]
pub fn of(pids: &[u32]) -> anyhow::Result<OpenFiles> {
    platform::of(pids)
}

/// Run `f` on a thread of its own for at most `limit`. One that takes longer is left behind and
/// counted in `stuck`; until it ends no other is started, so they can't pile up.
pub(super) fn timed<T: Send + 'static>(
    stuck: &'static AtomicUsize,
    limit: Duration,
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    #[derive(Default)]
    struct State {
        done: bool,
        late: bool,
    }
    /// Says the look ended, however it did.
    struct Ends(Arc<Mutex<State>>, &'static AtomicUsize);
    impl Drop for Ends {
        fn drop(&mut self) {
            let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
            s.done = true;
            if s.late {
                self.1.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
    if stuck.load(Ordering::SeqCst) > 0 {
        bail!("an earlier look still hangs");
    }
    let state = Arc::new(Mutex::new(State::default()));
    let (tx, rx) = std::sync::mpsc::channel();
    let ends = Ends(state.clone(), stuck);
    std::thread::Builder::new()
        .name("cleanup-look".into())
        .spawn(move || {
            let _ends = ends;
            let _ = tx.send(f());
        })?;
    match rx.recv_timeout(limit) {
        Ok(r) => r,
        Err(RecvTimeoutError::Disconnected) => bail!("it panicked"),
        Err(RecvTimeoutError::Timeout) => {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            if !s.done {
                s.late = true;
                stuck.fetch_add(1, Ordering::SeqCst);
            }
            bail!("it took too long")
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    use anyhow::Context;

    use super::*;

    /// `lsof` normally answers within a second; one stuck on a dead network volume is stopped.
    const LSOF_TIMEOUT: Duration = Duration::from_secs(30);
    const TRIES: u32 = 4;
    const RETRY_WITHIN: Duration = Duration::from_secs(5);

    /// `lsof` can't read a process that is just starting or ending, so a listing that fails is
    /// made again. Each must pass every check on its own.
    pub fn sample() -> anyhow::Result<OpenFiles> {
        let start = Instant::now();
        let mut tries = 0;
        loop {
            tries += 1;
            match sample_once() {
                Err(e) if tries < TRIES && start.elapsed() < RETRY_WITHIN => {
                    tracing::debug!("listing open files again: {e:#}");
                    std::thread::sleep(Duration::from_millis(50));
                }
                done => return done,
            }
        }
    }

    fn sample_once() -> anyhow::Result<OpenFiles> {
        let uid = crate::fsutil::uid();
        let before = processes(uid)?;
        let (listed, open) = read(["-u", &uid.to_string()])?;
        let after = processes(uid)?;
        if let Some(pid) = missing(&before, &listed, &after) {
            bail!("lsof doesn't list process {pid}");
        }
        Ok(open)
    }

    /// A process that ran the whole time and isn't listed: the listing can't be trusted.
    pub(super) fn missing(
        before: &HashSet<u32>,
        listed: &HashSet<u32>,
        after: &HashSet<u32>,
    ) -> Option<u32> {
        before
            .iter()
            .find(|p| after.contains(*p) && !listed.contains(*p))
            .copied()
    }

    /// This user's processes that aren't zombies.
    fn processes(uid: u32) -> anyhow::Result<HashSet<u32>> {
        let out = Command::new("ps")
            .args(["-axo", "pid=,uid=,stat="])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            bail!("ps failed");
        }
        let mut pids = HashSet::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut f = line.split_whitespace();
            let (Some(pid), Some(owner), Some(stat)) = (f.next(), f.next(), f.next()) else {
                bail!("ps answered with an unknown line");
            };
            if owner.parse() == Ok(uid) && !stat.starts_with('Z') {
                pids.insert(pid.parse()?);
            }
        }
        Ok(pids)
    }

    #[cfg(test)]
    pub fn of(pids: &[u32]) -> anyhow::Result<OpenFiles> {
        let list: Vec<String> = pids.iter().map(u32::to_string).collect();
        Ok(read(["-p", &list.join(",")])?.1)
    }

    /// The processes `which` selects, and what they hold open.
    fn read(which: [&str; 2]) -> anyhow::Result<(HashSet<u32>, OpenFiles)> {
        let out = lsof(which)?;
        let elsewhere = only_started_there(&String::from_utf8_lossy(&out));
        let (listed, open, unread) = parse(&out, &elsewhere)?;
        for (pid, name) in unread {
            if !has_none_open(pid) {
                bail!("lsof can't read {name}");
            }
        }
        Ok((listed, open))
    }

    /// The kernel says that the process `pid` has no file open. `lsof` calls that an error
    /// (`FD info error`, with whatever failed before it), as it takes an empty list for a failed
    /// call. Xcode's `DTServiceHub` is always like that.
    #[cfg(target_os = "macos")]
    pub(super) fn has_none_open(pid: u32) -> bool {
        let Ok(pid) = libc::c_int::try_from(pid) else {
            return false;
        };
        // SAFETY: all zeroes is a valid value of this plain C struct.
        let mut one: libc::proc_fdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_fdinfo>() as libc::c_int;
        // SAFETY: `__error` gives this thread's own `errno`; the call writes at most `size` bytes
        // to `one`. It answers 0 both for a failure, which sets `errno`, and for no files.
        unsafe {
            *libc::__error() = 0;
            let n = libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                std::ptr::from_mut(&mut one).cast(),
                size,
            );
            n == 0 && *libc::__error() == 0
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn has_none_open(_: u32) -> bool {
        false
    }

    /// `lsof` of the processes `which` selects.
    fn lsof(which: [&str; 2]) -> anyhow::Result<Vec<u8>> {
        // -n and -P: no host or port lookups.
        let mut child = Command::new("lsof")
            .args(["-w", "-n", "-P"])
            .args(which)
            .arg("-FpcfDin")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("run lsof")?;
        let mut stdout = child.stdout.take().context("lsof's output")?;
        let reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            stdout.read_to_end(&mut buf).map(|_| buf)
        });
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() > LSOF_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                bail!("lsof took too long");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        // It exits 1 for small things too, so only a death counts; `sample` checks the rest.
        if status.code().is_none() {
            bail!("lsof was killed");
        }
        Ok(reader
            .join()
            .map_err(|_| anyhow::anyhow!("reading lsof's output panicked"))??)
    }

    /// The processes `lsof -FpcfDin` lists, what they hold open (but for the working folders of
    /// those `elsewhere`), and the id and name of those whose list of open files it couldn't read.
    #[allow(clippy::type_complexity)]
    pub(super) fn parse(
        out: &[u8],
        elsewhere: &HashSet<u32>,
    ) -> anyhow::Result<(HashSet<u32>, OpenFiles, Vec<(u32, String)>)> {
        let (mut pids, mut open) = (HashSet::new(), OpenFiles::default());
        let mut unread = Vec::new();
        let (mut pid, mut name) = (0, String::new());
        let (mut dev, mut ino) = (None, None);
        let mut skip = false;
        let text = String::from_utf8_lossy(out);
        let mut lines = text.lines().peekable();
        while let Some(line) = lines.next() {
            let Some(kind) = line.chars().next() else {
                continue;
            };
            let value = &line[kind.len_utf8()..];
            match kind {
                'p' => {
                    pid = value.parse()?;
                    name = format!("process {pid}");
                    pids.insert(pid);
                }
                'c' => name = value.to_owned(),
                'f' if value.trim() == "err"
                    && (lines.peek()).is_some_and(|n| n.starts_with("nFD info error")) =>
                {
                    unread.push((pid, name.clone()));
                }
                'f' if value == "NOFD" || value.trim() == "err" => {
                    bail!("lsof can't read {name}")
                }
                'f' => {
                    (dev, ino) = (None, None);
                    skip = value.trim() == "cwd" && elsewhere.contains(&pid);
                }
                'D' | 'i' | 'n' if skip => {}
                'D' => {
                    dev = Some(u64::from_str_radix(value.trim_start_matches("0x"), 16)?);
                }
                'i' => ino = value.parse().ok(),
                'n' if value.starts_with('/') => {
                    open.paths.insert(PathBuf::from(value));
                }
                _ => {}
            }
            if let (Some(d), Some(i)) = (dev, ino) {
                open.ids.insert((d, i));
            }
        }
        Ok((pids, open, unread))
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::io::ErrorKind;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use anyhow::Context;

    use super::super::proc_fs;
    use super::*;

    /// Processes the kernel hides from their own user (they were root, or asked for it), and that
    /// keep nothing in a temporary folder but sockets, which are never removed anyway. They run
    /// whenever someone is signed in, so counting them as unknown would mean never cleaning.
    const HIDDEN_OK: [&str; 5] = ["ssh-agent", "sshd", "sshd-session", "sshd-auth", "(sd-pam)"];

    pub fn sample() -> anyhow::Result<OpenFiles> {
        proc_fs::again(proc_fs::LIMIT, || look(Path::new("/proc")))
    }

    /// One look at all processes in `proc` (`/proc`).
    pub(super) fn look(proc: &Path) -> anyhow::Result<OpenFiles> {
        let uid = crate::fsutil::uid();
        // `/proc` can be mounted (`hidepid`), or the agent's service set (`ProtectProc`), to leave
        // out processes that can't be read, which must not pass for none. Then the first process,
        // root's, is left out too.
        std::fs::read_to_string(proc.join("1/status")).context("/proc hides processes")?;
        let mut open = OpenFiles::default();
        for e in std::fs::read_dir(proc)? {
            let e = e?;
            if !e
                .file_name()
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_digit())
            {
                continue;
            }
            let dir = e.path();
            // Unreadable: it ended meanwhile.
            let Ok(status) = std::fs::read_to_string(dir.join("status")) else {
                if dir.exists() {
                    bail!("{} can't be read", dir.display());
                }
                continue;
            };
            let Some(st) = parse_status(&status, uid) else {
                bail!("{}/status is unlike any known one", dir.display());
            };
            if !st.ours {
                continue;
            }
            if let Err(e) = proc_fs::read_live(&dir, |d| read_process(d, &mut open)) {
                if st.runs_as
                    && !HIDDEN_OK.contains(&st.name.as_str())
                    && !user_manager(&dir, &st, uid)
                {
                    return Err(e).with_context(|| format!("process {:?} can't be read", st.name));
                }
            }
        }
        Ok(open)
    }

    #[cfg(test)]
    pub fn of(pids: &[u32]) -> anyhow::Result<OpenFiles> {
        let mut open = OpenFiles::default();
        for pid in pids {
            read_process(&Path::new("/proc").join(pid.to_string()), &mut open)?;
        }
        Ok(open)
    }

    /// What `/proc/<pid>/status` says.
    #[derive(Debug, PartialEq)]
    pub(super) struct Status {
        pub name: String,
        /// This user's: its real or effective one.
        pub ours: bool,
        /// It runs as this user. One this user only started (`sudo`) runs as another, whose
        /// processes can't be seen; it is read when that works.
        pub runs_as: bool,
        pub parent: u32,
    }

    pub(super) fn parse_status(text: &str, uid: u32) -> Option<Status> {
        let field = |name: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
                .map(str::trim)
        };
        // Real, effective, saved, file system.
        let ids: Vec<u32> = field("Uid")?
            .split_whitespace()
            .take(2)
            .map(|u| u.parse().ok())
            .collect::<Option<_>>()?;
        Some(Status {
            name: field("Name")?.to_owned(),
            ours: ids.contains(&uid),
            runs_as: ids.get(1) == Some(&uid),
            parent: field("PPid")?.parse().ok()?,
        })
    }

    /// systemd's manager for this user, which systemd gives a capability that hides it. It runs
    /// services, each a process of its own, and keeps no files in a temporary folder itself.
    /// Known by where the system put it, not by its name alone.
    fn user_manager(dir: &Path, st: &Status, uid: u32) -> bool {
        st.name == "systemd"
            && st.parent == 1
            && std::fs::read_to_string(dir.join("cgroup")).is_ok_and(|c| in_manager_cgroup(&c, uid))
    }

    pub(super) fn in_manager_cgroup(text: &str, uid: u32) -> bool {
        let end = format!("/user@{uid}.service/init.scope");
        text.lines().any(|l| l.ends_with(&end))
    }

    fn read_process(dir: &Path, open: &mut OpenFiles) -> std::io::Result<()> {
        for link in ["cwd", "root", "exe"] {
            if link != "cwd" || !only_started_there(dir) {
                add(&dir.join(link), open)?;
            }
        }
        for fd in std::fs::read_dir(dir.join("fd"))? {
            add(&fd?.path(), open)?;
        }
        for line in std::fs::read_to_string(dir.join("maps"))?.lines() {
            if let Some((id, path)) = parse_map(line) {
                open.ids.insert(id);
                open.paths.insert(path);
            }
        }
        Ok(())
    }

    /// What the `/proc` link `link` leads to; nothing when it is gone (closed meanwhile).
    fn add(link: &Path, open: &mut OpenFiles) -> std::io::Result<()> {
        match std::fs::read_link(link) {
            Ok(p) if p.is_absolute() => {
                open.paths.insert(p);
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
        match std::fs::metadata(link) {
            Ok(m) => {
                open.ids.insert((m.dev(), m.ino()));
                Ok(())
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The file a line of `/proc/<pid>/maps` maps.
    pub(super) fn parse_map(line: &str) -> Option<(Id, PathBuf)> {
        let path = &line[line.find('/')?..];
        let mut f = line.split_whitespace().skip(3);
        let (major, minor) = f.next()?.split_once(':')?;
        let dev = libc::makedev(
            u32::from_str_radix(major, 16).ok()?,
            u32::from_str_radix(minor, 16).ok()?,
        );
        Some(((dev, f.next()?.parse().ok()?), PathBuf::from(path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// While processes come, go and can't be read (#487).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_look_at_all_processes_misses_no_open_file() {
        super::super::proc_fs::tests::check(|proc| {
            Ok(platform::look(proc)?.paths.into_iter().collect())
        });
    }

    #[test]
    fn an_open_file_is_listed_by_inode_and_path_until_it_is_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap().join("a.txt");
        std::fs::write(&path, "x").unwrap();
        let m = std::fs::metadata(&path).unwrap();
        let held = std::fs::File::open(&path).unwrap();
        // A look while processes come and go too fast fails, as it should: look again.
        let until = std::time::Instant::now() + Duration::from_secs(20);
        let sample = || loop {
            match sample() {
                Ok(open) => break open,
                Err(e) if std::time::Instant::now() > until => panic!("{e:#}"),
                Err(e) => eprintln!("listing open files again: {e:#}"),
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let open = sample();
        assert!(open.ids.contains(&(m.dev(), m.ino())));
        assert!(open.paths.contains(&path));
        drop(held);
        assert!(!sample().ids.contains(&(m.dev(), m.ino())));
    }

    #[test]
    fn a_look_that_hangs_is_given_up_and_not_started_twice() {
        static STUCK: AtomicUsize = AtomicUsize::new(0);
        let (free, wait) = std::sync::mpsc::channel::<()>();
        let soon = Duration::from_millis(20);
        assert!(timed(&STUCK, soon, move || Ok(wait.recv().is_ok())).is_err());
        assert!(timed(&STUCK, LIMIT, || Ok(())).is_err(), "one still hangs");
        free.send(()).unwrap();
        while STUCK.load(Ordering::SeqCst) > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(timed(&STUCK, LIMIT, || Ok(())).is_ok());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_process_lsof_leaves_out_is_noticed() {
        let set = |v: &[u32]| v.iter().copied().collect::<HashSet<_>>();
        assert_eq!(
            platform::missing(&set(&[1, 2]), &set(&[1]), &set(&[1, 2])),
            Some(2)
        );
        assert_eq!(
            platform::missing(&set(&[1, 2]), &set(&[1]), &set(&[1])),
            None
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn lsof_output() {
        let out =
            b"p12\nczsh\nfcwd\nD0x100000e\ni2\nn/\nf3\nn->0x1\nf4\nD0x10\ni77\nn/tmp/a b\np13\n";
        let (pids, open, unread) = platform::parse(out, &HashSet::new()).unwrap();
        assert!(unread.is_empty());
        assert_eq!(pids, HashSet::from([12, 13]));
        assert_eq!(open.ids, HashSet::from([(0x100000e, 2), (0x10, 77)]));
        assert_eq!(
            open.paths,
            HashSet::from([PathBuf::from("/"), PathBuf::from("/tmp/a b")])
        );
        let fails = |out: &[u8]| {
            platform::parse(out, &HashSet::new())
                .unwrap_err()
                .to_string()
        };
        let denied = fails(b"p12\ncHub\nfNOFD\nn/x (denied)\n");
        assert_eq!(denied, "lsof can't read Hub");
        let ports = fails(b"p12\ncHub\nferr\nnFILEPORT info error: Invalid argument\n");
        assert_eq!(ports, "lsof can't read Hub");
        assert_eq!(fails(b"p12\nferr\n"), "lsof can't read process 12");
        // What it did show counts, whatever the kernel then says of the rest.
        let hub = b"p12\ncHub\nfcwd\nD0x10\ni7\nn/tmp/w\nferr\nnFD info error: Invalid argument\n";
        let (_, open, unread) = platform::parse(hub, &HashSet::new()).unwrap();
        assert!(open.paths.contains(&PathBuf::from("/tmp/w")));
        assert_eq!(unread, [(12, "Hub".to_owned())]);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_working_folder_that_says_nothing_is_left_out_and_other_files_are_not() {
        let out = b"p12\ncadb\nfcwd\nD0x10\ni7\nn/tmp/w\nftxt\nD0x10\ni8\nn/sdk/adb\nf3\nD0x10\ni9\nn/tmp/w/log\n\
                    p13\nczsh\nfcwd\nD0x10\ni5\nn/tmp/v\n";
        let (pids, open, _) = platform::parse(out, &HashSet::from([12])).unwrap();
        assert_eq!(pids, HashSet::from([12, 13]));
        let paths = ["/sdk/adb", "/tmp/w/log", "/tmp/v"].map(PathBuf::from);
        assert_eq!(open.paths, HashSet::from(paths));
        assert_eq!(open.ids, HashSet::from([(0x10, 8), (0x10, 9), (0x10, 5)]));
    }

    /// The server `adb` leaves running keeps no folder; its commands, and other programs, do.
    #[test]
    fn the_adb_server_does_not_use_the_folder_it_was_started_in() {
        use std::os::unix::process::CommandExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        // Bash leaves what follows its script alone, and waits without a child of its own.
        let start = |name: &str, program: &str, args: &[&str]| {
            let dir = root.join(name);
            std::fs::create_dir(&dir).unwrap();
            let child = std::process::Command::new("/bin/bash")
                .arg0(program)
                .args(["-c", "read x"])
                .args(args)
                .current_dir(&dir)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            (dir, child)
        };
        let server = ["-L", "tcp:5037", "fork-server", "server", "--reply-fd", "4"];
        let mut all = [
            start("server", "/sdk/adb", &server),
            start("command", "/sdk/adb", &["logcat"]),
            start("other", "/sdk/other", &server),
        ];
        let ids = all.each_ref().map(|(_, c)| c.id());
        #[cfg(target_os = "linux")]
        let seen = {
            let elsewhere = ids.map(|i| only_started_there(&PathBuf::from(format!("/proc/{i}"))));
            (elsewhere, of(&ids), super::super::process_cwds())
        };
        // `lsof` names a program by its file, which is Bash here: its answer is made up.
        #[cfg(not(target_os = "linux"))]
        let seen = {
            let [a, b, c] = ids;
            only_started_there(&format!("p{a}\ncadb\nfcwd\np{b}\ncadb\np{c}\ncother\n"))
        };
        for (_, c) in &mut all {
            let _ = c.kill();
            let _ = c.wait();
        }
        #[cfg(not(target_os = "linux"))]
        assert_eq!(seen, HashSet::from([ids[0]]));
        #[cfg(target_os = "linux")]
        {
            let (elsewhere, open, cwds) = seen;
            assert_eq!(elsewhere, [true, false, false]);
            let (open, cwds) = (open.unwrap(), cwds.unwrap());
            for (i, (dir, _)) in all.iter().enumerate() {
                assert_eq!(open.paths.contains(dir), i != 0, "{i}");
                assert_eq!(cwds.contains(dir), i != 0, "{i}");
            }
        }
    }

    /// As Xcode's `DTServiceHub` is while it debugs (#372).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_without_any_open_file_is_no_reason_to_give_up() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let close_all = "use POSIX; POSIX::close($_) for 0..255; sleep 60";
        let mut child = std::process::Command::new("/usr/bin/perl")
            .args(["-e", close_all])
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !platform::has_none_open(child.id()) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let open = of(&[child.id()]);
        let _ = child.kill();
        let _ = child.wait();
        assert!(open.unwrap().paths.contains(&dir), "its working folder");
        // This process has some, and nobody may ask about launchd.
        assert!(!platform::has_none_open(std::process::id()));
        assert!(!platform::has_none_open(1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_lines() {
        let status = "Name:\tsleep\nState:\tS (sleeping)\nPPid:\t7\nUid:\t1000\t1000\t1000\t1000\n";
        let st = platform::parse_status(status, 1000).unwrap();
        assert!(st.ours && st.name == "sleep" && st.parent == 7);
        assert!(st.runs_as);
        assert!(!platform::parse_status(status, 5).unwrap().ours);
        let sudo = status.replace("Uid:\t1000\t1000", "Uid:\t1000\t0");
        let st = platform::parse_status(&sudo, 1000).unwrap();
        assert!(st.ours && !st.runs_as);
        assert_eq!(platform::parse_status("", 5), None);
        let cgroup = "0::/user.slice/user-5.slice/user@5.service/init.scope\n";
        assert!(platform::in_manager_cgroup(cgroup, 5));
        assert!(!platform::in_manager_cgroup(cgroup, 55));
        assert!(!platform::in_manager_cgroup("0::/user.slice/x.scope\n", 5));
        assert_eq!(
            platform::parse_map("7f00-7f01 r--p 00000000 08:01 77    /tmp/a b.so"),
            Some(((libc::makedev(8, 1), 77), PathBuf::from("/tmp/a b.so")))
        );
        assert_eq!(platform::parse_map("7f00-7f01 rw-p 0 00:00 0 [heap]"), None);
    }
}
