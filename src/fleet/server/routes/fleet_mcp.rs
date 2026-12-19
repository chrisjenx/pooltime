//! `POST /fleet/v1/fleet-mcp/{profile}`: the fleet server's own MCP for Claude Code sessions,
//! with `fleet_start` (start a session on a machine, or one the server picks),
//! `fleet_machines` (which machines serve the profile), and `fleet_stop` / `fleet_remove` (end a
//! session in the profile, such as one it started, or itself, once its work is done). Claude Code has no native tool that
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
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "pooltime-fleet", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "The pooltime fleet: fleet_machines lists the machines serving this \
            Claude Code profile (role, load, whether they take starts); fleet_start starts a new \
            session in a project on one of them (or one the fleet server picks). A started \
            session shows in ListAgents and takes SendMessage like any other. fleet_stop and \
            fleet_remove end a session in this profile (one you started, or your own) once its \
            work is done.",
    })
}

fn tools() -> Value {
    json!({ "tools": [
        {
            "name": "fleet_start",
            "description": "Start a new Claude Code session on a fleet machine (in this same profile), running `prompt` in `project`. Leave `machine` out to let the fleet server place it. Answers the machine, the session id and the name it shows under in ListAgents.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "The project as owner/repo[/subdir] (from `git remote get-url origin`), or a repo name the fleet knows" },
                    "prompt": { "type": "string", "description": "What the new session should do" },
                    "name": { "type": "string", "description": "A short name for the session (default: from the prompt)" },
                    "machine": { "type": "string", "description": "The machine to start it on (see fleet_machines), or @remote / @local for any machine at that location; default: the server picks" },
                    "model": { "type": "string", "description": "A model alias or id (default: the machine's)" },
                },
                "required": ["project", "prompt"],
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
    ]})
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
    let (Some(project), Some(prompt)) = (
        arg(args, "project"),
        args.get("prompt").and_then(Value::as_str),
    ) else {
        return tool_error("fleet_start needs `project` (owner/repo[/subdir]) and `prompt`");
    };
    if prompt.trim().is_empty() {
        return tool_error("fleet_start needs a `prompt`");
    }
    let (repo, subdir) = match split_project(project) {
        Ok(p) => p,
        Err(e) => return tool_error(e),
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
    async fn tools_list_has_fleet_start_and_fleet_machines() {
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
                "fleet_remove"
            ]
        );
        assert_eq!(tools[2]["inputSchema"]["required"], json!(["session"]));
        assert_eq!(
            tools[0]["inputSchema"]["required"],
            json!(["project", "prompt"])
        );
        for k in ["project", "prompt", "name", "machine", "model"] {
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
}
