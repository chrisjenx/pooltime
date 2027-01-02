//! Claude Code's own lock on the files it saves (watched with 2.1.358, `docs/spikes.md`).
//!
//! Before it saves one of [`NAMES`], Claude Code makes the folder `<file>.lock` beside it, reads
//! the file again, writes it and removes the folder. Who can't make the folder waits. One whose
//! modification time is more than [`STALE`] ago was left behind (a crash): whoever comes next
//! removes it. So a write of ours that is made without the lock can land between Claude Code's read
//! and its write, and is gone.
//!
//! What we leave behind, if pooltime is killed while it holds one, Claude Code clears away by the
//! same rule.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// The files Claude Code locks, by name. Not `settings.local.json` nor a job's `state.json`: those it
/// writes without. (So it does a project's `settings.json`, where a lock does no harm.)
const NAMES: [&str; 3] = [".claude.json", "settings.json", "pins.json"];
/// How old a lock is when Claude Code takes it for one left behind.
const STALE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(10);

/// What a writer does about a lock that somebody else holds.
#[derive(Debug, Clone, Copy)]
pub struct Busy {
    /// How long it waits for it, all tries together. The thread sleeps: async code may only wait
    /// on a blocking one.
    pub wait: Duration,
    /// Then: write without it, as Claude Code's own sessions do (what it is saving at that moment
    /// may undo the write; its own is looked for right before the rename), or don't write and say
    /// [`GaveUp`](super::WriteOutcome::GaveUp).
    pub write: bool,
}

impl Busy {
    /// For what nobody tries again, or what the next pass sees missing and writes again. Claude
    /// Code holds the lock for some milliseconds, so one held this long is a crashed one's.
    pub const WRITE: Busy = Busy {
        wait: Duration::from_secs(1),
        write: true,
    };
    /// For what is tried again by itself, where a lost write would be taken for the user's own
    /// change: config sync, entries that are on record as written.
    pub const LATER: Busy = Busy {
        write: false,
        ..Busy::WRITE
    };
    /// [`Busy::WRITE`] for what runs on an async thread, which must not sleep.
    pub const NO_WAIT: Busy = Busy {
        wait: Duration::ZERO,
        ..Busy::WRITE
    };
}

/// One particular lock folder. Not the inode alone: Linux gives a new folder that of the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Id {
    dev: u64,
    ino: u64,
    mtime: (i64, i64),
}

fn look(dir: &Path) -> Option<(Id, Duration)> {
    let m = fs::symlink_metadata(dir).ok()?;
    let id = Id {
        dev: m.dev(),
        ino: m.ino(),
        mtime: (m.mtime(), m.mtime_nsec()),
    };
    // Claude Code sets the time up to a second ahead: no age yet.
    let age = m
        .modified()
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok());
    Some((id, age.unwrap_or_default()))
}

/// The lock, held until this is dropped.
#[derive(Debug)]
pub(super) struct Held {
    dir: PathBuf,
    id: Id,
    /// By this machine's clock, which goes on while it sleeps; a network folder's may differ.
    since: SystemTime,
}

impl Held {
    /// Whether it is still ours, and will be for a while: others may take it once it is [`STALE`]
    /// (this machine slept, or the disk hung).
    pub(super) fn good(&self) -> bool {
        let age = self.since.elapsed().unwrap_or_default();
        age < STALE / 2 && look(&self.dir).is_some_and(|(id, _)| id == self.id)
    }
}

impl Drop for Held {
    /// Another may replace the folder between the look and the removal: some microseconds that a
    /// lock of this kind can't close, for Claude Code neither.
    fn drop(&mut self) {
        if look(&self.dir).is_some_and(|(id, _)| id == self.id) {
            let _ = fs::remove_dir(&self.dir);
        }
    }
}

#[derive(Debug)]
pub(super) enum Lock {
    Held(Held),
    /// Somebody else has it.
    Busy,
    /// Claude Code doesn't lock this file, or nobody can lock it here (a folder that can't be
    /// written, something else by the lock's name).
    None,
}

/// Claude Code's lock on `file`, waiting `wait` for it at most. It lies beside the path as given: with
/// a linked file, beside the link.
pub(super) fn take(file: &Path, wait: Duration) -> Lock {
    let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
        return Lock::None;
    };
    if !NAMES.contains(&name) {
        return Lock::None;
    }
    let dir = file.with_file_name(format!("{name}.lock"));
    let until = Instant::now() + wait;
    loop {
        let since = SystemTime::now();
        match fs::create_dir(&dir) {
            Ok(()) => {
                if let Some((id, _)) = look(&dir) {
                    return Lock::Held(Held { dir, id, since });
                }
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if let Some((left, age)) = look(&dir) {
                    // Looked at again right before: another may have cleared it and made its own.
                    if age > STALE && look(&dir).is_some_and(|(id, _)| id == left) {
                        match fs::remove_dir(&dir) {
                            Ok(()) => continue,
                            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                            Err(_) => return Lock::None,
                        }
                    }
                }
            }
            Err(_) => return Lock::None,
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Lock::Busy;
        }
        std::thread::sleep(POLL.min(left));
    }
}

#[cfg(test)]
mod tests {
    use super::super::{guarded_patch, Patch, WriteOutcome};
    use super::*;

    const NOT_NOW: Busy = Busy {
        write: false,
        ..Busy::NO_WAIT
    };

    fn profile() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join(".claude.json");
        fs::write(&file, "old").unwrap();
        let lock = d.path().join(".claude.json.lock");
        (d, file, lock)
    }

    /// A lock somebody else made `secs` ago.
    fn lock_aged(lock: &Path, secs: u64) {
        fs::create_dir(lock).unwrap();
        let at = SystemTime::now() - Duration::from_secs(secs);
        fs::File::open(lock).unwrap().set_modified(at).unwrap();
    }

    /// A lock in use: dated ahead, so that however slow the machine is it never looks left behind.
    fn lock_held(lock: &Path) {
        fs::create_dir(lock).unwrap();
        let at = SystemTime::now() + Duration::from_secs(3600);
        fs::File::open(lock).unwrap().set_modified(at).unwrap();
    }

    fn write(file: &Path, busy: Busy) -> WriteOutcome {
        guarded_patch(file, 0o600, 3, busy, |_| Ok(Patch::Write(b"new".to_vec()))).unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut all: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        all.sort();
        all
    }

    /// The loss of #983: Claude Code has read the file and not written it yet.
    #[test]
    fn a_write_waits_until_claude_code_has_saved_and_both_stay() {
        let (d, file, lock) = profile();
        lock_held(&lock);
        let read_by_claude = fs::read_to_string(&file).unwrap();
        let ours = std::thread::spawn({
            let file = file.clone();
            let busy = Busy {
                wait: Duration::from_secs(600),
                write: false,
            };
            move || {
                guarded_patch(&file, 0o600, 3, busy, |now| {
                    Ok(Patch::Write([now.unwrap(), b"+pooltime"].concat()))
                })
                .unwrap()
            }
        });
        // Its copy is written: all that is left is the lock.
        while !names(d.path())
            .iter()
            .any(|n| super::super::is_temp_name(n))
        {
            assert!(!ours.is_finished(), "it didn't wait");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
        fs::write(&file, format!("{read_by_claude}+claude")).unwrap();
        fs::remove_dir(&lock).unwrap();
        assert_eq!(ours.join().unwrap(), WriteOutcome::Written);
        assert_eq!(fs::read_to_string(&file).unwrap(), "old+claude+pooltime");
        assert_eq!(names(d.path()), [".claude.json"]);
    }

    #[test]
    fn a_held_lock_is_left_alone_and_the_caller_says_whether_to_write() {
        let (d, file, lock) = profile();
        lock_held(&lock);
        let held = look(&lock).unwrap().0;
        assert_eq!(write(&file, NOT_NOW), WriteOutcome::GaveUp);
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
        assert_eq!(write(&file, Busy::NO_WAIT), WriteOutcome::Written);
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        // Nothing to write: the lock doesn't matter.
        assert_eq!(write(&file, NOT_NOW), WriteOutcome::Unchanged);
        assert_eq!(look(&lock).unwrap().0, held);
        assert_eq!(names(d.path()), [".claude.json", ".claude.json.lock"]);
    }

    #[test]
    fn a_lock_left_behind_is_taken_over_by_claude_codes_rule() {
        let (d, file, lock) = profile();
        lock_aged(&lock, 20);
        assert_eq!(write(&file, NOT_NOW), WriteOutcome::Written);
        assert_eq!(names(d.path()), [".claude.json"]);

        // Something nobody can clear away must not keep the file from ever being written.
        lock_aged(&lock, 20);
        fs::write(lock.join("x"), "").unwrap();
        let at = SystemTime::now() - Duration::from_secs(20);
        fs::File::open(&lock).unwrap().set_modified(at).unwrap();
        fs::write(&file, "old").unwrap();
        assert_eq!(write(&file, NOT_NOW), WriteOutcome::Written);
        assert!(lock.join("x").exists());
    }

    #[test]
    fn the_lock_is_held_for_the_last_try_and_always_let_go() {
        let (d, file, lock) = profile();
        // Changed by one who takes no lock, after each read.
        let mut tries = 0;
        let out = guarded_patch(&file, 0o600, 2, NOT_NOW, |_| {
            assert_eq!(lock.exists(), tries == 2);
            tries += 1;
            fs::write(&file, "x".repeat(tries + 10)).unwrap();
            Ok(Patch::Write(b"new".to_vec()))
        });
        assert_eq!((out.unwrap(), tries), (WriteOutcome::GaveUp, 3));
        assert_eq!(names(d.path()), [".claude.json"]);

        let mut tries = 0;
        let out = guarded_patch(&file, 0o600, 1, NOT_NOW, |_| {
            tries += 1;
            anyhow::ensure!(tries == 1, "can't");
            fs::write(&file, "changed").unwrap();
            Ok(Patch::Write(b"new".to_vec()))
        });
        assert!(out.is_err());
        assert_eq!(names(d.path()), [".claude.json"]);
    }

    /// This machine slept while it held the lock, and Claude Code took it over.
    #[test]
    fn a_lock_lost_to_another_is_noticed_and_theirs_stays() {
        let (_d, file, lock) = profile();
        let Lock::Held(held) = take(&file, Duration::ZERO) else {
            panic!("not taken");
        };
        assert!(held.good());
        fs::remove_dir(&lock).unwrap();
        lock_aged(&lock, 1);
        assert!(!held.good());
        drop(held);
        assert!(lock.exists());
    }

    #[test]
    fn only_the_files_claude_code_locks_and_beside_the_link() {
        let (d, _, _) = profile();
        for name in ["settings.local.json", "state.json", "config"] {
            assert!(matches!(
                take(&d.path().join(name), Duration::ZERO),
                Lock::None
            ));
        }
        let (dots, linked) = (d.path().join("dots"), d.path().join("settings.json"));
        fs::create_dir(&dots).unwrap();
        fs::write(dots.join("s.json"), "old").unwrap();
        std::os::unix::fs::symlink(dots.join("s.json"), &linked).unwrap();
        lock_held(&d.path().join("settings.json.lock"));
        assert_eq!(write(&linked, NOT_NOW), WriteOutcome::GaveUp);
        fs::remove_dir(d.path().join("settings.json.lock")).unwrap();
        assert_eq!(write(&linked, NOT_NOW), WriteOutcome::Written);
        assert_eq!(fs::read_to_string(dots.join("s.json")).unwrap(), "new");
    }
}
