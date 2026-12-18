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
    capability, Command, CommandPoll, CommandResult, MachineReport, PastedImage, Snapshot,
    ACKS_HEADER, PROTOCOL_VERSION, VERSION_HEADER,
};
use crate::server::auth::{bearer_of, FleetClient};

mod assistant;
mod transcript;
mod uploads;

type Shared = Arc<FleetState>;

pub struct ApiError(StatusCode, String);

impl ApiError {
    pub(super) fn new(status: StatusCode, message: impl Into<String>) -> ApiError {
        ApiError(status, message.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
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
        .route("/fleet/v1/report", post(report))
        .route("/fleet/v1/commands", get(poll_commands))
        .route(
            "/fleet/v1/commands/{id}/result",
            post(command_result).layer(axum::extract::DefaultBodyLimit::max(RESULT_LIMIT)),
        )
        .route("/fleet/v1/files/{machine}", get(file))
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
        .route("/fleet/v1/weights", get(weights_get).post(weights_set))
        .route("/fleet/v1/push", get(push_get))
        .route("/fleet/v1/push/register", post(push_register))
        .route("/fleet/v1/push/unregister", post(push_unregister))
        .route("/fleet/v1/push/prefs", post(push_prefs))
        .route("/fleet/v1/blobs/{*rest}", any(blobs))
        .route("/fleet/v1/pool/{*rest}", any(pool))
        .merge(assistant::routes())
        .layer(middleware::from_fn(version_gate))
        .with_state(state)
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

pub(super) fn authorize(
    state: &FleetState,
    headers: &HeaderMap,
    needed: Role,
) -> Result<Principal, ApiError> {
    let principal = bearer_of(headers)
        .and_then(|t| state.auth.verify(t))
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "missing or invalid token"))?;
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
    Json(req): Json<JoinRequest>,
) -> Result<Json<JoinResponse>, ApiError> {
    let (token, p) = state
        .auth
        .redeem(&req.code)
        .map_err(|e| ApiError::new(StatusCode::FORBIDDEN, e.to_string()))?;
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

/// Record a machine's report. With the assistant off the answer is `204` as ever; with it on,
/// `200` with a [`ReportAnswer`](crate::fleet::proto::ReportAnswer): the level and care of this
/// machine's own sessions only (an older agent ignores the body).
async fn report(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(report): Json<MachineReport>,
) -> Result<Response, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    if report.machine != p.name {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!(
                "this token is for machine {}, not {}",
                p.name, report.machine
            ),
        ));
    }
    state.registry().report(&p.name, report, Instant::now());
    state.bump();
    state.sample_weights(&p.name);
    // The report is recorded either way: an answer that can't be made is a plain 204.
    match &state.assistant {
        Some(a) => match assistant::report_answer(&state, a, p.name).await {
            Ok(answer) => Ok(Json(answer).into_response()),
            Err(_) => {
                tracing::warn!("assistant: report answer could not be made; sent none");
                Ok(StatusCode::NO_CONTENT.into_response())
            }
        },
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

/// An agent's long poll. One that sends `ack` gets acked delivery (see the registry); one that
/// doesn't (older) gets each command once. The answer's [`ACKS_HEADER`] tells the agent which.
async fn poll_commands(
    State(state): State<Shared>,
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
        if !cmds.is_empty() || left.is_zero() {
            let mut resp = Json(cmds).into_response();
            if acks.is_some() {
                resp.headers_mut()
                    .insert(ACKS_HEADER, HeaderValue::from_static("1"));
            }
            return Ok(resp);
        }
        let _ = tokio::time::timeout(left.min(slice), notify.notified()).await;
    }
}

async fn command_result(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(result): Json<CommandResult>,
) -> Result<StatusCode, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    // A new session in the answer is listed at once (or a stopped one's early row goes): wake
    // the views.
    let (done, changed) = {
        let mut reg = state.registry();
        let before = reg.version();
        let done = reg.complete(&p.name, &id, result, Instant::now());
        (done, reg.version() != before)
    };
    if done {
        if changed {
            state.bump();
        }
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

#[derive(Deserialize)]
struct FileQuery {
    path: String,
    /// The session the view reads, whose transcript's references it may open too.
    #[serde(default)]
    session: Option<String>,
}

/// `GET /fleet/v1/files/{machine}?path=[&session=]`: a file on that machine (see
/// `Command::ReadFile`).
async fn file(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(machine): Path<String>,
    Query(q): Query<FileQuery>,
) -> Result<Response, ApiError> {
    authorize(&state, &headers, Role::View)?;
    let command = Command::ReadFile {
        path: q.path,
        session_id: q.session.filter(|s| !s.is_empty()),
    };
    let Json(out) = run_command(&state, machine, command).await?;
    let result = out.result;
    if !result.ok {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            result.error.unwrap_or_else(|| "file unavailable".into()),
        ));
    }
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(result.data.unwrap_or_default())
        .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "the agent sent a broken file"))?;
    let mut resp = ([("content-type", "application/octet-stream")], bytes).into_response();
    // The file really read, when the agent found it elsewhere than asked (percent-encoded).
    if let Some(at) = result.path.filter(|p| !p.is_empty()) {
        if let Ok(v) = HeaderValue::from_str(&crate::cli::client::seg(&at)) {
            resp.headers_mut().insert(FILE_PATH_HEADER, v);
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

async fn events(State(state): State<Shared>, headers: HeaderMap) -> Result<Response, ApiError> {
    authorize(&state, &headers, Role::View)?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, Infallible>>(8);
    let mut changed = state.changed.subscribe();
    tokio::spawn(async move {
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
    Ok(resp)
}

#[derive(Serialize)]
struct CommandOutcome {
    machine: String,
    result: CommandResult,
    /// A dispatch's placement: why the server picked `machine`.
    #[serde(skip_serializing_if = "Option::is_none")]
    placement: Option<crate::fleet::proto::Placement>,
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

#[derive(Deserialize)]
struct DispatchRequest {
    repo: String,
    name: String,
    prompt: String,
    machine: Option<String>,
    #[serde(default)]
    attach: bool,
    #[serde(default)]
    subdir: Option<String>,
    #[serde(default)]
    images: Vec<PastedImage>,
    #[serde(default)]
    model: Option<String>,
    /// The view's id for this start, echoed in the new session's row (`SessionInfo::client_ref`).
    #[serde(default)]
    client_ref: Option<String>,
    /// The Claude Code profile to start in; absent means the machine's default.
    #[serde(default)]
    profile: Option<String>,
}

async fn dispatch(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<DispatchRequest>,
) -> Result<Json<CommandOutcome>, ApiError> {
    authorize(&state, &headers, Role::View)?;
    use crate::fleet::claude::actions::valid_model;
    let bad = |m: String| ApiError::new(StatusCode::BAD_REQUEST, m);
    not_blank(&req.prompt, "a prompt")?;
    if let Some(m) = req.model.as_deref().filter(|m| !m.trim().is_empty()) {
        if !valid_model(m) {
            return Err(bad(format!("invalid model name {m:?}")));
        }
    }
    if let Some(r) = req.client_ref.as_deref() {
        if !crate::fleet::proto::valid_client_ref(r) {
            return Err(bad(format!("invalid client_ref {r:?}")));
        }
    }
    state.refresh_weights();
    let profile = req.profile.as_deref().is_some_and(|p| !p.trim().is_empty());
    let needs = if profile {
        // An older agent would quietly start it in its default profile.
        capability::PROFILES
    } else if req.model.as_deref().is_some_and(|m| !m.trim().is_empty()) {
        // An older agent would quietly start it on its default model.
        capability::MODEL
    } else if req.images.is_empty() {
        capability::DISPATCH
    } else {
        capability::IMAGES
    };
    // Place and queue under one lock, so the next dispatch counts this one.
    let (placed, id, rx) = {
        let mut reg = state.registry();
        let now = Instant::now();
        let placed = reg.place(&req.repo, req.machine.as_deref(), needs, now)?;
        let repo = reg
            .repo_name(&placed.machine, &req.repo)
            .unwrap_or(req.repo);
        let command = Command::Dispatch {
            repo,
            name: req.name,
            prompt: req.prompt,
            attach: req.attach,
            subdir: req.subdir,
            images: req.images,
            model: req.model.filter(|m| !m.trim().is_empty()),
            client_ref: req.client_ref,
            profile: req.profile.filter(|p| !p.trim().is_empty()),
        };
        let (id, rx) = reg
            .enqueue_placed(&placed, command, now)
            .map_err(ApiError::from)?;
        (placed, id, rx)
    };
    if let Some(w) = &placed.warning {
        tracing::warn!(machine = %placed.machine, "placement: {w}");
    }
    let machine = placed.machine.clone();
    match state
        .await_result(id, rx, state.settings.command_wait, true)
        .await
    {
        Ok(result) => {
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
            Ok(Json(CommandOutcome {
                machine,
                result,
                placement: Some(placed),
            }))
        }
        Err(CallError::Enqueue(e)) => Err(e.into()),
        Err(CallError::Timeout) => Err(ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            format!("machine {machine} did not answer in time"),
        )),
    }
}

#[derive(Deserialize)]
struct PinRequest {
    pinned: bool,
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
}

#[derive(Deserialize)]
struct ReplyRequest {
    text: String,
    #[serde(default)]
    images: Vec<PastedImage>,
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

async fn session_action(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((session_id, action)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<CommandOutcome>, ApiError> {
    authorize(&state, &headers, Role::View)?;
    let command = match action.as_str() {
        "stop" => Command::Stop {
            session_id: session_id.clone(),
        },
        "remove" => Command::Remove {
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
        "pin_order" => {
            let req: PinOrderRequest = json_body(&body, r#"{"to": 0}"#)?;
            Command::MovePin {
                session_id: session_id.clone(),
                to: req.to,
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
            }
        }
        "reply" => {
            let req: ReplyRequest = json_body(&body, r#"{"text": "your reply"}"#)?;
            not_blank(&req.text, "a reply")?;
            Command::Reply {
                session_id: session_id.clone(),
                text: req.text,
                images: req.images,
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
    let machine = state
        .registry()
        .holder(&session_id, Instant::now())
        .ok_or_else(|| {
            ApiError::new(StatusCode::NOT_FOUND, "no online machine has that session")
        })?;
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
    let mut pending = None;
    if let (Command::Reply { text, .. }, Some(a)) = (&command, &state.assistant) {
        // The owner answers from a view: the assistant keeps quiet in this session for a while.
        // Marked before sending, so the assistant's own check before a send sees a reply still
        // in flight; a failed send only holds it back for a while.
        a.owner_replied(&session_id, crate::util::now_ms());
        // A would-reply this answers is resolved and compared once the reply is taken.
        pending = assistant::before_owner_reply(&state, a, &session_id)
            .await
            .map(|p| (a.clone(), p, text.clone()));
    }
    let out = run_command_for(&state, machine, command, wait).await;
    if let (Some((a, p, text)), Ok(Json(o))) = (pending, &out) {
        if o.result.ok {
            assistant::after_owner_reply(&state, &a, p, text);
        }
    }
    out
}

/// Calls an admin may make on the pool this server runs in: its status and usage, signing
/// accounts in, and inference ([`pool_inference`]).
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
    }
}
