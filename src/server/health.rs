//! `GET /health` and the startup preflight that uses it to recognise a running pooltime (or the pool it replaced).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::response::Response;
use serde_json::{json, Value};
use time::OffsetDateTime;

use super::AppState;
use crate::accounts::{AccountStatus, Registry};
use crate::config::Config;

/// Where the pool pooltime replaced listens by default.
pub const OLD_POOL_PORT: u16 = 3456;

/// `{"service":"pooltime","status":"ok","version","accounts","available","pending","pid"}`, or
/// 503 `{"service":"pooltime","status":"draining"}` once shutdown has begun.
pub async fn health(State(app): State<Arc<AppState>>) -> Response {
    if app.runtime.draining() {
        return draining_response();
    }
    let pending = app.runtime.pending();
    let reg = app.registry.clone();
    let book = app.state.clone();
    // Reads account.toml/credentials.json for every account: keep it off the async workers.
    let counts = tokio::task::spawn_blocking(move || {
        let now = OffsetDateTime::now_utc();
        let metas = reg.list();
        let available = metas
            .iter()
            .filter(|m| {
                let creds_ok = matches!(reg.read_creds(&m.id), Ok(Some(_)));
                matches!(book.status(&m.id, creds_ok, now), AccountStatus::Ready)
            })
            .count();
        (metas.len(), available)
    })
    .await;
    let (accounts, available) = counts.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "health: account count task failed");
        (0, 0)
    });
    json_response(
        200,
        &json!({
            "service": "pooltime",
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "accounts": accounts,
            "available": available,
            "pending": pending,
            // Which process answered: two supervised generations overlap during a restart.
            "pid": std::process::id(),
        }),
    )
}

/// The 503 health body used while draining (also served on new connections during the drain).
pub fn draining_response() -> Response {
    json_response(503, &json!({"service": "pooltime", "status": "draining"}))
}

fn json_response(status: u16, body: &Value) -> Response {
    let mut r = Response::new(axum::body::Body::from(body.to_string()));
    *r.status_mut() = http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::OK);
    r.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    r
}

// ---- startup preflight ----

/// Why `serve` must not start.
#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    #[error("pooltime is already running on {addr}")]
    AlreadyRunning { addr: SocketAddr },
    #[error(
        "another account pool is answering /health on port {port} and accounts migrated from it are \
         enabled: refusing to serve the same accounts from two pools (token rotation would break \
         one of them). Stop it, or pass --old-pool-stopped if you already have"
    )]
    OldPoolRunning { port: u16 },
}

/// What answered `/health` on a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// Nothing is listening.
    Free,
    /// A pooltime daemon (healthy or draining).
    Pooltime,
    /// The pool pooltime replaced: `status == "ok"` and a numeric `accounts`, without pooltime's `service` field.
    OldPool,
    /// Something answered, but it is not a pool (e.g. a dev server returning HTML).
    Other,
    /// Connected but no usable answer in time. Never read as "free": a slow health check must
    /// not look like "not running".
    Unresponsive,
}

impl std::fmt::Display for Probe {
    /// What was found there, for people.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Probe::Free => "nothing listens there",
            Probe::Pooltime => "a pooltime answers there",
            Probe::OldPool => "another account pool answers there",
            Probe::Other => "another server answers there",
            Probe::Unresponsive => "something listens there but gives no answer",
        })
    }
}

/// How long a health probe may take end to end.
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// `GET http://<addr>/health` and classify the answer.
pub async fn probe(addr: SocketAddr) -> Probe {
    probe_within(addr, PROBE_TIMEOUT).await
}

/// [`probe`] with an explicit overall timeout (tests shorten it).
pub async fn probe_within(addr: SocketAddr, timeout: Duration) -> Probe {
    let client = match reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeout.min(Duration::from_secs(1)))
        .timeout(timeout)
        .build()
    {
        Ok(c) => c,
        Err(_) => return Probe::Unresponsive,
    };
    let mut resp = match client.get(format!("http://{addr}/health")).send().await {
        Ok(r) => r,
        // Timeouts first: a connect timeout also reports `is_connect()`, but a listener too
        // busy to accept is the opposite of "nothing there".
        Err(e) if e.is_timeout() => return Probe::Unresponsive,
        Err(e) if e.is_connect() => return Probe::Free,
        Err(_) => return Probe::Unresponsive,
    };
    // A health body is tiny; refuse to buffer an arbitrary listener's output.
    let mut body = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                body.extend_from_slice(&chunk);
                if body.len() > 16 * 1024 {
                    return Probe::Other;
                }
            }
            Ok(None) => break,
            // Headers arrived but the body stalled or broke: still something we cannot read.
            Err(_) => return Probe::Unresponsive,
        }
    }
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return Probe::Other;
    };
    if v["service"] == "pooltime" {
        Probe::Pooltime
    } else if v.get("service").is_none() && v["status"] == "ok" && v["accounts"].is_number() {
        Probe::OldPool
    } else {
        Probe::Other
    }
}

/// Loopback address to probe for a configured bind address (a wildcard bind answers on loopback).
pub fn probe_addr(host: IpAddr, port: u16) -> SocketAddr {
    let ip = if host.is_unspecified() {
        match host {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(_) => IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        }
    } else {
        host
    };
    SocketAddr::new(ip, port)
}

/// Refuse to start when a pooltime already answers `/health` on the configured port. Anything
/// else on the port is left for `bind` to report as "address in use".
pub async fn preflight(cfg: &Config) -> Result<(), StartupError> {
    let addr = probe_addr(cfg.host, cfg.port);
    match probe(addr).await {
        Probe::Pooltime => Err(StartupError::AlreadyRunning { addr }),
        Probe::Free | Probe::OldPool | Probe::Other | Probe::Unresponsive => Ok(()),
    }
}

/// Refuse to serve accounts migrated from another pool while that pool still answers `/health` on
/// `old_port` (two pools refreshing one sign-in log each other out), unless the operator confirmed
/// it is stopped (`--old-pool-stopped`).
pub async fn check_old_pool(
    registry: &Registry,
    old_port: u16,
    old_pool_stopped: bool,
) -> Result<(), StartupError> {
    check_old_pool_within(registry, old_port, old_pool_stopped, PROBE_TIMEOUT).await
}

/// [`check_old_pool`] with an explicit probe timeout (tests shorten it).
pub async fn check_old_pool_within(
    registry: &Registry,
    old_port: u16,
    old_pool_stopped: bool,
    timeout: Duration,
) -> Result<(), StartupError> {
    if old_pool_stopped || !registry.list().iter().any(|m| m.imported) {
        return Ok(());
    }
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), old_port);
    match probe_within(addr, timeout).await {
        // An unresponsive listener may be an overloaded pool: err on the side of refusing.
        Probe::OldPool | Probe::Unresponsive => {
            Err(StartupError::OldPoolRunning { port: old_port })
        }
        Probe::Free | Probe::Pooltime | Probe::Other => Ok(()),
    }
}
