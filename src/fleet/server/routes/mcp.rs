//! The MCP sign-in broker's routes ([`crate::fleet::server::mcp`]):
//!
//! - `/fleet/v1/mcp/{profile}/{name}` (any method): the streamable-HTTP proxy Claude Code talks
//!   to. Machine tokens only; no protocol header (Claude Code sends none). The caller's
//!   `Authorization` is dropped and the broker's own access token sent upstream.
//!   `/fleet/v1/mcp/{profile}/{name}/repo/{repo}` is the same for a sign-in bound to one repo.
//! - `/fleet/v1/pool-mcp`: the pool's own MCP (`pool_health`, …), when this server runs inside
//!   the pool, called in-process with the pool's MCP token. Machine tokens only, and only the
//!   tools [`pool_tool_allowed`] lets through (`tools/list` filtered, `tools/call` refused).
//! - `GET /fleet/v1/mcp-callback`: where the browser comes back after a sign-in (no token, no
//!   protocol header: a browser). Takes only a `state` it issued, once.
//! - `/fleet/v1/mcp-broker…`: list, start a sign-in, sign out, adopt a machine's own sign-in,
//!   finish a sign-in whose browser came back to a machine's localhost (protocol header, machine
//!   or admin tokens).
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
use crate::fleet::proto::{
    McpAdoptAnswer, McpAdoptRequest, McpBrokerList, McpFinishAnswer, McpFinishRequest,
    McpLoginAnswer, McpLoginRequest, POOL_MCP_PATH,
};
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
        .route("/fleet/v1/mcp-broker/finish", post(finish))
        .route(
            "/fleet/v1/mcp-broker/{profile}/{name}",
            axum::routing::delete(logout),
        )
        .route("/fleet/v1/mcp-broker/{profile}/{name}/login", post(login))
        .route("/fleet/v1/mcp-broker/{profile}/{name}/adopt", post(adopt))
        .route(
            "/fleet/v1/mcp-broker/{profile}/{name}/adopt-check",
            post(adopt_check),
        )
}

/// Routes reached without the protocol header: Claude Code's MCP client and a browser.
pub(super) fn open_routes() -> Router<Shared> {
    Router::new()
        .route(
            "/fleet/v1/mcp/{profile}/{name}",
            any(proxy).layer(axum::extract::DefaultBodyLimit::max(PROXY_LIMIT)),
        )
        .route(
            "/fleet/v1/mcp/{profile}/{name}/repo/{repo}",
            any(proxy_repo).layer(axum::extract::DefaultBodyLimit::max(PROXY_LIMIT)),
        )
        .route(
            POOL_MCP_PATH,
            any(pool_mcp).layer(axum::extract::DefaultBodyLimit::max(PROXY_LIMIT)),
        )
        .route(CALLBACK_PATH, get(callback))
        .merge(super::fleet_mcp::routes())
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
    /// `1`: repo-bound sign-ins too (an older agent, which doesn't ask, would write them for
    /// every repo).
    repos: Option<String>,
}

/// Whether machines can use the pool's MCP here, and why not.
fn pool_mcp_state(state: &FleetState) -> (bool, Option<String>) {
    match state.pool.get() {
        None => (false, Some("the fleet server runs no pool (a standalone `pooltime server run`): run it inside the pool (`pooltime serve` with [fleet] enabled)".into())),
        Some(p) if p.mcp_key.is_none() => (false, Some("turned off on the fleet server ([fleet] pool_mcp = false)".into())),
        Some(_) => (true, None),
    }
}

/// `GET /fleet/v1/mcp-broker[?profile=ID][&repos=1]`: the brokered servers and their state, no
/// tokens, and whether the pool's MCP is offered.
async fn list(
    State(state): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Result<Json<McpBrokerList>, ApiError> {
    authenticate(&state, &headers)?;
    let store = broker(&state)?.store.clone();
    let repos = q.repos.as_deref() == Some("1");
    let servers = tokio::task::spawn_blocking(move || store.list(q.profile.as_deref(), repos))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    let (pool_mcp, pool_mcp_off) = pool_mcp_state(&state);
    Ok(Json(McpBrokerList {
        servers,
        pool_mcp,
        pool_mcp_off,
        local_callbacks: true,
    }))
}

#[derive(Deserialize)]
struct RepoQuery {
    repo: Option<String>,
}

/// A repo key from a request: `""` for none, else a valid one.
fn repo_of(repo: Option<&str>) -> Result<String, ApiError> {
    match repo.filter(|r| !r.is_empty()) {
        None => Ok(String::new()),
        Some(r) if mcp::valid_repo_key(r) => Ok(r.to_owned()),
        Some(_) => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "not a repo key (git__host__owner__repo)",
        )),
    }
}

/// ` (repo KEY)` for messages about a repo-bound sign-in.
fn at_repo(repo: &str) -> String {
    if repo.is_empty() {
        String::new()
    } else {
        format!(" (repo {repo})")
    }
}

/// Whether `machine` may add names of `profile` to the broker: `(named, signs_in)`, named with
/// `pooltime server mcp allow-adopt` for the profile, or the machine the owner signs in on
/// (`pooltime server secret allow-adopt`) for a profile it reports serving. Never the work
/// profile (the caller checks [`refused_profile`]).
async fn machine_may_add(
    state: &FleetState,
    b: &Broker,
    machine: &str,
    profile: &str,
) -> Result<(bool, bool), ApiError> {
    let serves = state
        .reported_profiles(machine)
        .iter()
        .any(|x| x == profile);
    let (store, n, pr) = (b.store.clone(), machine.to_owned(), profile.to_owned());
    let sync = state.sync.clone();
    tokio::task::spawn_blocking(move || -> anyhow::Result<(bool, bool)> {
        let named = store.may_adopt(&n, &pr)?;
        let signs_in = serves && sync.is_some_and(|s| s.may_adopt_secrets(&n).unwrap_or(false));
        Ok((named, signs_in))
    })
    .await
    .map_err(|e| internal(e.into()))?
    .map_err(internal)
}

/// A work profile, whose sign-ins belong to another account: no machine adds to it.
fn refused_profile(state: &FleetState, profile: &str) -> bool {
    profile == mcp::WORK_PROFILE
        || state
            .settings
            .adopt_refused_profiles
            .iter()
            .any(|x| x == profile)
}

/// `POST /fleet/v1/mcp-broker/{profile}/{name}/login`: discover, register and answer the link
/// to open. Admins: any name and URL. Machines: an existing name, at its URL, again; and a new
/// name when the owner lets that machine add names of the profile (the same grant `adopt`
/// takes: a machine that may hand the broker its own sign-in to a new server may as well sign
/// the broker in to it), never at a private address; nothing in the work profile, as `adopt`. Nothing is stored
/// for the server itself until the callback succeeds.
async fn login(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((profile, name)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<McpLoginAnswer>, ApiError> {
    let p = machine_or_admin(&state, &headers)?;
    let b = broker(&state)?;
    let req: McpLoginRequest = json_body(&body, r#"{"url": "https://…"}"#)?;
    let repo = repo_of(req.repo.as_deref())?;
    // Pointing a signed-in name at another server is an admin's call: a machine may only sign
    // the same server in again.
    let (store, pr, n, r) = (b.store.clone(), profile.clone(), name.clone(), repo.clone());
    let existing = tokio::task::spawn_blocking(move || store.grant_at(&pr, &n, &r))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    // What machines run and where their MCP traffic goes is the owner's call: a machine token
    // may sign an existing name in again at the same URL (after `needs_login`), and add a new
    // name only with the owner's grant to add names (`allow-adopt`). Another URL takes an admin
    // token or `pooltime server mcp login` on the server.
    if p.role != Role::Admin {
        let at = at_repo(&repo);
        let refused = match &existing {
            // Its sign-ins are another account's: not one a machine makes, a new name or again.
            _ if refused_profile(&state, &profile) => Some(format!(
                "{profile}: a work profile's servers are signed in on the fleet server only (pooltime server mcp login {name})"
            )),
            None => {
                let (named, signs_in) = machine_may_add(&state, b, &p.name, &profile).await?;
                let private = mcp::check_url(&req.url)
                    .map(|u| mcp::private_target(&u))
                    .unwrap_or(false);
                if !(named || signs_in) {
                    Some(format!("{name}{at} isn't brokered yet: add it on the fleet server (pooltime server mcp login {name} --url URL), or let this machine add names there once (pooltime server secret allow-adopt {}, or server mcp allow-adopt {} --profile {profile})", p.name, p.name))
                } else if private && !b.machines_reach_private() {
                    Some(format!("{name}: a server on the fleet server's own machine or a private address is added by an admin only"))
                } else {
                    None
                }
            }
            Some(g) if !mcp::same_url(&g.url, &req.url) => Some(format!("{name}{at} is signed in to another URL: only an admin (or pooltime server mcp login on the server) may change it")),
            Some(_) => None,
        };
        if let Some(why) = refused {
            return Err(ApiError::new(StatusCode::FORBIDDEN, why));
        }
    }
    // A localhost callback comes back to the machine with the browser, not to this server.
    let redirect = match req.callback_port {
        Some(port) => mcp::local_redirect_uri(port),
        None => mcp::redirect_uri(&public_base(&state)?),
    };
    // The URL the decision above was made on: the sign-in replaces only that.
    let replaces_url = existing.map(|g| g.url);
    let (authorize_url, expires_ms) =
        mcp::start_login(b, &profile, &name, &req, &redirect, replaces_url)
            .await
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    tracing::info!(by = %p.name, profile = %profile, server = %name, repo = %repo, local = req.callback_port.is_some(), "mcp broker: sign-in started");
    Ok(Json(McpLoginAnswer {
        authorize_url,
        expires_ms,
        redirect_uri: Some(redirect),
    }))
}

/// `POST /fleet/v1/mcp-broker/finish`: finish a sign-in whose browser came back to a machine's
/// localhost (`pooltime agent mcp login`, which caught it, or `agent mcp finish URL`). The
/// `state` is the capability, as on the public callback (issued once, one-shot, expiring); the
/// caller must still hold a machine or admin token. Runs as its own task, so a machine that
/// stops waiting never stops it between the code exchange and the save. The body holds the
/// code: never logged.
async fn finish(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<McpFinishAnswer>, ApiError> {
    let p = machine_or_admin(&state, &headers)?;
    let b = broker(&state)?.clone();
    let req: McpFinishRequest = json_body(&body, r#"{"state": "…", "code": "…"}"#)?;
    if req.state.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "no sign-in state: relay the address the browser came back to",
        ));
    }
    let done = tokio::spawn(async move {
        mcp::finish_login(&b, &req.state, req.code.as_deref(), req.error.as_deref()).await
    })
    .await
    .map_err(|e| internal(anyhow::anyhow!("the sign-in task failed: {e}")))?;
    Ok(Json(match done {
        Callback::SignedIn {
            profile,
            name,
            repo,
        } => {
            tracing::info!(by = %p.name, profile = %profile, server = %name, "mcp broker: a localhost sign-in was relayed");
            McpFinishAnswer {
                outcome: "signed-in".into(),
                profile: Some(profile),
                name: Some(name),
                repo: Some(repo).filter(|r| !r.is_empty()),
                error: None,
            }
        }
        Callback::UnknownState => McpFinishAnswer {
            outcome: "unknown-state".into(),
            ..Default::default()
        },
        Callback::Failed(why) => McpFinishAnswer {
            outcome: "failed".into(),
            error: Some(why),
            ..Default::default()
        },
    }))
}

/// `DELETE /fleet/v1/mcp-broker/{profile}/{name}[?repo=KEY]`: forget the sign-in (admins only:
/// otherwise a machine could sign a name out and in again at another URL). Machines take the
/// broker's entry out within a minute.
async fn logout(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((profile, name)): Path<(String, String)>,
    Query(q): Query<RepoQuery>,
) -> Result<StatusCode, ApiError> {
    let p = super::authorize(&state, &headers, Role::Admin)?;
    let repo = repo_of(q.repo.as_deref())?;
    let store = broker(&state)?.store.clone();
    let (pr, n, r) = (profile.clone(), name.clone(), repo.clone());
    let gone = tokio::task::spawn_blocking(move || store.remove_at(&pr, &n, &r))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    if !gone {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no sign-in for {name}{} in {profile}", at_repo(&repo)),
        ));
    }
    tracing::info!(by = %p.name, profile = %profile, server = %name, repo = %repo, "mcp broker: signed out");
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /fleet/v1/mcp-broker/{profile}/{name}/adopt`: take a sign-in Claude Code made on a
/// machine (`pooltime agent mcp adopt`), refresh it once and broker it. Adding a name is the
/// owner's call, as for `login`: an admin token, a machine the owner allowed on the server
/// (`pooltime server mcp allow-adopt MACHINE`), or the machine the owner named as where it
/// signs in (`pooltime server secret allow-adopt MACHINE`, which publishes its command-line
/// sign-ins too), for the profiles it reports serving: so a new plugin's server signed in to
/// there moves with no step on the server. No machine adopts into the work profile.
/// Any machine may hand over a sign-in for a name
/// already brokered at the same URL (the same right `login` gives it). Pointing a name at
/// another URL stays an admin's. The body holds tokens: never logged.
async fn adopt(
    state: State<Shared>,
    headers: HeaderMap,
    path: Path<(String, String)>,
    body: Bytes,
) -> Response {
    let mut r = adopt_inner(state, headers, path, body)
        .await
        .into_response();
    r.headers_mut().insert(
        crate::fleet::proto::ADOPT_ANSWER_HEADER,
        HeaderValue::from_static("424"),
    );
    r
}

/// `POST /fleet/v1/mcp-broker/{profile}/{name}/adopt-check`: whether the broker took a sign-in
/// from a machine, by its refresh token's hash: so a machine holding a copy whose hand-over got
/// no answer knows, before it puts the copy back, whether it is used up. Hands nothing over.
async fn adopt_check(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((profile, name)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<McpAdoptAnswer>, ApiError> {
    machine_or_admin(&state, &headers)?;
    let b = broker(&state)?;
    let req: crate::fleet::proto::McpAdoptCheck =
        json_body(&body, r#"{"token_hash": "<sha-256 hex>"}"#)?;
    let repo = req.repo.unwrap_or_default();
    match mcp::adopted_before(b, &profile, &name, &repo, &req.token_hash).await {
        Ok(taken) => Ok(Json(McpAdoptAnswer {
            outcome: if taken { "adopted-before" } else { "not-taken" }.into(),
        })),
        Err(mcp::AdoptError::Invalid(e)) => Err(ApiError::new(StatusCode::BAD_REQUEST, e)),
        Err(e) => Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            e.to_string(),
        )),
    }
}

async fn adopt_inner(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((profile, name)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<McpAdoptAnswer>, ApiError> {
    let p = machine_or_admin(&state, &headers)?;
    let b = broker(&state)?;
    let req: McpAdoptRequest = json_body(
        &body,
        r#"{"url": "https://…", "client_id": "…", "refresh_token": "…"}"#,
    )?;
    let admin = p.role == Role::Admin;
    // A work profile's sign-ins belong to another account: never a machine's to hand over.
    if !admin && refused_profile(&state, &profile) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("{profile}: a work profile's sign-ins are never adopted from a machine"),
        ));
    }
    // The sign-in machine's grant covers only the profiles it serves itself (as it reports
    // them), so it never adds names to another account's profile.
    let (allowed, sign_in_machine) = if admin {
        (true, false)
    } else {
        machine_may_add(&state, b, &p.name, &profile).await?
    };
    let may_add = allowed || sign_in_machine;
    let by_grant = sign_in_machine && !allowed;
    let who = mcp::Adopter {
        name: p.name.clone(),
        may_add,
        may_repoint: admin,
        may_reach_private: admin || b.machines_reach_private(),
    };
    // Its own task: a machine that stops waiting must not stop it between the refresh (which
    // used the machine's sign-in up) and the save of the new tokens.
    let (machine, prof, srv) = (p.name.clone(), profile.clone(), name.clone());
    let b = b.clone();
    let done = tokio::spawn(async move { mcp::adopt(&b, &profile, &name, &req, &who).await }).await;
    let done = done.map_err(|e| internal(anyhow::anyhow!("the adopt task failed: {e}")))?;
    match done {
        Ok(a) => {
            if by_grant && a == mcp::Adopted::Taken {
                tracing::info!(by = %machine, profile = %prof, server = %srv,
                    "mcp broker: adopted from the sign-in machine (server secret allow-adopt)");
            }
            Ok(Json(McpAdoptAnswer {
                outcome: match a {
                    mcp::Adopted::Taken => "adopted",
                    mcp::Adopted::TakenBefore => "adopted-before",
                    mcp::Adopted::Already => "already",
                }
                .into(),
            }))
        }
        Err(e) => {
            let status = match &e {
                mcp::AdoptError::Forbidden(_) => StatusCode::FORBIDDEN,
                mcp::AdoptError::Invalid(_) => StatusCode::BAD_REQUEST,
                mcp::AdoptError::Refused(_) => StatusCode::UNPROCESSABLE_ENTITY,
                // Not a 5xx: a machine takes any 5xx (a proxy's, a crash's) as no answer and
                // keeps the sign-in held; this one is an answer, the sign-in wasn't used.
                mcp::AdoptError::Failed(_) => StatusCode::FAILED_DEPENDENCY,
                mcp::AdoptError::Lost(_) => StatusCode::CONFLICT,
            };
            Err(ApiError::new(status, e.to_string()))
        }
    }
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
    // As its own task, like [`finish`]: a browser that goes away (the phone locks) doesn't stop it
    // between the code exchange and the save.
    let b = b.clone();
    let done = tokio::spawn(async move {
        mcp::finish_login(&b, &st, q.code.as_deref(), q.error.as_deref()).await
    });
    let Ok(done) = done.await else {
        return page(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The sign-in failed: the server could not finish it. Start it again.",
        );
    };
    match done {
        Callback::SignedIn {
            profile,
            name,
            repo,
        } => page(
            StatusCode::OK,
            &format!(
                "Signed in to {}{} for {}. Every machine using the broker has it within a minute; you can close this tab.",
                escape(&name),
                escape(&at_repo(&repo)),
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

/// The proxy for a sign-in every repo uses.
async fn proxy(
    State(state): State<Shared>,
    Path((profile, name)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    proxy_to(
        state,
        (profile, name, String::new()),
        method,
        uri,
        headers,
        body,
    )
    .await
}

/// The proxy for a sign-in bound to one repo.
async fn proxy_repo(
    State(state): State<Shared>,
    Path((profile, name, repo)): Path<(String, String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    // Checked after the token, so an unauthenticated caller learns nothing.
    authenticate(&state, &headers)?;
    if !mcp::valid_repo_key(&repo) {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "not a repo key"));
    }
    proxy_to(state, (profile, name, repo), method, uri, headers, body).await
}

/// A machine token, or why not.
pub(super) fn machine(
    state: &FleetState,
    headers: &HeaderMap,
    what: &str,
) -> Result<Principal, ApiError> {
    let p = authenticate(state, headers)?;
    if p.role != Role::Machine {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("{what} take machine tokens"),
        ));
    }
    Ok(p)
}

/// The proxy. A refused access token is refreshed once and the request sent again (its body
/// is held for that: JSON-RPC messages are small).
async fn proxy_to(
    state: Shared,
    k: mcp::Key,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    machine(&state, &headers, "brokered MCP servers")?;
    let (profile, name) = (k.0.clone(), k.1.clone());
    let b = broker(&state)?;
    let store = b.store.clone();
    let kk = k.clone();
    let url = tokio::task::spawn_blocking(move || store.grant_at(&kk.0, &kk.1, &kk.2))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?
        .map(|g| g.url)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                format!(
                    "{name}{} is not signed in on the fleet server for {profile}",
                    at_repo(&k.2)
                ),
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
        .access_token_at(&k, None)
        .await
        .map_err(|e| token_error(&name, e))?;
    let mut resp = send(token.clone())
        .await
        .map_err(|why| upstream_down(&profile, &name, why))?;
    if resp.status() == StatusCode::UNAUTHORIZED {
        drop(resp);
        let fresh = b
            .access_token_at(&k, Some(&token))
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
    out = out.header(crate::fleet::proto::MCP_UPSTREAM_HEADER, "1");
    out.body(Body::from_stream(resp.bytes_stream()))
        .map_err(|e| internal(e.into()))
}

/// `/fleet/v1/pool-mcp`: a machine's call to the pool's own MCP, made in-process on the pool's
/// router with its MCP token (never the management key) and the `Host` its guard expects. Only
/// the MCP request headers go in and only the MCP response headers come back.
/// The pool's read-only MCP tools: what machines reach by default (`[fleet] pool_mcp = "read"`).
/// `usage_by_project` and `recent_errors` show every machine's projects and failed requests:
/// fine within one owner's fleet, and documented.
pub const POOL_MCP_READ: &[&str] = &[
    "pool_health",
    "pool_usage",
    "usage_by_project",
    "recent_errors",
    "explain_request",
    "explain_routing",
];

/// Whether machines may call the pool's MCP tool `name` (`full`: `[fleet] pool_mcp = "full"`).
/// An allow-list, so a tool added later stays off until it is put here. `start_relogin` never:
/// its sign-in comes back to the pool host's loopback, which no machine's browser reaches.
pub fn pool_tool_allowed(name: &str, full: bool) -> bool {
    POOL_MCP_READ.contains(&name) || (full && name == "set_weight")
}

/// A JSON-RPC error answer for a pool tool machines may not call.
fn pool_tool_refused(id: serde_json::Value, name: &str) -> Response {
    let message = if name == "start_relogin" {
        format!("{name} isn't available through the fleet server: its sign-in comes back to the pool's own machine; run it there")
    } else {
        format!("{name} isn't available through the fleet server ([fleet] pool_mcp on the pool)")
    };
    Json(serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": -32602, "message": message},
    }))
    .into_response()
}

/// `tools/list`'s answer with only the tools machines may call.
fn filter_pool_tools(body: &[u8], full: bool) -> Option<Vec<u8>> {
    let mut v: serde_json::Value = serde_json::from_slice(body).ok()?;
    let tools = v.get_mut("result")?.get_mut("tools")?.as_array_mut()?;
    tools.retain(|t| {
        t.get("name")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|n| pool_tool_allowed(n, full))
    });
    serde_json::to_vec(&v).ok()
}

/// The largest `tools/list` answer filtered (the pool's is a few KiB).
const POOL_LIST_LIMIT: usize = 1 << 20;

async fn pool_mcp(
    State(state): State<Shared>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    machine(&state, &headers, "the pool's MCP")?;
    let (ok, why) = pool_mcp_state(&state);
    let pool = state.pool.get().filter(|_| ok).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no pool MCP here: {}", why.unwrap_or_default()),
        )
    })?;
    let key = pool.mcp_key.as_deref().unwrap_or_default();
    // The pool's MCP is one JSON-RPC message per POST. The message as parsed here is what is
    // passed on, so the pool sees the very tool name checked; anything that isn't one JSON
    // object goes on unparsed for the pool to refuse.
    let mut list = false;
    let body = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(serde_json::Value::Object(m)) => {
            let method = m.get("method").and_then(serde_json::Value::as_str);
            if method == Some("tools/call") {
                let name = m
                    .get("params")
                    .and_then(|p| p.get("name"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if !pool_tool_allowed(name, pool.mcp_full) {
                    let id = m.get("id").cloned().unwrap_or(serde_json::Value::Null);
                    return Ok(pool_tool_refused(id, name));
                }
            }
            list = method == Some("tools/list");
            Bytes::from(serde_json::to_vec(&m).map_err(|e| internal(e.into()))?)
        }
        Ok(serde_json::Value::Array(_)) => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "one JSON-RPC message per request",
            ))
        }
        _ => body,
    };
    let bad = |_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "bad pool address or key");
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri("/mcp")
        .header(
            axum::http::header::HOST,
            HeaderValue::from_str(&pool.host).map_err(bad)?,
        )
        .header(
            axum::http::header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {key}")).map_err(bad)?,
        );
    for h in FORWARD_REQUEST {
        for v in headers.get_all(*h) {
            req = req.header(*h, v);
        }
    }
    let req = req.body(Body::from(body)).map_err(|e| internal(e.into()))?;
    use tower::ServiceExt;
    let resp = pool.router.clone().oneshot(req).await.into_response();
    let mut out = Response::builder().status(resp.status());
    for h in FORWARD_RESPONSE {
        for v in resp.headers().get_all(*h) {
            out = out.header(*h, v);
        }
    }
    if list && resp.status() == StatusCode::OK {
        let full = pool.mcp_full;
        let bytes = axum::body::to_bytes(resp.into_body(), POOL_LIST_LIMIT)
            .await
            .map_err(|_| {
                ApiError::new(StatusCode::BAD_GATEWAY, "the pool's tool list is too big")
            })?;
        let filtered = filter_pool_tools(&bytes, full).ok_or_else(|| {
            ApiError::new(StatusCode::BAD_GATEWAY, "the pool's tool list didn't parse")
        })?;
        return out
            .body(Body::from(filtered))
            .map_err(|e| internal(e.into()));
    }
    out.body(resp.into_body()).map_err(|e| internal(e.into()))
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

#[cfg(test)]
mod pool_tool_tests {
    use super::*;

    #[test]
    fn machines_get_the_read_only_tools_and_full_adds_only_set_weight() {
        for t in POOL_MCP_READ {
            assert!(pool_tool_allowed(t, false), "{t}");
        }
        assert!(!pool_tool_allowed("set_weight", false));
        assert!(pool_tool_allowed("set_weight", true));
        for full in [false, true] {
            assert!(!pool_tool_allowed("start_relogin", full));
            assert!(!pool_tool_allowed("a_tool_added_later", full));
            assert!(!pool_tool_allowed("", full));
        }
        let list = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"tools": [
            {"name": "pool_health"}, {"name": "set_weight"}, {"name": "start_relogin"}, {"x": 1}
        ]}});
        let names = |full| {
            let v: serde_json::Value = serde_json::from_slice(
                &filter_pool_tools(list.to_string().as_bytes(), full).unwrap(),
            )
            .unwrap();
            v["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(false), ["pool_health"]);
        assert_eq!(names(true), ["pool_health", "set_weight"]);
    }
}
