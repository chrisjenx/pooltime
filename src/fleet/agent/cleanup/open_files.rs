//! What this user's running processes hold open: files, working folders, running programs and
//! mapped files, by device and inode (a file has many names) and by path. macOS asks `lsof`,
//! Linux reads `/proc`. Fail closed: when any process of this user can't be read, the answer is
//! an error, and nothing may be taken as unused. Other users' processes can't be seen.

use std::collections::HashSet;
use std::path::PathBuf;

/// A file whatever its name: device and inode.
pub type Id = (u64, u64);

#[derive(Clone, Debug, Default)]
pub struct OpenFiles {
    pub ids: HashSet<Id>,
    pub paths: HashSet<PathBuf>,
}

/// Everything this user's processes hold open now. Blocking.
pub fn sample() -> anyhow::Result<OpenFiles> {
    platform::sample()
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context};

    use super::*;

    /// `lsof` normally answers within a second; one stuck on a dead network volume is stopped.
    const LSOF_TIMEOUT: Duration = Duration::from_secs(30);

    pub fn sample() -> anyhow::Result<OpenFiles> {
        let uid = crate::fsutil::uid();
        let before = processes(uid)?;
        let (listed, open) = parse(&lsof(uid)?)?;
        let after = processes(uid)?;
        // A process that ran the whole time and isn't listed: the listing can't be trusted.
        if let Some(pid) = before
            .iter()
            .find(|p| after.contains(*p) && !listed.contains(*p))
        {
            bail!("lsof doesn't list process {pid}");
        }
        Ok(open)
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

    fn lsof(uid: u32) -> anyhow::Result<Vec<u8>> {
        // -n and -P: no host or port lookups.
        let mut child = Command::new("lsof")
            .args(["-w", "-n", "-P", "-u", &uid.to_string(), "-FpfDin"])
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
    use std::path::Path;

    use anyhow::{bail, Context};

    use super::*;

    /// Processes the kernel hides from their own user (they were root, or asked for it), and that
    /// keep nothing in a temporary folder but sockets, which are never removed anyway. They run
    /// whenever someone is signed in, so counting them as unknown would mean never cleaning.
    const HIDDEN_OK: [&str; 5] = ["ssh-agent", "sshd", "sshd-session", "sshd-auth", "(sd-pam)"];

    pub fn sample() -> anyhow::Result<OpenFiles> {
        let uid = crate::fsutil::uid();
        let mut open = OpenFiles::default();
        for e in std::fs::read_dir("/proc")? {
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
            let Some((name, ours, dead)) = parse_status(&status, uid) else {
                bail!("{}/status is unlike any known one", dir.display());
            };
            if !ours || dead {
                continue;
            }
            if let Err(e) = read_process(&dir, &mut open) {
                // It ended meanwhile, or is ending.
                let gone = std::fs::read_to_string(dir.join("status"))
                    .ok()
                    .and_then(|s| parse_status(&s, uid))
                    .is_none_or(|(_, _, dead)| dead);
                if !gone && !HIDDEN_OK.contains(&name.as_str()) {
                    return Err(e).with_context(|| format!("process {name:?} can't be read"));
                }
            }
        }
        Ok(open)
    }

    /// A process' name, whether it is `uid`'s (its real or effective user), and whether it is
    /// only a zombie, from `/proc/<pid>/status`.
    pub(super) fn parse_status(text: &str, uid: u32) -> Option<(String, bool, bool)> {
        let field = |name: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
                .map(str::trim)
        };
        let ours = field("Uid")?
            .split_whitespace()
            .take(2)
            .any(|u| u.parse() == Ok(uid));
        let dead = field("State")?.starts_with(['Z', 'X']);
        Some((field("Name")?.to_owned(), ours, dead))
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
        #[allow(clippy::unnecessary_cast)]
        Some(((dev as u64, f.next()?.parse().ok()?), PathBuf::from(path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn an_open_file_is_listed_by_inode_and_path_until_it_is_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap().join("a.txt");
        std::fs::write(&path, "x").unwrap();
        let m = std::fs::metadata(&path).unwrap();
        let held = std::fs::File::open(&path).unwrap();
        let open = sample().unwrap();
        assert!(open.ids.contains(&(m.dev(), m.ino())));
        assert!(open.paths.contains(&path));
        drop(held);
        assert!(!sample().unwrap().ids.contains(&(m.dev(), m.ino())));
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
        let status = "Name:\tsleep\nState:\tS (sleeping)\nUid:\t1000\t1000\t1000\t1000\n";
        assert_eq!(
            platform::parse_status(status, 1000),
            Some(("sleep".into(), true, false))
        );
        assert_eq!(
            platform::parse_status(status, 5),
            Some(("sleep".into(), false, false))
        );
        assert_eq!(platform::parse_status("", 5), None);
        assert_eq!(
            platform::parse_map("7f00-7f01 r--p 00000000 08:01 77    /tmp/a b.so"),
            Some((
                (libc::makedev(8, 1) as u64, 77),
                PathBuf::from("/tmp/a b.so")
            ))
        );
        assert_eq!(platform::parse_map("7f00-7f01 rw-p 0 00:00 0 [heap]"), None);
    }
}
