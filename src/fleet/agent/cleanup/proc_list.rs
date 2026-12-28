//! Reading every process in Linux's `/proc`, while they come and go. Fail closed: a process that
//! can't be read, and hasn't ended, makes the answer an error.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context};

/// How long to go on looking, after a first round, at processes that can't be read and for those
/// that others left behind. Ending takes milliseconds.
#[cfg(target_os = "linux")]
pub const LIMIT: Duration = Duration::from_secs(2);

/// Call `read` with the folder of every process in `proc` (`/proc`); of one whose first thread
/// has ended, with those of its threads that still run. `read` says whether it had to be read at
/// all: `false` for one that is nobody's business.
///
/// A process on its way out can't be read (or shows nothing) for a moment, while its state still
/// says that it runs: it is read again. One that ended unread may have left what it held to a
/// child, which existed by then but maybe not yet when the processes were listed. So they are
/// listed again after that, and those not read yet are read, until a round has neither. Processes
/// that appear after such a round are left out, or it would never end on a busy machine.
///
/// It is no snapshot. It misses what a process hands to a child and lets go of before it is read
/// itself; what one that ends unread had handed to one already read; and a child whose number
/// starts from the bottom again during a listing. So whoever deletes must look more than once.
pub fn read_all(
    proc: &Path,
    limit: Duration,
    mut read: impl FnMut(&Path) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    // When each process that needs no more reading started, by its number: numbers are reused.
    let mut done: HashMap<u64, u64> = HashMap::new();
    let mut since = None;
    loop {
        let (mut failed, mut ended) = (None, false);
        let mut listed = processes(proc)?;
        // Those not read yet first, before they end too.
        listed.sort_by_key(|(pid, _)| (done.contains_key(pid), *pid));
        for (pid, dir) in listed {
            let known = done.get(&pid).copied();
            match stat(&dir) {
                Ok(None) => ended |= known.is_none(),
                Ok(Some(s)) if known == Some(s.start) => {}
                Ok(Some(s)) => match look(&dir, &s, &mut read) {
                    Ok(was_read) => {
                        done.insert(pid, s.start);
                        ended |= !was_read;
                    }
                    Err(e) => failed = Some(e),
                },
                Err(e) => failed = Some(e),
            }
        }
        if failed.is_none() && !ended {
            return Ok(());
        }
        let late = since.get_or_insert_with(Instant::now).elapsed() >= limit;
        match failed {
            Some(e) if late => return Err(e),
            Some(_) => std::thread::sleep(Duration::from_millis(10)),
            None if late => bail!("processes end faster than they can be read"),
            None => {}
        }
    }
}

/// Numbers and folders of the processes in `proc`.
fn processes(proc: &Path) -> std::io::Result<Vec<(u64, PathBuf)>> {
    let mut all = Vec::new();
    for e in std::fs::read_dir(proc)? {
        let e = e?;
        if let Some(pid) = e.file_name().to_str().and_then(|n| n.parse().ok()) {
            all.push((pid, e.path()));
        }
    }
    Ok(all)
}

/// Read the process at `dir`, which `was` so a moment ago. `false` when it ended unread.
fn look(
    dir: &Path,
    was: &Stat,
    read: &mut impl FnMut(&Path) -> anyhow::Result<bool>,
) -> anyhow::Result<bool> {
    // The first thread may have ended while others run on: they hold everything then.
    let threads = if was.over {
        live_threads(dir)?
    } else {
        vec![(dir.to_owned(), was.start)]
    };
    if threads.is_empty() {
        return Ok(false);
    }
    for (thread, start) in threads {
        let told = read(&thread);
        // One that has begun to end may have shown nothing, without an error.
        let whole =
            |s: Stat| s.start == start && (matches!(told, Ok(false)) || !s.over && !s.ending);
        if stat(&thread)?.is_some_and(whole) {
            told?;
            continue;
        }
        let ended = match stat(dir)? {
            None => true,
            Some(s) => s.start != was.start || s.over && live_threads(dir)?.is_empty(),
        };
        if ended {
            return Ok(false);
        }
        return Err(told
            .err()
            .unwrap_or_else(|| anyhow!("{} is ending", thread.display())));
    }
    Ok(true)
}

/// What `/proc/<pid>/stat` says of a process or a thread.
struct Stat {
    /// Only a zombie.
    over: bool,
    /// On its way out: the kernel's `PF_EXITING`.
    ending: bool,
    /// When it started, in ticks since the system did.
    start: u64,
}

/// `None` when there is no such process or thread any more.
fn stat(dir: &Path) -> anyhow::Result<Option<Stat>> {
    let what = || format!("{}/stat", dir.display());
    match std::fs::read(dir.join("stat")) {
        Ok(text) => parse_stat(&String::from_utf8_lossy(&text))
            .with_context(|| format!("{} is unlike any known one", what()))
            .map(Some),
        Err(_) if gone(dir) => Ok(None),
        Err(e) => Err(e).with_context(what),
    }
}

fn parse_stat(text: &str) -> Option<Stat> {
    const PF_EXITING: u64 = 0x4;
    // The name before it can hold anything, brackets and spaces too.
    let f: Vec<&str> = text[text.rfind(')')? + 1..].split_whitespace().collect();
    Some(Stat {
        over: f.first()?.starts_with(['Z', 'X']),
        ending: f.get(6)?.parse::<u64>().ok()? & PF_EXITING != 0,
        start: f.get(19)?.parse().ok()?,
    })
}

/// Not only unreadable.
fn gone(dir: &Path) -> bool {
    matches!(dir.symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound)
}

/// The threads of the process at `dir` that still run, and when they started.
fn live_threads(dir: &Path) -> anyhow::Result<Vec<(PathBuf, u64)>> {
    let tasks =
        std::fs::read_dir(dir.join("task")).and_then(Iterator::collect::<Result<Vec<_>, _>>);
    let tasks = match tasks {
        Ok(t) => t,
        Err(_) if gone(dir) => return Ok(vec![]),
        Err(e) => return Err(e).with_context(|| format!("{}/task", dir.display())),
    };
    let mut live = Vec::new();
    for t in tasks {
        match stat(&t.path())? {
            Some(s) if !s.over => live.push((t.path(), s.start)),
            Some(_) => {}
            None if gone(dir) => return Ok(vec![]),
            // It may have started another.
            None => bail!("a thread of {} just ended", dir.display()),
        }
    }
    Ok(live)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    /// What somebody holds in every case of [`handovers`]: it is open, and a mount point.
    pub const HELD: &str = "/tmp/held";
    /// Longer than any test runs.
    const LONG: Duration = Duration::from_secs(3600);

    const RUNS: &str = "R 0";
    const ENDING: &str = "R 4";
    const OVER: &str = "Z 4";

    fn stat_text(state: &str, start: u64) -> String {
        let (state, flags) = state.split_once(' ').unwrap();
        format!("12 (a) b) {state} 7 0 0 0 0 {flags} 0 0 0 0 0 0 0 0 0 0 0 0 {start} 0 0\n")
    }

    /// A process (or thread) of this user at `dir`, that can be read.
    fn process(dir: &Path, start: u64, holds: bool) {
        for d in ["fd", "task"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        let uid = crate::fsutil::uid();
        let status = format!("Name:\tx\nPPid:\t7\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n");
        fs::write(dir.join("stat"), stat_text(RUNS, start)).unwrap();
        fs::write(dir.join("status"), status).unwrap();
        fs::write(dir.join("maps"), "").unwrap();
        for l in ["cwd", "root", "exe"] {
            symlink("/", dir.join(l)).unwrap();
        }
        let mut mounts = String::from("30 1 8:1 / / rw\n");
        if holds {
            symlink(HELD, dir.join("fd/3")).unwrap();
            mounts += &format!("31 30 8:9 / {HELD} rw\n");
        }
        fs::write(dir.join("mountinfo"), mounts).unwrap();
    }

    /// One of which nothing but its state can be read.
    fn unreadable(dir: &Path) {
        process(dir, 1, false);
        fs::remove_file(dir.join("mountinfo")).unwrap();
        fs::remove_dir(dir.join("fd")).unwrap();
    }

    /// A folder like `/proc`, with this process and the first one, which is another user's.
    pub fn fake() -> tempfile::TempDir {
        let proc = tempfile::tempdir().unwrap();
        for p in ["1", "self"] {
            process(&proc.path().join(p), 1, false);
        }
        let other = "Name:\tinit\nPPid:\t0\nUid:\t4294967294\t4294967294\n";
        fs::write(proc.path().join("1/status"), other).unwrap();
        proc
    }

    /// The folder of the process with a number.
    type At<'a> = &'a dyn Fn(u32) -> PathBuf;
    type Step = (String, Box<dyn FnOnce() + Send>);

    fn says(state: &str, start: u64) -> Step {
        then(state, start, || {})
    }

    /// `act` is done when it is asked, before it answers.
    fn then(state: &str, start: u64, act: impl FnOnce() + Send + 'static) -> Step {
        (stat_text(state, start), Box::new(act))
    }

    /// The process at `dir` answers one question for its state after the other so, and all later
    /// ones as the last. Each is a pipe, and what comes next is in place before it answers: no
    /// matter how slow anything is, everything happens in this order.
    fn answers(dir: &Path, steps: Vec<Step>) {
        let dir = dir.to_owned();
        let nth = move |i: usize| match i {
            0 => dir.join("stat"),
            i => dir.join(format!("stat-{i}")),
        };
        fs::remove_file(nth(0)).unwrap();
        for i in 0..steps.len() {
            let made = std::process::Command::new("mkfifo").arg(nth(i)).status();
            assert!(made.unwrap().success());
        }
        fs::write(nth(steps.len()), &steps.last().unwrap().0).unwrap();
        // Never waited for: with fewer questions it stays at one of the pipes.
        std::thread::spawn(move || {
            use std::io::Write;
            for (i, (text, act)) in steps.into_iter().enumerate() {
                let mut to = fs::File::options().write(true).open(nth(0)).unwrap();
                act();
                fs::rename(nth(i + 1), nth(0)).unwrap();
                to.write_all(text.as_bytes()).unwrap();
            }
        });
    }

    /// Ways in which what holds [`HELD`] escapes one look at each process of one list. Only the
    /// last can be told in one round.
    fn handovers() -> Vec<(&'static str, tempfile::TempDir)> {
        let mut all = Vec::new();
        let mut case = |name, set: &dyn Fn(At<'_>)| {
            let proc = fake();
            let top = proc.path().to_owned();
            set(&move |pid| top.join(pid.to_string()));
            all.push((name, proc));
        };
        // Asked before it is read, and twice after that failed.
        let one_round = || (0..3).map(|_| says(RUNS, 1)).collect::<Vec<Step>>();
        case("its parent can't be read, then has ended", &|at| {
            unreadable(&at(12));
            let child = at(13);
            let mut steps = one_round();
            steps.push(then(OVER, 1, move || process(&child, 1, true)));
            answers(&at(12), steps);
        });
        case("its parent is gone before it is read", &|at| {
            process(&at(11), 1, false);
            process(&at(12), 1, false);
            let (parent, child) = (at(12), at(13));
            let act = move || {
                process(&child, 1, true);
                fs::remove_dir_all(&parent).unwrap();
            };
            answers(&at(11), vec![then(RUNS, 1, act)]);
        });
        case("its parent is a zombie before it is read", &|at| {
            unreadable(&at(12));
            let child = at(13);
            let act = move || process(&child, 1, true);
            answers(&at(12), vec![then(OVER, 1, act)]);
        });
        case("its parent and its parent's parent end unread", &|at| {
            unreadable(&at(12));
            let (parent, child) = (at(13), at(14));
            let act = move || {
                unreadable(&parent);
                let act = move || process(&child, 1, true);
                answers(&parent, vec![then(OVER, 1, act)]);
            };
            answers(&at(12), vec![then(OVER, 1, act)]);
        });
        case("its parent shows nothing, as it is ending", &|at| {
            process(&at(12), 1, false);
            let child = at(13);
            let steps = vec![
                says(RUNS, 1),
                says(ENDING, 1),
                says(ENDING, 1),
                then(OVER, 1, move || process(&child, 1, true)),
            ];
            answers(&at(12), steps);
        });
        case("it has the number of one that was read", &|at| {
            unreadable(&at(11));
            process(&at(12), 1, false);
            let same = at(12);
            let mut steps = one_round();
            steps.push(then(OVER, 1, move || {
                fs::remove_dir_all(&same).unwrap();
                process(&same, 2, true);
            }));
            answers(&at(11), steps);
        });
        case("its parent's number is another's during the look", &|at| {
            process(&at(12), 1, false);
            let child = at(13);
            let new = then(RUNS, 2, move || process(&child, 1, true));
            answers(&at(12), vec![says(RUNS, 1), new]);
        });
        case("it is a thread, and the first one ends", &|at| {
            unreadable(&at(12));
            process(&at(12).join("task/14"), 1, true);
            answers(&at(12), vec![says(RUNS, 1), says(OVER, 1)]);
        });
        case("it is a thread, and the first one has ended", &|at| {
            unreadable(&at(12));
            process(&at(12).join("task/12"), 1, false);
            process(&at(12).join("task/14"), 1, true);
            for first in [at(12), at(12).join("task/12")] {
                fs::write(first.join("stat"), stat_text(OVER, 1)).unwrap();
            }
        });
        all
    }

    /// Processes of which something can't be told, for as long as one looks.
    fn unknowable() -> Vec<(&'static str, tempfile::TempDir)> {
        let case = |name| {
            let proc = fake();
            let dir = proc.path().join("12");
            unreadable(&dir);
            let stat = dir.join("stat");
            match name {
                "its state" => {
                    fs::remove_file(&stat).unwrap();
                    fs::create_dir(&stat).unwrap();
                }
                "its threads" => {
                    fs::write(&stat, stat_text(OVER, 1)).unwrap();
                    fs::remove_dir(dir.join("task")).unwrap();
                }
                _ => {}
            }
            (name, proc)
        };
        ["what it holds", "its state", "its threads"]
            .map(case)
            .into()
    }

    /// `look` (at a folder like `/proc`, for so long) finds [`HELD`] in every case. Without the
    /// time to, it is an error, and never that nobody holds it.
    pub fn check(look: impl Fn(&Path, Duration) -> anyhow::Result<bool>) {
        for (name, proc) in handovers() {
            let found = look(proc.path(), LONG).unwrap_or_else(|e| panic!("{name}: {e:#}"));
            assert!(found, "{name}");
        }
        let mut cases = handovers();
        let (name, proc) = cases.pop().unwrap();
        assert!(look(proc.path(), Duration::ZERO).unwrap(), "{name}");
        for (name, proc) in cases {
            assert!(look(proc.path(), Duration::ZERO).is_err(), "{name}");
        }
        for (name, proc) in unknowable() {
            for limit in [Duration::ZERO, Duration::from_millis(30)] {
                assert!(look(proc.path(), limit).is_err(), "{name} can't be read");
            }
        }
        assert!(!look(fake().path(), Duration::ZERO).unwrap(), "nobody");
    }

    #[test]
    fn an_old_zombie_costs_one_round_and_nothing_is_read_twice() {
        let proc = fake();
        unreadable(&proc.path().join("12"));
        fs::write(proc.path().join("12/stat"), stat_text(OVER, 1)).unwrap();
        process(&proc.path().join("13"), 1, false);
        let mut read = Vec::new();
        read_all(proc.path(), LONG, |dir| {
            read.push(dir.file_name().unwrap().to_owned());
            Ok(true)
        })
        .unwrap();
        assert_eq!(read, ["1", "13"]);
    }

    #[test]
    fn one_that_is_nobodys_business_may_be_ending() {
        let proc = fake();
        process(&proc.path().join("12"), 1, false);
        fs::write(proc.path().join("12/stat"), stat_text(ENDING, 1)).unwrap();
        let ours = |dir: &Path| Ok(!dir.ends_with("12"));
        read_all(proc.path(), Duration::ZERO, ours).unwrap();
        let e = read_all(proc.path(), Duration::ZERO, |_| Ok(true)).unwrap_err();
        assert!(e.to_string().contains("is ending"), "{e:#}");
    }
}
