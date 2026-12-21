//! The inference relay: Claude Code's requests to the fleet's pool, carried over the fleet
//! server's TLS instead of plain HTTP across the network.
//!
//! The agent listens on `127.0.0.1:<[inference] port>` (default [`DEFAULT_PORT`]). A request
//! there goes to `<server>/fleet/v1/inference/<path>` on the agent's pinned (or system-trust)
//! TLS connection, HTTP/2 when the server offers it, with the machine's fleet token; the key
//! Claude Code sent rides along in [`CLIENT_AUTH_HEADER`] and the server hands it back to the
//! pool, whose own key check accepts it as before (the journal names the machine the same way).
//! The relay itself checks no key: only the pool's check counts, so a request without the
//! machine's pool key is refused there exactly as before. It refuses a non-loopback `Host` (DNS
//! rebinding) and any `Origin` (a browser page).
//!
//! The request body is read whole first (the pool reads it whole anyway, and it lets a refused
//! connection, such as the pool restarting, be tried again for a while); the answer streams back
//! chunk by chunk. A caller that goes away drops the relayed request, which cancels it on the
//! server and the pool. The fleet server unreachable, or refusing the call, is a 502
//! `api_error`, which Claude Code retries (never 529: repeated overloaded answers make Claude
//! Code fall back to another model).
//!
//! [`Switch`] moves the profiles that use the fleet's pool (`env.ANTHROPIC_BASE_URL` is the
//! `gateway_url` the machine joined with) to the relay once the server says it relays
//! ([`crate::fleet::proto::ReportAnswer::inference_relay`]), and back when it doesn't (an older
//! server), when the relay can't listen, or when the agent service is removed.
//!
//! Nothing here logs a body, a key or a token.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue};
use axum::response::Response;
use axum::Router;
use futures_util::StreamExt;
use tokio::net::TcpListener;

use super::AgentConfig;
use crate::fleet::proto::{CLIENT_AUTH_HEADER, INFERENCE_PATH, PROTOCOL_VERSION, VERSION_HEADER};
use crate::fleet::tls;
use crate::providers::anthropic::anthropic_error;

/// The relay's default port on 127.0.0.1: not the pool's 3460 (a pool on the same machine keeps
/// it) nor the fleet server's 3470.
pub const DEFAULT_PORT: u16 = 3466;

/// The base URL profiles use for a relay on `port`.
pub fn relay_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// The largest request body relayed (the pool's own limit).
const BODY_LIMIT: usize = crate::server::router::BODY_LIMIT;
/// How long a connection to the server may take to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a request whose connection is refused is tried again (the server restarting with
/// its pool takes a second or two to listen again).
const RETRY_FOR: Duration = Duration::from_secs(15);
/// The pool's request id header: every answer of the pool carries it, none of the fleet
/// server's own refusals do.
const POOL_ANSWER_HEADER: &str = crate::server::inference::REQUEST_ID_HEADER;
/// Headers of one hop only, never relayed either way.
const HOP_BY_HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Binds the relay's listener: 127.0.0.1 only.
pub async fn bind(port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await
}

/// The relay: where it forwards and with what.
#[derive(Clone)]
pub struct Relay {
    http: reqwest::Client,
    /// `<server>/fleet/v1/inference`.
    base: String,
    token: String,
    retry_for: Duration,
    /// The server is failing now: logged once per failing stretch.
    failing: Arc<AtomicBool>,
}

/// The relay client's settings over the fleet client's TLS: no total timeout (a stream runs
/// as long as the answer does), a bounded connect, kept-alive pooled connections.
fn tuned(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    b.connect_timeout(CONNECT_TIMEOUT)
        .tcp_nodelay(true)
        .pool_idle_timeout(Duration::from_secs(90))
        .http2_keep_alive_interval(Duration::from_secs(20))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(true)
        .http2_adaptive_window(true)
}

impl Relay {
    /// A relay to `cfg`'s server, trusting it as the agent does.
    pub fn new(cfg: &AgentConfig) -> anyhow::Result<Relay> {
        use anyhow::Context;
        let http = tuned(tls::client_builder_for(cfg.trust, &cfg.cert)?)
            .build()
            .context("build the inference relay's client")?;
        Ok(Relay::with_client(http, &cfg.server, &cfg.token))
    }

    /// A relay with its own client (tests).
    pub fn with_client(http: reqwest::Client, server: &str, token: &str) -> Relay {
        Relay {
            http,
            base: format!("{}{INFERENCE_PATH}", server.trim_end_matches('/')),
            token: token.to_owned(),
            retry_for: RETRY_FOR,
            failing: Arc::default(),
        }
    }

    /// How long a refused connection is tried again (tests shorten it).
    pub fn retry_for(mut self, d: Duration) -> Relay {
        self.retry_for = d;
        self
    }

    pub fn router(self) -> Router {
        Router::new().fallback(handle).with_state(Arc::new(self))
    }

    /// Serve on `listener` until the task is dropped.
    pub async fn serve(self, listener: TcpListener) -> std::io::Result<()> {
        axum::serve(listener, self.router()).await
    }
}

/// An Anthropic-shaped error, as Claude Code expects from its base URL.
fn refuse(status: u16, kind: &str, message: &str) -> Response {
    anthropic_error(status, kind, &format!("pooltime relay: {message}"))
}

async fn handle(State(relay): State<Arc<Relay>>, req: Request) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .map(|h| h.to_str().unwrap_or("").to_owned())
        .or_else(|| req.uri().authority().map(|a| a.to_string()));
    if req.headers().contains_key(header::ORIGIN)
        || !host
            .as_deref()
            .is_some_and(crate::server::auth::loopback_host)
    {
        return refuse(
            403,
            "permission_error",
            "only Claude Code on this machine may use the relay (a loopback Host and no Origin)",
        );
    }
    let path = req.uri().path().to_owned();
    if !crate::fleet::server::routes::inference::relay_allowed(
        req.method(),
        path.trim_start_matches('/'),
    ) {
        return refuse(
            404,
            "not_found_error",
            &format!("unknown endpoint {} {path}", req.method()),
        );
    }
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let (parts, body) = req.into_parts();
    let body = match read_body(body, BODY_LIMIT).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let headers = outbound_headers(&parts.headers, &relay.token);
    let url = format!("{}{path}{query}", relay.base);
    let started = Instant::now();
    let mut wait = Duration::from_millis(200);
    let resp = loop {
        let sent = relay
            .http
            .request(parts.method.clone(), &url)
            .headers(headers.clone())
            .body(body.clone())
            .send()
            .await;
        match sent {
            Ok(r) => break r,
            // Nothing reached the server: safe to try again while it comes back.
            Err(e) if e.is_connect() && started.elapsed() + wait < relay.retry_for => {
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(2));
            }
            Err(e) => {
                let why = if e.is_connect() {
                    "could not connect"
                } else if e.is_timeout() {
                    "timed out"
                } else {
                    "the connection failed"
                };
                relay.failed(why);
                return refuse(
                    502,
                    "api_error",
                    &format!("the fleet server is unreachable ({why}); retry shortly"),
                );
            }
        }
    };
    let status = resp.status();
    if !resp.headers().contains_key(POOL_ANSWER_HEADER) && !status.is_success() {
        // The fleet server refused before the pool saw anything (an older server without the
        // relay, a revoked token): its message is its own, never upstream's.
        let detail = fleet_error(resp).await;
        relay.failed(&format!("the fleet server answered {status}"));
        return refuse(
            502,
            "api_error",
            &format!("the fleet server refused the relay ({status}): {detail}"),
        );
    }
    if relay.failing.swap(false, Ordering::Relaxed) {
        tracing::info!("inference relay: the fleet server answers again");
    }
    let mut out = Response::builder().status(status.as_u16());
    for (k, v) in resp.headers() {
        if !hop_by_hop(k) && k != header::CONTENT_LENGTH {
            out = out.header(k, v);
        }
    }
    let stream = resp.bytes_stream();
    out.body(Body::from_stream(stream))
        .unwrap_or_else(|_| refuse(502, "api_error", "the fleet server's answer was malformed"))
}

impl Relay {
    fn failed(&self, why: &str) {
        if !self.failing.swap(true, Ordering::Relaxed) {
            tracing::warn!(reason = why, "inference relay: the fleet server is failing");
        }
    }
}

fn hop_by_hop(name: &HeaderName) -> bool {
    HOP_BY_HOP.contains(&name.as_str())
}

/// The headers sent to the server: the caller's, without the one-hop ones, its `Host` (the
/// server's own goes on) and its length (set from the body); its `Authorization` moved to
/// [`CLIENT_AUTH_HEADER`]; the machine's fleet token and the protocol version added.
fn outbound_headers(inbound: &HeaderMap, token: &str) -> HeaderMap {
    let mut out = HeaderMap::with_capacity(inbound.len() + 2);
    for (k, v) in inbound {
        if hop_by_hop(k)
            || k == header::HOST
            || k == header::CONTENT_LENGTH
            || k == header::AUTHORIZATION
            || k.as_str() == CLIENT_AUTH_HEADER
            || k.as_str() == VERSION_HEADER
        {
            continue;
        }
        out.append(k.clone(), v.clone());
    }
    if let Some(a) = inbound.get(header::AUTHORIZATION) {
        out.insert(CLIENT_AUTH_HEADER, a.clone());
    }
    out.insert(VERSION_HEADER, HeaderValue::from(PROTOCOL_VERSION));
    if let Ok(v) = HeaderValue::from_str(&format!("Bearer {token}")) {
        out.insert(header::AUTHORIZATION, v);
    }
    out
}

/// The request body, whole: 413 past `limit`, 400 when it breaks off (the caller went away).
#[allow(clippy::result_large_err)]
async fn read_body(body: Body, limit: usize) -> Result<Bytes, Response> {
    let mut buf = Vec::new();
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| {
            refuse(
                400,
                "invalid_request_error",
                "could not read the request body",
            )
        })?;
        if buf.len() + chunk.len() > limit {
            return Err(refuse(
                413,
                "request_too_large",
                "request body exceeds the size limit",
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(buf))
}

/// The `error` of a fleet server refusal (`{"error": "..."}`), bounded; else its status text.
async fn fleet_error(resp: reqwest::Response) -> String {
    let status = resp.status();
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        body.extend_from_slice(&chunk);
        if body.len() > 16 << 10 {
            break;
        }
    }
    serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v["error"].as_str().map(|s| s.chars().take(300).collect()))
        .unwrap_or_else(|| {
            status
                .canonical_reason()
                .unwrap_or("no reason given")
                .to_owned()
        })
}

/// What a report's answer says about the relay: `Some(true)` the server relays, `Some(false)`
/// it doesn't (an older server leaves the field out, or answers 204), `None` unreadable (keep
/// what was known).
pub fn answer_relays(status: reqwest::StatusCode, body: &[u8]) -> Option<bool> {
    if status == reqwest::StatusCode::NO_CONTENT {
        return Some(false);
    }
    serde_json::from_slice::<crate::fleet::proto::ReportAnswer>(body)
        .ok()
        .map(|a| a.inference_relay)
}

// ---- profiles ----

const BASE_URL_KEY: &str = "ANTHROPIC_BASE_URL";

fn norm(u: &str) -> &str {
    u.trim().trim_end_matches('/')
}

/// `env.ANTHROPIC_BASE_URL` of the profile at `dir`, if it has one.
fn base_url_of(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("settings.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("env")?.get(BASE_URL_KEY)?.as_str().map(str::to_owned)
}

/// Point every profile in `dirs` whose base URL is `from` at `to`; only that key changes (the
/// key Claude Code sends stays). A profile using anything else, or none, is not touched, nor is
/// a missing settings file made. Returns the folders changed.
pub fn switch_profiles(dirs: &[PathBuf], from: &str, to: &str) -> Vec<PathBuf> {
    let mut changed = Vec::new();
    for dir in dirs {
        if base_url_of(dir).as_deref().map(norm) != Some(norm(from)) {
            continue;
        }
        let path = dir.join("settings.json");
        let outcome = crate::claude_code::patch_json_mode(&path, 0o600, |settings| {
            let Some(serde_json::Value::Object(env)) = settings.get_mut("env") else {
                return false;
            };
            if env
                .get(BASE_URL_KEY)
                .and_then(serde_json::Value::as_str)
                .map(norm)
                != Some(norm(from))
            {
                return false;
            }
            env.insert(BASE_URL_KEY.into(), serde_json::Value::String(to.into()));
            true
        });
        match outcome {
            Ok(crate::fsutil::WriteOutcome::Written) => changed.push(dir.clone()),
            Ok(_) => {}
            Err(e) => tracing::warn!(
                "inference relay: could not update {}: {e:#}",
                path.display()
            ),
        }
    }
    changed
}

/// The status line's record of the profiles at `dirs` (`run/remote-profiles.json`), moved from
/// pool `from` to `to`, so it reports the pool through the relay.
fn move_records(paths: &crate::config::Paths, dirs: &[PathBuf], from: &str, to: &str) {
    use crate::claude_code::remote;
    for r in remote::records(paths) {
        if dirs.contains(&r.settings_dir) && norm(&r.base_url) == norm(from) {
            let r = remote::RemoteProfile {
                base_url: to.to_owned(),
                ..r
            };
            if let Err(e) = remote::record(paths, r) {
                tracing::debug!("inference relay: status line record not updated: {e:#}");
            }
        }
    }
}

/// How often the profiles are looked at again while nothing changes (`agent join` or `connect`
/// may have written the pool's own URL back).
const RECHECK: Duration = Duration::from_secs(60);

/// Keeps the profiles using the fleet's pool on the relay or on the pool's own URL.
pub struct Switch {
    dirs: Vec<PathBuf>,
    /// The pool's own URL (`gateway_url`).
    direct: String,
    relay: String,
    /// The relay listens.
    listening: bool,
    /// The pooltime home, for the status line's records.
    paths: Option<crate::config::Paths>,
    /// The last route applied, and when.
    last: Option<(bool, Instant)>,
}

impl Switch {
    /// For the profiles at `dirs` of an agent joined to a pool (`gateway_url`); `None` without
    /// one. `listening`: the relay is up (false: disabled, or its port was taken).
    pub fn new(
        cfg: &AgentConfig,
        dirs: Vec<PathBuf>,
        pooltime_home: Option<&Path>,
        listening: bool,
    ) -> Option<Switch> {
        let direct = cfg.gateway_url.clone().filter(|u| !u.trim().is_empty())?;
        Some(Switch {
            dirs,
            direct,
            relay: cfg.inference.relay_url(),
            listening: listening && cfg.inference.relay,
            paths: pooltime_home.map(crate::config::Paths::under),
            last: None,
        })
    }

    /// Apply what the server last said (`None`: not heard yet, or unreadable: the last route
    /// stays). Without a listening relay the profiles always go back to the pool's own URL.
    /// Returns the folders changed.
    pub fn apply(&mut self, server_relays: Option<bool>) -> Vec<PathBuf> {
        let want = match (self.listening, server_relays) {
            (false, _) => false,
            (true, Some(w)) => w,
            (true, None) => match self.last {
                Some((w, _)) => w,
                None => return Vec::new(),
            },
        };
        if self
            .last
            .is_some_and(|(w, at)| w == want && at.elapsed() < RECHECK)
        {
            return Vec::new();
        }
        self.last = Some((want, Instant::now()));
        let (from, to) = if want {
            (&self.direct, &self.relay)
        } else {
            (&self.relay, &self.direct)
        };
        let changed = switch_profiles(&self.dirs, from, to);
        if let Some(paths) = &self.paths {
            move_records(paths, &changed, from, to);
        }
        for d in &changed {
            if want {
                tracing::info!(
                    profile = %d.display(),
                    relay = %self.relay,
                    "inference: this profile reaches the pool through the fleet server's TLS now"
                );
            } else {
                tracing::info!(
                    profile = %d.display(),
                    "inference: this profile uses the pool's own URL again"
                );
            }
        }
        changed
    }
}

/// The profiles of `cfg` that use the relay, back on the pool's own URL (the agent service is
/// being removed: nothing will listen on the relay's port). Returns the folders changed.
pub fn restore_direct(
    cfg: &AgentConfig,
    env_dir: Option<PathBuf>,
    pooltime_home: Option<&Path>,
) -> Vec<PathBuf> {
    match Switch::new(cfg, cfg.profile_dirs(env_dir), pooltime_home, false) {
        Some(mut s) => s.apply(Some(false)),
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests;
