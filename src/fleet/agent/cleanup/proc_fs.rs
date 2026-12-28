//! Looking at every process in Linux's `/proc`, for the lists of open files and mount points.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long to look [`again`]: ending takes a process milliseconds.
#[cfg(target_os = "linux")]
pub const LIMIT: Duration = Duration::from_secs(2);

/// What `look` tells of all processes. On its way out one can't be read for a moment, while its
/// state still says that it runs, and the look fails. Then nothing of it is kept, and another is
/// made from the start, for `limit` at most: each must succeed on its own.
///
/// Even one that succeeds is no snapshot, as `/proc` is read bit by bit while processes start,
/// hand files over and end. So whoever deletes must look more than once.
pub static TRIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub fn again<T>(limit: Duration, mut look: impl FnMut() -> anyhow::Result<T>) -> anyhow::Result<T> {
    let mut since = None;
    loop {
        TRIES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match look() {
            Err(e) if since.get_or_insert_with(Instant::now).elapsed() < limit => {
                tracing::debug!("looking at all processes again: {e:#}");
                std::thread::sleep(Duration::from_millis(5));
            }
            done => return done,
        }
    }
}

/// `read` the process at `dir`, a folder in `/proc`. Its first thread may have ended while others
/// run on, and hold everything then: those are read instead. One that can't be read is an error,
/// unless it has ended.
pub fn read_live(
    dir: &Path,
    mut read: impl FnMut(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let threads = if has_ended(dir)? {
        live_threads(dir)?
    } else {
        vec![dir.to_owned()]
    };
    for t in threads {
        if let Err(e) = read(&t) {
            if !has_ended(&t)? || !live_threads(dir)?.is_empty() {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// The process or thread at `dir` is gone, or only a zombie.
fn has_ended(dir: &Path) -> std::io::Result<bool> {
    match std::fs::read(dir.join("status")) {
        // A name in it can be cut inside a letter.
        Ok(s) => Ok(String::from_utf8_lossy(&s)
            .lines()
            .filter_map(|l| l.strip_prefix("State:"))
            .any(|s| s.trim_start().starts_with(['Z', 'X']))),
        Err(e) if is_gone(&e) => Ok(true),
        // It may well run.
        Err(e) => Err(e),
    }
}

fn is_gone(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH))
}

/// The threads of the process at `dir` that still run.
fn live_threads(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let tasks = match std::fs::read_dir(dir.join("task")) {
        Ok(tasks) => tasks,
        Err(e) if is_gone(&e) => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let mut live = Vec::new();
    for t in tasks {
        let t = t?.path();
        if !has_ended(&t)? {
            live.push(t);
        }
    }
    Ok(live)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    /// Longer than any test runs.
    const LONG: Duration = Duration::from_secs(3600);
    const RUNS: &str = "R (running)";
    const ENDED: &str = "Z (zombie)";
    const OWN_MOUNTS: &str = "30 1 8:1 / / rw\n";

    fn say(dir: &Path, state: &str) {
        let uid = crate::fsutil::uid();
        let text =
            format!("Name:\tx\nState:\t{state}\nPPid:\t7\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n");
        // At once, and in place of a pipe too.
        fs::write(dir.join("new"), text).unwrap();
        fs::rename(dir.join("new"), dir.join("status")).unwrap();
    }

    /// A process (or thread) of this user at `dir` that holds `held`: a mount point there, and
    /// the folder it works in.
    fn process(dir: &Path, held: &str) {
        fs::create_dir_all(dir.join("fd")).unwrap();
        say(dir, RUNS);
        fs::write(dir.join("maps"), "").unwrap();
        fs::write(
            dir.join("mountinfo"),
            format!("{OWN_MOUNTS}31 30 8:9 / {held} rw\n"),
        )
        .unwrap();
        symlink(held, dir.join("cwd")).unwrap();
    }

    /// One of which only its state can be read.
    fn unreadable(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        say(dir, RUNS);
    }

    /// A folder like `/proc`, with the first process and this one.
    fn fake() -> tempfile::TempDir {
        let proc = tempfile::tempdir().unwrap();
        process(&proc.path().join("1"), "/");
        process(&proc.path().join("self"), "/");
        proc
    }

    /// Both lists must pass this. `look` makes one look at a folder like `/proc`, and gives the
    /// paths it found.
    pub fn check(look: impl Fn(&Path) -> anyhow::Result<Vec<PathBuf>>) {
        let (held, other) = (PathBuf::from("/tmp/held"), PathBuf::from("/tmp/other"));

        // The child of one that can't be read appears during the look, listed or not.
        let proc = fake();
        let (parent, child) = (proc.path().join("12"), proc.path().join("13"));
        unreadable(&parent);
        fs::remove_file(parent.join("status")).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(parent.join("status"))
            .status();
        assert!(made.unwrap().success());
        let asked = {
            let parent = parent.clone();
            std::thread::spawn(move || {
                // Opens when somebody asks for its state, who then waits for the answer.
                let mut to = fs::File::options()
                    .write(true)
                    .open(parent.join("status"))
                    .unwrap();
                process(&child, "/tmp/held");
                say(&parent, RUNS);
                std::io::copy(&mut fs::File::open(parent.join("status")).unwrap(), &mut to)
                    .unwrap();
            })
        };
        let mut tries = 0;
        let found = again(LONG, || {
            tries += 1;
            if tries == 2 {
                say(&parent, ENDED);
            }
            look(proc.path())
        });
        asked.join().unwrap();
        assert!(found.unwrap().contains(&held));
        assert_eq!(tries, 2, "the first look fails");

        // Nothing is kept from a look that failed after it found something.
        let proc = fake();
        let first = proc.path().join("12");
        process(&first, "/tmp/held");
        fs::remove_dir(first.join("fd")).unwrap();
        fs::write(proc.path().join("self/mountinfo"), "").unwrap();
        let mut tries = 0;
        let found = again(LONG, || {
            tries += 1;
            if tries == 2 {
                fs::remove_dir_all(&first).unwrap();
                fs::write(proc.path().join("self/mountinfo"), OWN_MOUNTS).unwrap();
                process(&proc.path().join("13"), "/tmp/other");
            }
            look(proc.path())
        })
        .unwrap();
        assert_eq!(tries, 2, "the first look fails");
        assert!(found.contains(&other), "{found:?}");
        assert!(!found.contains(&held), "{found:?}");

        // Its first thread has ended, another holds it.
        let proc = fake();
        let dir = proc.path().join("12");
        unreadable(&dir);
        unreadable(&dir.join("task/12"));
        process(&dir.join("task/14"), "/tmp/held");
        say(&dir, ENDED);
        say(&dir.join("task/12"), ENDED);
        assert!(look(proc.path()).unwrap().contains(&held));
        fs::remove_file(dir.join("task/14/mountinfo")).unwrap();
        fs::remove_dir(dir.join("task/14/fd")).unwrap();
        assert!(look(proc.path()).is_err(), "that thread can't be read");
        say(&dir.join("task/14"), ENDED);
        look(proc.path()).unwrap();

        // It never gets readable, or not even its state is.
        let proc = fake();
        let dir = proc.path().join("12");
        unreadable(&dir);
        for limit in [Duration::ZERO, Duration::from_millis(30)] {
            assert!(again(limit, || look(proc.path())).is_err());
        }
        fs::remove_file(dir.join("status")).unwrap();
        fs::create_dir(dir.join("status")).unwrap();
        assert!(look(proc.path()).is_err());
    }

    #[test]
    fn one_that_ends_while_it_is_read_is_fine_unless_a_thread_runs_on() {
        let proc = fake();
        let dir = proc.path().join("12");
        let ends = |dir: &Path| {
            say(dir, ENDED);
            Err(std::io::Error::other("no longer"))
        };
        unreadable(&dir);
        read_live(&dir, ends).unwrap();
        unreadable(&dir);
        unreadable(&dir.join("task/14"));
        assert!(read_live(&dir, ends).is_err());
        read_live(&dir, |dir| {
            fs::remove_dir_all(dir.parent().unwrap().parent().unwrap()).unwrap();
            Err(std::io::Error::other("gone"))
        })
        .unwrap();
    }

    #[test]
    fn a_state_that_cant_be_read_doesnt_mean_that_it_ended() {
        let proc = fake();
        let dir = proc.path().join("12");
        assert!(has_ended(&dir).unwrap(), "gone");
        fs::create_dir_all(dir.join("status")).unwrap();
        assert!(has_ended(&dir).is_err());
        fs::remove_dir(dir.join("status")).unwrap();
        for (state, ended) in [
            (RUNS, false),
            ("D (disk sleep)", false),
            (ENDED, true),
            ("X (dead)", true),
        ] {
            say(&dir, state);
            assert_eq!(has_ended(&dir).unwrap(), ended, "{state}");
        }
    }
}
