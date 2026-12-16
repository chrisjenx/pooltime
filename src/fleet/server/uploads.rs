//! Files a view uploads for a session's machine, held by the server until that machine fetches
//! them. A view sends a file in chunks ([`UPLOAD_CHUNK_BYTES`], so a proxy that cuts long
//! requests or limits bodies lets each through, and a dropped connection costs one chunk); the
//! server checks the whole file's SHA-256, has the machine fetch it, and deletes it.
//!
//! Nothing here is persisted: a restart forgets every upload and empties the folder. Uploads are
//! in memory and on disk under the fleet server's data dir, at most [`UploadSettings::total_cap`]
//! bytes of them at once; one untouched for [`UploadSettings::ttl`] is deleted.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::fleet::proto::{
    UploadRequest, UploadState, UploadStatus, MAX_UPLOAD_BYTES, UPLOAD_CHUNK_BYTES,
};

/// Where uploads are kept and how much of them.
#[derive(Clone, Debug)]
pub struct UploadSettings {
    pub dir: PathBuf,
    pub max_file: u64,
    /// All pending uploads together (their declared sizes).
    pub total_cap: u64,
    /// An upload untouched (no chunk, no fetch) this long is deleted.
    pub ttl: Duration,
    pub chunk_size: u64,
    /// How long a view's `finish` waits for the machine before answering "still fetching".
    pub finish_wait: Duration,
    /// How long the machine has to fetch a complete upload.
    pub fetch_wait: Duration,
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
        }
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
    owner: String,
    session_id: String,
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
}

impl Upload {
    /// Its data is still on disk (not yet fetched).
    fn holds_data(&self) -> bool {
        self.state != UploadState::Done
    }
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

impl Uploads {
    /// Uploads under `cfg.dir`, emptied first (a restart forgets every upload).
    pub fn new(cfg: UploadSettings) -> std::io::Result<Uploads> {
        match std::fs::remove_dir_all(&cfg.dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        crate::fleet::tls::create_private_dir(&cfg.dir).map_err(std::io::Error::other)?;
        Ok(Uploads {
            cfg,
            inner: Mutex::new(HashMap::new()),
        })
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

    fn chunks_of(&self, size: u64) -> u32 {
        size.div_ceil(self.cfg.chunk_size) as u32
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

    /// Delete uploads untouched for the ttl (and the records of fetched ones as old).
    pub fn sweep(&self, now: Instant) {
        let ttl = self.cfg.ttl;
        let gone: Vec<String> = self
            .lock()
            .iter()
            .filter(|(_, u)| now.saturating_duration_since(u.touched) >= ttl)
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            self.remove(&id);
        }
    }

    fn remove(&self, id: &str) {
        self.lock().remove(id);
        let _ = std::fs::remove_file(self.file(id));
    }

    /// The upload `id` of view `owner` (sweeping first).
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
            return Err(UploadError::Forbidden(
                "this upload belongs to another view".into(),
            ));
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
        if req.size > self.cfg.max_file {
            return Err(UploadError::TooBig(format!(
                "the file is {} MB; at most {} MB can be uploaded",
                mb(req.size),
                mb(self.cfg.max_file)
            )));
        }
        self.sweep(now);
        let id = crate::util::random_hex(16);
        {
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
            map.insert(
                id.clone(),
                Upload {
                    owner: owner.to_owned(),
                    session_id: session_id.to_owned(),
                    machine: machine.to_owned(),
                    name: req.name.clone(),
                    size: req.size,
                    sha256: req.sha256.clone(),
                    mime: req.mime.chars().take(255).collect(),
                    received: vec![false; self.chunks_of(req.size) as usize],
                    state: UploadState::Receiving,
                    path: None,
                    error: None,
                    told: false,
                    touched: now,
                },
            );
        }
        let made = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.file(&id))
            .and_then(|f| f.set_len(req.size));
        if let Err(e) = made {
            self.remove(&id);
            return Err(io(e));
        }
        self.status(owner, &id, now)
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
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(self.file(id))
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => UploadError::NotFound,
                _ => io(e),
            })?;
        f.seek(SeekFrom::Start(start)).map_err(io)?;
        f.write_all(bytes).map_err(io)?;
        let mut map = self.lock();
        let u = map.get_mut(id).ok_or(UploadError::NotFound)?;
        u.received[index as usize] = true;
        u.touched = now;
        Ok(())
    }

    /// Check that every chunk is in and the file is the one announced (reading it whole: call off
    /// the async threads). A mismatch deletes the upload.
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
            self.remove(id);
            return Err(UploadError::Mismatch);
        }
        self.with_owned(owner, id, now, |u| {
            u.touched = now;
            Ok(Complete {
                session_id: u.session_id.clone(),
                machine: u.machine.clone(),
                name: u.name.clone(),
                size: u.size,
                sha256: u.sha256.clone(),
            })
        })
    }

    /// Mark it fetched by `machine` now, unless a fetch is already under way (or done): whether
    /// the caller should queue the fetch.
    pub fn fetching(&self, id: &str, machine: &str, now: Instant) -> bool {
        let mut map = self.lock();
        let Some(u) = map.get_mut(id) else {
            return false;
        };
        if matches!(u.state, UploadState::Fetching | UploadState::Done) {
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
        let done = {
            let mut map = self.lock();
            let Some(u) = map.get_mut(id) else { return };
            u.touched = now;
            match outcome {
                Ok(path) => {
                    u.state = UploadState::Done;
                    u.path = Some(path);
                    true
                }
                Err(e) => {
                    u.state = UploadState::Failed;
                    u.error = Some(e);
                    u.told = false;
                    false
                }
            }
        };
        if done {
            let _ = std::fs::remove_file(self.file(id));
        }
    }

    /// Cancel: forget it and delete its data.
    pub fn delete(&self, owner: &str, id: &str, now: Instant) -> Result<(), UploadError> {
        self.with_owned(owner, id, now, |_| Ok(()))?;
        self.remove(id);
        Ok(())
    }

    /// The file for `machine` to fetch, positioned at `from`, with its size. Only the machine
    /// the upload is for may, and only once it is complete.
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
            if u.state != UploadState::Fetching {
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

    #[test]
    fn a_restart_empties_the_folder() {
        let d = tempfile::tempdir().unwrap();
        let cfg = UploadSettings::under(d.path().join("uploads"));
        let u = Uploads::new(cfg.clone()).unwrap();
        let id = u
            .create("phone", "s", "m", &req(&[1; 10]), Instant::now())
            .unwrap()
            .upload_id;
        assert!(u.exists(&id));
        let u = Uploads::new(cfg).unwrap();
        assert!(!u.exists(&id));
        assert!(d.path().join("uploads").is_dir());
    }
}
