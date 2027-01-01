//! The management API (`/api/v1/*`): the one layer the dashboard, the CLI and MCP all call.
//!
//! # Auth
//! Reads (`GET`) need nothing beyond the Host/Origin guard (spec §16); every mutation needs the
//! management key as `Authorization: Bearer <key>` or the dashboard session cookie. The key is 32
//! random bytes in hex at `run/mgmt.key` (0600, [`ensure_mgmt_key`]). `POST /api/v1/session`
//! exchanges the key (or a one-time code from `POST /api/v1/session/code`, see
//! [`super::unlock`]) for the cookie `pooltime_mgmt`, whose value is **not** the key but a token
//! derived from it ([`session_token`], SHA-256 over a fixed label and the key), so the cookie jar
//! never holds the key itself. Cookie: `HttpOnly; SameSite=Strict; Path=/`, no `Secure` (plain
//! http on localhost), `Max-Age` 30 days ([`SESSION_MAX_AGE_SECS`]), so a bookmarked dashboard stays
//! managing across browser restarts; `pooltime open` renews it. There is no CORS: a foreign page cannot
//! read a response, and the Host/Origin guard refuses it before auth is even consulted.
//!
//! Wherever the key is accepted, the pool's remote admin key ([`crate::remote_admin`]) is too,
//! when remote admin is on and the caller's address is in its `allow_from` ([`admin`]); it
//! also passes the Host guard under any `Host` when no `Origin` is sent. A one-time code it
//! mints opens a *remote* session, whose token is bound to the current remote key and which
//! counts only from an allowed source: rotating or disabling remote admin ends it. This
//! machine's own key and sessions count from loopback (or in-process); from another machine
//! (a non-browser client can send any `Host`) only where `allow_from` admits it.
//! `GET /api/v1/session` says whether the caller may manage (the CLI asks before prompting).
//!
//! The debugging views (`/requests`, `/timeline`, `/stats`, `/debug`) live in
//! [`super::journal_api`], client keys (`/keys`) in `keys`, the weekly burn (`/analytics/burn`) and usage by project
//! (`/analytics/projects`) in [`super::analytics_api`]; all need the key for reads too.
//!
//! # Errors
//! Same envelope as the inference side, `{"type":"error","error":{"type","message"}}`, so
//! clients read `.error.message` everywhere. Status words are spec §4's, one per account in
//! severity order (`needs_login | billing | access_denied | erroring | rate_limited | expiring |
//! ready`); see [`crate::health::states`]. `expiring` carries its expiry in `until`, `erroring`
//! its `class` and `count`; `counts` holds the dashboard banner's numbers and
//! `expiry_warn_secs` the warn window behind them.
//!
//! [`build_status`] is a pure function of [`StatusInputs`] and a clock, which is what makes the
//! status shape snapshot-testable; [`gather`] does the I/O. The HTTP handler adds `network`
//! (`dns_down`: upstream hosts whose DNS lookups have failed for 10 minutes). For authorized requests (bearer or session cookie) the HTTP
//! handler adds `profiles` (connected Claude Code profiles from `config.toml`; `null` if the file
//! is unreadable) and `storage` (data dir, database and log bytes) for the Settings view. With `POOLTIME_FIXTURE_STATE` set (dev/screenshots
//! only, see [`super::daemon`]) the handler serves that document verbatim instead.

#![allow(clippy::result_large_err)]

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, MethodRouter};
use axum::{Json, Router};
use http::header::{CACHE_CONTROL, COOKIE, SET_COOKIE};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::auth::{bearer_of, keys_match, Peer};
use super::journal_api;
use super::router::{method_not_allowed, read_json_limited};
use super::AppState;
use crate::accounts::registry::{MAX_WEIGHT, MIN_WEIGHT};
use crate::accounts::{AccountId, AccountMeta, Identity, TimedOverride};
use crate::config::{Config, Paths};
use crate::models::Mapping;
use crate::providers::anthropic::anthropic_error;
use crate::providers::ProviderId;
use crate::routing::Tuning;

mod keys;
mod profiles;
mod signins;
mod views;

pub use self::profiles::*;
pub use self::signins::*;
pub use self::views::*;

/// Name of the dashboard session cookie.
pub const SESSION_COOKIE: &str = "pooltime_mgmt";

/// Management bodies are tiny; anything larger is refused.
const BODY_LIMIT: usize = 64 * 1024;

/// How long a finished or abandoned sign-in stays readable after its expiry.
const SIGNIN_RETENTION: time::Duration = time::Duration::minutes(10);

// ---- management key & session token -----------------------------------------------------------

/// `run/mgmt.key`.
pub fn mgmt_key_path(paths: &Paths) -> PathBuf {
    paths.run.join("mgmt.key")
}

fn is_valid_key(k: &str) -> bool {
    k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The management key, created (32 random bytes, hex, mode 0600, atomically) when absent. A file
/// that is not 64 hex characters is replaced rather than used as a weak key. Call at serve start.
pub fn ensure_mgmt_key(paths: &Paths) -> anyhow::Result<String> {
    ensure_key_file(paths, &mgmt_key_path(paths), "run/mgmt.key")
}

/// The random hex key stored at `path` (`name` for messages), created (32 random bytes, hex,
/// mode 0600, atomically) when absent or malformed. Shared by the management and MCP keys.
pub(crate) fn ensure_key_file(
    paths: &Paths,
    path: &std::path::Path,
    name: &str,
) -> anyhow::Result<String> {
    paths.ensure()?;
    match fs::read_to_string(path) {
        Ok(s) if is_valid_key(s.trim()) => {
            crate::fsutil::ensure_mode(path, 0o600)?;
            return Ok(s.trim().to_string());
        }
        Ok(_) => tracing::warn!(file = name, "key file is malformed; generating a new key"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(anyhow::Error::new(e).context(format!("reading {name}"))),
    }
    let key = crate::util::random_hex(32);
    // Regenerable: a key lost to power loss only changes the dashboard URL/cookie (or the MCP
    // registration, rewritten by the next connect), so the relaxed (plain fsync) write is
    // enough; it saves ~10 ms on a first boot on macOS.
    crate::fsutil::atomic_write_relaxed(path, format!("{key}\n").as_bytes(), 0o600)?;
    Ok(key)
}

/// The cookie value that stands for `key`: hex SHA-256 of a fixed label and the key.
pub fn session_token(key: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"pooltime-mgmt-session-v1\0");
    h.update(key.as_bytes());
    hex::encode(h.finalize())
}

/// How long a dashboard session cookie lasts (30 days). It stays valid only while the key does.
pub const SESSION_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;

/// The `Set-Cookie` value that opens a dashboard session for `key`.
pub fn session_cookie_header(key: &str) -> String {
    format!(
        "{SESSION_COOKIE}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_MAX_AGE_SECS}",
        session_token(key)
    )
}

/// The values of every `pooltime_mgmt` cookie the request sends.
fn session_cookies(h: &HeaderMap) -> impl Iterator<Item = &str> {
    h.get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value)
}

/// Whether the request carries the key (bearer) or the session cookie derived from it. Says
/// nothing about where it came from: management checks use [`admin`].
pub(crate) fn authorized(h: &HeaderMap, key: &str) -> bool {
    if key.is_empty() {
        return false; // never "open": an unset key authorizes nothing
    }
    if bearer_of(h).is_some_and(|k| keys_match(k, key)) {
        return true;
    }
    let token = session_token(key);
    session_cookies(h).any(|value| keys_match(value, &token))
}

/// Who may manage the pool, and by which credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admin {
    /// This machine's management key, or a dashboard session minted from it.
    Local,
    /// The remote admin key, or a dashboard session a remote admin's one-time code opened.
    Remote,
}

/// Whether the request may manage the pool:
///
/// - this machine's key or its dashboard session, from loopback or in-process, or from another
///   machine only when remote admin is on and its `allow_from` admits it
///   ([`crate::remote_admin::local_credentials_allowed`]);
/// - the remote admin key, or a remote admin's session (bound to the current remote key), from a
///   source `allow_from` admits. Rotating or disabling remote admin ends both.
pub(crate) fn admin(app: &AppState, h: &HeaderMap, peer: Peer) -> Option<Admin> {
    if authorized(h, &app.mgmt_key) {
        return crate::remote_admin::local_credentials_allowed(&app.paths, peer.0)
            .then_some(Admin::Local);
    }
    if app.mgmt_key.is_empty() {
        return None;
    }
    let host = crate::remote_admin::load_host_quiet(&app.paths)?;
    if !crate::remote_admin::source_allowed(&host.allow_from, peer.0) {
        return None;
    }
    if bearer_of(h).is_some_and(|k| keys_match(k, &host.key)) {
        return Some(Admin::Remote);
    }
    let token = crate::remote_admin::remote_session_token(&app.mgmt_key, &host.key);
    session_cookies(h)
        .any(|value| keys_match(value, &token))
        .then_some(Admin::Remote)
}

/// [`admin`] as a yes or no.
pub(crate) fn is_admin(app: &AppState, h: &HeaderMap, peer: Peer) -> bool {
    admin(app, h, peer).is_some()
}

/// The `Set-Cookie` value for a session of `by`'s kind, if one may be opened for `peer` now: a
/// local session only where local credentials count, a remote one only while remote admin is on
/// and admits `peer` (its token is bound to the current remote key).
pub(crate) fn session_cookie_for(
    app: &AppState,
    by: super::unlock::MintedBy,
    peer: Peer,
) -> Option<String> {
    if app.mgmt_key.is_empty() {
        return None;
    }
    match by {
        super::unlock::MintedBy::Local => {
            crate::remote_admin::local_credentials_allowed(&app.paths, peer.0)
                .then(|| session_cookie_header(&app.mgmt_key))
        }
        super::unlock::MintedBy::Remote => {
            let host = crate::remote_admin::load_host_quiet(&app.paths)?;
            crate::remote_admin::source_allowed(&host.allow_from, peer.0).then(|| {
                format!(
                    "{SESSION_COOKIE}={}; HttpOnly; SameSite=Strict; Path=/; \
                     Max-Age={SESSION_MAX_AGE_SECS}",
                    crate::remote_admin::remote_session_token(&app.mgmt_key, &host.key)
                )
            })
        }
    }
}

/// The 401 every management check answers.
fn mgmt_required() -> Response {
    anthropic_error(
        401,
        "authentication_error",
        "pooltime: management key required (Authorization: Bearer <key> or a dashboard session)",
    )
}

/// Said when this machine's own key or session arrives from an address it does not count from.
pub const LOOPBACK_ONLY: &str = "pooltime: this machine's key counts only from loopback; enable \
    remote admin (`pooltime remote-admin enable`) or use an SSH tunnel";

/// Whether the request holds this machine's own key or session, but from an address where it
/// does not count ([`crate::remote_admin::local_credentials_allowed`]).
pub(crate) fn local_key_from_elsewhere(app: &AppState, h: &HeaderMap, peer: Peer) -> bool {
    authorized(h, &app.mgmt_key)
        && !crate::remote_admin::local_credentials_allowed(&app.paths, peer.0)
}

/// The 401 for a request [`admin`] refused: [`LOOPBACK_ONLY`] when that is why.
fn refused(app: &AppState, h: &HeaderMap, peer: Peer) -> Response {
    if local_key_from_elsewhere(app, h, peer) {
        anthropic_error(401, "authentication_error", LOOPBACK_ONLY)
    } else {
        mgmt_required()
    }
}

pub(super) async fn require_mgmt(
    State(app): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let peer = Peer::of(req.extensions());
    if is_admin(&app, req.headers(), peer) {
        next.run(req).await
    } else {
        refused(&app, req.headers(), peer)
    }
}

// ---- routes ----------------------------------------------------------------------------------

/// The `/api/v1/*` routes. Mutations sit behind [`require_mgmt`] as a route layer, so a wrong
/// verb answers 405 before any credential check (like the inference route).
pub fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let read = |h: MethodRouter<Arc<AppState>>| h.fallback(|| async { method_not_allowed("GET") });
    let write = |h: MethodRouter<Arc<AppState>>, allow: &'static str| {
        h.route_layer(from_fn_with_state(state.clone(), require_mgmt))
            .fallback(move || async move { method_not_allowed(allow) })
    };
    Router::new()
        .route("/api/v1/status", read(get(status)))
        // The key is the credential here, so this one is not behind `require_mgmt`.
        .route(
            "/api/v1/session",
            post(session)
                .get(session_check)
                .fallback(|| async { method_not_allowed("GET, POST") }),
        )
        .route("/api/v1/session/code", write(post(session_code), "POST"))
        .route("/api/v1/accounts", write(post(create_account), "POST"))
        .route(
            "/api/v1/accounts/{id}",
            write(delete(delete_account), "DELETE"),
        )
        .route("/api/v1/accounts/{id}/login", write(post(login), "POST"))
        .route(
            "/api/v1/accounts/{id}/routing",
            write(post(routing), "POST"),
        )
        .route(
            "/api/v1/accounts/{id}/recheck",
            write(post(recheck), "POST"),
        )
        .route("/api/v1/signin/{id}", read(get(signin_status)))
        .route("/api/v1/signin/{id}/code", write(post(signin_code), "POST"))
        .route("/api/v1/signin/{id}/bind", write(post(signin_bind), "POST"))
        .route("/api/v1/tuning", write(post(tuning), "POST"))
        .route("/api/v1/mappings", write(post(mappings), "POST"))
        .route(
            "/api/v1/profiles/connect",
            write(post(profiles_connect), "POST"),
        )
        .route(
            "/api/v1/profiles/disconnect",
            write(post(profiles_disconnect), "POST"),
        )
        .route(
            "/api/v1/models/refresh",
            write(post(models_refresh), "POST"),
        )
        // Client keys: key or session required for the list too.
        .route(
            "/api/v1/keys",
            write(get(keys::keys_list).post(keys::keys_add), "GET, POST"),
        )
        .route(
            "/api/v1/keys/{name}",
            write(delete(keys::keys_remove), "DELETE"),
        )
        // Debugging views (journal_api): key or session required for reads too.
        .route("/api/v1/requests", write(get(journal_api::requests), "GET"))
        .route(
            "/api/v1/requests/{id}",
            write(get(journal_api::request), "GET"),
        )
        .route("/api/v1/timeline", write(get(journal_api::timeline), "GET"))
        .route("/api/v1/stats", write(get(journal_api::stats), "GET"))
        // Routing preview: which account the next request would use, and why (key required).
        .route(
            "/api/v1/routing/preview",
            write(get(super::routing_preview::preview_handler), "GET"),
        )
        // Weekly burn (spec §5): key or session required, like the debugging views.
        .route(
            "/api/v1/analytics/burn",
            write(get(super::analytics_api::burn), "GET"),
        )
        // Usage by project and session: key or session required (local project names).
        .route(
            "/api/v1/analytics/projects",
            write(get(super::analytics_api::projects), "GET"),
        )
        .route(
            "/api/v1/debug",
            write(
                get(journal_api::debug_get)
                    .post(journal_api::debug_post)
                    .delete(journal_api::debug_delete),
                "GET, POST, DELETE",
            ),
        )
}

// ---- response helpers ------------------------------------------------------------------------

fn json_response(status: StatusCode, v: Value) -> Response {
    let mut r = (status, Json(v)).into_response();
    r.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

pub(super) fn ok(v: Value) -> Response {
    json_response(StatusCode::OK, v)
}

pub(super) fn bad(msg: impl AsRef<str>) -> Response {
    anthropic_error(400, "invalid_request_error", msg.as_ref())
}

/// Why an account can't be made where another one's folder stands ([`Registry::taken`]).
///
/// [`Registry::taken`]: crate::accounts::Registry::taken
pub(crate) fn taken_message(id: &AccountId) -> String {
    format!(
        "the folder of account '{id}' is already there, but its account.toml can't be used or \
         names another account (one whose name differs only in capitals, say): fix that file, or \
         choose another name"
    )
}

fn unknown_account(id: &AccountId) -> Response {
    anthropic_error(404, "not_found_error", &format!("Unknown account: {id}"))
}

pub(super) fn internal(what: &str) -> Response {
    anthropic_error(500, "api_error", &format!("pooltime: {what}"))
}

fn parse_id(raw: &str) -> Result<AccountId, Response> {
    raw.parse::<AccountId>().map_err(|e| bad(e.to_string()))
}

pub(super) async fn read_object(
    headers: &HeaderMap,
    body: Body,
) -> Result<Map<String, Value>, Response> {
    match read_json_limited(headers, body, BODY_LIMIT).await?.1 {
        Value::Object(m) => Ok(m),
        _ => Err(bad("request body must be a JSON object")),
    }
}

/// Run blocking work (disk, sqlite) off the async threads.
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Response> {
    tokio::task::spawn_blocking(f).await.map_err(|e| {
        tracing::error!(error = %e, "management task failed");
        internal("internal error")
    })
}

pub(crate) fn ts(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

fn ts_opt(t: Option<OffsetDateTime>) -> Value {
    t.map_or(Value::Null, |t| Value::String(ts(t)))
}

fn identity_json(i: &Identity) -> Value {
    json!({ "email": i.email })
}

// ---- session ---------------------------------------------------------------------------------

async fn session(
    State(app): State<Arc<AppState>>,
    peer: Peer,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let body = match read_object(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    // Either the key itself (`pooltime open`) or a one-time code from `pooltime unlock`.
    let by = if let Some(code) = body.get("code").and_then(Value::as_str) {
        match app.unlock.redeem_by(code, std::time::Instant::now()) {
            Some(by) if !app.mgmt_key.is_empty() => by,
            _ => {
                return anthropic_error(
                    401,
                    "authentication_error",
                    "pooltime: invalid or expired unlock code (run `pooltime unlock` for a new one, or `pooltime open`)",
                )
            }
        }
    } else {
        let presented = body.get("k").and_then(Value::as_str).unwrap_or("");
        if app.mgmt_key.is_empty() || !keys_match(presented, &app.mgmt_key) {
            return anthropic_error(
                401,
                "authentication_error",
                "pooltime: invalid management key",
            );
        }
        super::unlock::MintedBy::Local
    };
    let Some(cookie) = session_cookie_for(&app, by, peer) else {
        return if by == super::unlock::MintedBy::Local {
            anthropic_error(401, "authentication_error", LOOPBACK_ONLY)
        } else {
            mgmt_required()
        };
    };
    let mut r = ok(json!({ "ok": true }));
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        r.headers_mut().insert(SET_COOKIE, v);
    }
    r
}

/// `GET /api/v1/session`: whether the caller may manage the pool (200 `{"ok":true,"via"}`, `via`
/// being `local` for this machine's key or a dashboard session and `remote` for the remote admin
/// key or a remote admin's session), else the usual 401. The CLI asks this before it prompts
/// for anything.
async fn session_check(
    State(app): State<Arc<AppState>>,
    peer: Peer,
    headers: HeaderMap,
) -> Response {
    match admin(&app, &headers, peer) {
        Some(Admin::Local) => ok(json!({ "ok": true, "via": "local" })),
        Some(Admin::Remote) => ok(json!({ "ok": true, "via": "remote" })),
        None => refused(&app, &headers, peer),
    }
}

/// `POST /api/v1/session/code` (key required): a one-time code that unlocks an open dashboard
/// tab ([`super::unlock`]). The code goes to the caller only, never to a log.
///
/// A code minted with the remote admin key opens a remote admin's session (see [`admin`]), never
/// one that outlives remote admin.
async fn session_code(
    State(app): State<Arc<AppState>>,
    peer: Peer,
    headers: HeaderMap,
) -> Response {
    let by = match admin(&app, &headers, peer) {
        Some(Admin::Local) => super::unlock::MintedBy::Local,
        Some(Admin::Remote) => super::unlock::MintedBy::Remote,
        None => return refused(&app, &headers, peer),
    };
    let code = app.unlock.mint_by(std::time::Instant::now(), by);
    ok(json!({
        "code": code,
        "expires_in_secs": super::unlock::CODE_TTL.as_secs(),
    }))
}

// ---- accounts --------------------------------------------------------------------------------

fn parse_provider(raw: &str) -> Result<ProviderId, Response> {
    raw.parse::<ProviderId>().map_err(|e| bad(e.to_string()))
}

async fn create_account(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let body = match read_object(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(raw_id) = body.get("id").and_then(Value::as_str) else {
        return bad("id is required");
    };
    let id = match parse_id(raw_id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let Some(raw_provider) = body.get("provider").and_then(Value::as_str) else {
        return bad("provider is required (\"anthropic\" or \"openai\")");
    };
    let provider = match parse_provider(raw_provider) {
        Ok(p) => p,
        Err(r) => return r,
    };
    // `email` (optional) is the expected identity: the first sign-in must match it (email is
    // the fallback match when no account uuid is on file) and it pre-fills the login page.
    let email = match body.get("email") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_str().map(str::trim) {
            Some(e) if e.len() > 2 && e.contains('@') => Some(e.to_string()),
            _ => return bad("email must be an email address, e.g. you@example.com"),
        },
    };
    let (a, new_id, mail) = (app.clone(), id.clone(), email.clone());
    let created = blocking(move || {
        if a.registry.get(&new_id).is_some() {
            return Err(anthropic_error(
                409,
                "invalid_request_error",
                &format!("account '{new_id}' already exists"),
            ));
        }
        if a.registry.taken(&new_id) {
            return Err(anthropic_error(
                409,
                "invalid_request_error",
                &taken_message(&new_id),
            ));
        }
        let mut meta = AccountMeta::new(new_id, provider);
        meta.identity.email = mail;
        a.registry.upsert(meta).map_err(|e| {
            tracing::error!(error = %format!("{e:#}"), "could not create account");
            internal("could not create the account")
        })
    })
    .await;
    match created {
        Ok(Ok(())) => {
            app.state.notify_changed();
            json_response(
                StatusCode::CREATED,
                json!({ "ok": true, "id": id.as_str(), "provider": provider.as_str(), "email": email }),
            )
        }
        Ok(Err(r)) | Err(r) => r,
    }
}

async fn delete_account(State(app): State<Arc<AppState>>, Path(raw): Path<String>) -> Response {
    let id = match parse_id(&raw) {
        Ok(id) => id,
        Err(r) => return r,
    };
    // A pending sign-in would otherwise finish later and write credentials into a recreated
    // account dir.
    app.signins.supersede_account(&id);
    let (a, rid) = (app.clone(), id.clone());
    let removed = blocking(move || -> anyhow::Result<bool> {
        if a.registry.get(&rid).is_none() {
            return Ok(false);
        }
        a.registry.remove(&rid)?;
        // In the blocking task, so a cancelled request cannot skip the cleanup.
        a.signins.supersede_account(&rid);
        a.sessions.evict_account(&rid);
        a.state.forget(&rid);
        Ok(true)
    })
    .await;
    match removed {
        Ok(Ok(true)) => {
            tracing::info!(account = %id, "account removed");
            ok(json!({ "ok": true, "id": id.as_str() }))
        }
        Ok(Ok(false)) => unknown_account(&id),
        Ok(Err(e)) => {
            tracing::error!(account = %id, error = %format!("{e:#}"), "could not remove account");
            internal("could not remove the account")
        }
        Err(r) => r,
    }
}

// ---- routing ---------------------------------------------------------------------------------

const PRIORITY_MSG: &str = "priority must be a non-negative integer (0..=4294967295)";

fn weight_msg() -> String {
    format!("weight must be a number between {MIN_WEIGHT} and {MAX_WEIGHT}")
}

/// A validated routing edit.
struct RoutingEdit {
    priority: Option<u32>,
    weight: Option<f64>,
    /// `Some(Some(t))` = timed override; `Some(None)` = `until: null`.
    until: Option<Option<OffsetDateTime>>,
}

fn parse_routing(body: &Map<String, Value>, now: OffsetDateTime) -> Result<RoutingEdit, String> {
    let priority = body
        .get("priority")
        .map(|v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| PRIORITY_MSG.to_string())
        })
        .transpose()?;
    let weight = body
        .get("weight")
        .map(|v| {
            v.as_f64()
                .filter(|w| (MIN_WEIGHT..=MAX_WEIGHT).contains(w))
                .ok_or_else(weight_msg)
        })
        .transpose()?;
    let until = match body.get("until") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => {
            let t = v
                .as_str()
                .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
                .ok_or("until must be an RFC 3339 timestamp, e.g. 2026-11-14T09:00:00Z")?;
            if t <= now {
                return Err("until must be in the future".into());
            }
            Some(Some(t))
        }
    };
    if priority.is_none() && weight.is_none() && until.is_none() {
        return Err("provide priority, weight and/or until".into());
    }
    if weight.is_none() && matches!(until, Some(Some(_))) {
        return Err("until requires weight (the temporary weight to apply until then)".into());
    }
    Ok(RoutingEdit {
        priority,
        weight,
        until,
    })
}

/// `{priority?, weight?, until?}`: `priority` and `weight` set the account's own values; with
/// `until` the weight is a temporary override that stops applying at that instant (routing
/// ignores an expired override, so it reverts with no further action). `until: null` alone
/// cancels an active override.
pub(crate) async fn routing(
    State(app): State<Arc<AppState>>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let id = match parse_id(&raw) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let body = match read_object(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let now = OffsetDateTime::now_utc();
    let (a, rid) = (app.clone(), id.clone());
    let result = blocking(move || {
        if a.registry.get(&rid).is_none() {
            return Err(unknown_account(&rid));
        }
        let edit = parse_routing(&body, now).map_err(bad)?;
        // Read under the lock: waiting for it (a token refresh holds it) must not write back
        // values that another edit or a sign-in has changed meanwhile.
        let locked = a.registry.lock_existing(&rid);
        let Some(mut meta) = a.registry.get(&rid) else {
            return Err(unknown_account(&rid));
        };
        let failed = |e: anyhow::Error| {
            tracing::error!(account = %rid, error = %format!("{e:#}"), "could not save routing");
            internal("could not save the account")
        };
        let _locked = locked.map_err(failed)?;
        if let Some(p) = edit.priority {
            meta.priority = p;
        }
        match (edit.weight, edit.until) {
            (Some(weight), Some(Some(until))) => {
                meta.weight_override = Some(TimedOverride { weight, until });
            }
            (Some(weight), _) => meta.weight = weight,
            (None, Some(None)) => meta.weight_override = None,
            (None, _) => {}
        }
        a.registry.upsert_unlocked(meta.clone()).map_err(failed)?;
        Ok(meta)
    })
    .await;
    match result {
        Ok(Ok(meta)) => {
            let active = meta.weight_override.as_ref().filter(|o| o.until > now);
            tracing::info!(account = %id, priority = meta.priority, weight = meta.weight,
                override_active = active.is_some(), "routing updated");
            ok(json!({
                "ok": true,
                "id": id.as_str(),
                "priority": meta.priority,
                "weight": meta.weight,
                "weight_override": active.map(override_json),
                "effective_weight": active.map_or(meta.weight, |o| o.weight),
            }))
        }
        Ok(Err(r)) | Err(r) => r,
    }
}

/// Clear a billing block and re-poll usage now, so a reactivated subscription rejoins the
/// rotation without waiting for the sweeper. If it is still not entitled the block returns.
/// An account whose stored state was unreadable (`unverified`, INV §10.9) first gets a forced
/// token refresh, so it can self-heal even when usage polling is off: success marks it verified,
/// `invalid_grant` re-establishes its dead marker, a transient failure leaves it unverified.
async fn recheck(State(app): State<Arc<AppState>>, Path(raw): Path<String>) -> Response {
    let id = match parse_id(&raw) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let (a, rid) = (app.clone(), id.clone());
    let meta = match blocking(move || a.registry.get(&rid)).await {
        Ok(Some(m)) => m,
        Ok(None) => return unknown_account(&id),
        Err(r) => return r,
    };
    app.state.clear_billing(&id, OffsetDateTime::now_utc());
    let provider = app.providers.get(&meta.provider);
    let refresh = match provider {
        Some(p) if app.state.is_unverified(&id) => Some(match p.access_token(&meta, true).await {
            Ok(_) => "ok".to_string(),
            Err(k) => k.detail(),
        }),
        _ => None,
    };
    // A failed forced refresh skips the poll: a poll that succeeded on the still-valid access
    // token would clear `unverified` without the refresh token having been proven.
    let poll = match provider {
        None => "unavailable".to_string(),
        Some(_) if refresh.as_deref().is_some_and(|r| r != "ok") => "skipped".to_string(),
        Some(p) => match p.poll_usage(&meta).await {
            Ok(_) => "ok".to_string(),
            Err(e) => e.label(),
        },
    };
    let (a, rid) = (app.clone(), id.clone());
    let status = blocking(move || {
        let creds_ok = matches!(a.registry.read_creds(&rid), Ok(Some(_)));
        a.state
            .reevaluate(&rid, creds_ok, OffsetDateTime::now_utc())
            .label()
    })
    .await;
    match status {
        Ok(status) => ok(json!({
            "ok": true,
            "id": id.as_str(),
            "status": status,
            "poll": poll,
            "refresh": refresh,
        })),
        Err(r) => r,
    }
}

// ---- tuning & mappings -----------------------------------------------------------------------

/// Any subset of the three knobs. All-or-nothing: every supplied field is validated before
/// anything changes, and the result is saved to `config.toml` before it goes live, so a restart
/// keeps it.
async fn tuning(State(app): State<Arc<AppState>>, headers: HeaderMap, body: Body) -> Response {
    let body = match read_object(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let result = blocking(move || apply_tuning(&app, &body)).await;
    match result {
        Ok(Ok(t)) => ok(json!({ "ok": true, "tuning": tuning_json(&t) })),
        Ok(Err(r)) | Err(r) => r,
    }
}

fn apply_tuning(app: &AppState, body: &Map<String, Value>) -> Result<Tuning, Response> {
    if body.is_empty() {
        return Err(bad("provide at least one tuning field"));
    }
    // Every config.toml writer holds `config_write` across its load → save, so a tuning save
    // cannot drop a proxy key or profile record that connect saved meanwhile. Taken before the
    // tuning lock (connect never takes the tuning lock); this runs on a blocking thread.
    let _write = app.config_write.blocking_lock();
    let mut guard = app.tuning.write().unwrap_or_else(|e| e.into_inner());
    let mut next = *guard;
    for (key, value) in body {
        let slot = match key.as_str() {
            "five_hour_exp" => &mut next.five_hour_exp,
            "min_headroom" => &mut next.min_headroom,
            "headroom_taper_start" => &mut next.headroom_taper_start,
            other => {
                return Err(bad(format!(
                    "unknown tuning field '{other}' (expected five_hour_exp, min_headroom, headroom_taper_start)"
                )))
            }
        };
        *slot = value
            .as_f64()
            .ok_or_else(|| bad(format!("{key} must be a number")))?;
    }
    next.validate().map_err(|e| bad(e.to_string()))?;
    let persist = || -> anyhow::Result<()> {
        let _one = crate::config::config_write_lock();
        let mut cfg = Config::load_file(&app.paths)?;
        cfg.routing.five_hour_exp = next.five_hour_exp;
        cfg.routing.min_headroom = next.min_headroom;
        cfg.routing.headroom_taper_start = next.headroom_taper_start;
        cfg.save(&app.paths)
    };
    persist().map_err(|e| {
        tracing::error!(error = %format!("{e:#}"), "could not save tuning to config.toml");
        internal("could not save the tuning to config.toml")
    })?;
    *guard = next;
    tracing::info!(
        five_hour_exp = next.five_hour_exp,
        min_headroom = next.min_headroom,
        headroom_taper_start = next.headroom_taper_start,
        "tuning updated"
    );
    Ok(next)
}

/// `{enabled?, mappings?}`: the master switch and/or rows overlaid on the live set. Every row is
/// validated first; the table is saved to `models.toml` before it goes live.
async fn mappings(State(app): State<Arc<AppState>>, headers: HeaderMap, body: Body) -> Response {
    let body = match read_object(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let enabled = match body.get("enabled") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return bad("enabled must be a boolean"),
    };
    let rows = match body.get("mappings") {
        None => None,
        Some(Value::Array(items)) => {
            let mut rows = Vec::with_capacity(items.len());
            for item in items {
                match serde_json::from_value::<Mapping>(item.clone()) {
                    Ok(m) => rows.push(m),
                    Err(_) => {
                        return bad(
                            "each mapping needs string 'from' and 'to' (and an optional effort object of strings)",
                        )
                    }
                }
            }
            Some(rows)
        }
        Some(_) => return bad("mappings must be an array"),
    };
    if enabled.is_none() && rows.is_none() {
        return bad("provide enabled and/or mappings");
    }
    let result = blocking(move || {
        let mut live = app.models.write().unwrap_or_else(|e| e.into_inner());
        let mut next = live.clone();
        next.apply_mappings(enabled, rows)
            .map_err(|e| bad(e.to_string()))?;
        next.save(&app.paths).map_err(|e| {
            tracing::error!(error = %format!("{e:#}"), "could not save models.toml");
            internal("could not save models.toml")
        })?;
        let out = mapping_json(
            next.mapping_enabled(),
            next.mappings(),
            &inert_families(&next),
        );
        *live = next;
        Ok(out)
    })
    .await;
    match result {
        Ok(Ok(m)) => {
            tracing::info!("model mappings updated");
            ok(json!({ "ok": true, "mapping": m }))
        }
        Ok(Err(r)) | Err(r) => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_code::Profile;
    use crate::config::ProfileRef;

    fn profile_dir(home: &std::path::Path, name: &str) -> PathBuf {
        let d = home.join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("settings.json"), "{}").unwrap();
        d
    }

    fn resolve(names: &[&str], home: &std::path::Path) -> Result<Vec<Profile>, String> {
        let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        resolve_profiles_in(&names, &[], Some(home))
    }

    #[test]
    fn bare_names_are_ids_never_paths() {
        assert_eq!(profile_id_arg(".claude"), "default");
        assert_eq!(profile_id_arg("claude"), "default");
        assert_eq!(profile_id_arg(".claude-work"), "claude-work");
        assert_eq!(profile_id_arg("default"), "default");
        assert_eq!(profile_id_arg("."), ".");

        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        profile_dir(h, ".claude");
        profile_dir(h, ".claude-work");
        let p = resolve(&[".claude", ".claude-work"], h).unwrap();
        assert_eq!(p[0].id, "default");
        assert_eq!(p[0].claude_json, h.join(".claude.json"));
        assert_eq!(p[1].id, "claude-work");
        assert_eq!(p[1].claude_json, h.join(".claude-work/.claude.json"));
    }

    #[test]
    fn path_rules() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let s = |p: PathBuf| p.to_string_lossy().into_owned();

        // $HOME itself, even with a settings.json, is refused (it maps to ~/.claude.json).
        fs::write(h.join("settings.json"), "{}").unwrap();
        let e = resolve(&[&s(h.to_path_buf())], h).unwrap_err();
        assert!(e.contains("home directory"), "{e}");
        let e = resolve(&[&format!("{}/", s(h.to_path_buf()))], h).unwrap_err();
        assert!(e.contains("home directory"), "{e}");

        // A directory without settings.json is not a profile.
        fs::create_dir_all(h.join("plain")).unwrap();
        let e = resolve(&[&s(h.join("plain"))], h).unwrap_err();
        assert!(e.contains("settings.json"), "{e}");

        // ~/.claude however spelled is the default profile.
        profile_dir(h, ".claude");
        let p = resolve(&[&format!("{}/", s(h.join(".claude")))], h).unwrap();
        assert_eq!(p[0].id, "default");
        assert_eq!(p[0].claude_json, h.join(".claude.json"));

        // Another dir is fine; the same dir twice collapses.
        let other = s(profile_dir(h, "elsewhere"));
        let p = resolve(&[&other, &other], h).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].claude_json, h.join("elsewhere/.claude.json"));
    }

    #[test]
    fn shared_claude_json_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let a = profile_dir(h, "a");
        // A configured profile pointing at `a` under another id (e.g. via a symlinked dir).
        let link = h.join("link");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let configured = [ProfileRef {
            id: "a".into(),
            settings_dir: a.clone(),
        }];
        // The same directory through a symlink collapses rather than conflicting.
        let names = vec![link.to_string_lossy().into_owned()];
        assert!(resolve_profiles_in(&names, &configured, Some(h)).is_ok());
        // A profile recorded at $HOME (hand-edited config) shares ~/.claude.json with ~/.claude.
        profile_dir(h, ".claude");
        let configured = [ProfileRef {
            id: "weird".into(),
            settings_dir: h.to_path_buf(),
        }];
        let e = resolve_profiles_in(&[".claude".into()], &configured, Some(h)).unwrap_err();
        assert!(e.contains("would share"), "{e}");
    }

    #[test]
    fn same_id_in_two_dirs_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let a = profile_dir(&h.join("a"), ".claude-x");
        let b = profile_dir(&h.join("b"), ".claude-x");
        let s = |p: &PathBuf| p.to_string_lossy().into_owned();

        // Both in one request.
        let both = resolve(&[&s(&a), &s(&b)], h).unwrap();
        let e = check_unique_ids(&both, &[]).unwrap_err();
        assert!(e.contains("'claude-x'"), "{e}");

        // The second dir while the first is already connected.
        let configured = [ProfileRef {
            id: "claude-x".into(),
            settings_dir: a.clone(),
        }];
        let second = resolve_profiles_in(&[s(&b)], &configured, Some(h)).unwrap();
        let e = check_unique_ids(&second, &configured).unwrap_err();
        assert!(e.contains("'claude-x'") && e.contains(&s(&a)), "{e}");
        // The connected dir itself is still fine.
        let first = resolve_profiles_in(&[s(&a)], &configured, Some(h)).unwrap();
        check_unique_ids(&first, &configured).unwrap();
    }
}
