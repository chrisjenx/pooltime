//! Moving a pack through the server: the source uploads it in resumable chunks
//! ([`upload_pack`]), the target downloads it, picking up after a cut connection with a range
//! ([`download_pack`], sharing [`fetch_content`] with the uploads views send to sessions).

use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};

use super::Link;
use crate::fleet::proto::{PackRef, UploadRequest, UploadState, UploadStatus, UPLOAD_CHUNK_BYTES};

/// How many times a request that made no progress is tried before giving up.
pub(crate) const TRIES: u32 = 5;
/// One download request's limit; a cut one picks up where it was (a proxy may cut much sooner).
const FETCH_TIMEOUT: Duration = Duration::from_secs(600);
/// One chunk's or call's limit.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// The pause before the n-th try again.
const PAUSE: Duration = if cfg!(test) {
    Duration::from_millis(10)
} else {
    Duration::from_millis(500)
};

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
/// after a cut connection, up to [`TRIES`] times in a row without progress.
pub(crate) async fn fetch_content(
    link: &Link,
    upload_id: &str,
    size: u64,
    sink: &mut dyn Sink,
) -> Result<()> {
    let path = format!("/fleet/v1/uploads/{upload_id}/content");
    let mut failures = 0;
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
            while let Some(chunk) = resp.chunk().await? {
                if sink.written() + chunk.len() as u64 > size {
                    return Err(anyhow!("the server sent more than the file's size")
                        .context(FinalFetchError));
                }
                sink.write(&chunk)?;
            }
            Ok(())
        }
        .await;
        match got {
            Ok(()) => {}
            Err(e) if e.downcast_ref::<FinalFetchError>().is_some() => return Err(e),
            Err(e) => {
                failures = if sink.written() > from {
                    1
                } else {
                    failures + 1
                };
                if failures >= TRIES {
                    return Err(e.context("fetching the upload kept failing"));
                }
                tracing::debug!(
                    "upload fetch cut at {} bytes ({e:#}); picking up",
                    sink.written()
                );
                tokio::time::sleep(PAUSE * failures).await;
            }
        }
    }
    Ok(())
}

/// `path`'s size and SHA-256 (lowercase hex).
fn size_and_hash(path: &Path) -> Result<(u64, String)> {
    let mut f = std::fs::File::open(path).context("opening the pack")?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf).context("reading the pack")?;
        if n == 0 {
            break;
        }
        size += n as u64;
        h.update(&buf[..n]);
    }
    Ok((size, hex::encode(h.finalize())))
}

/// `call` until it works, up to [`TRIES`] times.
async fn with_tries<T, F, Fut>(what: &str, mut call: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let mut n = 0;
    loop {
        n += 1;
        match call().await {
            Ok(v) => return Ok(v),
            Err(e) if n >= TRIES => return Err(e.context(format!("{what} kept failing"))),
            Err(e) => {
                tracing::debug!("{what} failed ({e:#}); trying again");
                tokio::time::sleep(PAUSE * n).await;
            }
        }
    }
}

async fn json<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> Result<T> {
    Ok(serde_json::from_slice(&resp.bytes().await?)?)
}

/// Upload the pack at `path` for move `move_id`: start it (`POST /fleet/v1/moves/{id}/pack`),
/// send the chunks the server lacks (each tried up to [`TRIES`] times), check with the upload's
/// status that it has them all (sending again any missing), then have the server check it whole.
pub async fn upload_pack(link: &Link, move_id: &str, path: &Path) -> Result<PackRef> {
    let p = path.to_path_buf();
    let (size, sha256) = tokio::task::spawn_blocking(move || size_and_hash(&p)).await??;
    let req = UploadRequest {
        name: "pack.tar.zst".into(),
        size,
        sha256: sha256.clone(),
        mime: "application/zstd".into(),
    };
    let start = format!("/fleet/v1/moves/{move_id}/pack");
    let st: UploadStatus = with_tries("starting the pack's upload", || async {
        json(
            link.send(reqwest::Method::POST, &start, Some(&req), CALL_TIMEOUT)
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
            let (p, at) = (path.to_path_buf(), u64::from(i) * chunk);
            let len = chunk.min(size - at.min(size));
            let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                let mut f = std::fs::File::open(&p).context("opening the pack")?;
                f.seek(SeekFrom::Start(at))?;
                let mut buf = vec![0u8; usize::try_from(len)?];
                f.read_exact(&mut buf).context("reading the pack")?;
                Ok(buf)
            })
            .await??;
            let put = format!("/fleet/v1/uploads/{id}/chunks/{i}");
            with_tries("sending a chunk of the pack", || {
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
                        bail!("the server answered {}", resp.status());
                    }
                    Ok(())
                }
            })
            .await?;
            have.insert(i);
        }
        let st: UploadStatus = with_tries("reading the pack upload's status", || async {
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
        if rounds >= TRIES {
            bail!("the server kept missing chunks of the pack");
        }
    }
    let finish = format!("/fleet/v1/moves/{move_id}/pack/{id}/finish");
    let st: UploadStatus = with_tries("finishing the pack's upload", || async {
        json(
            link.send(reqwest::Method::POST, &finish, None::<&()>, CALL_TIMEOUT)
                .await?,
        )
        .await
    })
    .await?;
    if st.state != UploadState::Complete {
        bail!(
            "the server did not take the pack whole{}",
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
/// SHA-256 before it is put in place.
pub async fn download_pack(link: &Link, pack: &PackRef, to: &Path) -> Result<()> {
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
    fetch_content(link, &pack.upload_id, pack.size, &mut sink).await?;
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
