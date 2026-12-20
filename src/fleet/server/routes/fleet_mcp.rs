//! `POST /fleet/v1/fleet-mcp/{profile}`: the fleet server's own MCP for Claude Code sessions,
//! with `fleet_start` (start a session on a machine, or one the server picks),
//! `fleet_machines` (which machines serve the profile), `fleet_stop` / `fleet_remove` (end a
//! session in the profile, such as one it started, or itself, once its work is done), and
//! `fleet_fetch` / `fleet_show_app` / `fleet_action_status` (copy a file from another machine
//! into the session's folder; install and launch an app in another machine's Android emulator;
//! [`crate::fleet::server::actions`]). Claude Code has no native tool that
//! starts a session; the agent writes this server's entry (`pooltime-fleet`) into the default
//! profile, authenticated by the machine token through the same `headersHelper` as the broker.
//!
//! Stateless Streamable HTTP like [`crate::mcp`]: one JSON-RPC message per POST, answered with
//! one `application/json` response; `initialize`, `ping`, `tools/list`, `tools/call`. Machine
//! tokens only. A tool's refusal is a tool result with `isError: true` and a sentence the
//! session can act on.

use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use bytes::Bytes;
use serde_json::{json, Value};

use super::{start_session, ApiError, Shared, StartOrigin, StartRequest};
use crate::fleet::proto::{capability, Command};
use crate::fleet::server::peers;
use crate::fleet::server::FleetState;

/// MCP messages are small.
const BODY_LIMIT: usize = 1 << 20;

// JSON-RPC error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

pub(super) fn routes() -> Router<Shared> {
    Router::new().route(
        "/fleet/v1/fleet-mcp/{profile}",
        post(handle)
            .layer(axum::extract::DefaultBodyLimit::max(BODY_LIMIT))
            .fallback(|| async { crate::server::router::method_not_allowed("POST") }),
    )
}

fn rpc_error(id: Value, code: i64, message: &str) -> Response {
    let v = json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
    (StatusCode::OK, Json(v)).into_response()
}

async fn handle(
    State(state): State<Shared>,
    Path(profile): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = super::mcp::machine(&state, &headers, "the fleet's MCP tools")?.name;
    let Ok(Value::Object(msg)) = serde_json::from_slice::<Value>(&body) else {
        let r = rpc_error(Value::Null, PARSE_ERROR, "expected one JSON-RPC message");
        return Ok((StatusCode::BAD_REQUEST, r).into_response());
    };
    // A notification (or a response to a request we never send): accepted.
    let (Some(id), Some(method)) = (msg.get("id"), msg.get("method")) else {
        return Ok(StatusCode::ACCEPTED.into_response());
    };
    let id = id.clone();
    if msg.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Ok(rpc_error(id, INVALID_REQUEST, "jsonrpc must be \"2.0\""));
    }
    let Some(method) = method.as_str() else {
        return Ok(rpc_error(id, INVALID_REQUEST, "method must be a string"));
    };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => initialize(&params),
        "ping" => json!({}),
        "tools/list" => tools(),
        "tools/call" => {
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match params.get("name").and_then(Value::as_str) {
                Some("fleet_start") => fleet_start(&state, &caller, &profile, &args).await,
                Some("fleet_machines") => fleet_machines(&state, &caller, &profile),
                Some("fleet_stop") => fleet_end(&state, &caller, &profile, &args, End::Stop).await,
                Some("fleet_remove") => {
                    fleet_end(&state, &caller, &profile, &args, End::Remove).await
                }
                Some("fleet_fetch") => fleet_fetch(&state, &caller, &profile, &args).await,
                Some("fleet_move") => fleet_move(&state, &caller, &profile, &args),
                Some("fleet_show_app") => fleet_show_app(&state, &caller, &profile, &args).await,
                Some("fleet_action_status") => {
                    fleet_action_status(&state, &caller, &profile, &args).await
                }
                Some(other) => {
                    return Ok(rpc_error(
                        id,
                        INVALID_PARAMS,
                        &format!("Unknown tool: {other}"),
                    ))
                }
                None => return Ok(rpc_error(id, INVALID_PARAMS, "tools/call needs a name")),
            }
        }
        other => {
            return Ok(rpc_error(
                id,
                METHOD_NOT_FOUND,
                &format!("Method not found: {other}"),
            ))
        }
    };
    Ok(Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response())
}

fn initialize(params: &Value) -> Value {
    let versions = crate::mcp::PROTOCOL_VERSIONS;
    let version = params["protocolVersion"]
        .as_str()
        .filter(|v| versions.contains(v))
        .unwrap_or(versions[0]);
    json!({
        "protocolVersion": version,
        "capabilities": {
            "tools": { "listChanged": false },
        },
        "serverInfo": { "name": "pooltime-fleet", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "The pooltime fleet: fleet_machines lists the machines serving this \
            Claude Code profile (role, load, whether they take starts); fleet_start starts a new \
            session in a project on one of them (or one the fleet server picks). A started \
            session shows in ListAgents and takes SendMessage like any other. fleet_stop and \
            fleet_remove end a session in this profile (one you started, or your own) once its \
            work is done. fleet_fetch copies a file from another fleet machine into a folder of \
            yours (its .pooltime-fetched/ folder); fleet_show_app installs and launches an \
            Android app (.apk) in another machine's emulator when the user asked to see or try \
            it there. One that takes longer answers an id for fleet_action_status. fleet_move \
            moves a session (by default this one) to another machine with its conversation, \
            uncommitted work and schedules; the move happens when the turn ends.",
    })
}

fn tools() -> Value {
    json!({ "tools": [
        {
            "name": "fleet_start",
            "description": "Start a new Claude Code session on a fleet machine (in this same profile), running `prompt` in `project`, or with `folder: true` in a new folder of its own (no project; the folder is cleaned up a while after the session finishes). Leave `machine` out to let the fleet server place it. Answers the machine, the session id and the name it shows under in ListAgents.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "The project as owner/repo[/subdir] (from `git remote get-url origin`), or a repo name the fleet knows" },
                    "prompt": { "type": "string", "description": "What the new session should do" },
                    "name": { "type": "string", "description": "A short name for the session (default: from the prompt)" },
                    "machine": { "type": "string", "description": "The machine to start it on (see fleet_machines), or @remote / @local for any machine at that location; default: the server picks" },
                    "model": { "type": "string", "description": "A model alias or id (default: the machine's)" },
                    "folder": { "type": "boolean", "description": "Start with no project, in a new folder of the session's own (leave `project` out)" },
                },
                "required": ["prompt"],
                "additionalProperties": false,
            },
        },
        {
            "name": "fleet_machines",
            "description": "List the online fleet machines serving this Claude Code profile: role, load, and whether each accepts sessions started through fleet_start.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
        },
        {
            "name": "fleet_stop",
            "description": "Stop a Claude Code session in this profile on any fleet machine (one you started with fleet_start, or your own): its process ends, it stays listed and can be resumed. Name it by the session id fleet_start answered, its 8-character job id, or its exact name.",
            "inputSchema": session_schema(),
        },
        {
            "name": "fleet_remove",
            "description": "Remove a Claude Code session in this profile from its fleet machine for good, stopping it first if it runs: for one you started that has finished and whose work is merged, or your own. Claude Code refuses while its worktree holds commits on no remote. Name it by the session id fleet_start answered, its 8-character job id, or its exact name.",
            "inputSchema": session_schema(),
        },
        {
            "name": "fleet_fetch",
            "description": "Copy a file from another fleet machine to this one. A file in a folder that machine shares (its repos, or folders its owner listed) comes at once. A file elsewhere, or in a hidden or Claude Code folder there, may need the owner's approval: then the answer is `awaiting owner approval` with an id, and the owner approves or denies that one fetch on their phone or in the fleet view; call fleet_action_status with the id to wait for the answer. Credentials (keys, tokens, .env files, sign-in files) are always refused. It lands in `to`/.pooltime-fetched/ (never replacing a file there) and the answer gives its path. Files up to 25 MiB. If it is not done after a while, the answer is `in progress` with an id: call fleet_action_status with it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "machine": { "type": "string", "description": "The machine that has the file (see fleet_machines)" },
                    "path": { "type": "string", "description": "The file's absolute path on that machine" },
                    "to": { "type": "string", "description": "An absolute folder path on this machine to put the file in: this session's working directory, or a folder inside its repo or worktree" },
                    "session": { "type": "string", "description": "This session's id, shown to the owner if the fetch needs their approval: $CLAUDE_CODE_SESSION_ID (run `echo $CLAUDE_CODE_SESSION_ID`)" },
                },
                "required": ["machine", "path", "to"],
                "additionalProperties": false,
            },
        },
        {
            "name": "fleet_move",
            "description": "Move a Claude Code session in this profile (usually this one) to another fleet machine: its conversation, its uncommitted work, its ignored notes and its schedules go with it, and it carries on there as the same session, told it moved. It starts when the current turn ends, so after calling it finish your reply briefly and stop. Answers the move's id and the machine, or why it can't move there.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": "The machine to move to (see fleet_machines), or @remote / @local for any machine at that location" },
                    "session": { "type": "string", "description": "The session to move: its id, job id or exact name. This session's id is in $CLAUDE_CODE_SESSION_ID (run `echo $CLAUDE_CODE_SESSION_ID`)" },
                },
                "required": ["to", "session"],
                "additionalProperties": false,
            },
        },
        {
            "name": "fleet_show_app",
            "description": "Install and launch an Android app (.apk) in another fleet machine's Android emulator, starting the emulator there when none runs, so the user can see or try it on that machine. Use it when the user asked to see the app on that machine. The .apk must be in this session's repo or worktree (build it first). Apps up to 500 MiB. Answers the package and the emulator it runs in. If it is not done after a while, the answer is `in progress` with an id: call fleet_action_status with it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "machine": { "type": "string", "description": "The machine whose emulator shows the app (see fleet_machines)" },
                    "artifact": { "type": "string", "description": "The .apk's absolute path on this machine, in this session's repo or worktree" },
                },
                "required": ["machine", "artifact"],
                "additionalProperties": false,
            },
        },
        {
            "name": "fleet_action_status",
            "description": "The state of a fleet_fetch or fleet_show_app that answered `in progress (<id>)` or `awaiting owner approval (<id>)`: done saying what it did, failed saying why (the owner denied it, or didn't answer in time), or still in progress or awaiting the owner. While it awaits the owner this waits up to 45 seconds for their answer before answering. Actions are kept for an hour.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "The id fleet_fetch or fleet_show_app answered" },
                },
                "required": ["id"],
                "additionalProperties": false,
            },
        },
    ]})
}

/// `fleet_move`: move `session` to `to`, as `pooltime fleet move` does (never forced).
fn fleet_move(state: &Shared, caller: &str, profile: &str, args: &Value) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let Some(to) = arg(args, "to") else {
        return tool_error(
            "fleet_move needs `to`: a machine (see fleet_machines), @remote or @local",
        );
    };
    let Some(name) = arg(args, "session") else {
        return tool_error(
            "fleet_move needs `session`: this session's id is in $CLAUDE_CODE_SESSION_ID \
             (run `echo $CLAUDE_CODE_SESSION_ID`)",
        );
    };
    let row = match find_session(state, profile, name) {
        Ok(r) => r,
        Err(e) => return tool_error(e),
    };
    let shown = if row.info.name.is_empty() {
        row.info.session_id.clone()
    } else {
        format!("\"{}\"", row.info.name)
    };
    match super::moves::start_move(state, &row.info.session_id, to, false) {
        Ok((id, to)) => text(
            format!(
                "Moving {shown} from {} to {to} (move {id}). It winds down when this turn ends: \
                 finish your reply briefly and stop. It carries on on {to} with this \
                 conversation, its uncommitted work and its schedules, and is told it moved. \
                 The owner can follow or abort it with `pooltime fleet move --abort {id}`.",
                row.machine
            ),
            false,
        ),
        Err(e) => tool_error(format!("can't move {shown}: {}", e.1)),
    }
}

fn session_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "session": { "type": "string", "description": "The session id (from fleet_start), its 8-character job id, or its exact name" },
        },
        "required": ["session"],
        "additionalProperties": false,
    })
}

fn text(t: impl Into<String>, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": t.into() }], "isError": is_error })
}

fn tool_error(t: impl Into<String>) -> Value {
    text(t, true)
}

/// Whether `caller`'s last report says it serves `profile`.
fn caller_serves(state: &FleetState, caller: &str, profile: &str) -> bool {
    state
        .registry()
        .report_of(caller)
        .is_some_and(|r| peers::serves(r, profile))
}

fn not_served(profile: &str) -> Value {
    tool_error(format!(
        "this machine doesn't serve the Claude Code profile {profile:?} as far as the fleet server knows, so the fleet tools can't be used in it"
    ))
}

/// `owner/repo[/subdir]` → (`owner/repo`, subdir); a bare repo name → (name, none).
fn split_project(project: &str) -> Result<(String, Option<String>), String> {
    let p = project.trim().trim_matches('/');
    let parts: Vec<&str> = p.split('/').collect();
    let bad = || format!("project {project:?} is not owner/repo[/subdir] or a repo name");
    if p.is_empty()
        || parts
            .iter()
            .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(bad());
    }
    if parts.len() == 1 {
        return Ok((p.to_owned(), None));
    }
    let repo = format!("{}/{}", parts[0], parts[1]);
    if !crate::fleet::proto::valid_github_project(&repo) {
        return Err(bad());
    }
    let subdir = (parts.len() > 2).then(|| parts[2..].join("/"));
    Ok((repo, subdir))
}

fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

async fn fleet_start(state: &FleetState, caller: &str, profile: &str, args: &Value) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let folder = args.get("folder").and_then(Value::as_bool).unwrap_or(false);
    let project = arg(args, "project");
    let Some(prompt) = args.get("prompt").and_then(Value::as_str) else {
        return tool_error("fleet_start needs `prompt`");
    };
    if prompt.trim().is_empty() {
        return tool_error("fleet_start needs a `prompt`");
    }
    let (repo, subdir) = match (project, folder) {
        (Some(_), true) => {
            return tool_error("fleet_start takes `project` or `folder: true`, not both");
        }
        (None, true) => (String::new(), None),
        (Some(project), false) => match split_project(project) {
            Ok(p) => p,
            Err(e) => return tool_error(e),
        },
        (None, false) => {
            return tool_error(
                "fleet_start needs `project` (owner/repo[/subdir]), or `folder: true` for a session with no project",
            );
        }
    };
    let machine = arg(args, "machine").map(str::to_owned);
    let now = Instant::now();
    // `@remote` / `@local` are left to placement, which keeps to the machines that take starts
    // and serve the profile; a named machine is checked here, to say why it can't.
    let named = machine.as_deref().filter(|m| {
        matches!(
            super::super::placement::parse_target(Some(m)),
            super::super::placement::Target::Machine(_)
        )
    });
    if let Some(m) = named {
        let reg = state.registry();
        let Some(r) = reg.report_of(m).filter(|_| reg.is_online(m, now)) else {
            return tool_error(format!(
                "machine {m} is not an online fleet machine (fleet_machines lists them)"
            ));
        };
        if !r.capabilities.iter().any(|c| c == capability::PEERS_STARTS) {
            return tool_error(format!(
                "machine {m} doesn't accept sessions started by other sessions (its [peers] accept_starts is off, or its pooltime is older): pick another machine or leave `machine` out"
            ));
        }
        if !peers::serves(r, profile) {
            return tool_error(format!(
                "machine {m} doesn't serve the Claude Code profile {profile:?}: pick another machine or leave `machine` out"
            ));
        }
    }
    let mut slot = {
        let reg = state.registry();
        let mut starts = state.fleet_starts.lock().unwrap_or_else(|e| e.into_inner());
        match starts.admit(&reg, caller, now) {
            Ok(key) => Slot {
                state,
                key: Some(key),
            },
            Err(r) => return tool_error(r.to_string()),
        }
    };
    let name = crate::fleet::claude::actions::dispatch_name(
        &arg(args, "name")
            .map(str::to_owned)
            .unwrap_or_else(|| crate::plugins::source::name_from_prompt(prompt)),
    );
    let req = StartRequest {
        repo,
        name: name.clone(),
        prompt: prompt.to_owned(),
        machine,
        subdir,
        model: arg(args, "model").map(str::to_owned),
        profile: Some(profile.to_owned()),
        folder,
        ..StartRequest::default()
    };
    // Dropped here (an error, or the request itself dropped mid-wait), the slot goes back.
    let out = start_session(state, req, StartOrigin::Fleet).await;
    let out = match out {
        Ok(o) => o,
        Err(e) => {
            return tool_error(format!("the session didn't start: {}", e.message()));
        }
    };
    if !out.result.ok {
        let why = out
            .result
            .error
            .as_deref()
            .filter(|e| !e.trim().is_empty())
            .unwrap_or("no reason given");
        return tool_error(format!(
            "machine {} couldn't start the session: {why}",
            out.machine
        ));
    }
    let session = out.result.session.as_ref();
    let id = session
        .map(|s| s.session_id.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| out.result.session_id.clone())
        .unwrap_or_default();
    slot.started(&id);
    let name = session
        .map(|s| s.name.trim().to_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or(name);
    let shown = if out.machine == caller {
        name.clone()
    } else {
        format!("{name} ({})", out.machine)
    };
    text(
        format!(
            "Started \"{name}\" on {} (session {id}). It shows in ListAgents as \"{shown}\".",
            out.machine
        ),
        false,
    )
}

/// What [`fleet_end`] does to a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Stop,
    Remove,
}

impl End {
    fn tool(self) -> &'static str {
        match self {
            End::Stop => "fleet_stop",
            End::Remove => "fleet_remove",
        }
    }
}

/// Whether a live row is in `profile`: its own profile, or (a session from an agent that names
/// none) its machine serves it.
fn in_profile(state: &FleetState, s: &crate::fleet::proto::FleetSession, profile: &str) -> bool {
    match s.info.profile.as_deref() {
        Some(p) => p == profile,
        None => state
            .registry()
            .report_of(&s.machine)
            .is_some_and(|r| peers::serves(r, profile)),
    }
}

/// The live session in `profile` that `name` names: its session id, its job id, or its exact
/// name (one session only).
fn find_session(
    state: &FleetState,
    profile: &str,
    name: &str,
) -> Result<crate::fleet::proto::FleetSession, String> {
    let rows: Vec<_> = state
        .snapshot()
        .sessions
        .into_iter()
        .filter(|s| in_profile(state, s, profile))
        .collect();
    if let Some(s) = rows
        .iter()
        .find(|s| s.info.session_id == name || (!s.info.job_id.is_empty() && s.info.job_id == name))
    {
        return Ok(s.clone());
    }
    let named: Vec<_> = rows.iter().filter(|s| s.info.name == name).collect();
    match named.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!(
            "no running fleet session in this profile is {name:?} (use the session id fleet_start answered, its job id, or its exact name)"
        )),
        many => Err(format!(
            "{} sessions are named {name:?}: name one by its session id ({})",
            many.len(),
            many.iter()
                .map(|s| format!("{} on {}", s.info.session_id, s.machine))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// `fleet_stop` / `fleet_remove`: end a session in `profile`, on whichever machine holds it.
async fn fleet_end(
    state: &FleetState,
    caller: &str,
    profile: &str,
    args: &Value,
    end: End,
) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let Some(name) = arg(args, "session") else {
        return tool_error(format!(
            "{} needs `session`: the session id, its job id, or its exact name",
            end.tool()
        ));
    };
    let row = match find_session(state, profile, name) {
        Ok(r) => r,
        Err(e) => return tool_error(e),
    };
    let id = row.info.session_id.clone();
    let command = match end {
        End::Stop => Command::Stop {
            session_id: id.clone(),
        },
        End::Remove => Command::Remove {
            session_id: id.clone(),
        },
    };
    let shown = if row.info.name.is_empty() {
        id.clone()
    } else {
        format!("\"{}\"", row.info.name)
    };
    match state
        .call(&row.machine, command, state.settings.command_wait)
        .await
    {
        Ok(r) if r.ok => {
            let done = match end {
                End::Stop => "Stopped",
                End::Remove => "Removed",
            };
            text(
                format!("{done} {shown} on {} (session {id}).", row.machine),
                false,
            )
        }
        Ok(r) => tool_error(format!(
            "machine {} couldn't {} {shown}: {}",
            row.machine,
            match end {
                End::Stop => "stop",
                End::Remove => "remove",
            },
            r.error
                .as_deref()
                .filter(|e| !e.trim().is_empty())
                .unwrap_or("no reason given")
        )),
        Err(crate::fleet::server::CallError::Enqueue(e)) => tool_error(e.to_string()),
        Err(crate::fleet::server::CallError::Timeout) => tool_error(format!(
            "machine {} did not answer in time; check the session with ListAgents before trying again",
            row.machine
        )),
    }
}

/// `fleet_fetch`: copy `path` from machine `machine` into `to` on the caller. The target uploads
/// it, then the caller's agent fetches it; waits [`Settings::action_wait`] for that before
/// answering the action's id instead.
///
/// [`Settings::action_wait`]: crate::fleet::server::Settings::action_wait
async fn fleet_fetch(state: &Shared, caller: &str, profile: &str, args: &Value) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let (Some(target), Some(path), Some(to)) =
        (arg(args, "machine"), arg(args, "path"), arg(args, "to"))
    else {
        return tool_error(
            "fleet_fetch needs `machine` (see fleet_machines), `path` (the file there) and `to` (a folder of this session's)",
        );
    };
    if target == caller {
        return tool_error(format!(
            "that file is on this machine already: read {path} directly"
        ));
    }
    let ready = action_machines(
        state,
        profile,
        target,
        (
            capability::ACTIONS_FETCH,
            "doesn't share files (its [actions] fetch is off, or its pooltime is older)",
        ),
        (
            caller,
            capability::ACTIONS_RECEIVE,
            "this machine's agent can't receive fetched files (update pooltime here)",
        ),
        "fetch files",
    );
    if let Err(refused) = ready {
        return refused;
    }
    let id = match state
        .actions
        .start(profile, caller, target, path, to, Instant::now())
    {
        Ok(id) => id,
        Err(e) => return tool_error(e),
    };
    if let Some(session) = arg(args, "session") {
        // Only a session the calling machine lists is named to the owner.
        let name = state.registry().report_of(caller).and_then(|r| {
            r.sessions
                .iter()
                .find(|s| {
                    s.session_id == session && s.profile.as_deref().unwrap_or(profile) == profile
                })
                .map(|s| s.name.clone())
        });
        if let Some(name) = name {
            state.actions.set_session(&id, session, &name);
        }
    }
    tracing::info!(action = %id, from = %target, to = %caller, %path, "fleet fetch: started");
    run_and_wait(state, caller, &id).await
}

/// `fleet_show_app`: install and launch the `.apk` at `artifact` on the caller in machine
/// `machine`'s Android emulator. The caller's agent uploads it, then the target fetches,
/// installs and launches it; waits [`Settings::action_wait`] for that before answering the
/// action's id instead. Android installs never ask: an emulator is a VM.
///
/// [`Settings::action_wait`]: crate::fleet::server::Settings::action_wait
async fn fleet_show_app(state: &Shared, caller: &str, profile: &str, args: &Value) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let (Some(target), Some(artifact)) = (arg(args, "machine"), arg(args, "artifact")) else {
        return tool_error(
            "fleet_show_app needs `machine` (see fleet_machines) and `artifact` (the .apk's absolute path on this machine)",
        );
    };
    if target == caller {
        return tool_error(format!(
            "machine {target} is this machine: install {artifact} with adb here directly"
        ));
    }
    let ready = action_machines(
        state,
        profile,
        target,
        (
            capability::ACTIONS_SHOW_APP,
            "doesn't install apps (its [actions] show_apps is off, or its pooltime is older)",
        ),
        (
            caller,
            capability::ACTIONS_SEND,
            "this machine's agent can't send apps (update pooltime here)",
        ),
        "send apps",
    );
    if let Err(refused) = ready {
        return refused;
    }
    let id = match state
        .actions
        .start_show_app(profile, caller, target, artifact, Instant::now())
    {
        Ok(id) => id,
        Err(e) => return tool_error(e),
    };
    tracing::info!(action = %id, from = %caller, to = %target, path = %artifact, "fleet show-app: started");
    run_and_wait(state, caller, &id).await
}

/// Whether an action from this machine can go to `target`: it is known, online, serves
/// `profile` and has `target_cap` (else `target_why`, after "machine X"), the caller has
/// `caller_cap` (else `caller_why`), and the server keeps uploads (else it can't `what`).
fn action_machines(
    state: &FleetState,
    profile: &str,
    target: &str,
    (target_cap, target_why): (&str, &str),
    (caller, caller_cap, caller_why): (&str, &str, &str),
    what: &str,
) -> Result<(), Value> {
    let now = Instant::now();
    let reg = state.registry();
    let Some(r) = reg.report_of(target) else {
        return Err(tool_error(format!(
            "no fleet machine is named {target} (fleet_machines lists them)"
        )));
    };
    if !reg.is_online(target, now) {
        return Err(tool_error(format!("machine {target} is offline")));
    }
    if !peers::serves(r, profile) {
        return Err(tool_error(format!(
            "machine {target} doesn't serve the Claude Code profile {profile:?}"
        )));
    }
    if !reg.has_capability(target, target_cap) {
        return Err(tool_error(format!("machine {target} {target_why}")));
    }
    if !reg.has_capability(caller, caller_cap) {
        return Err(tool_error(caller_why));
    }
    if state.uploads.is_none() {
        return Err(tool_error(format!(
            "this fleet server takes no uploads (its uploads folder can't be set up; see its log), so it can't {what}"
        )));
    }
    Ok(())
}

/// Drive the started action `id` in the background, and answer its state once it is over or
/// after [`Settings::action_wait`] (`in progress (<id>)`).
///
/// [`Settings::action_wait`]: crate::fleet::server::Settings::action_wait
async fn run_and_wait(state: &Shared, caller: &str, id: &str) -> Value {
    let actions = &state.actions;
    let (Some(mut over), Some(mut asking)) = (actions.watch(id), actions.asking(id)) else {
        return tool_error("the action was lost; try again");
    };
    tokio::spawn(drive_action(state.clone(), id.to_owned()));
    // Waiting for the owner can take long: that is answered at once, with the id to wait on.
    let settled = async {
        tokio::select! {
            _ = over.wait_for(|o| *o) => {}
            _ = asking.wait_for(|a| *a) => {}
        }
    };
    let _ = tokio::time::timeout(state.settings.action_wait, settled).await;
    match actions.get(id, caller) {
        Some(row) => action_answer(&row),
        None => tool_error(format!("no action {id} (they are kept for an hour)")),
    }
}

/// Why a machine gave no answer, for an action's failure.
fn call_failure(e: &crate::fleet::server::CallError) -> String {
    use crate::fleet::server::registry::EnqueueError;
    use crate::fleet::server::CallError;
    match e {
        CallError::Enqueue(EnqueueError::Offline(_)) => "offline".into(),
        CallError::Enqueue(EnqueueError::Unsupported(_)) => {
            "its agent can't do this (update pooltime there)".into()
        }
        CallError::Timeout => "did not answer in time".into(),
    }
}

/// A machine's refusal, as it said it.
fn refusal(r: &crate::fleet::proto::CommandResult) -> String {
    r.error
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .unwrap_or("it refused, giving no reason")
        .to_owned()
}

/// Carry out action `id`: a fetch ([`run_fetch`]) or a show-app ([`run_show_app`]). The row
/// ends done or failed (`machine X: reason`); a failed action's upload is deleted.
async fn drive_action(state: Shared, id: String) {
    use crate::fleet::server::actions::ActionKind;
    let Some(row) = state.actions.row(&id) else {
        return;
    };
    let mut driver = Driver {
        state,
        row,
        outcome: None,
    };
    driver.outcome = Some(match driver.row.kind {
        ActionKind::Fetch => run_fetch(&driver.state, &driver.row).await,
        ActionKind::ShowApp => run_show_app(&driver.state, &driver.row).await,
    });
}

/// Ends its action when dropped: with the outcome the run gave, or failed when the driver
/// stopped without one (it panicked, or the runtime shut down).
struct Driver {
    state: Shared,
    row: crate::fleet::server::actions::ActionRow,
    outcome: Option<crate::fleet::server::actions::ActionState>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        use crate::fleet::server::actions::{ActionKind, ActionState};
        let outcome = self.outcome.take().unwrap_or_else(|| ActionState::Failed {
            error: "the server's action driver stopped".into(),
        });
        let (id, from, to, path) = (
            &self.row.id,
            self.row.uploader(),
            self.row.downloader(),
            &self.row.path,
        );
        let kind = match self.row.kind {
            ActionKind::Fetch => "fleet fetch",
            ActionKind::ShowApp => "fleet show-app",
        };
        match &outcome {
            ActionState::Failed { error } => {
                tracing::info!(action = %id, %from, %to, %path, %error, "{kind}: failed");
            }
            _ => tracing::info!(action = %id, %from, %to, %path, "{kind}: done"),
        }
        let failed = matches!(outcome, ActionState::Failed { .. });
        // The upload the route recorded by the time the row ended; a later one is deleted by
        // the route itself.
        let ended = self.state.actions.finish(id, outcome);
        if let (true, Some(up), Some(u)) =
            (failed, &self.state.uploads, ended.and_then(|r| r.upload_id))
        {
            let _ = up.delete(&format!("machine:{from}"), &u, Instant::now());
        }
    }
}

/// A fetch's two calls; how the action ends.
async fn run_fetch(
    state: &Shared,
    row: &crate::fleet::server::actions::ActionRow,
) -> crate::fleet::server::actions::ActionState {
    use crate::fleet::server::actions::ActionState;
    let wait = state.settings.command_wait;
    let fail = |machine: &str, why: String| ActionState::Failed {
        error: format!("machine {machine}: {why}"),
    };
    // Only an agent that knows approvals is asked for a file's facts instead of refusing it.
    let ask = state
        .registry()
        .has_capability(&row.target, capability::ACTIONS_FETCH_APPROVAL);
    let fetch = Command::ActionFetch {
        action_id: row.id.clone(),
        path: row.path.clone(),
        ask,
        approved: None,
    };
    // Hashing and uploading up to 25 MiB takes longer than a command's usual wait.
    let fetch_wait = state.settings.action_fetch_wait;
    let sent = |r: crate::fleet::proto::CommandResult| match r.action_file {
        Some(f) => Ok(f),
        None => Err(fail(&row.target, "its agent sent no file".into())),
    };
    let (file, approved) = match state.call(&row.target, fetch, fetch_wait).await {
        Ok(r) if r.ok => match sent(r) {
            Ok(f) => (f, None),
            Err(failed) => return failed,
        },
        Ok(r) if ask && r.approval.is_some() => {
            let why = refusal(&r);
            let facts = r.approval.expect("checked");
            let facts = match ask_owner(state, row, facts, &why).await {
                Ok(f) => f,
                Err(ended) => return ended,
            };
            let again = Command::ActionFetch {
                action_id: row.id.clone(),
                path: row.path.clone(),
                ask: false,
                approved: Some(facts.clone()),
            };
            match state.call(&row.target, again, fetch_wait).await {
                Ok(r) if r.ok => match sent(r) {
                    Ok(f) => (f, Some(facts)),
                    Err(failed) => return failed,
                },
                Ok(r) => return fail(&row.target, refusal(&r)),
                Err(e) => return fail(&row.target, call_failure(&e)),
            }
        }
        Ok(r) => return fail(&row.target, refusal(&r)),
        Err(e) => return fail(&row.target, call_failure(&e)),
    };
    let Some(stored) = action_upload(state, row, &file.upload_id) else {
        return fail(&row.target, "its agent sent another upload".into());
    };
    if let Some(facts) = &approved {
        // What the server holds must be the very file the owner approved.
        let hash_differs = !facts.sha256.is_empty() && stored.sha256 != facts.sha256;
        if hash_differs || stored.size != facts.size || file.sha256 != stored.sha256 {
            tracing::info!(action = %row.id, from = %row.target, path = %facts.path, "fleet fetch approval: the upload is not the approved file");
            return fail(
                &row.target,
                "the file it sent is not the one the owner approved; fetch it again to ask again"
                    .into(),
            );
        }
        tracing::info!(action = %row.id, from = %row.target, path = %facts.path, size = stored.size, sha256 = %stored.sha256, "fleet fetch approval: received the approved file");
    }
    let receive = Command::ActionReceive {
        action_id: row.id.clone(),
        upload_id: stored.upload_id.clone(),
        name: stored.name,
        size: stored.size,
        sha256: stored.sha256,
        to: row.to.clone(),
    };
    match state.call(&row.requester, receive, wait).await {
        Ok(r) if r.ok => match r.path.filter(|p| !p.trim().is_empty()) {
            Some(path) => {
                if let Some(up) = &state.uploads {
                    up.fetched(&stored.upload_id, Ok(path.clone()), Instant::now());
                }
                ActionState::Done { path }
            }
            None => fail(&row.requester, "its agent sent no path".into()),
        },
        Ok(r) => fail(&row.requester, refusal(&r)),
        Err(e) => fail(&row.requester, call_failure(&e)),
    }
}

/// Text a machine sent, plain and short, before a person or a session reads it.
fn plain_text(t: &str, max: usize) -> String {
    t.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// Ask the owner to approve fetch `row` of the file `facts` describe (`why` it isn't shared):
/// list it, push it, and wait up to [`Settings::approval_wait`] for the answer. The facts once
/// approved, or how the action ends (denied, expired, refused). The request is closed whatever
/// happens, the driver stopping included.
///
/// [`Settings::approval_wait`]: crate::fleet::server::Settings::approval_wait
async fn ask_owner(
    state: &Shared,
    row: &crate::fleet::server::actions::ActionRow,
    facts: crate::fleet::proto::FetchFacts,
    why: &str,
) -> Result<crate::fleet::proto::FetchFacts, crate::fleet::server::actions::ActionState> {
    use crate::fleet::proto::{ApprovalFile, FetchApproval, ACTION_FILE_MAX};
    use crate::fleet::server::actions::ActionState;
    let fail = |error: String| ActionState::Failed { error };
    let odd = facts.path.is_empty()
        || !facts.path.starts_with('/')
        || facts.path.chars().any(char::is_control)
        || facts.size > ACTION_FILE_MAX
        || !(facts.sha256.is_empty()
            || (facts.sha256.len() == 64 && facts.sha256.bytes().all(|b| b.is_ascii_hexdigit())));
    if odd {
        return Err(fail(format!(
            "machine {}: {why} (its agent sent odd facts to ask the owner with)",
            row.target
        )));
    }
    let wait = state.settings.approval_wait;
    // The request's time runs from now, its creation, whatever the push takes.
    let until = tokio::time::Instant::now() + wait;
    let now_ms = crate::util::now_ms();
    let reason = plain_text(&facts.reason, 200);
    let approval = FetchApproval {
        id: row.id.clone(),
        profile: row.profile.clone(),
        requester: row.requester.clone(),
        session_id: row.session.as_ref().map(|(id, _)| id.clone()),
        session_name: row.session.as_ref().map(|(_, n)| plain_text(n, 120)),
        target: row.target.clone(),
        files: vec![ApprovalFile {
            path: facts.path.clone(),
            size: facts.size,
        }],
        reason: if reason.is_empty() {
            "it is not in a folder that machine shares".into()
        } else {
            reason
        },
        created_at: now_ms,
        expires_at: now_ms + wait.as_millis() as u64,
    };
    let answer = match state.actions.ask(approval.clone(), Instant::now()) {
        Ok(rx) => rx,
        Err(e) => {
            tracing::info!(action = %row.id, from = %row.target, to = %row.requester, path = %facts.path, error = %e, "fleet fetch approval: not asked");
            return Err(fail(format!("machine {}: {why}; {e}", row.target)));
        }
    };
    // Closes the request however this ends, and shows that to the views.
    struct Open<'a>(&'a FleetState, &'a str);
    impl Drop for Open<'_> {
        fn drop(&mut self) {
            self.0.actions.withdraw(self.1);
            self.0.publish_approvals();
        }
    }
    let _open = Open(state, &row.id);
    state.publish_approvals();
    tracing::info!(
        action = %row.id,
        from = %row.target,
        to = %row.requester,
        profile = %row.profile,
        path = %facts.path,
        size = facts.size,
        reason = %approval.reason,
        "fleet fetch approval: asked the owner"
    );
    crate::fleet::server::push::approval(state, &approval).await;
    match tokio::time::timeout_at(until, answer).await {
        Ok(Ok(true)) => Ok(facts),
        Ok(Ok(false)) => Err(fail(format!(
            "the owner denied sending {} from {}",
            facts.path, row.target
        ))),
        Ok(Err(_)) => Err(fail("the approval request was closed unanswered".into())),
        Err(_) => {
            tracing::info!(action = %row.id, from = %row.target, to = %row.requester, path = %facts.path, "fleet fetch approval: expired unanswered");
            Err(fail(format!(
                "the owner didn't answer within {} min; fetch it again to ask again",
                (wait.as_millis() as u64).div_ceil(60_000)
            )))
        }
    }
}

/// The upload `upload_id` an uploader said it made for action `row`, when it is the one it
/// made for this action through its route ([`ActionRow::uploader`]'s): never another one the
/// other machine could then fetch (a view's, a move's pack, another action's file).
///
/// [`ActionRow::uploader`]: crate::fleet::server::actions::ActionRow::uploader
fn action_upload(
    state: &FleetState,
    row: &crate::fleet::server::actions::ActionRow,
    upload_id: &str,
) -> Option<crate::fleet::proto::UploadStatus> {
    let recorded = state.actions.row(&row.id).and_then(|r| r.upload_id);
    let owner = format!("machine:{}", row.uploader());
    let stored = state
        .uploads
        .as_ref()
        .and_then(|up| up.action_info(&owner, upload_id, Instant::now()).ok());
    match stored {
        Some((Some(action), st)) if action == row.id && recorded.as_deref() == Some(upload_id) => {
            Some(st)
        }
        _ => None,
    }
}

/// A show-app's two calls: the requester uploads the app, then the target fetches, installs and
/// launches it; how the action ends.
async fn run_show_app(
    state: &Shared,
    row: &crate::fleet::server::actions::ActionRow,
) -> crate::fleet::server::actions::ActionState {
    use crate::fleet::server::actions::ActionState;
    // Hashing and uploading up to 500 MiB, then fetching it, maybe booting an emulator and
    // installing: far longer than a command's usual wait.
    let wait = state.settings.show_app_wait;
    let fail = |machine: &str, why: String| ActionState::Failed {
        error: format!("machine {machine}: {why}"),
    };
    let send = Command::ActionSend {
        action_id: row.id.clone(),
        path: row.path.clone(),
    };
    let file = match state.call(&row.requester, send, wait).await {
        Ok(r) if r.ok => match r.action_file {
            Some(f) => f,
            None => return fail(&row.requester, "its agent sent no app".into()),
        },
        Ok(r) => return fail(&row.requester, refusal(&r)),
        Err(e) => return fail(&row.requester, call_failure(&e)),
    };
    let Some(stored) = action_upload(state, row, &file.upload_id) else {
        return fail(&row.requester, "its agent sent another upload".into());
    };
    let show = Command::ShowApp {
        action_id: row.id.clone(),
        upload_id: stored.upload_id.clone(),
        size: stored.size,
        sha256: stored.sha256,
    };
    match state.call(&row.target, show, wait).await {
        Ok(r) if r.ok => match r.show_app.filter(|o| !o.package.trim().is_empty()) {
            Some(o) => {
                if let Some(up) = &state.uploads {
                    up.fetched(&stored.upload_id, Ok(String::new()), Instant::now());
                }
                let started = if o.started_emulator {
                    " (it started the emulator first)"
                } else {
                    ""
                };
                // What the target said, plain and short, before a session reads it.
                let plain = |t: &str| {
                    t.chars()
                        .filter(|c| !c.is_control())
                        .take(120)
                        .collect::<String>()
                };
                ActionState::Done {
                    path: format!(
                        "Installed {} on {} in its Android emulator {} and launched it{started}.",
                        plain(&o.package),
                        row.target,
                        plain(&o.device)
                    ),
                }
            }
            None => fail(&row.target, "its agent didn't say what it installed".into()),
        },
        Ok(r) => fail(&row.target, refusal(&r)),
        Err(e) => fail(&row.target, call_failure(&e)),
    }
}

/// What `fleet_fetch`, `fleet_show_app` and `fleet_action_status` answer for `row`.
fn action_answer(row: &crate::fleet::server::actions::ActionRow) -> Value {
    use crate::fleet::server::actions::{ActionKind, ActionState};
    match &row.state {
        ActionState::Done { path } if row.kind == ActionKind::ShowApp => text(path.clone(), false),
        ActionState::Done { path } => text(
            format!("Fetched {} from {} to {path}.", row.path, row.target),
            false,
        ),
        ActionState::Failed { error } => tool_error(error.clone()),
        ActionState::Running if row.approval.is_some() => {
            let a = row.approval.as_ref().expect("checked");
            let files: Vec<String> = a
                .files
                .iter()
                .map(|f| format!("{} ({})", f.path, size_words(f.size)))
                .collect();
            let left = a
                .expires_at
                .saturating_sub(crate::util::now_ms())
                .div_ceil(60_000);
            text(
                format!(
                    "awaiting owner approval ({}): {} isn't shared by {} ({}), so the owner was asked to approve sending {}. Call fleet_action_status with this id to wait for the answer; the request expires in {left} min.",
                    row.id,
                    row.path,
                    row.target,
                    a.reason,
                    files.join(", ")
                ),
                false,
            )
        }
        ActionState::Running => text(
            format!(
                "in progress ({}): call fleet_action_status with this id",
                row.id
            ),
            false,
        ),
    }
}

/// `size` bytes in words (`812 B`, `14 KiB`, `3.2 MiB`).
fn size_words(size: u64) -> String {
    match size {
        s if s < 1 << 10 => format!("{s} B"),
        s if s < 1 << 20 => format!("{} KiB", s.div_ceil(1 << 10)),
        s => format!("{:.1} MiB", s as f64 / (1u64 << 20) as f64),
    }
}

/// `fleet_action_status`: action `id`'s state, for the machine (and profile) that asked for it.
/// While it waits for the owner, waits up to [`Settings::action_wait`] for it to change.
///
/// [`Settings::action_wait`]: crate::fleet::server::Settings::action_wait
async fn fleet_action_status(
    state: &FleetState,
    caller: &str,
    profile: &str,
    args: &Value,
) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let Some(id) = arg(args, "id") else {
        return tool_error(
            "fleet_action_status needs `id`: the id fleet_fetch or fleet_show_app answered",
        );
    };
    let mine = || {
        state
            .actions
            .get(id, caller)
            .filter(|r| r.profile == profile)
    };
    let Some(row) = mine() else {
        return tool_error(format!("no action {id} (they are kept for an hour)"));
    };
    if row.approval.is_some() {
        if let (Some(mut over), Some(mut asking)) =
            (state.actions.watch(id), state.actions.asking(id))
        {
            // One wait in all: for the answer, then (approved) for the fetch to finish.
            let until = tokio::time::Instant::now() + state.settings.action_wait;
            let answered = async {
                tokio::select! {
                    _ = over.wait_for(|o| *o) => {}
                    _ = asking.wait_for(|a| !*a) => {}
                }
            };
            if tokio::time::timeout_at(until, answered).await.is_ok() {
                let _ = tokio::time::timeout_at(until, over.wait_for(|o| *o)).await;
            }
        }
        return match mine() {
            Some(row) => action_answer(&row),
            None => tool_error(format!("no action {id} (they are kept for an hour)")),
        };
    }
    action_answer(&row)
}

/// A `fleet_start`'s running slot ([`peers::Starts::admit`]): given back when dropped, unless
/// [`Slot::started`] handed it to the session it started.
struct Slot<'a> {
    state: &'a FleetState,
    key: Option<String>,
}

impl Slot<'_> {
    fn release(&mut self, session: Option<&str>) {
        if let Some(key) = self.key.take() {
            self.state
                .fleet_starts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .started(&key, session, Instant::now());
        }
    }

    /// The start began session `id`: it holds the slot now.
    fn started(&mut self, id: &str) {
        self.release(Some(id));
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.release(None);
    }
}

fn fleet_machines(state: &FleetState, caller: &str, profile: &str) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let now = Instant::now();
    let reg = state.registry();
    let mut names: Vec<&String> = reg
        .machine_names()
        .filter(|m| reg.is_online(m, now))
        .collect();
    names.sort();
    let lines: Vec<String> = names
        .into_iter()
        .filter_map(|m| reg.report_of(m).map(|r| (m, r)))
        .filter(|(_, r)| peers::serves(r, profile))
        .map(|(m, r)| {
            let role = r.role.unwrap_or_default().as_str();
            let mut load = Vec::new();
            if let Some(l) = r.load.load1 {
                load.push(format!("load {l:.1} on {} cores", r.load.cores));
            }
            if let Some(f) = r.load.mem_free {
                load.push(format!("{:.0}% memory free", f * 100.0));
            }
            load.push(format!("{} sessions", r.sessions.len()));
            let starts = if r.capabilities.iter().any(|c| c == capability::PEERS_STARTS) {
                "accepts fleet_start"
            } else {
                "does not accept fleet_start"
            };
            let you = if m == caller { " (this machine)" } else { "" };
            format!("- {m}{you}: {role}, {}; {starts}", load.join(", "))
        })
        .collect();
    if lines.is_empty() {
        return text(
            format!("No online machine serves the Claude Code profile {profile:?}."),
            false,
        );
    }
    text(lines.join("\n"), false)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    use super::*;
    use crate::fleet::proto::{
        Command, CommandResult, MachineReport, ProfileInfo, Repo, SessionInfo,
    };
    use crate::fleet::server::actions::ActionState;
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
    use crate::fleet::server::Settings;

    fn fleet(dir: &std::path::Path) -> Arc<FleetState> {
        let auth = FleetAuth::open(&dir.join("fleet.db")).unwrap();
        FleetState::new(
            auth,
            Settings {
                stale_after: Duration::from_secs(3600),
                ..Settings::default()
            },
        )
    }

    fn token(state: &FleetState, role: Role, name: &str) -> String {
        let code = state
            .auth
            .create_join_code(
                role,
                name,
                JOIN_TTL,
                "https://fleet.example",
                CodeTrust::System,
            )
            .unwrap();
        let code = JoinCode::decode(&code).unwrap().code;
        state.auth.redeem(&code).unwrap().0
    }

    fn machine(caps: &[&str], with_repo: bool) -> MachineReport {
        MachineReport {
            capabilities: caps.iter().map(|c| (*c).into()).collect(),
            profiles: vec![ProfileInfo {
                id: "personal".into(),
                ..ProfileInfo::default()
            }],
            repos: if with_repo {
                vec![Repo {
                    name: "app".into(),
                    path: "/Users/me/git/app".into(),
                    project: Some("acme/app".into()),
                }]
            } else {
                Vec::new()
            },
            ..MachineReport::default()
        }
    }

    const STARTS: &[&str] = &[
        capability::DISPATCH,
        capability::PROFILES,
        capability::PEERS,
        capability::PEERS_STARTS,
    ];
    const NO_STARTS: &[&str] = &[
        capability::DISPATCH,
        capability::PROFILES,
        capability::PEERS,
    ];

    /// The laptop (caller, no repo), mini-1 (takes starts, has the repo), mini-2 (has the repo,
    /// takes no starts). The laptop's token.
    fn three(state: &Arc<FleetState>) -> String {
        let laptop = token(state, Role::Machine, "laptop");
        let now = Instant::now();
        let mut reg = state.registry();
        reg.report("laptop", machine(STARTS, false), now);
        reg.report("mini-1", machine(STARTS, true), now);
        reg.report("mini-2", machine(NO_STARTS, true), now);
        laptop
    }

    async fn rpc(state: &Arc<FleetState>, profile: &str, token: &str, msg: Value) -> Value {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/fleet/v1/fleet-mcp/{profile}"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(msg.to_string()))
            .unwrap();
        let resp = crate::fleet::server::router(state.clone())
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn call(state: &Arc<FleetState>, profile: &str, token: &str, args: Value) -> Value {
        let v = rpc(
            state,
            profile,
            token,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                   "params": {"name": "fleet_start", "arguments": args}}),
        )
        .await;
        v["result"].clone()
    }

    /// Answer every `Dispatch` for `machine` with session `s-new`; the commands seen.
    fn answer(
        state: &Arc<FleetState>,
        machine: &'static str,
    ) -> (
        tokio::task::JoinHandle<()>,
        Arc<std::sync::Mutex<Vec<Command>>>,
    ) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (state, seen2) = (state.clone(), seen.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = state.registry().take_commands(machine);
                for q in cmds {
                    if let Command::Dispatch { name, .. } = &q.command {
                        seen2.lock().unwrap().push(q.command.clone());
                        let r = CommandResult {
                            ok: true,
                            session_id: Some("s-new".into()),
                            session: Some(SessionInfo {
                                session_id: "s-new".into(),
                                name: name.clone(),
                                ..SessionInfo::default()
                            }),
                            ..CommandResult::default()
                        };
                        state.registry().complete(machine, &q.id, r, Instant::now());
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        (task, seen)
    }

    fn result_text(r: &Value) -> &str {
        r["content"][0]["text"].as_str().unwrap()
    }

    async fn call_tool(state: &Arc<FleetState>, token: &str, tool: &str, args: Value) -> Value {
        let v = rpc(
            state,
            "personal",
            token,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                   "params": {"name": tool, "arguments": args}}),
        )
        .await;
        v["result"].clone()
    }

    fn row(id: &str, job: &str, name: &str, profile: Option<&str>) -> SessionInfo {
        SessionInfo {
            session_id: id.into(),
            job_id: job.into(),
            name: name.into(),
            profile: profile.map(Into::into),
            ..SessionInfo::default()
        }
    }

    /// `three` with mini-1 holding sessions (stop and remove capable), a second profile's too.
    fn with_sessions(state: &Arc<FleetState>) -> String {
        let laptop = three(state);
        let mut m = machine(
            &[STARTS, &[capability::STOP, capability::REMOVE]].concat(),
            true,
        );
        m.profiles.push(ProfileInfo {
            id: "work".into(),
            ..ProfileInfo::default()
        });
        m.sessions = vec![
            row("s-1111", "11111111", "watch slack", Some("personal")),
            row("s-2222", "22222222", "twin", Some("personal")),
            row("s-3333", "33333333", "twin", Some("personal")),
            row("s-4444", "44444444", "work thing", Some("work")),
        ];
        state.registry().report("mini-1", m, Instant::now());
        laptop
    }

    /// Answer every Stop/Remove for `machine` (`ok`, or refused); the commands seen.
    fn answer_ends(
        state: &Arc<FleetState>,
        machine: &'static str,
        ok: bool,
    ) -> (
        tokio::task::JoinHandle<()>,
        Arc<std::sync::Mutex<Vec<Command>>>,
    ) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (state, seen2) = (state.clone(), seen.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = state.registry().take_commands(machine);
                for q in cmds {
                    seen2.lock().unwrap().push(q.command.clone());
                    let r = CommandResult {
                        ok,
                        error: (!ok).then(|| "its worktree has commits on no remote".into()),
                        ..CommandResult::default()
                    };
                    state.registry().complete(machine, &q.id, r, Instant::now());
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        (task, seen)
    }

    #[tokio::test]
    async fn fleet_stop_and_remove_end_a_session_in_the_profile_by_id_job_or_name() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        for (tool, arg, want) in [
            (
                "fleet_stop",
                "s-1111",
                Command::Stop {
                    session_id: "s-1111".into(),
                },
            ),
            (
                "fleet_stop",
                "11111111",
                Command::Stop {
                    session_id: "s-1111".into(),
                },
            ),
            (
                "fleet_remove",
                "watch slack",
                Command::Remove {
                    session_id: "s-1111".into(),
                },
            ),
        ] {
            let (task, seen) = answer_ends(&state, "mini-1", true);
            let r = call_tool(&state, &laptop, tool, json!({"session": arg})).await;
            task.abort();
            assert_eq!(*seen.lock().unwrap(), [want], "{tool} {arg}");
            assert_eq!(r["isError"], false, "{r}");
            assert!(
                result_text(&r).contains("on mini-1 (session s-1111)"),
                "{r}"
            );
        }
    }

    #[tokio::test]
    async fn fleet_end_refuses_other_profiles_ambiguous_names_and_says_why_a_machine_refused() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let r = call_tool(&state, &laptop, "fleet_stop", json!({"session": "s-4444"})).await;
        assert_eq!(r["isError"], true, "another profile's session: {r}");
        let r = call_tool(&state, &laptop, "fleet_remove", json!({"session": "twin"})).await;
        assert_eq!(r["isError"], true);
        assert!(result_text(&r).contains("2 sessions are named"), "{r}");
        let r = call_tool(&state, &laptop, "fleet_remove", json!({})).await;
        assert_eq!(r["isError"], true);
        assert!(result_text(&r).contains("needs `session`"), "{r}");
        let (task, _) = answer_ends(&state, "mini-1", false);
        let r = call_tool(
            &state,
            &laptop,
            "fleet_remove",
            json!({"session": "s-2222"}),
        )
        .await;
        task.abort();
        assert_eq!(r["isError"], true);
        assert!(result_text(&r).contains("commits on no remote"), "{r}");
        // A caller outside the profile can't use them at all.
        let r = rpc(
            &state,
            "nobody",
            &laptop,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                   "params": {"name": "fleet_stop", "arguments": {"session": "s-1111"}}}),
        )
        .await;
        assert_eq!(r["result"]["isError"], true);
    }

    #[tokio::test]
    async fn tools_list_has_fleet_fetch_and_status() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        let v = rpc(
            &state,
            "personal",
            &laptop,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
        let tools = v["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "fleet_start",
                "fleet_machines",
                "fleet_stop",
                "fleet_remove",
                "fleet_fetch",
                "fleet_move",
                "fleet_show_app",
                "fleet_action_status"
            ]
        );
        assert_eq!(tools[2]["inputSchema"]["required"], json!(["session"]));
        assert_eq!(tools[0]["inputSchema"]["required"], json!(["prompt"]));
        for k in ["project", "prompt", "name", "machine", "model", "folder"] {
            assert!(
                tools[0]["inputSchema"]["properties"].get(k).is_some(),
                "{k}"
            );
        }
        let init = rpc(
            &state,
            "personal",
            &laptop,
            json!({"jsonrpc": "2.0", "id": 2, "method": "initialize",
                   "params": {"protocolVersion": "2025-06-18"}}),
        )
        .await;
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        // fleet_machines: one line per online machine serving the profile.
        let v = rpc(
            &state,
            "personal",
            &laptop,
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                   "params": {"name": "fleet_machines", "arguments": {}}}),
        )
        .await;
        let t = result_text(&v["result"]);
        assert_eq!(t.lines().count(), 3, "{t}");
        assert!(t.contains("- laptop (this machine): heavy"), "{t}");
        assert!(
            t.contains("- mini-1: heavy, 0 sessions; accepts fleet_start"),
            "{t}"
        );
        assert!(
            t.contains("- mini-2: heavy, 0 sessions; does not accept fleet_start"),
            "{t}"
        );
        // Views can't use it.
        let view = token(&state, Role::View, "phone");
        let req = Request::builder()
            .method("POST")
            .uri("/fleet/v1/fleet-mcp/personal")
            .header("authorization", format!("Bearer {view}"))
            .body(Body::from("{}"))
            .unwrap();
        let resp = crate::fleet::server::router(state.clone())
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn fleet_start_places_and_dispatches_in_the_url_profile() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        let (task, seen) = answer(&state, "mini-1");
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"project": "acme/app/web", "prompt": "fix the flaky test\nin web"}),
        )
        .await;
        task.abort();
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(
            result_text(&r),
            "Started \"fix the flaky test in web\" on mini-1 (session s-new). It shows in ListAgents as \"fix the flaky test in web (mini-1)\"."
        );
        let seen = seen.lock().unwrap();
        let [Command::Dispatch {
            repo,
            name,
            subdir,
            profile,
            model,
            ..
        }] = seen.as_slice()
        else {
            panic!("{seen:?}");
        };
        assert_eq!(repo, "app", "the machine's own name for the project");
        assert_eq!(name, "fix the flaky test in web");
        assert_eq!(subdir.as_deref(), Some("web"));
        assert_eq!(profile.as_deref(), Some("personal"));
        assert_eq!(*model, None);
        assert_eq!(state.fleet_starts.lock().unwrap().running(), 1);
    }

    #[tokio::test]
    async fn fleet_start_with_folder_goes_to_a_machine_that_makes_folders() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        // mini-1 takes starts but is too old for folders: nothing to place on.
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"prompt": "sketch an idea", "folder": true}),
        )
        .await;
        assert_eq!(r["isError"], true, "{r}");
        assert!(
            result_text(&r).contains("without a project"),
            "{}",
            result_text(&r)
        );
        // Both at once is refused, as is neither.
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"project": "acme/app", "prompt": "go", "folder": true}),
        )
        .await;
        assert_eq!(r["isError"], true, "{r}");
        let r = call(&state, "personal", &laptop, json!({"prompt": "go"})).await;
        assert_eq!(r["isError"], true, "{r}");
        // mini-1 makes folders now (and has no repo: none is needed).
        let caps = [STARTS, &[capability::HOME_FOLDER]].concat();
        state
            .registry()
            .report("mini-1", machine(&caps, false), Instant::now());
        let (task, seen) = answer(&state, "mini-1");
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"prompt": "sketch an idea", "folder": true}),
        )
        .await;
        task.abort();
        assert_eq!(r["isError"], false, "{r}");
        let seen = seen.lock().unwrap();
        let [Command::Dispatch {
            repo,
            folder,
            clone,
            ..
        }] = seen.as_slice()
        else {
            panic!("{seen:?}");
        };
        assert!(*folder);
        assert_eq!(repo, "");
        assert_eq!(*clone, None);
    }

    #[tokio::test]
    async fn fleet_start_on_the_callers_own_machine_shows_the_plain_name() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let mini = token(&state, Role::Machine, "mini-1");
        three(&state);
        let (task, _) = answer(&state, "mini-1");
        let r = call(
            &state,
            "personal",
            &mini,
            json!({"project": "app", "prompt": "go", "name": "helper", "machine": "mini-1"}),
        )
        .await;
        task.abort();
        assert_eq!(
            result_text(&r),
            "Started \"helper\" on mini-1 (session s-new). It shows in ListAgents as \"helper\"."
        );
    }

    #[tokio::test]
    async fn fleet_start_refuses_profile_the_caller_does_not_serve() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        let r = call(
            &state,
            "work",
            &laptop,
            json!({"project": "acme/app", "prompt": "go"}),
        )
        .await;
        assert_eq!(r["isError"], true);
        assert!(result_text(&r).contains("profile \"work\""), "{r}");
        assert!(state.registry().take_commands("mini-1").is_empty());
    }

    #[tokio::test]
    async fn fleet_start_location_targets_keep_to_machines_that_take_starts() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        // All three are untagged (remote); only mini-1 takes starts and has the repo.
        let (task, seen) = answer(&state, "mini-1");
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"project": "acme/app", "prompt": "go", "machine": "@remote"}),
        )
        .await;
        task.abort();
        assert_eq!(r["isError"], false, "{r}");
        assert!(result_text(&r).contains("on mini-1"), "{r}");
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(state.registry().take_commands("mini-2").is_empty());
        // No machine at @local.
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"project": "acme/app", "prompt": "go", "machine": "@local"}),
        )
        .await;
        assert_eq!(r["isError"], true, "{r}");
        // With mini-1 no longer taking starts, @remote never falls to mini-2.
        state
            .registry()
            .report("mini-1", machine(NO_STARTS, true), Instant::now());
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"project": "acme/app", "prompt": "go", "machine": "@remote"}),
        )
        .await;
        assert_eq!(r["isError"], true, "{r}");
        assert!(
            result_text(&r).starts_with("the session didn't start:"),
            "{r}"
        );
        assert!(state.registry().take_commands("mini-2").is_empty());
    }

    #[tokio::test]
    async fn fleet_start_refuses_machine_without_peers_starts() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"project": "acme/app", "prompt": "go", "machine": "mini-2"}),
        )
        .await;
        assert_eq!(r["isError"], true);
        assert!(result_text(&r).contains("doesn't accept"), "{r}");
        assert!(state.registry().take_commands("mini-2").is_empty());
        // Placed by the server: mini-2 is never a candidate, so mini-1 going away leaves none.
        state
            .registry()
            .report("mini-1", machine(NO_STARTS, true), Instant::now());
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"project": "acme/app", "prompt": "go"}),
        )
        .await;
        assert_eq!(r["isError"], true, "{r}");
        assert!(
            result_text(&r).starts_with("the session didn't start:"),
            "{r}"
        );
        assert!(state.registry().take_commands("mini-2").is_empty());
        assert_eq!(state.fleet_starts.lock().unwrap().running(), 0);
        // A bad project.
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"project": "acme/../x", "prompt": "go"}),
        )
        .await;
        assert_eq!(r["isError"], true);
    }

    #[tokio::test]
    async fn fleet_start_rate_limit_is_a_tool_error() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        let (task, _) = answer(&state, "mini-1");
        for _ in 0..peers::STARTS_PER_MINUTE {
            let r = call(
                &state,
                "personal",
                &laptop,
                json!({"project": "acme/app", "prompt": "go"}),
            )
            .await;
            assert_eq!(r["isError"], false, "{r}");
        }
        let r = call(
            &state,
            "personal",
            &laptop,
            json!({"project": "acme/app", "prompt": "go"}),
        )
        .await;
        task.abort();
        assert_eq!(r["isError"], true);
        assert!(result_text(&r).contains("try again in"), "{r}");
    }

    #[tokio::test]
    async fn a_dropped_fleet_start_frees_its_running_slot() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        // Nobody answers: the call waits for mini-1 until it is dropped.
        let (s2, t2) = (state.clone(), laptop.clone());
        let call_task = tokio::spawn(async move {
            call(
                &s2,
                "personal",
                &t2,
                json!({"project": "acme/app", "prompt": "go"}),
            )
            .await
        });
        let mut queued = false;
        for _ in 0..500 {
            if state.fleet_starts.lock().unwrap().running() == 1
                && !state.registry().take_commands("mini-1").is_empty()
            {
                queued = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert!(queued, "the dispatch was queued with a slot held");
        call_task.abort();
        let _ = call_task.await;
        assert_eq!(
            state.fleet_starts.lock().unwrap().running(),
            0,
            "a dropped request gives its slot back"
        );
    }

    // fleet_fetch and fleet_action_status.

    /// A fleet whose machines go offline after `stale`, with uploads under `dir`.
    fn fleet_for_fetch(dir: &std::path::Path, stale: Duration) -> Arc<FleetState> {
        let auth = FleetAuth::open(&dir.join("fleet.db")).unwrap();
        FleetState::new(
            auth,
            Settings {
                stale_after: stale,
                uploads: Some(crate::fleet::server::uploads::UploadSettings::under(
                    dir.join("uploads"),
                )),
                ..Settings::default()
            },
        )
    }

    /// `three` with mini-1 sharing files and the laptop receiving them; the laptop's token.
    fn fetchers(state: &Arc<FleetState>) -> String {
        let laptop = three(state);
        let now = Instant::now();
        let mut reg = state.registry();
        let receive = [STARTS, &[capability::ACTIONS_RECEIVE]].concat();
        reg.report("laptop", machine(&receive, false), now);
        let share = [STARTS, &[capability::ACTIONS_FETCH]].concat();
        reg.report("mini-1", machine(&share, true), now);
        laptop
    }

    fn fetched_file() -> CommandResult {
        CommandResult {
            ok: true,
            action_file: Some(crate::fleet::proto::ActionFile {
                upload_id: "0123456789abcdef0123456789abcdef".into(),
                name: "out.log".into(),
                size: 5,
                sha256: "ab".repeat(32),
            }),
            ..CommandResult::default()
        }
    }

    type Seen = Arc<std::sync::Mutex<Vec<(&'static str, Command)>>>;

    /// mini-1 starts the upload of action `action_id`'s file (`out.log`, 5 bytes) as its route
    /// would; the upload's id.
    fn upload_for(state: &FleetState, action_id: &str) -> String {
        let req = crate::fleet::proto::UploadRequest {
            name: "out.log".into(),
            size: 5,
            sha256: "ab".repeat(32),
            mime: String::new(),
        };
        let up = state.uploads.as_ref().unwrap();
        let st = up
            .create_action("machine:mini-1", action_id, "laptop", &req, Instant::now())
            .unwrap();
        assert!(state.actions.set_upload(action_id, &st.upload_id));
        st.upload_id
    }

    /// Answer mini-1's `ActionFetch` with `fetch` and the laptop's `ActionReceive` with the path
    /// it lands at; every command seen, in order, with its machine.
    fn answer_fetch(
        state: &Arc<FleetState>,
        fetch: CommandResult,
    ) -> (tokio::task::JoinHandle<()>, Seen) {
        answer_fetch_with(state, fetch, None)
    }

    /// [`answer_fetch`], mini-1 uploading the file first, and naming `other` as its upload
    /// when given.
    fn answer_fetch_with(
        state: &Arc<FleetState>,
        fetch: CommandResult,
        other: Option<String>,
    ) -> (tokio::task::JoinHandle<()>, Seen) {
        let seen: Seen = Arc::default();
        let (state, seen2) = (state.clone(), seen.clone());
        let task = tokio::spawn(async move {
            loop {
                for m in ["mini-1", "laptop"] {
                    let cmds = state.registry().take_commands(m);
                    for q in cmds {
                        seen2.lock().unwrap().push((m, q.command.clone()));
                        let r = match &q.command {
                            Command::ActionFetch { action_id, .. } => {
                                let mut r = fetch.clone();
                                if let Some(f) = r.action_file.as_mut() {
                                    let own = upload_for(&state, action_id);
                                    f.upload_id = other.clone().unwrap_or(own);
                                }
                                r
                            }
                            Command::ActionReceive { to, name, .. } => CommandResult {
                                ok: true,
                                path: Some(format!("{to}/.pooltime-fetched/{name}")),
                                ..CommandResult::default()
                            },
                            _ => CommandResult::default(),
                        };
                        state.registry().complete(m, &q.id, r, Instant::now());
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        (task, seen)
    }

    fn fetch_args() -> Value {
        json!({"machine": "mini-1", "path": "/Users/me/git/app/out.log", "to": "/Users/me/git/web"})
    }

    #[tokio::test]
    async fn fleet_fetch_runs_target_then_requester_and_answers_the_path() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let laptop = fetchers(&state);
        let (task, seen) = answer_fetch(&state, fetched_file());
        let r = call_tool(&state, &laptop, "fleet_fetch", fetch_args()).await;
        task.abort();
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(
            result_text(&r),
            "Fetched /Users/me/git/app/out.log from mini-1 to /Users/me/git/web/.pooltime-fetched/out.log."
        );
        let seen = seen.lock().unwrap();
        let [(
            "mini-1",
            Command::ActionFetch {
                action_id, path, ..
            },
        ), (
            "laptop",
            Command::ActionReceive {
                action_id: received_for,
                upload_id,
                name,
                size,
                sha256,
                to,
            },
        )] = seen.as_slice()
        else {
            panic!("{seen:?}");
        };
        assert_eq!(path, "/Users/me/git/app/out.log");
        assert_eq!(received_for, action_id);
        assert_eq!(
            Some(upload_id),
            state.actions.row(action_id).unwrap().upload_id.as_ref()
        );
        assert_eq!((name.as_str(), *size), ("out.log", 5));
        assert_eq!(*sha256, "ab".repeat(32));
        assert_eq!(to, "/Users/me/git/web");
        let row = state.actions.get(action_id, "laptop").unwrap();
        assert_eq!(
            row.state,
            ActionState::Done {
                path: "/Users/me/git/web/.pooltime-fetched/out.log".into()
            }
        );
    }

    // Fetches that ask the owner.

    /// What mini-1's agent knows of the asked-about file (as `upload_for` uploads it).
    fn asked_facts() -> crate::fleet::proto::FetchFacts {
        crate::fleet::proto::FetchFacts {
            path: "/Users/me/.claude-work/product-feedback/notes.md".into(),
            size: 5,
            mtime_ms: 1,
            sha256: "ab".repeat(32),
            reason: "it is in a Claude Code folder".into(),
        }
    }

    /// `fetchers` with mini-1 able to ask the owner, its session `s-1111` listed on the laptop.
    fn askers(state: &Arc<FleetState>) -> String {
        let laptop = fetchers(state);
        let now = Instant::now();
        let mut reg = state.registry();
        let mut me = machine(&[STARTS, &[capability::ACTIONS_RECEIVE]].concat(), false);
        me.sessions = vec![row("s-1111", "11111111", "fix login", Some("personal"))];
        reg.report("laptop", me, now);
        let caps = [
            STARTS,
            &[
                capability::ACTIONS_FETCH,
                capability::ACTIONS_FETCH_APPROVAL,
            ],
        ]
        .concat();
        reg.report("mini-1", machine(&caps, true), now);
        laptop
    }

    /// mini-1 answers an asked fetch with [`asked_facts`] and an approved one with the file;
    /// the laptop receives it.
    fn answer_asks(state: &Arc<FleetState>) -> (tokio::task::JoinHandle<()>, Seen) {
        answer_asks_with(state, asked_facts())
    }

    /// [`answer_asks`], mini-1 asking with `facts`.
    fn answer_asks_with(
        state: &Arc<FleetState>,
        facts: crate::fleet::proto::FetchFacts,
    ) -> (tokio::task::JoinHandle<()>, Seen) {
        let seen: Seen = Arc::default();
        let (state, seen2) = (state.clone(), seen.clone());
        let task = tokio::spawn(async move {
            loop {
                for m in ["mini-1", "laptop"] {
                    let cmds = state.registry().take_commands(m);
                    for q in cmds {
                        seen2.lock().unwrap().push((m, q.command.clone()));
                        let r = match &q.command {
                            Command::ActionFetch {
                                approved: None,
                                ask: true,
                                ..
                            } => CommandResult {
                                approval: Some(facts.clone()),
                                ..CommandResult::err(
                                    "not shared: ~/.claude-work/product-feedback/notes.md is a credentials or settings file",
                                )
                            },
                            Command::ActionFetch {
                                action_id,
                                approved: Some(_),
                                ..
                            } => {
                                let own = upload_for(&state, action_id);
                                let mut r = fetched_file();
                                let f = r.action_file.as_mut().unwrap();
                                f.upload_id = own;
                                r
                            }
                            Command::ActionReceive { to, name, .. } => CommandResult {
                                ok: true,
                                path: Some(format!("{to}/.pooltime-fetched/{name}")),
                                ..CommandResult::default()
                            },
                            _ => CommandResult::err("not asked"),
                        };
                        state.registry().complete(m, &q.id, r, Instant::now());
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        (task, seen)
    }

    fn asked_args() -> Value {
        json!({"machine": "mini-1", "path": "~/.claude-work/product-feedback/notes.md",
               "to": "/Users/me/git/web", "session": "s-1111"})
    }

    /// The action id an `awaiting owner approval (<id>)` answer names.
    fn awaiting_id(r: &Value) -> String {
        let t = result_text(r);
        let rest = t
            .strip_prefix("awaiting owner approval (")
            .unwrap_or_else(|| panic!("{t}"));
        rest.split(')').next().unwrap().to_owned()
    }

    #[tokio::test]
    async fn an_approved_fetch_asks_once_lists_the_request_and_then_fetches() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let laptop = askers(&state);
        let (task, seen) = answer_asks(&state);
        let r = call_tool(&state, &laptop, "fleet_fetch", asked_args()).await;
        assert_eq!(r["isError"], false, "{r}");
        let id = awaiting_id(&r);
        let t = result_text(&r);
        assert!(
            t.contains("/Users/me/.claude-work/product-feedback/notes.md (5 B)")
                && t.contains("it is in a Claude Code folder")
                && t.contains("fleet_action_status"),
            "{t}"
        );
        let snap = state.snapshot();
        let [a] = snap.approvals.as_slice() else {
            panic!("{:?}", snap.approvals);
        };
        assert_eq!(
            (a.id.as_str(), a.requester.as_str(), a.target.as_str()),
            (id.as_str(), "laptop", "mini-1")
        );
        assert_eq!(a.session_name.as_deref(), Some("fix login"));
        assert_eq!(a.files[0].size, 5);
        assert!(a.expires_at > a.created_at);
        // A view answers; the waiting status call then reports the fetch.
        let st = state.clone();
        let decide = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            st.actions.decide(&awaiting_id_for(&st), true, 0).unwrap();
        });
        let r = call_tool(&state, &laptop, "fleet_action_status", json!({"id": id})).await;
        decide.await.unwrap();
        task.abort();
        assert_eq!(r["isError"], false, "{r}");
        assert!(result_text(&r).starts_with("Fetched "), "{r}");
        assert!(state.snapshot().approvals.is_empty());
        let seen = seen.lock().unwrap();
        let fetches: Vec<_> = seen
            .iter()
            .filter_map(|(m, c)| match c {
                Command::ActionFetch { ask, approved, .. } => Some((*m, *ask, approved.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            fetches,
            [
                ("mini-1", true, None),
                ("mini-1", false, Some(asked_facts()))
            ]
        );
    }

    /// The one open approval's id.
    fn awaiting_id_for(state: &FleetState) -> String {
        state.actions.approvals()[0].id.clone()
    }

    #[tokio::test]
    async fn a_denied_or_unanswered_fetch_fails_saying_so() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let laptop = askers(&state);
        let (task, seen) = answer_asks(&state);
        let r = call_tool(&state, &laptop, "fleet_fetch", asked_args()).await;
        let id = awaiting_id(&r);
        let mut over = state.actions.watch(&id).unwrap();
        state.actions.decide(&id, false, 0).unwrap();
        over.wait_for(|o| *o).await.unwrap();
        let r = call_tool(&state, &laptop, "fleet_action_status", json!({"id": id})).await;
        assert_eq!(r["isError"], true, "{r}");
        assert!(result_text(&r).starts_with("the owner denied sending /Users/me/.claude-work/product-feedback/notes.md from mini-1"), "{r}");
        task.abort();
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "denied: asked once, never sent"
        );

        // Unanswered: it expires.
        let d = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&d.path().join("fleet.db")).unwrap();
        let state = FleetState::new(
            auth,
            Settings {
                stale_after: Duration::from_secs(3600),
                uploads: Some(crate::fleet::server::uploads::UploadSettings::under(
                    d.path().join("uploads"),
                )),
                approval_wait: Duration::from_millis(100),
                ..Settings::default()
            },
        );
        let laptop = askers(&state);
        let (task, _) = answer_asks(&state);
        let r = call_tool(&state, &laptop, "fleet_fetch", asked_args()).await;
        let id = awaiting_id(&r);
        let r = call_tool(&state, &laptop, "fleet_action_status", json!({"id": id})).await;
        task.abort();
        assert_eq!(r["isError"], true, "{r}");
        assert!(
            result_text(&r).contains("didn't answer within 1 min;"),
            "{r}"
        );
        assert!(state.snapshot().approvals.is_empty());
    }

    #[tokio::test]
    async fn an_upload_that_is_not_the_approved_file_is_never_handed_on() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let laptop = askers(&state);
        let facts = crate::fleet::proto::FetchFacts {
            sha256: "cd".repeat(32),
            ..asked_facts()
        };
        let (task, seen) = answer_asks_with(&state, facts);
        let r = call_tool(&state, &laptop, "fleet_fetch", asked_args()).await;
        let id = awaiting_id(&r);
        let mut over = state.actions.watch(&id).unwrap();
        state.actions.decide(&id, true, 0).unwrap();
        over.wait_for(|o| *o).await.unwrap();
        task.abort();
        let r = call_tool(&state, &laptop, "fleet_action_status", json!({"id": id})).await;
        assert_eq!(r["isError"], true, "{r}");
        assert!(
            result_text(&r).contains("not the one the owner approved"),
            "{r}"
        );
        assert!(
            !seen
                .lock()
                .unwrap()
                .iter()
                .any(|(_, c)| matches!(c, Command::ActionReceive { .. })),
            "the laptop is never told to fetch it"
        );
    }

    #[tokio::test]
    async fn an_agent_without_approvals_is_never_asked() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let laptop = fetchers(&state);
        let (task, seen) = answer_fetch(
            &state,
            CommandResult::err("not shared: /x is not in a repo, repo root or [actions] fetch_roots folder on this machine"),
        );
        let r = call_tool(&state, &laptop, "fleet_fetch", fetch_args()).await;
        task.abort();
        assert_eq!(r["isError"], true, "{r}");
        assert!(result_text(&r).contains("not shared:"), "{r}");
        let seen = seen.lock().unwrap();
        assert!(matches!(
            seen.as_slice(),
            [(
                "mini-1",
                Command::ActionFetch {
                    ask: false,
                    approved: None,
                    ..
                }
            )]
        ));
        assert!(state.snapshot().approvals.is_empty());
    }

    #[tokio::test]
    async fn fleet_fetch_refusals() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(60));
        let laptop = fetchers(&state);
        let share = [STARTS, &[capability::ACTIONS_FETCH]].concat();
        let now = Instant::now();
        {
            let mut reg = state.registry();
            // Last heard from long ago: offline.
            let then = now.checked_sub(Duration::from_secs(120)).unwrap();
            reg.report("mini-2", machine(&share, true), then);
            // Online, but shares nothing.
            reg.report("mini-3", machine(STARTS, true), now);
            // Shares, in another profile only.
            let mut work = machine(&share, true);
            work.profiles[0].id = "work".into();
            reg.report("mini-5", work, now);
            // Serves the profile but can't receive.
            reg.report("mini-4", machine(&share, true), now);
        }
        let mini4 = token(&state, Role::Machine, "mini-4");
        let refused = |r: Value, want: &str| {
            assert_eq!(r["isError"], true, "{r}");
            assert!(result_text(&r).contains(want), "{want}: {r}");
        };
        let with = |m: &str| {
            let mut a = fetch_args();
            a["machine"] = json!(m);
            a
        };
        refused(
            call_tool(&state, &laptop, "fleet_fetch", with("mini-9")).await,
            "no fleet machine is named mini-9",
        );
        refused(
            call_tool(&state, &laptop, "fleet_fetch", with("mini-2")).await,
            "machine mini-2 is offline",
        );
        refused(
            call_tool(&state, &laptop, "fleet_fetch", with("mini-3")).await,
            "machine mini-3 doesn't share files",
        );
        refused(
            call_tool(&state, &laptop, "fleet_fetch", with("mini-5")).await,
            "machine mini-5 doesn't serve the Claude Code profile \"personal\"",
        );
        refused(
            call_tool(&state, &laptop, "fleet_fetch", with("laptop")).await,
            "that file is on this machine already",
        );
        refused(
            call_tool(&state, &mini4, "fleet_fetch", fetch_args()).await,
            "this machine's agent can't receive fetched files",
        );
        refused(
            call_tool(&state, &laptop, "fleet_fetch", json!({"machine": "mini-1"})).await,
            "fleet_fetch needs",
        );
        for m in ["mini-1", "mini-2", "mini-3", "mini-4", "mini-5", "laptop"] {
            assert!(state.registry().take_commands(m).is_empty(), "{m}");
        }
        // The target's own refusal is passed through, naming the machine; nothing is received.
        let (task, seen) = answer_fetch(
            &state,
            CommandResult::err(
                "not shared: /Users/me/git/app/out.log is outside the shared folders",
            ),
        );
        let r = call_tool(&state, &laptop, "fleet_fetch", fetch_args()).await;
        task.abort();
        refused(r, "machine mini-1: not shared: /Users/me/git/app/out.log");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    // fleet_show_app.

    /// `three` with mini-1 showing apps and the laptop sending them; the laptop's token.
    fn app_showers(state: &Arc<FleetState>) -> String {
        let laptop = three(state);
        let now = Instant::now();
        let mut reg = state.registry();
        let send = [STARTS, &[capability::ACTIONS_SEND]].concat();
        reg.report("laptop", machine(&send, false), now);
        let show = [STARTS, &[capability::ACTIONS_SHOW_APP]].concat();
        reg.report("mini-1", machine(&show, true), now);
        laptop
    }

    fn show_args() -> Value {
        json!({"machine": "mini-1", "artifact": "/Users/me/git/app/build/app-debug.apk"})
    }

    /// Answer the laptop's `ActionSend` (uploading the app as its route would, or naming
    /// `other`) and mini-1's `ShowApp` with `shown`; every command seen, in order.
    fn answer_show(
        state: &Arc<FleetState>,
        shown: CommandResult,
        other: Option<String>,
    ) -> (tokio::task::JoinHandle<()>, Seen) {
        let seen: Seen = Arc::default();
        let (state, seen2) = (state.clone(), seen.clone());
        let task = tokio::spawn(async move {
            loop {
                for m in ["mini-1", "laptop"] {
                    let cmds = state.registry().take_commands(m);
                    for q in cmds {
                        seen2.lock().unwrap().push((m, q.command.clone()));
                        let r = match &q.command {
                            Command::ActionSend { action_id, .. } => {
                                let req = crate::fleet::proto::UploadRequest {
                                    name: "app-debug.apk".into(),
                                    size: 7,
                                    sha256: "cd".repeat(32),
                                    mime: String::new(),
                                };
                                let up = state.uploads.as_ref().unwrap();
                                let st = up
                                    .create_app(
                                        "machine:laptop",
                                        action_id,
                                        "mini-1",
                                        &req,
                                        Instant::now(),
                                    )
                                    .unwrap();
                                assert!(state.actions.set_upload(action_id, &st.upload_id));
                                CommandResult {
                                    ok: true,
                                    action_file: Some(crate::fleet::proto::ActionFile {
                                        upload_id: other.clone().unwrap_or(st.upload_id),
                                        name: "app-debug.apk".into(),
                                        size: 7,
                                        sha256: "cd".repeat(32),
                                    }),
                                    ..CommandResult::default()
                                }
                            }
                            Command::ShowApp { .. } => shown.clone(),
                            _ => CommandResult::default(),
                        };
                        state.registry().complete(m, &q.id, r, Instant::now());
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        (task, seen)
    }

    fn shown_app(started: bool) -> CommandResult {
        CommandResult {
            ok: true,
            show_app: Some(crate::fleet::proto::ShowAppOutcome {
                package: "com.example.app".into(),
                device: "emulator-5554".into(),
                started_emulator: started,
            }),
            ..CommandResult::default()
        }
    }

    #[tokio::test]
    async fn fleet_show_app_sends_from_the_requester_then_shows_on_the_target() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let laptop = app_showers(&state);
        let (task, seen) = answer_show(&state, shown_app(true), None);
        let r = call_tool(&state, &laptop, "fleet_show_app", show_args()).await;
        task.abort();
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(
            result_text(&r),
            "Installed com.example.app on mini-1 in its Android emulator emulator-5554 and launched it (it started the emulator first)."
        );
        let seen = seen.lock().unwrap();
        let [("laptop", Command::ActionSend { action_id, path }), (
            "mini-1",
            Command::ShowApp {
                action_id: shown_for,
                upload_id,
                size,
                sha256,
            },
        )] = seen.as_slice()
        else {
            panic!("{seen:?}");
        };
        assert_eq!(path, "/Users/me/git/app/build/app-debug.apk");
        assert_eq!(shown_for, action_id);
        assert_eq!((*size, sha256.as_str()), (7, "cd".repeat(32).as_str()));
        // Shown: the server's copy of the app is done with (its data deleted).
        let up = state.uploads.as_ref().unwrap();
        let st = up
            .status("machine:laptop", upload_id, Instant::now())
            .unwrap();
        assert_eq!(st.state, crate::fleet::proto::UploadState::Done);
    }

    #[tokio::test]
    async fn fleet_show_app_refusals() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(60));
        let laptop = app_showers(&state);
        let show = [STARTS, &[capability::ACTIONS_SHOW_APP]].concat();
        {
            let mut reg = state.registry();
            // Online, but an older agent (or show_apps off).
            reg.report("mini-3", machine(STARTS, true), Instant::now());
            // Shows apps, but can't send one.
            reg.report("mini-4", machine(&show, true), Instant::now());
        }
        let mini4 = token(&state, Role::Machine, "mini-4");
        let refused = |r: Value, want: &str| {
            assert_eq!(r["isError"], true, "{r}");
            assert!(result_text(&r).contains(want), "{want}: {r}");
        };
        let with = |m: &str| {
            let mut a = show_args();
            a["machine"] = json!(m);
            a
        };
        refused(
            call_tool(&state, &laptop, "fleet_show_app", with("mini-3")).await,
            "machine mini-3 doesn't install apps",
        );
        refused(
            call_tool(&state, &laptop, "fleet_show_app", with("laptop")).await,
            "machine laptop is this machine",
        );
        refused(
            call_tool(&state, &mini4, "fleet_show_app", show_args()).await,
            "this machine's agent can't send apps",
        );
        refused(
            call_tool(
                &state,
                &laptop,
                "fleet_show_app",
                json!({"machine": "mini-1"}),
            )
            .await,
            "fleet_show_app needs",
        );
        for m in ["mini-1", "mini-3", "mini-4", "laptop"] {
            assert!(state.registry().take_commands(m).is_empty(), "{m}");
        }
        // The target's refusal is passed through, and the app it was sent is deleted.
        let (task, seen) = answer_show(
            &state,
            CommandResult::err("no Android emulator (AVD) is set up on this machine"),
            None,
        );
        let r = call_tool(&state, &laptop, "fleet_show_app", show_args()).await;
        task.abort();
        refused(r, "machine mini-1: no Android emulator (AVD) is set up");
        let action = match &seen.lock().unwrap()[0] {
            (_, Command::ActionSend { action_id, .. }) => action_id.clone(),
            other => panic!("{other:?}"),
        };
        let upload = state.actions.row(&action).unwrap().upload_id.unwrap();
        let up = state.uploads.as_ref().unwrap();
        assert!(up
            .status("machine:laptop", &upload, Instant::now())
            .is_err());
        // An upload the requester didn't make for this action is never shown.
        let (task, seen) = answer_show(&state, shown_app(false), Some("f".repeat(32)));
        let r = call_tool(&state, &laptop, "fleet_show_app", show_args()).await;
        task.abort();
        refused(r, "machine laptop: its agent sent another upload");
        assert!(seen
            .lock()
            .unwrap()
            .iter()
            .all(|(_, c)| !matches!(c, Command::ShowApp { .. })));
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_fetch_answers_in_progress_then_status_has_it() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let laptop = fetchers(&state);
        // Nobody answers yet: the tool gives up waiting after 45 s.
        let r = call_tool(&state, &laptop, "fleet_fetch", fetch_args()).await;
        assert_eq!(r["isError"], false, "{r}");
        let t = result_text(&r);
        let id = t
            .strip_prefix("in progress (")
            .and_then(|t| t.split_once(')'))
            .map(|(id, _)| id.to_owned())
            .unwrap_or_else(|| panic!("{t}"));
        assert_eq!(
            t,
            format!("in progress ({id}): call fleet_action_status with this id")
        );
        let status = |s: Arc<FleetState>, tok: String, id: String| async move {
            call_tool(&s, &tok, "fleet_action_status", json!({ "id": id })).await
        };
        let r = status(state.clone(), laptop.clone(), id.clone()).await;
        assert_eq!(result_text(&r), t);
        // Both machines answer, the target later than a command's usual 60 s wait: hashing and
        // uploading the file may take that long.
        tokio::time::sleep(Duration::from_secs(30)).await;
        let (task, _) = answer_fetch(&state, fetched_file());
        let mut done = None;
        for _ in 0..1000 {
            let r = status(state.clone(), laptop.clone(), id.clone()).await;
            if !result_text(&r).starts_with("in progress") {
                done = Some(r);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        task.abort();
        let r = done.expect("the fetch finished");
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(
            result_text(&r),
            "Fetched /Users/me/git/app/out.log from mini-1 to /Users/me/git/web/.pooltime-fetched/out.log."
        );
    }

    #[tokio::test]
    async fn an_action_whose_requester_went_offline_fails_and_frees_its_upload() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_millis(500));
        let laptop = fetchers(&state);
        let mini = token(&state, Role::Machine, "mini-1");
        let made: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
        // mini-1 uploads the file through the action's route, then answers once the laptop is
        // offline.
        let (s2, made2) = (state.clone(), made.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = s2.registry().take_commands("mini-1");
                for q in cmds {
                    let Command::ActionFetch { action_id, .. } = &q.command else {
                        continue;
                    };
                    let body = json!({"name": "out.log", "size": 5, "sha256": "ab".repeat(32)});
                    let req = Request::builder()
                        .method("POST")
                        .uri(format!("/fleet/v1/actions/{action_id}/upload"))
                        .header("authorization", format!("Bearer {mini}"))
                        .header("content-type", "application/json")
                        .header(
                            crate::fleet::proto::VERSION_HEADER,
                            crate::fleet::proto::PROTOCOL_VERSION.to_string(),
                        )
                        .body(Body::from(body.to_string()))
                        .unwrap();
                    let resp = crate::fleet::server::router(s2.clone())
                        .oneshot(req)
                        .await
                        .unwrap();
                    assert_eq!(resp.status(), StatusCode::OK);
                    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                        .await
                        .unwrap();
                    let st: crate::fleet::proto::UploadStatus =
                        serde_json::from_slice(&bytes).unwrap();
                    *made2.lock().unwrap() = Some(st.upload_id.clone());
                    while s2.registry().is_online("laptop", Instant::now()) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    let mut r = fetched_file();
                    r.action_file.as_mut().unwrap().upload_id = st.upload_id;
                    s2.registry().complete("mini-1", &q.id, r, Instant::now());
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        let r = call_tool(&state, &laptop, "fleet_fetch", fetch_args()).await;
        task.abort();
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(result_text(&r), "machine laptop: offline");
        let upload = made.lock().unwrap().clone().expect("mini-1 uploaded");
        let up = state.uploads.as_ref().unwrap();
        assert!(
            up.status("machine:mini-1", &upload, Instant::now())
                .is_err(),
            "the upload is deleted"
        );
    }

    #[tokio::test]
    async fn action_status_is_only_for_the_requesting_machine() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let laptop = fetchers(&state);
        let (task, seen) = answer_fetch(&state, fetched_file());
        let r = call_tool(&state, &laptop, "fleet_fetch", fetch_args()).await;
        task.abort();
        assert_eq!(r["isError"], false, "{r}");
        let Some((_, Command::ActionFetch { action_id, .. })) =
            seen.lock().unwrap().first().cloned()
        else {
            panic!("no fetch");
        };
        let r = call_tool(
            &state,
            &laptop,
            "fleet_action_status",
            json!({ "id": action_id }),
        )
        .await;
        assert!(result_text(&r).starts_with("Fetched "), "{r}");
        let mini = token(&state, Role::Machine, "mini-1");
        let r = call_tool(
            &state,
            &mini,
            "fleet_action_status",
            json!({ "id": action_id }),
        )
        .await;
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(
            result_text(&r),
            format!("no action {action_id} (they are kept for an hour)")
        );
        let r = call_tool(
            &state,
            &laptop,
            "fleet_action_status",
            json!({ "id": "a00" }),
        )
        .await;
        assert_eq!(result_text(&r), "no action a00 (they are kept for an hour)");
    }

    #[tokio::test]
    async fn a_target_naming_another_upload_fails_and_nothing_is_received() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let laptop = fetchers(&state);
        // Another action's file on mini-1, which the laptop could fetch.
        let other_action = state
            .actions
            .start(
                "personal",
                "laptop",
                "mini-1",
                "/x",
                "/Users/me/git/web",
                Instant::now(),
            )
            .unwrap();
        let other = upload_for(&state, &other_action);
        let (task, seen) = answer_fetch_with(&state, fetched_file(), Some(other.clone()));
        let r = call_tool(&state, &laptop, "fleet_fetch", fetch_args()).await;
        task.abort();
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(
            result_text(&r),
            "machine mini-1: its agent sent another upload"
        );
        let seen = seen.lock().unwrap();
        let [("mini-1", Command::ActionFetch { action_id, .. })] = seen.as_slice() else {
            panic!("only the fetch: {seen:?}");
        };
        let up = state.uploads.as_ref().unwrap();
        let now = Instant::now();
        assert!(up.status("machine:mini-1", &other, now).is_ok(), "kept");
        let own = state.actions.row(action_id).unwrap().upload_id.unwrap();
        assert!(up.status("machine:mini-1", &own, now).is_err(), "deleted");
    }

    #[tokio::test]
    async fn a_fifth_running_fetch_from_one_machine_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let laptop = fetchers(&state);
        for _ in 0..crate::fleet::server::actions::MAX_RUNNING {
            state
                .actions
                .start("personal", "laptop", "mini-1", "/x", "/y", Instant::now())
                .unwrap();
        }
        let r = call_tool(&state, &laptop, "fleet_fetch", fetch_args()).await;
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(
            result_text(&r),
            "too many fetches or app installs running from this machine (4); wait for one to finish"
        );
        assert!(state.registry().take_commands("mini-1").is_empty());
    }

    #[tokio::test]
    async fn a_driver_that_stops_fails_its_action_and_frees_its_upload() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_for_fetch(d.path(), Duration::from_secs(3600));
        let id = state
            .actions
            .start("personal", "laptop", "mini-1", "/x", "/y", Instant::now())
            .unwrap();
        let upload = upload_for(&state, &id);
        let row = state.actions.row(&id).unwrap();
        drop(Driver {
            state: state.clone(),
            row,
            outcome: None,
        });
        assert_eq!(
            state.actions.row(&id).unwrap().state,
            ActionState::Failed {
                error: "the server's action driver stopped".into()
            }
        );
        let up = state.uploads.as_ref().unwrap();
        assert!(up
            .status("machine:mini-1", &upload, Instant::now())
            .is_err());
    }

    #[test]
    fn projects_split_into_repo_and_subdir() {
        assert_eq!(split_project("app").unwrap(), ("app".into(), None));
        assert_eq!(
            split_project("acme/app").unwrap(),
            ("acme/app".into(), None)
        );
        assert_eq!(
            split_project("acme/app/web/ui").unwrap(),
            ("acme/app".into(), Some("web/ui".into()))
        );
        assert!(split_project("").is_err());
        assert!(split_project("acme//app").is_err());
        assert!(split_project("acme/app/..").is_err());
        assert!(split_project("-x/app").is_err());
    }

    async fn rpc_as(state: &Arc<FleetState>, token: &str, msg: Value) -> Value {
        let req = Request::builder()
            .method("POST")
            .uri("/fleet/v1/fleet-mcp/personal")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json");
        let resp = crate::fleet::server::router(state.clone())
            .oneshot(req.body(Body::from(msg.to_string())).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn move_call(state: &Arc<FleetState>, token: &str, args: Value) -> Value {
        rpc_as(
            state,
            token,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                   "params": {"name": "fleet_move", "arguments": args}}),
        )
        .await["result"]
            .clone()
    }

    #[tokio::test]
    async fn fleet_move_is_listed_and_there_are_no_prompts() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        let init = rpc_as(
            &state,
            &laptop,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .await;
        // `/pooltime:move` is the plugin's skill now, not an MCP prompt.
        assert!(init["result"]["capabilities"]["prompts"].is_null());
        let tools = rpc_as(
            &state,
            &laptop,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
        let mv = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "fleet_move")
            .cloned()
            .unwrap();
        assert_eq!(mv["inputSchema"]["required"], json!(["to", "session"]));
    }

    #[tokio::test]
    async fn fleet_move_moves_the_named_session_or_says_how_to_name_it() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        // No session named: it says where this session's id is.
        let r = move_call(&state, &laptop, json!({"to": "mini-2"})).await;
        assert_eq!(r["isError"], true);
        assert!(result_text(&r).contains("CLAUDE_CODE_SESSION_ID"), "{r}");
        // Named, it is found, and the server says why it can't move (no folder in a repo here).
        let r = move_call(
            &state,
            &laptop,
            json!({"to": "mini-2", "session": "s-1111"}),
        )
        .await;
        assert_eq!(r["isError"], true);
        assert!(result_text(&r).contains("\"watch slack\""), "{r}");
        assert!(result_text(&r).contains("in no repo"), "{r}");

        // Both minis can move sessions, on a tested Claude Code, and the session is in the repo.
        let (a, b, c) = crate::fleet::claude::rewind::TESTED_FROM;
        let version = format!("{a}.{b}.{c}");
        let caps = [
            STARTS,
            &[capability::STOP, capability::REMOVE, capability::MOVE],
        ]
        .concat();
        let mut m1 = machine(&caps, true);
        let mut s = row("s-1111", "11111111", "watch slack", Some("personal"));
        s.cwd = "/Users/me/git/app".into();
        m1.sessions = vec![s];
        m1.cc_version = Some(version.clone());
        let mut m2 = machine(&caps, true);
        m2.cc_version = Some(version);
        {
            let mut reg = state.registry();
            reg.report("mini-1", m1, Instant::now());
            reg.report("mini-2", m2, Instant::now());
        }
        let r = move_call(
            &state,
            &laptop,
            json!({"to": "mini-2", "session": "s-1111"}),
        )
        .await;
        assert_eq!(r["isError"], false, "{r}");
        let t = result_text(&r);
        assert!(
            t.starts_with("Moving \"watch slack\" from mini-1 to mini-2 (move m"),
            "{t}"
        );
        // By its name it is the same session (here: already moving).
        let r = move_call(
            &state,
            &laptop,
            json!({"to": "mini-2", "session": "watch slack"}),
        )
        .await;
        assert_eq!(r["isError"], true, "{r}");
    }
}
