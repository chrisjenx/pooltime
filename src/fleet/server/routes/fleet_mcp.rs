//! `POST /fleet/v1/fleet-mcp/{profile}`: the fleet server's own MCP for Claude Code sessions,
//! with `fleet_start` (start a session on a machine, or one the server picks),
//! `fleet_machines` (which machines serve the profile), `fleet_stop` / `fleet_remove` (end a
//! session in the profile, such as one it started, or itself, once its work is done),
//! `fleet_move` (move a session to another machine), `fleet_tag` (mark a session automated:
//! listed apart from the owner's and removed once finished), `fleet_needs_you` (tell the
//! owner a session needs them while it keeps working), `fleet_answer` (hand the owner's answer
//! to another session's open question dialog), and `fleet_tune` (change the model and effort of a
//! running session). An assistant's session is shown the `list_*` tools besides ([`list_tools`]). Claude Code has no native tool that
//! starts a session; the agent writes this server's entry (`pooltime-fleet`) into the default
//! profile, authenticated by the machine token through the same `headersHelper` as the broker.
//!
//! Stateless Streamable HTTP like [`crate::mcp`]: one JSON-RPC message per POST, answered with
//! one `application/json` response; `initialize`, `ping`, `tools/list`, `tools/call`. Machine
//! tokens only. A tool's refusal is a tool result with `isError: true` and a sentence the
//! session can act on.

use std::collections::HashSet;
use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use bytes::Bytes;
use pooltime_plugin::Question;
use serde_json::{json, Value};

use super::{close_dialog, list_tools, setup};
use super::{ApiError, Shared, StartOrigin, StartRequest};
use crate::claude_code::pins::newest_of_family;
use crate::fleet::claude::tune::words;
use crate::fleet::dialog::{self, DialogAnswer};
use crate::fleet::list::Running;
use crate::fleet::proto::{
    capability, effective_location, model_change, placement_rule, Automated, Command, ModelInfo,
    EFFORTS,
};
use crate::fleet::server::lists::Speaker;
use crate::fleet::server::peers;
use crate::fleet::server::placement::Work;
use crate::fleet::server::FleetState;
use crate::fleet::{runs_on, stall};

/// How long the pool may take to list its models.
const MODELS_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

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
    let of_list = |n: &str| n.starts_with("list_");
    let assistant = match method {
        "ping" => None,
        _ => list_tools::assistant(&state, &caller, &profile, &headers).await,
    };
    let only_reads = setup::only_reads(&headers);
    let result = match method {
        "initialize" => {
            let mut v = initialize(&params, on_light_machine(&state, &caller));
            if only_reads {
                v["instructions"] = json!(setup::INSTRUCTIONS);
            } else if assistant.is_some() {
                let said = v["instructions"].as_str().unwrap_or_default();
                v["instructions"] = json!(said.to_owned() + list_tools::INSTRUCTIONS);
            }
            v
        }
        "ping" => json!({}),
        "tools/list" if only_reads => json!({ "tools": setup::tools() }),
        "tools/list" => {
            let mut v = tools();
            if let (Some(_), Some(all)) = (&assistant, v["tools"].as_array_mut()) {
                all.extend(list_tools::tools());
                all.push(close_dialog::tool());
            }
            v
        }
        "tools/call" => {
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let name = params.get("name").and_then(Value::as_str);
            let refused = name.and_then(|n| setup::refused(&headers, assistant.as_ref(), n));
            let sets_up = assistant
                .as_ref()
                .is_some_and(|a| a.set_up && a.running == Running::SettingUp);
            if let Some(a) = &assistant {
                list_tools::acted(&state, &a.list).await;
            }
            match name {
                _ if refused.is_some() => refused.unwrap_or_default(),
                Some(name @ ("list_show" | "list_look" | "list_setup"))
                    if only_reads || sets_up || name != "list_show" =>
                {
                    setup::call(&state, assistant, &profile, name, args).await
                }
                Some("fleet_start") => {
                    let its = assistant.map(|a| a.list);
                    fleet_start(&state, &caller, &profile, &args, its).await
                }
                Some("fleet_machines") => fleet_machines(&state, &caller, &profile),
                Some("fleet_stop") => fleet_end(&state, &caller, &profile, &args, End::Stop).await,
                Some("fleet_remove") => {
                    fleet_end(&state, &caller, &profile, &args, End::Remove).await
                }
                Some("fleet_move") => fleet_move(&state, &caller, &profile, &args).await,
                Some("fleet_tag") => fleet_tag(&state, &caller, &profile, &args).await,
                Some("fleet_needs_you") => fleet_needs_you(&state, &caller, &profile, &args).await,
                Some("fleet_answer") => fleet_answer(&state, &caller, &profile, &args).await,
                Some("fleet_tune") => fleet_tune(&state, &caller, &profile, &args).await,
                Some(close_dialog::NAME) => {
                    close_dialog::call(&state, assistant, &profile, args).await
                }
                Some(name) if of_list(name) => {
                    list_tools::call(&state, assistant, &caller, &profile, name, args).await
                }
                Some(name @ ("fleet_fetch" | "fleet_show_app" | "fleet_action_status")) => {
                    tool_error(removed_tool(name))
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

/// Whether `caller` is a light machine: its sessions are told that they don't build there.
fn on_light_machine(state: &FleetState, caller: &str) -> bool {
    let reg = state.registry();
    reg.report_of(caller).is_some_and(|r| {
        super::super::placement::role(r) == crate::fleet::proto::MachineRole::Light
    })
}

/// Added to the instructions of a session on a light machine.
const ON_LIGHT: &str = " This session is on a light machine, with too little memory for builds: \
    before you build, run tests or start an emulator, move to a building machine (fleet_move with \
    `work: \"build\"` and no `to`) or start a session there for it (fleet_start with \
    `work: \"build\"`).";

fn initialize(params: &Value, light: bool) -> Value {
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
        "instructions": INSTRUCTIONS.to_owned() + if light { ON_LIGHT } else { "" },
    })
}

const INSTRUCTIONS: &str = "The pooltime fleet: fleet_machines lists the machines serving this \
            Claude Code profile (role, load, whether they take starts); fleet_start starts a new \
            session in a project, where the user's setting says (a remote machine unless they \
            changed it) or on the machine you name. A started \
            session shows in ListAgents and takes SendMessage like any other: address a session \
            on another machine by the exact name ListAgents prints (it adds the machine in \
            brackets only when the name isn't unique), and after a \"not delivered\" notice list \
            agents again before resending. ListAgents shows the sessions of every machine, \
            sleeping ones too (those without a state such as idle or busy): SendMessage wakes a \
            sleeping one with its conversation, so message the session a piece of work belongs \
            to rather than starting another, and never look for one over SSH. fleet_stop and \
            fleet_remove end a session in this profile (one you started, or your own) once its \
            work is done. fleet_move \
            moves a session (by default this one) to another machine with its conversation, \
            uncommitted work and schedules; the move happens when the turn ends. If you run on a \
            schedule or a loop and start sessions nobody asked for by hand, tag yourself and \
            each of them automated with fleet_tag. When you need something only the user can do, \
            call fleet_needs_you before you wait for it. When the user told you their answer to a \
            question that another session's AskUserQuestion dialog has open, fleet_answer puts it \
            in that dialog; a SendMessage only waits behind it. Choose a started session's model \
            and effort for its job (fleet_start takes both), starting small. A new effort \
            (fleet_tune) is cheap; another model reads the whole conversation anew, so hand a small \
            rest, its work pushed, to a new small session.";

fn tools() -> Value {
    json!({ "tools": [
        {
            "name": "fleet_start",
            "description": "Start a new Claude Code session on a fleet machine (in this same profile): what the user means by a new, another, different or separate session (a subagent, worker or background agent is an agent inside your own session instead: not this tool). It runs `prompt` in `project`, or with `folder: true` in a new folder of its own (no project; the folder is cleaned up a while after the session finishes). Leave `machine` out: the session then starts where the user's setting says (a remote machine unless they changed it). Pass @local only when the user asks for their own machine or wants to watch it there, and a machine's name only when they name one or the work needs that machine (your own included). Answers the machine, the session id and the session's name (ListAgents adds the machine in brackets when that name isn't unique).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "The project as owner/repo[/subdir] (from `git remote get-url origin`), or a repo name the fleet knows" },
                    "prompt": { "type": "string", "description": "What the new session should do: one job, written for somebody who has read nothing. What the user wants, in their words; what is known and what is only a guess; when it is done and how to show that; what it may not do; whom it reports to and where it waits for a go. Leave the method to it wherever it can choose one. The better the job is described, the smaller the model can be" },
                    "name": { "type": "string", "description": "A short name for the session (default: from the prompt)" },
                    "machine": { "type": "string", "description": "The machine to start it on (see fleet_machines), or @remote / @local for any machine at that location; default: the user's setting (remote unless they changed it). An automated session takes only a remote one" },
                    "model": { "type": "string", "description": "A model alias or id. Say both this and `effort`, the smallest that does the job: `haiku` at low effort for merging, watching checks, docs and cleaning up; `sonnet` at medium is the normal case (a fix with a known cause, a small feature with a plan, a release); `opus` at medium for an unknown cause, several parts of the system, lost data or security. On Codex models, Luna stands for `haiku` and Sol for `sonnet` and `opus`. What the user names is used. Left out: the machine's" },
                    "effort": { "type": "string", "enum": EFFORTS, "description": "How hard the model thinks; say it with `model`, see there which goes with which. Unless the user names one: `high` only on the large model, for design and audits, and never `xhigh` or `max`. Left out: the profile's" },
                    "folder": { "type": "boolean", "description": "Start with no project, in a new folder of the session's own (leave `project` out)" },
                    "automated": { "type": "boolean", "description": "Tag it automated (see fleet_tag): for a session you start on a schedule or for an outside event, not because the user asked for it" },
                    "work": { "type": "string", "enum": WORKS, "description": "What it will do, for the machine picked: `build` when it will build, run tests or use an emulator (say so for an automated one too), `light` when it won't (an assistant, watching, passing on). Default: light for an automated session, else by its project" },
                    "started_by": { "type": "string", "description": "Your own session id ($CLAUDE_CODE_SESSION_ID): the new session is tagged automated when yours is" },
                },
                "required": ["prompt"],
                "additionalProperties": false,
            },
        },
        {
            "name": "fleet_machines",
            "description": "List the online fleet machines serving this Claude Code profile: location (local: the user can watch it; remote: nobody does), role, load, and whether each accepts sessions started through fleet_start.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
        },
        {
            "name": "fleet_stop",
            "description": "Stop a Claude Code session in this profile on any fleet machine (one you started with fleet_start, or your own): its process ends, it stays listed, and a SendMessage to it starts it again. Name it by the session id fleet_start answered, its 8-character job id, or its exact name.",
            "inputSchema": session_schema(),
        },
        {
            "name": "fleet_remove",
            "description": "Remove a Claude Code session in this profile from its fleet machine for good, stopping it first if it runs: for one you started that has finished and whose work is merged, or your own. Claude Code refuses while its worktree holds commits on no remote. Name it by the session id fleet_start answered, its 8-character job id, or its exact name.",
            "inputSchema": session_schema(),
        },
        {
            "name": "fleet_move",
            "description": "Move a Claude Code session in this profile (usually this one) to another fleet machine: its conversation, its uncommitted work, its ignored notes, its schedules and (from Bitwarden's Deploy collection) the keys of the env files in its checkout go with it, and it carries on there as the same session, told it moved. Nothing outside its work tree goes. The machines check the move first (a minute and a half at most): when the check finds it can't go ahead, it answers why as an error and nothing changes. Otherwise it answers the move's id and the machine, and the move starts when the current turn ends, so finish your reply briefly and stop.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": { "type": "string", "description": "The machine to move to (see fleet_machines), or @remote / @local for any machine at that location. Leave it out to let the fleet pick the least loaded machine. An automated session goes only to a remote one" },
                    "session": { "type": "string", "description": "The session to move: its id, job id or exact name. This session's id is in $CLAUDE_CODE_SESSION_ID (run `echo $CLAUDE_CODE_SESSION_ID`)" },
                    "check": { "type": "boolean", "description": "Only check whether the move can go ahead (the repo, free disk, git and Claude Code on the target, the checkout here) and say what was found; nothing is moved and the turn goes on" },
                    "work": { "type": "string", "enum": WORKS, "description": "What the session will do there, when `to` is left out or a location: `build` when it is about to build, run tests or use an emulator, `light` when it won't. Default: light for an automated session or an assistant, else by its project" },
                },
                "required": ["session"],
                "additionalProperties": false,
            },
        },
        {
            "name": "fleet_tag",
            "description": "Tag a Claude Code session in this profile automated, or untag it. Automated sessions list in a folded group apart from the user's, send no notifications, start and move only to remote machines (one the user works at may go offline), and are removed once they have been finished for 30 minutes with nothing keeping them (not while a pull request is open, work or a schedule is pending, or they are pinned; never one that has had a repeating schedule). If you run on a schedule or a loop and start sessions nobody asked for by hand, tag yourself and each one you start (fleet_start with `automated: true`, which picks a remote machine, rather than `claude --bg`, which stays on this one and needs this tool with the job id it printed). Before an automated session ends its turn to wait for an answer from elsewhere (a chat, an inbox), it sets `waiting_on`, and clears it once answered, or it may be removed while it waits: pass `waiting_on` and leave `automated` out (such a call never untags). Never tag a session the user started or talks to; one they untagged can't be tagged again from here.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session: its id, its 8-character job id, or its exact name. This session's id is in $CLAUDE_CODE_SESSION_ID" },
                    "automated": { "type": "boolean", "description": "false untags it (default: true). Leave it out when you pass `waiting_on`: false is ignored there" },
                    "waiting_on": { "type": "string", "description": "Where the answer it waits for comes from, in a word or two (`Slack`); \"\" once answered. Left out: unchanged" },
                },
                "required": ["session"],
                "additionalProperties": false,
            },
        },
        {
            "name": "fleet_needs_you",
            "description": "Tell the user that you need something only they can do (plug in a phone, add a key, approve a sign-in, look at a mock), while you carry on with other work. It lists this session under Needs input and notifies their phone once. Call it before you start waiting, also when they said to go ahead once it is done: a line in a status message reaches nobody. `blocked: true` when you have nothing else to do. Call it with `settled: true` as soon as it is done or no longer needed. Not for progress, nor for waits on CI, a deploy, a timer or another session. For a question with answers to pick, use AskUserQuestion.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session that needs the user: its id, its 8-character job id, or its exact name. This session's id is in $CLAUDE_CODE_SESSION_ID" },
                    "what": { "type": "string", "description": "What the user has to do, in one line that starts with a verb (`Plug in your iPhone`). Needed unless `settled` is true" },
                    "blocked": { "type": "boolean", "description": "true when you can do nothing else until then (default: false)" },
                    "settled": { "type": "boolean", "description": "true once it is done or no longer needed: takes back what you asked for" },
                },
                "required": ["session"],
                "additionalProperties": false,
            },
        },
        {
            "name": "fleet_answer",
            "description": "Put the user's own answer into the question dialog (AskUserQuestion) that another Claude Code session in this profile has open, on any fleet machine. Only for passing on what the user chose for exactly this question, in their words: never your own judgement, a guess, a default, or what they said about something else; when in doubt, ask them. That dialog must be open with these questions and options, or nothing is sent; an answer never goes there as a message. The dialog closes with it, so each of its questions has to be in this one call: answered, or in `skipped` when the user skipped it. It answers whether the session took it: tell the user when it did not.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session whose dialog it is: its id, its 8-character job id, or its exact name. Not your own" },
                    "answers": {
                        "type": "array",
                        "minItems": 1,
                        "description": "One entry for each question the user answered",
                        "items": {
                            "type": "object",
                            "properties": {
                                "question": { "type": "string", "description": "The question's text, word for word as the dialog has it" },
                                "picked": { "type": "array", "items": { "type": "string" }, "description": "The labels of the options the user picked, word for word: one, or several where the question takes several" },
                                "words": { "type": "string", "description": "The user's own words, where they picked no option (or beside the picks where the question takes several)" },
                                "note": { "type": "string", "description": "What the user added to their answer, in their words" },
                            },
                            "required": ["question"],
                            "additionalProperties": false,
                        },
                    },
                    "dialog": { "type": "string", "description": "Which dialog the user answered: the tool_use id (toolu_…) of the AskUserQuestion call in that session's transcript, or the unwritten:… id the fleet gives one that isn't there. Refused when another one is open by now, also one in the same words" },
                    "skipped": { "type": "array", "items": { "type": "string" }, "description": "The texts of the questions the user chose not to answer, word for word" },
                    "from": { "type": "string", "description": "Your own session id ($CLAUDE_CODE_SESSION_ID): refused when the dialog is your own" },
                },
                "required": ["session", "dialog", "answers"],
                "additionalProperties": false,
            },
        },
        {
            "name": "fleet_tune",
            "description": "Change the model and/or effort of a running Claude Code session in this profile, on any fleet machine, for the work it has left. Nothing restarts: a model applies from its next request, an effort from its next turn (a turn under way keeps its effort), and its subagents and background commands go on as they are. Only this session changes, never the profile's defaults, and what the user picks for it themselves wins: for 10 minutes after that it refuses, so leave their pick alone unless they ask. A new effort keeps the prompt cache, so lowering it is the cheap way down. Another model reads the whole conversation anew: in a long session a middle one pays only with much work left or after an hour's sleep (no cache then), `haiku` after a few requests: right for waiting, merging, cleaning up. Hand any other small rest, pushed, to a new small session. It answers when that pays, what the session ran on, when the change applies and how large its conversation is. Refused for a model too small for the conversation, and for a session that has run since before pooltime could do this.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session: its id, its 8-character job id, or its exact name. This session's id is in $CLAUDE_CODE_SESSION_ID" },
                    "model": { "type": "string", "description": "A model alias (`opus`, `sonnet`, `haiku`) or id. Left out: unchanged" },
                    "effort": { "type": "string", "enum": EFFORTS, "description": "How hard the model thinks. Left out: unchanged" },
                    "from": { "type": "string", "description": "Your own session id ($CLAUDE_CODE_SESSION_ID), so that the user sees who changed it" },
                },
                "required": ["session"],
                "additionalProperties": false,
            },
        },
    ]})
}

/// `fleet_move`: move `session` to `to`, as `pooltime fleet move` does (never forced); with
/// `check`, only check it.
async fn fleet_move(state: &Shared, caller: &str, profile: &str, args: &Value) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let work = match work_arg(args) {
        Ok(w) => w,
        Err(e) => return tool_error(e),
    };
    // Left out: the machine the fleet picks by load.
    let to = arg(args, "to").unwrap_or("");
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
    // The tag as it is kept: the row leaves it out while a paused assistant's session asks its owner.
    let automated = state.registry().automated(&row.info.session_id).is_some();
    if automated && is_local(state, to) {
        return local_refused(
            to,
            "leave `to` out for a remote one; the user can move it there from the view",
        );
    }
    if args.get("check").and_then(Value::as_bool) == Some(true) {
        return match super::moves::start_move(state, &row.info.session_id, to, false, true, work) {
            Ok((id, _)) => match state.wait_check(&id).await {
                Ok((rec, _guard)) => text(check_text(&shown, &rec), false),
                Err(e) => tool_error(format!("can't check moving {shown}: {e}")),
            },
            Err(e) => tool_error(format!("can't check moving {shown}: {}", e.1)),
        };
    }
    let (id, to) =
        match super::moves::start_move(state, &row.info.session_id, to, false, false, work) {
            Ok(started) => started,
            Err(e) => return tool_error(format!("can't move {shown}: {}", e.1)),
        };
    // The check first: a session moving itself must hear when it can't, before it stops.
    // The guard is held until the reply is built: a caller gone before then aborts a move
    // still checking. After the check passed the start is sent and the move is on; the reply
    // (or the session's wind-down message) says so.
    let (rec, _guard) = match state.wait_check(&id).await {
        Ok(found) => found,
        // Given up: the wait aborted the move.
        Err(e) => return tool_error(format!("can't move {shown}: {e}")),
    };
    if rec.ended() {
        return tool_error(format!(
            "can't move {shown} from {} to {to}: {}",
            row.machine,
            rec.error
                .as_deref()
                .unwrap_or("the move ended at its check")
        ));
    }
    text(
        format!(
            "Moving {shown} from {} to {to} (move {id}).{} It winds down when this turn ends: \
             finish your reply briefly and stop. It carries on on {to} with this \
             conversation, its uncommitted work and its schedules, and is told it moved. \
             The owner can follow or abort it with `pooltime fleet move --abort {id}`.",
            row.machine,
            notes(&rec)
        ),
        false,
    )
}

/// The check's notes on a move that goes ahead, as one sentence (or nothing).
fn notes(rec: &crate::fleet::server::moves::MoveRecord) -> String {
    let found = crate::fleet::server::moves::finding_texts(&rec.findings, false);
    if found.is_empty() {
        String::new()
    } else {
        format!(" The check noted: {}.", found.join("; "))
    }
}

/// What a dry run's check of moving `shown` found, as `fleet_move` says it.
fn check_text(shown: &str, rec: &crate::fleet::server::moves::MoveRecord) -> String {
    let mut t = if rec.state != crate::fleet::proto::MoveStep::Done {
        format!("{shown} can't move from {} to {} now.", rec.from, rec.to)
    } else if !rec.not_checked.is_empty() {
        format!(
            "Moving {shown} from {} to {} was not fully checked ({} did not answer).",
            rec.from,
            rec.to,
            rec.not_checked.join(" and ")
        )
    } else {
        format!("{shown} can move from {} to {}.", rec.from, rec.to)
    };
    for f in &rec.findings {
        t.push_str(if f.blocking {
            "\n- blocks: "
        } else {
            "\n- note: "
        });
        t.push_str(&f.text);
    }
    if rec.findings.iter().all(|f| !f.blocking) {
        if let Some(e) = &rec.error {
            t.push_str("\n- blocks: ");
            t.push_str(e);
        }
    }
    t.push_str("\nNothing was moved.");
    t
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

pub(super) fn text(t: impl Into<String>, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": t.into() }], "isError": is_error })
}

pub(super) fn tool_error(t: impl Into<String>) -> Value {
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
pub(super) fn split_project(project: &str) -> Result<(String, Option<String>), String> {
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

/// The placement target of an automated session: the user's own machine may go offline.
pub(super) const REMOTE: &str = "@remote";

/// The values `work` takes ([`Work`]).
const WORKS: [&str; 2] = ["light", "build"];

/// The `work` a tool was given, if any.
fn work_arg(args: &Value) -> Result<Option<Work>, String> {
    match args.get("work") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(w)) if w == "light" => Ok(Some(Work::Light)),
        Some(Value::String(w)) if w == "build" => Ok(Some(Work::Build)),
        Some(other) => Err(format!(
            "`work` must be one of {}, not {other}",
            WORKS.join(", ")
        )),
    }
}

/// The `effort` a tool was given, if any; anything but one of [`EFFORTS`] is refused.
fn effort_arg(args: &Value) -> Result<Option<String>, String> {
    match args.get("effort") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(e)) if EFFORTS.contains(&e.as_str()) => Ok(Some(e.clone())),
        Some(other) => Err(format!(
            "`effort` must be one of {}, not {other}",
            EFFORTS.join(", ")
        )),
    }
}

/// Whether `machine` (as a tool was given it) is a machine the user works at.
fn is_local(state: &FleetState, machine: &str) -> bool {
    use super::super::placement::{parse_target, Target};
    use crate::fleet::proto::{effective_location, MachineLocation};
    match parse_target(Some(machine)) {
        Target::Location(l) => l == MachineLocation::Local,
        Target::Machine(m) => state
            .registry()
            .report_of(m)
            .is_some_and(|r| effective_location(r) == MachineLocation::Local),
        Target::Auto | Target::Prefer(_) => false,
    }
}

fn local_refused(machine: &str, instead: &str) -> Value {
    tool_error(format!(
        "automated sessions run only on remote machines, and {machine} is one the user works at \
         and may take offline: {instead}"
    ))
}

async fn fleet_start(
    state: &Shared,
    caller: &str,
    profile: &str,
    args: &Value,
    assistant: Option<String>,
) -> Value {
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
    let effort = match effort_arg(args) {
        Ok(e) => e,
        Err(e) => return tool_error(e),
    };
    let work = match work_arg(args) {
        Ok(w) => w,
        Err(e) => return tool_error(e),
    };
    let automated = args.get("automated").and_then(Value::as_bool) == Some(true)
        || arg(args, "started_by").is_some_and(|by| {
            // By its id also while no machine lists it.
            state.registry().automated(by).is_some()
                || find_session(state, profile, by).is_ok_and(|s| s.info.automated.is_some())
        });
    let machine = arg(args, "machine").map(str::to_owned);
    let now = Instant::now();
    if let Some(m) = machine
        .as_deref()
        .filter(|m| automated && is_local(state, m))
    {
        return local_refused(m, "leave `machine` out");
    }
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
        if effort.is_some()
            && !r
                .capabilities
                .iter()
                .any(|c| c == capability::SESSION_MODEL)
        {
            return tool_error(format!(
                "machine {m} can't start a session at a given effort (its pooltime is older): leave `effort` out, or pick another machine"
            ));
        }
    }
    let admitted = state
        .fleet_starts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .admit(caller, now);
    if let Err(r) = admitted {
        return tool_error(r.to_string());
    }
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
        effort,
        profile: Some(profile.to_owned()),
        folder,
        work,
        ..StartRequest::default()
    };
    let origin = StartOrigin::Fleet { automated };
    let out = super::start_noted(state, req, origin, Speaker::Program).await;
    let out = match out {
        Ok(o) => o,
        Err(e) if e.0 == axum::http::StatusCode::GATEWAY_TIMEOUT => {
            let tag = match automated {
                true => ", and tag it automated with fleet_tag",
                false => "",
            };
            return tool_error(format!(
                "{}: the session may have started all the same. Look for \"{name}\" in ListAgents \
                 before you start another{tag}.",
                e.message()
            ));
        }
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
    if let Some(its) = assistant.filter(|_| !id.is_empty()) {
        setup::note_started(state, &its, id.clone()).await;
    }
    let tagged = if !automated {
        String::new()
    } else if id.is_empty() {
        " It couldn't be tagged automated (the machine gave no session id): use fleet_tag.".into()
    } else {
        match state.tag(&id, Some(Automated::default())) {
            Ok(()) => " It is tagged automated.".to_owned(),
            Err(e) => format!(" Tagging it automated failed ({e:#}): use fleet_tag."),
        }
    };
    let name = session
        .map(|s| s.name.trim().to_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or(name);
    let fallback = match &out.placement {
        Some(p) if p.rule == placement_rule::LOCATION_FALLBACK => {
            let at = state.registry().start_on().as_str();
            format!(", since no {at} machine could take it")
        }
        _ => String::new(),
    };
    // Whether another machine's session shows with its machine depends on the names on the
    // caller's machine, which the server doesn't know: no promise of the exact form.
    let shown = if out.machine == caller {
        format!("It shows in ListAgents as \"{name}\".")
    } else {
        format!(
            "It shows in ListAgents as \"{name}\", or as \"{name} ({})\" when that name isn't \
             unique there; message it by the name ListAgents prints.",
            out.machine
        )
    };
    text(
        format!(
            "Started \"{name}\" on {} (session {id}){fallback}. {shown}{tagged}",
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

/// Why [`find_session`] found none, as a sentence.
pub(super) enum Missing {
    /// Nothing listed is called that (yet).
    Unknown(String),
    Ambiguous(String),
}

impl From<Missing> for String {
    fn from(m: Missing) -> String {
        match m {
            Missing::Unknown(e) | Missing::Ambiguous(e) => e,
        }
    }
}

/// The live session in `profile` that `name` names: its session id (or another it goes by, such
/// as `$CLAUDE_CODE_SESSION_ID` in one that was cleared or resumed), its job id, or its exact
/// name (one session only).
pub(super) fn find_session(
    state: &FleetState,
    profile: &str,
    name: &str,
) -> Result<crate::fleet::proto::FleetSession, Missing> {
    let snap = state.snapshot();
    let rows: Vec<_> = snap
        .sessions
        .into_iter()
        .filter(|s| in_profile(state, s, profile))
        .collect();
    let by_job = || {
        rows.iter()
            .find(|s| !s.info.job_id.is_empty() && s.info.job_id == name)
    };
    if let Some(s) =
        crate::fleet::server::registry::named(&rows, &snap.offline_sessions, name).or_else(by_job)
    {
        return Ok(s.clone());
    }
    let named: Vec<_> = rows.iter().filter(|s| s.info.name == name).collect();
    match named.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(Missing::Unknown(format!(
            "no running fleet session in this profile is {name:?} (use the session id fleet_start answered, its job id, or its exact name)"
        ))),
        many => Err(Missing::Ambiguous(format!(
            "{} sessions are named {name:?}: name one by its session id ({})",
            many.len(),
            many.iter()
                .map(|s| format!("{} on {}", s.info.session_id, s.machine))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// How long [`find_listed`] waits for a session just started with `claude --bg` to be listed.
const LIST_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
const LIST_RETRY: std::time::Duration = std::time::Duration::from_millis(500);
/// Characters kept of a `waiting_on`.
const WAITING_ON_MAX: usize = 80;

/// `fleet_tag`: tag a session in `profile` automated, set or clear its hold, or untag it.
async fn fleet_tag(state: &FleetState, caller: &str, profile: &str, args: &Value) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let Some(name) = arg(args, "session") else {
        return tool_error(
            "fleet_tag needs `session`: this session's id is in $CLAUDE_CODE_SESSION_ID \
             (run `echo $CLAUDE_CODE_SESSION_ID`)",
        );
    };
    let row = match find_listed(state, profile, name).await {
        Ok(r) => r,
        Err(e) => return tool_error(e),
    };
    let id = &row.info.session_id;
    let asked = args.get("automated").and_then(Value::as_bool);
    let hold = args.get("waiting_on").and_then(Value::as_str).map(|w| {
        let w: String = w.trim().chars().take(WAITING_ON_MAX).collect();
        (!w.is_empty()).then_some(w)
    });
    // Sessions pass `automated: false` along with a hold by mistake, and drop their own tag:
    // untagging takes a call of its own.
    let ignored = asked == Some(false) && hold.is_some();
    let on = asked.filter(|_| !ignored);
    let mut refused = false;
    let mut was = false;
    let tag = state.update_tag(id, |tag, owned| {
        was = tag.is_some();
        if on == Some(false) {
            return None;
        }
        let mut t = match tag {
            Some(t) => t,
            // A hold alone tags nothing.
            None if on.is_none() && hold.is_some() => return None,
            None if owned => {
                refused = true;
                return None;
            }
            None => Automated::default(),
        };
        if let Some(w) = hold {
            t.waiting_on = w;
        }
        Some(t)
    });
    let tag = match tag {
        Ok(t) => t,
        Err(e) => return tool_error(format!("the tag couldn't be saved: {e:#}")),
    };
    let name = &row.info.name;
    if refused {
        return tool_error(format!(
            "\"{name}\" (session {id}) is a session the user made theirs: only they can tag it \
             automated again. Leave it untagged."
        ));
    }
    let said = match tag {
        None if on == Some(false) => "no longer tagged automated".to_owned(),
        None => "not tagged automated, so there is nothing to hold".to_owned(),
        Some(Automated {
            waiting_on: Some(w),
            ..
        }) => format!("tagged automated, waiting on {w}: it is kept until that is cleared"),
        Some(_) => "tagged automated".to_owned(),
    };
    let before = if was { "tagged" } else { "not tagged" };
    let note = if ignored {
        " `automated: false` was ignored: a call with `waiting_on` never untags. To untag, \
         call again without `waiting_on`; otherwise leave `automated` out."
    } else {
        ""
    };
    text(
        format!("\"{name}\" (session {id}) is {said}. Before this call: {before}.{note}"),
        false,
    )
}

/// [`find_session`], waiting up to [`LIST_WAIT`] for one its machine has not reported yet.
async fn find_listed(
    state: &FleetState,
    profile: &str,
    name: &str,
) -> Result<crate::fleet::proto::FleetSession, String> {
    let deadline = tokio::time::Instant::now() + LIST_WAIT;
    loop {
        match find_session(state, profile, name) {
            Ok(r) => return Ok(r),
            Err(Missing::Unknown(_)) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(LIST_RETRY).await
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// `fleet_needs_you`: raise the flag saying what a session in `profile` needs from the user, or
/// settle it. `what` is never logged.
async fn fleet_needs_you(state: &FleetState, caller: &str, profile: &str, args: &Value) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let Some(name) = arg(args, "session") else {
        return tool_error(
            "fleet_needs_you needs `session`: this session's id is in $CLAUDE_CODE_SESSION_ID \
             (run `echo $CLAUDE_CODE_SESSION_ID`)",
        );
    };
    for key in ["settled", "blocked"] {
        if args.get(key).is_some_and(|v| !v.is_boolean()) {
            return tool_error(format!(
                "fleet_needs_you: `{key}` must be true or false (without quotes); nothing \
                 changed"
            ));
        }
    }
    let settled = args.get("settled").and_then(Value::as_bool) == Some(true);
    let what = arg(args, "what");
    if !settled && what.is_none() {
        return tool_error(
            "fleet_needs_you needs `what` (one line saying what the user has to do, such as \
             \"Plug in your iPhone\"), or `settled: true` once that is done",
        );
    }
    let row = match find_listed(state, profile, name).await {
        Ok(r) => r,
        Err(e) => return tool_error(e),
    };
    let id = &row.info.session_id;
    // As it is kept, not as the row has it while a paused assistant's session asks its owner.
    let automated = state.registry().automated(id).is_some();
    let done = match what.filter(|_| !settled) {
        None => state
            .settle_flag(id)
            .map(|()| "Settled: what you asked the user for is no longer listed."),
        Some(_) if automated => {
            return tool_error(
                "this session is tagged automated, and an automated session never notifies the \
                 user: nothing was raised",
            );
        }
        Some(what) => {
            let blocked = args.get("blocked").and_then(Value::as_bool) == Some(true);
            state.raise_flag(id, what, blocked).map(|()| {
                "Listed for the user as needing them. Call fleet_needs_you with `settled: true` \
                 as soon as it is done or no longer needed."
            })
        }
    };
    match done {
        Ok(said) => text(said, false),
        Err(e) => tool_error(format!("that didn't work: {e:#}")),
    }
}

/// What a [`fleet_answer`] call says, but for the session. What doesn't read is refused, never left
/// out: it may be part of what the owner said. The refusal repeats none of it.
struct Passed {
    answers: Vec<DialogAnswer>,
    /// The questions the owner skipped.
    skipped: Vec<String>,
    dialog: String,
    /// The caller's own session.
    from: Option<String>,
}

impl Passed {
    fn read(args: &Value) -> Result<Passed, String> {
        const KEYS: [&str; 5] = ["session", "answers", "skipped", "dialog", "from"];
        const FIELDS: [&str; 4] = ["question", "picked", "words", "note"];
        let only = |v: &Value, known: &[&str]| {
            v.as_object()
                .is_some_and(|o| o.keys().all(|k| known.contains(&k.as_str())))
        };
        if !only(args, &KEYS) {
            return Err(format!(
                "it takes only {}; a note goes inside its answer",
                KEYS.map(|k| format!("`{k}`")).join(", ")
            ));
        }
        let one = |v: &Value| {
            let known = Some(v).filter(|v| only(v, &FIELDS));
            known.and_then(|v| serde_json::from_value(v.clone()).ok())
        };
        let answers = (args.get("answers").and_then(Value::as_array))
            .and_then(|l| l.iter().map(one).collect::<Option<Vec<DialogAnswer>>>())
            .filter(|l| !l.is_empty())
            .ok_or("`answers` must be a list of {question, picked: [labels] or words, note}")?;
        let skipped = match args.get("skipped") {
            None => Vec::new(),
            Some(l) => serde_json::from_value(l.clone())
                .map_err(|_| "`skipped` must be a list of the questions' texts")?,
        };
        // Blank, it would be as if it were not there.
        let from = args.get("from").map(|_| arg(args, "from"));
        if from == Some(None) {
            return Err("`from` must be your own session id, or left out".into());
        }
        Ok(Passed {
            answers,
            skipped,
            dialog: arg(args, "dialog")
                .ok_or(
                    "it needs `dialog`: the tool_use id of the AskUserQuestion call in that \
                     session's transcript",
                )?
                .to_owned(),
            from: from.flatten().map(str::to_owned),
        })
    }

    /// Whether this answers what the dialog asks, each question of it answered or skipped: else what
    /// is wrong.
    fn fits(&self, asked: &[Question]) -> Result<(), String> {
        dialog::places(asked, &self.answers)?;
        for name in &self.skipped {
            if !asked.iter().any(|q| q.question == *name) {
                return Err("a skipped question is not one of that dialog's".into());
            }
            if self.answers.iter().any(|a| a.question == *name) {
                return Err("a question is both answered and skipped".into());
            }
        }
        Ok(())
    }
}

/// `fleet_answer`: hand the owner's answer to the question dialog a session in `profile` has open,
/// or nowhere ([`super::answers::answer_dialog`]). The answer's words are never logged.
async fn fleet_answer(state: &Shared, caller: &str, profile: &str, args: &Value) -> Value {
    let refuse = |why: String| tool_error(format!("{why}. Nothing was sent."));
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let Some(name) = arg(args, "session") else {
        return refuse(
            "fleet_answer needs `session`: the id, job id or exact name of the session whose \
             dialog it is"
                .into(),
        );
    };
    let mut passed = match Passed::read(args) {
        Ok(p) => p,
        Err(e) => return refuse(format!("fleet_answer: {e}")),
    };
    let row = match find_session(state, profile, name) {
        Ok(r) => r,
        Err(e) => return refuse(e.into()),
    };
    let id = row.info.session_id.as_str();
    let shown = if row.info.name.is_empty() {
        id.to_owned()
    } else {
        format!("\"{}\"", row.info.name)
    };
    let own = passed.from.as_deref();
    if own.is_some_and(|own| row.info.is(own) || row.info.job_id == own) {
        return refuse(
            "that is your own session: its questions are the user's to answer there".into(),
        );
    }
    let Some((s, peek)) = super::answers::peek_session(state, id).await else {
        return refuse(format!(
            "couldn't look at {shown} on {} to see whether its dialog is still open",
            row.machine
        ));
    };
    let Some(open) = stall::open_dialog(&peek) else {
        return refuse(format!(
            "{shown} has no question dialog open now, as far as can be seen: it was answered, or \
             the session went on or waits for something else"
        ));
    };
    if passed.dialog != open.tool_use_id {
        return refuse(format!(
            "another dialog is open in {shown} now than the one this answer is for: the user has \
             to see the new question first"
        ));
    }
    if s.info.dialog_ended && s.info.dialog.as_ref() == Some(&passed.dialog) {
        return refuse(format!(
            "the process of {shown} on {} ended with that dialog open, so nothing can take its answer \
             any more. Tell the session with SendMessage to ask its question again with \
             AskUserQuestion (pooltime does so by itself after some minutes), and answer the new \
             dialog",
            s.machine
        ));
    }
    let asked = &open.questions;
    let answered = passed.answers.iter_mut().map(|a| &mut a.question);
    let names = answered.chain(&mut passed.skipped);
    super::answers::own_names(&s.info.cwd, asked, names);
    // The caller reads the dialog unmasked: its words are sent on as they are, and its machine compares
    // them with the real ones. Here they only have to name something.
    let given = passed.answers.clone();
    let texts = || asked.iter().map(|q| q.question.as_str());
    for a in &mut passed.answers {
        a.question = super::answers::masked_name(&a.question, texts());
        if let Some(q) = asked.iter().find(|q| q.question == a.question) {
            for label in &mut a.picked {
                let labels = q.options.iter().map(|o| o.label.as_str());
                *label = super::answers::masked_name(label, labels);
            }
        }
    }
    for name in &mut passed.skipped {
        *name = super::answers::masked_name(name, texts());
    }
    let there = format!("open {shown} on {} and answer it there", s.machine);
    let how = match dialog::hides(asked) {
        true => format!("Part of what it asks is hidden here: {there}"),
        false => "Its questions and labels go in word for word".to_owned(),
    };
    if let Err(e) = passed.fits(asked) {
        return refuse(format!(
            "that doesn't fit the dialog open in {shown}: {e}. {how}"
        ));
    }
    let of = asked.len();
    let left = of - passed.answers.len();
    let skipped = passed.skipped.iter().collect::<HashSet<_>>().len();
    if left > skipped {
        return refuse(format!(
            "{} of the {of} questions in that dialog have no answer here, and it closes with this \
             one: ask the user, and name in `skipped` those they skip",
            left - skipped
        ));
    }
    super::words::begun(state, id, &passed.dialog).await;
    // Passed on by a session: never the owner's own press.
    let words = dialog::as_text(asked, &given);
    let noted = super::words::tell(state, Speaker::Program, id, &words, Some(&passed.dialog)).await;
    let noted = match noted {
        Ok(n) => n,
        Err(e) => return refuse(e.message().trim_end_matches(": nothing was sent").into()),
    };
    let sent = super::answers::answer_dialog(state, &s, &passed.dialog, given).await;
    let arrived = match &sent {
        Ok(()) => true,
        Err(e) => e.0 == axum::http::StatusCode::GATEWAY_TIMEOUT,
    };
    super::words::went(state, noted, arrived).await;
    let (outcome, said) = match sent {
        Ok(()) => {
            super::words::landed(state, id, &passed.dialog).await;
            let skipped = match left {
                0 => String::new(),
                _ => format!(" The dialog is closed, with {left} of its {of} questions skipped."),
            };
            let taken = format!(
                "{shown} on {} (session {id}) took the answer into its dialog.{skipped}",
                s.machine
            );
            ("taken", text(taken, false))
        }
        Err(e) if e.code() == Some(super::answers::HOOKLESS) => (
            "no_hook",
            refuse(match of {
                1 => format!(
                    "pooltime's hook does not wait beside that dialog on {}, and the answer could \
                     not go in as its text either. That takes a pooltime there that can do it and a \
                     session that runs, with nothing open in front of the dialog, and an answer that \
                     is no command and picks no option with a hidden part. The user can {there}",
                    s.machine
                ),
                _ => format!(
                    "pooltime's hook does not wait beside that dialog, and without it the dialog \
                     takes one text, which would close it with the rest of its {of} questions \
                     unanswered. If pooltime was updated on {} just now, try again in a minute; \
                     else the user can {there}",
                    s.machine
                ),
            }),
        ),
        Err(e) if e.code() == Some(super::answers::FIRST) => (
            "answered_first",
            tool_error(format!(
                "The dialog in {shown} was answered already, there or from another view: this \
                 answer was not used."
            )),
        ),
        Err(e) if e.code() == Some(super::answers::NOT_OPEN) => (
            "moved_on",
            refuse(format!(
                "{shown} moved on: the dialog this answer is for is not open there any more"
            )),
        ),
        Err(e) if e.0 == StatusCode::BAD_REQUEST => {
            ("refused", refuse(format!("{}. {how}", e.message())))
        }
        Err(e) if e.0 == StatusCode::CONFLICT => ("refused", refuse(e.message().to_owned())),
        // Also an agent that stopped midway: only a refusal that is known says that nothing
        // went.
        Err(_) => (
            "unsure",
            tool_error(format!(
                "Not sure whether {shown} took the answer: nothing confirmed it. Look at the \
                 session on {} before you send it again.",
                s.machine
            )),
        ),
    };
    tracing::info!(session = %id, from = %caller, outcome, "fleet_answer: the owner's answer to a dialog");
    said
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

/// `fleet_tune`: change what a session in `profile` runs on, without a restart.
async fn fleet_tune(state: &FleetState, caller: &str, profile: &str, args: &Value) -> Value {
    if !caller_serves(state, caller, profile) {
        return not_served(profile);
    }
    let Some(name) = arg(args, "session") else {
        return tool_error(
            "fleet_tune needs `session`: the session id, its job id, or its exact name",
        );
    };
    let effort = match effort_arg(args) {
        Ok(e) => e,
        Err(e) => return tool_error(e),
    };
    let model = arg(args, "model").map(str::to_owned);
    if model.is_none() && effort.is_none() {
        return tool_error("fleet_tune needs a `model`, an `effort` or both");
    }
    let row = match find_session(state, profile, name) {
        Ok(r) => r,
        Err(e) => return tool_error(String::from(e)),
    };
    if !state
        .registry()
        .has_capability(&row.machine, capability::TUNE)
    {
        return tool_error(format!(
            "the pooltime on {} can't change a running session yet: start a new session on the \
             model you want",
            row.machine
        ));
    }
    let before = row.info.model_info.clone().unwrap_or_default();
    let slept = runs_on::slept(&row.info, crate::util::now_ms());
    let models = models(state).await;
    if let Err(e) = suits(
        models.as_deref(),
        model.as_deref(),
        effort.as_deref(),
        &before,
    ) {
        return tool_error(e);
    }
    let by = arg(args, "from")
        .and_then(|own| find_session(state, profile, own).ok())
        .map(|r| r.info.name)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("a session on {caller}"));
    let id = row.info.session_id.clone();
    let shown = if row.info.name.is_empty() {
        id.clone()
    } else {
        format!("\"{}\"", row.info.name)
    };
    let command = Command::Tune {
        session_id: id.clone(),
        model: model.clone(),
        effort: effort.clone(),
        by: by.clone(),
    };
    match state
        .call(&row.machine, command, state.settings.command_wait)
        .await
    {
        Ok(r) if r.ok => {
            tracing::info!(
                session = %id,
                machine = %row.machine,
                model = model.as_deref().unwrap_or("unchanged"),
                effort = effort.as_deref().unwrap_or("unchanged"),
                %by,
                "fleet_tune"
            );
            let when = r.model_change.as_deref().unwrap_or_default();
            let mut said = tuned_text(&before, model.as_deref(), effort.as_deref(), when, slept);
            if let Some(note) = &r.note {
                said.push_str(&format!(" {note}"));
            }
            text(format!("{shown} on {} {said}", row.machine), false)
        }
        Ok(r) => tool_error(format!(
            "machine {} couldn't change {shown}: {}",
            row.machine,
            r.error
                .as_deref()
                .filter(|e| !e.trim().is_empty())
                .unwrap_or("no reason given")
        )),
        Err(crate::fleet::server::CallError::Enqueue(e)) => tool_error(e.to_string()),
        Err(crate::fleet::server::CallError::Timeout) => tool_error(format!(
            "machine {} did not answer in time: the change may still have been made",
            row.machine
        )),
    }
}

/// The aliases Claude Code knows a model family by.
const ALIASES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

/// Whether a session that last ran as `before` says can go on with `model` and/or `effort`, by the
/// models the pool lists (`None`: it couldn't say); else why not.
fn suits(
    models: Option<&[Value]>,
    model: Option<&str>,
    effort: Option<&str>,
    before: &ModelInfo,
) -> Result<(), String> {
    let was = before.model.as_deref();
    let row = match (model, models) {
        (Some(m), _) if ALIASES.contains(&bare(m)) => {
            models.and_then(|l| listed(l, &newest_of_family(l, bare(m))?.id))
        }
        (Some(m), None) => {
            return Err(format!(
                "couldn't look {m:?} up among the pool's models: give one of {}, or try again",
                ALIASES.join(", ")
            ))
        }
        (Some(m), Some(l)) => Some(listed(l, m).ok_or_else(|| {
            format!(
                "{m:?} is no model the pool has: give one of {}, or an id it lists",
                ALIASES.join(", ")
            )
        })?),
        (None, l) => l.zip(was).and_then(|(l, was)| listed(l, was)),
    };
    let Some(row) = row else {
        return Ok(());
    };
    let id = row["id"].as_str().unwrap_or_default();
    let efforts = row["supported_efforts"].as_array();
    if let (Some(e), Some(known)) = (effort, efforts) {
        let known: Vec<&str> = known.iter().filter_map(Value::as_str).collect();
        if !known.contains(&e) {
            return Err(match known.is_empty() {
                true => format!("{id} has no effort levels"),
                false => format!("{id} has no {e} effort: it takes {}", known.join(", ")),
            });
        }
    }
    // The model it runs on already took the conversation.
    let same = was.is_some_and(|w| bare(w) == bare(id));
    let window = row["max_input_tokens"]
        .as_u64()
        .or_else(|| row["context_window"].as_u64());
    match (before.context_tokens, window) {
        (Some(tokens), Some(w)) if !same && tokens > w / 5 * 4 => Err(format!(
            "its conversation of about {} tokens is too long for {id}, which takes {}: pick a \
             model with a larger window, or start a new session for the work that is left",
            thousands(tokens),
            thousands(w)
        )),
        _ => Ok(()),
    }
}

/// A model's name without the context size Claude Code may add to it.
fn bare(model: &str) -> &str {
    model.strip_suffix("[1m]").unwrap_or(model)
}

fn listed<'a>(models: &'a [Value], id: &str) -> Option<&'a Value> {
    models
        .iter()
        .find(|r| r["id"].as_str().is_some_and(|i| bare(i) == bare(id)))
}

fn thousands(tokens: u64) -> String {
    format!("{}k", tokens.div_ceil(1000))
}

/// The models that the pool this server runs in lists.
async fn models(state: &FleetState) -> Option<Vec<Value>> {
    use tower::ServiceExt;
    let pool = state.pool.get()?;
    let mut req = axum::http::Request::get("/v1/models")
        .header(axum::http::header::HOST, &pool.host)
        .body(axum::body::Body::empty())
        .ok()?;
    req.extensions_mut()
        .insert(crate::server::auth::FleetClient("fleet_tune".into()));
    let answer = async {
        let resp = pool.router.clone().oneshot(req).await.ok()?;
        axum::body::to_bytes(resp.into_body(), BODY_LIMIT)
            .await
            .ok()
    };
    let bytes = tokio::time::timeout(MODELS_WAIT, answer).await.ok()??;
    let mut list: Value = serde_json::from_slice(&bytes).ok()?;
    match list["data"].take() {
        Value::Array(rows) if !rows.is_empty() => Some(rows),
        _ => None,
    }
}

/// What a session ran on (`before`), what it runs on now and from when (`when`, a
/// [`model_change`] value), and what another model costs it.
/// `slept`: its conversation is in no cache any more.
fn tuned_text(
    before: &ModelInfo,
    model: Option<&str>,
    effort: Option<&str>,
    when: &str,
    slept: bool,
) -> String {
    let was = match (&before.model, &before.effort) {
        (Some(m), Some(e)) => format!("last answered on {m} at {e} effort"),
        (Some(m), None) => format!("last answered on {m}"),
        (None, _) => "has not answered yet".to_owned(),
    };
    let to = words(model, effort);
    let now = match (when, model, effort) {
        (model_change::NEXT_START, Some(_), _) => {
            format!("It sleeps: its next message runs on {to}")
        }
        (model_change::NEXT_START, None, _) => format!("It sleeps: its next message runs at {to}"),
        (_, Some(m), None) => format!("It runs on {m} from its next model request"),
        (_, Some(m), Some(e)) => format!(
            "It runs on {m} from its next model request, at {e} effort from its next turn (a turn \
             under way keeps its effort)"
        ),
        _ => format!("It runs at {to} from its next turn (a turn under way keeps its effort)"),
    };
    let own = match model {
        Some(_) => "if that model doesn't answer, the session goes back to its own",
        None => "if that goes unanswered, the session goes back to its own effort",
    };
    let mut said = format!("{was}. {now}; {own}.");
    if let Some(e) = &before.effort_fixed_by {
        if effort.is_some() {
            said.push_str(&format!(
                " Its machine fixes the effort with {e}, which may win."
            ));
        }
    }
    if let Some(tokens) = before.context_tokens {
        said.push_str(&format!(
            " Its conversation is about {} tokens",
            thousands(tokens)
        ));
        // An alias is part of the ids it stands for.
        let another = model.filter(|m| !before.model.as_deref().is_some_and(|b| b.contains(m)));
        said.push_str(&match another {
            Some(m) => {
                let was = before.model.as_deref().unwrap_or_default();
                let pays = match runs_on::pays_after(was, m, tokens) {
                    None => String::new(),
                    Some(_) if slept => {
                        " It slept for over an hour, so the model it was on would too: this costs \
                         nothing extra."
                            .into()
                    }
                    Some(n) if runs_on::is_many(n) => format!(
                        " That costs more than it saves unless some {n} more requests are to come: \
                         with less left, go back to the model it was on and lower the effort, or \
                         hand the rest to a new session."
                    ),
                    Some(n) => format!(" That pays after some {n} more requests."),
                };
                format!(", which {m} reads anew once.{pays}")
            }
            None => ".".to_owned(),
        });
    }
    said
}

/// The answer to a tool an older plugin or session may still call: what does the job now.
fn removed_tool(name: &str) -> String {
    format!(
        "{name} was removed from pooltime: use SSH to the machine instead (pooltime ssh setup \
         once on this machine, then scp or rsync to copy files, and ssh <machine>.pooltime adb \
         install or xcrun simctl install to show an app; docs/fleet.md, SSH)"
    )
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
            let location = effective_location(r).as_str();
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
            format!(
                "- {m}{you}: {location}, {role}, {}; {starts}",
                load.join(", ")
            )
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
    use pooltime_plugin::{OpenQuestion, Peek};
    use tower::ServiceExt;

    use super::*;
    use crate::fleet::proto::{
        Automated, Command, CommandResult, FlagSource, MachineReport, NeedsYou, ProfileInfo, Repo,
        SessionInfo, SessionState,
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
                        let n = {
                            let mut seen = seen2.lock().unwrap();
                            seen.push(q.command.clone());
                            seen.len()
                        };
                        let id = match n {
                            1 => "s-new".to_owned(),
                            n => format!("s-new-{n}"),
                        };
                        let r = CommandResult {
                            ok: true,
                            session_id: Some(id.clone()),
                            session: Some(SessionInfo {
                                session_id: id,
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
                    state.complete(machine, &q.id, r);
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
        state.raise_flag("s-1111", "Add the key", false).unwrap();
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
            let flagged = state.registry().needs_you("s-1111").is_some();
            assert_eq!(
                flagged,
                tool == "fleet_stop",
                "a removed session's flag goes"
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

    /// A pool that lists these models.
    fn pool_lists(state: &FleetState, rows: Value) {
        let listed = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(move || async move { Json(json!({ "data": rows })) }),
        );
        let _ = state.pool.set(crate::fleet::server::Pool {
            router: listed,
            mgmt_key: String::new(),
            host: "127.0.0.1:1".into(),
            mcp_key: None,
            mcp_full: false,
        });
    }

    fn models_there() -> Value {
        json!([
            {"id": "claude-haiku-4-5", "created": 1, "max_input_tokens": 200_000,
             "supported_efforts": []},
            {"id": "claude-opus-5-5", "created": 1, "max_input_tokens": 250_000,
             "supported_efforts": ["low", "high"]},
            {"id": "claude-sonnet-5-5", "created": 1, "max_input_tokens": 1_000_000},
            {"id": "gpt-x[1m]", "context_window": 272_000},
            {"id": "sonnet"},
        ])
    }

    #[tokio::test]
    async fn fleet_tune_asks_the_sessions_machine_and_says_what_changed() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let able = |caps: &[&str]| {
            let mut m = machine(&[STARTS, caps].concat(), true);
            m.sessions = vec![SessionInfo {
                model_info: Some(ModelInfo {
                    model: Some("claude-opus-5-5".into()),
                    effort: Some("high".into()),
                    context_tokens: Some(239_100),
                    ..ModelInfo::default()
                }),
                ..row("s-1111", "11111111", "watch slack", Some("personal"))
            }];
            state.registry().report("mini-1", m, Instant::now());
        };
        pool_lists(&state, models_there());
        let tune = |args: Value| call_tool(&state, &laptop, "fleet_tune", args);
        // A machine that would restart the session for it, or doesn't know the command.
        able(&[capability::SESSION_MODEL]);
        let r = tune(json!({"session": "s-1111", "model": "sonnet"})).await;
        assert_eq!(r["isError"], true, "{r}");
        assert!(result_text(&r).contains("start a new session"), "{r}");
        able(&[capability::SESSION_MODEL, capability::TUNE]);
        // Refused before the machine hears of it.
        for (args, why) in [
            (
                json!({"session": "s-1111"}),
                "a `model`, an `effort` or both",
            ),
            (json!({"model": "sonnet"}), "needs `session`"),
            (
                json!({"session": "s-1111", "effort": "ultra"}),
                "low, medium",
            ),
            (
                json!({"session": "s-1111", "effort": "default"}),
                "low, medium",
            ),
            (
                json!({"session": "s-1111", "model": "sonet"}),
                "is no model",
            ),
            (json!({"session": "s-1111", "model": "haiku"}), "too long"),
            (json!({"session": "s-4444", "model": "sonnet"}), "s-4444"),
        ] {
            let r = tune(args.clone()).await;
            assert_eq!(r["isError"], true, "{args}: {r}");
            assert!(result_text(&r).contains(why), "{args}: {r}");
        }
        assert!(state.registry().take_commands("mini-1").is_empty());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (agent, seen2) = (state.clone(), seen.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = agent.registry().take_commands("mini-1");
                for q in cmds {
                    seen2.lock().unwrap().push(q.command.clone());
                    let r = CommandResult {
                        ok: true,
                        model_change: Some(model_change::NEXT_REQUEST.into()),
                        note: Some("The user picked its effort.".into()),
                        ..CommandResult::default()
                    };
                    agent.complete("mini-1", &q.id, r);
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        let args = json!({"session": "watch slack", "model": "sonnet", "effort": "low"});
        let r = tune(args).await;
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(
            result_text(&r),
            "\"watch slack\" on mini-1 last answered on claude-opus-5-5 at high effort. It runs \
             on sonnet from its next model request, at low effort from its next turn (a turn \
             under way keeps its effort); if that model doesn't answer, the session goes back to \
             its own. Its conversation is about 240k tokens, which sonnet reads anew once. That \
             costs more than it saves unless some 25 more requests are to come: with less left, go \
             back to the model it was on and lower the effort, or hand the rest to a new session. The \
             user picked its effort."
        );
        // By name, when it says who it is.
        let args = json!({"session": "s-1111", "effort": "low", "from": "s-1111"});
        assert_eq!(tune(args).await["isError"], false);
        task.abort();
        let sent = |model: Option<&str>, by: &str| Command::Tune {
            session_id: "s-1111".into(),
            model: model.map(str::to_owned),
            effort: Some("low".into()),
            by: by.into(),
        };
        assert_eq!(
            *seen.lock().unwrap(),
            [
                sent(Some("sonnet"), "a session on laptop"),
                sent(None, "watch slack")
            ]
        );
    }

    /// Only a machine that serves the profile changes its sessions.
    #[tokio::test]
    async fn fleet_tune_is_refused_to_a_machine_without_the_profile() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        with_sessions(&state);
        let args = json!({"session": "s-1111", "model": "sonnet"});
        let r = fleet_tune(&state, "stranger", "personal", &args).await;
        assert_eq!(r, not_served("personal"));
        assert!(state.registry().take_commands("mini-1").is_empty());
    }

    #[test]
    fn a_tune_needs_a_model_that_takes_the_conversation_and_the_effort() {
        let there = models_there();
        let there = there.as_array().map(Vec::as_slice);
        let on = |model: &str, tokens| ModelInfo {
            model: Some(model.into()),
            context_tokens: Some(tokens),
            ..ModelInfo::default()
        };
        let sonnet = on("claude-sonnet-5-5", 170_000);
        let why = |model, effort| suits(there, model, effort, &sonnet).unwrap_err();
        for ok in ["opus", "opus[1m]", "claude-opus-5-5", "gpt-x", "sonnet"] {
            assert_eq!(suits(there, Some(ok), None, &sonnet), Ok(()), "{ok}");
        }
        for typo in ["sonet", "claude-sonnet-9", "opusplan", "default", "--x"] {
            assert!(why(Some(typo), None).contains("is no model the pool has"));
        }
        assert!(why(Some("haiku"), None).contains("claude-haiku-4-5, which takes 200k"));
        // With a fifth to spare.
        let small = on("claude-sonnet-5-5", 160_000);
        assert_eq!(suits(there, Some("haiku"), None, &small), Ok(()));
        // The model it is on has it already.
        let full = on("claude-haiku-4-5", 190_000);
        assert_eq!(suits(there, Some("haiku"), None, &full), Ok(()));
        assert_eq!(suits(there, Some("claude-haiku-4-5"), None, &full), Ok(()));
        // An effort alone is for the model it is on.
        let opus = on("claude-opus-5-5[1m]", 1);
        assert_eq!(suits(there, None, Some("high"), &opus), Ok(()));
        let e = suits(there, None, Some("max"), &opus).unwrap_err();
        assert_eq!(e, "claude-opus-5-5 has no max effort: it takes low, high");
        let e = suits(there, None, Some("low"), &full).unwrap_err();
        assert_eq!(e, "claude-haiku-4-5 has no effort levels");
        assert!(why(Some("opus"), Some("max")).contains("no max effort"));
        // Not said.
        assert_eq!(suits(there, Some("sonnet"), Some("max"), &sonnet), Ok(()));
        // The pool doesn't say anything.
        assert_eq!(suits(None, Some("haiku"), Some("max"), &sonnet), Ok(()));
        assert_eq!(suits(None, None, Some("max"), &sonnet), Ok(()));
        assert!(suits(None, Some("claude-opus-5-5"), None, &sonnet).is_err());
    }

    #[test]
    fn a_tune_says_when_it_applies_and_when_nothing_is_read_anew() {
        let before = ModelInfo {
            model: Some("claude-opus-5-5".into()),
            context_tokens: Some(1_000),
            ..ModelInfo::default()
        };
        let said = |model, effort, when| tuned_text(&before, model, effort, when, false);
        let t = said(None, Some("low"), model_change::NEXT_REQUEST);
        assert!(t.contains("at low effort from its next turn"), "{t}");
        assert!(t.contains("goes back to its own effort"), "{t}");
        assert!(t.ends_with("about 1k tokens."), "{t}");
        // An alias of the model it is on.
        let t = said(Some("opus"), None, model_change::NEXT_REQUEST);
        assert!(!t.contains("anew"), "{t}");
        let t = said(Some("haiku"), Some("max"), model_change::NEXT_START);
        assert!(
            t.contains("next message runs on haiku at max effort;"),
            "{t}"
        );
        let t = said(None, Some("max"), model_change::NEXT_START);
        assert!(t.contains("next message runs at max effort;"), "{t}");
        let none = ModelInfo::default();
        let t = tuned_text(
            &none,
            Some("haiku"),
            None,
            model_change::NEXT_REQUEST,
            false,
        );
        assert!(t.starts_with("has not answered yet. "), "{t}");
        assert!(!t.contains("tokens"), "{t}");
    }

    #[test]
    fn a_tune_says_when_another_model_costs_more_than_it_saves() {
        let said = |was: &str, model, slept| {
            let before = ModelInfo {
                model: Some(was.into()),
                context_tokens: Some(279_000),
                ..ModelInfo::default()
            };
            tuned_text(
                &before,
                Some(model),
                None,
                model_change::NEXT_REQUEST,
                slept,
            )
        };
        let t = said("claude-opus-5-6", "sonnet", false);
        assert!(
            t.contains("279k tokens, which sonnet reads anew once. That costs more"),
            "{t}"
        );
        assert!(
            t.contains("unless some 26 more requests are to come"),
            "{t}"
        );
        assert!(
            t.ends_with("lower the effort, or hand the rest to a new session."),
            "{t}"
        );
        let t = said("claude-opus-5-6", "haiku", false);
        assert!(t.ends_with("That pays after some 4 more requests."), "{t}");
        let t = said("claude-opus-5-6", "sonnet", true);
        assert!(t.ends_with("costs nothing extra."), "{t}");
        // Up is not for the money, and of other kinds nothing is known.
        for (was, to) in [("claude-sonnet-5-6", "opus"), ("gpt-x", "sonnet")] {
            let t = said(was, to, false);
            assert!(t.ends_with("reads anew once."), "{t}");
        }
    }

    fn tag_of(state: &FleetState, id: &str) -> Option<Automated> {
        state.registry().automated(id).cloned()
    }

    #[tokio::test]
    async fn fleet_start_automated_tags_the_new_session() {
        for (args, tagged) in [
            (json!({"automated": true}), true),
            (json!({}), false),
            // Started by a session that is itself tagged, or not.
            (json!({"started_by": "s-1111"}), true),
            (json!({"started_by": "s-2222"}), false),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            let laptop = with_sessions(&state);
            state.tag("s-1111", Some(Automated::default())).unwrap();
            let (task, _) = answer(&state, "mini-1");
            let mut full = json!({"project": "acme/app", "prompt": "go"});
            full.as_object_mut()
                .unwrap()
                .extend(args.as_object().unwrap().clone());
            let r = call(&state, "personal", &laptop, full).await;
            assert_eq!(r["isError"], false, "{r}");
            assert_eq!(tag_of(&state, "s-new").is_some(), tagged, "{args}");
            assert_eq!(result_text(&r).contains("tagged automated"), tagged, "{r}");
            task.abort();
        }
    }

    #[tokio::test]
    async fn work_decides_between_a_light_and_a_building_machine() {
        use crate::fleet::proto::MachineRole;
        let light = |r: MachineReport| MachineReport {
            role: Some(MachineRole::Light),
            location: None,
            ..r
        };
        let auto = json!({"automated": true});
        for (args, light_up, on) in [
            (auto.clone(), true, "light-1"),
            (auto, false, "mini-1"),
            (json!({"work": "light"}), true, "light-1"),
            (json!({}), true, "mini-1"),
            // Started by a light session, for a build.
            (
                json!({"started_by": "s-1111", "work": "build"}),
                true,
                "mini-1",
            ),
            (json!({"started_by": "s-1111"}), true, "light-1"),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            let laptop = with_sessions(&state);
            state.tag("s-1111", Some(Automated::default())).unwrap();
            if light_up {
                let r = light(own_machine());
                state.registry().report("light-1", r, Instant::now());
            }
            let up: &[&str] = if light_up {
                &["mini-1", "light-1"]
            } else {
                &["mini-1"]
            };
            let tasks: Vec<_> = up.iter().map(|m| answer(&state, m).0).collect();
            let mut full = json!({"project": "acme/app", "prompt": "go"});
            full.as_object_mut()
                .unwrap()
                .extend(args.as_object().unwrap().clone());
            let r = call(&state, "personal", &laptop, full).await;
            assert!(result_text(&r).contains(&format!("on {on}")), "{args}: {r}");
            tasks.iter().for_each(|t| t.abort());
        }
    }

    #[tokio::test]
    async fn a_light_session_moves_to_a_building_machine_to_build() {
        use crate::fleet::proto::{MachineRole, SessionBoard};
        // (tagged automated, an assistant, its `work`) and where it goes.
        for (tagged, assistant, work, on) in [
            (true, false, None, "light-2"),
            (false, true, None, "light-2"),
            (true, false, Some(Work::Build), "mini-2"),
            (false, true, Some(Work::Build), "mini-2"),
            (false, false, None, "mini-2"),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            with_sessions(&state);
            let mut s = row("s-1111", "11111111", "watch slack", Some("personal"));
            s.cwd = "/Users/me/git/app".into();
            s.board = assistant.then(|| SessionBoard {
                live: true,
                manages: vec!["s-2222".into()],
                ..Default::default()
            });
            {
                let mut reg = state.registry();
                for (name, role) in [
                    ("mini-1", MachineRole::Light),
                    ("light-2", MachineRole::Light),
                    ("mini-2", MachineRole::Heavy),
                ] {
                    let mut m = own_machine();
                    m.location = None;
                    m.role = Some(role);
                    if name == "mini-1" {
                        m.sessions = vec![s.clone()];
                    }
                    reg.report(name, m, Instant::now());
                }
            }
            if tagged {
                state.tag("s-1111", Some(Automated::default())).unwrap();
            }
            let to = super::super::moves::start_move(&state, "s-1111", "", false, false, work);
            let to = to.map(|(_, to)| to).map_err(|e| e.1);
            assert_eq!(to.as_deref(), Ok(on), "{tagged} {assistant} {work:?}");
        }
    }

    #[test]
    fn only_a_session_on_a_light_machine_is_told_to_build_elsewhere() {
        let told = |light| {
            let r = initialize(&json!({}), light);
            r["instructions"]
                .as_str()
                .unwrap()
                .contains("light machine")
        };
        assert!(told(true) && !told(false));
        assert_eq!(work_arg(&json!({"work": "build"})), Ok(Some(Work::Build)));
        assert_eq!(work_arg(&json!({})), Ok(None));
        assert!(work_arg(&json!({"work": "heavy"})).is_err());
    }

    /// The user's own machine, which can start and move sessions.
    fn own_machine() -> MachineReport {
        let caps = [
            STARTS,
            &[
                capability::STOP,
                capability::REMOVE,
                capability::MOVE,
                capability::MOVE_CHECK,
                capability::MOVE_TREE,
                capability::MOVE_GIT_SSH,
                capability::MOVE_RESUMED,
            ],
        ]
        .concat();
        let (a, b, c) = crate::fleet::claude::rewind::TESTED_FROM;
        let mut r = machine(&caps, true);
        r.location = Some(crate::fleet::proto::MachineLocation::Local);
        r.cc_version = Some(format!("{a}.{b}.{c}"));
        r
    }

    #[tokio::test]
    async fn fleet_start_automated_never_starts_on_the_users_machine() {
        let start = async |remote: bool, extra: Value| {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            let laptop = with_sessions(&state);
            state.tag("s-1111", Some(Automated::default())).unwrap();
            {
                let mut reg = state.registry();
                reg.report("laptop", own_machine(), Instant::now());
                if !remote {
                    reg.report("mini-1", machine(NO_STARTS, true), Instant::now());
                }
            }
            let (on_laptop, _) = answer(&state, "laptop");
            let (on_mini, _) = answer(&state, "mini-1");
            let mut full = json!({"project": "acme/app", "prompt": "go"});
            full.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let r = call(&state, "personal", &laptop, full).await;
            on_laptop.abort();
            on_mini.abort();
            (r["isError"] == false, result_text(&r).to_owned())
        };
        // With no other machine to take it, one the user asked for goes to theirs.
        let (ok, said) = start(false, json!({})).await;
        assert!(ok && said.contains("on laptop"), "{said}");
        for by in [json!({"automated": true}), json!({"started_by": "s-1111"})] {
            let (ok, said) = start(false, by.clone()).await;
            assert!(!ok && said.contains("no online remote machine"), "{said}");
            let (ok, said) = start(true, by).await;
            assert!(ok && said.contains("on mini-1"), "{said}");
        }
        // A project nobody knows is still not cloned where nobody named a machine.
        let typo = json!({"automated": true, "project": "acme/ap"});
        let (ok, said) = start(true, typo).await;
        assert!(
            !ok && said.contains("no machine has repo acme/ap"),
            "{said}"
        );
        // With no project it is the same.
        let home = json!({"automated": true, "folder": true, "project": null});
        let (ok, said) = start(false, home).await;
        assert!(!ok && said.contains("no online"), "{said}");
        for named in ["laptop", "@local"] {
            let (ok, said) = start(true, json!({"automated": true, "machine": named})).await;
            assert!(!ok && said.contains("only on remote machines"), "{said}");
            let (ok, said) = start(true, json!({"machine": named})).await;
            assert!(ok && said.contains("on laptop"), "{said}");
        }
    }

    #[tokio::test]
    async fn fleet_start_knows_a_tagged_starter_no_machine_lists() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        state.tag("s-gone", Some(Automated::default())).unwrap();
        let (task, _) = answer(&state, "mini-1");
        let args = json!({"project": "acme/app", "prompt": "go", "started_by": "s-gone"});
        let r = call(&state, "personal", &laptop, args).await;
        task.abort();
        assert!(tag_of(&state, "s-new").is_some(), "{r}");
    }

    #[tokio::test]
    async fn an_automated_session_is_moved_to_the_users_machine_only_by_them() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let mut s = row("s-1111", "11111111", "watch slack", Some("personal"));
        s.cwd = "/Users/me/git/app".into();
        let mut m1 = own_machine();
        m1.location = None;
        m1.sessions = vec![s];
        {
            let mut reg = state.registry();
            reg.report("mini-1", m1, Instant::now());
            reg.report("laptop", own_machine(), Instant::now());
        }
        let start = |to: &str| {
            super::super::moves::start_move(&state, "s-1111", to, false, false, None)
                .map(|(_, to)| to)
                .map_err(|e| e.1)
        };
        state.tag("s-1111", Some(Automated::default())).unwrap();
        let none = start("").unwrap_err();
        assert!(none.contains("remote machine"), "{none}");
        for to in ["laptop", "@local"] {
            let r = move_call(&state, &laptop, json!({"to": to, "session": "s-1111"})).await;
            assert_eq!(r["isError"], true, "{r}");
            assert!(
                result_text(&r).contains("move it there from the view"),
                "{r}"
            );
        }
        let mut m2 = own_machine();
        m2.location = None;
        state.registry().report("mini-2", m2, Instant::now());
        let r = json!({"to": "laptop", "session": "s-1111", "check": true});
        let r = move_call(&state, &laptop, r).await;
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(start("").as_deref(), Ok("mini-2"));
    }

    #[tokio::test]
    async fn the_user_may_move_an_automated_session_to_their_machine() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        with_sessions(&state);
        let mut s = row("s-1111", "11111111", "watch slack", Some("personal"));
        s.cwd = "/Users/me/git/app".into();
        let mut m1 = own_machine();
        m1.location = None;
        m1.sessions = vec![s];
        {
            let mut reg = state.registry();
            reg.report("mini-1", m1, Instant::now());
            reg.report("laptop", own_machine(), Instant::now());
        }
        state.tag("s-1111", Some(Automated::default())).unwrap();
        let start = |to: &str| {
            super::super::moves::start_move(&state, "s-1111", to, false, false, None)
                .map(|(_, to)| to)
                .map_err(|e| e.1)
        };
        assert_eq!(start("laptop").as_deref(), Ok("laptop"), "from the view");
    }

    #[tokio::test]
    async fn an_untagged_session_may_be_moved_to_the_users_machine_by_the_fleet() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        with_sessions(&state);
        let mut s = row("s-1111", "11111111", "watch slack", Some("personal"));
        s.cwd = "/Users/me/git/app".into();
        let mut m1 = own_machine();
        m1.location = None;
        m1.sessions = vec![s];
        {
            let mut reg = state.registry();
            reg.report("mini-1", m1, Instant::now());
            reg.report("laptop", own_machine(), Instant::now());
        }
        let r = super::super::moves::start_move(&state, "s-1111", "", false, false, None);
        assert_eq!(r.map(|(_, to)| to).map_err(|e| e.1), Ok("laptop".into()));
    }

    #[tokio::test]
    async fn fleet_tag_sets_holds_and_clears() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let tag = |args: Value| call_tool(&state, &laptop, "fleet_tag", args);
        let r = tag(json!({"session": "11111111"})).await;
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(tag_of(&state, "s-1111"), Some(Automated::default()));
        tag(json!({"session": "watch slack", "waiting_on": "  chat "})).await;
        let hold = |s: &FleetState| tag_of(s, "s-1111").unwrap().waiting_on;
        assert_eq!(hold(&state).as_deref(), Some("chat"));
        // Left out: the hold stays as it is.
        tag(json!({"session": "s-1111"})).await;
        assert_eq!(hold(&state).as_deref(), Some("chat"));
        tag(json!({"session": "s-1111", "waiting_on": ""})).await;
        assert_eq!(tag_of(&state, "s-1111"), Some(Automated::default()));
        tag(json!({"session": "s-1111", "waiting_on": "x".repeat(200)})).await;
        assert_eq!(hold(&state).unwrap().chars().count(), 80);
        tag(json!({"session": "s-1111", "automated": false})).await;
        assert_eq!(tag_of(&state, "s-1111"), None);
    }

    #[tokio::test]
    async fn a_call_that_holds_or_clears_never_untags() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let tag = |args: Value| call_tool(&state, &laptop, "fleet_tag", args);
        let call = |on: &str| json!({"session": "s-1111", "automated": false, "waiting_on": on});
        tag(json!({"session": "s-1111"})).await;
        for (on, hold) in [("CI", Some("CI")), ("", None)] {
            let r = tag(call(on)).await;
            assert_eq!(r["isError"], false, "{r}");
            let said = result_text(&r);
            assert!(said.contains("`automated: false` was ignored"), "{said}");
            assert!(said.contains("Before this call: tagged"), "{said}");
            let kept = tag_of(&state, "s-1111").expect("still tagged");
            assert_eq!(kept.waiting_on.as_deref(), hold);
        }
        // Untagging on purpose: a call of its own.
        let r = tag(json!({"session": "s-1111", "automated": false})).await;
        let said = result_text(&r);
        assert!(said.contains("Before this call: tagged"), "{said}");
        assert!(said.contains("no longer tagged"), "{said}");
        assert_eq!(tag_of(&state, "s-1111"), None);
        // And one that isn't tagged stays so.
        let r = tag(call("CI")).await;
        let said = result_text(&r);
        assert!(said.contains("Before this call: not tagged"), "{said}");
        assert_eq!(tag_of(&state, "s-1111"), None);
    }

    #[tokio::test]
    async fn a_session_the_owner_made_theirs_is_not_tagged_again_by_a_session() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let tag = |args: Value| call_tool(&state, &laptop, "fleet_tag", args);
        // A hold alone never tags one that isn't.
        for on in ["", "chat"] {
            let r = tag(json!({"session": "s-1111", "waiting_on": on})).await;
            assert_eq!(r["isError"], false, "{r}");
            assert!(result_text(&r).contains("not tagged automated"), "{r}");
            assert_eq!(tag_of(&state, "s-1111"), None);
        }
        state.tag_by_owner("s-1111", true).unwrap();
        state.tag_by_owner("s-1111", false).unwrap();
        let r = tag(json!({"session": "s-1111", "automated": true})).await;
        assert_eq!(r["isError"], true, "{r}");
        assert!(result_text(&r).contains("the user made"), "{r}");
        assert_eq!(tag_of(&state, "s-1111"), None);
        // The owner can.
        state.tag_by_owner("s-1111", true).unwrap();
        let r = tag(json!({"session": "s-1111", "waiting_on": "chat"})).await;
        assert_eq!(r["isError"], false, "{r}");
        assert!(tag_of(&state, "s-1111").unwrap().waiting_on.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn fleet_tag_waits_for_a_session_not_listed_yet() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let late = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let mut m = machine(STARTS, true);
            m.sessions = vec![row("s-5555", "55555555", "late", Some("personal"))];
            late.registry().report("mini-1", m, Instant::now());
        });
        let r = call_tool(&state, &laptop, "fleet_tag", json!({"session": "55555555"})).await;
        assert_eq!(r["isError"], false, "{r}");
        assert!(tag_of(&state, "s-5555").is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn fleet_tag_refuses_a_session_in_another_profile() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let r = call_tool(&state, &laptop, "fleet_tag", json!({"session": "s-4444"})).await;
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(tag_of(&state, "s-4444"), None);
        // Two of a name: said at once, nothing tagged.
        let r = call_tool(&state, &laptop, "fleet_tag", json!({"session": "twin"})).await;
        assert!(
            result_text(&r).contains("name one by its session id"),
            "{r}"
        );
    }

    #[tokio::test]
    async fn views_tag_and_untag_and_machines_cant_by_that_route() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let view = token(&state, Role::View, "phone");
        let post = async |token: &str, id: &str, body: &str| {
            let req = Request::builder()
                .method("POST")
                .uri(format!("/fleet/v1/sessions/{id}/automated"))
                .header("authorization", format!("Bearer {token}"))
                .header(
                    crate::fleet::proto::VERSION_HEADER,
                    crate::fleet::proto::PROTOCOL_VERSION,
                )
                .body(Body::from(body.to_owned()))
                .unwrap();
            crate::fleet::server::router(state.clone())
                .oneshot(req)
                .await
                .unwrap()
                .status()
        };
        let on = r#"{"automated": true}"#;
        assert_eq!(post(&laptop, "s-1111", on).await, StatusCode::FORBIDDEN);
        assert_eq!(tag_of(&state, "s-1111"), None);
        assert_eq!(post(&view, "s-1111", on).await, StatusCode::OK);
        let held = Automated {
            waiting_on: Some("chat".into()),
            ..Default::default()
        };
        state.tag("s-1111", Some(held.clone())).unwrap();
        assert_eq!(post(&view, "s-1111", on).await, StatusCode::OK);
        assert_eq!(
            tag_of(&state, "s-1111"),
            Some(held),
            "tagging again keeps it"
        );
        let off = r#"{"automated": false}"#;
        assert_eq!(post(&view, "s-1111", off).await, StatusCode::OK);
        assert_eq!(tag_of(&state, "s-1111"), None);
        // Theirs now: a session can't tag it back.
        let r = call_tool(&state, &laptop, "fleet_tag", json!({"session": "s-1111"})).await;
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(post(&view, "s-1111", "{}").await, StatusCode::BAD_REQUEST);
        assert_ne!(post(&view, "gone", on).await, StatusCode::OK);
        // Nothing was sent to the machine.
        assert!(state.registry().take_commands("mini-1").is_empty());
        assert!(state
            .snapshot()
            .server_capabilities
            .iter()
            .any(|c| c == "automated"));
    }

    fn flag_of(state: &FleetState, id: &str) -> Option<NeedsYou> {
        let rows = state.snapshot().sessions;
        let row = rows.into_iter().find(|s| s.info.session_id == id);
        row.unwrap().info.needs_you
    }

    #[tokio::test]
    async fn fleet_needs_you_raises_and_settles() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let ask = |args: Value| call_tool(&state, &laptop, "fleet_needs_you", args);
        let r = ask(json!({"session": "11111111", "what": "Plug in your iPhone"})).await;
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(
            result_text(&r),
            "Listed for the user as needing them. Call fleet_needs_you with `settled: true` as \
             soon as it is done or no longer needed."
        );
        let flag = flag_of(&state, "s-1111").unwrap();
        assert_eq!(flag.what, "Plug in your iPhone");
        assert_eq!((flag.blocked, flag.source), (false, FlagSource::Agent));
        ask(json!({"session": "watch slack", "what": "Add the key", "blocked": true})).await;
        let flag = flag_of(&state, "s-1111").unwrap();
        assert_eq!((flag.what.as_str(), flag.blocked), ("Add the key", true));
        // `what` and `blocked` don't matter when settling.
        let r =
            ask(json!({"session": "s-1111", "settled": true, "what": "x", "blocked": true})).await;
        assert_eq!(r["isError"], false, "{r}");
        assert!(result_text(&r).starts_with("Settled"), "{r}");
        assert_eq!(flag_of(&state, "s-1111"), None);
        // Nothing left of it once cleaned up: the refusal is passed on as a tool error.
        let r = ask(json!({"session": "s-1111", "what": "\u{7}"})).await;
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(flag_of(&state, "s-1111"), None);
        // An automated session never notifies, but may settle what it raised before.
        ask(json!({"session": "s-1111", "what": "Add the key"})).await;
        state.tag("s-1111", Some(Automated::default())).unwrap();
        let r = ask(json!({"session": "s-1111", "what": "Plug in your iPhone"})).await;
        assert_eq!(r["isError"], true, "{r}");
        assert!(result_text(&r).contains("never notifies"), "{r}");
        assert_eq!(flag_of(&state, "s-1111").unwrap().what, "Add the key");
        let r = ask(json!({"session": "s-1111", "settled": true})).await;
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(flag_of(&state, "s-1111"), None);
    }

    #[tokio::test]
    async fn fleet_needs_you_without_what_or_settled_says_how() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        for args in [
            json!({"session": "s-1111"}),
            json!({"session": "s-1111", "what": "  ", "settled": false}),
        ] {
            let r = call_tool(&state, &laptop, "fleet_needs_you", args).await;
            assert_eq!(r["isError"], true, "{r}");
            let said = result_text(&r);
            assert!(
                said.contains("`what`") && said.contains("settled: true"),
                "{r}"
            );
            assert_eq!(flag_of(&state, "s-1111"), None);
        }
        let r = call_tool(
            &state,
            &laptop,
            "fleet_needs_you",
            json!({"what": "Add the key"}),
        )
        .await;
        assert!(result_text(&r).contains("$CLAUDE_CODE_SESSION_ID"), "{r}");
    }

    #[tokio::test]
    async fn fleet_needs_you_refuses_a_flag_that_is_not_true_or_false() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let ask = |args: Value| call_tool(&state, &laptop, "fleet_needs_you", args);
        ask(json!({"session": "s-1111", "what": "Add the key"})).await;
        let before = flag_of(&state, "s-1111");
        for (key, value) in [
            ("settled", json!("true")),
            ("settled", json!(1)),
            ("blocked", json!("true")),
            ("blocked", json!(null)),
        ] {
            let mut args = json!({"session": "s-1111", "what": "Plug in your iPhone"});
            args[key] = value;
            let r = ask(args).await;
            assert_eq!(r["isError"], true, "{r}");
            let said = result_text(&r);
            assert!(
                said.contains(&format!("`{key}` must be true or false")),
                "{r}"
            );
            assert_eq!(flag_of(&state, "s-1111"), before);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn fleet_needs_you_waits_for_a_session_not_listed_yet() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let late = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let mut m = machine(STARTS, true);
            m.sessions = vec![row("s-5555", "55555555", "late", Some("personal"))];
            late.registry().report("mini-1", m, Instant::now());
        });
        let args = json!({"session": "55555555", "what": "Add the key"});
        let r = call_tool(&state, &laptop, "fleet_needs_you", args).await;
        assert_eq!(r["isError"], false, "{r}");
        assert!(flag_of(&state, "s-5555").is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn fleet_needs_you_only_reaches_the_callers_profile() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let args = json!({"session": "s-4444", "what": "Add the key"});
        let r = call_tool(&state, &laptop, "fleet_needs_you", args.clone()).await;
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(flag_of(&state, "s-4444"), None);
        // The laptop doesn't serve `work`.
        let v = rpc(
            &state,
            "work",
            &laptop,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                   "params": {"name": "fleet_needs_you", "arguments": args}}),
        )
        .await;
        assert!(result_text(&v["result"]).contains("doesn't serve"), "{v}");
        assert_eq!(flag_of(&state, "s-4444"), None);
    }

    #[tokio::test]
    async fn tools_list_has_the_fleet_tools() {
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
                "fleet_move",
                "fleet_tag",
                "fleet_needs_you",
                "fleet_answer",
                "fleet_tune",
            ]
        );
        assert_eq!(
            tools[7]["inputSchema"]["required"],
            json!(["session", "dialog", "answers"])
        );
        let what = tools[7]["description"].as_str().unwrap();
        assert!(what.contains("in their words: never your own judgement"));
        assert_eq!(tools[6]["inputSchema"]["required"], json!(["session"]));
        for k in ["session", "what", "blocked", "settled"] {
            assert!(
                tools[6]["inputSchema"]["properties"].get(k).is_some(),
                "{k}"
            );
        }
        assert_eq!(tools[2]["inputSchema"]["required"], json!(["session"]));
        assert_eq!(tools[0]["inputSchema"]["required"], json!(["prompt"]));
        for k in [
            "project",
            "prompt",
            "name",
            "machine",
            "model",
            "folder",
            "automated",
            "started_by",
        ] {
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
        assert!(t.contains("- laptop (this machine): remote, heavy"), "{t}");
        assert!(
            t.contains("- mini-1: remote, heavy, 0 sessions; accepts fleet_start"),
            "{t}"
        );
        assert!(
            t.contains("- mini-2: remote, heavy, 0 sessions; does not accept fleet_start"),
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
            "Started \"fix the flaky test in web\" on mini-1 (session s-new). It shows in ListAgents as \"fix the flaky test in web\", or as \"fix the flaky test in web (mini-1)\" when that name isn't unique there; message it by the name ListAgents prints."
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
    }

    #[tokio::test]
    async fn fleet_start_takes_an_effort() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        let start = |effort: Value| {
            let args =
                json!({"project": "acme/app", "prompt": "go", "model": "sonnet", "effort": effort});
            call(&state, "personal", &laptop, args)
        };
        // Unknown ones are refused before anything is sent, naming those there are.
        for bad in [
            json!("ultra"),
            json!("default"),
            json!("High"),
            json!(""),
            json!(3),
        ] {
            let r = start(bad.clone()).await;
            assert_eq!(r["isError"], true, "{bad}: {r}");
            assert!(
                result_text(&r).contains("low, medium, high, xhigh, max"),
                "{r}"
            );
        }
        // A machine that starts sessions on a model but is too old for efforts isn't picked, and
        // says so when it is named.
        let old = [STARTS, &[capability::MODEL]].concat();
        state
            .registry()
            .report("mini-1", machine(&old, true), Instant::now());
        let r = start(json!("low")).await;
        assert_eq!(r["isError"], true, "{r}");
        let named =
            json!({"project": "acme/app", "prompt": "go", "effort": "low", "machine": "mini-1"});
        let r = call(&state, "personal", &laptop, named).await;
        assert_eq!(r["isError"], true, "{r}");
        assert!(result_text(&r).contains("leave `effort` out"), "{r}");
        assert!(state.registry().take_commands("mini-1").is_empty());
        // One that takes them gets the start, though it is the busier one.
        let new = [old.as_slice(), &[capability::SESSION_MODEL]].concat();
        let mut busier = machine(&new, true);
        busier.sessions = vec![SessionInfo {
            state: crate::fleet::proto::SessionState::Working,
            ..row("s-9999", "99999999", "busy", Some("personal"))
        }];
        state.registry().report("mini-2", busier, Instant::now());
        let (old_task, on_old) = answer(&state, "mini-1");
        let (new_task, on_new) = answer(&state, "mini-2");
        for e in [json!("low"), Value::Null] {
            let r = start(e).await;
            assert_eq!(r["isError"], false, "{r}");
        }
        old_task.abort();
        new_task.abort();
        let [with_effort @ Command::Dispatch { model, effort, .. }] = &on_new.lock().unwrap()[..]
        else {
            panic!("{on_new:?}");
        };
        assert_eq!(model.as_deref(), Some("sonnet"));
        assert_eq!(effort.as_deref(), Some("low"));
        // Also what keeps it from an older machine that a view names.
        assert_eq!(with_effort.capability(), Some(capability::SESSION_MODEL));
        let [Command::Dispatch { effort: None, .. }] = &on_old.lock().unwrap()[..] else {
            panic!("{on_old:?}");
        };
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

    /// Its connection dropped, say: the session may be there, so nobody is to start it again unseen.
    #[tokio::test]
    async fn a_fleet_start_without_an_answer_says_that_the_session_may_be_there() {
        let d = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&d.path().join("fleet.db")).unwrap();
        let settings = Settings {
            stale_after: Duration::from_secs(3600),
            command_wait: Duration::from_millis(50),
            ..Settings::default()
        };
        let state = FleetState::new(auth, settings);
        let laptop = three(&state);
        for automated in [false, true] {
            let args = json!({"project": "acme/app", "prompt": "go", "name": "the docs",
                "automated": automated});
            let r = call(&state, "personal", &laptop, args).await;
            assert_eq!(r["isError"], true);
            let text = result_text(&r);
            assert!(
                text.contains("may have started") && text.contains("\"the docs\""),
                "{text}"
            );
            assert!(!text.contains("didn't start"), "{text}");
            assert_eq!(text.contains("fleet_tag"), automated, "{text}");
        }
    }

    #[tokio::test]
    async fn a_fleet_start_that_fails_counts_toward_the_rate() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        // No machine that takes starts has the project.
        state
            .registry()
            .report("mini-1", machine(NO_STARTS, true), Instant::now());
        let args = json!({"project": "acme/app", "prompt": "go"});
        for _ in 0..peers::STARTS_PER_MINUTE {
            let r = call(&state, "personal", &laptop, args.clone()).await;
            assert!(
                result_text(&r).starts_with("the session didn't start:"),
                "{r}"
            );
        }
        let r = call(&state, "personal", &laptop, args).await;
        assert!(result_text(&r).contains("try again in"), "{r}");
    }

    #[tokio::test]
    async fn fleet_start_takes_a_ninth_running_session() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        let callers = [
            laptop,
            token(&state, Role::Machine, "mini-1"),
            token(&state, Role::Machine, "mini-2"),
        ];
        let (task, _) = answer(&state, "mini-1");
        let mut running = Vec::new();
        // Three from each machine, so that none meets its rate limit.
        for n in 1..=9 {
            let r = call(
                &state,
                "personal",
                &callers[n % callers.len()],
                json!({"project": "acme/app", "prompt": "go", "machine": "mini-1"}),
            )
            .await;
            assert_eq!(r["isError"], false, "start {n}: {r}");
            let id = if n == 1 {
                "s-new".into()
            } else {
                format!("s-new-{n}")
            };
            assert!(result_text(&r).contains(&format!("(session {id})")), "{r}");
            running.push(SessionInfo {
                session_id: id,
                state: SessionState::Working,
                ..SessionInfo::default()
            });
            let mut report = machine(STARTS, true);
            report.sessions = running.clone();
            state.registry().report("mini-1", report, Instant::now());
        }
        task.abort();
    }

    /// Two questions, open as the dialog `t1`.
    fn a_dialog() -> Peek {
        let q = |question: &str, several: bool, labels: [&str; 2]| Question {
            question: question.into(),
            multi_select: several,
            options: labels
                .map(|l| pooltime_plugin::QuestionOption {
                    label: l.into(),
                    ..Default::default()
                })
                .to_vec(),
            ..Question::default()
        };
        Peek {
            transcript: true,
            question: Some(OpenQuestion {
                tool_use_id: "t1".into(),
                questions: vec![
                    q("Which color?", false, ["Red", "Blue"]),
                    q("Which fruits?", true, ["Apple", "Plum"]),
                ],
                at: None,
            }),
            ..Peek::default()
        }
    }

    /// [`with_sessions`], `s-1111` showing `peek` (`None`: it can't be looked at) and its machine
    /// answering an answer with `result`; what it was sent beside peeks.
    fn at_a_dialog(
        state: &Arc<FleetState>,
        caps: &[&str],
        peek: Option<Peek>,
        result: CommandResult,
    ) -> (
        String,
        tokio::task::JoinHandle<()>,
        Arc<std::sync::Mutex<Vec<Command>>>,
    ) {
        let laptop = with_sessions(state);
        let mut m = state.registry().report_of("mini-1").unwrap().clone();
        m.capabilities.extend(caps.iter().map(|c| (*c).into()));
        m.sessions[0].other_ids = vec!["s-0000".into()];
        state.registry().report("mini-1", m, Instant::now());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (state, seen2) = (state.clone(), seen.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = state.registry().take_commands("mini-1");
                for q in cmds {
                    let r = match &q.command {
                        Command::Peek { .. } => CommandResult {
                            ok: peek.is_some(),
                            peek: peek.clone(),
                            ..CommandResult::default()
                        },
                        c => {
                            seen2.lock().unwrap().push(c.clone());
                            result.clone()
                        }
                    };
                    state.complete("mini-1", &q.id, r);
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        (laptop, task, seen)
    }

    const ANSWERS: &[&str] = &[
        capability::PEEK,
        capability::REPLY,
        capability::DIALOG_ANSWERS,
    ];

    fn taken() -> CommandResult {
        CommandResult {
            ok: true,
            ..CommandResult::default()
        }
    }

    #[tokio::test]
    async fn fleet_answer_puts_the_owners_answer_into_the_open_dialog() {
        let color =
            json!({"question": "Which color?", "picked": ["Red"], "note": "not too bright"});
        let fruits =
            json!({"question": "Which fruits?", "picked": ["Apple"], "words": "mango, ripe"});
        for (session, answers, skipped) in [
            ("s-1111", json!([color, fruits]), None),
            ("11111111", json!([color]), Some("Which fruits?")),
            ("watch slack", json!([fruits]), Some("Which color?")),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            let (laptop, task, seen) = at_a_dialog(&state, ANSWERS, Some(a_dialog()), taken());
            let mut args = json!({"session": session, "dialog": "t1", "answers": answers,
                                  "from": "s-2222"});
            if let Some(q) = skipped {
                args["skipped"] = json!([q, q]);
            }
            let r = call_tool(&state, &laptop, "fleet_answer", args).await;
            task.abort();
            assert_eq!(r["isError"], false, "{r}");
            let t = result_text(&r);
            assert!(
                t.starts_with("\"watch slack\" on mini-1 (session s-1111) took"),
                "{t}"
            );
            let left = t.contains("1 of its 2 questions skipped");
            assert_eq!(left, skipped.is_some(), "{t}");
            let want = Command::Answer {
                session_id: "s-1111".into(),
                dialog: "t1".into(),
                answers: serde_json::from_value(answers).unwrap(),
                images: Vec::new(),
                send_id: None,
                tried_ms_ago: None,
                text: None,
                one_text: true,
                shown: None,
            };
            assert_eq!(*seen.lock().unwrap(), [want]);
        }
    }

    /// Known before anything is tried there.
    #[tokio::test]
    async fn fleet_answer_says_when_the_process_of_the_dialog_is_gone() {
        for (dialog, gone) in [("t1", true), ("t0", false)] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            let (laptop, task, seen) = at_a_dialog(&state, ANSWERS, Some(a_dialog()), taken());
            let mut m = state.registry().report_of("mini-1").unwrap().clone();
            m.sessions[0].dialog = Some(dialog.into());
            m.sessions[0].dialog_ended = true;
            state.registry().report("mini-1", m, Instant::now());
            let args = json!({"session": "s-1111", "dialog": "t1", "skipped": ["Which fruits?"],
                "answers": [{"question": "Which color?", "picked": ["Red"]}]});
            let r = call_tool(&state, &laptop, "fleet_answer", args).await;
            task.abort();
            assert_eq!(r["isError"], gone, "{r}");
            assert_eq!(seen.lock().unwrap().is_empty(), gone);
            let t = result_text(&r);
            let said = t.contains("ended with that dialog open") && t.contains("SendMessage");
            assert_eq!(said && t.ends_with("Nothing was sent."), gone, "{t}");
        }
    }

    /// Nothing goes out unless the dialog open there is the one the answer fits, and all of what the
    /// owner said is read.
    #[tokio::test]
    async fn fleet_answer_sends_nothing_that_does_not_fit_the_open_dialog() {
        // A key given as null is left out.
        let with = |more: Value| {
            let mut args = json!({"session": "s-1111", "dialog": "t1", "skipped": ["Which fruits?"],
                                  "answers": [{"question": "Which color?", "picked": ["Red"]}]});
            for (k, v) in more.as_object().unwrap() {
                args[k] = v.clone();
            }
            args.as_object_mut().unwrap().retain(|_, v| !v.is_null());
            args
        };
        let answers = |a: Value| with(json!({"answers": a}));
        let open = || Some(a_dialog());
        let none = Some(Peek {
            transcript: true,
            ..Peek::default()
        });
        // The owner wrote in the session after it was asked.
        let mut past = a_dialog();
        past.last_user_at = Some(9);
        past.question.as_mut().unwrap().at = Some(5);
        // The same questions, asked again.
        let mut again = a_dialog();
        again.question.as_mut().unwrap().tool_use_id = "t2".into();
        let another_profile = with(json!({"session": "s-4444"}));
        for (args, peek, why) in [
            (with(json!({})), none, "no question dialog open now"),
            (with(json!({})), Some(past), "no question dialog open now"),
            (with(json!({})), None, "couldn't look at"),
            (with(json!({})), Some(again), "another dialog is open"),
            (with(json!({"dialog": null})), open(), "needs `dialog`"),
            (with(json!({"dialog": " "})), open(), "needs `dialog`"),
            (with(json!({"dialog": 7})), open(), "needs `dialog`"),
            (with(json!({"from": "s-1111"})), open(), "your own session"),
            (with(json!({"from": "s-0000"})), open(), "your own session"),
            (with(json!({"from": " "})), open(), "`from` must be"),
            (with(json!({"from": 7})), open(), "`from` must be"),
            (another_profile, open(), "no running fleet session"),
            (
                with(json!({"session": "twin"})),
                open(),
                "2 sessions are named",
            ),
            (with(json!({"session": ""})), open(), "needs `session`"),
            // Part of what the owner said, under a name nobody reads.
            (with(json!({"note": "secret"})), open(), "it takes only"),
            (with(json!({"dialog_id": "t1"})), open(), "it takes only"),
            (
                answers(
                    json!([{"question": "Which color?", "picked": ["Red"], "notes": "secret"}]),
                ),
                open(),
                "must be a list",
            ),
            (
                answers(json!([{"question": "Which colour?", "picked": ["Red"]}])),
                open(),
                "names no question",
            ),
            (
                answers(json!([{"question": "Which color?", "picked": ["secret"]}])),
                open(),
                "not one of its",
            ),
            (
                answers(json!([{"question": "Which color?", "picked": ["Red", "Blue"]}])),
                open(),
                "takes one answer",
            ),
            (
                answers(json!([{"question": "Which color?"}])),
                open(),
                "a pick or words",
            ),
            (
                answers(json!([{"question": "Which color?", "words": "\u{200b} \u{2060}"}])),
                open(),
                "a pick or words",
            ),
            (answers(json!([])), open(), "must be a list"),
            (answers(json!("secret")), open(), "must be a list"),
            (
                answers(json!([{"question": "Which color?", "picked": "secret"}])),
                open(),
                "must be a list",
            ),
            // Every question of it is answered, or skipped by name.
            (
                with(json!({"skipped": null})),
                open(),
                "1 of the 2 questions",
            ),
            (with(json!({"skipped": []})), open(), "1 of the 2 questions"),
            (
                with(json!({"skipped": "Which fruits?"})),
                open(),
                "`skipped` must be",
            ),
            (
                with(json!({"skipped": ["secret"]})),
                open(),
                "a skipped question is not one",
            ),
            (
                with(json!({"skipped": ["Which fruits?", "Which color?"]})),
                open(),
                "both answered and skipped",
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            let (laptop, task, seen) = at_a_dialog(&state, ANSWERS, peek, taken());
            let r = call_tool(&state, &laptop, "fleet_answer", args.clone()).await;
            task.abort();
            assert_eq!(r["isError"], true, "{args}: {r}");
            let t = result_text(&r);
            assert!(
                t.contains(why) && t.ends_with("Nothing was sent."),
                "{args}: {t}"
            );
            assert!(!t.contains("secret"), "{t}");
            assert!(!t.contains("Which fruits?"), "how many, not which: {t}");
            assert!(seen.lock().unwrap().is_empty(), "{args}");
        }
    }

    /// The caller reads it unmasked: what it names is found by its masked copy, and its machine gets the
    /// caller's own words, as only that can tell whether the hidden part is the same.
    #[tokio::test]
    async fn fleet_answer_takes_a_dialog_with_a_hidden_part() {
        let own = "Is token=FAKE1 the key?";
        for (question, label, goes) in [
            (own, "Use token=FAKE2", true),
            ("Is token=••• the key?", "Use token=•••", true),
            ("Is token=FAKE1 a key?", "Use token=FAKE2", false),
            (own, "Take token=FAKE2", false),
        ] {
            let mut p = a_dialog();
            let q = &mut p.question.as_mut().unwrap().questions[0];
            q.question = "Is token=••• the key?".into();
            q.options[1].label = "Use token=•••".into();
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            let (laptop, task, seen) = at_a_dialog(&state, ANSWERS, Some(p), taken());
            let args = json!({"session": "s-1111", "dialog": "t1", "skipped": ["Which fruits?"],
                "answers": [{"question": question, "picked": [label]}]});
            let r = call_tool(&state, &laptop, "fleet_answer", args).await;
            task.abort();
            let t = result_text(&r);
            assert_eq!(r["isError"], !goes, "{t}");
            let seen = seen.lock().unwrap();
            if goes {
                let [Command::Answer { answers, .. }] = &seen[..] else {
                    panic!("{seen:?}");
                };
                assert_eq!(answers[0].question, question);
                assert_eq!(answers[0].picked, [label]);
            } else {
                let says = "hidden here: open \"watch slack\" on mini-1 and answer it there";
                assert!(t.contains(says) && seen.is_empty(), "{t}");
            }
        }
    }

    /// What the machine says is what the caller hears, and the answer never becomes a message.
    #[tokio::test]
    async fn fleet_answer_says_what_became_of_the_answer() {
        use crate::fleet::proto::{
            ANSWERED_FIRST, ANSWER_UNSURE, BAD_ANSWER, MOVED_ON, NO_HOOK, STOPPED_FOR_MOVE,
        };
        let bad = format!("{BAD_ANSWER}: secret");
        let old = &ANSWERS[..2];
        let there = "open \"watch slack\" on mini-1 and answer it there";
        for (caps, error, says, nothing_sent) in [
            (ANSWERS, NO_HOOK, there, true),
            (old, "", there, true),
            (ANSWERS, MOVED_ON, "is not open there any more", true),
            (ANSWERS, &bad, "could not fit the answers", true),
            (
                ANSWERS,
                STOPPED_FOR_MOVE,
                "while it moves to another machine",
                true,
            ),
            (ANSWERS, ANSWERED_FIRST, "was answered already", false),
            (ANSWERS, ANSWER_UNSURE, "Not sure whether", false),
            // Such as an agent that stopped midway, or an older one during a move.
            (ANSWERS, "secret", "Not sure whether", false),
            (
                ANSWERS,
                "the session is stopped while it moves to secret; reply once it runs there",
                "Not sure whether",
                false,
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            let result = CommandResult::err(error);
            let (laptop, task, seen) = at_a_dialog(&state, caps, Some(a_dialog()), result);
            let args = json!({"session": "s-1111", "dialog": "t1", "skipped": ["Which fruits?"],
                              "answers": [{"question": "Which color?", "picked": ["Red"]}]});
            let r = call_tool(&state, &laptop, "fleet_answer", args).await;
            task.abort();
            assert_eq!(r["isError"], true, "{error}: {r}");
            let t = result_text(&r);
            assert!(t.contains(says) && !t.contains("secret"), "{error}: {t}");
            assert_eq!(
                t.ends_with("Nothing was sent."),
                nothing_sent,
                "{error}: {t}"
            );
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), usize::from(caps.len() == ANSWERS.len()), "once");
            assert!(seen.iter().all(|c| matches!(c, Command::Answer { .. })));
        }
    }

    /// Why nothing took it: a dialog of several questions could take no text either.
    #[tokio::test]
    async fn fleet_answer_says_why_no_dialog_takes_it() {
        for several in [true, false] {
            let mut p = a_dialog();
            let asked = &mut p.question.as_mut().unwrap().questions;
            asked.truncate(if several { 2 } else { 1 });
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            let no = CommandResult::err(crate::fleet::proto::NO_HOOK);
            let (laptop, task, _) = at_a_dialog(&state, ANSWERS, Some(p), no);
            let mut args = json!({"session": "s-1111", "dialog": "t1",
                "answers": [{"question": "Which color?", "picked": ["Red"]}]});
            if several {
                args["skipped"] = json!(["Which fruits?"]);
            }
            let r = call_tool(&state, &laptop, "fleet_answer", args).await;
            task.abort();
            let t = result_text(&r);
            assert_eq!(t.contains("rest of its 2 questions"), several, "{t}");
            assert_eq!(t.contains("try again in a minute"), several, "{t}");
            assert!(t.contains("open \"watch slack\" on mini-1"), "{t}");
            assert!(t.ends_with("Nothing was sent."), "{t}");
        }
    }

    #[tokio::test]
    async fn removed_tools_say_what_to_use_instead() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = three(&state);
        for tool in ["fleet_fetch", "fleet_show_app", "fleet_action_status"] {
            let r = call_tool(&state, &laptop, tool, json!({"machine": "mini-1"})).await;
            assert_eq!(r["isError"], true, "{tool}: {r}");
            let t = result_text(&r);
            assert!(t.starts_with(&format!("{tool} was removed")), "{t}");
            assert!(t.contains("pooltime ssh setup"), "{t}");
        }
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
        assert_eq!(mv["inputSchema"]["required"], json!(["session"]));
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
            &[
                capability::STOP,
                capability::REMOVE,
                capability::MOVE,
                capability::MOVE_CHECK,
                capability::MOVE_TREE,
                capability::MOVE_GIT_SSH,
                capability::MOVE_RESUMED,
            ],
        ]
        .concat();
        let mut m1 = machine(&caps, true);
        let mut s = row("s-1111", "11111111", "watch slack", Some("personal"));
        s.cwd = "/Users/me/git/app".into();
        // It was cleared since it started: its $CLAUDE_CODE_SESSION_ID is another one.
        s.other_ids = vec!["s-now".into()];
        // Tuned: mini-2's pooltime doesn't know that yet.
        s.model_info = Some(ModelInfo {
            tuned: Some(crate::fleet::proto::Tuned {
                model: Some("sonnet".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        m1.sessions = vec![s];
        m1.cc_version = Some(version.clone());
        let mut m2 = machine(&caps, true);
        m2.cc_version = Some(version.clone());
        // mini-3 runs a pooltime from before move v2.
        let mut m3 = machine(
            &[
                STARTS,
                &[capability::STOP, capability::REMOVE, capability::MOVE],
            ]
            .concat(),
            true,
        );
        m3.cc_version = Some(version);
        {
            let mut reg = state.registry();
            reg.report("mini-1", m1.clone(), Instant::now());
            reg.report("mini-2", m2.clone(), Instant::now());
            reg.report("mini-3", m3, Instant::now());
        }
        // To a machine too old to move with: refused, naming it (an error when moving; a
        // check answers its blocking finding).
        for check in [false, true] {
            let r = move_call(
                &state,
                &laptop,
                json!({"to": "mini-3", "session": "s-1111", "check": check}),
            )
            .await;
            assert_eq!(r["isError"], !check, "{r}");
            assert!(
                result_text(&r).contains("mini-3 needs a newer pooltime (update the fleet)"),
                "{r}"
            );
        }
        // From a machine that can't tell which conversation a session runs: refused too, as it
        // may send an old one. The other way round is fine: any target takes the pack.
        let all = m1.capabilities.clone();
        m1.capabilities.retain(|c| c != capability::MOVE_RESUMED);
        state
            .registry()
            .report("mini-1", m1.clone(), Instant::now());
        let r = move_call(&state, &laptop, json!({"to": "mini-2", "session": "s-now"})).await;
        assert_eq!(r["isError"], true, "{r}");
        assert!(
            result_text(&r).contains("mini-1 needs a newer pooltime (update the fleet)"),
            "{r}"
        );
        m1.capabilities = all;
        m2.capabilities.retain(|c| c != capability::MOVE_RESUMED);
        state
            .registry()
            .report("mini-1", m1.clone(), Instant::now());
        state
            .registry()
            .report("mini-2", m2.clone(), Instant::now());
        // Both minis answer the survey and the check (nothing blocks), so the move starts.
        {
            use crate::fleet::proto::{Command, CommandResult, MoveSurvey};
            answer_commands(&state, "mini-1", |c| match c {
                Command::MoveSurvey { .. } => CommandResult {
                    ok: true,
                    move_survey: Some(MoveSurvey::default()),
                    ..Default::default()
                },
                _ => CommandResult {
                    ok: true,
                    ..Default::default()
                },
            });
            answer_commands(&state, "mini-2", |_| CommandResult {
                ok: true,
                move_check: Some(vec![]),
                ..Default::default()
            });
        }
        let mut able = m2.clone();
        able.capabilities.push(capability::TUNE.into());
        state.registry().report("mini-2", able, Instant::now());
        let dry = json!({"to": "mini-2", "session": "s-now", "check": true});
        let r = move_call(&state, &laptop, dry.clone()).await;
        assert!(!result_text(&r).contains("fleet_tune"), "{r}");
        state.registry().report("mini-2", m2, Instant::now());
        // Nor of a tune that went unanswered: it is over already.
        let mut over = m1.clone();
        let info = over.sessions[0].model_info.as_mut().unwrap();
        info.tuned.as_mut().unwrap().failed = Some(1);
        state.registry().report("mini-1", over, Instant::now());
        let r = move_call(&state, &laptop, dry).await;
        assert!(result_text(&r).contains("can move"), "{r}");
        assert!(!result_text(&r).contains("fleet_tune"), "{r}");
        state.registry().report("mini-1", m1, Instant::now());
        let r = move_call(&state, &laptop, json!({"to": "mini-2", "session": "s-now"})).await;
        assert_eq!(r["isError"], false, "{r}");
        let moved: Vec<String> = state
            .moves()
            .by_session("s-1111")
            .iter()
            .map(|m| m.session_id.clone())
            .collect();
        // (Its three dry runs above, and this one.)
        assert_eq!(moved.len(), 4, "the move goes by the session's first id");
        let t = result_text(&r);
        assert!(
            t.starts_with("Moving \"watch slack\" from mini-1 to mini-2 (move m"),
            "{t}"
        );
        assert!(
            t.contains(
                " The check noted: fleet_tune's choice for it (sonnet) ends with the move: \
                 mini-2's pooltime is too old for it. "
            ),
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

    /// Answer every command queued for `machine` with `answer`, until the test ends.
    fn answer_commands(
        state: &Arc<FleetState>,
        machine: &str,
        answer: impl Fn(&crate::fleet::proto::Command) -> crate::fleet::proto::CommandResult
            + Send
            + 'static,
    ) {
        let (st, m) = (state.clone(), machine.to_owned());
        tokio::spawn(async move {
            loop {
                let cmds = st.registry().take_commands(&m);
                for q in cmds {
                    let r = answer(&q.command);
                    st.registry().complete(&m, &q.id, r, Instant::now());
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        });
    }

    #[tokio::test]
    async fn a_move_from_inside_hears_of_a_blocking_check_before_it_winds_down() {
        use crate::fleet::proto::{CheckFinding, CheckKind, Command, CommandResult, MoveSurvey};
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let laptop = with_sessions(&state);
        let (a, b, c) = crate::fleet::claude::rewind::TESTED_FROM;
        let version = format!("{a}.{b}.{c}");
        let caps = [
            STARTS,
            &[
                capability::STOP,
                capability::REMOVE,
                capability::MOVE,
                capability::MOVE_CHECK,
                capability::MOVE_TREE,
                capability::MOVE_GIT_SSH,
                capability::MOVE_RESUMED,
            ],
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
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let st = started.clone();
        answer_commands(&state, "mini-1", move |c| match c {
            Command::MoveSurvey { .. } => CommandResult {
                ok: true,
                move_survey: Some(MoveSurvey::default()),
                ..Default::default()
            },
            _ => {
                st.store(true, std::sync::atomic::Ordering::SeqCst);
                CommandResult {
                    ok: true,
                    ..Default::default()
                }
            }
        });
        answer_commands(&state, "mini-2", |_| CommandResult {
            ok: true,
            move_check: Some(vec![CheckFinding::block(
                CheckKind::Disk,
                "mini-2 has 1.0 GiB free",
            )]),
            ..Default::default()
        });
        let r = move_call(
            &state,
            &laptop,
            json!({"to": "mini-2", "session": "s-1111"}),
        )
        .await;
        assert_eq!(r["isError"], true, "{r}");
        let t = result_text(&r);
        assert!(
            t.contains("can't move \"watch slack\" from mini-1 to mini-2"),
            "{t}"
        );
        assert!(t.contains("mini-2 has 1.0 GiB free"), "{t}");
        assert!(!t.contains("winds down"), "{t}");
        assert!(
            !started.load(std::sync::atomic::Ordering::SeqCst),
            "the source was never told to start"
        );
    }

    #[tokio::test]
    async fn a_check_whose_caller_goes_away_or_gives_up_is_aborted() {
        use crate::fleet::proto::MoveStep;
        use crate::fleet::server::moves::MoveEvent;
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let _laptop = with_sessions(&state);
        let (a, b, c) = crate::fleet::claude::rewind::TESTED_FROM;
        let version = format!("{a}.{b}.{c}");
        let caps = [
            STARTS,
            &[
                capability::MOVE,
                capability::MOVE_CHECK,
                capability::MOVE_TREE,
                capability::MOVE_GIT_SSH,
                capability::MOVE_RESUMED,
            ],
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
        // Nobody answers: the check runs until its caller goes away.
        let (id, _) =
            super::super::moves::start_move(&state, "s-1111", "mini-2", false, false, None)
                .unwrap_or_else(|e| panic!("{}", e.1));
        let waited =
            tokio::time::timeout(std::time::Duration::from_millis(200), state.wait_check(&id))
                .await;
        assert!(waited.is_err(), "still checking");
        let rec = state.moves().get(&id).cloned().unwrap();
        assert_eq!(
            rec.state,
            MoveStep::Aborted,
            "dropped while checking: aborted"
        );
        // Its next tick sends no start.
        state.registry().take_commands("mini-1");
        state.move_event(&id, crate::fleet::server::moves::MoveEvent::Tick);
        assert!(state.registry().take_commands("mini-1").is_empty());

        // A wait that gives up says so, and aborts it too.
        let (id, _) =
            super::super::moves::start_move(&state, "s-1111", "mini-2", false, false, None)
                .unwrap_or_else(|e| panic!("{}", e.1));
        let Err(e) = state
            .wait_check_within(&id, std::time::Duration::from_millis(200))
            .await
        else {
            panic!("given up")
        };
        assert!(e.contains("did not end within"), "{e}");
        assert_eq!(state.moves().get(&id).unwrap().state, MoveStep::Aborted);

        // A check that passed: dropping its guard is too late, the move goes on.
        let (id, _) =
            super::super::moves::start_move(&state, "s-1111", "mini-2", false, false, None)
                .unwrap_or_else(|e| panic!("{}", e.1));
        let ev = |state: &Arc<FleetState>, ev| {
            state.move_event(&id, ev).unwrap();
        };
        ev(
            &state,
            MoveEvent::Surveyed(Ok(crate::fleet::proto::MoveSurvey::default())),
        );
        ev(&state, MoveEvent::Checked(Ok(vec![])));
        let Ok((rec, guard)) = state.wait_check(&id).await else {
            panic!("passed")
        };
        assert_eq!(rec.state, MoveStep::Requested);
        drop(guard);
        assert_eq!(state.moves().get(&id).unwrap().state, MoveStep::Requested);
        state.move_event(&id, MoveEvent::AbortRequested);
    }

    #[tokio::test]
    async fn a_silent_check_ends_by_its_deadline_without_anyone_waiting() {
        use crate::fleet::proto::MoveStep;
        use crate::fleet::server::moves::{MoveEvent, CHECK_TIMEOUT};
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let _laptop = with_sessions(&state);
        let (a, b, c) = crate::fleet::claude::rewind::TESTED_FROM;
        let version = format!("{a}.{b}.{c}");
        let caps = [
            STARTS,
            &[
                capability::MOVE,
                capability::MOVE_CHECK,
                capability::MOVE_TREE,
                capability::MOVE_GIT_SSH,
                capability::MOVE_RESUMED,
            ],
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
        // The usual 30 s tick: only the checks' own tick can end it in time.
        assert!(state.settings.move_timing.tick >= std::time::Duration::from_secs(30));
        state.start_move_ticks();
        let (id, _) =
            super::super::moves::start_move(&state, "s-1111", "mini-2", false, false, None)
                .unwrap_or_else(|e| panic!("{}", e.1));
        // The source went unanswered long ago, the target asked past its deadline.
        {
            let mut store = state.moves();
            let mut r = store.get(&id).cloned().unwrap();
            let long_ago = std::time::SystemTime::now() - CHECK_TIMEOUT * 2;
            r.created_at = long_ago;
            r.survey_source = false;
            r.check_asked_at = Some(long_ago);
            store.put(r).unwrap();
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let rec = state.moves().get(&id).cloned().unwrap();
            if rec.state != MoveStep::Checking {
                assert_eq!(rec.not_checked, ["mini-2"], "{rec:?}");
                assert_eq!(rec.state, MoveStep::Requested, "a real move goes on");
                break;
            }
            assert!(Instant::now() < deadline, "still checking: {rec:?}");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        state.move_event(&id, MoveEvent::AbortRequested);
    }

    #[test]
    fn a_dry_run_says_what_it_found_and_that_nothing_moved() {
        use crate::fleet::proto::{CheckFinding, CheckKind, MoveStep};
        let mut rec = crate::fleet::server::moves::MoveRecord::new(
            "m0123456789abcdef".into(),
            "s1".into(),
            "laptop".into(),
            "mini-1".into(),
            false,
            "fix".into(),
            None,
            None,
            None,
            std::time::SystemTime::now(),
        );
        rec.state = MoveStep::Done;
        rec.findings = vec![CheckFinding::note(
            CheckKind::Destination,
            "a new worktree .claude/worktrees/fix",
        )];
        assert_eq!(
            check_text("\"fix\"", &rec),
            "\"fix\" can move from laptop to mini-1.\n- note: a new worktree \
             .claude/worktrees/fix\nNothing was moved."
        );
        rec.state = MoveStep::Failed;
        rec.findings.push(CheckFinding::block(
            CheckKind::Disk,
            "mini-1 has 1.0 GiB free",
        ));
        let t = check_text("\"fix\"", &rec);
        assert!(
            t.starts_with("\"fix\" can't move from laptop to mini-1 now."),
            "{t}"
        );
        assert!(t.contains("\n- blocks: mini-1 has 1.0 GiB free"), "{t}");
        // A machine that never answered: its error is the reason.
        rec.findings.clear();
        rec.error = Some("machine mini-1 did not answer the move's check within 60 s".into());
        let t = check_text("\"fix\"", &rec);
        assert!(t.contains("- blocks: machine mini-1 did not answer"), "{t}");
    }
}
