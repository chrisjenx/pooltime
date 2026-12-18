//! Live transcripts: while a view watches a session ([`Command::TranscriptWatch`] leases), tail
//! its JSONL (and its subagents') on this machine and post new entries to the server. The only
//! loop is a local file-size check; it runs only while a lease is held.
//!
//! [`Command::TranscriptWatch`]: crate::fleet::proto::Command::TranscriptWatch

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::fleet::claude::transcript::{
    must_reset, page_after, page_before, size_of, subagent_dir, subagent_id,
};
use crate::fleet::transcript::{TranscriptEntry, TranscriptPush, MAX_PAGE};

/// How often the files are checked for growth.
pub const TICK: Duration = Duration::from_millis(250);
/// Most entries in one post; the rest follow on the next tick.
const MAX_PUSH: usize = 400;
/// Roughly the most bytes of entries in one post (a page is at most 256 KiB more), well under the
/// server's 1 MiB limit on a post.
const PUSH_BYTES: usize = 512 * 1024;

/// Lease deadlines by session id; a tail stops once its lease passes.
static LEASES: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);

fn leases() -> std::sync::MutexGuard<'static, HashMap<String, Instant>> {
    LEASES.lock().unwrap_or_else(|p| p.into_inner())
}

/// Take or extend the lease on `session_id`; true when a new tail should start.
pub fn lease(session_id: &str, secs: u32, now: Instant) -> bool {
    let deadline = now + Duration::from_secs(u64::from(secs.clamp(5, 300)));
    let mut l = leases();
    match l.get_mut(session_id) {
        Some(d) if *d > now => {
            *d = (*d).max(deadline);
            false
        }
        _ => {
            l.insert(session_id.to_owned(), deadline);
            true
        }
    }
}

/// Drop the lease on `session_id` (its tail could not start).
pub fn release(session_id: &str) {
    leases().remove(session_id);
}

fn leased(session_id: &str, now: Instant) -> bool {
    let mut l = leases();
    match l.get(session_id) {
        Some(d) if *d > now => true,
        _ => {
            l.remove(session_id);
            false
        }
    }
}

/// The transcript file last read for each session (by the id it is reported under). A view's
/// byte offsets belong to the file they were read from; a resume or compaction gives the
/// session a new file under the same id, so an offset into the old one must not be used in the
/// new one. Lost on restart: offsets are then trusted as before.
static FILES: LazyLock<Mutex<HashMap<String, PathBuf>>> = LazyLock::new(Default::default);
/// Sessions remembered in [`FILES`] before it starts over.
const MAX_FILES: usize = 1024;

/// Remember that `session_id`'s transcript is `main` now; whether a different file was read for
/// it before (so offsets a view has are into that other file).
pub fn note_file(session_id: &str, main: &Path) -> bool {
    let mut f = FILES.lock().unwrap_or_else(|p| p.into_inner());
    if f.len() >= MAX_FILES && !f.contains_key(session_id) {
        f.clear();
    }
    match f.insert(session_id.to_owned(), main.to_path_buf()) {
        Some(old) => old != main,
        None => false,
    }
}

/// A tail's first cursor: from `after` in `main`, unless `session_id` was last read from another
/// file ([`note_file`]), when `after` is an offset into that file: then a reset to `main`.
pub fn start_cursor(session_id: &str, main: PathBuf, after: u64) -> Cursor {
    if note_file(session_id, &main) {
        Cursor::moved_to(main)
    } else {
        Cursor::new(main, after)
    }
}

/// Where a tail has read up to: the main file and each subagent file.
#[derive(Clone, Debug)]
pub struct Cursor {
    pub main: PathBuf,
    pub after: u64,
    subs: HashMap<PathBuf, u64>,
}

impl Cursor {
    /// Start at `after` in `main`; subagent files that exist now are followed from their end
    /// (their history is paged on demand), new ones from the start.
    pub fn new(main: PathBuf, after: u64) -> Cursor {
        let mut subs = HashMap::new();
        for p in subagent_files(&main) {
            let len = std::fs::metadata(&p).map_or(0, |m| m.len());
            subs.insert(p, len);
        }
        Cursor { main, after, subs }
    }

    /// A cursor on the session's new file `main` (a resume or compaction moved its transcript):
    /// its next read is a reset to that file's newest page, which replaces what the view has.
    pub fn moved_to(main: PathBuf) -> Cursor {
        Cursor::new(main, u64::MAX)
    }

    /// New entries since the last commit, and the cursor that would follow them. When the
    /// session's conversation was rewound past the cursor (or its file rewritten), the batch is
    /// a reset: the newest page of the session, to replace what the view has.
    pub fn read(&self) -> (Batch, Cursor) {
        let mut batch = Batch::default();
        let mut bytes = 0;
        let mut next = Cursor {
            main: self.main.clone(),
            after: self.after,
            subs: self.subs.clone(),
        };
        let entries = &mut batch.entries;
        if must_reset(&self.main, self.after) {
            if let Ok(page) = page_before(&self.main, None, None, None) {
                bytes += page.entries.iter().map(size_of).sum::<usize>();
                *entries = page.entries;
                batch.reset = true;
                batch.before = page.before;
                next.after = page.after;
            }
        } else {
            next.after = drain(&self.main, self.after, None, entries, &mut bytes);
        }
        for p in subagent_files(&self.main) {
            if entries.len() >= MAX_PUSH || bytes >= PUSH_BYTES {
                break;
            }
            let Some(id) = subagent_id(&p) else { continue };
            let from = self.subs.get(&p).copied().unwrap_or(0);
            let to = drain(&p, from, Some(&id), entries, &mut bytes);
            next.subs.insert(p, to);
        }
        (batch, next)
    }
}

/// What one read found: new entries, or a reset (the newest page, older entries before
/// `before`).
#[derive(Debug, Default)]
pub struct Batch {
    pub entries: Vec<TranscriptEntry>,
    pub reset: bool,
    pub before: Option<u64>,
}

fn subagent_files(main: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(subagent_dir(main)) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| subagent_id(p).is_some())
        .collect();
    v.sort();
    v
}

/// Append the entries of `path` from `after` on (up to [`MAX_PUSH`] entries and about
/// [`PUSH_BYTES`] in all); the new offset.
fn drain(
    path: &Path,
    after: u64,
    agent: Option<&str>,
    out: &mut Vec<TranscriptEntry>,
    bytes: &mut usize,
) -> u64 {
    let len = std::fs::metadata(path).map_or(0, |m| m.len());
    if len == after {
        return after;
    }
    let mut at = after;
    while out.len() < MAX_PUSH && *bytes < PUSH_BYTES {
        let Ok(page) = page_after(path, at, Some(MAX_PAGE), agent) else {
            break;
        };
        *bytes += page.entries.iter().map(size_of).sum::<usize>();
        out.extend(page.entries);
        at = page.after;
        if !page.more {
            break;
        }
    }
    at
}

/// How often (in ticks) a tail asks which file the session's transcript is now.
const LOCATE_EVERY: u32 = 8;

/// Where the session's transcript is now; `None` when that can't be told.
pub type Locate = std::sync::Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;

/// Follow `cursor` while the lease on `session_id` holds, handing each batch to `post` (which
/// returns whether it was delivered; undelivered entries are read again next tick).
pub async fn run<F, Fut>(session_id: String, cursor: Cursor, post: F)
where
    F: FnMut(TranscriptPush) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    run_following(session_id, cursor, post, std::sync::Arc::new(|| None)).await;
}

/// [`run`], asking `locate` every so often where the session's transcript is: when a resume or
/// compaction moved it to another file (the session keeps its id), the tail moves there and
/// posts a reset.
pub async fn run_following<F, Fut>(session_id: String, cursor: Cursor, mut post: F, locate: Locate)
where
    F: FnMut(TranscriptPush) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let mut cursor = cursor;
    let mut ticks = 0u32;
    while leased(&session_id, Instant::now()) {
        tokio::time::sleep(TICK).await;
        ticks = ticks.wrapping_add(1);
        let check = ticks.is_multiple_of(LOCATE_EVERY);
        let current = cursor;
        let locate = locate.clone();
        let (batch, next, current) = match tokio::task::spawn_blocking(move || {
            let current = match check.then(|| locate()).flatten() {
                Some(main) if main != current.main => {
                    tracing::debug!("the session's transcript moved to another file: following it");
                    Cursor::moved_to(main)
                }
                _ => current,
            };
            let (b, n) = current.read();
            (b, n, current)
        })
        .await
        {
            Ok(r) => r,
            Err(_) => {
                // The read panicked: give the lease up so the view's next renewal starts over.
                release(&session_id);
                return;
            }
        };
        if batch.entries.is_empty() && !batch.reset {
            cursor = next;
            continue;
        }
        let push = TranscriptPush {
            entries: batch.entries,
            after: next.after,
            reset: batch.reset,
            before: batch.before,
        };
        cursor = if post(push).await { next } else { current };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::claude::transcript::sample;
    use std::io::Write;
    use std::sync::Arc;

    #[test]
    fn leases_extend_and_expire() {
        let now = Instant::now();
        assert!(lease("lease-test", 10, now));
        assert!(!lease("lease-test", 10, now + Duration::from_secs(5)));
        assert!(leased("lease-test", now + Duration::from_secs(14)));
        assert!(!leased("lease-test", now + Duration::from_secs(16)));
        assert!(
            lease("lease-test", 10, now + Duration::from_secs(16)),
            "an expired lease starts anew"
        );
    }

    #[test]
    fn a_rewind_under_the_tail_is_posted_as_a_reset() {
        use crate::fleet::claude::chain::sample as b;
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("s.jsonl");
        let rows = b::branched();
        std::fs::write(&main, b::jsonl(&rows[..18])).unwrap();
        let cursor = Cursor::new(main.clone(), 0);
        let (batch, cursor) = cursor.read();
        assert!(!batch.reset);
        assert!(batch.entries.iter().any(|e| e.uuid == b::u(21)));
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&main)
            .unwrap();
        f.write_all(b::jsonl(&rows[18..]).as_bytes()).unwrap();
        let (batch, cursor) = cursor.read();
        assert!(batch.reset, "the view has a dead branch");
        assert!(batch.entries.iter().all(|e| e.uuid != b::u(21)));
        assert_eq!(batch.entries.last().unwrap().uuid, b::u(32));
        assert_eq!(cursor.after, std::fs::metadata(&main).unwrap().len());
        let (batch, _) = cursor.read();
        assert!(!batch.reset && batch.entries.is_empty());
    }

    #[test]
    fn an_offset_into_the_old_file_resets_onto_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let rows = sample::session();
        let old = dir.path().join("old.jsonl");
        let new = dir.path().join("new.jsonl");
        std::fs::write(&old, sample::jsonl(&rows[..4])).unwrap();
        std::fs::write(&new, sample::jsonl(&rows[..2])).unwrap();
        let sid = "file-offset-test";
        // The view read the old file up to its end.
        let at = std::fs::metadata(&old).unwrap().len();
        let (batch, _) = start_cursor(sid, old.clone(), at).read();
        assert!(!batch.reset && batch.entries.is_empty());
        // A resume moved the session to a new file: its offset means nothing there.
        let (batch, next) = start_cursor(sid, new.clone(), at / 3).read();
        assert!(batch.reset, "a reset, not a read from the old offset");
        assert_eq!(next.after, std::fs::metadata(&new).unwrap().len());
        // The same file again: the offset is used.
        let (batch, _) = start_cursor(sid, new.clone(), next.after).read();
        assert!(!batch.reset && batch.entries.is_empty());
        // A session never read here: the offset is trusted.
        let (batch, _) = start_cursor("file-offset-test-2", new.clone(), next.after).read();
        assert!(!batch.reset);
    }

    #[tokio::test]
    async fn a_tail_follows_the_session_onto_its_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.jsonl");
        let new = dir.path().join("new.jsonl");
        let rows = sample::session();
        std::fs::write(&old, sample::jsonl(&rows[..2])).unwrap();
        let start = std::fs::metadata(&old).unwrap().len();
        let sid = "tail-follow-test".to_owned();
        assert!(lease(&sid, 30, Instant::now()));
        let at: Arc<Mutex<PathBuf>> = Arc::new(Mutex::new(old.clone()));
        let where_now = at.clone();
        let got: Arc<Mutex<Vec<TranscriptPush>>> = Arc::default();
        let sink = got.clone();
        let task = tokio::spawn(run_following(
            sid.clone(),
            Cursor::new(old.clone(), start),
            move |p| {
                let sink = sink.clone();
                async move {
                    sink.lock().unwrap().push(p);
                    true
                }
            },
            Arc::new(move || Some(where_now.lock().unwrap().clone())),
        ));
        // A resume: the job runs a new transcript file now.
        std::fs::write(&new, sample::jsonl(&rows[..4])).unwrap();
        *at.lock().unwrap() = new.clone();
        for _ in 0..80 {
            if got.lock().unwrap().iter().any(|p| p.reset) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        leases().remove(&sid);
        task.await.unwrap();
        let pushes = got.lock().unwrap();
        let reset = pushes
            .iter()
            .find(|p| p.reset)
            .expect("a reset to the new file");
        assert!(reset.entries.iter().any(|e| e.uuid == "a1"));
        assert_eq!(reset.after, std::fs::metadata(&new).unwrap().len());
    }

    #[tokio::test]
    async fn new_lines_and_subagent_files_are_posted_once() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("s.jsonl");
        let rows = sample::session();
        std::fs::write(&main, sample::jsonl(&rows[..2])).unwrap();
        let start = std::fs::metadata(&main).unwrap().len();
        let sid = "tail-test".to_owned();
        assert!(lease(&sid, 30, Instant::now()));
        let got: Arc<Mutex<Vec<TranscriptPush>>> = Arc::default();
        let sink = got.clone();
        let fail_first = Arc::new(Mutex::new(true));
        let task = tokio::spawn(run(
            sid.clone(),
            Cursor::new(main.clone(), start),
            move |p| {
                let sink = sink.clone();
                let fail_first = fail_first.clone();
                async move {
                    let mut f = fail_first.lock().unwrap();
                    if *f {
                        *f = false;
                        return false; // the server was away: retried next tick
                    }
                    sink.lock().unwrap().push(p);
                    true
                }
            },
        ));
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&main)
            .unwrap();
        f.write_all(sample::jsonl(&rows[3..4]).as_bytes()).unwrap();
        let subs = subagent_dir(&main);
        std::fs::create_dir_all(&subs).unwrap();
        std::fs::write(
            subs.join("agent-a0000000000000001.jsonl"),
            sample::jsonl(&sample::subagent()),
        )
        .unwrap();
        for _ in 0..40 {
            if got
                .lock()
                .unwrap()
                .iter()
                .map(|p| p.entries.len())
                .sum::<usize>()
                >= 3
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        leases().remove(&sid);
        task.await.unwrap();
        let pushes = got.lock().unwrap();
        let uuids: Vec<&str> = pushes
            .iter()
            .flat_map(|p| &p.entries)
            .map(|e| e.uuid.as_str())
            .collect();
        assert_eq!(
            uuids,
            ["a1", "s1", "s2"],
            "each entry once, despite the failed post"
        );
        assert_eq!(
            pushes.last().unwrap().after,
            std::fs::metadata(&main).unwrap().len()
        );
        let sub = pushes
            .iter()
            .flat_map(|p| &p.entries)
            .find(|e| e.uuid == "s1")
            .unwrap();
        assert_eq!(sub.agent_id.as_deref(), Some("a0000000000000001"));
    }
}
