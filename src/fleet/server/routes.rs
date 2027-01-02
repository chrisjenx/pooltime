//! `/fleet/v1/*` handlers. Every request carries the protocol version header; everything but
//! `join` needs a bearer token whose role fits the route.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use axum::{Json, Router};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::auth::{Platform, Principal, Role};
use super::placement::PlacementError;
use super::push::{PushConfigView, PushPrefs};
use super::{CallError, FleetState};
use crate::fleet::proto::{
    capability, Command, CommandPoll, CommandResult, MachineReport, NotifyAnswer, NotifyRequest,
    PastedImage, ReportAnswer, Snapshot, StartOn, ACKS_HEADER, PROTOCOL_VERSION, VERSION_HEADER,
};
use crate::server::auth::{bearer_of, FleetClient};

mod answers;
mod app;
mod close_dialog;
mod elsewhere;
mod fleet_mcp;
pub(crate) mod inference;
mod list_tools;
mod lists;
mod mcp;
mod moves;
mod peers;
mod pictures;
mod prompt;
pub(super) mod setup;
mod sync;
mod transcript;
mod uploads;
mod words;

type Shared = Arc<FleetState>;

/// The status, what to say, and for a refusal that a view tells apart, its code.
pub struct ApiError(StatusCode, String, Option<&'static str>);

/// Why no machine takes a command for `session_id` now: its machine is offline (the session is
/// listed offline), or no machine has it.
pub(crate) fn no_holder(
    reg: &super::registry::Registry,
    session_id: &str,
    now: Instant,
) -> ApiError {
    match reg.offline_holder(session_id, now) {
        Some(m) => ApiError::new(
            StatusCode::NOT_FOUND,
            format!(
                "machine {m} is offline (or still reconnecting): the session can be reached \
                 again once it is back"
            ),
        ),
        None => ApiError::new(StatusCode::NOT_FOUND, "no online machine has that session"),
    }
}

impl ApiError {
    pub(super) fn new(status: StatusCode, message: impl Into<String>) -> ApiError {
        ApiError(status, message.into(), None)
    }

    /// The same with `code` for a view to go by, whatever the message says.
    pub(super) fn coded(self, code: &'static str) -> ApiError {
        ApiError(self.0, self.1, Some(code))
    }

    pub(crate) fn status(&self) -> StatusCode {
        self.0
    }

    pub(crate) fn message(&self) -> &str {
        &self.1
    }

    fn code(&self) -> Option<&'static str> {
        self.2
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.1 });
        if let Some(code) = self.2 {
            body["code"] = json!(code);
        }
        (self.0, Json(body)).into_response()
    }
}

impl From<PlacementError> for ApiError {
    fn from(e: PlacementError) -> ApiError {
        let status = match e {
            PlacementError::UnknownMachine(_) => StatusCode::NOT_FOUND,
            _ => StatusCode::CONFLICT,
        };
        ApiError::new(status, e.to_string())
    }
}

impl From<super::registry::EnqueueError> for ApiError {
    fn from(e: super::registry::EnqueueError) -> ApiError {
        ApiError::new(StatusCode::CONFLICT, e.to_string())
    }
}

/// The shortest time between two snapshots on one `/events` stream.
const SNAPSHOT_GAP: Duration = Duration::from_millis(250);

/// A command result can carry a file (base64 of up to the agent's 25 MiB).
const RESULT_LIMIT: usize = 40 << 20;
/// A new session or reply can carry pasted images (base64 of a few screenshots).
const PASTE_LIMIT: usize = 64 << 20;

pub fn router(state: Shared) -> Router {
    // A chunk is at most the uploads' chunk size; a bigger body is refused before it is read.
    let chunk_limit = state
        .uploads
        .as_ref()
        .map_or(crate::fleet::proto::UPLOAD_CHUNK_BYTES, |u| {
            u.settings().chunk_size
        }) as usize;
    Router::new()
        .route("/fleet/v1/join", post(join))
        .route("/fleet/v1/machines/join-code", post(machine_join_code))
        .route("/fleet/v1/machines/{machine}/rename", post(machine_rename))
        .route("/fleet/v1/report", post(report))
        .route("/fleet/v1/whoami", get(whoami))
        .route("/fleet/v1/update", get(update_status).post(update_now))
        .route("/fleet/v1/commands", get(poll_commands))
        .route(
            "/fleet/v1/commands/{id}/result",
            post(command_result).layer(axum::extract::DefaultBodyLimit::max(RESULT_LIMIT)),
        )
        .route("/fleet/v1/files/{machine}", get(file))
        .route("/fleet/v1/app", get(app::offered))
        .route("/fleet/v1/app/{version}", get(app::part))
        .route("/fleet/v1/sessions", get(sessions))
        .route("/fleet/v1/events", get(events))
        .route(
            "/fleet/v1/dispatch",
            post(dispatch).layer(axum::extract::DefaultBodyLimit::max(PASTE_LIMIT)),
        )
        .route(
            "/fleet/v1/sessions/{session_id}/{action}",
            post(session_action)
                .layer(axum::extract::DefaultBodyLimit::max(PASTE_LIMIT))
                .get(transcript::session_get),
        )
        .route(
            "/fleet/v1/sessions/{session_id}/uploads",
            post(uploads::create),
        )
        .route("/fleet/v1/sessions/{session_id}/move", post(moves::request))
        .route(
            "/fleet/v1/sessions/{session_id}/prompt",
            get(prompt::list).post(prompt::answer),
        )
        .route("/fleet/v1/prompts", get(prompt::listed))
        .route("/fleet/v1/prompts/counted", post(prompt::counted))
        .route("/fleet/v1/prompts/counts", get(prompt::counts))
        .route("/fleet/v1/moves/{move_id}", get(moves::get))
        .route("/fleet/v1/moves/{move_id}/abort", post(moves::abort))
        .route(
            "/fleet/v1/moves/{move_id}/cancel-check",
            post(moves::cancel_check),
        )
        .route("/fleet/v1/moves/{move_id}/pack", post(moves::pack))
        .route(
            "/fleet/v1/moves/{move_id}/pack/{upload_id}/finish",
            post(moves::pack_finish),
        )
        .route(
            "/fleet/v1/uploads/{upload_id}",
            get(uploads::status).delete(uploads::delete),
        )
        .route(
            "/fleet/v1/uploads/{upload_id}/chunks/{index}",
            put(uploads::put_chunk).layer(axum::extract::DefaultBodyLimit::max(chunk_limit)),
        )
        .route(
            "/fleet/v1/uploads/{upload_id}/finish",
            post(uploads::finish),
        )
        .route(
            "/fleet/v1/uploads/{upload_id}/content",
            get(uploads::content),
        )
        .route(
            "/fleet/v1/transcript/{session_id}",
            post(transcript::push)
                .layer(axum::extract::DefaultBodyLimit::max(transcript::PUSH_LIMIT)),
        )
        .route("/fleet/v1/tunnels", post(super::tunnel::create))
        .route("/fleet/v1/tunnels/{id}/view", get(super::tunnel::view))
        .route("/fleet/v1/tunnels/{id}/agent", get(super::tunnel::agent))
        .route("/fleet/v1/attach", post(super::tunnel::attach_create))
        .route(
            "/fleet/v1/attach/{id}/view",
            get(super::tunnel::attach_view),
        )
        .route(
            "/fleet/v1/attach/{id}/agent",
            get(super::tunnel::attach_agent),
        )
        .route("/fleet/v1/ssh", post(super::ssh::create))
        .route("/fleet/v1/ssh/hosts", get(super::ssh::hosts))
        .route("/fleet/v1/ssh/{id}/client", get(super::ssh::client))
        .route("/fleet/v1/ssh/{id}/agent", get(super::ssh::agent))
        .route("/fleet/v1/weights", get(weights_get).post(weights_set))
        .route("/fleet/v1/start-on", post(start_on_set))
        .route("/fleet/v1/push", get(push_get))
        .route("/fleet/v1/push/register", post(push_register))
        .route("/fleet/v1/push/unregister", post(push_unregister))
        .route("/fleet/v1/push/prefs", post(push_prefs))
        .route("/fleet/v1/presence", post(presence))
        .route("/fleet/v1/dialogs/begun", post(close_dialog::begun))
        .route("/fleet/v1/notify", post(notify))
        .route("/fleet/v1/blobs/{*rest}", any(blobs))
        .route("/fleet/v1/pool/{*rest}", any(pool))
        .route("/fleet/v1/lists", get(lists::all).post(lists::make))
        .route(
            "/fleet/v1/lists/take-over",
            // It reads its body itself, once it knows who sends it.
            post(lists::take_over),
        )
        .route(
            "/fleet/v1/lists/{id}",
            get(lists::read).post(lists::set).delete(lists::delete),
        )
        .route("/fleet/v1/assistants", post(setup::start))
        .route("/fleet/v1/assistants/check", post(setup::check::check))
        .route("/fleet/v1/lists/{id}/setup/approve", post(setup::approve))
        .route("/fleet/v1/lists/{id}/setup/wrong", post(setup::wrong))
        .route("/fleet/v1/lists/{id}/messages", post(lists::say))
        .route("/fleet/v1/lists/{id}/left", post(lists::left))
        .route(
            "/fleet/v1/lists/{id}/questions/{question}/answer",
            post(lists::answer),
        )
        .route(
            "/fleet/v1/lists/{id}/questions/{question}/pictures/{picture}",
            get(pictures::show),
        )
        .route(
            "/fleet/v1/lists/{id}/requests/{request}/drop",
            post(lists::drop_request),
        )
        .route(
            "/fleet/v1/lists/{id}/requests/{request}/close",
            post(lists::close_request),
        )
        .route(
            "/fleet/v1/lists/{id}/requests/{request}/reopen",
            post(lists::reopen_request),
        )
        .route(
            "/fleet/v1/lists/{id}/changes/{change}/answer",
            post(lists::answer_change),
        )
        .route("/fleet/v1/lists/{id}/levels", post(lists::set_level))
        .route("/fleet/v1/lists/{id}/rules", post(lists::add_rule))
        .route(
            "/fleet/v1/lists/{id}/changes/{change}/back",
            post(lists::take_back),
        )
        .route("/fleet/v1/lists/{id}/checks/end", post(lists::end_check))
        .route(
            "/fleet/v1/lists/{id}/rules/{rule}/end",
            post(lists::end_rule),
        )
        .route(
            "/fleet/v1/lists/{id}/decisions/{decision}/undo",
            post(lists::undo),
        )
        .route(
            crate::fleet::words::PATH,
            post(words::heard).layer(axum::extract::DefaultBodyLimit::max(
                crate::fleet::words::BODY_LIMIT,
            )),
        )
        .route("/fleet/v1/assistant", any(old_assistant))
        .route("/fleet/v1/assistant/{*rest}", any(old_assistant))
        .merge(sync::routes())
        .merge(mcp::routes())
        .merge(peers::routes())
        .layer(middleware::from_fn(version_gate))
        // Machines' inference: its own contract (the machine's bearer token, Claude Code's key
        // in `x-pooltime-client-authorization`), kept across protocol versions so a rolling
        // update never stops inference between a server and agents a version apart.
        .merge(inference::routes())
        // Claude Code's MCP client and a browser: no protocol header.
        .merge(mcp::open_routes())
        // Fetched by plain `curl` on a machine being set up: no protocol header.
        .route("/fleet/v1/join/{secret}/install.sh", get(setup_script))
        .route(
            "/fleet/v1/join/{secret}",
            axum::routing::delete(cancel_setup),
        )
        .with_state(state)
}

/// The removed Assistant's routes, which an older view or app may still call: refused as they were
/// while it was off.
async fn old_assistant(State(state): State<Shared>, headers: HeaderMap) -> ApiError {
    match authorize(&state, &headers, Role::View) {
        Ok(_) => ApiError::new(StatusCode::NOT_FOUND, "the assistant is off"),
        Err(e) => e,
    }
}

async fn version_gate(req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(VERSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u32>().ok())
        == Some(PROTOCOL_VERSION);
    if ok {
        return next.run(req).await;
    }
    let mut resp = ApiError::new(
        StatusCode::UPGRADE_REQUIRED,
        format!(
            "this fleet server speaks protocol {PROTOCOL_VERSION}: send `{VERSION_HEADER}: \
             {PROTOCOL_VERSION}` and update pooltime on the client if it is older"
        ),
    )
    .into_response();
    resp.headers_mut()
        .insert("upgrade", HeaderValue::from_static("pooltime-fleet"));
    resp
}

/// The principal behind the request's token, whatever its role.
pub(super) fn authenticate(state: &FleetState, headers: &HeaderMap) -> Result<Principal, ApiError> {
    bearer_of(headers)
        .and_then(|t| state.auth.verify(t))
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "missing or invalid token"))
}

pub(super) fn authorize(
    state: &FleetState,
    headers: &HeaderMap,
    needed: Role,
) -> Result<Principal, ApiError> {
    let principal = authenticate(state, headers)?;
    if principal.role.allows(needed) {
        Ok(principal)
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("this needs a {} token", needed.as_str()),
        ))
    }
}

#[derive(Deserialize)]
struct JoinRequest {
    code: String,
}

#[derive(Serialize)]
struct JoinResponse {
    token: String,
    role: Role,
    name: String,
    /// For a machine when the server runs in a pool: where its Claude Code sends inference and
    /// the key it presents there.
    #[serde(skip_serializing_if = "Option::is_none")]
    inference_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proxy_key: Option<String>,
}

async fn join(
    State(state): State<Shared>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(req): Json<JoinRequest>,
) -> Result<Json<JoinResponse>, ApiError> {
    let (token, p) = state
        .auth
        .redeem(&req.code)
        .map_err(|e| ApiError::new(StatusCode::FORBIDDEN, e.to_string()))?;
    // How it reached us, so `add-machine` can tell when a code points somewhere else.
    // HTTP/1 sends `Host`; HTTP/2 the URI's authority.
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned)
        .or_else(|| uri.authority().map(|a| a.to_string()));
    if let Some(host) = host.filter(|h| h.len() <= 255) {
        let _ = state.auth.record_join_host(&host);
    }
    let inference_url = state
        .settings
        .inference_url
        .clone()
        .filter(|_| p.role == Role::Machine);
    let proxy_key = match inference_url {
        Some(_) => Some(state.auth.issue_proxy_key(&p.name).map_err(|e| {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("proxy key: {e}"))
        })?),
        None => None,
    };
    Ok(Json(JoinResponse {
        token,
        role: p.role,
        name: p.name,
        inference_url,
        proxy_key,
    }))
}

#[derive(Deserialize)]
struct MachineCodeRequest {
    name: String,
    /// The server URL the machine reaches; default: the server's own ([`super::JoinTarget`]).
    #[serde(default)]
    url: Option<String>,
    /// `pinned` or `system` (needs a URL); default: the server's.
    #[serde(default)]
    trust: Option<String>,
    /// What the machine's setup script does ([`crate::fleet::setup`]).
    #[serde(default)]
    setup: crate::fleet::setup::SetupOptions,
    /// Only check that a code could be made (the caller is an admin, the request is valid):
    /// make none, and count none against the limit.
    #[serde(default)]
    check: bool,
}

/// The URL and trust a machine join code gets: the request's, else the server's
/// ([`super::JoinTarget`]).
fn code_target<'a>(
    state: &'a FleetState,
    req: &MachineCodeRequest,
) -> Result<(String, super::auth::CodeTrust<'a>), ApiError> {
    use super::auth::CodeTrust;
    let bad = |m: String| ApiError::new(StatusCode::BAD_REQUEST, m);
    let target = state.settings.join.as_ref();
    let current = target.map(|t| t.current());
    let system = match req.trust.as_deref() {
        None => match (&req.url, &current) {
            (None, Some((_, system))) => *system,
            _ => false,
        },
        Some("pinned") => false,
        Some("system") => true,
        Some(other) => return Err(bad(format!("unknown trust {other:?} (pinned or system)"))),
    };
    let url = req.url.clone().or_else(|| current.map(|(url, _)| url));
    if system {
        let url = url.ok_or_else(|| bad("system trust needs a url".into()))?;
        super::check_system_url(&url).map_err(|e| bad(e.to_string()))?;
        return Ok((url, CodeTrust::System));
    }
    let (Some(url), Some(t)) = (url, target) else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "this fleet server can't make pinned join codes; ask for system trust with a url",
        ));
    };
    if !url.starts_with("https://") {
        return Err(bad("url must be https://".into()));
    }
    Ok((url, CodeTrust::Pinned(t.fingerprint.as_str())))
}

#[derive(Deserialize)]
struct MachineRenameRequest {
    to: String,
}

/// `POST /fleet/v1/machines/{machine}/rename` (admin): call the machine something else
/// ([`super::rename`]). Answers what is left to do by hand.
async fn machine_rename(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(machine): Path<String>,
    Json(req): Json<MachineRenameRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use super::rename::RenameError;
    let p = admin_view(&state, &headers)?;
    let (s, old, new) = (state.clone(), machine.clone(), req.to.clone());
    let left = tokio::task::spawn_blocking(move || s.rename_machine(&old, &new))
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| {
            let status = match e {
                RenameError::Unknown(_) => StatusCode::NOT_FOUND,
                RenameError::Bad(_) => StatusCode::BAD_REQUEST,
                RenameError::Taken(_) | RenameError::Moving(_) => StatusCode::CONFLICT,
                RenameError::Failed(_) => StatusCode::INTERNAL_SERVER_ERROR,
            };
            ApiError::new(status, e.to_string())
        })?;
    tracing::info!(admin = %p.name, machine = %machine, to = %req.to, "fleet audit: machine renamed");
    Ok(Json(json!({ "machine": req.to, "left": left })))
}

/// `POST /fleet/v1/machines/join-code` (admin): a single-use machine join code, as
/// `pooltime server add-machine NAME` prints, valid for the usual 10 minutes, with the machine's
/// setup options kept for its setup script, and the one-liner that runs that script. Rate
/// limited per admin and logged (who asked, for which name; never the code).
async fn machine_join_code(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<MachineCodeRequest>,
) -> Result<Response, ApiError> {
    use super::auth::{valid_name, CodeTrust, JoinCode, JOIN_TTL};
    let p = authorize(&state, &headers, Role::Admin)?;
    // The daemon's own (plugin) tokens never enroll machines.
    if p.is_internal() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "this needs a joined admin view",
        ));
    }
    if !valid_name(&req.name) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "name must be 1-64 characters of letters, digits, `-`, `_` or `.`",
        ));
    }
    req.setup
        .validate()
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let (url, trust) = code_target(&state, &req)?;
    if req.check {
        return Ok(Json(json!({ "name": req.name, "url": url })).into_response());
    }
    if let Err(wait) = state.take_join_code(&p.name, Instant::now()) {
        tracing::warn!(admin = %p.name, machine = %req.name, "fleet audit: machine join code refused (rate limited)");
        let mut resp = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "too many join codes: at most {} every {} minutes",
                super::JOIN_CODE_LIMIT,
                super::JOIN_CODE_WINDOW.as_secs() / 60
            ),
        )
        .into_response();
        if let Ok(v) = HeaderValue::from_str(&wait.as_secs().max(1).to_string()) {
            resp.headers_mut().insert("retry-after", v);
        }
        return Ok(resp);
    }
    let setup = serde_json::to_string(&req.setup)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let code = state
        .auth
        .create_join_code_with(
            Role::Machine,
            &req.name,
            JOIN_TTL,
            &url,
            trust,
            Some(&setup),
        )
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let secret = JoinCode::decode(&code)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .code;
    let spki = match trust {
        CodeTrust::Pinned(_) => state.settings.join.as_ref().map(|t| t.spki.as_str()),
        CodeTrust::System => None,
    };
    tracing::info!(admin = %p.name, machine = %req.name, url = %url, "fleet audit: machine join code made");
    Ok(Json(json!({
        "name": req.name,
        "url": url,
        "code": code,
        "expires_in": JOIN_TTL.as_secs(),
        "script_path": crate::fleet::setup::script_path(&secret),
        "one_liner": crate::fleet::setup::one_liner(&url, &secret, spki.filter(|s| !s.is_empty()), &req.name),
    }))
    .into_response())
}

/// `GET /fleet/v1/join/{secret}/install.sh`: the setup script of an unused, unexpired machine
/// join code, the secret being the only authority. Fetching it doesn't use the code (the
/// script's `agent join` does). Anything else is a bare 404 that says nothing about why.
async fn setup_script(State(state): State<Shared>, Path(secret): Path<String>) -> Response {
    let not_found = || StatusCode::NOT_FOUND.into_response();
    // A secret is 32 hex digits; nothing else is looked up.
    if secret.len() != 32 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return not_found();
    }
    let Some(pending) = state.auth.pending_setup(&secret) else {
        return not_found();
    };
    let opts: crate::fleet::setup::SetupOptions = pending
        .setup
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    tracing::info!(machine = %pending.name, "fleet audit: machine setup script fetched");
    let spki = (!pending.system)
        .then(|| state.settings.join.as_ref().map(|t| t.spki.as_str()))
        .flatten()
        .filter(|s| !s.is_empty());
    let script = crate::fleet::setup::script(
        &pending.name,
        &pending.join_code,
        &opts,
        &crate::fleet::setup::Render::default(),
        spki,
    );
    (
        [
            ("content-type", "text/x-shellscript; charset=utf-8"),
            ("cache-control", "no-store"),
        ],
        script,
    )
        .into_response()
}

/// `DELETE /fleet/v1/join/{secret}`: drop an unused machine join code, by its secret alone (as
/// its setup script is fetched). The setup script calls it when its machine has joined already
/// under that name, so the code it carried can't join a second machine as this one. 204 when
/// one was dropped, else a bare 404.
async fn cancel_setup(State(state): State<Shared>, Path(secret): Path<String>) -> Response {
    if secret.len() != 32 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let name = state.auth.pending_setup(&secret).map(|p| p.name);
    match state.auth.cancel_setup(&secret) {
        Ok(true) => {
            tracing::info!(machine = %name.unwrap_or_default(), "fleet audit: unused machine join code dropped by its setup script");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::warn!(error = %e, "dropping a machine join code failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// An admin view's token (the daemon's own plugin tokens never update the fleet).
fn admin_view(state: &FleetState, headers: &HeaderMap) -> Result<super::auth::Principal, ApiError> {
    let p = authorize(state, headers, Role::Admin)?;
    if p.is_internal() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "this needs a joined admin view",
        ));
    }
    Ok(p)
}

/// `GET /fleet/v1/update` (admin view): the server's version, where its host goes, its last
/// self-update and the nudge being sent ([`ServerUpdate`]), for `pooltime fleet update`.
async fn update_status(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<crate::fleet::proto::ServerUpdate>, ApiError> {
    admin_view(&state, &headers)?;
    let agents = state.fleet_update().version;
    let policy = state.update_policy();
    let mut st = state
        .remote_update
        .status(&policy, agents, crate::util::now_ms())
        .await;
    st.keeps_ssh = state.settings.pairings.outlasts_restarts();
    st.rollout = Some(state.rollout_status());
    Ok(Json(st))
}

/// `POST /fleet/v1/update` (admin view): update the server's host to the newest release (or
/// the pin) in the background, and hurry every agent onto the fleet's version.
async fn update_now(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<crate::fleet::proto::UpdateRequest>,
) -> Result<Json<crate::fleet::proto::ServerUpdate>, ApiError> {
    let p = admin_view(&state, &headers)?;
    let agents = state.fleet_update().version;
    let policy = state.update_policy();
    let mut st = state
        .remote_update
        .request(&policy, agents, req.check, crate::util::now_ms())
        .await;
    st.keeps_ssh = state.settings.pairings.outlasts_restarts();
    st.rollout = Some(state.rollout_status());
    if !req.check {
        tracing::info!(
            admin = %p.name,
            action = st.action.as_deref().unwrap_or(""),
            target = st.target.as_deref().unwrap_or(""),
            "fleet audit: fleet update asked"
        );
    }
    Ok(Json(st))
}

/// `GET /fleet/v1/whoami` (any token): who the token is, the Claude Code profile ids the other
/// machines serve, so a machine can check its own profile groups with theirs, and the fleet's
/// version target (`update`, for `agent doctor`), and where the server is in its own network
/// (`direct`, [`crate::fleet::route`]).
async fn whoami(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = authenticate(&state, &headers)?;
    let mut ids: Vec<String> = state
        .snapshot()
        .machines
        .into_iter()
        .filter(|m| m.name != p.name)
        .flat_map(|m| m.profiles.into_iter().map(|pr| pr.id))
        .collect();
    ids.sort();
    ids.dedup();
    let mut said = json!({
        "name": p.name,
        "role": p.role,
        "fleet_profiles": ids,
        "update": if p.role == Role::Machine {
            state.fleet_update_for(&p.name)
        } else {
            state.fleet_update()
        },
    });
    if let Some(d) = state.settings.direct.as_ref().and_then(|d| d.said()) {
        said["direct"] = json!(d);
    }
    Ok(Json(said))
}

/// Record a machine's report. The answer is a [`ReportAnswer`]: the fleet's version target
/// and what else this machine is to know (an older agent ignores what it doesn't).
async fn report(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(report): Json<MachineReport>,
) -> Result<Response, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    // One just renamed reports under its old name until its agent has read the new one below.
    if report.machine != p.name && !state.auth.was_named(&p.name, &report.machine) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!(
                "this token is for machine {}, not {}",
                p.name, report.machine
            ),
        ));
    }
    state.record_versions(&p.name, &report);
    let machine = p.name.clone();
    let moves = report.moves.clone();
    let words = words::wanted(&state, &p.name, &report).await;
    state.registry().report(&p.name, report, Instant::now());
    if let Err(e) = state.settle_pins() {
        tracing::warn!("a new pin's place: {e:#}");
    }
    state.keep_news();
    state.bump();
    // Every report, even one listing none: a kept old copy no longer listed is gone.
    state.feed_moves(&p.name, moves);
    state.settle_removals(&machine, Instant::now());
    state.sample_weights(&p.name);
    let automated = state.registry().automated_on(&p.name);
    let (inference_relay, inference_relay_urls) = state.inference_relay();
    let answer = ReportAnswer {
        automated,
        cleanup: state.cleanup_times(&machine),
        machine: Some(machine.clone()),
        update: Some(state.fleet_update_for(&machine)),
        inference_relay,
        inference_relay_urls,
        words,
    };
    Ok(Json(answer).into_response())
}

/// An agent's long poll. One that sends `ack` gets acked delivery (see the registry); one that
/// doesn't (older) gets each command once. The answer's [`ACKS_HEADER`] tells the agent which.
/// A server a newer one has taken over from answers at once ([`super::Hosted::hand_over`]): the
/// agent's next poll reaches that one.
async fn poll_commands(
    State(state): State<Shared>,
    waits: Option<axum::Extension<super::Waits>>,
    headers: HeaderMap,
    Query(q): Query<CommandPoll>,
) -> Result<Response, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let acks = q.acks();
    if let Some(ids) = &acks {
        state.registry().ack(&p.name, ids);
    }
    let deadline = Instant::now() + Duration::from_secs(q.wait.min(60));
    // Each slice counts as a heartbeat, so a long wait never makes the machine look stale.
    let slice = (state.settings.stale_after / 3).max(Duration::from_millis(10));
    let mut ended = waits.map(|axum::Extension(w)| w.wait());
    let mut over = false;
    loop {
        let notify = state
            .registry()
            .touch(&p.name, Instant::now())
            .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "send a report first"))?;
        let cmds = if acks.is_some() {
            state.registry().deliver(&p.name)
        } else {
            state.registry().take_commands(&p.name)
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if !cmds.is_empty() || left.is_zero() || over {
            let mut resp = Json(cmds).into_response();
            if acks.is_some() {
                resp.headers_mut()
                    .insert(ACKS_HEADER, HeaderValue::from_static("1"));
            }
            return Ok(resp);
        }
        tokio::select! {
            _ = tokio::time::timeout(left.min(slice), notify.notified()) => {}
            () = async {
                if let Some(ended) = ended.as_mut() {
                    if ended.wait_for(|e| *e).await.is_ok() {
                        return;
                    }
                }
                std::future::pending().await
            } => over = true,
        }
    }
}

async fn command_result(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(result): Json<CommandResult>,
) -> Result<StatusCode, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    if state.complete(&p.name, &id, result) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no such pending command (already answered or timed out)",
        ))
    }
}

/// On a file's answer, the file the agent really read when it is not the one asked for:
/// absolute, percent-encoded.
pub const FILE_PATH_HEADER: &str = "x-pooltime-path";
/// On the answer to a request for part of a file (`offset`), the whole file's size in bytes;
/// absent when the agent sent the whole file (older agents do).
pub const FILE_SIZE_HEADER: &str = "x-pooltime-size";
/// On a file's answer, the machine it came from when that is not the one asked
/// ([`elsewhere`]): percent-encoded.
pub const FILE_MACHINE_HEADER: &str = "x-pooltime-machine";
/// With [`FILE_MACHINE_HEADER`], the session there that the file was read for: what a page names
/// is asked for with this one.
pub const FILE_SESSION_HEADER: &str = "x-pooltime-session";

#[derive(Deserialize)]
struct FileQuery {
    path: String,
    /// The session the view reads, whose transcript's references it may open too.
    #[serde(default)]
    session: Option<String>,
    /// Only the part of the file from here (and at most `len` bytes of it).
    #[serde(default)]
    offset: Option<u64>,
    #[serde(default)]
    len: Option<u64>,
}

/// `path` on `machine`, or its part `span` (offset, length), for a request that came at `since`; and the
/// other machine and session it came from, if it is not there ([`elsewhere`]).
async fn read_file(
    state: &FleetState,
    machine: &str,
    path: &str,
    session_id: Option<String>,
    span: (Option<u64>, Option<u64>),
    since: Instant,
) -> Result<(CommandResult, Option<(String, String)>), ApiError> {
    let command = Command::ReadFile {
        path: path.to_owned(),
        session_id,
        offset: span.0,
        len: span.1,
    };
    let Json(out) = run_command(state, machine.to_owned(), command).await?;
    let mut result = out.result;
    let mut from = None;
    if !result.ok && result.error.as_deref().is_some_and(elsewhere::is_missing) {
        match elsewhere::read(state, machine, path, span, since).await {
            Ok(found) => {
                result = found.result;
                from = Some((found.machine, found.session));
            }
            Err(e) => result.error = Some(e),
        }
    }
    if !result.ok {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            result.error.unwrap_or_else(|| "file unavailable".into()),
        ));
    }
    Ok((result, from))
}

/// `GET /fleet/v1/files/{machine}?path=[&session=][&offset=&len=]`: a file on that machine, or
/// part of it (see `Command::ReadFile`). When there is no such file there, it comes from the
/// machine where a session's folder holds that path ([`elsewhere`]).
async fn file(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(machine): Path<String>,
    Query(q): Query<FileQuery>,
) -> Result<Response, ApiError> {
    authorize(&state, &headers, Role::View)?;
    let since = Instant::now();
    let span = (q.offset, q.offset.and(q.len));
    let session = q.session.filter(|s| !s.is_empty());
    let (result, from) = read_file(&state, &machine, &q.path, session, span, since).await?;
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(result.data.unwrap_or_default())
        .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "the agent sent a broken file"))?;
    let mut resp = ([("content-type", "application/octet-stream")], bytes).into_response();
    if let Some(size) = result.size {
        resp.headers_mut()
            .insert(FILE_SIZE_HEADER, HeaderValue::from(size));
    }
    // The file really read, when the agent found it elsewhere than asked (percent-encoded).
    if let Some(at) = result.path.filter(|p| !p.is_empty()) {
        if let Ok(v) = HeaderValue::from_str(&crate::cli::client::seg(&at)) {
            resp.headers_mut().insert(FILE_PATH_HEADER, v);
        }
    }
    if let Some((machine, session)) = from {
        for (name, said) in [
            (FILE_MACHINE_HEADER, machine),
            (FILE_SESSION_HEADER, session),
        ] {
            if let Ok(v) = HeaderValue::from_str(&crate::cli::client::seg(&said)) {
                resp.headers_mut().insert(name, v);
            }
        }
    }
    Ok(resp)
}

async fn sessions(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<Snapshot>, ApiError> {
    authorize(&state, &headers, Role::View)?;
    Ok(Json(state.snapshot()))
}

#[derive(Deserialize)]
struct EventsQuery {
    /// `zstd`: the stream comes compressed, so a list costs little more than what changed since
    /// the one before. Asked for here, not only by `Accept-Encoding`: phones and proxies set that
    /// on their own, and an app that didn't ask gets the plain stream it always got.
    #[serde(default)]
    encoding: Option<String>,
}

async fn events(
    State(state): State<Shared>,
    follows: Option<axum::Extension<super::Follows>>,
    headers: HeaderMap,
    Query(q): Query<EventsQuery>,
) -> Result<Response, ApiError> {
    authorize(&state, &headers, Role::View)?;
    let ending = super::Follows::ending(follows);
    // Any other encoding is one this server doesn't know: plain, as from an older server.
    let mut zstd = match q.encoding.as_deref() {
        Some("zstd") => crate::compress::StreamEncoder::new().ok(),
        _ => None,
    };
    let compressed = zstd.is_some();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, Infallible>>(8);
    let mut changed = state.changed.subscribe();
    tokio::spawn(async move {
        tokio::pin!(ending);
        let mut last: Arc<str> = Arc::from("");
        let mut sent_at = Instant::now();
        loop {
            let text = state.snapshot_json();
            let frame = if text != last {
                last = text.clone();
                Some(crate::sse::encode("snapshot", &text))
            } else if sent_at.elapsed() >= state.settings.sse_keepalive {
                // A comment: SSE parsers skip it, read timeouts see bytes.
                Some(Bytes::from_static(b": keepalive\n\n"))
            } else {
                None
            };
            if let Some(frame) = frame {
                let frame = match &mut zstd {
                    None => frame,
                    Some(z) => match z.push(&frame) {
                        Ok(f) => f,
                        // Half a message can't be taken back: the client connects again.
                        Err(e) => {
                            tracing::warn!("compressing an event stream: {e}");
                            return;
                        }
                    },
                };
                if tx.send(Ok(frame)).await.is_err() {
                    return;
                }
                sent_at = Instant::now();
            }
            // Staleness has no event of its own, so a tick re-checks the snapshot too.
            tokio::select! {
                _ = changed.changed() => {}
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                _ = tx.closed() => return,
                () = &mut ending => return,
            }
            // At most one snapshot per gap, so a burst of changes goes out as one; the first
            // change after a quiet spell goes at once (a new session shows without delay).
            tokio::time::sleep(SNAPSHOT_GAP.saturating_sub(sent_at.elapsed())).await;
        }
    });
    let body = Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    let mut resp = Response::new(body);
    resp.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    resp.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-cache"));
    if compressed {
        resp.headers_mut()
            .insert("content-encoding", HeaderValue::from_static("zstd"));
    }
    Ok(resp)
}

#[derive(Serialize)]
pub(crate) struct CommandOutcome {
    pub(crate) machine: String,
    pub(crate) result: CommandResult,
    /// A dispatch's placement: why the server picked `machine`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) placement: Option<crate::fleet::proto::Placement>,
}

/// Queue `command` for `machine` and wait for the agent's answer.
async fn run_command(
    state: &FleetState,
    machine: String,
    command: Command,
) -> Result<Json<CommandOutcome>, ApiError> {
    run_command_for(state, machine, command, state.settings.command_wait).await
}

/// [`run_command`], waiting up to `wait` for the answer ([`FleetState::call`]).
async fn run_command_for(
    state: &FleetState,
    machine: String,
    command: Command,
    wait: Duration,
) -> Result<Json<CommandOutcome>, ApiError> {
    match state.call(&machine, command, wait).await {
        Ok(result) => Ok(Json(CommandOutcome {
            machine,
            result,
            placement: None,
        })),
        Err(CallError::Enqueue(e)) => Err(e.into()),
        Err(CallError::Timeout) => Err(ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            format!("machine {machine} did not answer in time"),
        )),
    }
}

/// A new session: `POST /fleet/v1/dispatch`'s body, and what `fleet_start` asks for.
#[derive(Default, Deserialize)]
pub(crate) struct StartRequest {
    pub(crate) repo: String,
    pub(crate) name: String,
    pub(crate) prompt: String,
    pub(crate) machine: Option<String>,
    #[serde(default)]
    pub(crate) attach: bool,
    #[serde(default)]
    pub(crate) subdir: Option<String>,
    #[serde(default)]
    pub(crate) images: Vec<PastedImage>,
    #[serde(default)]
    pub(crate) model: Option<String>,
    /// The view's id for this start, echoed in the new session's row (`SessionInfo::client_ref`).
    #[serde(default)]
    pub(crate) client_ref: Option<String>,
    /// The Claude Code profile to start in; absent means the machine's default.
    #[serde(default)]
    pub(crate) profile: Option<String>,
    /// Start with no project, in a new folder of the session's own on the machine (`repo` is
    /// ignored); only machines listing [`capability::HOME_FOLDER`] take it.
    #[serde(default)]
    pub(crate) folder: bool,
    /// `claude --bg --effort`; only machines listing [`capability::SESSION_MODEL`] take it.
    #[serde(default)]
    pub(crate) effort: Option<String>,
    /// What it will do (`light` or `build`); absent: `light` for an automated one, else as its
    /// project's weight says.
    #[serde(default)]
    pub(crate) work: Option<super::placement::Work>,
    /// It gets no tool that runs or changes anything. The server's own to say ([`setup`]).
    #[serde(skip)]
    pub(crate) read_only: bool,
    /// What its owner was told that the start does first.
    #[serde(skip)]
    pub(crate) prepare: Option<crate::fleet::proto::Prepare>,
}

/// Who asks for a new session, which decides where it may go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartOrigin {
    /// A view (`POST /fleet/v1/dispatch`): any machine that can take it.
    View,
    /// A session through `fleet_start`: only machines that accept such starts
    /// ([`capability::PEERS_STARTS`]) and serve the request's profile. An automated one that
    /// names no machine goes to a remote one: the user's own may go offline.
    Fleet { automated: bool },
}

/// How long a start that clones the repo first may take ([`crate::fleet::agent::clone`]).
pub const CLONE_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

async fn dispatch(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<StartRequest>,
) -> Result<Json<CommandOutcome>, ApiError> {
    let who = authorize(&state, &headers, Role::View)?;
    let speaker = words::speaker(&who, &headers);
    start_noted(&state, req, StartOrigin::View, speaker)
        .await
        .map(Json)
}

/// [`start_session`], with a note of whose words the session starts with. Not in a task of its own: a
/// start whose caller goes away is withdrawn. Its note then stays, as the session may have started.
async fn start_noted(
    state: &FleetState,
    req: StartRequest,
    origin: StartOrigin,
    speaker: super::lists::Speaker,
) -> Result<CommandOutcome, ApiError> {
    let told = words::tell(state, speaker, "", &req.prompt, None).await?;
    let out = start_session(state, req, origin).await;
    match &out {
        Ok(o) if o.result.ok => {
            let id = o.result.session.as_ref().map(|s| s.session_id.clone());
            let id = id.or_else(|| o.result.session_id.clone());
            words::started(state, told, id.unwrap_or_default()).await;
        }
        // It may have started all the same.
        Err(e) if e.0 == StatusCode::GATEWAY_TIMEOUT => {}
        _ => words::went(state, told, false).await,
    }
    out
}

/// Start a session: place it (as `origin` allows), queue the dispatch and wait for the agent's
/// answer.
pub(crate) async fn start_session(
    state: &FleetState,
    req: StartRequest,
    origin: StartOrigin,
) -> Result<CommandOutcome, ApiError> {
    use crate::fleet::claude::actions::valid_model;
    let bad = |m: String| ApiError::new(StatusCode::BAD_REQUEST, m);
    not_blank(&req.prompt, "a prompt")?;
    if let Some(m) = req.model.as_deref().filter(|m| !m.trim().is_empty()) {
        if !valid_model(m) {
            return Err(bad(format!("invalid model name {m:?}")));
        }
    }
    if let Some(e) = req.effort.as_deref().filter(|e| !e.trim().is_empty()) {
        if !crate::fleet::proto::valid_effort(e) {
            return Err(bad(format!(
                "invalid effort {e:?}: low, medium, high, xhigh, max or default"
            )));
        }
    }
    if let Some(r) = req.client_ref.as_deref() {
        if !crate::fleet::proto::valid_client_ref(r) {
            return Err(bad(format!("invalid client_ref {r:?}")));
        }
    }
    state.refresh_weights();
    let profile = req.profile.as_deref().is_some_and(|p| !p.trim().is_empty());
    // Every capability the start needs: an agent without one would refuse it, or quietly
    // start it otherwise (in its default profile, on its default model or effort).
    let mut needs = vec![capability::DISPATCH];
    if req.folder {
        needs.push(capability::HOME_FOLDER);
    }
    if profile {
        needs.push(capability::PROFILES);
    }
    if req.model.as_deref().is_some_and(|m| !m.trim().is_empty()) {
        needs.push(capability::MODEL);
    }
    if req
        .effort
        .as_deref()
        .is_some_and(|e| !e.trim().is_empty() && e != "default")
    {
        needs.push(capability::SESSION_MODEL);
    }
    if !req.images.is_empty() {
        needs.push(capability::IMAGES);
    }
    if req.read_only {
        // It is told its news as another session's message is.
        needs.extend([capability::ASSISTANTS, capability::PEERS_INBOUND]);
    }
    if req.prepare.is_some() {
        needs.push(capability::ASSISTANT_CHECK);
    }
    let wanted_profile = req.profile.clone().unwrap_or_default();
    let target = match super::placement::parse_target(req.machine.as_deref()) {
        super::placement::Target::Auto if origin == (StartOrigin::Fleet { automated: true }) => {
            super::placement::Target::Location(crate::fleet::proto::MachineLocation::Remote)
        }
        super::placement::Target::Auto => state.registry().default_target(),
        named => named,
    };
    let work = req.work.unwrap_or(match origin {
        StartOrigin::Fleet { automated: true } => super::placement::Work::Light,
        _ => super::placement::Work::ByProject,
    });
    let named = matches!(target, super::placement::Target::Machine(_));
    let repo = if req.folder {
        super::placement::FOLDER
    } else {
        req.repo.as_str()
    };
    let has_repo = |r: &MachineReport| super::placement::has_repo(r, repo);
    let allowed = |r: &MachineReport| match origin {
        // Only a machine that serves the profile asked for is picked (an older agent that
        // doesn't list its profiles: one with a copy of the repo); one named is told so by its
        // agent.
        StartOrigin::View => {
            named
                || !profile
                || (r.profiles.is_empty() && has_repo(r))
                || r.profiles.iter().any(|p| p.id == wanted_profile.trim())
        }
        StartOrigin::Fleet { .. } => {
            r.capabilities.iter().any(|c| c == capability::PEERS_STARTS)
                && super::peers::serves(r, &wanted_profile)
        }
    };
    // The answer of a picked machine that couldn't clone the repo: the session then goes to one
    // that has a copy, if any.
    let mut failed: Option<CommandOutcome> = None;
    // Both tries together answer before a view or the phone gives up on a start.
    let deadline = Instant::now() + state.settings.command_wait.max(CLONE_WAIT);
    // A project no machine has is cloned only where someone asked for it: a mistyped one isn't
    // fetched and trusted on a machine nobody named.
    if req.machine.is_none() && !req.folder && !state.registry().knows_repo(repo) {
        return Err(super::placement::PlacementError::NoRepo {
            machine: None,
            repo: repo.to_owned(),
        }
        .into());
    }
    loop {
        // Place and queue under one lock, so the next dispatch counts this one.
        let (placed, id, rx, cloning) = {
            let mut reg = state.registry();
            let now = Instant::now();
            let usable = |r: &MachineReport| allowed(r) && (failed.is_none() || has_repo(r));
            let placed = match reg.place_among(repo, target, work, &needs, now, &usable) {
                Ok(p) => p,
                Err(e) => return failed.ok_or_else(|| e.into()),
            };
            let (clone, name_there) = if req.folder {
                (None, String::new())
            } else {
                let clone = reg.clone_for(&placed.machine, &req.repo);
                let there = reg
                    .repo_name(&placed.machine, &req.repo)
                    .unwrap_or_else(|| req.repo.clone());
                (clone, there)
            };
            let cloning = clone.is_some();
            let command = Command::Dispatch {
                repo: name_there,
                name: req.name.clone(),
                prompt: req.prompt.clone(),
                attach: req.attach,
                subdir: req.subdir.clone(),
                images: req.images.clone(),
                model: req.model.clone().filter(|m| !m.trim().is_empty()),
                client_ref: req.client_ref.clone(),
                profile: req.profile.clone().filter(|p| !p.trim().is_empty()),
                clone,
                folder: req.folder,
                effort: req
                    .effort
                    .clone()
                    .filter(|e| !e.trim().is_empty() && e != "default"),
                read_only: req.read_only,
                prepare: req.prepare.clone(),
            };
            let (id, rx) = reg
                .enqueue_placed(&placed, command, now)
                .map_err(ApiError::from)?;
            (placed, id, rx, cloning)
        };
        if let Some(w) = &placed.warning {
            tracing::warn!(machine = %placed.machine, "placement: {w}");
        }
        let machine = placed.machine.clone();
        // A clone first takes longer than a start (`clone::START_BUDGET` on the agent).
        let wait = if cloning {
            state.settings.command_wait.max(CLONE_WAIT)
        } else {
            state.settings.command_wait
        }
        .min(deadline.saturating_duration_since(Instant::now()));
        let result = match state.await_result(id, rx, wait, true).await {
            Ok(result) => result,
            Err(CallError::Enqueue(e)) => return Err(e.into()),
            Err(CallError::Timeout) => {
                return Err(ApiError::new(
                    StatusCode::GATEWAY_TIMEOUT,
                    format!("machine {machine} did not answer in time"),
                ))
            }
        };
        if result.ok {
            let id = result
                .session
                .as_ref()
                .map(|s| s.session_id.clone())
                .or_else(|| result.session_id.clone())
                .unwrap_or_default();
            state
                .registry()
                .note_placement(&id, placed.clone(), Instant::now());
            state.bump();
        }
        let retry = !result.ok && result.clone_failed && cloning && !named && failed.is_none();
        if retry {
            tracing::warn!(
                machine = %machine,
                error = %result.error.as_deref().unwrap_or(""),
                "placement: the machine could not clone the repo; trying one that has it"
            );
        }
        let outcome = CommandOutcome {
            machine,
            result,
            placement: Some(placed),
        };
        if !retry {
            return Ok(outcome);
        }
        failed = Some(outcome);
    }
}

#[derive(Deserialize)]
struct PinRequest {
    pinned: bool,
}

#[derive(Deserialize)]
struct AutomatedRequest {
    automated: bool,
}

#[derive(Deserialize)]
struct NeedsYouRequest {
    dismiss: bool,
    /// The `since` of the flag it is for; the one that shows without it.
    since: Option<u64>,
}

#[derive(Deserialize)]
struct RenameRequest {
    name: String,
}

#[derive(Deserialize)]
struct OrderRequest {
    order: u64,
}

#[derive(Deserialize)]
struct PinOrderRequest {
    to: u32,
}

#[derive(Deserialize, Default)]
struct PeekRequest {
    #[serde(default)]
    tools: Option<u32>,
    /// Also what the session showed, and what goes with its last message.
    #[serde(default)]
    shown: bool,
}

#[derive(Deserialize)]
struct ModelRequest {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

#[derive(Deserialize)]
struct ReplyRequest {
    text: String,
    #[serde(default)]
    images: Vec<PastedImage>,
    /// The view's own id for it, the same each time it is sent.
    #[serde(default)]
    send_id: Option<String>,
    /// It was sent before, first this long ago.
    #[serde(default)]
    tried_ms_ago: Option<u64>,
    /// The open dialog it is for, and no other.
    #[serde(default)]
    dialog: Option<String>,
    /// An answer to each of that dialog's questions. `text` says the same, for a machine where
    /// they can't go in one by one.
    #[serde(default)]
    answers: Vec<crate::fleet::dialog::DialogAnswer>,
    /// What the owner had before them when they gave `answers`: those go into the dialog that asks
    /// just that, or nowhere, and `text` isn't used. Only from the owner's own views.
    #[serde(default)]
    shown: Option<Vec<crate::fleet::dialog::Shown>>,
    /// The session's message that `answers` are for, and its line that asks: they go there as the
    /// owner's next message while that one is its last, or nowhere, and `text` isn't used. Only from
    /// the owner's own views.
    #[serde(default)]
    after: Option<crate::fleet::after::After>,
}

/// `id` as a reply's own id, or a 400.
fn send_id(id: Option<String>) -> Result<Option<String>, ApiError> {
    let fits = |id: &String| {
        (1..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    match id {
        Some(id) if !fits(&id) => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "send_id must be 1 to 64 letters, digits or dashes",
        )),
        id => Ok(id),
    }
}

/// `body` as `T`, or a 400 naming the expected shape.
fn json_body<T: serde::de::DeserializeOwned>(body: &[u8], shape: &str) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("this needs a JSON body like {shape}"),
        )
    })
}

fn not_blank(value: &str, what: &str) -> Result<(), ApiError> {
    if value.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("{what} cannot be empty"),
        ));
    }
    Ok(())
}

/// `POST /fleet/v1/sessions/{id}/automated`: tag or untag a session. The server's own; nothing
/// goes to the session's machine.
fn tag_session(
    state: &FleetState,
    session_id: &str,
    body: &[u8],
) -> Result<CommandOutcome, ApiError> {
    let req: AutomatedRequest = json_body(body, r#"{"automated": true}"#)?;
    let machine = {
        let reg = state.registry();
        let now = Instant::now();
        reg.holder(session_id, now)
            .ok_or_else(|| no_holder(&reg, session_id, now))?
    };
    state.tag_by_owner(session_id, req.automated).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the tag couldn't be saved: {e:#}"),
        )
    })?;
    Ok(CommandOutcome {
        machine,
        result: crate::fleet::proto::CommandResult {
            ok: true,
            ..Default::default()
        },
        placement: None,
    })
}

/// `POST /fleet/v1/sessions/{id}/needs-you`: the owner dismisses the flag a session shows. The
/// server's own; nothing goes to the session's machine, which may be offline. With `since`, only
/// the flag that began then: fine, and nothing done, when another shows or none.
fn dismiss_flag(
    state: &FleetState,
    session_id: &str,
    body: &[u8],
) -> Result<CommandOutcome, ApiError> {
    let shape = r#"{"dismiss": true}"#;
    let req: NeedsYouRequest = json_body(body, shape)?;
    if !req.dismiss {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("this only takes {shape}"),
        ));
    }
    let row = state.registry().listed(session_id, Instant::now());
    let row =
        row.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no machine has that session"))?;
    let done = state.dismiss_flag(&row.info.session_id, req.since);
    done.map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("that couldn't be saved: {e:#}"),
        )
    })?;
    Ok(CommandOutcome {
        machine: row.machine,
        result: crate::fleet::proto::CommandResult {
            ok: true,
            ..Default::default()
        },
        placement: None,
    })
}

/// `POST /fleet/v1/sessions/{id}/news`: the owner saw the session's news, up to the one told at
/// `seen`. The server's own, as for a flag; fine when that was seen already.
async fn see_news(
    state: &Shared,
    session_id: &str,
    body: &[u8],
) -> Result<CommandOutcome, ApiError> {
    let req: crate::fleet::proto::NewsSeen = json_body(body, r#"{"seen": 1766966400000000}"#)?;
    let row = state.registry().listed(session_id, Instant::now());
    let row =
        row.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no machine has that session"))?;
    // To its end also when the caller hangs up: shown as seen, it must not go to a phone.
    let (state, id) = (state.clone(), row.info.session_id);
    let seen = tokio::spawn(async move { state.see_news(&id, req.seen).await });
    if let Err(e) = seen.await {
        tracing::warn!("news that was seen may still go to a phone: {e}");
    }
    Ok(CommandOutcome {
        machine: row.machine,
        result: crate::fleet::proto::CommandResult {
            ok: true,
            ..Default::default()
        },
        placement: None,
    })
}

/// Move a pinned session in the fleet's order, and in its own machine's pin list to match (what
/// `claude agents` there shows; the fleet's order holds even when that fails).
async fn move_pin(
    state: &FleetState,
    session_id: &str,
    body: &[u8],
) -> Result<CommandOutcome, ApiError> {
    use crate::fleet::proto::CommandResult;
    let req: PinOrderRequest = json_body(body, r#"{"to": 0}"#)?;
    let machine = {
        let reg = state.registry();
        let now = Instant::now();
        reg.holder(session_id, now)
            .ok_or_else(|| no_holder(&reg, session_id, now))?
    };
    let moved = state.move_pin(session_id, req.to).map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the order couldn't be saved: {e:#}"),
        )
    })?;
    let result = match moved {
        None => CommandResult::err("that session is not pinned"),
        Some(on_machine) => {
            if let Some(to) = on_machine {
                let command = Command::MovePin {
                    session_id: session_id.to_owned(),
                    to,
                };
                let wait = state.settings.command_wait;
                let why = match state.call(&machine, command, wait).await {
                    Ok(r) if r.ok => None,
                    Ok(r) => Some(r.error.unwrap_or_default()),
                    Err(CallError::Enqueue(e)) => Some(e.to_string()),
                    Err(CallError::Timeout) => Some("no answer in time".to_owned()),
                };
                if let Some(why) = why {
                    tracing::info!(%machine, "its own pin list keeps its order: {why}");
                }
            }
            CommandResult {
                ok: true,
                ..Default::default()
            }
        }
    };
    Ok(CommandOutcome {
        machine,
        result,
        placement: None,
    })
}

/// The answer to the removal of a session that can't be reached: the server does it later.
fn remove_later(
    session_id: &str,
    done: anyhow::Result<(String, String)>,
) -> Result<CommandOutcome, ApiError> {
    let (machine, note) = done.map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("the removal couldn't be saved: {e:#}"),
        )
    })?;
    Ok(CommandOutcome {
        machine,
        result: CommandResult {
            ok: true,
            session_id: Some(session_id.to_owned()),
            note: Some(note),
            ..CommandResult::default()
        },
        placement: None,
    })
}

async fn session_action(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((session_id, action)): Path<(String, String)>,
    body: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Result<Json<CommandOutcome>, ApiError> {
    let who = authorize(&state, &headers, Role::View)?;
    let body = body.map_err(|e| {
        let large = action == "reply" && e.status() == StatusCode::PAYLOAD_TOO_LARGE;
        let e = ApiError::new(e.status(), e.body_text());
        if large {
            e.coded(answers::REFUSED)
        } else {
            e
        }
    })?;
    // Named by another of its ids: the one it is reported under, which all of this goes by.
    let session_id = state
        .registry()
        .session_named(&session_id, Instant::now())
        .map_or(session_id, |s| s.info.session_id);
    if action == "automated" {
        return tag_session(&state, &session_id, &body).map(Json);
    }
    if action == "needs-you" {
        return dismiss_flag(&state, &session_id, &body).map(Json);
    }
    if action == "news" {
        return see_news(&state, &session_id, &body).await.map(Json);
    }
    if action == "remove" {
        if let Some(done) = state.remove_unreachable(&session_id, Instant::now()) {
            return remove_later(&session_id, done).map(Json);
        }
    }
    if action == "pin_order" {
        return move_pin(&state, &session_id, &body).await.map(Json);
    }
    let mut answers = Vec::new();
    let command = match action.as_str() {
        "stop" => Command::Stop {
            session_id: session_id.clone(),
        },
        "remove" => Command::Remove {
            session_id: session_id.clone(),
        },
        "respawn" => Command::Respawn {
            session_id: session_id.clone(),
        },
        "pin" => {
            let req: PinRequest = json_body(&body, r#"{"pinned": true}"#)?;
            Command::Pin {
                session_id: session_id.clone(),
                pinned: req.pinned,
            }
        }
        "rename" => {
            let req: RenameRequest = json_body(&body, r#"{"name": "new name"}"#)?;
            let name = crate::fleet::claude::actions::session_name(&req.name)
                .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
            Command::Rename {
                session_id: session_id.clone(),
                name,
            }
        }
        "order" => {
            let req: OrderRequest = json_body(&body, r#"{"order": 1796109369097}"#)?;
            Command::SetOrder {
                session_id: session_id.clone(),
                order: req.order,
            }
        }
        "peek" => {
            let req: PeekRequest = if body.is_empty() {
                PeekRequest::default()
            } else {
                json_body(&body, r#"{"tools": 12}"#)?
            };
            Command::Peek {
                session_id: session_id.clone(),
                tools: req.tools.map(|t| t.min(50)),
                shown: req.shown,
            }
        }
        "model" => {
            let req: ModelRequest = json_body(&body, r#"{"model": "sonnet", "effort": "low"}"#)?;
            let blank = |v: Option<String>| v.filter(|s| !s.trim().is_empty());
            let (model, effort) = (blank(req.model), blank(req.effort));
            crate::fleet::claude::model::check(model.as_deref(), effort.as_deref())
                .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
            Command::SetModel {
                session_id: session_id.clone(),
                model,
                effort,
            }
        }
        "reply" => {
            let req: ReplyRequest = json_body(&body, r#"{"text": "your reply"}"#)?;
            if req.after.is_some() {
                return reply_after(&state, (&who, &headers), &session_id, req).await;
            }
            not_blank(&req.text, "a reply")?;
            if !req.answers.is_empty() && req.dialog.as_deref().unwrap_or_default().is_empty() {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "answers need the dialog they are for",
                ));
            }
            if let Some(shown) = req.shown {
                // A program pooltime runs is not its owner's press.
                if words::speaker(&who, &headers) != super::lists::Speaker::Owner {
                    let why = "only the owner's own views can say what the owner was shown";
                    return Err(ApiError::new(StatusCode::FORBIDDEN, why));
                }
                let whole = !req.answers.is_empty() && req.images.is_empty();
                let (Some(id), true) = (send_id(req.send_id)?, whole) else {
                    return Err(ApiError::new(
                        StatusCode::BAD_REQUEST,
                        "answers to what was shown need `answers` and a `send_id`, and take no images",
                    ));
                };
                Command::Answer {
                    session_id: session_id.clone(),
                    dialog: req.dialog.unwrap_or_default(),
                    answers: req.answers,
                    images: Vec::new(),
                    send_id: Some(id),
                    tried_ms_ago: req.tried_ms_ago,
                    text: None,
                    one_text: false,
                    shown: Some(shown),
                }
            } else {
                answers = req.answers;
                Command::Reply {
                    session_id: session_id.clone(),
                    text: req.text,
                    images: req.images,
                    dialog: req.dialog,
                    send_id: send_id(req.send_id)?,
                    tried_ms_ago: req.tried_ms_ago,
                }
            }
        }
        "rewind" => {
            let req: crate::fleet::rewind::RewindRequest = json_body(
                &body,
                r#"{"message_uuid": "...", "mode": "conversation" | "code" | "both"}"#,
            )?;
            not_blank(&req.message_uuid, "message_uuid")?;
            Command::Rewind {
                session_id: session_id.clone(),
                message_uuid: req.message_uuid,
                mode: req.mode.as_str().to_owned(),
                force: req.force,
                dry_run: req.dry_run,
            }
        }
        _ => {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "unknown session action",
            ))
        }
    };
    // Also where it doesn't arrive.
    if let Command::Reply {
        dialog: Some(dialog),
        ..
    }
    | Command::Answer { dialog, .. } = &command
    {
        words::begun(&state, &session_id, dialog).await;
    }
    let machine = {
        let reg = state.registry();
        let now = Instant::now();
        reg.holder(&session_id, now).ok_or_else(|| {
            let e = no_holder(&reg, &session_id, now);
            let away = action == "reply" && reg.offline_holder(&session_id, now).is_some();
            let again = matches!(
                command,
                Command::Reply {
                    tried_ms_ago: Some(_),
                    ..
                } | Command::Answer {
                    tried_ms_ago: Some(_),
                    ..
                }
            );
            match (away, again) {
                (true, true) => unsure(e.message()),
                (true, false) => e.coded(answers::TRY_AGAIN),
                (false, _) => e,
            }
        })?
    };
    // Stopping, restoring, cutting and restarting a long session takes a while: wait for the
    // whole of the agent's budget for it, so the view gets the answer (and its prompt) rather
    // than a timeout.
    let wait = match command {
        Command::Rewind { dry_run: false, .. } => state
            .settings
            .command_wait
            .max(crate::fleet::claude::rewind::ANSWER_WAIT),
        _ => state.settings.command_wait,
    };
    // Pinned anew or unpinned: its old place among the pins is gone.
    let repinned = match &command {
        Command::Pin { pinned, .. } => state
            .registry()
            .session(&session_id, Instant::now())
            .is_some_and(|s| s.info.pinned != *pinned),
        _ => false,
    };
    let out = match command {
        command @ Command::Reply { .. } => {
            let told = state.registry().news_at(&session_id);
            let speaker = words::speaker(&who, &headers);
            let Command::Reply { text, dialog, .. } = &command else {
                unreachable!("it is a reply");
            };
            // As with a start, the note stays where the view goes away before it is known what came of it.
            let noted = words::tell(&state, speaker, &session_id, text, dialog.as_deref()).await?;
            let out = view_reply(&state, machine, &session_id, command, &answers, wait).await;
            let sent = match &out {
                Ok(o) => o.result.ok || answers::unsure(&o.result),
                Err(e) => e.0 == StatusCode::GATEWAY_TIMEOUT,
            };
            words::went(&state, noted, sent).await;
            if out.as_ref().is_ok_and(|o| o.result.ok) {
                state.wrote_to(&session_id, told);
            }
            out
        }
        command @ Command::Answer { .. } => {
            let told = state.registry().news_at(&session_id);
            let (st, to, by) = (state.clone(), machine.clone(), who.name.clone());
            // Its own task: a view that goes away doesn't keep the answer from being noted.
            let sent = tokio::spawn(async move {
                let its = match &command {
                    Command::Answer {
                        session_id,
                        dialog,
                        answers,
                        shown: Some(shown),
                        ..
                    } => Some((
                        session_id.clone(),
                        dialog.clone(),
                        (answers.clone(), shown.clone()),
                    )),
                    _ => None,
                };
                let sent = answers::answer_as_shown(&st, &to, command, wait).await;
                // Only what has arrived: one that was refused leaves its question open.
                if let (Ok(_), Some((session, dialog, said))) = (&sent, its) {
                    words::landed(&st, &session, &dialog).await;
                    words::pressed(&st, &by, session, dialog, said).await;
                }
                sent
            });
            let sent = sent
                .await
                .unwrap_or_else(|_| Err(unsure("the server failed while it was sent")));
            let outcome = match &sent {
                Ok(_) => "taken",
                Err(e) => e.code().unwrap_or("unsure"),
            };
            tracing::info!(session = %session_id, by = %who.name, outcome, "the owner's answer to a dialog");
            sent.map(|result| {
                state.wrote_to(&session_id, told);
                Json(CommandOutcome {
                    machine,
                    result,
                    placement: None,
                })
            })
        }
        command => run_command_for(&state, machine, command, wait).await,
    };
    if repinned && out.as_ref().is_ok_and(|o| o.result.ok) {
        if let Err(e) = state.forget_pin_place(&session_id) {
            tracing::warn!("a pin's old place: {e:#}");
        }
    }
    out
}

/// The owner's answer to what the session asked in its text. It has no way from here to any other reply.
async fn reply_after(
    state: &Shared,
    (who, headers): (&Principal, &HeaderMap),
    session_id: &str,
    req: ReplyRequest,
) -> Result<Json<CommandOutcome>, ApiError> {
    // A program pooltime runs is not its owner's press.
    if words::speaker(who, headers) != super::lists::Speaker::Owner {
        let why = "only the owner's own views can answer what a session asked in its text";
        return Err(ApiError::new(StatusCode::FORBIDDEN, why));
    }
    let bad = |why: &str| ApiError::new(StatusCode::BAD_REQUEST, why);
    let alone = req.dialog.is_none() && req.shown.is_none() && req.images.is_empty();
    let (Some(after), true) = (req.after, alone) else {
        return Err(bad(
            "`after` goes with no `dialog`, no `shown` and no images",
        ));
    };
    let (Some(send_id), Ok([answer])) = (
        send_id(req.send_id)?,
        <[crate::fleet::dialog::DialogAnswer; 1]>::try_from(req.answers),
    ) else {
        return Err(bad("`after` needs a `send_id` and one answer"));
    };
    let says = crate::fleet::after::answered(&answer).is_some();
    if after.id.is_empty() || !says || answer.question != after.line {
        return Err(bad(
            "`after` needs the message's id, and an answer to its `line`: one pick, or words",
        ));
    }
    let tried = req.tried_ms_ago;
    let command = Command::ReplyAfter {
        session_id: session_id.to_owned(),
        after,
        answer,
        send_id,
        tried_ms_ago: req.tried_ms_ago,
    };
    let machine = {
        let reg = state.registry();
        let now = Instant::now();
        reg.holder(session_id, now).ok_or_else(|| {
            let e = no_holder(&reg, session_id, now);
            match (tried, reg.offline_holder(session_id, now).is_some()) {
                (Some(_), true) => unsure(e.message()),
                (Some(ago), false) => answers::gone(ago, e.message()),
                (None, true) => e.coded(answers::TRY_AGAIN),
                (None, false) => e,
            }
        })?
    };
    let told = state.registry().news_at(session_id);
    let wait = state.settings.command_wait;
    let sent = answers::answer_after(state, &machine, command, tried, wait).await;
    let outcome = match &sent {
        Ok(_) => "taken",
        Err(e) => e.code().unwrap_or("unsure"),
    };
    tracing::info!(session = %session_id, by = %who.name, outcome, "the owner's answer to a message");
    sent.map(|result| {
        state.wrote_to(session_id, told);
        Json(CommandOutcome {
            machine,
            result,
            placement: None,
        })
    })
}

/// A view's reply: `answers` to the dialog it names, each to its question, or else the text.
/// Refused with a code where a view that keeps the reply can tell what to do with it: the dialog
/// is over, [`answers::REFUSED`] or [`answers::TRY_AGAIN`]. `504`: nobody knows whether the session has it.
async fn view_reply(
    state: &Shared,
    machine: String,
    session_id: &str,
    command: Command,
    answers: &[crate::fleet::dialog::DialogAnswer],
    wait: Duration,
) -> Result<Json<CommandOutcome>, ApiError> {
    use crate::fleet::proto::{FOLDER_GONE, IMAGE_REFUSED, ONLY_THERE, PLAN_ONLY_THERE};
    let Command::Reply {
        images,
        dialog,
        send_id,
        tried_ms_ago,
        text,
        ..
    } = &command
    else {
        unreachable!("only called for a reply");
    };
    let (once, again) = (send_id.is_some(), tried_ms_ago.is_some());
    let mut over = None;
    if let (Some(dialog), false) = (
        dialog.as_deref().filter(|d| !d.is_empty()),
        answers.is_empty(),
    ) {
        let its = answers::Its {
            dialog,
            send_id: send_id.as_deref(),
            tried_ms_ago: *tried_ms_ago,
            text: Some(text),
            one_text: false,
        };
        match answers::give_answers(state, &machine, session_id, (answers, images), its).await {
            Ok(true) => {
                words::landed(state, session_id, dialog).await;
                return Ok(Json(CommandOutcome {
                    machine,
                    result: CommandResult {
                        ok: true,
                        session_id: Some(session_id.to_owned()),
                        ..CommandResult::default()
                    },
                    placement: None,
                }));
            }
            Ok(false) => {}
            // Unless it was their text that answered it: the machine knows.
            Err(e) if again && answers::is_over(&e) => over = Some(e),
            Err(e) if again && answers::not_looked_for(&e) => return Err(unsure(e.message())),
            // As a text that the machine could not deliver.
            Err(e) if e.0 == StatusCode::BAD_GATEWAY => {
                return Ok(Json(CommandOutcome {
                    machine,
                    result: CommandResult::err(e.message()),
                    placement: None,
                }))
            }
            Err(e) => return Err(e),
        }
    }
    let for_dialog = dialog.is_some();
    let passing = |why: String| ApiError::new(StatusCode::CONFLICT, why).coded(answers::TRY_AGAIN);
    let result = match state.call(&machine, command, wait).await {
        Ok(r) => r,
        Err(CallError::Enqueue(e @ super::registry::EnqueueError::Offline(_))) => {
            return Err(match again {
                true => unsure(&e.to_string()),
                false => passing(e.to_string()),
            })
        }
        Err(CallError::Enqueue(e)) => return Err(e.into()),
        Err(CallError::Timeout) => {
            return Err(ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                format!("machine {machine} did not answer in time"),
            ))
        }
    };
    if for_dialog && answers::moved_on(&result) {
        return Err(over.unwrap_or_else(answers::dialog_over));
    }
    match result.error.as_deref() {
        Some(_) if once && answers::unsure(&result) => Err(unsure("it did not say")),
        // Also for one sent before: its machine looked for it first.
        Some(why) if once && !result.ok && passes(why) => Err(passing(why.to_owned())),
        Some(why)
            if once
                && !result.ok
                && [FOLDER_GONE, IMAGE_REFUSED, ONLY_THERE, PLAN_ONLY_THERE]
                    .iter()
                    .any(|w| why.contains(w)) =>
        {
            Err(ApiError::new(StatusCode::CONFLICT, why).coded(answers::REFUSED))
        }
        _ => Ok(Json(CommandOutcome {
            machine,
            result,
            placement: None,
        })),
    }
}

/// Nobody knows whether the session has a reply: also when one that was sent before can't be asked
/// about now, as it may have arrived then.
fn unsure(why: &str) -> ApiError {
    ApiError::new(
        StatusCode::GATEWAY_TIMEOUT,
        format!("the session may have the reply already, and nobody can tell now: {why}"),
    )
}

/// Whether what kept a machine from delivering a reply is over by itself after a while.
fn passes(why: &str) -> bool {
    [
        // `claude::lock`: a move, a rewind, a restart.
        "while it moves to",
        "is being moved to",
        "try again when",
        // `claude::reply` and `claude::actions`: a session that was not up in time.
        "gave up waiting for the session",
        "no time left to send",
        "took too long",
        // `agent::replies`: a full disk, say.
        "keep replies.json",
    ]
    .iter()
    .any(|w| why.contains(w))
}

/// Calls an admin may make on the pool this server runs in: its status and usage, signing
/// accounts in, its client keys, and inference ([`pool_inference`]).
fn pool_call_allowed(method: &axum::http::Method, path: &str) -> bool {
    if pool_inference(method, path) {
        return true;
    }
    let segs: Vec<&str> = path.split('/').collect();
    match (method.as_str(), segs.as_slice()) {
        ("GET", ["api", "v1", "status"]) => true,
        ("GET", ["api", "v1", "analytics", "burn" | "projects"]) => true,
        ("POST", ["api", "v1", "accounts", id, "login"]) => !id.is_empty(),
        ("GET", ["api", "v1", "signin", id]) => !id.is_empty(),
        ("POST", ["api", "v1", "signin", id, "code" | "bind"]) => !id.is_empty(),
        ("GET" | "POST", ["api", "v1", "keys"]) => true,
        ("DELETE", ["api", "v1", "keys", name]) => crate::fleet::server::auth::valid_name(name),
        _ => false,
    }
}

/// Inference an admin may send through the pool (the phone app's chat): messages and the model
/// list. Made as the fleet client `view:<name>`, never with the management key.
fn pool_inference(method: &axum::http::Method, path: &str) -> bool {
    matches!(
        (method.as_str(), path),
        ("POST", "v1/messages") | ("GET", "v1/models")
    )
}

/// `/fleet/v1/pool/<path>`: an admin's call, made on the pool's own router in-process. Only
/// [`pool_call_allowed`] paths pass. Management calls carry the pool's management key; inference
/// carries no credential at all, only the [`FleetClient`] request extension the pool's proxy-key
/// check accepts. The body is passed on as a stream, and so is the response (SSE).
async fn pool(
    State(state): State<Shared>,
    Path(rest): Path<String>,
    req: Request,
) -> Result<Response, ApiError> {
    let principal = authorize(&state, req.headers(), Role::Admin)?;
    let Some(pool) = state.pool.get() else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "this fleet server does not run inside a pool (`pooltime serve` with [fleet])",
        ));
    };
    if !pool_call_allowed(req.method(), &rest) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("{} /{rest} is not open to the fleet", req.method()),
        ));
    }
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    // A fresh request: this route's extensions (its path parameters) must not reach the pool's.
    let inference = pool_inference(req.method(), &rest);
    let (parts, body) = req.into_parts();
    let mut req = Request::builder()
        .method(parts.method)
        .uri(format!("/{rest}{query}"))
        .body(body)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "bad path"))?;
    *req.headers_mut() = parts.headers;
    let headers = req.headers_mut();
    headers.remove(axum::http::header::ORIGIN);
    let bad = |_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "bad pool address or key");
    headers.insert(
        axum::http::header::HOST,
        HeaderValue::from_str(&pool.host).map_err(bad)?,
    );
    if inference {
        // The fleet token and protocol header stay here: inference headers go on upstream.
        headers.remove(axum::http::header::AUTHORIZATION);
        headers.remove("x-api-key");
        headers.remove(VERSION_HEADER);
        req.extensions_mut()
            .insert(FleetClient(format!("view:{}", principal.name)));
    } else {
        headers.insert(
            axum::http::header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", pool.mgmt_key)).map_err(bad)?,
        );
    }
    use tower::ServiceExt;
    Ok(pool.router.clone().oneshot(req).await.into_response())
}

fn internal(e: anyhow::Error) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

#[derive(Deserialize)]
struct StartOnSet {
    start_on: String,
}

/// Set where a new session that names no machine goes: admins only; written to `config.toml`.
/// Answers what is in use now, as [`Snapshot::start_on`](crate::fleet::proto::Snapshot) has it.
async fn start_on_set(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<StartOnSet>,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&state, &headers, Role::Admin).map_err(|e| match e.0 {
        StatusCode::FORBIDDEN => ApiError::new(
            StatusCode::FORBIDDEN,
            "only an admin view can change this: run it where `pooltime view` is an admin",
        ),
        _ => e,
    })?;
    let on =
        StartOn::parse(&req.start_on).map_err(|m| ApiError::new(StatusCode::BAD_REQUEST, m))?;
    state.set_start_on(on).map_err(internal)?;
    let now = state.registry().start_on();
    Ok(Json(serde_json::json!({ "start_on": now })))
}

/// Project weights next to what projects are seen to cost, with suggestions.
#[derive(Serialize)]
struct WeightsView {
    weights: Vec<super::weights::WeightRow>,
    /// An admin may set weights here (the server has a `config.toml` to write).
    can_apply: bool,
}

async fn weights_get(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<WeightsView>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    weights_view(&state, p.role == Role::Admin)
}

fn weights_view(state: &FleetState, admin: bool) -> Result<Json<WeightsView>, ApiError> {
    Ok(Json(WeightsView {
        weights: state.weight_rows().map_err(internal)?,
        can_apply: admin && state.settings.config.is_some(),
    }))
}

#[derive(Deserialize)]
struct WeightSet {
    project: String,
    /// `heavy`, `medium`, `light`, a number, or null to clear it (back to medium).
    weight: Option<serde_json::Value>,
}

/// Set a project's weight (an Apply): admins only; written to `config.toml`.
async fn weights_set(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<WeightSet>,
) -> Result<Json<WeightsView>, ApiError> {
    authorize(&state, &headers, Role::Admin)?;
    let bad = |m: String| ApiError::new(StatusCode::BAD_REQUEST, m);
    not_blank(&req.project, "a project")?;
    let weight = match req.weight {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => {
            Some(crate::config::ProjectWeight::parse(&s).map_err(bad)?)
        }
        Some(serde_json::Value::Number(n)) => Some(
            crate::config::ProjectWeight::checked(n.as_f64().unwrap_or(f64::NAN)).map_err(bad)?,
        ),
        Some(_) => {
            return Err(bad(
                "weight must be heavy, medium, light, a number or null".into()
            ))
        }
    };
    if state.settings.config.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "this fleet server has no config.toml to write",
        ));
    }
    let project = req.project.trim().to_owned();
    let st = state.clone();
    tokio::task::spawn_blocking(move || st.set_weight(&project, weight))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(|e| {
            tracing::warn!(error = %format!("{e:#}"), "fleet weights: could not save");
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not save the weight",
            )
        })?;
    tracing::info!(project = %req.project.trim(), weight = ?weight.map(|w| w.0), "fleet weight set");
    weights_view(&state, true)
}

/// `GET /fleet/v1/push`: whether pushes are on, what they announce, and the Firebase client
/// identifiers an app needs.
async fn push_get(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<PushConfigView>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    Ok(Json(PushConfigView {
        enabled: state.push.active(),
        events: state.push.cfg.events.clone(),
        android: state.push.cfg.android.clone(),
        registered: state.auth.push_count(&p).map_err(internal)?,
        devices: state.auth.push_count_all().map_err(internal)?,
    }))
}

#[derive(Deserialize)]
struct PushRegister {
    token: String,
    platform: String,
    /// The device's notification settings; absent from apps that predate them.
    #[serde(default)]
    prefs: Option<PushPrefs>,
}

#[derive(Deserialize)]
struct PushPrefsReq {
    token: String,
    prefs: PushPrefs,
}

#[derive(Deserialize)]
struct PushUnregister {
    token: String,
}

/// An FCM registration token as a device reports it: 1 to 4096 printable ASCII characters.
fn valid_push_token(token: &str) -> Result<(), ApiError> {
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "token must be 1-4096 printable ASCII characters",
        ));
    }
    Ok(())
}

/// `POST /fleet/v1/push/register`: remember this view's device token (also while pushes are off,
/// so turning them on later needs nothing from the phone) and its settings, echoed as stored.
async fn push_register(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    let req: PushRegister = json_body(&body, r#"{"token": "...", "platform": "android"}"#)?;
    valid_push_token(&req.token)?;
    let platform = Platform::parse(&req.platform).ok_or_else(|| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "platform must be \"android\" or \"ios\"",
        )
    })?;
    let prefs = req.prefs.map(PushPrefs::clamped);
    state
        .auth
        .push_register(&p, &req.token, platform, prefs.as_ref())
        .map_err(internal)?;
    // `prefs` echoes the settings as stored (null for a device without): an app that sees them
    // knows this server keeps them; one that does not (an older server) resends them later.
    Ok(Json(
        json!({ "enabled": state.push.active(), "prefs": prefs }),
    ))
}

/// `POST /fleet/v1/push/prefs`: replace the notification settings of one of this view's devices
/// (404 when it registered no such token). Answers the settings as stored.
async fn push_prefs(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    let req: PushPrefsReq = json_body(
        &body,
        r#"{"token": "...", "prefs": {"needs_input": true, "finished": true, "reminders": true, "reminder_minutes": 15}}"#,
    )?;
    valid_push_token(&req.token)?;
    let prefs = req.prefs.clamped();
    if !state
        .auth
        .push_set_prefs(&p, &req.token, &prefs)
        .map_err(internal)?
    {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "this view registered no such device: register it first",
        ));
    }
    Ok(Json(json!({ "prefs": prefs })))
}

/// `POST /fleet/v1/push/unregister`: forget this view's device token (idempotent).
async fn push_unregister(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    let req: PushUnregister = json_body(&body, r#"{"token": "..."}"#)?;
    valid_push_token(&req.token)?;
    state
        .auth
        .push_unregister(&p, &req.token)
        .map_err(internal)?;
    Ok(Json(json!({ "ok": true })))
}

/// `POST /fleet/v1/presence`: a view says whether its terminal has focus and how long since its
/// last input, every 30 s and on changes, so pushes wait while the owner is at it. Kept in memory
/// by view token and view process (`view`, a random id); nothing is logged per report.
async fn presence(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    let report: super::push::presence::Report =
        json_body(&body, r#"{"focused": true, "idle_ms": 0}"#)?;
    state.presence_report(&p.name, report);
    Ok(Json(json!({ "ok": true })))
}

/// `POST /fleet/v1/notify`: news for the owner from a session of the calling machine (its agent
/// called `PushNotification`). A session of another machine is answered as an unknown one. The
/// message is never logged.
async fn notify(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<NotifyAnswer>, ApiError> {
    let p = mcp::machine(&state, &headers, "notifications")?;
    let req: NotifyRequest = json_body(
        &body,
        r#"{"session_id": "…", "message": "Build 12 is green"}"#,
    )?;
    let row = state.registry().listed(&req.session_id, Instant::now());
    let row = row
        .filter(|s| s.machine == p.name)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "this machine has no such session"))?;
    // Its own task: a caller that gives up must not stop it between a push and its record.
    let news =
        tokio::spawn(
            async move { super::push::news(&state, &row.info.session_id, &req.message).await },
        );
    let delivered = news
        .await
        .map_err(|_| internal(anyhow::anyhow!("the push task failed")))?;
    Ok(Json(NotifyAnswer { delivered }))
}

async fn blobs() -> ApiError {
    ApiError::new(
        StatusCode::NOT_IMPLEMENTED,
        "blob transfer is not implemented",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;

    #[test]
    fn pool_passthrough_allows_chat_inference_and_management_reads_only() {
        assert!(pool_call_allowed(&Method::POST, "v1/messages"));
        assert!(pool_call_allowed(&Method::GET, "v1/models"));
        assert!(pool_inference(&Method::POST, "v1/messages"));
        assert!(pool_inference(&Method::GET, "v1/models"));
        assert!(!pool_call_allowed(&Method::GET, "v1/messages"));
        assert!(!pool_call_allowed(&Method::POST, "v1/models"));
        assert!(!pool_call_allowed(
            &Method::POST,
            "v1/messages/count_tokens"
        ));
        assert!(!pool_call_allowed(&Method::POST, "v1/messages/"));
        assert!(pool_call_allowed(&Method::GET, "api/v1/status"));
        assert!(!pool_inference(&Method::GET, "api/v1/status"));
        assert!(!pool_call_allowed(&Method::DELETE, "api/v1/accounts/a"));
        assert!(pool_call_allowed(&Method::GET, "api/v1/keys"));
        assert!(pool_call_allowed(&Method::POST, "api/v1/keys"));
        assert!(pool_call_allowed(&Method::DELETE, "api/v1/keys/ci"));
        assert!(!pool_call_allowed(&Method::DELETE, "api/v1/keys"));
        assert!(!pool_call_allowed(&Method::DELETE, "api/v1/keys/a/b"));
    }
}
