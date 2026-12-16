//! A view's connection to the fleet server: `view.toml`, requests, and the live event stream.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::fleet::join::redeem;
use crate::fleet::proto::{CommandResult, PastedImage, Snapshot, PROTOCOL_VERSION, VERSION_HEADER};
use crate::fleet::tls;
use crate::fsutil::atomic_write;
use crate::sse::SseParser;

const CERT_FILE: &str = "view-server.pem";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(70);
const BACKOFF_MAX: Duration = Duration::from_secs(15);
/// Tries of a change that is safe to send twice, when the server (its proxy) rate limits it.
const RATE_LIMIT_TRIES: u32 = 3;
/// The wait before trying again when a 429 names none, and the longest wait taken.
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(1);
const RATE_LIMIT_WAIT_MAX: Duration = Duration::from_secs(10);

/// Whether a command may be sent again: changes that end the same however often they arrive.
/// A reply or a new session must never go twice.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Again {
    Safe,
    Never,
}

/// Make `call` until it is not rate limited (429), up to [`RATE_LIMIT_TRIES`] times when `again`
/// allows, waiting the server's `Retry-After` (else [`RATE_LIMIT_WAIT`]) between tries.
async fn retry_rate_limited<T, F, Fut>(again: Again, mut call: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
{
    let mut tries = 1;
    loop {
        let e = match call().await {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        match crate::fleet::retry::rate_limited(&e) {
            Some(asked) if again == Again::Safe && tries < RATE_LIMIT_TRIES => {
                tries += 1;
                let wait = asked.unwrap_or(RATE_LIMIT_WAIT).min(RATE_LIMIT_WAIT_MAX);
                tokio::time::sleep(wait).await;
            }
            _ => return Err(e),
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewConfig {
    pub server: String,
    /// A credential: never logged (see `Debug`).
    pub token: String,
    pub name: String,
    /// Pinned server certificate (read only under pinned trust).
    pub cert: PathBuf,
    /// How the server is trusted: absent (pinned to `cert`) unless the join code said `system`.
    #[serde(default, skip_serializing_if = "tls::Trust::is_pinned")]
    pub trust: tls::Trust,
}

impl std::fmt::Debug for ViewConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewConfig")
            .field("server", &self.server)
            .field("token", &"<redacted>")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl ViewConfig {
    pub fn path(fleet_dir: &Path) -> PathBuf {
        fleet_dir.join("view.toml")
    }

    pub fn load(fleet_dir: &Path) -> anyhow::Result<ViewConfig> {
        let path = Self::path(fleet_dir);
        let text = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "read {} (run `pooltime view join CODE` first)",
                path.display()
            )
        })?;
        toml::from_str(&text).with_context(|| format!("parse {}", path.display()))
    }

    fn save(&self, fleet_dir: &Path) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self).context("serialize view.toml")?;
        atomic_write(&Self::path(fleet_dir), text.as_bytes(), 0o600).context("write view.toml")
    }
}

/// Redeem a view or admin join code and store the result as `view.toml`.
pub async fn join(fleet_dir: &Path, code: &str) -> anyhow::Result<ViewConfig> {
    let joined = redeem(code).await?;
    if joined.role != "view" && joined.role != "admin" {
        bail!(
            "this join code is for a {}, not a view (create one with `pooltime server add-view`)",
            joined.role
        );
    }
    tls::create_private_dir(fleet_dir)?;
    let cert = fleet_dir.join(CERT_FILE);
    crate::fleet::agent::save_cert(&cert, joined.pem.as_deref())?;
    let cfg = ViewConfig {
        server: joined.server,
        token: joined.token,
        name: joined.name,
        cert,
        trust: joined.trust,
    };
    cfg.save(fleet_dir)?;
    Ok(cfg)
}

#[derive(Deserialize)]
struct Outcome {
    machine: String,
    result: CommandResult,
}

/// A new session to start ([`Client::dispatch`]).
pub struct NewSession<'a> {
    pub repo: &'a str,
    pub subdir: Option<&'a str>,
    pub name: &'a str,
    pub prompt: &'a str,
    /// A machine to start it on; else the server places it.
    pub machine: Option<&'a str>,
    pub attach: bool,
    pub images: &'a [PastedImage],
    /// The caller's id for this start, which the new session's row carries back.
    pub client_ref: Option<&'a str>,
}

/// What `GET /fleet/v1/push` tells a view (the parts a client uses).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct PushConfig {
    pub enabled: bool,
    pub events: Vec<String>,
    /// Devices this view registered.
    pub registered: usize,
    /// Devices every view registered together.
    pub devices: usize,
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    server: String,
    token: String,
}

impl Client {
    pub fn new(cfg: &ViewConfig) -> anyhow::Result<Client> {
        Ok(Client {
            http: tls::client_for(cfg.trust, &cfg.cert)?,
            server: cfg.server.trim_end_matches('/').to_owned(),
            token: cfg.token.clone(),
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}/fleet/v1{path}", self.server))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&self.token)
    }

    async fn check(resp: reqwest::Response) -> anyhow::Result<reqwest::Response> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        // A proxy in front of the server rate limits; the machine never saw the request.
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let busy = crate::fleet::retry::BUSY.to_owned();
            return Err(crate::fleet::retry::Refused::of(&resp, busy).into());
        }
        let mut refused = crate::fleet::retry::Refused::of(&resp, String::new());
        refused.message = resp
            .bytes()
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| status.to_string());
        Err(refused.into())
    }

    async fn decode<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> anyhow::Result<T> {
        let bytes = Self::check(resp).await?.bytes().await?;
        serde_json::from_slice(&bytes).context("decode the server's answer")
    }

    pub async fn snapshot(&self) -> anyhow::Result<Snapshot> {
        let resp = self
            .request(reqwest::Method::GET, "/sessions")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    /// `GET /push`: whether the server pushes, what, and to how many devices. A server older
    /// than the `devices` count answers 0 devices.
    pub async fn push_config(&self) -> anyhow::Result<PushConfig> {
        let resp = self
            .request(reqwest::Method::GET, "/push")
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .context("reach the fleet server")?;
        Self::decode(resp).await
    }

    async fn command(
        &self,
        path: &str,
        body: Option<Value>,
        again: Again,
    ) -> anyhow::Result<Outcome> {
        let body = body.map(|b| serde_json::to_vec(&b)).transpose()?;
        retry_rate_limited(again, || async {
            let mut req = self
                .request(reqwest::Method::POST, path)
                .timeout(COMMAND_TIMEOUT);
            if let Some(b) = &body {
                req = req
                    .header("content-type", "application/json")
                    .body(b.clone());
            }
            let resp = req.send().await.context("reach the fleet server")?;
            Self::decode(resp).await
        })
        .await
    }

    /// The file at `path` on `machine` (only what its agent shares: repos and temp folders).
    pub async fn file(&self, machine: &str, path: &str) -> anyhow::Result<bytes::Bytes> {
        let path = format!(
            "/files/{}?path={}",
            crate::cli::client::seg(machine),
            crate::cli::client::seg(path)
        );
        retry_rate_limited(Again::Safe, || async {
            let resp = self
                .request(reqwest::Method::GET, &path)
                .timeout(COMMAND_TIMEOUT)
                .send()
                .await
                .context("reach the fleet server")?;
            Ok(Self::check(resp).await?.bytes().await?)
        })
        .await
    }

    /// Start a session; returns the machine it was placed on and the agent's answer.
    pub async fn dispatch(&self, new: &NewSession<'_>) -> anyhow::Result<(String, CommandResult)> {
        self.dispatch_with_model(new, None).await
    }

    /// [`Self::dispatch`] on a given model (`claude --bg --model`; only agents listing the `model` capability take it).
    pub async fn dispatch_with_model(
        &self,
        new: &NewSession<'_>,
        model: Option<&str>,
    ) -> anyhow::Result<(String, CommandResult)> {
        let mut body = json!({
            "repo": new.repo, "subdir": new.subdir, "name": new.name, "prompt": new.prompt,
            "machine": new.machine, "attach": new.attach, "images": new.images
        });
        if let Some(m) = model {
            body["model"] = json!(m);
        }
        if let Some(r) = new.client_ref {
            body["client_ref"] = json!(r);
        }
        let o = self.command("/dispatch", Some(body), Again::Never).await?;
        Ok((o.machine, o.result))
    }

    /// A session's open question, latest text and recent tool calls, read on its machine.
    pub async fn peek(
        &self,
        session_id: &str,
        tools: Option<u32>,
    ) -> anyhow::Result<(String, pooltime_plugin::Peek)> {
        let o = self
            .command(
                &format!("/sessions/{}/peek", crate::cli::client::seg(session_id)),
                Some(json!({ "tools": tools })),
                Again::Safe,
            )
            .await?;
        if !o.result.ok {
            bail!(o.result.error.unwrap_or_else(|| "peek failed".into()));
        }
        let mut peek = o.result.peek.unwrap_or_default();
        peek.machine = o.machine.clone();
        Ok((o.machine, peek))
    }

    /// Files in a session's folder whose path contains `query`, relative to that folder (for
    /// `@` mentions in a reply). Only machines with the `list_files` capability answer.
    pub async fn files(&self, session_id: &str, query: &str) -> anyhow::Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Files {
            #[serde(default)]
            files: Vec<String>,
        }
        let resp = self
            .request(
                reqwest::Method::GET,
                &format!(
                    "/sessions/{}/files?q={}",
                    crate::cli::client::seg(session_id),
                    crate::cli::client::seg(query)
                ),
            )
            .timeout(COMMAND_TIMEOUT)
            .send()
            .await
            .context("reach the fleet server")?;
        Ok(Self::decode::<Files>(resp).await?.files)
    }

    /// `action` is `stop` or `remove`.
    pub async fn session_action(
        &self,
        session_id: &str,
        action: &str,
    ) -> anyhow::Result<(String, CommandResult)> {
        let o = self
            .command(
                &format!("/sessions/{session_id}/{action}"),
                None,
                Again::Never,
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Pin or unpin a session on the machine that holds it.
    pub async fn pin(
        &self,
        session_id: &str,
        pinned: bool,
    ) -> anyhow::Result<(String, CommandResult)> {
        let o = self
            .command(
                &format!("/sessions/{session_id}/pin"),
                Some(json!({ "pinned": pinned })),
                Again::Safe,
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Rename a session on the machine that holds it.
    pub async fn rename(
        &self,
        session_id: &str,
        name: &str,
    ) -> anyhow::Result<(String, CommandResult)> {
        if name.trim().is_empty() {
            bail!("a session name cannot be empty");
        }
        let o = self
            .command(
                &format!("/sessions/{session_id}/rename"),
                Some(json!({ "name": name })),
                Again::Safe,
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Move a pinned session to position `to` of its machine's pin list.
    pub async fn move_pin(
        &self,
        session_id: &str,
        to: u32,
    ) -> anyhow::Result<(String, CommandResult)> {
        let o = self
            .command(
                &format!("/sessions/{session_id}/pin_order"),
                Some(json!({ "to": to })),
                Again::Safe,
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Set a session's sort stamp (Claude Code's `stateOrder`; highest lists first).
    pub async fn set_order(
        &self,
        session_id: &str,
        order: u64,
    ) -> anyhow::Result<(String, CommandResult)> {
        let o = self
            .command(
                &format!("/sessions/{session_id}/order"),
                Some(json!({ "order": order })),
                Again::Safe,
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Send `text` to a session as the user's next message.
    pub async fn reply(
        &self,
        session_id: &str,
        text: &str,
        images: &[PastedImage],
    ) -> anyhow::Result<(String, CommandResult)> {
        if text.trim().is_empty() {
            bail!("a reply cannot be empty");
        }
        let o = self
            .command(
                &format!("/sessions/{session_id}/reply"),
                Some(json!({ "text": text, "images": images })),
                Again::Never,
            )
            .await?;
        Ok((o.machine, o.result))
    }

    /// Follow `/events` forever, calling `on_event(Some(snapshot))` for each snapshot and
    /// `on_event(None)` whenever the stream is down; reconnects with backoff.
    pub async fn follow(&self, mut on_event: impl FnMut(Option<Snapshot>)) {
        let mut wait = Duration::from_secs(1);
        loop {
            let _ = self.follow_once(&mut on_event, &mut wait).await;
            on_event(None);
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(BACKOFF_MAX);
        }
    }

    async fn follow_once(
        &self,
        on_event: &mut impl FnMut(Option<Snapshot>),
        wait: &mut Duration,
    ) -> anyhow::Result<()> {
        let resp = self.request(reqwest::Method::GET, "/events").send().await?;
        let mut stream = Self::check(resp).await?.bytes_stream();
        let mut parser = SseParser::new(crate::sse::DEFAULT_MAX_LINE);
        while let Some(chunk) = stream.next().await {
            for ev in parser.push(&chunk?)? {
                if ev.event.as_deref() == Some("snapshot") {
                    if let Ok(snap) = serde_json::from_str(&ev.data) {
                        *wait = Duration::from_secs(1);
                        on_event(Some(snap));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A fleet server on loopback that rate limits the first `busy` requests (saying
    /// `Retry-After: 0`), then answers each command as done on `m`. Returns the client and the
    /// count of requests.
    async fn server(busy: usize) -> (Client, Arc<AtomicUsize>) {
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        let seen = Arc::new(AtomicUsize::new(0));
        let n = seen.clone();
        let app = axum::Router::new().fallback(move || {
            let n = n.clone();
            async move {
                if n.fetch_add(1, Ordering::SeqCst) < busy {
                    (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0")], "").into_response()
                } else {
                    axum::Json(json!({"machine": "m", "result": {"ok": true}})).into_response()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client = Client {
            http: reqwest::Client::new(),
            server: format!("http://127.0.0.1:{port}"),
            token: "t".into(),
        };
        (client, seen)
    }

    #[tokio::test]
    async fn a_rate_limited_order_change_is_sent_again() {
        let (c, seen) = server(2).await;
        let (m, r) = c.set_order("s1", 7).await.unwrap();
        assert!(r.ok);
        assert_eq!(m, "m");
        assert_eq!(seen.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_change_still_rate_limited_after_three_tries_says_the_server_is_busy() {
        let (c, seen) = server(usize::MAX).await;
        let e = c.move_pin("s1", 1).await.unwrap_err();
        assert_eq!(seen.load(Ordering::SeqCst), RATE_LIMIT_TRIES as usize);
        assert_eq!(format!("{e:#}"), crate::fleet::retry::BUSY);
    }

    #[tokio::test]
    async fn a_rate_limited_reply_is_never_sent_twice() {
        let (c, seen) = server(1).await;
        let e = c.reply("s1", "hello", &[]).await.unwrap_err();
        assert_eq!(seen.load(Ordering::SeqCst), 1);
        assert!(format!("{e:#}").contains("rate limited"), "{e:#}");
        assert!(!format!("{e:#}").contains("respond"), "{e:#}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_429_without_retry_after_waits_a_second() {
        let start = tokio::time::Instant::now();
        let tries = std::sync::Mutex::new(Vec::new());
        let r: anyhow::Result<()> = retry_rate_limited(Again::Safe, || {
            tries.lock().unwrap().push(start.elapsed());
            async { Err(crate::fleet::retry::refusal(429, None)) }
        })
        .await;
        assert!(r.is_err());
        let secs = |s| Duration::from_secs(s);
        assert_eq!(*tries.lock().unwrap(), [secs(0), secs(1), secs(2)]);
        // Other refusals are final at once.
        tries.lock().unwrap().clear();
        let _ = retry_rate_limited(Again::Safe, || {
            tries.lock().unwrap().push(start.elapsed());
            async { Err::<(), _>(crate::fleet::retry::refusal(504, None)) }
        })
        .await;
        assert_eq!(tries.lock().unwrap().len(), 1);
    }
}
