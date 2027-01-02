//! Rewinding a session to one of its earlier prompts, as Claude Code's own rewind (Esc Esc) does:
//! the conversation, the code, or both. Claude Code does the work through its own flags, run on
//! the stopped job:
//!
//! - code: `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=1 claude -p --resume <sid> --rewind-files
//!   <prompt>`, which puts back the files its snapshots tracked;
//! - conversation: `claude -p --resume <sid> --resume-session-at <row before the prompt>
//!   "/status"`, a local command (no model call) whose rows are parented at the cut, so the
//!   conversation continues from there.
//!
//! pooltime only reads Claude Code's files: the transcript for the rewind points and the file
//! history for a preview of what a code restore changes. Design:
//! `docs/superpowers/specs/2026-12-13-session-rewind-design.md`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::chain::{self, Id};
use super::jobfiles::valid_job_id;
use super::peek::redact;
use super::ClaudeCli;
use crate::fleet::proto::{ActivityKind, SessionInfo, SessionState};
use crate::fleet::rewind::{
    RewindOutcome, RewindPoint, RewindPoints, RewindRequest, MAX_FILES, MAX_PREVIEW, MAX_PROMPT,
};

/// Claude Code versions the flags were tested on: from this one, below the next minor.
pub const TESTED_FROM: (u32, u32, u32) = (2, 1, 346);
pub const TESTED_BELOW: (u32, u32, u32) = (2, 2, 0);
/// Claude Code keeps this many file snapshots per session; older prompts have none in memory.
const MAX_SNAPSHOTS: usize = 100;
/// Files hashed whole to compare; larger ones compare by size.
const HASH_LIMIT: u64 = 32 << 20;
/// How long one `claude -p` step may take (it loads the whole session).
const STEP_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a git step (finding the checkout, building the safety ref) may take.
const GIT_TIMEOUT: Duration = Duration::from_secs(45);
/// How long reading the transcript and file history for the prompts (or checking the cut) may
/// take.
const SURVEY_TIMEOUT: Duration = Duration::from_secs(20);
/// How often a restart after a rewind asks the background service whether it has the worker.
const PRESENT_EVERY: Duration = Duration::from_millis(100);
/// The longest a rewind runs before it answers: the `claude` calls before the stop (the
/// version, up to three listings) and the stop itself (5 × the CLI timeout), finding the
/// checkout and building the safety ref (2 × [`GIT_TIMEOUT`]), reading the prompts before the
/// stop and twice after it and checking the cut (4 × [`SURVEY_TIMEOUT`]), the two flags
/// (2 × [`STEP_TIMEOUT`]) and the wait for the restart (on success, or the one that undoes the
/// stop after a failure; never both). Keep in step with the steps in [`ClaudeCli::rewind`].
pub const BUDGET: Duration = Duration::from_secs(
    5 * super::CLI_TIMEOUT.as_secs()
        + 2 * GIT_TIMEOUT.as_secs()
        + 4 * SURVEY_TIMEOUT.as_secs()
        + 2 * STEP_TIMEOUT.as_secs()
        + super::actions::RESTART_WAIT.as_secs()
        + 1,
);
/// How long the fleet server waits for a rewind's answer: the agent's [`BUDGET`] and a margin
/// for the command's delivery and the answer's trip back.
pub const ANSWER_WAIT: Duration = Duration::from_secs(BUDGET.as_secs() + 60);
/// The local command that makes the conversation cut permanent with the fewest rows.
pub const CUT_COMMAND: &str = "/status";
/// Why a prompt from before the last compaction cannot be rewound to: Claude Code resumes a
/// compacted session from its compaction on, and both flags refuse an older message
/// (`--rewind-files`: "is not a user message in this session"; `--resume-session-at`: "No
/// message found"). Checked on 2.1.346.
const PRE_COMPACT: &str = "it is from before the conversation was compacted, and Claude Code \
                           can only rewind to messages after the last compaction";

/// Whether rewinds may run here (`[rewind]` in `agent.toml`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gate {
    pub enabled: bool,
    /// Try on Claude Code versions outside the tested range.
    pub any_version: bool,
}

impl Default for Gate {
    fn default() -> Self {
        Gate {
            enabled: true,
            any_version: false,
        }
    }
}

/// `major.minor.patch` of a version string (`2.1.353 (Claude Code)`).
pub(crate) fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v
        .trim()
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

/// `Ok` when a rewind may run on Claude Code `version`; else the reason, for the user.
pub fn supported(version: Option<&str>, gate: &Gate) -> std::result::Result<(), String> {
    if !gate.enabled {
        return Err("rewind is turned off on this machine ([rewind] enabled = false)".into());
    }
    if gate.any_version {
        return Ok(());
    }
    let (a, b, c) = TESTED_FROM;
    let (x, y, _) = TESTED_BELOW;
    let range = format!("{a}.{b}.{c} up to (not including) {x}.{y}");
    match version.and_then(parse_version) {
        Some(v) if v >= TESTED_FROM && v < TESTED_BELOW => Ok(()),
        Some(_) => Err(format!(
            "rewind is tested with Claude Code {range}; this machine has {}. Update Claude \
             Code, or set [rewind] any_claude_version = true in agent.toml to try anyway",
            version.unwrap_or_default()
        )),
        None => Err(format!(
            "could not read this machine's Claude Code version; rewind is tested with {range}"
        )),
    }
}

/// Whether a turn is running (or paused on a question): a rewind would stop it.
pub fn busy(row: &SessionInfo) -> bool {
    if row.state == SessionState::Blocked {
        return true;
    }
    match row.activity.as_ref().map(|a| a.kind) {
        Some(ActivityKind::Idle | ActivityKind::Scheduled) => false,
        Some(ActivityKind::Active | ActivityKind::Background) => true,
        _ => row.state == SessionState::Working,
    }
}

/// A file's state in Claude Code's file history: its backup's name (`None`: it did not exist)
/// and the backup's version.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Backup {
    name: Option<String>,
    version: u64,
}

fn backup_of(v: &Value) -> Option<Backup> {
    Some(Backup {
        name: match v.get("backupFileName")? {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => return None,
        },
        version: v.get("version").and_then(Value::as_u64).unwrap_or(0),
    })
}

/// The file history of a transcript: each prompt's snapshot (the last row for it wins, as
/// updates replace it) and the files first tracked during its turn.
#[derive(Default)]
struct History {
    snapshots: HashMap<Id, HashMap<String, Backup>>,
    deltas: HashMap<Id, Vec<(String, Backup)>>,
}

fn read_lines(path: &Path, offsets: &[u64]) -> Vec<Value> {
    let Ok(f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut r = BufReader::new(f);
    let mut out = Vec::new();
    let mut line = Vec::new();
    for &off in offsets {
        line.clear();
        if r.seek(SeekFrom::Start(off)).is_err() || r.read_until(b'\n', &mut line).is_err() {
            continue;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(&line) {
            out.push(v);
        }
    }
    out
}

fn read_history(path: &Path, offsets: &[u64]) -> History {
    let mut h = History::default();
    for row in read_lines(path, offsets) {
        let s = |k: &str| row.get(k).and_then(Value::as_str);
        match s("type") {
            Some("file-history-snapshot") => {
                let Some(id) = s("messageId")
                    .or_else(|| row.pointer("/snapshot/messageId").and_then(Value::as_str))
                else {
                    continue;
                };
                let files = row
                    .pointer("/snapshot/trackedFileBackups")
                    .and_then(Value::as_object)
                    .map(|o| {
                        o.iter()
                            .filter_map(|(p, b)| Some((p.clone(), backup_of(b)?)))
                            .collect()
                    })
                    .unwrap_or_default();
                h.snapshots.insert(chain::id_of(id), files);
            }
            Some("file-history-delta") => {
                let (Some(id), Some(p), Some(b)) = (
                    s("snapshotMessageId"),
                    s("trackingPath"),
                    row.get("backup").and_then(backup_of),
                ) else {
                    continue;
                };
                h.deltas
                    .entry(chain::id_of(id))
                    .or_default()
                    .push((p.to_owned(), b));
            }
            _ => {}
        }
    }
    h
}

/// A prompt of the live chain, with everything a rewind to it needs.
#[derive(Clone, Debug)]
pub struct Point {
    pub wire: RewindPoint,
    /// The row before it, where a conversation rewind cuts.
    pub parent_uuid: Option<String>,
    /// Why the conversation cannot be rewound here, when it cannot.
    pub conversation_unavailable: Option<String>,
    /// Its whole text (redacted, capped), for the composer.
    pub prompt: String,
    pub prompt_truncated: bool,
    /// What a code restore would do: files to put back and files to delete.
    pub restore: Vec<String>,
    pub delete: Vec<String>,
}

fn text_of(row: &Value) -> (String, u32) {
    match row.pointer("/message/content") {
        Some(Value::String(s)) => (s.clone(), 0),
        Some(Value::Array(parts)) => {
            let mut text = Vec::new();
            let mut images = 0;
            for p in parts {
                match p.get("type").and_then(Value::as_str) {
                    Some("text") => text.push(p.get("text").and_then(Value::as_str).unwrap_or("")),
                    Some("image") => images += 1,
                    _ => {}
                }
            }
            (text.join("\n"), images)
        }
        _ => (String::new(), 0),
    }
}

fn cap_chars(s: &str, max: usize) -> (String, bool) {
    if s.chars().count() <= max {
        return (s.to_owned(), false);
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    (t, true)
}

fn cap_bytes(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.to_owned(), false);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_owned(), true)
}

/// A file's size and, unless it is over [`HASH_LIMIT`], its SHA-256; `None` when it is missing.
type Print = Option<(u64, Option<[u8; 32]>)>;

/// Hashes of files on disk and of backups, each read once.
struct Disk<'a> {
    cwd: &'a Path,
    backups: PathBuf,
    files: HashMap<PathBuf, Print>,
    blobs: HashMap<String, Print>,
}

fn fingerprint(p: &Path) -> Print {
    let meta = std::fs::metadata(p).ok().filter(|m| m.is_file())?;
    if meta.len() > HASH_LIMIT {
        return Some((meta.len(), None));
    }
    let bytes = std::fs::read(p).ok()?;
    Some((meta.len(), Some(Sha256::digest(&bytes).into())))
}

impl Disk<'_> {
    fn path(&self, tracking: &str) -> PathBuf {
        let p = Path::new(tracking);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.cwd.join(p)
        }
    }

    fn file(&mut self, tracking: &str) -> Print {
        let p = self.path(tracking);
        *self
            .files
            .entry(p.clone())
            .or_insert_with(|| fingerprint(&p))
    }

    fn blob(&mut self, name: &str) -> Print {
        let p = self.backups.join(name);
        *self
            .blobs
            .entry(name.to_owned())
            .or_insert_with(|| fingerprint(&p))
    }

    fn blob_exists(&mut self, name: &str) -> bool {
        // A backup name is Claude Code's own `<hash>@v<n>`: never a path.
        !name.contains('/') && !name.starts_with('.') && self.blob(name).is_some()
    }
}

/// The id of the conversation in `transcript`, which the session `session_id` runs: after a `/clear` or a
/// resume that is another one than the session's own. Claude Code files the copies of its files by it, and
/// finds its messages only in it.
fn runs_now<'a>(transcript: &'a Path, session_id: &'a str) -> &'a str {
    let its = transcript.file_stem().and_then(|s| s.to_str());
    its.filter(|id| valid_job_id(id)).unwrap_or(session_id)
}

/// The live chain's prompts of `transcript`, oldest first, with what a rewind to each would do.
/// `config_dir` holds Claude Code's file history, `session_id` is the one that is filed by, and `cwd` is
/// the session's folder.
pub fn survey(
    config_dir: &Path,
    session_id: &str,
    transcript: &Path,
    cwd: &Path,
) -> Result<Vec<Point>> {
    if !valid_job_id(session_id) {
        bail!("not a session id");
    }
    let locked = chain::open(transcript).context("read the transcript")?;
    let (prompts, history_rows) = {
        let ix = locked.get();
        (ix.prompts_compacted(), ix.history().to_vec())
    };
    let history = read_history(transcript, &history_rows);
    let offsets: Vec<u64> = prompts.iter().map(|(_, n, _)| n.offset).collect();
    let rows = read_lines(transcript, &offsets);
    if rows.len() != prompts.len() {
        bail!("the transcript changed while it was read; try again");
    }
    let mut disk = Disk {
        cwd,
        backups: config_dir.join("file-history").join(session_id),
        files: HashMap::new(),
        blobs: HashMap::new(),
    };
    // Each prompt's snapshot with the files first tracked during its turn.
    let snaps: Vec<Option<HashMap<String, Backup>>> = prompts
        .iter()
        .map(|(id, _, _)| {
            let deltas = history.deltas.get(id);
            let mut s = history.snapshots.get(id).cloned();
            if let Some(d) = deltas {
                let s = s.get_or_insert_with(HashMap::new);
                for (p, b) in d {
                    s.entry(p.clone()).or_insert_with(|| b.clone());
                }
            }
            s
        })
        .collect();
    let with_snapshot: Vec<usize> = (0..prompts.len())
        .filter(|i| history.snapshots.contains_key(&prompts[*i].0))
        .collect();
    let kept_from = with_snapshot
        .len()
        .checked_sub(MAX_SNAPSHOTS)
        .and_then(|i| with_snapshot.get(i).copied())
        .unwrap_or(0);

    let mut points = Vec::with_capacity(prompts.len());
    // The state each file had when first tracked after the prompt being looked at.
    let mut first_after: HashMap<String, Backup> = HashMap::new();
    for i in (0..prompts.len()).rev() {
        let row = &rows[i];
        let str_of = |k: &str| row.get(k).and_then(Value::as_str).map(str::to_owned);
        let (raw, images) = text_of(row);
        let text = redact(&raw);
        let (preview, truncated) = cap_chars(text.trim(), MAX_PREVIEW);
        let (prompt, prompt_truncated) = cap_bytes(&text, MAX_PROMPT);
        // Only an id Claude Code wrote is passed to its flags.
        let parent_uuid = str_of("parentUuid").filter(|p| valid_job_id(p));
        let compacted = prompts[i].2;
        let conversation_unavailable = if compacted {
            Some(PRE_COMPACT.to_owned())
        } else if parent_uuid.is_none() {
            Some(
                "it is the session's first message: start a new session with it instead (its \
                 code can be restored)"
                    .to_owned(),
            )
        } else {
            None
        };
        let uuid = str_of("uuid").unwrap_or_default();

        let mut targets = Vec::new();
        let code = match &snaps[i] {
            _ if compacted => Err(PRE_COMPACT.to_owned()),
            None => Err("Claude Code has no file snapshot for this message".to_owned()),
            Some(_) if !history.snapshots.contains_key(&prompts[i].0) => {
                Err("Claude Code has no file snapshot for this message".to_owned())
            }
            Some(_) if i < kept_from => Err(format!(
                "older than the last {MAX_SNAPSHOTS} snapshots Claude Code keeps"
            )),
            Some(s) => {
                let mut paths: Vec<&String> = s.keys().chain(first_after.keys()).collect();
                paths.sort();
                paths.dedup();
                let mut missing = None;
                for p in paths {
                    let b = s.get(p).or_else(|| first_after.get(p));
                    let Some(b) = b else { continue };
                    if let Some(name) = &b.name {
                        if !disk.blob_exists(name) && missing.is_none() {
                            missing = Some(p.clone());
                        }
                    }
                    targets.push((p.clone(), b.name.clone()));
                }
                match missing {
                    Some(p) => Err(format!(
                        "Claude Code's backup of {p} is gone (backups are removed after about 30 \
                         days, and one that holds a secret stays behind when a session moves)"
                    )),
                    None => Ok(()),
                }
            }
        };
        let (mut restore, mut delete) = (Vec::new(), Vec::new());
        if code.is_ok() {
            for (p, name) in &targets {
                let now = disk.file(p);
                match name {
                    None if now.is_some() => delete.push(p.clone()),
                    None => {}
                    Some(n) => {
                        let then = disk.blob(n);
                        let same = match (&now, &then) {
                            (Some((a, Some(x))), Some((b, Some(y)))) => a == b && x == y,
                            (Some((a, _)), Some((b, _))) => a == b,
                            _ => false,
                        };
                        if !same {
                            restore.push(p.clone());
                        }
                    }
                }
            }
        }
        let mut files: Vec<String> = restore.iter().chain(&delete).cloned().collect();
        files.sort();
        files.truncate(MAX_FILES);
        points.push(Point {
            wire: RewindPoint {
                uuid,
                at: str_of("timestamp"),
                text: preview,
                truncated,
                images,
                files,
                conversation: conversation_unavailable.is_none(),
                conversation_unavailable: conversation_unavailable.clone(),
                code: code.is_ok(),
                code_unavailable: code.err(),
                uncovered: Vec::new(),
            },
            parent_uuid,
            conversation_unavailable,
            prompt,
            prompt_truncated,
            restore,
            delete,
        });
        if let Some(s) = &snaps[i] {
            for (p, b) in s {
                first_after.insert(p.clone(), b.clone());
            }
        }
    }
    points.reverse();
    Ok(points)
}

/// Whether git's complaint means "this is not a git checkout" (as opposed to git failing): git
/// says `not a git repository (or any of the parent directories)`, or `(or any parent up to
/// mount point …)`. A broken checkout (`not a git repository: <path>`) is a failure.
fn not_a_repo(stderr: &str) -> bool {
    stderr.contains("not a git repository (or any")
}

/// The top folder of the git checkout `dir` is in; `None` when it is in none. Any other failure
/// (git missing, a checkout git refuses to read, a timeout) is an error, so a code restore stops
/// before anything changes instead of going ahead without a safety ref.
pub fn checkout_top(dir: &Path) -> Result<Option<PathBuf>> {
    // In English, whatever the locale: the "not a git repository" message is read below.
    let out = crate::fleet::git::command()
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .env("LC_ALL", "C")
        .output()
        .context("running git to find the checkout (is git installed?)")?;
    if out.status.success() {
        let top = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if top.is_empty() {
            bail!("git did not name the checkout's top folder");
        }
        return Ok(Some(PathBuf::from(top)));
    }
    let err = String::from_utf8_lossy(&out.stderr);
    if not_a_repo(&err) {
        return Ok(None);
    }
    bail!(
        "git could not read the checkout: {}",
        err.lines().next().unwrap_or("").trim()
    )
}

/// `tracking` (a file history path, relative to the session's folder `cwd`) relative to `top`,
/// when it is inside it. Only its folder is resolved, so a symlink is the link itself.
fn inside(top: &Path, cwd: &Path, tracking: &str) -> Option<String> {
    let p = Path::new(tracking);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    };
    let name = abs.file_name()?.to_owned();
    let parent = abs.parent()?;
    let parent = parent
        .canonicalize()
        .unwrap_or_else(|_| parent.to_path_buf());
    let top = top.canonicalize().unwrap_or_else(|_| top.to_path_buf());
    let rel = parent.join(name);
    let rel = rel.strip_prefix(&top).ok()?;
    let rel = rel.to_string_lossy().into_owned();
    (!rel.is_empty() && !rel.split('/').any(|c| c == "..")).then_some(rel)
}

/// The paths of `files` a safety ref of the checkout at `top` would not hold: every one when
/// there is no checkout, else those outside it.
pub fn uncovered(top: Option<&Path>, cwd: &Path, files: &[String]) -> Vec<String> {
    let mut out: Vec<String> = files
        .iter()
        .filter(|f| top.is_none_or(|t| inside(t, cwd, f).is_none()))
        .cloned()
        .collect();
    out.sort();
    out.truncate(MAX_FILES);
    out
}

/// Keep the work tree of the git checkout at `top` in a commit under
/// `refs/pooltime/rewind/<session>/<time>`: tracked and untracked files, plus `files` (the
/// paths a code restore will overwrite or delete, relative to the session's folder `cwd`) even
/// when they are ignored. Made when the checkout has changes or one of `files` exists in it.
/// The checkout's own index and files are not touched: the commit is built in a temporary
/// index, and the ref is only ever created, never moved.
pub fn safety_ref(
    top: &Path,
    cwd: &Path,
    session_id: &str,
    files: &[String],
) -> Result<Option<(String, String)>> {
    if !valid_job_id(session_id) {
        bail!("not a session id");
    }
    let name = format!("refs/pooltime/rewind/{session_id}/{}", utc_stamp());
    let msg = format!("pooltime: work tree before rewinding session {session_id}");
    snapshot_ref(top, cwd, &name, &msg, files)
}

/// Now in UTC as `20261219T101500.123Z`, for a ref name.
pub fn utc_stamp() -> String {
    let stamp = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}.{:03}Z",
        stamp.year(),
        u8::from(stamp.month()),
        stamp.day(),
        stamp.hour(),
        stamp.minute(),
        stamp.second(),
        stamp.millisecond()
    )
}

/// Keep the work tree of the git checkout at `top` in a commit (parent HEAD, when there is one)
/// at `ref_name`, a new ref under `refs/pooltime/`: tracked and untracked, not-ignored files,
/// plus `files` (paths relative to the session's folder `cwd`) even when they are ignored.
/// `None` when the checkout is clean and none of `files` exists in it. The checkout's own index
/// and files are not touched: the commit is built in a temporary index, and the ref is only
/// ever created, never moved (an existing one is an error).
pub fn snapshot_ref(
    top: &Path,
    cwd: &Path,
    ref_name: &str,
    message: &str,
    files: &[String],
) -> Result<Option<(String, String)>> {
    snapshot_ref_leaving(top, cwd, ref_name, message, files, &[])
}

/// [`snapshot_ref`] leaving out the files `leave` that HEAD does not have, untracked or staged
/// (paths relative to `top`: a moved session's secrets, which never go in a commit). They are
/// not read either, so one that can't be is no error.
pub fn snapshot_ref_leaving(
    top: &Path,
    cwd: &Path,
    ref_name: &str,
    message: &str,
    files: &[String],
    leave: &[String],
) -> Result<Option<(String, String)>> {
    use crate::fleet::git::{command, git_out};
    if !ref_name.starts_with("refs/pooltime/")
        || !crate::fleet::git::git(top, &["check-ref-format", ref_name])
            .is_ok_and(|o| o.status.success())
    {
        bail!("not a pooltime ref name");
    }
    let top = top.to_path_buf();
    let status =
        git_out(&top, &["status", "--porcelain", "--untracked-files=all"]).context("git status")?;
    let forced: Vec<String> = files
        .iter()
        .filter_map(|f| inside(&top, cwd, f))
        .filter(|rel| std::fs::symlink_metadata(top.join(rel)).is_ok())
        .collect();
    if status.trim().is_empty() && forced.is_empty() {
        return Ok(None);
    }
    let tmp = tempfile::tempdir().context("a temporary index")?;
    let index = tmp.path().join("index");
    // Start from the checkout's index (its stat cache spares hashing unchanged files).
    if let Some(real) = git_out(
        &top,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    ) {
        let real = Path::new(real.trim());
        if std::fs::copy(real, &index).is_ok() {
            // Keep the original's modified time: git trusts a cached entry only when the index is
            // newer than the file, so a fresh time on the copy would let an edit made in the same
            // second as the last `git add`, at the same size, slip out of the safety ref.
            if let Ok(mtime) = std::fs::metadata(real).and_then(|m| m.modified()) {
                let _ = std::fs::File::options()
                    .write(true)
                    .open(&index)
                    .and_then(|f| f.set_modified(mtime));
            }
        }
    }
    let head = git_out(&top, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty());
    let run_with = |args: &[&str], literal: bool, stdin: Option<&[u8]>| -> Result<String> {
        let mut cmd = command();
        if literal {
            // Paths as they are: `:foo` or `*.rs` name a file, not pathspec magic.
            cmd.env("GIT_LITERAL_PATHSPECS", "1");
        }
        if let Some(b) = stdin {
            // From a file: git reads it at its own pace.
            let mut f = tempfile::tempfile().context("a temporary list")?;
            std::io::Write::write_all(&mut f, b).context("a temporary list")?;
            std::io::Seek::rewind(&mut f).context("a temporary list")?;
            cmd.stdin(f);
        }
        let out = cmd
            .arg("-C")
            .arg(&top)
            .args(args)
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_AUTHOR_NAME", "pooltime")
            .env("GIT_AUTHOR_EMAIL", "pooltime@localhost")
            .env("GIT_COMMITTER_NAME", "pooltime")
            .env("GIT_COMMITTER_EMAIL", "pooltime@localhost")
            .output()
            .with_context(|| format!("running git {}", args.join(" ")))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            bail!(
                "git {} failed: {}",
                args.first().copied().unwrap_or(""),
                err.lines().next().unwrap_or("").trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let run = |args: &[&str]| run_with(args, false, None);
    if !index.exists() {
        match &head {
            Some(_) => run(&["read-tree", "HEAD"])?,
            None => run(&["read-tree", "--empty"])?,
        };
    }
    if leave.is_empty() {
        run(&["add", "-A", "--", "."])?;
    } else {
        // Each a name, never a pattern (`creds[1].yml` is not `creds1.yml`), and as many as
        // there are: a list, not arguments.
        let list = |magic: &str| -> Vec<u8> {
            leave
                .iter()
                .flat_map(|p| format!(":({magic}){p}\0").into_bytes())
                .collect()
        };
        let from = ["--pathspec-from-file=-", "--pathspec-file-nul"];
        let all = [b".\0".to_vec(), list("exclude,literal")].concat();
        run_with(&[&["add", "-A"], &from[..]].concat(), false, Some(&all))?;
        // `git rm` passes over an entry marked skip-worktree: those go by name first.
        let names: Vec<u8> = leave
            .iter()
            .flat_map(|p| format!("{p}\0").into_bytes())
            .collect();
        let gone = ["update-index", "-z", "--force-remove", "--stdin"];
        run_with(&gone, false, Some(&names))?;
        // `-f`: a staged one may differ from both its file and HEAD. Only the temporary index.
        let rm = ["rm", "--cached", "-f", "-q", "--ignore-unmatch"];
        run_with(
            &[&rm[..], &from[..]].concat(),
            false,
            Some(&list("literal")),
        )?;
    }
    // Ignored files the restore will overwrite or delete (`.env.local`, say) go in too.
    for chunk in forced.chunks(100) {
        let mut args = vec!["add", "-f", "--"];
        args.extend(chunk.iter().map(String::as_str));
        run_with(&args, true, None)?;
    }
    let tree = run(&["write-tree"])?;
    let commit = match &head {
        Some(h) => run(&["commit-tree", &tree, "-p", h, "-m", message])?,
        None => run(&["commit-tree", &tree, "-m", message])?,
    };
    // The empty old value: create it, never move one that exists.
    run(&["update-ref", ref_name, &commit, ""])?;
    Ok(Some((ref_name.to_owned(), commit)))
}

/// What a rewind had done when a step after the stop failed, for its error.
#[derive(Default)]
struct Done {
    safety: Option<(String, String)>,
    files: bool,
    cut: bool,
}

impl Done {
    fn describe(&self, was_running: bool, restarted: bool) -> String {
        let mut parts = Vec::new();
        match (self.files, self.cut) {
            (false, false) => parts.push("Nothing was changed".to_owned()),
            (true, false) => parts.push("The files were restored".to_owned()),
            (false, true) => parts.push("The conversation cut was written".to_owned()),
            (true, true) => {
                parts.push("The files were restored and the conversation cut written".to_owned())
            }
        }
        if let Some((r, c)) = &self.safety {
            parts.push(format!("the work tree from before is kept in {r} ({c})"));
        }
        parts.push(
            match (was_running, restarted) {
                (true, true) => "the session was started again",
                (true, false) => "the session is stopped (it starts with the next reply)",
                (false, _) => "the session is stopped, as it was",
            }
            .to_owned(),
        );
        format!("{}.", parts.join("; "))
    }
}

fn first_line(s: &str) -> &str {
    s.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
}

impl ClaudeCli {
    /// `claude --version`'s number.
    pub async fn version(&self) -> Option<String> {
        let out = self.run(&["--version"], None).await.ok()?;
        let first = out.lines().next()?.trim();
        let v = first.strip_suffix(" (Claude Code)").unwrap_or(first).trim();
        (!v.is_empty()).then(|| v.to_owned())
    }

    /// The session's row, its folder and transcript, and whether its job runs now.
    async fn rewind_target(
        &self,
        session_id: &str,
    ) -> Result<(SessionInfo, bool, PathBuf, PathBuf)> {
        if !valid_job_id(session_id) {
            bail!("not a session id");
        }
        let (row, running) = self.session_row(session_id).await?;
        let cwd = if row.cwd.is_empty() {
            row.project_dir.clone()
        } else {
            row.cwd.clone()
        };
        if cwd.is_empty() || !Path::new(&cwd).is_dir() {
            bail!("the session's folder is not on this machine any more");
        }
        let transcript = self.transcript_file(session_id, None).await?;
        Ok((row, running, PathBuf::from(cwd), transcript))
    }

    async fn survey_of(
        &self,
        session_id: &str,
        transcript: &Path,
        cwd: &Path,
    ) -> Result<Vec<Point>> {
        let (dir, sid, t, c) = (
            self.resolved_config_dir(),
            runs_now(transcript, session_id).to_owned(),
            transcript.to_path_buf(),
            cwd.to_path_buf(),
        );
        tokio::time::timeout(
            SURVEY_TIMEOUT,
            tokio::task::spawn_blocking(move || survey(&dir, &sid, &t, &c)),
        )
        .await
        .map_err(|_| anyhow!("reading the session's prompts and file history took too long"))?
        .context("reading the session's prompts")?
    }

    /// The checkout `dir` is in, off the async workers and within [`GIT_TIMEOUT`].
    async fn git_top(&self, dir: &Path) -> Result<Option<PathBuf>> {
        let d = dir.to_path_buf();
        tokio::time::timeout(
            GIT_TIMEOUT,
            tokio::task::spawn_blocking(move || checkout_top(&d)),
        )
        .await
        .map_err(|_| anyhow!("git took too long to find the checkout"))?
        .context("finding the checkout")?
    }

    /// The prompts `session_id` can be rewound to.
    pub async fn rewind_points(&self, session_id: &str, gate: &Gate) -> Result<RewindPoints> {
        let version = self.version().await;
        let (row, _, cwd, transcript) = self.rewind_target(session_id).await?;
        let points = self.survey_of(session_id, &transcript, &cwd).await?;
        // A checkout git cannot read counts as none: nothing would be kept.
        let top = self.git_top(&cwd).await.ok().flatten();
        let support = supported(version.as_deref(), gate);
        Ok(RewindPoints {
            session_id: session_id.to_owned(),
            supported: support.is_ok(),
            unsupported: support.err(),
            cc_version: version,
            busy: busy(&row),
            points: points
                .into_iter()
                .map(|p| {
                    let changed: Vec<String> = p.restore.iter().chain(&p.delete).cloned().collect();
                    let mut w = p.wire;
                    w.uncovered = uncovered(top.as_deref(), &cwd, &changed);
                    w
                })
                .collect(),
        })
    }

    /// Rewind `session_id` to the prompt `req.message_uuid` (see the module docs). Nothing
    /// changes before the session is stopped; after that, a failed step leaves the error saying
    /// what was done, where the safety ref is, and whether the session runs again.
    pub async fn rewind(
        &self,
        session_id: &str,
        req: &RewindRequest,
        gate: &Gate,
    ) -> Result<RewindOutcome> {
        let version = self.version().await;
        supported(version.as_deref(), gate).map_err(anyhow::Error::msg)?;
        if !valid_job_id(&req.message_uuid) {
            bail!("not a message id");
        }
        // Held until the background service has the restarted worker (see
        // `restart_after_rewind`), so nothing wakes the session between the stop and the cut,
        // or restarts it a second time while it comes back.
        let lock = if req.dry_run {
            None
        } else {
            let canonical = self.canonical_id(session_id).await;
            super::lock::refuse_if_moving(&[session_id, &canonical])?;
            let lock = super::lock::take(&canonical)?;
            super::lost::newer(&canonical);
            Some(lock)
        };
        let (_, _, cwd, transcript) = self.rewind_target(session_id).await?;
        let point = self
            .point_of(session_id, &transcript, &cwd, &req.message_uuid)
            .await?;
        if req.mode.conversation() {
            if let Some(why) = &point.conversation_unavailable {
                bail!("the conversation cannot be rewound to that message: {why}");
            }
        }
        if req.mode.code() && !point.wire.code {
            bail!(
                "the code cannot be restored to that message: {}",
                point
                    .wire
                    .code_unavailable
                    .as_deref()
                    .unwrap_or("no snapshot")
            );
        }
        // Before anything stops: a checkout git cannot read must not mean "no safety ref".
        let top = if req.mode.code() {
            self.git_top(&cwd).await?
        } else {
            None
        };
        let mut outcome = RewindOutcome {
            mode: req.mode,
            message_uuid: req.message_uuid.clone(),
            prompt: point.prompt.clone(),
            prompt_truncated: point.prompt_truncated,
            restore: Vec::new(),
            delete: Vec::new(),
            uncovered: Vec::new(),
            safety_ref: None,
            safety_commit: None,
            restarted: false,
            dry_run: req.dry_run,
        };
        if req.mode.code() {
            fill_files(&mut outcome, &point, top.as_deref(), &cwd);
        }
        if req.dry_run {
            return Ok(outcome);
        }
        // Read again: finding the checkout and the files can take a while, and a reply may have
        // started a turn meanwhile.
        let (row, running) = self.session_row(session_id).await?;
        if busy(&row) && !req.force {
            bail!(
                "the session is in the middle of a turn; a rewind would stop it (send force to \
                 rewind anyway)"
            );
        }
        let job = row.job_id.clone();
        self.stop(&job)
            .await
            .context("stopping the session (nothing was changed)")?;
        let mut done = Done::default();
        let steps = self
            .rewind_stopped(
                session_id,
                req,
                &cwd,
                &transcript,
                top.as_deref(),
                &mut outcome,
                &mut done,
            )
            .await;
        let restarted = running && self.restart_after_rewind(&job, lock).await;
        match steps {
            Ok(()) => {
                outcome.restarted = restarted;
                Ok(outcome)
            }
            Err(e) => {
                let what = done.describe(running, restarted);
                tracing::warn!(session = %session_id, error = %format!("{e:#}"), %what, "a rewind failed");
                Err(e.context(what))
            }
        }
    }

    /// The prompt `uuid` of the session's live conversation, as it stands now.
    async fn point_of(
        &self,
        session_id: &str,
        transcript: &Path,
        cwd: &Path,
        uuid: &str,
    ) -> Result<Point> {
        self.survey_of(session_id, transcript, cwd)
            .await?
            .into_iter()
            .find(|p| p.wire.uuid == uuid)
            .ok_or_else(|| {
                anyhow!("that message is not one of the session's prompts (or was rewound away)")
            })
    }

    /// The steps after the stop. Each that changes something records it in `done`.
    #[allow(clippy::too_many_arguments)]
    async fn rewind_stopped(
        &self,
        session_id: &str,
        req: &RewindRequest,
        cwd: &Path,
        transcript: &Path,
        top: Option<&Path>,
        outcome: &mut RewindOutcome,
        done: &mut Done,
    ) -> Result<()> {
        if req.mode.code() {
            // Read again now that nothing runs: a forced rewind's turn may have edited files
            // until the stop.
            let point = self
                .point_of(session_id, transcript, cwd, &req.message_uuid)
                .await?;
            if !point.wire.code {
                bail!(
                    "the code cannot be restored to that message any more: {}",
                    point
                        .wire
                        .code_unavailable
                        .as_deref()
                        .unwrap_or("no snapshot")
                );
            }
            fill_files(outcome, &point, top, cwd);
            if let Some(top) = top {
                let changed: Vec<String> =
                    point.restore.iter().chain(&point.delete).cloned().collect();
                let (t, c, sid) = (top.to_path_buf(), cwd.to_path_buf(), session_id.to_owned());
                let made = tokio::time::timeout(
                    GIT_TIMEOUT,
                    tokio::task::spawn_blocking(move || safety_ref(&t, &c, &sid, &changed)),
                )
                .await
                .map_err(|_| anyhow!("keeping the work tree in a safety ref took too long"))?
                .context("keeping the work tree in a safety ref")?
                .context("keeping the work tree in a safety ref")?;
                if let Some((r, c)) = made {
                    outcome.safety_ref = Some(r.clone());
                    outcome.safety_commit = Some(c.clone());
                    done.safety = Some((r, c));
                }
            }
            let mut cli = self.clone();
            cli.env.insert(
                "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING".into(),
                "1".into(),
            );
            let out = cli
                .run_for(
                    &[
                        "-p",
                        "--resume",
                        runs_now(transcript, session_id),
                        "--rewind-files",
                        &req.message_uuid,
                    ],
                    Some(cwd),
                    STEP_TIMEOUT,
                )
                .await
                .context("restoring the files")?;
            if !out.contains("Files rewound") {
                bail!(
                    "Claude Code did not say it restored the files ({})",
                    first_line(&out)
                );
            }
            done.files = true;
        }
        if req.mode.conversation() {
            let point = self
                .point_of(session_id, transcript, cwd, &req.message_uuid)
                .await?;
            let Some(parent) = point.parent_uuid.clone() else {
                bail!("the message has no row before it to cut at");
            };
            let before = std::fs::metadata(transcript).map_or(0, |m| m.len());
            self.run_for(
                &[
                    "-p",
                    "--resume",
                    runs_now(transcript, session_id),
                    "--resume-session-at",
                    &parent,
                    CUT_COMMAND,
                ],
                Some(cwd),
                STEP_TIMEOUT,
            )
            .await
            .context("cutting the conversation")?;
            let (t, cut, prompt) = (
                transcript.to_path_buf(),
                chain::id_of(&parent),
                chain::id_of(&req.message_uuid),
            );
            let check = tokio::time::timeout(
                SURVEY_TIMEOUT,
                tokio::task::spawn_blocking(move || -> Result<(bool, bool)> {
                    let ix = chain::open(&t)?;
                    let ix = ix.get();
                    let wrote = ix.indexed_to() > before;
                    if ix.assistants_after(before) > 0 {
                        bail!("Claude Code answered instead of only cutting");
                    }
                    Ok((wrote, ix.on_chain(cut) && !ix.on_chain(prompt)))
                }),
            )
            .await
            .map_err(|_| anyhow!("checking the cut took too long"))???;
            done.cut = check.0;
            if !check.1 {
                bail!("the conversation does not end at the cut");
            }
        }
        Ok(())
    }

    /// `claude respawn <job>` for a session stopped by pooltime (a move's source after a
    /// failure or an abort), as a rewind restarts one: whether it came back (or is still coming
    /// back after a short wait).
    pub(crate) async fn respawn_job(&self, job: &str) -> bool {
        self.restart_after_rewind(job, None).await
    }

    /// `claude respawn` the job, waiting a little for it (a long session takes a while to come
    /// back; it carries on in the background). Whether it is coming back.
    ///
    /// `lock` is held until the background service has the new worker (or the respawn ends):
    /// before that, a reply finds no job, queues its text and restarts the session a second
    /// time, and a prompt queued while a respawn starts can be lost (seen with 2.1.346: the
    /// respawn rewrites the job's state over it). Once the service has the worker, a reply goes
    /// to it and waits while it loads, like any reply to a starting session, so it is let go.
    async fn restart_after_rewind(
        &self,
        job: &str,
        lock: Option<tokio::sync::OwnedMutexGuard<()>>,
    ) -> bool {
        let (cli, job) = (self.clone(), job.to_owned());
        let rewound = lock.is_some();
        let restart = tokio::spawn(async move {
            let mut lock = lock;
            // Asked until it says yes; given up at its first "can't say" (no socket, one that
            // isn't private, a service without `has`), when the lock is kept to the end.
            let mut ask = true;
            let respawn = cli.respawn(&job);
            tokio::pin!(respawn);
            let res = loop {
                tokio::select! {
                    res = &mut respawn => break res,
                    _ = tokio::time::sleep(PRESENT_EVERY), if ask && lock.is_some() => {
                        match cli.job_present(&job).await {
                            Some(true) => {
                                tracing::info!(job = %job, "a rewound session is back with the background service; replies go to it");
                                drop(lock.take());
                            }
                            Some(false) => {}
                            None => ask = false,
                        }
                    }
                }
            };
            drop(lock);
            if let Err(e) = &res {
                // Without a lock it is a moved session's source starting again.
                let what = if rewound {
                    "a rewound session did not restart; it starts with the next reply"
                } else {
                    "a session stopped for a move did not restart; it starts with the next reply"
                };
                tracing::warn!(job = %job, error = %format!("{e:#}"), "{what}");
            }
            res.is_ok()
        });
        match tokio::time::timeout(super::actions::RESTART_WAIT, restart).await {
            Ok(done) => done.unwrap_or(false),
            Err(_) => true,
        }
    }
}

/// Put `point`'s code changes in `outcome`: capped lists, and the paths a safety ref of `top`
/// would not hold.
fn fill_files(outcome: &mut RewindOutcome, point: &Point, top: Option<&Path>, cwd: &Path) {
    let changed: Vec<String> = point.restore.iter().chain(&point.delete).cloned().collect();
    outcome.restore = point.restore.iter().take(MAX_FILES).cloned().collect();
    outcome.delete = point.delete.iter().take(MAX_FILES).cloned().collect();
    outcome.uncovered = uncovered(top, cwd, &changed);
}

#[cfg(test)]
mod tests;
