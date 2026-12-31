//! The asking side of `pooltime ssh`: which token to use, the grant, and the websocket that
//! carries the SSH bytes (OpenSSH's `ProxyCommand` runs `pooltime ssh --proxy <machine>`).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::fleet::agent::config::AgentConfig;
use crate::fleet::proto::{SshHosts, SshRequest, TunnelGrant, PROTOCOL_VERSION, VERSION_HEADER};
use crate::fleet::route::Http;
use crate::fleet::tls::Trust;
use crate::fleet::tunnel::client::{Dialer, Ws};
use crate::fleet::view::client::ViewConfig;

/// Bytes read from the local side per frame.
const CHUNK: usize = 32 << 10;
/// The server pings every 20 s; silence for this long means it is gone.
pub const SERVER_SILENT: Duration = Duration::from_secs(60);

/// Who this machine is to the fleet server, for `pooltime ssh`.
#[derive(Clone)]
pub struct Creds {
    pub server: String,
    /// A credential: never logged (see `Debug`).
    pub token: String,
    pub trust: Trust,
    pub cert: std::path::PathBuf,
    /// This machine's fleet name, when the token is its agent's.
    pub machine: Option<String>,
}

impl std::fmt::Debug for Creds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Creds")
            .field("server", &self.server)
            .field("token", &"<redacted>")
            .field("machine", &self.machine)
            .finish_non_exhaustive()
    }
}

impl Creds {
    /// The agent's token when this machine runs an agent (`agent.toml`), else the view's
    /// (`view.toml`, which the server accepts only when it is the admin's).
    pub fn load(fleet_dir: &Path) -> anyhow::Result<Creds> {
        if AgentConfig::path(fleet_dir).exists() {
            let a = AgentConfig::load(fleet_dir)?;
            return Ok(Creds {
                server: a.server,
                token: a.token,
                trust: a.trust,
                cert: a.cert,
                machine: Some(a.machine),
            });
        }
        if ViewConfig::path(fleet_dir).exists() {
            let v = ViewConfig::load(fleet_dir)?;
            return Ok(Creds {
                server: v.server,
                token: v.token,
                trust: v.trust,
                cert: v.cert,
                machine: None,
            });
        }
        bail!(
            "this machine is not in a fleet: join it as a machine (pooltime agent join CODE) or \
             as the admin's view (pooltime view join CODE) first"
        )
    }

    fn http(&self) -> anyhow::Result<Http> {
        Http::new(&self.server, self.trust, &self.cert, &self.token, |b| b)
    }

    fn url(&self, path: &str) -> String {
        format!("{}/fleet/v1{path}", self.server.trim_end_matches('/'))
    }

    /// The server's error message for a refused call, else its status.
    async fn refused(resp: reqwest::Response) -> anyhow::Error {
        let status = resp.status();
        let msg = resp
            .bytes()
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| status.to_string());
        anyhow::anyhow!("{msg}")
    }

    /// `GET /fleet/v1/ssh/hosts`: the machines a shell can be opened on, with their host keys.
    pub async fn hosts(&self) -> anyhow::Result<SshHosts> {
        let resp = self
            .http()?
            .get(self.url("/ssh/hosts"))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("reach the fleet server")?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            bail!("the fleet server is too old for pooltime ssh: update it (pooltime server self-update)");
        }
        if !resp.status().is_success() {
            return Err(Self::refused(resp).await);
        }
        decode(resp).await
    }

    /// Ask for a connection to `machine` and connect the asking half.
    pub async fn connect(&self, machine: &str) -> anyhow::Result<Ws> {
        let resp = self
            .http()?
            .post(self.url("/ssh"))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&SshRequest {
                machine: machine.to_owned(),
            })?)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("reach the fleet server")?;
        if !resp.status().is_success() {
            return Err(Self::refused(resp).await);
        }
        let grant: TunnelGrant = decode(resp).await?;
        Dialer::new(&self.server, self.trust, &self.cert, &self.token)?
            .dial(&format!("/fleet/v1/ssh/{}/client", grant.id))
            .await
    }
}

/// A JSON answer's body.
async fn decode<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> anyhow::Result<T> {
    let body = resp.bytes().await.context("read the server's answer")?;
    serde_json::from_slice(&body).context("decode the server's answer")
}

/// Bytes moved by [`pipe_ws`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PipeStats {
    /// From the local side to the websocket.
    pub up: u64,
    pub down: u64,
    /// The websocket closed with this reason (the server's or the machine's refusal).
    pub reason: Option<String>,
}

/// Bytes from the websocket that may wait for the local side on the asking machine, where it
/// is OpenSSH: it reads all the time (its windows open as it consumes), so a frame or two will do.
pub const PROXY_QUEUE: usize = 2 * crate::fleet::tunnel::client::FRAME_LIMIT;
/// How long what is queued still goes to the local side once the websocket has closed.
const DOWN_DRAIN: Duration = Duration::from_secs(5);

/// Pipe `local` and `ws` both ways until either ends: the local side's EOF sends a close; a
/// close frame or the websocket going silent for `silent` shuts the local side down. Writes
/// to the websocket are awaited (a slow server slows the local side); what comes from it waits
/// in a queue of at most `queue_bytes` bytes for a slow local side, so memory stays bounded. The
/// websocket is read while the queue has room: a close is seen as long as the other side never
/// has more than `queue_bytes` bytes in flight.
pub async fn pipe_ws<T, S>(
    local: T,
    ws: WebSocketStream<S>,
    silent: Duration,
    queue_bytes: usize,
) -> PipeStats
where
    T: AsyncRead + AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut rx, mut tx) = tokio::io::split(local);
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (n_up, n_down) = (AtomicU64::new(0), AtomicU64::new(0));
    let up = async {
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = match rx.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if ws_tx
                .send(Message::Binary(Bytes::copy_from_slice(&buf[..n])))
                .await
                .is_err()
            {
                return None;
            }
            n_up.fetch_add(n as u64, Ordering::Relaxed);
        }
        let _ = ws_tx.send(Message::Close(None)).await;
        let _ = ws_tx.close().await;
        // Keep reading what is still on its way down until the other side closes.
        std::future::pending::<Option<String>>().await
    };
    let down = async {
        let budget = Arc::new(Semaphore::new(queue_bytes));
        let (queue, mut queued) =
            tokio::sync::mpsc::unbounded_channel::<(Bytes, OwnedSemaphorePermit)>();
        let reader = async move {
            let mut reason = None;
            while let Ok(Some(Ok(msg))) = tokio::time::timeout(silent, ws_rx.next()).await {
                let data = match msg {
                    Message::Binary(b) => b,
                    Message::Text(t) => Bytes::copy_from_slice(t.as_bytes()),
                    Message::Close(frame) => {
                        reason = frame
                            .map(|f| f.reason.as_str().to_owned())
                            .filter(|r| !r.is_empty());
                        break;
                    }
                    _ => continue,
                };
                let n = data.len().clamp(1, queue_bytes) as u32;
                let Ok(permit) = budget.clone().acquire_many_owned(n).await else {
                    break;
                };
                if queue.send((data, permit)).is_err() {
                    break;
                }
            }
            reason
        };
        let reason = {
            let writer = async {
                while let Some((data, _permit)) = queued.recv().await {
                    if tx.write_all(&data).await.is_err() || tx.flush().await.is_err() {
                        return;
                    }
                    n_down.fetch_add(data.len() as u64, Ordering::Relaxed);
                }
            };
            tokio::pin!(writer);
            tokio::select! {
                reason = reader => {
                    // The websocket ended: what is queued still goes out, for a little while.
                    let _ = tokio::time::timeout(DOWN_DRAIN, &mut writer).await;
                    reason
                }
                () = &mut writer => None,
            }
        };
        let _ = tx.shutdown().await;
        reason
    };
    let reason = tokio::select! {
        r = up => r,
        r = down => r,
    };
    PipeStats {
        up: n_up.into_inner(),
        down: n_down.into_inner(),
        reason,
    }
}

/// `pooltime ssh --proxy <machine>`: connect, then move bytes between stdin/stdout and the
/// connection until it ends. Nothing but the connection's bytes goes to stdout.
pub async fn proxy(creds: &Creds, machine: &str) -> anyhow::Result<()> {
    if creds.machine.as_deref() == Some(machine) {
        bail!("{machine} is this machine: no shell to itself through the fleet server");
    }
    let ws = creds.connect(machine).await?;
    let stdio = tokio::io::join(tokio::io::stdin(), tokio::io::stdout());
    let stats = pipe_ws(stdio, ws, SERVER_SILENT, PROXY_QUEUE).await;
    if stats.down == 0 {
        if let Some(r) = stats.reason {
            bail!("{r}");
        }
    }
    Ok(())
}
