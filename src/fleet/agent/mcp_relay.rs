//! The sessions' tool connections (MCP) through the agent's loopback relay
//! ([`super::inference`]): the fleet's own tools, the pool's, and the servers the fleet server is
//! signed in to.
//!
//! Claude Code opens all of a session's tool connections in its first second and is easily put
//! off: a 429 while connecting ends that server for the session's whole life, and a 5xx or a
//! refused connection does after four tries in six seconds. Many sessions starting at once (a
//! machine that restarted) are enough for a proxy in front of the fleet server to answer 429, and
//! a server that restarts is away for longer than six seconds.
//!
//! So the sessions talk to this machine's agent, which takes the direct path where there is one
//! and the server's name elsewhere ([`crate::fleet::route`]), and holds a request that was refused
//! or didn't arrive, trying it again for up to [`HOLD`]. After that the answer is a 503, which
//! Claude Code tries again, never a 429. A tool call is sent again only when it can't have run: no
//! connection was made, or the answer was a 429.
//!
//! A caller shows the relay's [`Key`] and the relay sends the machine's token itself, so Claude
//! Code never holds the token. Another user of the machine can take the port while the agent is
//! away and be shown the key, even the next one (on a connection kept open until the agent is
//! back). So the relay also asks the kernel whose process is connected ([`super::same_user`]) and
//! takes only its own user's: the key is of no use to anybody else. It is a new one each time the
//! relay starts listening all the same; Claude Code answers the 401 its old key then gets by
//! asking its `headersHelper` again and repeating the request (seen with 2.1.358). What a program
//! that took the port answers meanwhile can't be told from the relay's own answers.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::TryStreamExt;
use subtle::ConstantTimeEq;

use super::inference::{hop_by_hop, read_body, Relay};
use crate::fleet::proto::{
    CLIENT_AUTH_HEADER, FLEET_MCP_PREFIX, MCP_UPSTREAM_HEADER, POOL_MCP_PATH, VERSION_HEADER,
};
use crate::fleet::retry;
use crate::fleet::route;
use crate::fleet::server::mcp::PROXY_PREFIX;

/// How long a request that can't get through is tried again. Each of Claude Code's four tries to
/// connect has 25 s for its two requests, and gives the first of them 5 (measured with 2.1.358).
pub(super) const HOLD: Duration = Duration::from_secs(12);
/// The first wait between two tries; it doubles up to [`WAIT_MAX`].
const WAIT_FIRST: Duration = Duration::from_millis(200);
const WAIT_MAX: Duration = Duration::from_secs(2);
/// The largest request relayed (the server's own limit).
const BODY_LIMIT: usize = 16 << 20;

/// The file in the agent's fleet folder that holds the relay's key (0600).
pub(crate) const KEY_FILE: &str = "mcp-relay.key";

/// How long until a key that couldn't be written is tried again.
pub(super) const KEY_RETRY: Duration = Duration::from_secs(5);

/// What a session shows the relay instead of the machine's token: of no use anywhere else, nor
/// after the relay listens anew.
#[derive(Clone)]
pub(super) struct Key {
    /// Where sessions' `headersHelper` reads it; `None`: nowhere (a relay without a fleet folder).
    file: Option<PathBuf>,
    now: Arc<Mutex<String>>,
}

impl Key {
    pub(super) fn new(fleet_dir: Option<&Path>) -> Key {
        Key {
            file: fleet_dir.map(|d| d.join(KEY_FILE)),
            now: Arc::new(Mutex::new(random())),
        }
    }

    /// Take a new one: the relay has its port and is about to answer. `false`, with the one there
    /// was kept, when sessions can't be given it.
    pub(super) fn renew(&self) -> bool {
        let new = random();
        if let Some(f) = &self.file {
            if let Err(e) = crate::fsutil::atomic_write(f, new.as_bytes(), 0o600) {
                tracing::error!("mcp relay: sessions can't be given its key, trying again: {e:#}");
                return false;
            }
        }
        *self.now.lock().unwrap_or_else(|e| e.into_inner()) = new;
        true
    }

    /// Try [`Key::renew`] until it works.
    pub(super) async fn renew_every(&self, wait: Duration) {
        loop {
            tokio::time::sleep(wait).await;
            if self.renew() {
                return;
            }
        }
    }

    fn is(&self, shown: &str) -> bool {
        let now = self.now.lock().unwrap_or_else(|e| e.into_inner());
        shown.as_bytes().ct_eq(now.as_bytes()).into()
    }
}

fn random() -> String {
    format!("ptl_{}", hex::encode(rand::random::<[u8; 32]>()))
}

/// The key the relay of the agent with this fleet folder takes now.
pub fn local_key(fleet_dir: &Path) -> anyhow::Result<String> {
    let file = fleet_dir.join(KEY_FILE);
    std::fs::read_to_string(&file).with_context(|| {
        format!(
            "{}: the agent's relay has not listened here yet",
            file.display()
        )
    })
}

/// Whether `path` is one of the fleet server's MCP endpoints, with nothing in it that a URL
/// parser could turn into another path: plain segments, and `%25` (the `%` of a repo's key).
pub(super) fn relayed(path: &str) -> bool {
    let plain = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.replace("%25", "")
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
    };
    let segs = |rest: &str| rest.split('/').map(plain).collect::<Vec<_>>();
    if path == POOL_MCP_PATH {
        return true;
    }
    if let Some(rest) = path.strip_prefix(FLEET_MCP_PREFIX) {
        return segs(rest) == [true];
    }
    path.strip_prefix(PROXY_PREFIX).is_some_and(|rest| {
        segs(rest) == [true; 2]
            || (segs(rest) == [true; 4] && rest.split('/').nth(2) == Some("repo"))
    })
}

fn refuse(status: StatusCode, message: &str) -> Response {
    let said = serde_json::json!({ "error": format!("pooltime relay: {message}") });
    (status, axum::Json(said)).into_response()
}

/// Whether the request may be sent again after it may have arrived: anything but a tool call (or
/// what can't be read as one message).
fn repeatable(method: &Method, body: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Message {
        method: Option<String>,
    }
    method != Method::POST
        || serde_json::from_slice::<Message>(body)
            .is_ok_and(|m| m.method.as_deref() != Some("tools/call"))
}

/// Whether the tool server behind the broker answered this itself.
fn from_upstream(resp: &reqwest::Response) -> bool {
    resp.headers().contains_key(MCP_UPSTREAM_HEADER)
}

/// Whether `resp` is a proxy's own 502, 503 or 504: the fleet server answers in JSON, and marks
/// what a tool server said.
fn proxy_error(resp: &reqwest::Response) -> bool {
    let json = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.contains("json"));
    matches!(resp.status().as_u16(), 502..=504) && !json && !from_upstream(resp)
}

/// The caller's headers without the one-hop ones and its key; the machine's token added.
fn outbound_headers(inbound: &HeaderMap, token: &str) -> HeaderMap {
    let mut out = HeaderMap::with_capacity(inbound.len());
    for (k, v) in inbound {
        let ours = k == header::HOST
            || k == header::CONTENT_LENGTH
            || k == header::AUTHORIZATION
            || k.as_str() == CLIENT_AUTH_HEADER
            || k.as_str() == VERSION_HEADER;
        if !ours && !hop_by_hop(k) {
            out.append(k.clone(), v.clone());
        }
    }
    if let Ok(v) = HeaderValue::from_str(&format!("Bearer {token}")) {
        out.insert(header::AUTHORIZATION, v);
    }
    out
}

/// Whether a process of the agent's own user is at the other end, `peer`.
async fn from_this_user(relay: &Relay, peer: Option<ConnectInfo<SocketAddr>>) -> bool {
    let (Some(ConnectInfo(SocketAddr::V4(client))), Some(SocketAddr::V4(at))) = (peer, relay.at)
    else {
        return false;
    };
    let ours = relay.mcp_caller;
    tokio::task::spawn_blocking(move || ours(client, at))
        .await
        .unwrap_or(false)
}

/// Relay `req` (its `Host` and `Origin` already checked), whose path is [`relayed`].
pub(super) async fn handle(relay: &Relay, req: Request) -> Response {
    let peer = req.extensions().get().copied();
    if !from_this_user(relay, peer).await {
        // Not a 4xx, which ends a session's connection for good: should the kernel not have told,
        // the next try may do.
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "only for programs of the user the agent runs as",
        );
    }
    let shown = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !relay.mcp_key.is(shown) {
        return refuse(StatusCode::UNAUTHORIZED, "missing or invalid key");
    }
    let path = req.uri().path().to_owned();
    let url = reqwest::Url::parse(&format!("{}{path}", relay.server))
        .ok()
        .filter(|u| u.path().ends_with(&path));
    let Some(mut url) = url else {
        return refuse(StatusCode::NOT_FOUND, "unknown endpoint");
    };
    url.set_query(req.uri().query());
    let (parts, body) = req.into_parts();
    let body = match read_body(body, BODY_LIMIT).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let headers = outbound_headers(&parts.headers, &relay.token);
    let repeatable = repeatable(&parts.method, &body);
    // A tool call under way is let finish before the agent restarts. Everything else can be asked
    // again, and a GET is a stream that stays open as long as its session. Nothing waits for the
    // restart here: Claude Code gives a connection up long before the slowest answer has ended.
    let in_flight = (!repeatable).then(|| relay.in_flight.enter());

    let started = Instant::now();
    let mut backoff = WAIT_FIRST;
    let resp = loop {
        let sent = relay
            .http
            .request(parts.method.clone(), url.clone())
            .headers(headers.clone())
            .body(body.clone())
            .send()
            .await;
        let (why, asked, answer) = match sent {
            Ok(r) if r.status() == StatusCode::TOO_MANY_REQUESTS => {
                let asked = retry::retry_after(r.headers());
                let why = match from_upstream(&r) {
                    true => "the tool server says too many requests",
                    false => "too many requests",
                };
                (why, asked, Some(r))
            }
            Ok(r) if repeatable && proxy_error(&r) => ("no answer behind the proxy", None, None),
            Ok(r) => break r,
            Err(e) if e.is_connect() => ("could not connect", None, None),
            Err(_) if repeatable => ("the connection failed", None, None),
            Err(_) => {
                return refuse(
                    StatusCode::BAD_GATEWAY,
                    "the connection to the fleet server failed during the call; it may have run",
                )
            }
        };
        if !relay.mcp_held.swap(true, Ordering::Relaxed) {
            tracing::warn!(reason = why, "mcp relay: holding tool requests");
        }
        // Sessions that were refused together don't come back together.
        let wait = asked
            .unwrap_or_default()
            .max(backoff.mul_f64(rand::random_range(0.5..1.5)));
        backoff = (backoff * 2).min(WAIT_MAX);
        let left = relay.mcp_hold.saturating_sub(started.elapsed());
        // What may be asked again is held to the end, however long the limit says to wait: an
        // early answer would use Claude Code's few tries up in seconds.
        if wait < left || (repeatable && !left.is_zero()) {
            drop(answer);
            tokio::time::sleep(wait.min(left)).await;
            continue;
        }
        // A tool server's own limit, met by a call: what it says is for the session.
        match answer {
            Some(r) if !repeatable => break r,
            _ => {
                return refuse(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &format!("no answer for now ({why}); try again shortly"),
                )
            }
        }
    };
    if resp.status() != StatusCode::TOO_MANY_REQUESTS
        && relay.mcp_held.swap(false, Ordering::Relaxed)
    {
        tracing::info!("mcp relay: tool requests get through again");
    }
    let mut out = Response::builder().status(resp.status().as_u16());
    for (k, v) in resp.headers() {
        if !hop_by_hop(k) && k != header::CONTENT_LENGTH {
            out = out.header(k, v);
        }
    }
    let by = route::came_by(&resp);
    let body = Body::from_stream(resp.bytes_stream().inspect_err(move |e| by.told(e)));
    let body = match in_flight {
        Some(g) => g.hold(body),
        None => body,
    };
    out.body(body).unwrap_or_else(|_| {
        refuse(
            StatusCode::BAD_GATEWAY,
            "the fleet server's answer was malformed",
        )
    })
}

#[cfg(test)]
mod tests;
