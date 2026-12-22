//! A moved session's conversation: the files Claude Code keeps for it in its config folder, and
//! what its transcript tells the mover (the files it wrote, the commands it left running).
//!
//! Carried: `projects/<slug>/<sid>.jsonl` (the transcript), `projects/<slug>/<sid>/**`
//! (subagent transcripts, large tool results), `tasks/<sid>/**` (no `.lock`) and
//! `file-history/<sid>/**`. In the pack they are named without the
//! slug (`projects/<sid>.jsonl`, `projects/<sid>/…`), as the target files them under its own
//! folder's slug. `jobs/<job>/` is rebuilt by the resume and never carried, nor are
//! `sessions/`, `daemon/`, `shell-snapshots/` or `backups/`, nor `session-env/<sid>/` (what the
//! session's hooks exported, often credentials: its start hooks run again on the resume).
//!
//! A session has two ids ([`Ids`]), and `<sid>` above is not the same one on both ends. On the
//! source these files are named by the conversation the session runs *now*; in the pack and on
//! the target, always by the session's *first* id. So the target resumes the first id, whichever
//! conversation it holds, and the session keeps its job and its id; and a target of any version
//! takes it.
//!
//! Secrets stay: an earlier copy of a file (`file-history`) and a tool's output that hold one
//! ([`super::secrets::loose_secret`]) are listed, not carried. A transcript goes as it is,
//! with whatever the conversation showed.

use std::collections::{BTreeSet, HashMap};
use std::io::BufRead;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, Context, Result};
use serde_json::Value;

use super::looked::{How, Looked};
use super::pack::InFlightCmd;
use super::{clean_rel, create_dirs, secrets};
use crate::fleet::claude::jobfiles::{job_path, valid_job_id};
use crate::fleet::proto::Skipped;

/// The folders under the config folder holding a session's files in `<folder>/<sid>/`.
const SESSION_DIRS: [&str; 2] = ["tasks", "file-history"];
/// One an older source still sends: never installed.
const DROPPED_DIR: &str = "session-env";

/// Claude Code's folder name under `projects/` for a project path: every character but ASCII
/// letters and digits becomes `-` (one per UTF-16 unit, as Claude Code counts them).
pub fn slug(path: &Path) -> String {
    let mut s = String::new();
    for c in path.to_string_lossy().chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else {
            s.extend(std::iter::repeat_n('-', c.len_utf16()));
        }
    }
    s
}

/// The ids of a session as this machine's job file has them. Which one to use:
///
/// - `session` (`sessionId`) never changes: what the fleet calls the session. It keys everything
///   about the *session*: the commands and records of a move, the moving marks and locks, home
///   records, the refs kept in the repo, the job (named by its first 8 characters), and the
///   conversation's name in the pack and on the target.
/// - `now` (`resumeSessionId`) is the conversation the job runs, which a `/clear`, a resume or a
///   compaction changes, also while the session winds down: read again at each step, never kept
///   in the move's record. It names the *files* on the source: the transcript and what Claude
///   Code keeps beside it.
/// - Either may be on what the session made (its durable crons), or be what someone has for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ids {
    pub session: String,
    pub now: String,
    /// Ids it went by on machines it moved from.
    pub former: Vec<String>,
}

/// How often a job file that can't be read is tried again (Claude Code may be writing it).
const JOB_TRIES: usize = 5;

impl Ids {
    /// The ids of `session_id`, whose job is `job` (a blocking call). A job file that is there
    /// but can't be read is an error: taking the first id then could move an old conversation.
    pub fn of(config_dir: &Path, job: Option<&str>, session_id: &str) -> Result<Ids> {
        let mut ids = Ids {
            session: session_id.to_owned(),
            now: session_id.to_owned(),
            former: Vec::new(),
        };
        let Some(job) = job else { return Ok(ids) };
        let Some(dir) = job_path(config_dir, job) else {
            return Ok(ids);
        };
        for t in 0..JOB_TRIES {
            if let Some(state) = crate::fleet::claude::state::read(config_dir, job) {
                if let Some(now) = state.resume_session_id {
                    if !valid_job_id(&now) {
                        bail!("the session's job file names no usable conversation");
                    }
                    ids.now = now;
                }
                ids.former = state.former_ids;
                return Ok(ids);
            }
            if std::fs::symlink_metadata(dir.join("state.json"))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Ok(ids);
            }
            if t + 1 < JOB_TRIES {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        bail!("the session's job file can't be read, so which conversation it runs is not known")
    }

    /// The transcript of the conversation the session runs now.
    pub fn transcript(&self, config_dir: &Path) -> Option<PathBuf> {
        find(config_dir, &self.now)
    }

    /// [`Ids::transcript`], else why the session can't move. An older transcript under its first
    /// id is never taken instead: it is another conversation.
    pub fn transcript_or_why(&self, config_dir: &Path) -> Result<PathBuf> {
        self.transcript(config_dir).with_context(|| {
            if self.now == self.session {
                "the session's transcript is not on this machine".to_owned()
            } else {
                format!(
                    "the transcript of the conversation the session runs now ({}) is not on this \
                     machine; send it a message, then move it",
                    self.now.get(..8).unwrap_or(&self.now)
                )
            }
        })
    }

    /// Every id the session goes by but its first, the latest last.
    pub fn others(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for id in self.former.iter().chain([&self.now]) {
            if *id != self.session {
                out.retain(|o| o != id);
                out.push(id.clone());
            }
        }
        out
    }

    /// Whether `id` is one of the session's.
    pub fn has(&self, id: &str) -> bool {
        self.session == id || self.now == id || self.former.iter().any(|f| f == id)
    }
}

/// The transcript of conversation `session_id`: `projects/*/<sid>.jsonl`, the newest when several
/// folders have one (a session that entered a worktree writes under the worktree's slug).
pub fn find(config_dir: &Path, session_id: &str) -> Option<PathBuf> {
    if !valid_job_id(session_id) {
        return None;
    }
    let name = format!("{session_id}.jsonl");
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for e in std::fs::read_dir(config_dir.join("projects"))
        .ok()?
        .flatten()
    {
        let p = e.path().join(&name);
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let t = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
            best = Some((t, p));
        }
    }
    best.map(|(_, p)| p)
}

/// The regular files under `dir` (no symlink followed), relative to it, sorted; and the folders
/// in it (or itself: an empty path) that can't be read.
fn walk_all(dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut files, mut unread) = (Vec::new(), Vec::new());
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let entries = std::fs::read_dir(dir.join(&rel)).and_then(|rd| {
            rd.map(|e| e.and_then(|e| Ok((e.file_name(), e.file_type()?))))
                .collect::<std::io::Result<Vec<_>>>()
        });
        match entries {
            Ok(list) => {
                for (name, t) in list {
                    let r = rel.join(name);
                    if t.is_dir() {
                        stack.push(r);
                    } else if t.is_file() {
                        files.push(r);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => unread.push(rel),
        }
    }
    files.sort();
    (files, unread)
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    walk_all(dir).0
}

/// A session's conversation, as a move takes it.
#[derive(Debug, Default)]
pub struct Conversation {
    /// Where each file to carry is, and its name in the pack.
    pub files: Vec<(PathBuf, PathBuf)>,
    /// What stays, and why.
    pub left: Vec<Skipped>,
    /// The carried files that were looked through.
    pub looked: Vec<Looked>,
}

/// The files the session's earlier copies are of, by the copy's name in `file-history/<sid>/`,
/// from the transcript's file-history rows.
fn copies_of(transcript: &Path) -> HashMap<String, PathBuf> {
    let mut out = HashMap::new();
    let mut note = |path: &str, backup: &Value| {
        if let Some(name) = str_of(backup, "backupFileName") {
            out.insert(name.to_owned(), PathBuf::from(path));
        }
    };
    for row in rows(transcript) {
        match str_of(&row, "type") {
            Some("file-history-snapshot") => {
                let files = row.pointer("/snapshot/trackedFileBackups");
                for (p, b) in files.and_then(Value::as_object).into_iter().flatten() {
                    note(p, b);
                }
            }
            Some("file-history-delta") => {
                if let (Some(p), Some(b)) = (str_of(&row, "trackingPath"), row.get("backup")) {
                    note(p, b);
                }
            }
            _ => {}
        }
    }
    out
}

/// The session's files to carry, and those that stay (a blocking call: it reads the earlier
/// copies and tool results, looking for secrets). The transcript is the one the session runs
/// now, named by its first id in the pack ([`Ids`]), with what Claude Code keeps beside it; and
/// what it keeps under the first id too, where the two don't clash. The first id's transcript
/// is another conversation, which the session left: it stays.
pub fn files(config_dir: &Path, ids: &Ids) -> Conversation {
    let Some(transcript) = ids.transcript(config_dir) else {
        return Conversation::default();
    };
    let session_id = ids.session.as_str();
    let projects = Path::new("projects");
    let mut out = Conversation {
        files: vec![(
            transcript.clone(),
            projects.join(format!("{session_id}.jsonl")),
        )],
        ..Conversation::default()
    };
    // Each folder with its name in the pack and the transcript its files are of.
    let mut dirs = vec![(transcript.clone(), ids.now.as_str())];
    if ids.now != ids.session {
        let first = find(config_dir, session_id).unwrap_or_else(|| {
            // Its transcript gone, its folder would be beside the other's.
            transcript.with_file_name(format!("{session_id}.jsonl"))
        });
        dirs.push((first, session_id));
    }
    let dirs = dirs.into_iter().flat_map(|(t, id)| {
        let beside = t.parent().map(|p| (p.join(id), projects.join(session_id)));
        let own = SESSION_DIRS.map(|d| {
            let d = Path::new(d);
            (config_dir.join(d).join(id), d.join(session_id))
        });
        let all: Vec<_> = beside.into_iter().chain(own).collect();
        all.into_iter()
            .map(move |(dir, name)| (t.clone(), dir, name))
    });
    let mut copies: HashMap<PathBuf, HashMap<String, PathBuf>> = HashMap::new();
    // What the current conversation has already, by its name in the pack: it wins.
    let mut taken: BTreeSet<PathBuf> = BTreeSet::new();
    for (transcript, dir, name) in dirs {
        // The tasks are one list: the current one, never old tasks mixed into it.
        if name.starts_with("tasks") && taken.iter().any(|t| t.starts_with(&name)) {
            continue;
        }
        let history = name.starts_with("file-history");
        let (found, unread) = walk_all(&dir);
        for rel in unread {
            out.left.push(Skipped {
                path: name.join(rel).to_string_lossy().into_owned(),
                bytes: 0,
                why: "could not be read: not moved".to_owned(),
            });
        }
        for rel in found {
            if name.starts_with("tasks") && rel.extension().is_some_and(|e| e == "lock") {
                continue;
            }
            let at = dir.join(&rel);
            if !taken.insert(name.join(&rel)) {
                continue;
            }
            let was = if history {
                let copies = copies
                    .entry(transcript.clone())
                    .or_insert_with(|| copies_of(&transcript));
                rel.to_str().and_then(|n| copies.get(n)).cloned()
            } else {
                None
            };
            let looked_at = history || rel.starts_with("tool-results");
            let before = std::fs::symlink_metadata(&at).ok();
            if looked_at && secrets::loose_secret(&at, was.as_deref()) {
                out.left.push(Skipped {
                    path: match &was {
                        // Named without a folder of this machine.
                        Some(w) if w.is_absolute() => w
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        Some(w) => w.to_string_lossy().into_owned(),
                        None => name.join(&rel).to_string_lossy().into_owned(),
                    },
                    bytes: std::fs::metadata(&at).map_or(0, |m| m.len()),
                    why: if history {
                        "an earlier copy of it for rewinds holds a secret: never copied"
                    } else {
                        "a tool's output that holds a secret: never copied"
                    }
                    .to_owned(),
                });
                continue;
            }
            if let Some(m) = before.filter(|_| looked_at) {
                out.looked.push(Looked::new(&at, &m, How::Loose(was)));
            }
            out.files.push((at, name.join(rel)));
        }
    }
    out
}

/// Put the conversation unpacked in `pack_dir` (the folder [`super::pack::read`] unpacked into:
/// its `conversation/` folder) into `config_dir`: the transcript and its folder under
/// `projects/<slug(new_cwd)>/`, the others at their names. Files are written 0600, atomically;
/// an existing copy (from an earlier move away from here) is replaced (another conversation under
/// the session's id was set aside first: [`Aside`]). Returns the files written, relative to
/// `config_dir`; none is left after a failure.
pub fn install(
    config_dir: &Path,
    session_id: &str,
    new_cwd: &Path,
    pack_dir: &Path,
) -> Result<Vec<PathBuf>> {
    if !valid_job_id(session_id) {
        bail!("not a session id");
    }
    let conv = pack_dir.join("conversation");
    // Claude Code files the conversation under the folder's real path (`/tmp` is
    // `/private/tmp` on macOS, say).
    let real = new_cwd
        .canonicalize()
        .unwrap_or_else(|_| new_cwd.to_path_buf());
    let project = Path::new("projects").join(slug(&real));
    let transcript = PathBuf::from(format!("{session_id}.jsonl"));
    // Every entry is checked before anything is written.
    let mut found = false;
    let mut plan = Vec::new();
    for rel in walk(&conv) {
        if !clean_rel(&rel) {
            bail!("a conversation file has a bad name");
        }
        let mut parts = rel.components();
        let top = parts.next().map(|c| c.as_os_str().to_owned());
        let rest = parts.as_path();
        let dest = match top.as_deref().and_then(|t| t.to_str()) {
            Some("projects") if rest == transcript || rest.starts_with(session_id) => {
                found |= rest == transcript;
                project.join(rest)
            }
            Some(d) if SESSION_DIRS.contains(&d) && rest.starts_with(session_id) => rel.clone(),
            Some(DROPPED_DIR) if rest.starts_with(session_id) => continue,
            _ => bail!("the pack has a conversation file of another session or kind"),
        };
        plan.push((rel, dest));
    }
    if !found {
        bail!("the pack has no transcript");
    }
    let mut written = Vec::new();
    let res = (|| -> Result<()> {
        for (rel, dest) in plan {
            let to = config_dir.join(&dest);
            if let Some(parent) = to.parent() {
                create_dirs(parent)?;
            }
            let bytes =
                std::fs::read(conv.join(&rel)).context("reading the unpacked conversation")?;
            crate::fsutil::atomic_write(&to, &bytes, 0o600)
                .with_context(|| format!("writing {}", dest.display()))?;
            written.push(dest);
        }
        Ok(())
    })();
    match res {
        Ok(()) => Ok(written),
        Err(e) => {
            // Nothing half-installed stays behind.
            for d in &written {
                let _ = std::fs::remove_file(config_dir.join(d));
            }
            Err(e)
        }
    }
}

/// Another conversation that was here under the moved session's id (the one it began with here,
/// before a `/clear`), and isn't in the one that came: kept under a new id, with everything
/// Claude Code keeps beside it, so it can still be resumed and nothing of it is written over
/// or mixed into the session's. Planned ([`Aside::plan`]) and kept in the move's record before
/// anything is renamed, so a restart in between neither loses track of it nor makes another.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Aside {
    /// Its new id.
    pub id: String,
    /// What is renamed, from and to, relative to the profile's folder.
    pub renames: Vec<(PathBuf, PathBuf)>,
}

impl Aside {
    /// What must be set aside before the conversation unpacked in `pack_dir` is installed as
    /// `session_id`'s, whichever project folder it is in (a blocking call; nothing changes).
    pub fn plan(config_dir: &Path, session_id: &str, pack_dir: &Path) -> Result<Option<Aside>> {
        if !valid_job_id(session_id) {
            bail!("not a session id");
        }
        let name = format!("{session_id}.jsonl");
        let coming = pack_dir.join("conversation/projects").join(&name);
        let id = new_id();
        let mut renames = Vec::new();
        for e in std::fs::read_dir(config_dir.join("projects"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let slug = Path::new("projects").join(e.file_name());
            let old = slug.join(&name);
            let is_file =
                std::fs::symlink_metadata(config_dir.join(&old)).is_ok_and(|m| m.is_file());
            if is_file && !holds(&coming, &config_dir.join(&old))? {
                renames.push((old, slug.join(format!("{id}.jsonl"))));
                renames.push((slug.join(session_id), slug.join(&id)));
            }
        }
        if renames.is_empty() {
            return Ok(None);
        }
        renames.extend(SESSION_DIRS.map(|d| {
            let d = Path::new(d);
            (d.join(session_id), d.join(&id))
        }));
        renames.retain(|(was, _)| std::fs::symlink_metadata(config_dir.join(was)).is_ok());
        Ok(Some(Aside { id, renames }))
    }

    /// The renames that are safe to make: plain names in the profile's folder.
    fn clean(&self) -> impl Iterator<Item = &(PathBuf, PathBuf)> {
        self.renames
            .iter()
            .filter(|(was, now)| clean_rel(was) && clean_rel(now))
    }

    /// Set it aside (what an earlier try did already is left).
    pub fn apply(&self, config_dir: &Path) -> Result<()> {
        for (was, now) in self.clean() {
            let (was, now) = (config_dir.join(was), config_dir.join(now));
            if std::fs::symlink_metadata(&now).is_err() && std::fs::symlink_metadata(&was).is_ok() {
                std::fs::rename(&was, &now)
                    .context("keeping the conversation that was here under the session's id")?;
            }
        }
        tracing::info!(kept = %self.id, "another conversation was here under the moved session's id: kept under a new one");
        Ok(())
    }

    /// Give it all back its names (the move did not happen). What is at them now came with the
    /// move: it was set aside before anything was written there.
    pub fn put_back(&self, config_dir: &Path) {
        for (was, now) in self.clean() {
            let (was, now) = (config_dir.join(was), config_dir.join(now));
            if std::fs::symlink_metadata(&now).is_err() {
                continue;
            }
            let _ = match was.is_dir() {
                true => std::fs::remove_dir_all(&was),
                false => std::fs::remove_file(&was),
            };
            if let Err(e) = std::fs::rename(&now, &was) {
                tracing::warn!(kept = %self.id, "putting a conversation back under its name: {e}");
            }
        }
    }
}

/// A random UUID (version 4), as Claude Code names conversations.
fn new_id() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    [&h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]].join("-")
}

/// Whether every message of the transcript `old` is in `new` (with no messages: whether `new`
/// begins with it). Its last one isn't enough: a compaction can begin a conversation with a copy
/// of only the latest.
fn holds(new: &Path, old: &Path) -> Result<bool> {
    let read = |p: &Path| std::fs::read(p).context("reading a transcript");
    let ids = |p: &Path| -> BTreeSet<String> {
        rows(p)
            .filter_map(|r| str_of(&r, "uuid").map(str::to_owned))
            .collect()
    };
    let had = ids(old);
    if had.is_empty() {
        let old = read(old)?;
        return Ok(old.is_empty() || read(new)?.starts_with(&old));
    }
    Ok(had.is_subset(&ids(new)))
}

/// The transcript's rows, parsed (unreadable lines skipped).
fn rows(transcript: &Path) -> impl Iterator<Item = Value> {
    let file = std::fs::File::open(transcript).ok();
    file.into_iter().flat_map(|f| {
        std::io::BufReader::new(f)
            .split(b'\n')
            .map_while(|l| l.ok())
            .filter_map(|l| serde_json::from_slice::<Value>(&l).ok())
    })
}

/// A row's content blocks of `kind` (`tool_use`, `tool_result`).
fn blocks<'a>(row: &'a Value, kind: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
    row.get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
        .filter(move |b| b.get("type").and_then(|t| t.as_str()) == Some(kind))
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|s| s.as_str()).filter(|s| !s.is_empty())
}

/// `p` with `.` and `..` folded away, `None` when `..` would leave its root.
fn normalize(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            c => out.push(c),
        }
    }
    Some(out)
}

/// `path` as a path inside `top`, else `None`.
fn inside(path: &Path, top: &Path) -> Option<PathBuf> {
    let rel = normalize(path)?.strip_prefix(top).ok()?.to_path_buf();
    clean_rel(&rel).then_some(rel)
}

/// The files the session wrote (its Write, Edit, MultiEdit and NotebookEdit calls) inside the
/// checkout `cwd_top`, relative to it, sorted. A relative path is read against the row's `cwd`
/// and against `cwd_top`.
pub fn written_paths(transcript: &Path, cwd_top: &Path) -> Vec<PathBuf> {
    let Some(top) = normalize(cwd_top) else {
        return Vec::new();
    };
    let mut out = BTreeSet::new();
    for row in rows(transcript) {
        let cwd = str_of(&row, "cwd").map(PathBuf::from);
        for b in blocks(&row, "tool_use") {
            let key = match str_of(b, "name") {
                Some("Write" | "Edit" | "MultiEdit") => "file_path",
                Some("NotebookEdit") => "notebook_path",
                _ => continue,
            };
            let Some(p) = b.get("input").and_then(|i| str_of(i, key)) else {
                continue;
            };
            let p = Path::new(p);
            let found = if p.is_absolute() {
                inside(p, &top)
            } else {
                cwd.as_deref()
                    .and_then(|c| inside(&c.join(p), &top))
                    .or_else(|| inside(&top.join(p), &top))
            };
            out.extend(found);
        }
    }
    out.into_iter().collect()
}

/// At most this many [`InFlightCmd`]s (the latest), each `what` at most [`WHAT_MAX`] chars.
const IN_FLIGHT_MAX: usize = 20;
const WHAT_MAX: usize = 300;

fn short(s: &str) -> String {
    let s = s.trim();
    match s.char_indices().nth(WHAT_MAX) {
        Some((i, _)) => s[..i].to_owned(),
        None => s.to_owned(),
    }
}

/// A started command, until a later row says it ended.
struct Started {
    use_id: String,
    /// The task / shell id its result named.
    task: Option<String>,
    cmd: InFlightCmd,
}

/// A task or shell id in a result: `toolUseResult.{backgroundTaskId,shellId,taskId,task_id,id}`
/// or the word after `ID: ` / `id: ` / `task ` in its text.
fn task_id(row: &Value, text: &str) -> Option<String> {
    let r = row.get("toolUseResult");
    for k in ["backgroundTaskId", "shellId", "taskId", "task_id", "id"] {
        if let Some(id) = r.and_then(|r| str_of(r, k)) {
            return Some(id.to_owned());
        }
    }
    for marker in ["ID: ", "id: ", "task "] {
        if let Some(i) = text.find(marker) {
            let id: String = text[i + marker.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if id.len() >= 3 {
                return Some(id);
            }
        }
    }
    None
}

fn result_text(b: &Value) -> String {
    match b.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// `text` names `id` as a whole token: the characters around it are not `[A-Za-z0-9_-]`
/// (so `bash_1` is not found in `bash_10`).
fn mentions(text: &str, id: &str) -> bool {
    let tok =
        |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    !id.is_empty()
        && text.match_indices(id).any(|(i, _)| {
            !tok(text[..i].chars().next_back()) && !tok(text[i + id.len()..].chars().next())
        })
}

/// Words saying a background command ended.
fn says_ended(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    [
        "completed",
        "killed",
        "failed",
        "exited",
        "exit_code",
        "stopped",
        "terminated",
    ]
    .iter()
    .any(|w| t.contains(w))
}

/// The model of the session's last answer (`message.model` of its last assistant row, not a
/// subagent's), so the resume runs on the same one. Claude Code's own placeholder rows
/// (`<synthetic>`) don't count.
pub fn last_model(transcript: &Path) -> Option<String> {
    rows(transcript)
        .filter(|r| {
            str_of(r, "type") == Some("assistant")
                && r.get("isSidechain").and_then(Value::as_bool) != Some(true)
        })
        .filter_map(|r| {
            r.get("message")
                .and_then(|m| str_of(m, "model"))
                .filter(|m| !m.starts_with('<'))
                .map(str::to_owned)
        })
        .last()
}

/// Hints for the resume note: commands the session started in the background and the
/// transcript never saw end — background Bash commands, `Monitor` calls, and MCP calls whose
/// result says a task started. Conservative and partial by design; the latest
/// [`IN_FLIGHT_MAX`].
pub fn in_flight(transcript: &Path) -> Vec<InFlightCmd> {
    let mut pending: Vec<Started> = Vec::new();
    let mut live: Vec<Started> = Vec::new();
    for row in rows(transcript) {
        for b in blocks(&row, "tool_use") {
            let (Some(name), Some(id), Some(input)) =
                (str_of(b, "name"), str_of(b, "id"), b.get("input"))
            else {
                continue;
            };
            let cmd = match name {
                "Bash"
                    if input.get("run_in_background").and_then(|r| r.as_bool()) == Some(true) =>
                {
                    str_of(input, "command").map(|c| ("bash", c.to_owned()))
                }
                "Monitor" => Some((
                    "monitor",
                    ["description", "command", "prompt"]
                        .iter()
                        .find_map(|k| str_of(input, k))
                        .map(str::to_owned)
                        .unwrap_or_else(|| input.to_string()),
                )),
                n if n.starts_with("mcp__") => Some(("mcp", format!("{n} {input}"))),
                // A shell killed by hand.
                "KillShell" | "KillBash" | "TaskStop" => {
                    if let Some(gone) = ["shell_id", "task_id", "id"]
                        .iter()
                        .find_map(|k| str_of(input, k))
                    {
                        live.retain(|s| s.task.as_deref() != Some(gone));
                    }
                    None
                }
                _ => None,
            };
            if let Some((kind, what)) = cmd {
                pending.push(Started {
                    use_id: id.to_owned(),
                    task: None,
                    cmd: InFlightCmd {
                        kind: kind.to_owned(),
                        what: short(&what),
                    },
                });
            }
        }
        for b in blocks(&row, "tool_result") {
            let text = result_text(b);
            if let Some(i) =
                str_of(b, "tool_use_id").and_then(|u| pending.iter().position(|s| s.use_id == u))
            {
                let mut s = pending.remove(i);
                let failed = b.get("is_error").and_then(|e| e.as_bool()) == Some(true)
                    || text.trim_start().starts_with("<tool_use_error>");
                let lower = text.to_ascii_lowercase();
                let keep = !failed
                    && match s.cmd.kind.as_str() {
                        "mcp" => lower.contains("task") && lower.contains("start"),
                        _ => true,
                    };
                if keep {
                    s.task = task_id(&row, &text);
                    live.push(s);
                }
                continue;
            }
            // A later result (BashOutput, a task notification) saying a command ended.
            if says_ended(&text) {
                live.retain(|s| !s.task.as_deref().is_some_and(|t| mentions(&text, t)));
            }
        }
        // Background task notifications arrive as plain user text.
        if let Some(text) = row
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .filter(|t| says_ended(t))
        {
            live.retain(|s| !s.task.as_deref().is_some_and(|t| mentions(text, t)));
        }
    }
    let skip = live.len().saturating_sub(IN_FLIGHT_MAX);
    live.into_iter().skip(skip).map(|s| s.cmd).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn only(sid: &str) -> Ids {
        Ids::of(Path::new("/nowhere"), None, sid).unwrap()
    }

    #[test]
    fn last_model_is_the_last_main_answer() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path().join("t.jsonl");
        let answer = |model: &str, side: bool| json!({"type": "assistant", "isSidechain": side, "message": {"model": model, "content": []}});
        assert_eq!(last_model(&t), None);
        write(
            &t,
            &lines(&[
                answer("claude-opus-4-5", false),
                json!({"type": "user", "message": {"model": "nope", "content": "hi"}}),
                answer("claude-sonnet-4-5", false),
                answer("claude-haiku-4-5", true),
                answer("<synthetic>", false),
            ]),
        );
        assert_eq!(last_model(&t).as_deref(), Some("claude-sonnet-4-5"));
    }

    const SID: &str = "8e1b4946-9a00-4707-9744-fc42659b67c7";

    fn write(p: &Path, body: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn lines(rows: &[Value]) -> String {
        rows.iter().map(|r| format!("{r}\n")).collect()
    }

    fn tool_use(name: &str, id: &str, input: Value, cwd: &str) -> Value {
        json!({"type": "assistant", "cwd": cwd, "message": {"content": [
            {"type": "tool_use", "name": name, "id": id, "input": input}
        ]}})
    }

    fn tool_result(id: &str, text: &str, structured: Option<Value>) -> Value {
        let mut v = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": text}
        ]}});
        if let Some(s) = structured {
            v["toolUseResult"] = s;
        }
        v
    }

    #[test]
    fn slug_matches_claude_code() {
        assert_eq!(slug(Path::new("/Users/me/git/a.b")), "-Users-me-git-a-b");
        assert_eq!(
            slug(Path::new("/Users/me/git/demo/.claude/worktrees/note-a")),
            "-Users-me-git-demo--claude-worktrees-note-a"
        );
        assert_eq!(slug(Path::new("/a/é")), "-a--");
    }

    #[test]
    fn conversation_files_found_under_worktree_slug() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let repo = Path::new("/Users/me/git/demo");
        let wt = repo.join(".claude/worktrees/note-a");
        // An older copy under the repo's slug, the live one under the worktree's.
        let old = cfg
            .join("projects")
            .join(slug(repo))
            .join(format!("{SID}.jsonl"));
        write(&old, "{}\n");
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(past)
            .unwrap();
        let wt_dir = cfg.join("projects").join(slug(&wt));
        write(&wt_dir.join(format!("{SID}.jsonl")), "{\"a\":1}\n");
        write(&wt_dir.join(SID).join("subagents/agent-1.jsonl"), "{}\n");
        write(&wt_dir.join(SID).join("tool-results/r.txt"), "big\n");
        write(&wt_dir.join("other-session.jsonl"), "{}\n");
        write(&cfg.join("tasks").join(SID).join("1.json"), "{}");
        write(&cfg.join("tasks").join(SID).join("1.json.lock"), "");
        write(&cfg.join("file-history").join(SID).join("abc@v1"), "x");
        std::fs::create_dir_all(cfg.join("session-env").join(SID)).unwrap();
        write(&cfg.join("jobs/8e1b4946/state.json"), "{}");
        write(&cfg.join("tasks/other-session/1.json"), "{}");

        assert_eq!(find(&cfg, SID), Some(wt_dir.join(format!("{SID}.jsonl"))));
        assert_eq!(find(&cfg, "../x"), None);
        let got = files(&cfg, &only(SID)).files;
        let names: Vec<String> = got
            .iter()
            .map(|(_, n)| n.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                format!("projects/{SID}.jsonl"),
                format!("projects/{SID}/subagents/agent-1.jsonl"),
                format!("projects/{SID}/tool-results/r.txt"),
                format!("tasks/{SID}/1.json"),
                format!("file-history/{SID}/abc@v1"),
            ]
        );
        assert_eq!(got[0].0, wt_dir.join(format!("{SID}.jsonl")));

        // Installed on the target under its own folder's slug.
        let pack = tmp.path().join("unpacked");
        for (from, name) in &got {
            let to = pack.join("conversation").join(name);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(from, to).unwrap();
        }
        let target = tmp.path().join("target-cfg");
        let new_cwd = Path::new("/Users/me/code/demo/.claude/worktrees/moved");
        let written = install(&target, SID, new_cwd, &pack).unwrap();
        let dir = target.join("projects").join(slug(new_cwd));
        assert_eq!(written.len(), 5);
        assert!(written.contains(
            &Path::new("projects")
                .join(slug(new_cwd))
                .join(format!("{SID}.jsonl"))
        ));
        assert_eq!(
            std::fs::read_to_string(dir.join(format!("{SID}.jsonl"))).unwrap(),
            "{\"a\":1}\n"
        );
        assert!(dir.join(SID).join("tool-results/r.txt").is_file());
        assert!(target.join("tasks").join(SID).join("1.json").is_file());
        assert!(target
            .join("file-history")
            .join(SID)
            .join("abc@v1")
            .is_file());
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join(format!("{SID}.jsonl")))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);

        // Another session's file in the pack is refused, before anything is written.
        write(&pack.join("conversation/tasks/other-session/1.json"), "{}");
        let fresh = tmp.path().join("fresh-cfg");
        assert!(install(&fresh, SID, new_cwd, &pack).is_err());
        assert!(!fresh.exists(), "nothing left behind");
        assert!(install(&target, SID, new_cwd, &pack).is_err());

        // A folder reached through a link is filed under its real path, as Claude Code does.
        std::fs::remove_dir_all(pack.join("conversation/tasks/other-session")).unwrap();
        let real = tmp.path().canonicalize().unwrap().join("real/app");
        std::fs::create_dir_all(&real).unwrap();
        let link = tmp.path().join("linked");
        std::os::unix::fs::symlink(real.parent().unwrap(), &link).unwrap();
        let linked_cfg = tmp.path().join("linked-cfg");
        let written = install(&linked_cfg, SID, &link.join("app"), &pack).unwrap();
        assert!(written
            .iter()
            .any(|w| w.starts_with(Path::new("projects").join(slug(&real)))));
        assert!(linked_cfg
            .join("projects")
            .join(slug(&real))
            .join(format!("{SID}.jsonl"))
            .is_file());
    }

    #[test]
    fn ids_match_whole_tokens() {
        assert!(mentions("<status>completed</status> bash_1.", "bash_1"));
        assert!(!mentions("bash_10 completed", "bash_1"));
        assert!(!mentions("xbash_1 completed", "bash_1"));
        assert!(mentions("bash_10 completed, bash_1 too", "bash_1"));

        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path().join("t.jsonl");
        let cwd = "/Users/me/git/demo";
        std::fs::write(
            &t,
            lines(&[
                tool_use(
                    "Bash",
                    "b1",
                    json!({"command": "one", "run_in_background": true}),
                    cwd,
                ),
                tool_result("b1", "running with ID: bash_1", None),
                tool_use(
                    "Bash",
                    "b10",
                    json!({"command": "ten", "run_in_background": true}),
                    cwd,
                ),
                tool_result("b10", "running with ID: bash_10", None),
                tool_use("BashOutput", "o", json!({"bash_id": "bash_10"}), cwd),
                tool_result("o", "bash_10 <status>completed</status>", None),
            ]),
        )
        .unwrap();
        let got = in_flight(&t);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].what, "one");
    }

    #[test]
    fn written_paths_inside_the_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path().join("t.jsonl");
        let top = "/Users/me/git/demo";
        std::fs::write(
            &t,
            lines(&[
                tool_use(
                    "Write",
                    "1",
                    json!({"file_path": "/Users/me/git/demo/docs/p.md"}),
                    top,
                ),
                tool_use(
                    "Edit",
                    "2",
                    json!({"file_path": "notes/n.txt"}),
                    "/Users/me/git/demo/sub",
                ),
                tool_use(
                    "NotebookEdit",
                    "3",
                    json!({"notebook_path": "/Users/me/git/demo/a.ipynb"}),
                    top,
                ),
                tool_use(
                    "Write",
                    "4",
                    json!({"file_path": "/Users/me/elsewhere.txt"}),
                    top,
                ),
                tool_use(
                    "Write",
                    "5",
                    json!({"file_path": "/Users/me/git/demo/../x.txt"}),
                    top,
                ),
                tool_use(
                    "Read",
                    "6",
                    json!({"file_path": "/Users/me/git/demo/r.txt"}),
                    top,
                ),
                // From an earlier machine: read against the checkout instead.
                tool_use(
                    "Edit",
                    "7",
                    json!({"file_path": "out/gen.txt"}),
                    "/Users/old/demo",
                ),
            ]),
        )
        .unwrap();
        let got = written_paths(&t, Path::new(top));
        assert_eq!(
            got,
            ["a.ipynb", "docs/p.md", "out/gen.txt", "sub/notes/n.txt"].map(PathBuf::from)
        );
    }

    #[test]
    fn in_flight_lists_unfinished_background_work() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path().join("t.jsonl");
        let cwd = "/Users/me/git/demo";
        std::fs::write(
            &t,
            lines(&[
                tool_use("Bash", "b1", json!({"command": "npm run dev", "run_in_background": true}), cwd),
                tool_result("b1", "Command running in background with ID: bash_1", Some(json!({"backgroundTaskId": "bash_1"}))),
                tool_use("Bash", "b2", json!({"command": "cargo build", "run_in_background": true}), cwd),
                tool_result("b2", "Command running in background with ID: bash_2", None),
                tool_use("Bash", "b3", json!({"command": "ls"}), cwd),
                tool_result("b3", "a b", None),
                tool_use("BashOutput", "o1", json!({"bash_id": "bash_2"}), cwd),
                tool_result("o1", "<status>completed</status> bash_2 <exit_code>0</exit_code>", None),
                tool_use("Monitor", "m1", json!({"description": "watch the deploy"}), cwd),
                tool_result("m1", "Monitoring started", None),
                tool_use("mcp__ci__run", "c1", json!({"job": "e2e"}), cwd),
                tool_result("c1", "Task e2e-77 started", None),
                tool_use("mcp__ci__status", "c2", json!({"job": "e2e"}), cwd),
                tool_result("c2", "all green", None),
                tool_use("Bash", "b4", json!({"command": "sleep 999", "run_in_background": true}), cwd),
                tool_result("b4", "running with ID: bash_4", None),
                tool_use("KillShell", "k1", json!({"shell_id": "bash_4"}), cwd),
                tool_use("Bash", "b5", json!({"command": "bad", "run_in_background": true}), cwd),
                json!({"type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "b5", "content": "denied", "is_error": true}
                ]}}),
            ]),
        )
        .unwrap();
        let got = in_flight(&t);
        let pairs: Vec<(&str, &str)> = got
            .iter()
            .map(|c| (c.kind.as_str(), c.what.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("bash", "npm run dev"),
                ("monitor", "watch the deploy"),
                ("mcp", r#"mcp__ci__run {"job":"e2e"}"#),
            ]
        );

        // Capped: the latest 20, each at most 300 chars.
        let long = "x".repeat(400);
        let mut many = Vec::new();
        for i in 0..25 {
            let id = format!("u{i}");
            many.push(tool_use(
                "Bash",
                &id,
                json!({"command": format!("{i} {long}"), "run_in_background": true}),
                cwd,
            ));
            many.push(tool_result(&id, &format!("ID: shell{i}"), None));
        }
        std::fs::write(&t, lines(&many)).unwrap();
        let got = in_flight(&t);
        assert_eq!(got.len(), 20);
        assert!(got[0].what.starts_with("5 "));
        assert!(got.iter().all(|c| c.what.chars().count() == 300));
    }

    #[test]
    fn secrets_in_the_file_history_and_tool_results_stay_and_session_env_is_not_carried() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let dir = cfg.join("projects/-r");
        let copy = |path: &str, name: &str| {
            json!({"type": "file-history-delta", "trackingPath": path,
                   "backup": {"backupFileName": name, "version": 1}})
        };
        write(
            &dir.join(format!("{SID}.jsonl")),
            &lines(&[
                copy("conf/api.yml", "cc@v1"),
                copy("/Users/me/app/.npmrc", "dd@v1"),
                copy("src/plain.rs", "ee@v1"),
            ]),
        );
        let key = ["Zq8Rt2Lm", "9Xw3Vb7N", "k1Ps5Yc6"].concat();
        let hist = cfg.join("file-history").join(SID);
        // Known by its content alone; then by the file it was; then nothing secret.
        write(&hist.join("aa@v1"), "PORT=1\nNAME=x\n");
        write(&hist.join("bb@v1"), "type P = { password: string };\n");
        write(&hist.join("cc@v1"), "api:\n  password: hunter2\n");
        write(&hist.join("dd@v1"), "registry=https://example.com/\nx\n");
        write(&hist.join("ee@v1"), "fn main() {}\n");
        let results = dir.join(SID).join("tool-results");
        write(&results.join("r1.txt"), &format!("ok\nAPI_TOKEN={key}\n"));
        write(&results.join("r2.txt"), "ok\n");
        write(
            &cfg.join("session-env").join(SID).join("hook.sh"),
            "export A=1\n",
        );
        let got = files(&cfg, &only(SID));
        let names: Vec<String> = got
            .files
            .iter()
            .map(|(_, n)| n.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                format!("projects/{SID}.jsonl"),
                format!("projects/{SID}/tool-results/r2.txt"),
                format!("file-history/{SID}/bb@v1"),
                format!("file-history/{SID}/ee@v1"),
            ]
        );
        let left: Vec<&str> = got.left.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(
            left,
            [
                format!("projects/{SID}/tool-results/r1.txt").as_str(),
                format!("file-history/{SID}/aa@v1").as_str(),
                "conf/api.yml",
                ".npmrc",
            ]
        );
        assert!(got.left.iter().all(|s| s.why.contains("holds a secret")));

        // An older source's session-env is taken without a word, and dropped.
        let pack = tmp.path().join("unpacked/conversation");
        write(&pack.join(format!("projects/{SID}.jsonl")), "{}\n");
        write(&pack.join("session-env").join(SID).join("hook.sh"), "x");
        let target = tmp.path().join("target");
        let written = install(&target, SID, tmp.path(), &tmp.path().join("unpacked")).unwrap();
        assert_eq!(written.len(), 1);
        assert!(!target.join("session-env").exists());
    }

    #[test]
    fn a_conversation_only_partly_in_the_one_that_comes_is_set_aside_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let (cfg, pack) = (tmp.path().join("cfg"), tmp.path().join("pack"));
        let row = |id: &str| format!("{}\n", json!({"type": "user", "uuid": id}));
        // In another project folder than the session comes back to; its tasks are per id.
        let old = cfg.join("projects/-old").join(format!("{SID}.jsonl"));
        write(&old, &(row("f1") + &row("f2") + &row("f3")));
        write(&cfg.join("tasks").join(SID).join("2.json"), "first's");
        let coming = pack.join(format!("conversation/projects/{SID}.jsonl"));
        // All of it is there: the same conversation, further on.
        write(&coming, &(row("f1") + &row("f2") + &row("f3") + &row("n1")));
        assert_eq!(Aside::plan(&cfg, SID, &pack).unwrap(), None);
        // Only its latest message (a compaction's copy): another one.
        write(&coming, &(row("summary") + &row("f3") + &row("n1")));
        let a = Aside::plan(&cfg, SID, &pack).unwrap().unwrap();
        a.apply(&cfg).unwrap();
        // Again, after a restart: nothing more happens.
        a.apply(&cfg).unwrap();
        assert!(!old.exists() && !cfg.join("tasks").join(SID).exists());
        let kept = cfg.join("projects/-old").join(format!("{}.jsonl", a.id));
        assert!(std::fs::read_to_string(kept).unwrap().contains("f1"));
        // Put back over what a cut-off install wrote.
        write(&cfg.join("tasks").join(SID).join("1.json"), "now's");
        a.put_back(&cfg);
        a.put_back(&cfg);
        assert!(std::fs::read_to_string(&old).unwrap().contains("f1"));
        let tasks = cfg.join("tasks").join(SID);
        assert!(tasks.join("2.json").exists() && !tasks.join("1.json").exists());
    }
}
