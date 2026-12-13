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
const STEP_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a git step may take.
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
/// The local command that makes the conversation cut permanent with the fewest rows.
pub const CUT_COMMAND: &str = "/status";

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

fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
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

/// The live chain's prompts of `transcript`, oldest first, with what a rewind to each would do.
/// `config_dir` holds Claude Code's file history; `cwd` is the session's folder.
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
        (ix.prompts(), ix.history().to_vec())
    };
    let history = read_history(transcript, &history_rows);
    let offsets: Vec<u64> = prompts.iter().map(|(_, n)| n.offset).collect();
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
        .map(|(id, _)| {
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
        let parent_uuid = str_of("parentUuid").filter(|p| !p.is_empty());
        let uuid = str_of("uuid").unwrap_or_default();

        let mut targets = Vec::new();
        let code = match &snaps[i] {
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
                         days)"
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
                conversation: parent_uuid.is_some(),
                code: code.is_ok(),
                code_unavailable: code.err(),
            },
            parent_uuid,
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

/// Keep the work tree of `dir`'s git checkout (tracked and untracked files, not ignored ones) in
/// a commit under `refs/pooltime/rewind/<session>/<time>`, when it has changes. The checkout's
/// own index and files are not touched: the commit is built in a temporary index.
pub fn safety_ref(dir: &Path, session_id: &str) -> Result<Option<(String, String)>> {
    use crate::fleet::git::{command, git_out};
    if !valid_job_id(session_id) {
        bail!("not a session id");
    }
    let Some(top) = git_out(dir, &["rev-parse", "--show-toplevel"]) else {
        return Ok(None); // not a git checkout
    };
    let top = PathBuf::from(top.trim());
    let status =
        git_out(&top, &["status", "--porcelain", "--untracked-files=all"]).context("git status")?;
    if status.trim().is_empty() {
        return Ok(None);
    }
    let tmp = tempfile::tempdir().context("a temporary index")?;
    let index = tmp.path().join("index");
    // Start from the checkout's index (its stat cache spares hashing unchanged files).
    if let Some(real) = git_out(
        &top,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    ) {
        let _ = std::fs::copy(real.trim(), &index);
    }
    let head = git_out(&top, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty());
    let run = |args: &[&str]| -> Result<String> {
        let out = command()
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
    if !index.exists() {
        match &head {
            Some(_) => run(&["read-tree", "HEAD"])?,
            None => run(&["read-tree", "--empty"])?,
        };
    }
    run(&["add", "-A", "--", "."])?;
    let tree = run(&["write-tree"])?;
    let stamp = time::OffsetDateTime::now_utc();
    let msg = format!("pooltime: work tree before rewinding session {session_id}");
    let commit = match &head {
        Some(h) => run(&["commit-tree", &tree, "-p", h, "-m", &msg])?,
        None => run(&["commit-tree", &tree, "-m", &msg])?,
    };
    let name = format!(
        "refs/pooltime/rewind/{session_id}/{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        stamp.year(),
        u8::from(stamp.month()),
        stamp.day(),
        stamp.hour(),
        stamp.minute(),
        stamp.second()
    );
    run(&["update-ref", &name, &commit])?;
    Ok(Some((name, commit)))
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
            session_id.to_owned(),
            transcript.to_path_buf(),
            cwd.to_path_buf(),
        );
        tokio::task::spawn_blocking(move || survey(&dir, &sid, &t, &c)).await?
    }

    /// The prompts `session_id` can be rewound to.
    pub async fn rewind_points(&self, session_id: &str, gate: &Gate) -> Result<RewindPoints> {
        let version = self.version().await;
        let (row, _, cwd, transcript) = self.rewind_target(session_id).await?;
        let points = self.survey_of(session_id, &transcript, &cwd).await?;
        let support = supported(version.as_deref(), gate);
        Ok(RewindPoints {
            session_id: session_id.to_owned(),
            supported: support.is_ok(),
            unsupported: support.err(),
            cc_version: version,
            busy: busy(&row),
            points: points.into_iter().map(|p| p.wire).collect(),
        })
    }

    /// Rewind `session_id` to the prompt `req.message_uuid` (see the module docs).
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
        // Held until the session is back, so nothing wakes it between the stop and the cut.
        let _lock = if req.dry_run {
            None
        } else {
            Some(super::lock::take(session_id)?)
        };
        let (row, running, cwd, transcript) = self.rewind_target(session_id).await?;
        let points = self.survey_of(session_id, &transcript, &cwd).await?;
        let point = points
            .iter()
            .find(|p| p.wire.uuid == req.message_uuid)
            .cloned()
            .ok_or_else(|| {
                anyhow!("that message is not one of the session's prompts (or was rewound away)")
            })?;
        if req.mode.conversation() && point.parent_uuid.is_none() {
            bail!(
                "the conversation cannot be rewound to its first message; start a new session \
                 with it instead (the code can be)"
            );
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
        if busy(&row) && !req.force {
            bail!(
                "the session is in the middle of a turn; a rewind would stop it (send force to \
                 rewind anyway)"
            );
        }
        let mut outcome = RewindOutcome {
            mode: req.mode,
            message_uuid: req.message_uuid.clone(),
            prompt: point.prompt.clone(),
            prompt_truncated: point.prompt_truncated,
            restore: if req.mode.code() {
                point.restore.clone()
            } else {
                Vec::new()
            },
            delete: if req.mode.code() {
                point.delete.clone()
            } else {
                Vec::new()
            },
            safety_ref: None,
            safety_commit: None,
            restarted: false,
            dry_run: req.dry_run,
        };
        if req.dry_run {
            return Ok(outcome);
        }
        if req.mode.code() {
            let (dir, sid) = (cwd.clone(), session_id.to_owned());
            let made = tokio::time::timeout(
                GIT_TIMEOUT,
                tokio::task::spawn_blocking(move || safety_ref(&dir, &sid)),
            )
            .await
            .map_err(|_| {
                anyhow!("keeping the work tree in a safety ref took too long; nothing was changed")
            })??
            .context("keeping the work tree in a safety ref; nothing was changed")?;
            if let Some((r, c)) = made {
                outcome.safety_ref = Some(r);
                outcome.safety_commit = Some(c);
            }
        }
        let job = row.job_id.clone();
        self.stop(&job).await.context("stopping the session")?;
        let done = |steps: &str| format!("(done so far: {steps})");
        if req.mode.code() {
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
                        session_id,
                        "--rewind-files",
                        &req.message_uuid,
                    ],
                    Some(&cwd),
                    STEP_TIMEOUT,
                )
                .await
                .with_context(|| format!("restoring the files {}", done("stopped")))?;
            if !out.contains("Files rewound") {
                bail!(
                    "Claude Code did not say it restored the files ({}) {}",
                    first_line(&out),
                    done("stopped")
                );
            }
        }
        if req.mode.conversation() {
            let parent = point.parent_uuid.as_deref().unwrap_or_default();
            let before = std::fs::metadata(&transcript).map_or(0, |m| m.len());
            let steps = if req.mode.code() {
                "stopped, files restored"
            } else {
                "stopped"
            };
            self.run_for(
                &[
                    "-p",
                    "--resume",
                    session_id,
                    "--resume-session-at",
                    parent,
                    CUT_COMMAND,
                ],
                Some(&cwd),
                STEP_TIMEOUT,
            )
            .await
            .with_context(|| format!("cutting the conversation {}", done(steps)))?;
            let (t, cut, prompt) = (
                transcript.clone(),
                chain::id_of(parent),
                chain::id_of(&req.message_uuid),
            );
            let check = tokio::task::spawn_blocking(move || -> Result<()> {
                let ix = chain::open(&t)?;
                let ix = ix.get();
                if ix.assistants_after(before) > 0 {
                    bail!("Claude Code answered instead of only cutting");
                }
                if !ix.on_chain(cut) || ix.on_chain(prompt) {
                    bail!("the conversation does not end at the cut");
                }
                Ok(())
            })
            .await?;
            check.with_context(|| format!("checking the cut {}", done(steps)))?;
        }
        if running {
            outcome.restarted = self.restart_after_rewind(&job).await;
        }
        Ok(outcome)
    }

    /// `claude respawn` the job, waiting a little for it (a long session takes a while to come
    /// back; it carries on in the background). Whether it is coming back.
    async fn restart_after_rewind(&self, job: &str) -> bool {
        let (cli, job) = (self.clone(), job.to_owned());
        let restart = tokio::spawn(async move {
            let res = cli
                .run_for(&["respawn", &job], None, super::actions::RESTART_TIMEOUT)
                .await;
            if let Err(e) = &res {
                tracing::warn!(job = %job, error = %format!("{e:#}"), "a rewound session did not restart; it starts with the next reply");
            }
            res.is_ok()
        });
        match tokio::time::timeout(super::actions::RESTART_WAIT, restart).await {
            Ok(done) => done.unwrap_or(false),
            Err(_) => true,
        }
    }
}

#[cfg(test)]
mod tests;
