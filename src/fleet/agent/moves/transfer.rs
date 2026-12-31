//! Moving a pack through the server: the source uploads it in resumable chunks
//! ([`upload_pack`], over the generic [`upload_file`] that a cross-machine fetch uses too), the
//! target downloads it, picking up after a cut connection with a range ([`download_pack`],
//! sharing [`fetch_content`] with the uploads views send to sessions).

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};

use super::Link;
use crate::fleet::proto::{PackRef, UploadRequest, UploadState, UploadStatus, UPLOAD_CHUNK_BYTES};

/// How many rounds of sending the chunks the server says it lacks are made before giving up.
const ROUNDS: u32 = 5;
/// How long a transfer keeps trying while no request of it works (a VPN reconnecting, a
/// laptop changing networks); a request that works starts it again.
pub(crate) const GIVE_UP: Duration = if cfg!(test) {
    Duration::from_secs(5)
} else {
    Duration::from_secs(10 * 60)
};
/// One download request's limit; a cut one picks up where it was (a proxy may cut much sooner).
const FETCH_TIMEOUT: Duration = Duration::from_secs(600);
/// One chunk's or call's limit.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// The first pause before trying again; each next one is twice as long, up to [`PAUSE_MAX`].
const PAUSE: Duration = if cfg!(test) {
    Duration::from_millis(10)
} else {
    Duration::from_millis(500)
};
/// The longest pause between tries.
const PAUSE_MAX: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(30)
};

/// What a transfer reports as it goes: bytes done of the total.
pub type Progress<'a> = &'a mut (dyn FnMut(u64, u64) + Send);

/// `37% (74/200 MiB)`.
pub fn percent(done: u64, total: u64) -> String {
    let pct = (done.min(total) * 100).checked_div(total).unwrap_or(100) as u32;
    let mib = |b: u64| {
        let m = b as f64 / f64::from(1 << 20);
        if total >= 10 << 20 {
            format!("{}", m.floor() as u64)
        } else {
            format!("{m:.1}")
        }
    };
    format!("{pct}% ({}/{} MiB)", mib(done.min(total)), mib(total))
}

/// The tries of one transfer: given up once nothing worked for [`GIVE_UP`], or at once on an
/// answer that won't change (the move is gone, the request refused).
struct Retry {
    last_ok: Instant,
    n: u32,
}

impl Retry {
    fn new() -> Retry {
        Retry {
            last_ok: Instant::now(),
            n: 0,
        }
    }

    /// A request worked.
    fn ok(&mut self) {
        self.last_ok = Instant::now();
        self.n = 0;
    }

    /// A request failed with `e`: the error to give up with, else (after a pause) `Ok`.
    async fn failed(&mut self, what: &str, e: anyhow::Error) -> Result<()> {
        if final_error(&e) {
            return Err(e.context(format!("{what} failed")));
        }
        if self.last_ok.elapsed() >= GIVE_UP {
            return Err(e.context(format!(
                "{what} kept failing for {} minutes",
                GIVE_UP.as_secs().div_ceil(60)
            )));
        }
        self.n += 1;
        let pause = PAUSE
            .saturating_mul(1u32 << (self.n - 1).min(16))
            .min(PAUSE_MAX);
        tracing::debug!("{what} failed ({e:#}); trying again in {pause:?}");
        tokio::time::sleep(pause).await;
        Ok(())
    }
}

/// An answer trying again won't change: the server refused the fetch, or a request with a
/// 4xx other than 408 and 429.
fn final_error(e: &anyhow::Error) -> bool {
    if e.downcast_ref::<FinalFetchError>().is_some() {
        return true;
    }
    crate::fleet::retry::refused(e)
        .is_some_and(|r| r.status.is_client_error() && !matches!(r.status.as_u16(), 408 | 429))
}

/// Where downloaded bytes go.
pub(crate) trait Sink: Send {
    /// The bytes it holds so far (where a resumed download starts).
    fn written(&self) -> u64;
    fn write(&mut self, bytes: &[u8]) -> Result<()>;
}

impl Sink for crate::fleet::agent::uploads::Incoming {
    fn written(&self) -> u64 {
        crate::fleet::agent::uploads::Incoming::written(self)
    }
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        crate::fleet::agent::uploads::Incoming::write(self, bytes)
    }
}

/// The server refused a fetch for good (gone, not this machine's).
#[derive(Debug)]
pub(crate) struct FinalFetchError;

impl std::fmt::Display for FinalFetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server refused the fetch")
    }
}

/// Fetch upload `upload_id` (`size` bytes) into `sink` from where it is, again with a range
/// after a cut connection, until nothing came for [`GIVE_UP`]; `progress` hears of each piece.
pub(crate) async fn fetch_content(
    link: &Link,
    upload_id: &str,
    size: u64,
    sink: &mut dyn Sink,
    progress: Progress<'_>,
) -> Result<()> {
    let path = format!("/fleet/v1/uploads/{upload_id}/content");
    let mut retry = Retry::new();
    while sink.written() < size {
        let from = sink.written();
        let mut req = link
            .request(reqwest::Method::GET, &path)
            .timeout(FETCH_TIMEOUT);
        if from > 0 {
            req = req.header("range", format!("bytes={from}-"));
        }
        let got: Result<()> = async {
            let mut resp = req.send().await?;
            let want = if from > 0 {
                reqwest::StatusCode::PARTIAL_CONTENT
            } else {
                reqwest::StatusCode::OK
            };
            if resp.status() != want {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                let err = anyhow!("the server answered {status}: {}", text.trim());
                // Its answer is final unless it says to come back.
                return Err(if status.is_server_error() || status.as_u16() == 429 {
                    err
                } else {
                    err.context(FinalFetchError)
                });
            }
            let by = crate::fleet::route::came_by(&resp);
            while let Some(chunk) = resp.chunk().await.inspect_err(|e| by.told(e))? {
                if sink.written() + chunk.len() as u64 > size {
                    return Err(anyhow!("the server sent more than the file's size")
                        .context(FinalFetchError));
                }
                sink.write(&chunk)?;
                progress(sink.written(), size);
            }
            Ok(())
        }
        .await;
        if sink.written() > from {
            retry.ok();
        }
        match got {
            Ok(()) => {}
            Err(e) if e.downcast_ref::<FinalFetchError>().is_some() => return Err(e),
            Err(e) => retry.failed("fetching the upload", e).await?,
        }
    }
    Ok(())
}

/// `path`'s size and SHA-256 (lowercase hex).
fn size_and_hash(path: &Path) -> Result<(u64, String)> {
    let f = std::fs::File::open(path).context("opening the pack")?;
    read_and_hash(f)
}

/// The size and SHA-256 (lowercase hex) of what `f` reads from where it is to its end.
fn read_and_hash(mut f: impl Read) -> Result<(u64, String)> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf).context("reading the file")?;
        if n == 0 {
            break;
        }
        size += n as u64;
        h.update(&buf[..n]);
    }
    Ok((size, hex::encode(h.finalize())))
}

/// `call` until it works, or `retry` gives up.
async fn with_tries<T, F, Fut>(retry: &mut Retry, what: &str, mut call: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    loop {
        match call().await {
            Ok(v) => {
                retry.ok();
                return Ok(v);
            }
            Err(e) => retry.failed(what, e).await?,
        }
    }
}

async fn json<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> Result<T> {
    Ok(serde_json::from_slice(&resp.bytes().await?)?)
}

/// Upload the pack at `path` for move `move_id`: [`upload_file`] through
/// `POST /fleet/v1/moves/{id}/pack` and its `.../pack/{upload_id}/finish`.
pub async fn upload_pack(
    link: &Link,
    move_id: &str,
    path: &Path,
    progress: Progress<'_>,
) -> Result<PackRef> {
    let file = std::fs::File::open(path).context("opening the pack")?;
    let start = format!("/fleet/v1/moves/{move_id}/pack");
    let finish = |id: &str| format!("/fleet/v1/moves/{move_id}/pack/{id}/finish");
    upload_file(
        link,
        &start,
        finish,
        "pack.tar.zst",
        "application/zstd",
        file,
        progress,
    )
    .await
}

/// Upload the open `file` (all of it, read through this handle only) as `name`: start it with
/// `POST start_path`, send the chunks the server lacks (trying again until nothing worked for
/// [`GIVE_UP`]), check with the upload's status that it has them all (sending again any
/// missing), then have the server check it whole with `POST finish_path(upload_id)`. `progress`
/// hears of each chunk sent.
pub async fn upload_file(
    link: &Link,
    start_path: &str,
    finish_path: impl Fn(&str) -> String,
    name: &str,
    mime: &str,
    file: std::fs::File,
    progress: Progress<'_>,
) -> Result<PackRef> {
    let mut retry = Retry::new();
    let file = Arc::new(file);
    let f = file.clone();
    let (size, sha256) = tokio::task::spawn_blocking(move || {
        let want = f.metadata().context("reading the file")?.len();
        let (size, sha256) = read_and_hash(std::io::BufReader::new(&*f))?;
        if size != want {
            bail!("the file changed while it was read");
        }
        Ok((size, sha256))
    })
    .await??;
    let req = UploadRequest {
        name: name.to_owned(),
        size,
        sha256: sha256.clone(),
        mime: mime.to_owned(),
    };
    let st: UploadStatus = with_tries(&mut retry, "starting the upload", || async {
        json(
            link.send(reqwest::Method::POST, start_path, Some(&req), CALL_TIMEOUT)
                .await?,
        )
        .await
    })
    .await?;
    let id = st.upload_id.clone();
    if !super::record::valid_id(&id) {
        bail!("the server named an odd upload id");
    }
    let chunk = if st.chunk_size == 0 {
        UPLOAD_CHUNK_BYTES
    } else {
        st.chunk_size
    };
    let chunks = st.chunks;
    let mut have: BTreeSet<u32> = st.received.iter().copied().collect();
    let status_path = format!("/fleet/v1/uploads/{id}");
    let mut rounds = 0;
    loop {
        let missing: Vec<u32> = (0..chunks).filter(|i| !have.contains(i)).collect();
        for i in missing {
            let (f, at) = (file.clone(), u64::from(i) * chunk);
            let len = chunk.min(size - at.min(size));
            let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                let mut buf = vec![0u8; usize::try_from(len)?];
                f.read_exact_at(&mut buf, at).context("reading the file")?;
                Ok(buf)
            })
            .await??;
            let put = format!("/fleet/v1/uploads/{id}/chunks/{i}");
            with_tries(&mut retry, "sending a chunk of the upload", || {
                let body = bytes.clone();
                let put = put.as_str();
                async move {
                    let resp = link
                        .request(reqwest::Method::PUT, put)
                        .timeout(CALL_TIMEOUT)
                        .header("content-type", "application/octet-stream")
                        .body(body)
                        .send()
                        .await?;
                    if !resp.status().is_success() {
                        let message = format!("the server answered {}", resp.status());
                        return Err(crate::fleet::retry::Refused::of(&resp, message).into());
                    }
                    Ok(())
                }
            })
            .await?;
            have.insert(i);
            let done = (have.len() as u64 * chunk).min(size);
            progress(done, size);
        }
        let st: UploadStatus = with_tries(&mut retry, "reading the upload's status", || async {
            json(
                link.send(
                    reqwest::Method::GET,
                    &status_path,
                    None::<&()>,
                    CALL_TIMEOUT,
                )
                .await?,
            )
            .await
        })
        .await?;
        have = st.received.iter().copied().collect();
        if (0..chunks).all(|i| have.contains(&i)) {
            break;
        }
        rounds += 1;
        if rounds >= ROUNDS {
            bail!("the server kept missing chunks of the upload");
        }
    }
    let finish = finish_path(&id);
    let st: UploadStatus = with_tries(&mut retry, "finishing the upload", || async {
        json(
            link.send(reqwest::Method::POST, &finish, None::<&()>, CALL_TIMEOUT)
                .await?,
        )
        .await
    })
    .await?;
    if st.state != UploadState::Complete {
        bail!(
            "the server did not take the upload whole{}",
            st.error.map(|e| format!(": {e}")).unwrap_or_default()
        );
    }
    Ok(PackRef {
        upload_id: id,
        size,
        sha256,
    })
}

/// A file being downloaded: `<to>.part`, kept between tries (and agent restarts).
struct PartFile {
    file: std::fs::File,
    written: u64,
}

impl Sink for PartFile {
    fn written(&self) -> u64 {
        self.written
    }
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.file
            .write_all(bytes)
            .context("writing the downloaded pack")?;
        self.written += bytes.len() as u64;
        Ok(())
    }
}

/// Download `pack` to `to` (0600), from where an earlier download stopped, and check its
/// SHA-256 before it is put in place. `progress` hears of each piece.
pub async fn download_pack(
    link: &Link,
    pack: &PackRef,
    to: &Path,
    progress: Progress<'_>,
) -> Result<()> {
    if !super::record::valid_id(&pack.upload_id) {
        bail!("not an upload id");
    }
    let part = to.with_extension("part");
    let p = part.clone();
    let size = pack.size;
    let mut sink = tokio::task::spawn_blocking(move || -> Result<PartFile> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&p)
            .context("creating the download")?;
        let mut written = file.metadata()?.len();
        if written > size {
            file.set_len(0)?;
            written = 0;
        }
        Ok(PartFile { file, written })
    })
    .await??;
    fetch_content(link, &pack.upload_id, pack.size, &mut sink, progress).await?;
    drop(sink);
    let (p, to_owned, want) = (part.clone(), to.to_path_buf(), pack.sha256.clone());
    tokio::task::spawn_blocking(move || -> Result<()> {
        let (got_size, got) = size_and_hash(&p)?;
        if got_size != size || !got.eq_ignore_ascii_case(&want) {
            let _ = std::fs::remove_file(&p);
            bail!("the downloaded pack is not the one uploaded (its checksum differs)");
        }
        std::fs::rename(&p, &to_owned).context("putting the pack in place")
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_reads_well() {
        assert_eq!(percent(74 << 20, 200 << 20), "37% (74/200 MiB)");
        assert_eq!(percent(0, 200 << 20), "0% (0/200 MiB)");
        assert_eq!(percent(3 << 19, 3 << 20), "50% (1.5/3.0 MiB)");
        assert_eq!(percent(5, 0), "100% (0.0/0.0 MiB)");
    }

    #[test]
    fn only_lasting_answers_end_the_tries() {
        let refused = |code: u16| {
            anyhow::Error::from(crate::fleet::retry::Refused {
                status: reqwest::StatusCode::from_u16(code).unwrap(),
                retry_after: None,
                message: String::new(),
                code: None,
            })
        };
        assert!(final_error(&refused(409)));
        assert!(final_error(&refused(404)));
        assert!(!final_error(&refused(429)));
        assert!(!final_error(&refused(408)));
        assert!(!final_error(&refused(502)));
        assert!(!final_error(&anyhow!("connection reset")));
        assert!(final_error(&anyhow!("x").context(FinalFetchError)));
    }
}
