//! What this user's running processes hold open: files, working folders, running programs and
//! mapped files, by device and inode (a file has many names) and by path. macOS asks `lsof`,
//! Linux reads `/proc`. Fail closed: when any process of this user can't be read, the answer is
//! an error, and nothing may be taken as unused. Other users' processes can't be seen.

use std::collections::HashSet;
#[cfg(any(target_os = "linux", test))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::bail;

/// A file whatever its name: device and inode.
pub type Id = (u64, u64);

#[derive(Clone, Debug, Default)]
pub struct OpenFiles {
    pub ids: HashSet<Id>,
    pub paths: HashSet<PathBuf>,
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

/// How long processes that can't be read are looked at again: ending takes milliseconds.
#[cfg(any(target_os = "linux", test))]
pub(super) const ENDING: Duration = Duration::from_secs(2);

/// `read` each of the processes `left` (their folders in `/proc`). On its way out a process has
/// already given up what `/proc` shows of it, while its state still says that it runs. So those
/// that can't be read are read again, all of them, for `limit` at most after the first round.
/// One that still can't be read then is an error: what it uses is unknown.
#[cfg(any(target_os = "linux", test))]
pub(super) fn read_all(
    mut left: Vec<PathBuf>,
    limit: Duration,
    mut read: impl FnMut(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut since = None;
    loop {
        let mut failed = None;
        left.retain(|dir| match read(dir) {
            Ok(()) => false,
            Err(e) => {
                failed = Some(e);
                true
            }
        });
        let Some(e) = failed else {
            return Ok(());
        };
        if since.get_or_insert_with(Instant::now).elapsed() >= limit {
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The folders of all processes in `proc` (`/proc`).
#[cfg(any(target_os = "linux", test))]
pub(super) fn process_dirs(proc: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for e in std::fs::read_dir(proc)? {
        let e = e?;
        let name = e.file_name();
        if name.as_encoded_bytes().iter().all(u8::is_ascii_digit) {
            dirs.push(e.path());
        }
    }
    Ok(dirs)
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use std::io::Read;
    use std::process::{Command, Stdio};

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
        let (listed, open) = parse(&lsof(["-u", &uid.to_string()])?)?;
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
        Ok(parse(&lsof(["-p", &list.join(",")])?)?.1)
    }

    /// `lsof` of the processes `which` selects.
    fn lsof(which: [&str; 2]) -> anyhow::Result<Vec<u8>> {
        // -n and -P: no host or port lookups.
        let mut child = Command::new("lsof")
            .args(["-w", "-n", "-P"])
            .args(which)
            .arg("-FpfDin")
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

    /// The processes `lsof -FpfDin` lists, and what they hold open.
    pub(super) fn parse(out: &[u8]) -> anyhow::Result<(HashSet<u32>, OpenFiles)> {
        let (mut pids, mut open) = (HashSet::new(), OpenFiles::default());
        let (mut dev, mut ino) = (None, None);
        for line in String::from_utf8_lossy(out).lines() {
            let Some(kind) = line.chars().next() else {
                continue;
            };
            let value = &line[kind.len_utf8()..];
            match kind {
                'p' => {
                    pids.insert(value.parse()?);
                }
                'f' if value == "NOFD" || value == "err" => {
                    bail!("lsof can't read a process's files")
                }
                'f' => (dev, ino) = (None, None),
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
        Ok((pids, open))
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::io::ErrorKind;
    use std::os::unix::fs::MetadataExt;

    use anyhow::Context;

    use super::*;

    /// Processes the kernel hides from their own user (they were root, or asked for it), and that
    /// keep nothing in a temporary folder but sockets, which are never removed anyway. They run
    /// whenever someone is signed in, so counting them as unknown would mean never cleaning.
    const HIDDEN_OK: [&str; 5] = ["ssh-agent", "sshd", "sshd-session", "sshd-auth", "(sd-pam)"];

    pub fn sample() -> anyhow::Result<OpenFiles> {
        sample_in(Path::new("/proc"), ENDING)
    }

    pub(super) fn sample_in(proc: &Path, limit: Duration) -> anyhow::Result<OpenFiles> {
        let uid = crate::fsutil::uid();
        // `/proc` can be mounted (`hidepid`), or the agent's service set (`ProtectProc`), to leave
        // out processes that can't be read, which must not pass for none. Then the first process,
        // root's, is left out too.
        std::fs::read_to_string(proc.join("1/status")).context("/proc hides processes")?;
        let mut open = OpenFiles::default();
        read_all(process_dirs(proc)?, limit, |dir| {
            read_if_ours(dir, uid, &mut open)
        })?;
        Ok(open)
    }

    /// Add what the process at `dir` holds open, if it is this user's.
    fn read_if_ours(dir: &Path, uid: u32, open: &mut OpenFiles) -> anyhow::Result<()> {
        // Unreadable: it ended meanwhile.
        let Ok(status) = std::fs::read_to_string(dir.join("status")) else {
            if dir.exists() {
                bail!("{} can't be read", dir.display());
            }
            return Ok(());
        };
        let Some(st) = parse_status(&status, uid) else {
            bail!("{}/status is unlike any known one", dir.display());
        };
        if !st.ours {
            return Ok(());
        }
        // The first thread may have ended while others run on: they hold the files then.
        let dirs = if st.dead {
            live_threads(dir, uid)
        } else {
            vec![dir.to_owned()]
        };
        for d in dirs {
            let Err(e) = read_process(&d, open) else {
                continue;
            };
            // It ended meanwhile. One that is just ending doesn't say so yet: `read_all`.
            let gone = std::fs::read_to_string(d.join("status"))
                .ok()
                .and_then(|s| parse_status(&s, uid))
                .is_none_or(|s| s.dead);
            let gone = gone && live_threads(dir, uid).is_empty();
            if !gone
                && st.runs_as
                && !HIDDEN_OK.contains(&st.name.as_str())
                && !user_manager(dir, &st, uid)
            {
                return Err(e).with_context(|| format!("process {:?} can't be read", st.name));
            }
        }
        Ok(())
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
        /// Only a zombie.
        pub dead: bool,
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
            dead: field("State")?.starts_with(['Z', 'X']),
            parent: field("PPid")?.parse().ok()?,
        })
    }

    /// The threads of the process at `dir` that still run.
    fn live_threads(dir: &Path, uid: u32) -> Vec<PathBuf> {
        std::fs::read_dir(dir.join("task"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|t| t.path())
            .filter(|t| {
                std::fs::read_to_string(t.join("status"))
                    .ok()
                    .and_then(|s| parse_status(&s, uid))
                    .is_some_and(|s| !s.dead)
            })
            .collect()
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
            add(&dir.join(link), open)?;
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
pub(super) mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// A folder like `/proc` with process 12 of this user, of which nothing but its state can be
    /// read. The first `running` looks at its state say that it runs, the later ones that it has
    /// ended: each look is a pipe's reader, and the next state is in place before it gets this one.
    pub fn proc_with_one_ending(running: usize) -> tempfile::TempDir {
        let proc = tempfile::tempdir().unwrap();
        let dir = proc.path().join("12");
        let uid = crate::fsutil::uid();
        let text = move |state, uid| {
            format!("Name:\tx\nState:\t{state}\nPPid:\t7\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n")
        };
        for p in ["1", "12", "self"] {
            std::fs::create_dir(proc.path().join(p)).unwrap();
        }
        std::fs::write(proc.path().join("1/status"), text("S (sleeping)", uid + 1)).unwrap();
        std::fs::write(proc.path().join("1/mountinfo"), "30 1 8:1 / / rw\n").unwrap();
        std::fs::write(proc.path().join("self/mountinfo"), "30 1 8:1 / / rw\n").unwrap();
        let nth = move |dir: &Path, i: usize| match i {
            0 => dir.join("status"),
            i => dir.join(format!("status-{i}")),
        };
        for i in 0..running {
            assert!(std::process::Command::new("mkfifo")
                .arg(nth(&dir, i))
                .status()
                .unwrap()
                .success());
        }
        std::fs::write(nth(&dir, running), text("Z (zombie)", uid)).unwrap();
        // Never waited for: with too few looks it stays at one of the pipes.
        std::thread::spawn(move || {
            use std::io::Write;
            for i in 0..running {
                let status = nth(&dir, 0);
                let Ok(mut to) = std::fs::File::options().write(true).open(&status) else {
                    return;
                };
                let _ = std::fs::rename(nth(&dir, i + 1), &status);
                let _ = to.write_all(text("R (running)", uid).as_bytes());
            }
        });
        proc
    }

    /// What such a process holds open is unknown until it has ended (#487).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_is_just_ending_does_not_make_the_open_files_unknown() {
        // Each look reads the state twice, before and after the files.
        let proc = proc_with_one_ending(2);
        platform::sample_in(proc.path(), ENDING).unwrap();
        let proc = proc_with_one_ending(2);
        let e = platform::sample_in(proc.path(), Duration::ZERO).unwrap_err();
        assert!(format!("{e:#}").contains("can't be read"), "{e:#}");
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

    /// Folders of processes, by number.
    fn dirs(pids: &[u32]) -> Vec<PathBuf> {
        pids.iter().map(|p| PathBuf::from(p.to_string())).collect()
    }

    #[test]
    fn a_process_that_is_ending_is_read_again_until_it_has_ended() {
        let mut looks = Vec::new();
        let hour = Duration::from_secs(3600);
        read_all(dirs(&[1, 2, 3]), hour, |dir| {
            looks.push(dir.to_owned());
            let nth = looks.iter().filter(|d| *d == dir).count();
            match dir.to_str() {
                Some("2") if nth <= 3 => bail!("EINVAL"),
                Some("3") if nth <= 1 => bail!("EINVAL"),
                _ => Ok(()),
            }
        })
        .unwrap();
        assert_eq!(looks, dirs(&[1, 2, 3, 2, 3, 2, 2]), "only those that fail");
    }

    #[test]
    fn a_process_that_stays_unreadable_is_an_error() {
        let limit = Duration::from_millis(30);
        for limit in [Duration::ZERO, limit] {
            let mut good = 0;
            let e = read_all(dirs(&[1, 2, 3]), limit, |dir| {
                if dir == Path::new("2") {
                    bail!("process 2 can't be read");
                }
                good += 1;
                Ok(())
            })
            .unwrap_err();
            assert!(e.to_string().contains("process 2"), "{e:#}");
            assert_eq!(good, 2, "the others are read, once each");
        }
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
        let out = b"p12\nfcwd\nD0x100000e\ni2\nn/\nf3\nn->0x1\nf4\nD0x10\ni77\nn/tmp/a b\np13\n";
        let (pids, open) = platform::parse(out).unwrap();
        assert_eq!(pids, HashSet::from([12, 13]));
        assert_eq!(open.ids, HashSet::from([(0x100000e, 2), (0x10, 77)]));
        assert_eq!(
            open.paths,
            HashSet::from([PathBuf::from("/"), PathBuf::from("/tmp/a b")])
        );
        assert!(platform::parse(b"p12\nfNOFD\nn/x (denied)\n").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_lines() {
        let status = "Name:\tsleep\nState:\tS (sleeping)\nPPid:\t7\nUid:\t1000\t1000\t1000\t1000\n";
        let st = platform::parse_status(status, 1000).unwrap();
        assert!(st.ours && !st.dead && st.name == "sleep" && st.parent == 7);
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
