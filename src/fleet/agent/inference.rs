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
//! An agent about to re-execute itself (an update) closes the relay's [`InFlight`] first: the
//! answers streaming through it finish, and a new request waits here, sent nowhere, until the
//! agent restarts (its connection then ends before any answer began, which Claude Code retries)
//! or the restart is put off.
//!
//! [`Switch`] moves the profiles that use the fleet's pool to the relay once the server says it
//! relays ([`crate::fleet::proto::ReportAnswer::inference_relay`]): those whose
//! `env.ANTHROPIC_BASE_URL` is the `gateway_url` the machine joined with, a URL the server names
//! for its pool (`inference_relay_urls`), or the server's own host on such a URL's port (a
//! profile `agent setup` pointed at the pool host). Each profile's URL is remembered
//! ([`MOVED_FILE`]) and given back when the server doesn't relay (an older server, or one with
//! no pool), while the relay can't listen (its port taken: it tries again), when the agent
//! service is removed, or before a downgrade.
//!
//! Only a path of plain segments (no percent-encoding, no dot segment) is relayed, and the URL
//! sent is checked again after parsing: nothing but the pool's inference is ever reached with
//! the machine's token.
//!
//! The same listener carries the sessions' tool connections ([`super::mcp_relay`]).
//!
//! Nothing here logs a body, a key or a token.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue};
use axum::response::Response;
use axum::Router;
use futures_util::{StreamExt, TryStreamExt};
use tokio::net::TcpListener;

use super::same_user::{Caller, Door};
use super::AgentConfig;
use crate::fleet::proto::{CLIENT_AUTH_HEADER, INFERENCE_PATH, PROTOCOL_VERSION, VERSION_HEADER};
use crate::fleet::route::{self, Http};
use crate::fleet::server::{InFlight, InFlightGuard};
use crate::fsutil::Busy;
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
    pub(super) http: Http,
    /// `<server>/fleet/v1/inference`.
    base: String,
    /// The server, for the sessions' tool connections ([`super::mcp_relay`]).
    pub(super) server: String,
    pub(super) token: String,
    retry_for: Duration,
    /// What sessions show for their tool connections.
    pub(super) mcp_key: super::mcp_relay::Key,
    /// Whether a connection (its two ends) is from this user's own processes (tests replace it).
    pub(super) mcp_caller: fn(SocketAddrV4, SocketAddrV4) -> bool,
    /// How long a tool request that can't get through is tried again (tests shorten it).
    pub(super) mcp_hold: Duration,
    /// Tool requests are being held: logged once per stretch.
    pub(super) mcp_held: Arc<AtomicBool>,
    /// The server is failing now: logged once per failing stretch.
    failing: Arc<AtomicBool>,
    /// Requests being relayed, until their answer ends; closed while the agent is about to
    /// restart.
    pub(super) in_flight: InFlight,
}

/// How often a request held while the agent is about to restart looks whether it may go on.
const HELD_RECHECK: Duration = Duration::from_millis(100);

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
    /// A relay to `cfg`'s server, trusting it as the agent does; `in_flight` counts what it
    /// carries.
    pub fn new(cfg: &AgentConfig, in_flight: InFlight) -> anyhow::Result<Relay> {
        let http = Http::new(&cfg.server, cfg.trust, &cfg.cert, &cfg.token, tuned)?;
        let mut relay = Relay::with_client(http, &cfg.server, &cfg.token).counted_in(in_flight);
        relay.mcp_key = super::mcp_relay::Key::new(cfg.cert.parent());
        Ok(relay)
    }

    /// A relay with its own client (tests).
    pub fn with_client(http: impl Into<Http>, server: &str, token: &str) -> Relay {
        Relay {
            http: http.into(),
            base: format!("{}{INFERENCE_PATH}", server.trim_end_matches('/')),
            server: server.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
            retry_for: RETRY_FOR,
            mcp_key: super::mcp_relay::Key::new(None),
            mcp_caller: super::same_user::ours,
            mcp_hold: super::mcp_relay::HOLD,
            mcp_held: Arc::default(),
            failing: Arc::default(),
            in_flight: InFlight::default(),
        }
    }

    /// Count the requests relayed in `f`, and hold new ones while it is closed.
    pub(super) fn counted_in(mut self, f: InFlight) -> Relay {
        self.in_flight = f;
        self
    }

    /// Count one more request, once the relay takes new ones. Counted before the check (as the
    /// server's relay route does): a restart that closes and then reads the count sees this
    /// request, or this request sees it closed.
    async fn enter(&self) -> InFlightGuard {
        loop {
            let guard = self.in_flight.enter();
            if !self.in_flight.closed() {
                return guard;
            }
            drop(guard);
            tokio::time::sleep(HELD_RECHECK).await;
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
        let key = self.mcp_key.clone();
        let written = key.renew();
        tokio::select! {
            r = self.serve_as_is(listener) => r,
            // Only ends with the serving.
            () = async {
                if !written {
                    key.renew_every(super::mcp_relay::KEY_RETRY).await;
                }
                std::future::pending().await
            } => unreachable!(),
        }
    }

    /// Serve with the key there is.
    pub(super) async fn serve_as_is(self, listener: TcpListener) -> std::io::Result<()> {
        let app = self
            .router()
            .into_make_service_with_connect_info::<Caller>();
        axum::serve(Door(listener), app).await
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
    if super::mcp_relay::relayed(req.uri().path()) {
        return super::mcp_relay::handle(&relay, req).await;
    }
    // The path as it arrived, which must hold no percent-encoding (so it is also the decoded
    // one) and no dot segment; and the URL it goes to, checked again as a URL parser made it:
    // nothing but the pool's inference may be reached with the machine's token.
    use crate::fleet::server::routes::inference::{relay_allowed, relay_url};
    let path = req.uri().path().to_owned();
    let rel = path.strip_prefix('/').unwrap_or(&path);
    let url = relay_allowed(req.method(), rel)
        .then(|| reqwest::Url::parse(&relay.base).ok())
        .flatten()
        .and_then(|base| relay_url(&base, rel, req.uri().query()));
    let Some(url) = url else {
        return refuse(
            404,
            "not_found_error",
            &format!("unknown endpoint {} {path}", req.method()),
        );
    };
    let (parts, body) = req.into_parts();
    let body = match read_body(body, BODY_LIMIT).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let headers = outbound_headers(&parts.headers, &relay.token);
    let in_flight = relay.enter().await;
    let started = Instant::now();
    let mut wait = Duration::from_millis(200);
    let resp = loop {
        let sent = relay
            .http
            .request(parts.method.clone(), url.clone())
            .headers(headers.clone())
            .body(body.clone())
            .send()
            .await;
        let again = started.elapsed() + wait < relay.retry_for;
        match sent {
            // The server's pool is stopping (its own 503, not the pool's: nothing reached the
            // pool): safe to try again while the next one starts.
            Ok(r)
                if again
                    && r.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
                    && !r.headers().contains_key(POOL_ANSWER_HEADER) =>
            {
                drop(r);
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(2));
            }
            Ok(r) => break r,
            // Nothing reached the server: safe to try again while it comes back.
            Err(e) if e.is_connect() && again => {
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
                relay.failed(why, e.dialed());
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
        relay.failed(&format!("the fleet server answered {status}"), None);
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
    let by = route::came_by(&resp);
    let stream = resp.bytes_stream().inspect_err(move |e| by.told(e));
    out.body(in_flight.hold(Body::from_stream(stream)))
        .unwrap_or_else(|_| refuse(502, "api_error", "the fleet server's answer was malformed"))
}

impl Relay {
    fn failed(&self, why: &str, dialed: Option<&str>) {
        if !self.failing.swap(true, Ordering::Relaxed) {
            let dialed = dialed.unwrap_or_default();
            tracing::warn!(
                reason = why,
                dialed,
                "inference relay: the fleet server is failing"
            );
        }
    }
}

pub(super) fn hop_by_hop(name: &HeaderName) -> bool {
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
pub(super) async fn read_body(body: Body, limit: usize) -> Result<Bytes, Response> {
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

/// What the server said about the relay in a report's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Heard {
    /// The server relays machines' inference now.
    pub relays: bool,
    /// The URLs machines may know the relayed pool by.
    pub urls: Vec<String>,
}

/// What a report's answer says about the relay: the server relays or not (an older server
/// leaves the fields out, or answers 204), `None` unreadable (keep what was known).
pub fn answer_relays(status: reqwest::StatusCode, body: &[u8]) -> Option<Heard> {
    if status == reqwest::StatusCode::NO_CONTENT {
        return Some(Heard::default());
    }
    serde_json::from_slice::<crate::fleet::proto::ReportAnswer>(body)
        .ok()
        .map(|a| Heard {
            relays: a.inference_relay,
            urls: if a.inference_relay {
                a.inference_relay_urls
            } else {
                Vec::new()
            },
        })
}

// ---- profiles ----

const BASE_URL_KEY: &str = "ANTHROPIC_BASE_URL";
/// In the fleet dir: each profile moved to the relay and the pool URL it had (JSON), so it gets
/// that URL back.
pub const MOVED_FILE: &str = "inference-relay.json";

/// A URL compared as profiles hold it: trimmed, no trailing slash, scheme and host lowercase.
fn norm(u: &str) -> String {
    let u = u.trim().trim_end_matches('/');
    match reqwest::Url::parse(u) {
        Ok(p) if p.path() == "/" && p.query().is_none() => {
            p.as_str().trim_end_matches('/').to_owned()
        }
        _ => u.to_owned(),
    }
}

/// `env.ANTHROPIC_BASE_URL` of the profile at `dir`, if it has one (a settings file that
/// can't be read now counts as none).
fn base_url_of(dir: &Path) -> Option<String> {
    read_base_url(dir).ok().flatten()
}

/// `env.ANTHROPIC_BASE_URL` of the profile at `dir`: `Ok(None)` when it has none (or no
/// settings file), `Err` when its settings can't be read or parsed now (being written, say).
fn read_base_url(dir: &Path) -> Result<Option<String>, ()> {
    let text = match std::fs::read_to_string(dir.join("settings.json")) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| ())?;
    Ok(v.get("env")
        .and_then(|e| e.get(BASE_URL_KEY))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

/// Point the profile at `dir` at `to` if its base URL is still `from` (compared normalized);
/// only that key changes, and a missing settings file is never made. Whether it changed.
fn set_base_url(dir: &Path, from: &str, to: &str, busy: Busy) -> bool {
    let path = dir.join("settings.json");
    if !path.exists() {
        return false;
    }
    let outcome = crate::claude_code::patch_json_mode(&path, 0o600, busy, |settings| {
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
        Ok(crate::fsutil::WriteOutcome::Written) => true,
        Ok(_) => false,
        Err(e) => {
            tracing::warn!(
                "inference relay: could not update {}: {e:#}",
                path.display()
            );
            false
        }
    }
}

/// The record of the profile at `dir` (`run/remote-profiles.json`), moved from pool `from` to
/// `to`, so `doctor` checks the pool through the relay.
fn move_record(paths: &crate::config::Paths, dir: &Path, from: &str, to: &str) {
    use crate::claude_code::remote;
    for r in remote::records(paths) {
        if r.settings_dir == dir && norm(&r.base_url) == norm(from) {
            let r = remote::RemoteProfile {
                base_url: to.to_owned(),
                ..r
            };
            if let Err(e) = remote::record(paths, r) {
                tracing::debug!("inference relay: remote pool record not updated: {e:#}");
            }
        }
    }
}

/// Whether the relay listens: not known yet (starting: the agent it replaces may still hold its
/// port for a moment), yes, or no. Shared by the task serving it and the [`Switch`].
#[derive(Clone, Debug)]
pub struct Listening(Arc<std::sync::atomic::AtomicU8>);

impl Listening {
    const STARTING: u8 = 0;
    const YES: u8 = 1;
    const NO: u8 = 2;

    /// Not known yet: profiles stay as they are until it is.
    pub fn starting() -> Listening {
        Listening(Arc::new(Self::STARTING.into()))
    }

    pub fn fixed(listening: bool) -> Listening {
        let l = Listening::starting();
        l.set(listening);
        l
    }

    pub fn set(&self, listening: bool) {
        let v = if listening { Self::YES } else { Self::NO };
        self.0.store(v, Ordering::Relaxed);
    }

    /// `None` while starting.
    pub fn get(&self) -> Option<bool> {
        match self.0.load(Ordering::Relaxed) {
            Self::STARTING => None,
            v => Some(v == Self::YES),
        }
    }
}

/// How often the profiles are looked at again while nothing changes (`agent join` or `connect`
/// may have written the pool's own URL back).
const RECHECK: Duration = Duration::from_secs(60);

/// Keeps the profiles using the fleet's pool on the relay or on the pool's own URL.
pub struct Switch {
    dirs: Vec<PathBuf>,
    /// The pool URL the machine joined with (`gateway_url`).
    gateway: Option<String>,
    /// The fleet server's host: `http://<it>:<port>` of a relayed URL's port names the pool too.
    server_host: Option<String>,
    relay: String,
    /// `[inference] relay` is on.
    enabled: bool,
    /// The relay listens now (set by the task serving it; it may lose or regain its port).
    listening: Listening,
    /// The pooltime home, for the status line's records.
    paths: Option<crate::config::Paths>,
    /// Where profiles moved to the relay are remembered (the fleet dir).
    fleet_dir: Option<PathBuf>,
    /// What the server last said.
    heard: Option<Heard>,
    /// What was last applied (with the relay's state folded in), and when.
    last: Option<(Heard, Instant)>,
    busy: Busy,
}

impl Switch {
    /// For the profiles at `dirs`. `listening`: the relay is up (false: disabled, or its port
    /// was taken; [`Switch::following`] tracks a relay that may come and go).
    /// `pooltime_home`: for the status line's records and the profiles moved.
    pub fn new(
        cfg: &AgentConfig,
        dirs: Vec<PathBuf>,
        pooltime_home: Option<&Path>,
        listening: bool,
    ) -> Switch {
        Switch {
            dirs,
            gateway: cfg.gateway_url.clone().filter(|u| !u.trim().is_empty()),
            server_host: reqwest::Url::parse(&cfg.server)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned)),
            relay: cfg.inference.relay_url(),
            enabled: cfg.inference.relay,
            listening: Listening::fixed(listening),
            paths: pooltime_home.map(crate::config::Paths::under),
            fleet_dir: pooltime_home.map(|h| h.join("fleet")),
            heard: None,
            last: None,
            // On an async thread, and looked at again every minute.
            busy: Busy::NO_WAIT,
        }
    }

    /// For one [`Switch::apply`] that nobody repeats: it waits while Claude Code saves a profile's
    /// settings. Blocking.
    pub fn waiting(mut self) -> Switch {
        self.busy = Busy::WRITE;
        self
    }

    /// Follow `listening` (the relay's task sets it): profiles are on the relay only while it
    /// listens.
    pub fn following(mut self, listening: Listening) -> Switch {
        self.listening = listening;
        self
    }

    /// The pool URLs a profile may use that the relay replaces: the one the machine joined
    /// with, those the server names, and the server's own host on those ports. Never a
    /// loopback one (that is this machine's own pool).
    fn pool_urls(&self, heard: &Heard) -> Vec<String> {
        let mut out: Vec<String> = self.gateway.iter().map(|g| norm(g)).collect();
        for u in &heard.urls {
            out.push(norm(u));
            if let (Some(host), Ok(p)) = (&self.server_host, reqwest::Url::parse(u)) {
                if let (Some(port), "http") = (p.port_or_known_default(), p.scheme()) {
                    let host = match host.parse::<std::net::IpAddr>() {
                        Ok(std::net::IpAddr::V6(ip)) => format!("[{ip}]"),
                        _ => host.clone(),
                    };
                    out.push(norm(&format!("http://{host}:{port}")));
                }
            }
        }
        out.retain(|u| {
            reqwest::Url::parse(u)
                .ok()
                .and_then(|p| p.host_str().map(str::to_owned))
                .is_some_and(|h| !crate::fleet::server::local_pool::on_loopback(&h))
        });
        out.sort();
        out.dedup();
        out
    }

    fn moved(&self) -> std::collections::BTreeMap<PathBuf, String> {
        self.fleet_dir
            .as_ref()
            .and_then(|d| std::fs::read(d.join(MOVED_FILE)).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_moved(&self, moved: &std::collections::BTreeMap<PathBuf, String>) {
        let Some(d) = &self.fleet_dir else { return };
        let path = d.join(MOVED_FILE);
        let r = if moved.is_empty() {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            }
        } else {
            crate::fsutil::create_private_dir(d)
                .map_err(anyhow::Error::from)
                .and_then(|_| {
                    let text = serde_json::to_vec_pretty(moved)?;
                    crate::fsutil::atomic_write(&path, &text, 0o600).map_err(Into::into)
                })
        };
        if let Err(e) = r {
            tracing::warn!("inference relay: could not save {}: {e:#}", path.display());
        }
    }

    /// Apply what the server last said (`None`: not heard yet, or unreadable: the last route
    /// stays). Without a listening relay the profiles always go back to their pool's own URL.
    /// Returns the folders changed.
    pub fn apply(&mut self, heard: Option<Heard>) -> Vec<PathBuf> {
        if let Some(h) = heard {
            self.heard = Some(h);
        }
        let listening = match (self.enabled, self.listening.get()) {
            (false, _) => false,
            // Starting (the agent it replaces may still hold the port): nothing moves yet.
            (true, None) => return Vec::new(),
            (true, Some(l)) => l,
        };
        let heard = if listening {
            match &self.heard {
                Some(h) => h.clone(),
                None => return Vec::new(),
            }
        } else {
            Heard::default()
        };
        if self
            .last
            .as_ref()
            .is_some_and(|(h, at)| *h == heard && at.elapsed() < RECHECK)
        {
            return Vec::new();
        }
        self.last = Some((heard.clone(), Instant::now()));
        let mut moved = self.moved();
        let before = moved.clone();
        let mut changed = Vec::new();
        let relay = norm(&self.relay);
        if heard.relays {
            let pools = self.pool_urls(&heard);
            for dir in &self.dirs {
                let Some(url) = base_url_of(dir) else {
                    continue;
                };
                if !pools.contains(&norm(&url)) {
                    continue;
                }
                if set_base_url(dir, &url, &self.relay, self.busy) {
                    moved.insert(dir.clone(), url.clone());
                    if let Some(paths) = &self.paths {
                        move_record(paths, dir, &url, &self.relay);
                    }
                    tracing::info!(
                        profile = %dir.display(),
                        relay = %self.relay,
                        "inference: this profile reaches the pool through the fleet server's TLS now"
                    );
                    changed.push(dir.clone());
                }
            }
        } else {
            for dir in &self.dirs {
                if base_url_of(dir).map(|u| norm(&u)) != Some(relay.clone()) {
                    continue;
                }
                let Some(back) = moved.get(dir).cloned().or_else(|| self.gateway.clone()) else {
                    tracing::warn!(
                        profile = %dir.display(),
                        "inference relay off, but this profile's own pool URL is unknown: it stays on the relay"
                    );
                    continue;
                };
                if set_base_url(dir, &self.relay, &back, self.busy) {
                    if let Some(paths) = &self.paths {
                        move_record(paths, dir, &self.relay, &back);
                    }
                    tracing::info!(
                        profile = %dir.display(),
                        "inference: this profile uses the pool's own URL again"
                    );
                    changed.push(dir.clone());
                    moved.remove(dir);
                }
            }
        }
        // A profile no longer on the relay (pointed elsewhere by hand) is forgotten; one whose
        // settings can't be read just now is kept.
        moved.retain(|dir, _| match read_base_url(dir) {
            Ok(u) => u.map(|u| norm(&u)) == Some(relay.clone()),
            Err(()) => true,
        });
        if moved != before {
            self.save_moved(&moved);
        }
        changed
    }
}

/// The profiles of `cfg` that use the relay, back on their pool's own URL (the agent service is
/// being removed: nothing will listen on the relay's port). Returns the folders changed.
pub fn restore_direct(
    cfg: &AgentConfig,
    env_dir: Option<PathBuf>,
    pooltime_home: Option<&Path>,
) -> Vec<PathBuf> {
    Switch::new(cfg, cfg.profile_dirs(env_dir), pooltime_home, false)
        .waiting()
        .apply(None)
}

#[cfg(test)]
mod tests;
