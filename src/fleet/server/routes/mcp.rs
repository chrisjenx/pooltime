//! The MCP sign-in broker's routes ([`crate::fleet::server::mcp`]):
//!
//! - `/fleet/v1/mcp/{profile}/{name}` (any method): the streamable-HTTP proxy Claude Code talks
//!   to. Machine tokens only; no protocol header (Claude Code sends none). The caller's
//!   `Authorization` is dropped and the broker's own access token sent upstream.
//! - `GET /fleet/v1/mcp-callback`: where the browser comes back after a sign-in (no token, no
//!   protocol header: a browser). Takes only a `state` it issued, once.
//! - `/fleet/v1/mcp-broker…`: list, start a sign-in, sign out (protocol header, machine or admin
//!   tokens).
//!
//! Bodies, tokens, codes and states are never logged.

use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use bytes::Bytes;
use serde::Deserialize;

use super::{authenticate, internal, json_body, ApiError, Shared};
use crate::fleet::proto::{McpBrokerList, McpLoginAnswer, McpLoginRequest};
use crate::fleet::server::auth::{Principal, Role};
use crate::fleet::server::mcp::{self, Broker, Callback, TokenError, CALLBACK_PATH};
use crate::fleet::server::FleetState;

/// A JSON-RPC request or batch; bigger ones are refused unread.
const PROXY_LIMIT: usize = 16 << 20;
/// How long the upstream may take to answer with headers (a stream then runs as long as it does).
const HEADERS_WAIT: Duration = Duration::from_secs(120);

/// Request headers passed upstream; everything else (the caller's `Authorization`, cookies,
/// `Host`, the fleet's own headers) stays here.
const FORWARD_REQUEST: &[&str] = &[
    "accept",
    "content-type",
    "mcp-session-id",
    "mcp-protocol-version",
    "last-event-id",
];
/// Response headers passed back. Never `content-length` / `transfer-encoding` (the body is
/// re-streamed) or `www-authenticate` (the caller's credential is the fleet token, not this).
const FORWARD_RESPONSE: &[&str] = &[
    "content-type",
    "mcp-session-id",
    "mcp-protocol-version",
    "cache-control",
];

/// Routes behind the protocol-version gate.
pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/fleet/v1/mcp-broker", get(list))
        .route(
            "/fleet/v1/mcp-broker/{profile}/{name}",
            axum::routing::delete(logout),
        )
        .route("/fleet/v1/mcp-broker/{profile}/{name}/login", post(login))
}

/// Routes reached without the protocol header: Claude Code's MCP client and a browser.
pub(super) fn open_routes() -> Router<Shared> {
    Router::new()
        .route(
            "/fleet/v1/mcp/{profile}/{name}",
            any(proxy).layer(axum::extract::DefaultBodyLimit::max(PROXY_LIMIT)),
        )
        .route(CALLBACK_PATH, get(callback))
}

fn broker(state: &FleetState) -> Result<&Broker, ApiError> {
    state.mcp.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "this fleet server has no MCP broker (update pooltime on it)",
        )
    })
}

/// A machine or an admin: who may sign the broker in or out.
fn machine_or_admin(state: &FleetState, headers: &HeaderMap) -> Result<Principal, ApiError> {
    let p = authenticate(state, headers)?;
    if matches!(p.role, Role::Machine | Role::Admin) {
        Ok(p)
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "this needs a machine or admin token",
        ))
    }
}

/// The server's public URL, where the browser comes back to.
fn public_base(state: &FleetState) -> Result<String, ApiError> {
    state
        .settings
        .join
        .as_ref()
        .map(|j| j.current().0)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "this fleet server doesn't know its public URL: set it with `pooltime server join-url URL --trust system`",
            )
        })
}

#[derive(Deserialize)]
struct ListQuery {
    profile: Option<String>,
}

/// `GET /fleet/v1/mcp-broker[?profile=ID]`: the brokered servers and their state, no tokens.
async fn list(
    State(state): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Result<Json<McpBrokerList>, ApiError> {
    authenticate(&state, &headers)?;
    let store = broker(&state)?.store.clone();
    let servers = tokio::task::spawn_blocking(move || store.list(q.profile.as_deref()))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    Ok(Json(McpBrokerList { servers }))
}

/// `POST /fleet/v1/mcp-broker/{profile}/{name}/login`: discover, register and answer the link
/// to open. Admins: any name and URL; machines: an existing name, at its URL, again. Nothing is stored for the server itself until the callback succeeds.
async fn login(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((profile, name)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<McpLoginAnswer>, ApiError> {
    let p = machine_or_admin(&state, &headers)?;
    let b = broker(&state)?;
    let req: McpLoginRequest = json_body(&body, r#"{"url": "https://…"}"#)?;
    // Pointing a signed-in name at another server is an admin's call: a machine may only sign
    // the same server in again.
    let (store, pr, n) = (b.store.clone(), profile.clone(), name.clone());
    let existing = tokio::task::spawn_blocking(move || store.grant(&pr, &n))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    // What machines run and where their MCP traffic goes is the owner's call: a machine token
    // may only sign an existing name in again at the same URL (after `needs_login`). A new name,
    // or another URL, takes an admin token or `pooltime server mcp login` on the server.
    if p.role != Role::Admin {
        let refused = match &existing {
            None => Some(format!("{name} isn't brokered yet: add it on the fleet server (pooltime server mcp login {name} --url URL) or with an admin token")),
            Some(g) if !mcp::same_url(&g.url, &req.url) => Some(format!("{name} is signed in to another URL: only an admin (or pooltime server mcp login on the server) may change it")),
            Some(_) => None,
        };
        if let Some(why) = refused {
            return Err(ApiError::new(StatusCode::FORBIDDEN, why));
        }
    }
    let redirect = mcp::redirect_uri(&public_base(&state)?);
    let (authorize_url, expires_ms) = mcp::start_login(b, &profile, &name, &req, &redirect)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    tracing::info!(by = %p.name, profile = %profile, server = %name, "mcp broker: sign-in started");
    Ok(Json(McpLoginAnswer {
        authorize_url,
        expires_ms,
    }))
}

/// `DELETE /fleet/v1/mcp-broker/{profile}/{name}`: forget the sign-in (admins only: otherwise a
/// machine could sign a name out and in again at another URL). Machines take the broker's entry
/// out within a minute.
async fn logout(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((profile, name)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let p = super::authorize(&state, &headers, Role::Admin)?;
    let store = broker(&state)?.store.clone();
    let (pr, n) = (profile.clone(), name.clone());
    let gone = tokio::task::spawn_blocking(move || store.remove(&pr, &n))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    if !gone {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no sign-in for {name} in {profile}"),
        ));
    }
    tracing::info!(by = %p.name, profile = %profile, server = %name, "mcp broker: signed out");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct CallbackQuery {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

/// `GET /fleet/v1/mcp-callback?code=…&state=…`: finish a sign-in.
async fn callback(State(state): State<Shared>, Query(q): Query<CallbackQuery>) -> Response {
    let Some(b) = state.mcp.as_ref() else {
        return page(
            StatusCode::NOT_FOUND,
            "This fleet server has no MCP broker.",
        );
    };
    let Some(st) = q.state.filter(|s| !s.is_empty()) else {
        return page(
            StatusCode::BAD_REQUEST,
            "This link carries no sign-in state.",
        );
    };
    match mcp::finish_login(b, &st, q.code.as_deref(), q.error.as_deref()).await
    {
        Callback::SignedIn { profile, name } => page(
            StatusCode::OK,
            &format!(
                "Signed in to {} for {}. Every machine using the broker has it within a minute; you can close this tab.",
                escape(&name),
                escape(&profile)
            ),
        ),
        Callback::UnknownState => page(
            StatusCode::BAD_REQUEST,
            "This sign-in link is unknown, already used or expired: start the sign-in again.",
        ),
        Callback::Failed(why) => page(
            StatusCode::BAD_GATEWAY,
            &format!("The sign-in failed: {}. Start it again.", escape(&why)),
        ),
    }
}

fn page(status: StatusCode, msg: &str) -> Response {
    let mut r = (
        status,
        format!(
            "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>pooltime MCP sign-in</title><p>{msg}</p>"
        ),
    )
        .into_response();
    let h = r.headers_mut();
    h.insert(
        "content-type",
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    r
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The proxy. A refused access token is refreshed once and the request sent again (its body
/// is held for that: JSON-RPC messages are small).
async fn proxy(
    State(state): State<Shared>,
    Path((profile, name)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let p = authenticate(&state, &headers)?;
    if p.role != Role::Machine {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "brokered MCP servers take machine tokens",
        ));
    }
    let b = broker(&state)?;
    let store = b.store.clone();
    let (pr, n) = (profile.clone(), name.clone());
    let url = tokio::task::spawn_blocking(move || store.grant(&pr, &n))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?
        .map(|g| g.url)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                format!("{name} is not signed in on the fleet server for {profile}"),
            )
        })?;
    let net = b.net_for(&url);
    let (http, mut target) = net
        .to(&url)
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, format!("{name}: {e:#}")))?;
    if let Some(q) = uri.query().filter(|q| !q.is_empty()) {
        let joined = match target.query() {
            Some(t) if !t.is_empty() => format!("{t}&{q}"),
            _ => q.to_owned(),
        };
        target.set_query(Some(&joined));
    }
    let send = |token: String| {
        let mut rb = http
            .request(method.clone(), target.clone())
            .bearer_auth(token);
        for h in FORWARD_REQUEST {
            for v in headers.get_all(*h) {
                rb = rb.header(*h, v);
            }
        }
        if !body.is_empty() {
            rb = rb.body(body.clone());
        }
        async move {
            match tokio::time::timeout(HEADERS_WAIT, rb.send()).await {
                Ok(Ok(r)) => Ok(r),
                Ok(Err(e)) => Err(if e.is_connect() {
                    "could not connect"
                } else {
                    "the connection failed"
                }),
                Err(_) => Err("no answer in time"),
            }
        }
    };
    let token = b
        .access_token(&profile, &name, None)
        .await
        .map_err(|e| token_error(&name, e))?;
    let mut resp = send(token.clone())
        .await
        .map_err(|why| upstream_down(&profile, &name, why))?;
    if resp.status() == StatusCode::UNAUTHORIZED {
        drop(resp);
        let fresh = b
            .access_token(&profile, &name, Some(&token))
            .await
            .map_err(|e| token_error(&name, e))?;
        resp = send(fresh)
            .await
            .map_err(|why| upstream_down(&profile, &name, why))?;
        if resp.status() == StatusCode::UNAUTHORIZED {
            tracing::warn!(profile = %profile, server = %name, "mcp broker: upstream refused a fresh token");
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("{name} refused the fleet server's sign-in: sign in again (pooltime server mcp login {name})"),
            ));
        }
    }
    let mut out = Response::builder().status(resp.status());
    for h in FORWARD_RESPONSE {
        for v in resp.headers().get_all(*h) {
            out = out.header(*h, v);
        }
    }
    // A reverse proxy in front of the fleet server must not hold an SSE stream back.
    out = out.header("x-accel-buffering", "no");
    out.body(Body::from_stream(resp.bytes_stream()))
        .map_err(|e| internal(e.into()))
}

fn token_error(name: &str, e: TokenError) -> ApiError {
    match e {
        TokenError::Unknown => ApiError::new(
            StatusCode::NOT_FOUND,
            format!("{name} is not signed in on the fleet server"),
        ),
        TokenError::NeedsLogin => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{name}'s sign-in on the fleet server has ended: sign in again (pooltime server mcp login {name})"),
        ),
        TokenError::Failed(why) => ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!("{name}: the fleet server could not refresh its sign-in ({why})"),
        ),
    }
}

fn upstream_down(profile: &str, name: &str, why: &str) -> ApiError {
    tracing::warn!(profile = %profile, server = %name, error = %why, "mcp broker: upstream unreachable");
    ApiError::new(StatusCode::BAD_GATEWAY, format!("{name}: {why}"))
}
