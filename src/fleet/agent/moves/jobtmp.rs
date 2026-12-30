//! A session's own tmp folder, `jobs/<id>/tmp` in its Claude Code profile, where Claude Code
//! tells it to put temporary files. The source's cleanup removes the job with `claude rm`, which
//! deletes the folder, so a move asks the session to save what it needs first and its check says
//! what is there. Only this one folder is looked at, by name and size, never by content. The
//! session's board ([`board::is_there`]) doesn't count: it is written anew on the new machine.

use std::io::ErrorKind;
use std::path::Path;

use crate::fleet::claude::{board, jobfiles::job_path};

/// The most files [`JobTmp::count`] counts.
const COUNT_MAX: u64 = 100_000;

/// What the folder holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobTmp {
    /// Everything in it but folders and the board; a link counts as itself and is never followed.
    pub files: u64,
    pub bytes: u64,
    /// The folder, or one in it, could not be read: there may be more.
    pub unreadable: bool,
    /// The count stopped at its limit.
    pub more: bool,
}

impl JobTmp {
    /// Whether nothing is lost with the folder. One that can't be read may hold files.
    pub fn is_empty(&self) -> bool {
        self.files == 0 && !self.unreadable
    }

    /// The files of job `job` in profile `cfg`, counted.
    pub fn count(cfg: &Path, job: &str) -> JobTmp {
        look(cfg, job, COUNT_MAX)
    }

    /// Whether job `job` in profile `cfg` has a file there, stopping at the first.
    pub fn any(cfg: &Path, job: &str) -> bool {
        !look(cfg, job, 1).is_empty()
    }
}

fn look(cfg: &Path, job: &str, max: u64) -> JobTmp {
    let mut found = JobTmp::default();
    let Some(tmp) = job_path(cfg, job).map(|d| d.join("tmp")) else {
        return found;
    };
    match std::fs::symlink_metadata(&tmp) {
        Ok(m) if m.is_dir() => {}
        // A link or a file in its place: what a link points to is not the job's.
        Ok(_) => return found,
        Err(e) => {
            found.unreadable = e.kind() != ErrorKind::NotFound;
            return found;
        }
    }
    let board = board::is_there(cfg, job).then(|| tmp.join(board::FILE));
    let mut dirs = vec![tmp];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            found.unreadable = true;
            continue;
        };
        for entry in entries {
            // An entry's own metadata: a link is not followed.
            let Ok((entry, meta)) = entry.and_then(|e| e.metadata().map(|m| (e, m))) else {
                found.unreadable = true;
                continue;
            };
            if meta.is_dir() {
                dirs.push(entry.path());
                continue;
            }
            if board.as_ref() == Some(&entry.path()) {
                continue;
            }
            if found.files == max {
                found.more = true;
                return found;
            }
            found.files += 1;
            found.bytes += meta.len();
            if max == 1 {
                return found;
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn a_missing_or_empty_folder_holds_nothing() {
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path();
        assert!(!JobTmp::any(cfg, "j1"));
        assert!(!JobTmp::any(cfg, ""));
        assert!(!JobTmp::any(cfg, "../j1"));
        std::fs::create_dir_all(cfg.join("jobs/j1/tmp/empty/deeper")).unwrap();
        // The job's other files, and another job's, are not its tmp folder's.
        std::fs::write(cfg.join("jobs/j1/state.json"), "{}").unwrap();
        std::fs::create_dir_all(cfg.join("jobs/j2/tmp")).unwrap();
        std::fs::write(cfg.join("jobs/j2/tmp/a"), "x").unwrap();
        assert!(!JobTmp::any(cfg, "j1"));
        assert_eq!(JobTmp::count(cfg, "j1"), JobTmp::default());
    }

    #[test]
    fn files_are_counted_and_links_not_followed() {
        let t = tempfile::tempdir().unwrap();
        let cfg = t.path().join("cfg");
        let out = t.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        for f in ["a", "b", "c"] {
            std::fs::write(out.join(f), "elsewhere").unwrap();
        }
        let tmp = cfg.join("jobs/j1/tmp");
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        std::fs::write(tmp.join("sub/x"), "12345").unwrap();
        assert!(JobTmp::any(&cfg, "j1"));
        symlink(&out, tmp.join("link")).unwrap();
        let n = JobTmp::count(&cfg, "j1");
        // The file and the link itself, none of the three behind it.
        assert_eq!((n.files, n.unreadable, n.more), (2, false, false));
        assert!(look(&cfg, "j1", 1).files == 1);

        // The folder itself a link: nothing of what it points to is the job's.
        std::fs::create_dir_all(cfg.join("jobs/j2")).unwrap();
        symlink(&out, cfg.join("jobs/j2/tmp")).unwrap();
        assert!(!JobTmp::any(&cfg, "j2"));
    }

    #[test]
    fn the_board_does_not_count() {
        let t = tempfile::tempdir().unwrap();
        let tmp = t.path().join("jobs/j1/tmp");
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        std::fs::write(tmp.join("board.json"), "{}").unwrap();
        assert!(JobTmp::any(t.path(), "j1"), "the session's own data");
        std::fs::write(tmp.join("board.json"), r#"{"v":1}"#).unwrap();
        assert!(!JobTmp::any(t.path(), "j1"));
        assert_eq!(JobTmp::count(t.path(), "j1"), JobTmp::default());
        // Another file of that name does, and so does what lies beside the board.
        std::fs::write(tmp.join("sub/board.json"), "{}").unwrap();
        assert!(JobTmp::any(t.path(), "j1"));
        std::fs::write(tmp.join("notes.md"), "x").unwrap();
        assert_eq!(JobTmp::count(t.path(), "j1").files, 2);
    }

    #[test]
    fn an_unreadable_folder_may_hold_files() {
        let t = tempfile::tempdir().unwrap();
        let tmp = t.path().join("jobs/j1/tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it anyway.
        let root = std::fs::read_dir(&tmp).is_ok();
        let (any, n) = (JobTmp::any(t.path(), "j1"), JobTmp::count(t.path(), "j1"));
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!((any, n.unreadable), (!root, !root));
    }
}
