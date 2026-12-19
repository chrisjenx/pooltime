//! Files held by the fleet server until the machine they are for fetches them: a view's upload
//! for a session's machine ([`UploadKind::Session`]), or the pack a machine uploads when it moves
//! a session to another machine ([`UploadKind::MovePack`]), or the file a machine uploads for
//! another machine that fetches it ([`UploadKind::Action`]). A file comes in chunks
//! ([`UPLOAD_CHUNK_BYTES`], so a proxy that cuts long requests or limits bodies lets each through,
//! and a dropped connection costs one chunk); the server checks the whole file's SHA-256, has the
//! machine fetch it, and deletes it.
//!
//! Uploads live on disk under the fleet server's data dir, at most [`UploadSettings::total_cap`]
//! bytes of them at once: `<id>.part` (the data), `<id>.chunks` (one byte per chunk, set once it
//! is in) and `index.json` (everything else, written on create, completion, fetch and delete; not
//! per chunk). All three are 0600, and survive a restart: an incomplete upload keeps the chunks it
//! has. One untouched for [`UploadSettings::ttl`] is deleted; a complete move pack is deleted
//! [`UploadSettings::pack_ttl`] after it was completed, a complete action file
//! [`UploadSettings::action_ttl`] after.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fleet::proto::{
    UploadRequest, UploadState, UploadStatus, ACTION_FILE_MAX, APP_FILE_MAX, MAX_UPLOAD_BYTES,
    MOVE_PACK_MAX, UPLOAD_CHUNK_BYTES,
};

/// Where uploads are kept and how much of them.
#[derive(Clone, Debug)]
pub struct UploadSettings {
    pub dir: PathBuf,
    pub max_file: u64,
    /// All pending uploads together (their declared sizes), move packs included.
    pub total_cap: u64,
    /// An upload untouched (no chunk, no fetch) this long is deleted.
    pub ttl: Duration,
    pub chunk_size: u64,
    /// How long a view's `finish` waits for the machine before answering "still fetching".
    pub finish_wait: Duration,
    /// How long the machine has to fetch a complete upload.
    pub fetch_wait: Duration,
    /// The largest move pack.
    pub pack_max_file: u64,
    /// A complete move pack is deleted this long after it was completed.
    pub pack_ttl: Duration,
    /// The largest file a machine uploads for another machine to fetch.
    pub action_max_file: u64,
    /// A complete action file is deleted this long after it was completed.
    pub action_ttl: Duration,
    /// The largest app a machine uploads for another machine to show (`fleet_show_app`).
    pub app_max_file: u64,
}

impl UploadSettings {
    /// The defaults, keeping files under `dir`.
    pub fn under(dir: PathBuf) -> UploadSettings {
        UploadSettings {
            dir,
            max_file: MAX_UPLOAD_BYTES,
            total_cap: 1 << 30,
            ttl: Duration::from_secs(3600),
            chunk_size: UPLOAD_CHUNK_BYTES,
            finish_wait: Duration::from_secs(20),
            fetch_wait: Duration::from_secs(15 * 60),
            pack_max_file: MOVE_PACK_MAX,
            pack_ttl: Duration::from_secs(2 * 3600),
            action_max_file: ACTION_FILE_MAX,
            action_ttl: Duration::from_secs(3600),
            app_max_file: APP_FILE_MAX,
        }
    }
}

/// What an upload is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadKind {
    /// A view's file for a session's machine.
    #[default]
    Session,
    /// A machine's pack of a session it moves, for the target machine.
    MovePack,
    /// A machine's file for another machine that fetches it (`fleet_fetch`).
    Action,
    /// A machine's app for another machine that shows it (`fleet_show_app`).
    App,
}

impl UploadKind {
    /// Uploaded by a machine, and served to the one machine it is for once it is complete.
    fn for_machine(self) -> bool {
        matches!(
            self,
            UploadKind::MovePack | UploadKind::Action | UploadKind::App
        )
    }

    /// A file for an action (`fleet_fetch`, `fleet_show_app`).
    fn for_action(self) -> bool {
        matches!(self, UploadKind::Action | UploadKind::App)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum UploadError {
    /// Unknown, expired or cancelled.
    NotFound,
    /// Another view's upload, or another machine's fetch.
    Forbidden(String),
    BadRequest(String),
    TooBig(String),
    /// The server's upload space is full.
    Full(String),
    /// Not in a state for this (chunks missing, already fetched).
    Conflict(String),
    /// The chunks put together are not the file the view announced; the upload is deleted.
    Mismatch,
    Io(String),
}

impl std::fmt::Display for UploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UploadError::NotFound => write!(f, "no such upload (it expired or was cancelled)"),
            UploadError::Forbidden(m)
            | UploadError::BadRequest(m)
            | UploadError::TooBig(m)
            | UploadError::Full(m)
            | UploadError::Conflict(m)
            | UploadError::Io(m) => f.write_str(m),
            UploadError::Mismatch => write!(
                f,
                "the uploaded file's sha256 does not match; it was deleted, upload it again"
            ),
        }
    }
}

fn io(e: std::io::Error) -> UploadError {
    UploadError::Io(format!("upload storage: {e}"))
}

struct Upload {
    kind: UploadKind,
    /// `"<role>:<name>"` of the view (or, for a move pack, the machine) that uploads it.
    owner: String,
    /// The session it is for (empty for a move pack).
    session_id: String,
    /// The move a pack belongs to.
    move_id: Option<String>,
    /// The action an action file belongs to.
    action_id: Option<String>,
    /// The machine that fetches it.
    machine: String,
    name: String,
    size: u64,
    sha256: String,
    mime: String,
    received: Vec<bool>,
    state: UploadState,
    path: Option<String>,
    error: Option<String>,
    /// The view has been told of `error` (a finish after that fetches again).
    told: bool,
    touched: Instant,
    /// When a move pack or action file was checked complete.
    completed: Option<Instant>,
}

impl Upload {
    /// Its data is still on disk (not yet fetched).
    fn holds_data(&self) -> bool {
        self.state != UploadState::Done
    }

    fn expired(&self, cfg: &UploadSettings, now: Instant) -> bool {
        match self.completed {
            Some(done) if self.kind.for_machine() => {
                now.saturating_duration_since(done) >= cfg.kept_for(self.kind)
            }
            _ => now.saturating_duration_since(self.touched) >= cfg.ttl,
        }
    }
}

impl UploadSettings {
    /// How long a complete upload of `kind` that a machine fetches is kept.
    fn kept_for(&self, kind: UploadKind) -> Duration {
        match kind {
            UploadKind::Action | UploadKind::App => self.action_ttl,
            _ => self.pack_ttl,
        }
    }
}

/// `index.json`: what a restart needs to know of each upload (which chunks are in is in its
/// `.chunks` file). Times are Unix milliseconds.
#[derive(Default, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    uploads: BTreeMap<String, Saved>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    kind: UploadKind,
    owner: String,
    #[serde(default)]
    session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    move_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    action_id: Option<String>,
    machine: String,
    name: String,
    size: u64,
    sha256: String,
    #[serde(default)]
    mime: String,
    state: UploadState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default)]
    told: bool,
    touched_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed_at: Option<u64>,
}

const INDEX: &str = "index.json";

/// `t`, an instant read against `now`, as Unix milliseconds.
fn unix_ms(t: Instant, now: Instant) -> u64 {
    let wall = SystemTime::now();
    let at = if t <= now {
        wall.checked_sub(now - t)
    } else {
        wall.checked_add(t - now)
    };
    at.and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

/// How long ago Unix milliseconds `ms` was.
fn age(ms: u64) -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH + Duration::from_millis(ms))
        .unwrap_or_default()
}

/// The instant `age` before `now` (`now` when the clock does not reach back that far).
fn ago(now: Instant, age: Duration) -> Instant {
    now.checked_sub(age).unwrap_or(now)
}

/// What the machine is asked to fetch once an upload is complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Complete {
    pub session_id: String,
    pub machine: String,
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

pub struct Uploads {
    cfg: UploadSettings,
    inner: Mutex<HashMap<String, Upload>>,
}

/// An upload id: 32 lowercase hex digits.
fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_sha(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn chunks_of(size: u64, chunk_size: u64) -> usize {
    size.div_ceil(chunk_size) as usize
}

/// A new private file of `len` bytes (zeros) at `path`.
fn new_file(path: &Path, len: u64) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .set_len(len)
}

/// The id of an upload's data or chunk file named `name`.
fn file_id(name: &str) -> Option<&str> {
    name.strip_suffix(".part")
        .or_else(|| name.strip_suffix(".chunks"))
        .filter(|id| valid_id(id))
}

impl Uploads {
    /// Uploads under `cfg.dir`: the ones `index.json` lists that are still there and not expired.
    /// Data files of no listed upload are deleted.
    pub fn new(cfg: UploadSettings) -> std::io::Result<Uploads> {
        crate::fleet::tls::create_private_dir(&cfg.dir).map_err(std::io::Error::other)?;
        let uploads = Uploads {
            inner: Mutex::new(Self::load(&cfg)),
            cfg,
        };
        let now = Instant::now();
        let map = uploads.lock();
        uploads.remove_orphans(&map);
        uploads.save(&map, now);
        drop(map);
        Ok(uploads)
    }

    /// The uploads `index.json` lists, as far as their files are still there and they have not
    /// expired.
    fn load(cfg: &UploadSettings) -> HashMap<String, Upload> {
        let index: Index = match std::fs::read(cfg.dir.join(INDEX)) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(index) => index,
                Err(e) => {
                    tracing::warn!(error = %e, "the uploads index is unreadable; starting empty");
                    Index::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Index::default(),
            Err(e) => {
                tracing::warn!(error = %e, "the uploads index can't be read; starting empty");
                Index::default()
            }
        };
        let now = Instant::now();
        index
            .uploads
            .into_iter()
            .filter_map(|(id, saved)| Self::restore(cfg, &id, saved, now).map(|u| (id, u)))
            .collect()
    }

    fn restore(cfg: &UploadSettings, id: &str, s: Saved, now: Instant) -> Option<Upload> {
        if !valid_id(id) {
            return None;
        }
        let state = match (s.state, s.kind) {
            (UploadState::Unknown, _) => return None,
            // The fetch was under way when the server stopped; its answer is lost.
            (UploadState::Fetching, UploadKind::Session) => UploadState::Receiving,
            (UploadState::Fetching, kind) if kind.for_machine() => UploadState::Complete,
            (state, _) => state,
        };
        let data = std::fs::metadata(cfg.dir.join(format!("{id}.part"))).ok();
        if state != UploadState::Done && data.as_ref().map(|m| m.len()) != Some(s.size) {
            return None;
        }
        // A chunk touches it without writing the index: the data file's mtime says when.
        let written = data
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let touched = age(s.touched_at.max(written));
        let completed = s.completed_at.map(age);
        let expired = match completed {
            Some(done) if s.kind.for_machine() => done >= cfg.kept_for(s.kind),
            _ => touched >= cfg.ttl,
        };
        if expired {
            return None;
        }
        let chunks = chunks_of(s.size, cfg.chunk_size);
        let received = if state == UploadState::Receiving {
            // Without its chunk map it can't say which chunks it has: dropped (the orphan sweep
            // deletes its data).
            std::fs::read(cfg.dir.join(format!("{id}.chunks")))
                .ok()
                .filter(|b| b.len() == chunks)
                .map(|b| b.iter().map(|&c| c == 1).collect())?
        } else {
            vec![true; chunks]
        };
        Some(Upload {
            kind: s.kind,
            owner: s.owner,
            session_id: s.session_id,
            move_id: s.move_id,
            action_id: s.action_id,
            machine: s.machine,
            name: s.name,
            size: s.size,
            sha256: s.sha256,
            mime: s.mime,
            received,
            state,
            path: s.path,
            error: s.error,
            told: s.told,
            touched: ago(now, touched),
            completed: completed.map(|c| ago(now, c)),
        })
    }

    /// Delete data and chunk files that belong to no upload holding data.
    fn remove_orphans(&self, map: &HashMap<String, Upload>) {
        let Ok(entries) = std::fs::read_dir(&self.cfg.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(file_id) else {
                continue;
            };
            if !map.get(id).is_some_and(Upload::holds_data) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Write `index.json` (with the lock held, so writes land in order).
    fn save(&self, map: &HashMap<String, Upload>, now: Instant) {
        let index = Index {
            uploads: map
                .iter()
                .map(|(id, u)| {
                    let saved = Saved {
                        kind: u.kind,
                        owner: u.owner.clone(),
                        session_id: u.session_id.clone(),
                        move_id: u.move_id.clone(),
                        action_id: u.action_id.clone(),
                        machine: u.machine.clone(),
                        name: u.name.clone(),
                        size: u.size,
                        sha256: u.sha256.clone(),
                        mime: u.mime.clone(),
                        state: u.state,
                        path: u.path.clone(),
                        error: u.error.clone(),
                        told: u.told,
                        touched_at: unix_ms(u.touched, now),
                        completed_at: u.completed.map(|c| unix_ms(c, now)),
                    };
                    (id.clone(), saved)
                })
                .collect(),
        };
        let written = serde_json::to_vec_pretty(&index)
            .map_err(std::io::Error::other)
            .and_then(|bytes| {
                crate::fsutil::atomic_write(&self.cfg.dir.join(INDEX), &bytes, 0o600)
            });
        if let Err(e) = written {
            tracing::warn!(error = %e, "writing the uploads index failed");
        }
    }

    pub fn settings(&self) -> &UploadSettings {
        &self.cfg
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Upload>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn file(&self, id: &str) -> PathBuf {
        self.cfg.dir.join(format!("{id}.part"))
    }

    fn chunks_file(&self, id: &str) -> PathBuf {
        self.cfg.dir.join(format!("{id}.chunks"))
    }

    fn status_of(&self, id: &str, u: &Upload) -> UploadStatus {
        UploadStatus {
            upload_id: id.to_owned(),
            name: u.name.clone(),
            size: u.size,
            sha256: u.sha256.clone(),
            mime: u.mime.clone(),
            chunk_size: self.cfg.chunk_size,
            chunks: u.received.len() as u32,
            received: (0..u.received.len() as u32)
                .filter(|&i| u.received[i as usize])
                .collect(),
            state: u.state,
            path: u.path.clone(),
            error: u.error.clone(),
        }
    }

    /// Delete uploads untouched for the ttl (and the records of fetched ones as old), and move
    /// packs completed longer than the pack ttl ago.
    pub fn sweep(&self, now: Instant) {
        let mut map = self.lock();
        let gone: Vec<String> = map
            .iter()
            .filter(|(_, u)| u.expired(&self.cfg, now))
            .map(|(id, _)| id.clone())
            .collect();
        if gone.is_empty() {
            return;
        }
        for id in &gone {
            map.remove(id);
        }
        self.save(&map, now);
        for id in &gone {
            self.remove_files(id);
        }
    }

    fn remove(&self, id: &str, now: Instant) {
        let mut map = self.lock();
        map.remove(id);
        self.save(&map, now);
        self.remove_files(id);
    }

    /// Delete an upload's data and chunk map (after the index no longer lists it).
    fn remove_files(&self, id: &str) {
        let _ = std::fs::remove_file(self.file(id));
        let _ = std::fs::remove_file(self.chunks_file(id));
    }

    /// The upload `id` of `owner` (sweeping first).
    fn with_owned<T>(
        &self,
        owner: &str,
        id: &str,
        now: Instant,
        f: impl FnOnce(&mut Upload) -> Result<T, UploadError>,
    ) -> Result<T, UploadError> {
        if !valid_id(id) {
            return Err(UploadError::NotFound);
        }
        self.sweep(now);
        let mut map = self.lock();
        let u = map.get_mut(id).ok_or(UploadError::NotFound)?;
        if u.owner != owner {
            return Err(UploadError::Forbidden(match u.kind {
                UploadKind::Session => "this upload belongs to another view".into(),
                UploadKind::MovePack | UploadKind::Action | UploadKind::App => {
                    "this upload belongs to another machine".into()
                }
            }));
        }
        f(u)
    }

    /// Start an upload for `session_id` on `machine` by view `owner`.
    pub fn create(
        &self,
        owner: &str,
        session_id: &str,
        machine: &str,
        req: &UploadRequest,
        now: Instant,
    ) -> Result<UploadStatus, UploadError> {
        let id = self.start(
            UploadKind::Session,
            owner,
            session_id,
            None,
            None,
            machine,
            req,
            now,
        )?;
        self.status(owner, &id, now)
    }

    /// Start the upload of move `move_id`'s pack by its source machine (`owner`,
    /// `"machine:<name>"`), for `fetcher`, the move's target machine.
    pub fn create_pack(
        &self,
        owner: &str,
        move_id: &str,
        fetcher: &str,
        req: &UploadRequest,
        now: Instant,
    ) -> Result<UploadStatus, UploadError> {
        let id = self.start(
            UploadKind::MovePack,
            owner,
            "",
            Some(move_id),
            None,
            fetcher,
            req,
            now,
        )?;
        self.status(owner, &id, now)
    }

    /// Start the upload of action `action_id`'s file by the machine that has it (`owner`,
    /// `"machine:<name>"`), for `fetcher`, the machine that asked for it.
    pub fn create_action(
        &self,
        owner: &str,
        action_id: &str,
        fetcher: &str,
        req: &UploadRequest,
        now: Instant,
    ) -> Result<UploadStatus, UploadError> {
        self.create_for_action(UploadKind::Action, owner, action_id, fetcher, req, now)
    }

    /// Start the upload of show-app `action_id`'s app by the machine whose session sends it
    /// (`owner`, `"machine:<name>"`), for `target`, the machine that shows it.
    pub fn create_app(
        &self,
        owner: &str,
        action_id: &str,
        target: &str,
        req: &UploadRequest,
        now: Instant,
    ) -> Result<UploadStatus, UploadError> {
        self.create_for_action(UploadKind::App, owner, action_id, target, req, now)
    }

    fn create_for_action(
        &self,
        kind: UploadKind,
        owner: &str,
        action_id: &str,
        fetcher: &str,
        req: &UploadRequest,
        now: Instant,
    ) -> Result<UploadStatus, UploadError> {
        let id = self.start(kind, owner, "", None, Some(action_id), fetcher, req, now)?;
        self.status(owner, &id, now)
    }

    #[allow(clippy::too_many_arguments)]
    fn start(
        &self,
        kind: UploadKind,
        owner: &str,
        session_id: &str,
        move_id: Option<&str>,
        action_id: Option<&str>,
        machine: &str,
        req: &UploadRequest,
        now: Instant,
    ) -> Result<String, UploadError> {
        let bad = |m: &str| Err(UploadError::BadRequest(m.into()));
        if req.name.trim().is_empty() || req.name.len() > 255 {
            return bad("a file name of 1-255 bytes is needed");
        }
        if !valid_sha(&req.sha256) {
            return bad("sha256 must be 64 lowercase hex digits");
        }
        if req.size == 0 {
            return bad("the file is empty");
        }
        let max_file = match kind {
            UploadKind::Session => self.cfg.max_file,
            UploadKind::MovePack => self.cfg.pack_max_file,
            UploadKind::Action => self.cfg.action_max_file,
            UploadKind::App => self.cfg.app_max_file,
        };
        if req.size > max_file {
            return Err(UploadError::TooBig(format!(
                "the file is {} MB; at most {} MB can be uploaded",
                mb(req.size),
                mb(max_file)
            )));
        }
        self.sweep(now);
        let id = crate::util::random_hex(16);
        let chunks = chunks_of(req.size, self.cfg.chunk_size);
        let mut map = self.lock();
        let held: u64 = map
            .values()
            .filter(|u| u.holds_data())
            .map(|u| u.size)
            .sum();
        if held + req.size > self.cfg.total_cap {
            return Err(UploadError::Full(format!(
                "the server's upload space is full ({} of {} MB held); try again once \
                 other uploads are fetched or expire",
                mb(held),
                mb(self.cfg.total_cap)
            )));
        }
        let made = new_file(&self.file(&id), req.size)
            .and_then(|()| new_file(&self.chunks_file(&id), chunks as u64));
        if let Err(e) = made {
            let _ = std::fs::remove_file(self.file(&id));
            let _ = std::fs::remove_file(self.chunks_file(&id));
            return Err(io(e));
        }
        map.insert(
            id.clone(),
            Upload {
                kind,
                owner: owner.to_owned(),
                session_id: session_id.to_owned(),
                move_id: move_id.map(str::to_owned),
                action_id: action_id.map(str::to_owned),
                machine: machine.to_owned(),
                name: req.name.clone(),
                size: req.size,
                sha256: req.sha256.clone(),
                mime: req.mime.chars().take(255).collect(),
                received: vec![false; chunks],
                state: UploadState::Receiving,
                path: None,
                error: None,
                told: false,
                touched: now,
                completed: None,
            },
        );
        self.save(&map, now);
        Ok(id)
    }

    /// The move `owner`'s upload `id` is the pack of (none for a view's upload), and its status.
    pub fn pack_info(
        &self,
        owner: &str,
        id: &str,
        now: Instant,
    ) -> Result<(Option<String>, UploadStatus), UploadError> {
        self.with_owned(owner, id, now, |u| {
            let move_id = (u.kind == UploadKind::MovePack)
                .then(|| u.move_id.clone())
                .flatten();
            Ok((move_id, self.status_of(id, u)))
        })
    }

    /// The action `owner`'s upload `id` is the file of (none for another kind of upload), and
    /// its status.
    pub fn action_info(
        &self,
        owner: &str,
        id: &str,
        now: Instant,
    ) -> Result<(Option<String>, UploadStatus), UploadError> {
        self.with_owned(owner, id, now, |u| {
            let action_id = u.kind.for_action().then(|| u.action_id.clone()).flatten();
            Ok((action_id, self.status_of(id, u)))
        })
    }

    pub fn status(&self, owner: &str, id: &str, now: Instant) -> Result<UploadStatus, UploadError> {
        self.with_owned(owner, id, now, |u| Ok(self.status_of(id, u)))
    }

    /// Store chunk `index`. Sending one again is fine (it is written again).
    pub fn put_chunk(
        &self,
        owner: &str,
        id: &str,
        index: u32,
        bytes: &[u8],
        now: Instant,
    ) -> Result<(), UploadError> {
        let chunk = self.cfg.chunk_size;
        let size = self.with_owned(owner, id, now, |u| {
            if !matches!(u.state, UploadState::Receiving | UploadState::Failed) {
                return Err(UploadError::Conflict(
                    "this upload is complete; it takes no more chunks".into(),
                ));
            }
            if index as usize >= u.received.len() {
                return Err(UploadError::TooBig(format!(
                    "chunk {index} is past the end of the file ({} chunks)",
                    u.received.len()
                )));
            }
            u.touched = now;
            Ok(u.size)
        })?;
        let start = index as u64 * chunk;
        let want = chunk.min(size - start);
        if bytes.len() as u64 > want {
            return Err(UploadError::TooBig(format!(
                "chunk {index} is {} bytes; it must be {want}",
                bytes.len()
            )));
        }
        if (bytes.len() as u64) < want {
            return Err(UploadError::BadRequest(format!(
                "chunk {index} is {} bytes; it must be {want}",
                bytes.len()
            )));
        }
        let open = |path: PathBuf| {
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => UploadError::NotFound,
                    _ => io(e),
                })
        };
        let mut f = open(self.file(id))?;
        f.seek(SeekFrom::Start(start)).map_err(io)?;
        f.write_all(bytes).map_err(io)?;
        // Marked in only once its data is written, so a restart never counts a chunk it lacks.
        // Neither is fsynced: a power loss can cost a re-upload (`check` then finds a mismatch).
        let mut marks = open(self.chunks_file(id))?;
        marks.seek(SeekFrom::Start(index as u64)).map_err(io)?;
        marks.write_all(&[1]).map_err(io)?;
        let mut map = self.lock();
        let u = map.get_mut(id).ok_or(UploadError::NotFound)?;
        u.received[index as usize] = true;
        u.touched = now;
        Ok(())
    }

    /// Check that every chunk is in and the file is the one announced (reading it whole: call off
    /// the async threads). A mismatch deletes the upload. A move pack is then `Complete`: its
    /// target machine may fetch it.
    pub fn check(&self, owner: &str, id: &str, now: Instant) -> Result<Complete, UploadError> {
        let (missing, sha) = self.with_owned(owner, id, now, |u| {
            Ok((u.received.iter().filter(|r| !**r).count(), u.sha256.clone()))
        })?;
        if missing > 0 {
            return Err(UploadError::Conflict(format!(
                "{missing} chunks are still missing"
            )));
        }
        let mut f = std::fs::File::open(self.file(id)).map_err(io)?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf).map_err(io)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        if hex::encode(h.finalize()) != sha {
            self.remove(id, now);
            return Err(UploadError::Mismatch);
        }
        let mut completed = false;
        let complete = self.with_owned(owner, id, now, |u| {
            u.touched = now;
            if u.kind.for_machine() && u.state == UploadState::Receiving {
                u.state = UploadState::Complete;
                u.completed = Some(now);
                completed = true;
            }
            Ok(Complete {
                session_id: u.session_id.clone(),
                machine: u.machine.clone(),
                name: u.name.clone(),
                size: u.size,
                sha256: u.sha256.clone(),
            })
        })?;
        if completed {
            self.save(&self.lock(), now);
        }
        Ok(complete)
    }

    /// Mark it fetched by `machine` now, unless a fetch is already under way (or done): whether
    /// the caller should queue the fetch. A move pack is only ever fetched by its target.
    pub fn fetching(&self, id: &str, machine: &str, now: Instant) -> bool {
        let mut map = self.lock();
        let Some(u) = map.get_mut(id) else {
            return false;
        };
        if matches!(u.state, UploadState::Fetching | UploadState::Done) {
            return false;
        }
        if u.kind.for_machine() && (u.machine != machine || u.state != UploadState::Complete) {
            return false;
        }
        u.state = UploadState::Fetching;
        u.machine = machine.to_owned();
        u.error = None;
        u.touched = now;
        true
    }

    /// A failed fetch's error the view hasn't been told yet (it is told once; a finish after
    /// that fetches again).
    pub fn untold_failure(&self, owner: &str, id: &str, now: Instant) -> Option<String> {
        self.with_owned(owner, id, now, |u| {
            Ok(match (u.state, &u.error, u.told) {
                (UploadState::Failed, Some(e), false) => {
                    u.told = true;
                    Some(e.clone())
                }
                _ => None,
            })
        })
        .ok()
        .flatten()
    }

    /// The machine's answer: the file's path in the session's folder (its data is deleted), or
    /// why it could not take it (kept, so finishing again retries).
    pub fn fetched(&self, id: &str, outcome: Result<String, String>, now: Instant) {
        let mut map = self.lock();
        let Some(u) = map.get_mut(id) else { return };
        u.touched = now;
        let done = outcome.is_ok();
        match outcome {
            Ok(path) => {
                u.state = UploadState::Done;
                u.path = Some(path);
            }
            Err(e) => {
                u.state = UploadState::Failed;
                u.error = Some(e);
                u.told = false;
            }
        }
        // Saved first: a crash in between leaves orphan files, which the next start deletes.
        self.save(&map, now);
        if done {
            self.remove_files(id);
        }
    }

    /// Cancel: forget it and delete its data.
    pub fn delete(&self, owner: &str, id: &str, now: Instant) -> Result<(), UploadError> {
        self.with_owned(owner, id, now, |_| Ok(()))?;
        self.remove(id, now);
        Ok(())
    }

    /// The file for `machine` to fetch, positioned at `from`, with its size. Only the machine
    /// the upload is for may: a view's upload once its fetch has started, a move pack once it is
    /// complete.
    pub fn content(
        &self,
        machine: &str,
        id: &str,
        from: u64,
        now: Instant,
    ) -> Result<(std::fs::File, u64), UploadError> {
        if !valid_id(id) {
            return Err(UploadError::NotFound);
        }
        self.sweep(now);
        let size = {
            let mut map = self.lock();
            let u = map.get_mut(id).ok_or(UploadError::NotFound)?;
            if u.machine != machine {
                return Err(UploadError::Forbidden(
                    "this upload is for another machine".into(),
                ));
            }
            let ready = match u.kind {
                UploadKind::Session => u.state == UploadState::Fetching,
                UploadKind::MovePack | UploadKind::Action | UploadKind::App => {
                    u.completed.is_some()
                        && matches!(u.state, UploadState::Complete | UploadState::Fetching)
                }
            };
            if !ready {
                return Err(UploadError::Conflict("this upload is not ready".into()));
            }
            u.touched = now;
            u.size
        };
        if from > size {
            return Err(UploadError::BadRequest("range past the end".into()));
        }
        let mut f = std::fs::File::open(self.file(id)).map_err(io)?;
        f.seek(SeekFrom::Start(from)).map_err(io)?;
        Ok((f, size))
    }

    /// Bytes held on disk now (declared sizes of uploads not yet fetched).
    pub fn held(&self) -> u64 {
        self.lock()
            .values()
            .filter(|u| u.holds_data())
            .map(|u| u.size)
            .sum()
    }

    #[cfg(test)]
    fn exists(&self, id: &str) -> bool {
        self.file(id).exists()
    }
}

fn mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1_000_000.0)
}

/// `Path` of the uploads folder under a fleet server's data dir.
pub fn dir_under(fleet_dir: &Path) -> PathBuf {
    fleet_dir.join("uploads")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHUNK: u64 = 16;

    fn store(total_cap: u64) -> (tempfile::TempDir, Uploads) {
        let d = tempfile::tempdir().unwrap();
        let u = Uploads::new(UploadSettings {
            max_file: 100,
            total_cap,
            chunk_size: CHUNK,
            ..UploadSettings::under(d.path().join("uploads"))
        })
        .unwrap();
        (d, u)
    }

    fn req(data: &[u8]) -> UploadRequest {
        UploadRequest {
            name: "clip.mp4".into(),
            size: data.len() as u64,
            sha256: hex::encode(Sha256::digest(data)),
            mime: "video/mp4".into(),
        }
    }

    fn send_all(u: &Uploads, id: &str, data: &[u8], now: Instant) {
        for (i, c) in data.chunks(CHUNK as usize).enumerate() {
            u.put_chunk("phone", id, i as u32, c, now).unwrap();
        }
    }

    #[test]
    fn a_complete_upload_checks_out_and_is_deleted_once_fetched() {
        let (_d, u) = store(1000);
        let now = Instant::now();
        let data: Vec<u8> = (0..40u8).collect();
        let st = u.create("phone", "s1", "mini", &req(&data), now).unwrap();
        assert_eq!((st.chunks, st.chunk_size), (3, CHUNK));
        assert!(st.received.is_empty());
        let id = st.upload_id.clone();
        // Out of order, and one sent twice.
        u.put_chunk("phone", &id, 2, &data[32..], now).unwrap();
        u.put_chunk("phone", &id, 0, &data[..16], now).unwrap();
        u.put_chunk("phone", &id, 0, &data[..16], now).unwrap();
        assert_eq!(u.status("phone", &id, now).unwrap().received, vec![0, 2]);
        assert!(matches!(
            u.check("phone", &id, now),
            Err(UploadError::Conflict(m)) if m.contains("1 chunks")
        ));
        u.put_chunk("phone", &id, 1, &data[16..32], now).unwrap();
        let c = u.check("phone", &id, now).unwrap();
        assert_eq!((c.machine.as_str(), c.size), ("mini", 40));
        u.fetching(&id, "mini", now);
        let (mut f, size) = u.content("mini", &id, 10, now).unwrap();
        let mut rest = Vec::new();
        f.read_to_end(&mut rest).unwrap();
        assert_eq!((size, rest.as_slice()), (40, &data[10..]));
        assert_eq!(u.held(), 40);
        u.fetched(&id, Ok(".pooltime-uploads/clip.mp4".into()), now);
        assert!(!u.exists(&id), "deleted right after the fetch");
        assert_eq!(u.held(), 0);
        let st = u.status("phone", &id, now).unwrap();
        assert_eq!(st.state, UploadState::Done);
        assert_eq!(st.path.as_deref(), Some(".pooltime-uploads/clip.mp4"));
    }

    #[test]
    fn a_wrong_sha256_is_refused_and_the_upload_deleted() {
        let (_d, u) = store(1000);
        let now = Instant::now();
        let data = [7u8; 20];
        let mut r = req(&data);
        r.sha256 = "0".repeat(64);
        let id = u.create("phone", "s", "m", &r, now).unwrap().upload_id;
        send_all(&u, &id, &data, now);
        assert_eq!(u.check("phone", &id, now), Err(UploadError::Mismatch));
        assert!(!u.exists(&id));
        assert_eq!(
            u.status("phone", &id, now).unwrap_err(),
            UploadError::NotFound
        );
    }

    #[test]
    fn sizes_are_checked_at_create_and_per_chunk() {
        let (_d, u) = store(1000);
        let now = Instant::now();
        let mut big = req(&[0; 10]);
        big.size = 101;
        assert!(matches!(
            u.create("phone", "s", "m", &big, now),
            Err(UploadError::TooBig(_))
        ));
        let data = [1u8; 20];
        let id = u
            .create("phone", "s", "m", &req(&data), now)
            .unwrap()
            .upload_id;
        // The last chunk is 4 bytes: 5 is past the file's size.
        assert!(matches!(
            u.put_chunk("phone", &id, 1, &[1; 5], now),
            Err(UploadError::TooBig(_))
        ));
        assert!(matches!(
            u.put_chunk("phone", &id, 2, &[1; 4], now),
            Err(UploadError::TooBig(_))
        ));
        assert!(matches!(
            u.put_chunk("phone", &id, 0, &[1; 3], now),
            Err(UploadError::BadRequest(_))
        ));
        for bad in [
            UploadRequest {
                size: 0,
                ..req(&data)
            },
            UploadRequest {
                sha256: "XYZ".into(),
                ..req(&data)
            },
            UploadRequest {
                name: " ".into(),
                ..req(&data)
            },
        ] {
            assert!(matches!(
                u.create("phone", "s", "m", &bad, now),
                Err(UploadError::BadRequest(_))
            ));
        }
    }

    #[test]
    fn only_the_view_that_made_it_may_add_finish_or_cancel_and_only_its_machine_fetch() {
        let (_d, u) = store(1000);
        let now = Instant::now();
        let data = [3u8; 10];
        let id = u
            .create("phone", "s", "mini", &req(&data), now)
            .unwrap()
            .upload_id;
        let forbidden = |r: Result<(), UploadError>| matches!(r, Err(UploadError::Forbidden(_)));
        assert!(forbidden(u.put_chunk("tablet", &id, 0, &data, now)));
        assert!(forbidden(u.delete("tablet", &id, now)));
        assert!(forbidden(u.check("tablet", &id, now).map(drop)));
        assert!(forbidden(u.status("tablet", &id, now).map(drop)));
        u.put_chunk("phone", &id, 0, &data, now).unwrap();
        u.check("phone", &id, now).unwrap();
        u.fetching(&id, "mini", now);
        assert!(forbidden(u.content("other", &id, 0, now).map(drop)));
        assert!(u.content("mini", &id, 0, now).is_ok());
        assert!(matches!(
            u.content("mini", "../etc/passwd", 0, now),
            Err(UploadError::NotFound)
        ));
    }

    #[test]
    fn content_is_only_served_while_fetching() {
        let (_d, u) = store(1000);
        let now = Instant::now();
        let data = [3u8; 10];
        let id = u
            .create("phone", "s", "mini", &req(&data), now)
            .unwrap()
            .upload_id;
        assert!(matches!(
            u.content("mini", &id, 0, now),
            Err(UploadError::Conflict(_))
        ));
    }

    #[test]
    fn an_upload_untouched_for_an_hour_is_deleted() {
        let (_d, u) = store(1000);
        let t0 = Instant::now();
        let data = [5u8; 20];
        let id = u
            .create("phone", "s", "m", &req(&data), t0)
            .unwrap()
            .upload_id;
        // A chunk at 50 minutes keeps it another hour.
        u.put_chunk("phone", &id, 0, &data[..16], t0 + Duration::from_secs(3000))
            .unwrap();
        assert!(u
            .status("phone", &id, t0 + Duration::from_secs(6500))
            .is_ok());
        u.sweep(t0 + Duration::from_secs(6601));
        assert!(!u.exists(&id));
        assert_eq!(
            u.status("phone", &id, t0 + Duration::from_secs(6601)),
            Err(UploadError::NotFound)
        );
        assert_eq!(u.held(), 0);
    }

    #[test]
    fn the_total_cap_refuses_new_uploads_until_space_frees() {
        let (_d, u) = store(50);
        let now = Instant::now();
        let a = u
            .create("phone", "s", "m", &req(&[1; 30]), now)
            .unwrap()
            .upload_id;
        assert!(matches!(
            u.create("phone", "s", "m", &req(&[2; 30]), now),
            Err(UploadError::Full(m)) if m.contains("full")
        ));
        assert!(u.create("phone", "s", "m", &req(&[2; 20]), now).is_ok());
        u.delete("phone", &a, now).unwrap();
        assert!(!u.exists(&a));
        assert!(u.create("phone", "s", "m", &req(&[3; 30]), now).is_ok());
    }

    #[test]
    fn a_failed_fetch_keeps_the_data_and_takes_chunks_again() {
        let (_d, u) = store(1000);
        let now = Instant::now();
        let data = [9u8; 10];
        let id = u
            .create("phone", "s", "m", &req(&data), now)
            .unwrap()
            .upload_id;
        u.put_chunk("phone", &id, 0, &data, now).unwrap();
        u.check("phone", &id, now).unwrap();
        u.fetching(&id, "m", now);
        assert!(matches!(
            u.put_chunk("phone", &id, 0, &data, now),
            Err(UploadError::Conflict(_))
        ));
        assert!(!u.fetching(&id, "m", now), "one fetch at a time");
        u.fetched(&id, Err("disk full".into()), now);
        assert_eq!(
            u.untold_failure("phone", &id, now).as_deref(),
            Some("disk full")
        );
        assert_eq!(u.untold_failure("phone", &id, now), None);
        let st = u.status("phone", &id, now).unwrap();
        assert_eq!(st.state, UploadState::Failed);
        assert_eq!(st.error.as_deref(), Some("disk full"));
        assert!(u.exists(&id));
        assert!(u.check("phone", &id, now).is_ok());
    }

    fn small(dir: &Path) -> UploadSettings {
        UploadSettings {
            max_file: 100,
            pack_max_file: 200,
            total_cap: 1000,
            chunk_size: CHUNK,
            ..UploadSettings::under(dir.join("uploads"))
        }
    }

    const SOURCE: &str = "machine:laptop";

    fn send_pack(u: &Uploads, id: &str, data: &[u8], now: Instant) {
        for (i, c) in data.chunks(CHUNK as usize).enumerate() {
            u.put_chunk(SOURCE, id, i as u32, c, now).unwrap();
        }
    }

    fn read_all(mut f: std::fs::File) -> Vec<u8> {
        let mut out = Vec::new();
        f.read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn index_survives_restart() {
        let d = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let data: Vec<u8> = (0..40u8).collect();
        let id = {
            let u = Uploads::new(small(d.path())).unwrap();
            let id = u
                .create_pack(SOURCE, "mv1", "mini-1", &req(&data), now)
                .unwrap()
                .upload_id;
            send_pack(&u, &id, &data, now);
            u.check(SOURCE, &id, now).unwrap();
            assert_eq!(
                u.status(SOURCE, &id, now).unwrap().state,
                UploadState::Complete
            );
            id
        };
        let u = Uploads::new(small(d.path())).unwrap();
        let now = Instant::now();
        let st = u.status(SOURCE, &id, now).unwrap();
        assert_eq!(st.state, UploadState::Complete);
        assert_eq!(st.received, vec![0, 1, 2]);
        let (f, size) = u.content("mini-1", &id, 0, now).unwrap();
        assert_eq!((size, read_all(f)), (40, data));
    }

    #[test]
    fn incomplete_upload_resumes_after_restart() {
        let d = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let data: Vec<u8> = (0..40u8).collect();
        let id = {
            let u = Uploads::new(small(d.path())).unwrap();
            let id = u
                .create("phone", "s1", "mini", &req(&data), now)
                .unwrap()
                .upload_id;
            u.put_chunk("phone", &id, 0, &data[..16], now).unwrap();
            u.put_chunk("phone", &id, 1, &data[16..32], now).unwrap();
            id
        };
        let u = Uploads::new(small(d.path())).unwrap();
        let now = Instant::now();
        let st = u.status("phone", &id, now).unwrap();
        assert_eq!((st.state, st.chunks), (UploadState::Receiving, 3));
        assert_eq!(st.received, vec![0, 1], "chunk 2 is missing");
        assert!(matches!(
            u.check("phone", &id, now),
            Err(UploadError::Conflict(m)) if m.contains("1 chunks")
        ));
        u.put_chunk("phone", &id, 2, &data[32..], now).unwrap();
        let c = u.check("phone", &id, now).unwrap();
        assert_eq!((c.session_id.as_str(), c.machine.as_str()), ("s1", "mini"));
    }

    #[test]
    fn a_fetch_under_way_at_restart_is_fetched_again() {
        let d = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let data = [4u8; 10];
        let id = {
            let u = Uploads::new(small(d.path())).unwrap();
            let id = u
                .create("phone", "s", "mini", &req(&data), now)
                .unwrap()
                .upload_id;
            u.put_chunk("phone", &id, 0, &data, now).unwrap();
            u.check("phone", &id, now).unwrap();
            assert!(u.fetching(&id, "mini", now));
            // Another upload's create writes the index with this one fetching.
            u.create("phone", "s", "mini", &req(&data), now).unwrap();
            id
        };
        let u = Uploads::new(small(d.path())).unwrap();
        let now = Instant::now();
        let st = u.status("phone", &id, now).unwrap();
        assert_eq!((st.state, st.received), (UploadState::Receiving, vec![0]));
        u.check("phone", &id, now).unwrap();
        assert!(
            u.fetching(&id, "mini", now),
            "a finish queues the fetch again"
        );
    }

    #[test]
    fn orphan_parts_removed_on_start() {
        let d = tempfile::tempdir().unwrap();
        let cfg = small(d.path());
        let now = Instant::now();
        let kept = {
            let u = Uploads::new(cfg.clone()).unwrap();
            let kept = u
                .create("phone", "s", "m", &req(&[1; 10]), now)
                .unwrap()
                .upload_id;
            let fetched = u
                .create("phone", "s", "m", &req(&[2; 10]), now)
                .unwrap()
                .upload_id;
            u.put_chunk("phone", &fetched, 0, &[2; 10], now).unwrap();
            u.check("phone", &fetched, now).unwrap();
            u.fetching(&fetched, "m", now);
            u.fetched(&fetched, Ok("clip.mp4".into()), now);
            kept
        };
        let orphan = "0123456789abcdef0123456789abcdef";
        for name in [format!("{orphan}.part"), format!("{orphan}.chunks")] {
            std::fs::write(cfg.dir.join(name), b"left over").unwrap();
        }
        std::fs::write(cfg.dir.join("notes.txt"), b"not ours").unwrap();
        let u = Uploads::new(cfg.clone()).unwrap();
        assert!(!cfg.dir.join(format!("{orphan}.part")).exists());
        assert!(!cfg.dir.join(format!("{orphan}.chunks")).exists());
        assert!(cfg.dir.join("notes.txt").exists(), "only upload files go");
        assert!(u.exists(&kept));
        assert!(cfg.dir.join(format!("{kept}.chunks")).exists());
        assert!(u.status("phone", &kept, Instant::now()).is_ok());
    }

    #[test]
    fn an_unreadable_index_starts_empty() {
        let d = tempfile::tempdir().unwrap();
        let cfg = small(d.path());
        let id = Uploads::new(cfg.clone())
            .unwrap()
            .create("phone", "s", "m", &req(&[1; 10]), Instant::now())
            .unwrap()
            .upload_id;
        std::fs::write(cfg.dir.join(INDEX), b"{not json").unwrap();
        let u = Uploads::new(cfg).unwrap();
        assert!(!u.exists(&id));
        assert_eq!(u.held(), 0);
    }

    #[test]
    fn expired_uploads_are_dropped_on_start() {
        let d = tempfile::tempdir().unwrap();
        let cfg = UploadSettings {
            ttl: Duration::from_millis(1),
            ..small(d.path())
        };
        let id = Uploads::new(cfg.clone())
            .unwrap()
            .create("phone", "s", "m", &req(&[1; 10]), Instant::now())
            .unwrap()
            .upload_id;
        std::thread::sleep(Duration::from_millis(20));
        let u = Uploads::new(cfg).unwrap();
        assert!(!u.exists(&id));
        assert_eq!(u.held(), 0);
    }

    #[test]
    fn pack_over_200_mib_refused() {
        let d = tempfile::tempdir().unwrap();
        let cfg = UploadSettings::under(d.path().join("uploads"));
        assert_eq!(cfg.pack_max_file, 200 << 20);
        assert_eq!(cfg.pack_ttl, Duration::from_secs(2 * 3600));
        let u = Uploads::new(cfg).unwrap();
        let mut big = req(&[0; 10]);
        big.size = MOVE_PACK_MAX + 1;
        assert!(matches!(
            u.create_pack(SOURCE, "mv1", "mini-1", &big, Instant::now()),
            Err(UploadError::TooBig(_))
        ));
        // A pack's limit is its own: bigger than a view's file may be.
        let u = Uploads::new(small(d.path())).unwrap();
        let mut mid = req(&[0; 10]);
        mid.size = 150;
        let now = Instant::now();
        assert!(u.create_pack(SOURCE, "mv1", "mini-1", &mid, now).is_ok());
        assert!(matches!(
            u.create("phone", "s", "m", &mid, now),
            Err(UploadError::TooBig(_))
        ));
        mid.size = 201;
        assert!(matches!(
            u.create_pack(SOURCE, "mv2", "mini-1", &mid, now),
            Err(UploadError::TooBig(_))
        ));
    }

    #[test]
    fn pack_files_are_0600() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let cfg = small(d.path());
        let u = Uploads::new(cfg.clone()).unwrap();
        let data = [6u8; 20];
        let id = u
            .create_pack(SOURCE, "mv1", "mini-1", &req(&data), Instant::now())
            .unwrap()
            .upload_id;
        send_pack(&u, &id, &data, Instant::now());
        for name in [format!("{id}.part"), format!("{id}.chunks"), INDEX.into()] {
            let mode = std::fs::metadata(cfg.dir.join(&name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
        let mode = std::fs::metadata(&cfg.dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn pack_fetchable_only_by_target() {
        let d = tempfile::tempdir().unwrap();
        let u = Uploads::new(small(d.path())).unwrap();
        let now = Instant::now();
        let data = [8u8; 20];
        let id = u
            .create_pack(SOURCE, "mv1", "mini-1", &req(&data), now)
            .unwrap()
            .upload_id;
        let forbidden = |r: Result<(), UploadError>| matches!(r, Err(UploadError::Forbidden(_)));
        assert!(forbidden(u.put_chunk(
            "view:phone",
            &id,
            0,
            &data[..16],
            now
        )));
        assert!(forbidden(u.put_chunk(
            "machine:mini-1",
            &id,
            0,
            &data[..16],
            now
        )));
        assert!(forbidden(u.status("view:phone", &id, now).map(drop)));
        send_pack(&u, &id, &data, now);
        assert!(matches!(
            u.content("mini-1", &id, 0, now),
            Err(UploadError::Conflict(_))
        ));
        u.check(SOURCE, &id, now).unwrap();
        assert!(matches!(
            u.put_chunk(SOURCE, &id, 0, &data[..16], now),
            Err(UploadError::Conflict(_))
        ));
        assert!(forbidden(u.content("laptop", &id, 0, now).map(drop)));
        let (f, _) = u.content("mini-1", &id, 4, now).unwrap();
        assert_eq!(read_all(f), data[4..]);
        assert!(
            !u.fetching(&id, "laptop", now),
            "nobody else fetches a pack"
        );
        assert!(u.fetching(&id, "mini-1", now));
        assert!(u.content("mini-1", &id, 0, now).is_ok());
        u.delete(SOURCE, &id, now).unwrap();
        assert!(!u.exists(&id));
    }

    #[test]
    fn an_unchecked_pack_is_neither_fetched_nor_served() {
        let d = tempfile::tempdir().unwrap();
        let u = Uploads::new(small(d.path())).unwrap();
        let now = Instant::now();
        let data = [5u8; 20];
        let id = u
            .create_pack(SOURCE, "mv1", "mini-1", &req(&data), now)
            .unwrap()
            .upload_id;
        send_pack(&u, &id, &data, now);
        assert!(!u.fetching(&id, "mini-1", now), "not checked yet");
        assert!(matches!(
            u.content("mini-1", &id, 0, now),
            Err(UploadError::Conflict(_))
        ));
        u.check(SOURCE, &id, now).unwrap();
        assert!(u.fetching(&id, "mini-1", now));
        assert!(u.content("mini-1", &id, 0, now).is_ok());
    }

    #[test]
    fn an_incomplete_upload_without_its_chunk_map_is_dropped_on_start() {
        let d = tempfile::tempdir().unwrap();
        let cfg = small(d.path());
        let now = Instant::now();
        let (lost, short) = {
            let u = Uploads::new(cfg.clone()).unwrap();
            let ids = [0u8, 1].map(|b| {
                u.create("phone", "s", "m", &req(&[b; 40]), now)
                    .unwrap()
                    .upload_id
            });
            for id in &ids {
                u.put_chunk("phone", id, 0, &[0; 16], now).unwrap();
            }
            (ids[0].clone(), ids[1].clone())
        };
        std::fs::remove_file(cfg.dir.join(format!("{lost}.chunks"))).unwrap();
        std::fs::write(cfg.dir.join(format!("{short}.chunks")), [1u8]).unwrap();
        let u = Uploads::new(cfg.clone()).unwrap();
        for id in [&lost, &short] {
            assert_eq!(
                u.status("phone", id, Instant::now()),
                Err(UploadError::NotFound)
            );
            assert!(!u.exists(id), "its data went too");
        }
        assert_eq!(u.held(), 0);
    }

    #[test]
    fn pack_swept_two_hours_after_complete() {
        let d = tempfile::tempdir().unwrap();
        let u = Uploads::new(small(d.path())).unwrap();
        let t0 = Instant::now();
        let data = [2u8; 20];
        let id = u
            .create_pack(SOURCE, "mv1", "mini-1", &req(&data), t0)
            .unwrap()
            .upload_id;
        let done = t0 + Duration::from_secs(600);
        send_pack(&u, &id, &data, done);
        u.check(SOURCE, &id, done).unwrap();
        let min = |m: u64| done + Duration::from_secs(m * 60);
        // Fetching it does not keep it longer.
        assert!(u.content("mini-1", &id, 0, min(110)).is_ok());
        u.sweep(min(119));
        assert!(u.exists(&id));
        u.sweep(min(120));
        assert!(!u.exists(&id));
        assert_eq!(u.status(SOURCE, &id, min(120)), Err(UploadError::NotFound));
        assert_eq!(u.held(), 0);
    }

    const FETCHER: &str = "machine:laptop";

    #[test]
    fn an_action_upload_is_only_for_its_destination() {
        let d = tempfile::tempdir().unwrap();
        let u = Uploads::new(small(d.path())).unwrap();
        let now = Instant::now();
        let data = [4u8; 20];
        let id = u
            .create_action(FETCHER, "ac1", "mini-1", &req(&data), now)
            .unwrap()
            .upload_id;
        for (i, c) in data.chunks(CHUNK as usize).enumerate() {
            u.put_chunk(FETCHER, &id, i as u32, c, now).unwrap();
        }
        assert!(matches!(
            u.content("mini-1", &id, 0, now),
            Err(UploadError::Conflict(_))
        ));
        u.check(FETCHER, &id, now).unwrap();
        assert!(matches!(
            u.content("mini-2", &id, 0, now),
            Err(UploadError::Forbidden(_))
        ));
        let (f, size) = u.content("mini-1", &id, 0, now).unwrap();
        assert_eq!((size, read_all(f)), (20, data.to_vec()));
        // Only the machine that uploads it asks about it, and sees the action it is for.
        assert_eq!(
            u.action_info(FETCHER, &id, now).unwrap().0.as_deref(),
            Some("ac1")
        );
        assert!(matches!(
            u.action_info("machine:mini-1", &id, now),
            Err(UploadError::Forbidden(_))
        ));
        // It is no move pack.
        assert_eq!(u.pack_info(FETCHER, &id, now).unwrap().0, None);
        assert!(u.fetching(&id, "mini-1", now));
        assert!(!u.fetching(&id, "mini-1", now));
    }

    #[test]
    fn an_action_upload_over_25_mib_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let cfg = UploadSettings::under(d.path().join("uploads"));
        assert_eq!(cfg.action_max_file, 25 << 20);
        assert_eq!(cfg.action_ttl, Duration::from_secs(3600));
        let u = Uploads::new(cfg).unwrap();
        let mut big = req(&[0; 10]);
        big.size = ACTION_FILE_MAX + 1;
        assert!(matches!(
            u.create_action(FETCHER, "ac1", "mini-1", &big, Instant::now()),
            Err(UploadError::TooBig(_))
        ));
        big.size = ACTION_FILE_MAX;
        assert!(u
            .create_action(FETCHER, "ac1", "mini-1", &big, Instant::now())
            .is_ok());
    }

    #[test]
    fn an_app_upload_takes_up_to_500_mib_and_is_an_actions_file() {
        let d = tempfile::tempdir().unwrap();
        let cfg = UploadSettings::under(d.path().join("uploads"));
        assert_eq!(cfg.app_max_file, 500 << 20);
        let u = Uploads::new(cfg).unwrap();
        let mut big = req(&[0; 10]);
        big.size = APP_FILE_MAX + 1;
        assert!(matches!(
            u.create_app(FETCHER, "ac1", "mini-1", &big, Instant::now()),
            Err(UploadError::TooBig(_))
        ));
        // The same size is too big for a fetched file.
        big.size = APP_FILE_MAX;
        assert!(matches!(
            u.create_action(FETCHER, "ac1", "mini-1", &big, Instant::now()),
            Err(UploadError::TooBig(_))
        ));
        let st = u
            .create_app(FETCHER, "ac2", "mini-1", &big, Instant::now())
            .unwrap();
        assert_eq!(
            u.action_info(FETCHER, &st.upload_id, Instant::now())
                .unwrap()
                .0
                .as_deref(),
            Some("ac2")
        );
        assert_eq!(
            u.pack_info(FETCHER, &st.upload_id, Instant::now())
                .unwrap()
                .0,
            None
        );
    }

    #[test]
    fn a_complete_action_upload_goes_after_an_hour() {
        let d = tempfile::tempdir().unwrap();
        let u = Uploads::new(small(d.path())).unwrap();
        let t0 = Instant::now();
        let data = [2u8; 20];
        let id = u
            .create_action(FETCHER, "ac1", "mini-1", &req(&data), t0)
            .unwrap()
            .upload_id;
        let done = t0 + Duration::from_secs(600);
        for (i, c) in data.chunks(CHUNK as usize).enumerate() {
            u.put_chunk(FETCHER, &id, i as u32, c, done).unwrap();
        }
        u.check(FETCHER, &id, done).unwrap();
        let min = |m: u64| done + Duration::from_secs(m * 60);
        // Fetching it does not keep it longer.
        assert!(u.content("mini-1", &id, 0, min(50)).is_ok());
        u.sweep(min(59));
        assert!(u.exists(&id));
        u.sweep(min(60));
        assert!(!u.exists(&id));
        assert_eq!(u.status(FETCHER, &id, min(60)), Err(UploadError::NotFound));
    }

    #[test]
    fn a_fetched_action_upload_is_deleted() {
        let d = tempfile::tempdir().unwrap();
        let u = Uploads::new(small(d.path())).unwrap();
        let now = Instant::now();
        let data = [3u8; 20];
        let id = u
            .create_action(FETCHER, "ac1", "mini-1", &req(&data), now)
            .unwrap()
            .upload_id;
        for (i, c) in data.chunks(CHUNK as usize).enumerate() {
            u.put_chunk(FETCHER, &id, i as u32, c, now).unwrap();
        }
        u.check(FETCHER, &id, now).unwrap();
        assert!(u.fetching(&id, "mini-1", now));
        u.fetched(&id, Ok("/home/me/report.pdf".into()), now);
        assert!(!u.exists(&id));
        assert_eq!(u.held(), 0);
    }

    #[test]
    fn a_complete_action_upload_survives_a_restart_and_still_goes_after_an_hour() {
        let d = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let data = [9u8; 20];
        let id = {
            let u = Uploads::new(small(d.path())).unwrap();
            let id = u
                .create_action(FETCHER, "ac1", "mini-1", &req(&data), now)
                .unwrap()
                .upload_id;
            for (i, c) in data.chunks(CHUNK as usize).enumerate() {
                u.put_chunk(FETCHER, &id, i as u32, c, now).unwrap();
            }
            u.check(FETCHER, &id, now).unwrap();
            id
        };
        let u = Uploads::new(small(d.path())).unwrap();
        let now = Instant::now();
        assert_eq!(
            u.action_info(FETCHER, &id, now).unwrap().0.as_deref(),
            Some("ac1")
        );
        assert!(u.content("mini-1", &id, 0, now).is_ok());
        u.sweep(now + Duration::from_secs(3600));
        assert!(!u.exists(&id));
    }

    #[test]
    fn an_unfinished_pack_expires_like_any_upload() {
        let d = tempfile::tempdir().unwrap();
        let u = Uploads::new(small(d.path())).unwrap();
        let t0 = Instant::now();
        let id = u
            .create_pack(SOURCE, "mv1", "mini-1", &req(&[2; 20]), t0)
            .unwrap()
            .upload_id;
        u.sweep(t0 + Duration::from_secs(3600));
        assert!(!u.exists(&id));
    }
}
