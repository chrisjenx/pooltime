//! A session's board: the questions it has for its owner, which the session itself writes to
//! `board.json` in its job folder's `tmp` (`$CLAUDE_JOB_DIR/tmp/board.json`) and replaces on each
//! change. The agent reports only what a list needs ([`SessionBoard`]); a view fetches the file
//! itself, and the pictures and pages it names, as any other file of the session
//! (`agent::files`).
//!
//! Only a real file on a real path counts, so no file in a repository is a board: a link (the
//! file, its `tmp` or the job folder) is none. Code the session runs from there can still write
//! one, as it can do anything else the session can. The text is private: nothing here logs it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

use super::jobfiles::job_path;
use crate::fleet::agent::files::{version, Version};
use crate::fleet::proto::{hides, SessionBoard, SessionInfo};

/// The board's name in the `tmp` folder of a job.
pub const FILE: &str = "board.json";
/// The largest board read.
pub const MAX_BOARD: u64 = 256 << 10;
/// The longest title reported, in characters.
const MAX_TITLE: usize = 120;

/// The boards of one profile's sessions as last read, so a board is read again only when its file
/// changed.
#[derive(Default)]
pub struct Boards {
    /// By board file.
    read: Mutex<HashMap<PathBuf, Read>>,
}

/// A board file as last read.
struct Read {
    at: Version,
    /// What it says; `None`: not a board.
    board: Option<SessionBoard>,
    /// [`content`] of one that is no JSON, which was logged.
    broken: Option<String>,
}

impl std::fmt::Debug for Boards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Boards").finish_non_exhaustive()
    }
}

impl Boards {
    /// Set the board of each of `sessions`, all those of the profile at `config_dir`. A session
    /// without one costs a single look for the file.
    pub fn apply<'a>(
        &self,
        config_dir: &Path,
        sessions: impl IntoIterator<Item = &'a mut SessionInfo>,
    ) {
        let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
        let mut there = HashSet::new();
        for s in sessions {
            s.board = find(config_dir, &s.job_id).and_then(|(file, now)| {
                let board = match read.get(&file) {
                    Some(r) if r.at == now => r.board.clone(),
                    last => {
                        let (at, bytes) = open(&file)?;
                        let (board, broken) = match serde_json::from_slice(&bytes) {
                            Ok(json) => (summary(&json, &bytes, &file), None),
                            Err(e) => {
                                let of = content(&bytes);
                                // Its writer may touch it every minute: once per content.
                                if last.and_then(|r| r.broken.as_ref()) != Some(&of) {
                                    let (line, column) = (e.line(), e.column());
                                    tracing::debug!(job = %s.job_id, line, column, "a board is not readable as JSON");
                                }
                                (None, Some(of))
                            }
                        };
                        let r = Read {
                            at,
                            board: board.clone(),
                            broken,
                        };
                        read.insert(file.clone(), r);
                        board
                    }
                };
                there.insert(file);
                board
            });
        }
        read.retain(|file, _| there.contains(file));
    }
}

/// The files the board of job `job_id` names (each picture, each question's page), as written.
pub fn named(config_dir: &Path, job_id: &str) -> Vec<String> {
    let board = find(config_dir, job_id)
        .and_then(|(file, _)| open(&file))
        .and_then(|(_, bytes)| serde_json::from_slice(&bytes).ok())
        .filter(known);
    let Some(board) = board else {
        return Vec::new();
    };
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
    questions(&board)
        .flat_map(|q| {
            let pictures = q.get("pictures").and_then(Value::as_array);
            pictures
                .into_iter()
                .flatten()
                .map(|p| text(p.get("path")))
                .chain([text(q.get("page"))])
        })
        .flatten()
        .collect()
}

/// The board file of job `job_id` and its version, when it is a regular file of at most
/// [`MAX_BOARD`] in a `tmp` and a job folder that are no links either.
fn find(config_dir: &Path, job_id: &str) -> Option<(PathBuf, Version)> {
    let job = job_path(config_dir, job_id)?;
    let tmp = job.join("tmp");
    let file = tmp.join(FILE);
    let meta = file.symlink_metadata().ok()?;
    let folder = |d: &Path| d.symlink_metadata().is_ok_and(|m| m.is_dir());
    let real = meta.is_file() && meta.len() <= MAX_BOARD && folder(&job) && folder(&tmp);
    real.then(|| (file, version(&meta)))
}

/// The content of `file` and the version it is of, opened without following a link or waiting on
/// a pipe; `None` past [`MAX_BOARD`].
fn open(file: &Path) -> Option<(Version, Vec<u8>)> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(file)
        .ok()?;
    let meta = f.metadata().ok().filter(std::fs::Metadata::is_file)?;
    let mut bytes = Vec::new();
    f.take(MAX_BOARD + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_BOARD).then(|| (version(&meta), bytes))
}

/// Whether `board` is of the one format known (`"v": 1`).
fn known(board: &Value) -> bool {
    board.get("v").and_then(Value::as_u64) == Some(1)
}

/// What tells one content of a board from the next.
fn content(bytes: &[u8]) -> String {
    crate::release::sha256_hex(bytes)[..16].to_owned()
}

/// The board's questions: the entries with the two fields each must have.
fn questions(board: &Value) -> impl Iterator<Item = &Value> {
    let all = board.get("questions").and_then(Value::as_array);
    all.into_iter()
        .flatten()
        .filter(|q| ["id", "text"].iter().all(|k| q[*k].is_string()))
}

/// `board`, read from the `bytes` of `file`, as reported.
fn summary(board: &Value, bytes: &[u8], file: &Path) -> Option<SessionBoard> {
    if !known(board) {
        return None;
    }
    let open = |q: &&Value| match q.get("state") {
        None | Some(Value::Null) => true,
        Some(state) => state == "open",
    };
    Some(SessionBoard {
        title: title(board.get("title").and_then(Value::as_str).unwrap_or("")),
        waiting: u32::try_from(questions(board).filter(open).count()).unwrap_or(u32::MAX),
        version: content(bytes),
        path: file.to_str()?.to_owned(),
        extra: serde_json::Map::new(),
    })
}

/// `title` on one line of at most [`MAX_TITLE`] characters, without those that show nothing
/// themselves (text that turns direction or hides): it goes out with every report.
fn title(title: &str) -> String {
    let shown: String = title.chars().filter(|c| !hides(*c)).collect();
    let plain = shown.replace(char::is_control, " ");
    let one = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::fleet::proto::cut(one, MAX_TITLE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A config dir with a job `aaaa1111` that has a `tmp`.
    fn profile() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("jobs/aaaa1111/tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        (dir, tmp)
    }

    fn look(boards: &Boards, config_dir: &Path) -> Option<SessionBoard> {
        let mut s = SessionInfo {
            job_id: "aaaa1111".into(),
            ..Default::default()
        };
        boards.apply(config_dir, [&mut s]);
        s.board
    }

    fn seen(config_dir: &Path) -> Option<SessionBoard> {
        look(&Boards::default(), config_dir)
    }

    fn put(tmp: &Path, board: &Value) {
        crate::fsutil::atomic_write_relaxed(&tmp.join(FILE), board.to_string().as_bytes(), 0o600)
            .unwrap();
    }

    #[test]
    fn a_board_is_reported_with_its_open_questions() {
        let (dir, tmp) = profile();
        assert_eq!(seen(dir.path()), None);
        put(
            &tmp,
            &json!({"v": 1, "title": " shop\n", "at": 5, "later": {}, "questions": [
                {"id": "Q1", "text": "a", "state": "open"},
                {"id": "Q2", "text": "b"},
                {"id": "Q3", "text": "c", "state": null, "prepared": false},
                {"id": "Q4", "text": "d", "state": "kept", "answer": "yes"},
                {"id": "Q5", "text": "e", "state": "something newer"},
                {"id": "Q6"}, {"text": "no id"}, "junk", null,
            ]}),
        );
        let b = seen(dir.path()).unwrap();
        assert_eq!((b.title.as_str(), b.waiting), ("shop", 3));
        assert_eq!(b.path, tmp.join(FILE).to_str().unwrap());
        assert_eq!(b.version.len(), 16);
    }

    #[test]
    fn only_v_is_needed() {
        let (dir, tmp) = profile();
        for b in [json!({"v": 1}), json!({"v": 1, "title": 4, "questions": 5})] {
            put(&tmp, &b);
            let b = seen(dir.path()).unwrap();
            assert_eq!((b.title.as_str(), b.waiting), ("", 0));
        }
    }

    #[test]
    fn a_long_title_is_cut() {
        let (dir, tmp) = profile();
        put(&tmp, &json!({"v": 1, "title": "word ".repeat(1000)}));
        let title = seen(dir.path()).unwrap().title;
        assert!(title.chars().count() <= MAX_TITLE, "{title}");
        assert!(title.ends_with('…'), "{title}");
    }

    #[test]
    fn a_title_shows_only_what_can_be_seen() {
        for (said, shown) in [
            ("sh\u{200B}op\u{202E} cards\u{2066}", "shop cards"),
            ("\u{202E}\u{200B} \u{2066}\n\u{FEFF}", ""),
            ("caf\u{E9} \u{1F6D2}", "caf\u{E9} \u{1F6D2}"),
        ] {
            assert_eq!(title(said), shown);
        }
    }

    #[test]
    fn a_file_that_is_no_json_is_logged_once_per_content_and_without_its_text() {
        #[derive(Clone, Default)]
        struct Log(std::sync::Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Log {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        crate::test_support::ensure_callsites_stay_enabled();
        let log = Log::default();
        let to = log.clone();
        let sub = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || to.clone())
            .finish();
        let (dir, tmp) = profile();
        let (file, boards) = (tmp.join(FILE), Boards::default());
        let mut minute = 0;
        // Written, and touched a minute later as its writer does.
        let mut lines = |text: &str| {
            for _ in 0..2 {
                std::fs::write(&file, text).unwrap();
                minute += 1;
                let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(60 * minute);
                let f = std::fs::File::options().append(true).open(&file).unwrap();
                f.set_modified(at).unwrap();
                assert_eq!(look(&boards, dir.path()), None);
            }
            let said = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
            assert!(!said.contains("NEEDLE"), "{said}");
            assert_eq!(said.lines().count(), said.matches("aaaa1111").count());
            said.lines().count()
        };
        tracing::subscriber::with_default(sub, || {
            // Half an emoji, as text cut in the middle of one leaves it.
            assert_eq!(lines(r#"{"v":1,"title":"NEEDLE \ud83d"}"#), 1);
            assert_eq!(lines(r#"{"v":1,"title":"NEEDLE"#), 2);
            // Of a later format: nothing is wrong with it.
            assert_eq!(lines(r#"{"v":2,"title":"NEEDLE"}"#), 2);
        });
    }

    #[test]
    fn anything_else_is_no_board() {
        let (dir, tmp) = profile();
        let file = tmp.join(FILE);
        for text in [
            "",
            "junk",
            "[1]",
            "1",
            "{}",
            r#"{"v":2}"#,
            r#"{"v":"1"}"#,
            r#"{"v":1"#,
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(seen(dir.path()), None, "{text}");
        }
        // As large as may be, then one byte more.
        let mut big = json!({"v": 1}).to_string().into_bytes();
        big.resize(MAX_BOARD as usize, b' ');
        std::fs::write(&file, &big).unwrap();
        assert!(seen(dir.path()).is_some());
        big.push(b' ');
        std::fs::write(&file, &big).unwrap();
        assert_eq!(seen(dir.path()), None);
        // A folder, and a pipe nobody writes to (never waited on).
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(seen(dir.path()), None);
        std::fs::remove_dir(&file).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&file).status();
        assert!(made.unwrap().success());
        assert_eq!(seen(dir.path()), None);
        assert_eq!(open(&file), None);
    }

    #[test]
    fn a_board_reached_through_a_link_is_none() {
        use std::os::unix::fs::symlink;
        // A board in a repository.
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join("tmp")).unwrap();
        let board = json!({"v": 1, "questions": [{"id": "Q1", "text": "a", "page": "/p.html"}]});
        put(repo.path(), &board);
        put(&repo.path().join("tmp"), &board);
        let none = |dir: &Path| {
            assert_eq!(seen(dir), None);
            assert!(named(dir, "aaaa1111").is_empty());
        };

        let (dir, tmp) = profile();
        symlink(repo.path().join(FILE), tmp.join(FILE)).unwrap();
        none(dir.path());
        std::fs::remove_dir_all(&tmp).unwrap();
        symlink(repo.path(), &tmp).unwrap();
        none(dir.path());
        std::fs::remove_dir_all(dir.path().join("jobs/aaaa1111")).unwrap();
        symlink(repo.path(), dir.path().join("jobs/aaaa1111")).unwrap();
        none(dir.path());
    }

    #[test]
    fn a_board_is_read_again_only_when_its_file_changed() {
        let (dir, tmp) = profile();
        let boards = Boards::default();
        put(&tmp, &json!({"v": 1, "title": "one"}));
        let first = look(&boards, dir.path()).unwrap();
        // What was read is taken as it is while the file is the same.
        for r in boards.read.lock().unwrap().values_mut() {
            r.board.as_mut().unwrap().title = "kept".into();
        }
        assert_eq!(look(&boards, dir.path()).unwrap().title, "kept");
        // Of the same length: the content makes the version.
        put(&tmp, &json!({"v": 1, "title": "two"}));
        let second = look(&boards, dir.path()).unwrap();
        assert_eq!(second.title, "two");
        assert_ne!(first.version, second.version);
        // Written again as it was, it is the same board.
        put(&tmp, &json!({"v": 1, "title": "one"}));
        assert_eq!(look(&boards, dir.path()), Some(first.clone()));
        // Nor does a new time alone make another (its writer keeps touching it).
        let file = std::fs::File::options()
            .append(true)
            .open(tmp.join(FILE))
            .unwrap();
        file.set_modified(std::time::UNIX_EPOCH).unwrap();
        assert_eq!(look(&boards, dir.path()), Some(first));
        std::fs::remove_file(tmp.join(FILE)).unwrap();
        assert_eq!(look(&boards, dir.path()), None);
        assert!(boards.read.lock().unwrap().is_empty());
    }

    #[test]
    fn the_files_a_board_names() {
        let (dir, tmp) = profile();
        assert!(named(dir.path(), "aaaa1111").is_empty());
        put(
            &tmp,
            &json!({"v": 1, "questions": [
                {"id": "Q1", "text": "see /w/text.md", "detail": "/w/detail.md", "page": "/w/i.html",
                 "pictures": [{"path": "/w/1.png"}, {"caption": "/w/caption.png"}, 3]},
                {"id": "Q2", "text": "b", "state": "kept", "pictures": [{"path": "~/2.png"}]},
                {"id": "Q3", "text": "c", "pictures": "/w/3.png", "page": ["/w/3.html"]},
                {"id": "Q4", "text": "d", "from": null, "pictures": [], "page": null},
            ]}),
        );
        assert_eq!(
            named(dir.path(), "aaaa1111"),
            ["/w/1.png", "/w/i.html", "~/2.png"]
        );
        assert!(named(dir.path(), "../aaaa1111").is_empty());
    }
}
