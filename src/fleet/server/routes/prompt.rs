//! `/fleet/v1/sessions/{id}/prompt`: a session's permission prompts for the owner's views, and their
//! Allow or Deny for one. Nothing of them is logged here, and only their kinds are counted
//! ([`crate::fleet::prompt_kind`]).
//!
//! Only a view's own token gets in: no machine's, which its sessions could use, and none that this
//! process made for its plugins. There is no tool for sessions, so that no session, an assistant's
//! included, allows what another one asks. A machine may only ask which of its own prompts are listed
//! here ([`listed`]).

use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};

use super::{authorize, json_body, ApiError, Shared};
use crate::fleet::prompt::MAX_WORDS;
use crate::fleet::proto::{
    Command, CommandResult, PermissionPrompt, PromptCounted, PromptCounts, PromptsListed,
    ANSWERED_FIRST, ANSWER_UNSURE, BAD_ANSWER, MOVED_ON, NO_HOOK, STOPPED_FOR_MOVE,
};
use crate::fleet::server::auth::{Principal, Role};
use crate::fleet::server::registry::EnqueueError;
use crate::fleet::server::CallError;

/// The owner's own view, or refused.
fn owner(state: &Shared, headers: &HeaderMap) -> Result<Principal, ApiError> {
    let p = authorize(state, headers, Role::View)?;
    if p.is_internal() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "a permission prompt is only for its owner's own views",
        ));
    }
    Ok(p)
}

/// `GET /fleet/v1/prompts`: which prompts of the asking machine the owner's views are shown now. It
/// goes on hiding a prompt from its session only while that is so.
pub(super) async fn listed(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<PromptsListed>, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let sessions = state.snapshot().sessions.into_iter();
    let ids = sessions
        .filter(|s| s.machine == p.name)
        .flat_map(|s| s.info.prompt_hooks)
        .collect();
    Ok(Json(PromptsListed { ids }))
}

/// `POST /fleet/v1/prompts/counted`: count a prompt of one of the asking machine's own sessions.
pub(super) async fn counted(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<StatusCode, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let shape = r#"{"session_id": "…", "kind": {"tool": "Bash"}}"#;
    let c: PromptCounted = json_body(&body, shape)?;
    if !c.kind.well_formed() {
        let said = "that is no kind of prompt as pooltime counts them";
        return Err(ApiError::new(StatusCode::BAD_REQUEST, said));
    }
    let mut sessions = state.snapshot().sessions.into_iter();
    let its = sessions.find(|s| s.machine == p.name && s.info.is(&c.session_id));
    let project = its.map(|s| s.info.project).filter(|p| !p.is_empty());
    let Some(project) = project else {
        let said = "no session of this machine in a known project";
        return Err(ApiError::new(StatusCode::NOT_FOUND, said));
    };
    if let Some(store) = &state.prompt_counts {
        let now = crate::util::now_ms();
        store
            .count(&project, &c.kind, c.allowed, now)
            .map_err(kept)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /fleet/v1/prompts/counts`: what was counted.
pub(super) async fn counts(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<PromptCounts>, ApiError> {
    owner(&state, &headers)?;
    let counts = match &state.prompt_counts {
        Some(store) => store.all(crate::util::now_ms()).map_err(kept)?,
        None => Vec::new(),
    };
    Ok(Json(PromptCounts { counts }))
}

fn kept(e: anyhow::Error) -> ApiError {
    tracing::warn!(error = %format!("{e:#}"), "counts of permission prompts");
    let said = "the counts of permission prompts can't be read or written";
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, said)
}

#[derive(Serialize)]
pub(super) struct PromptList {
    /// The oldest first.
    prompts: Vec<PermissionPrompt>,
}

/// `GET`: what the session's prompts ask that take an answer from here.
pub(super) async fn list(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Result<Json<PromptList>, ApiError> {
    owner(&state, &headers)?;
    let r = call(&state, &session_id, |session_id| Command::Prompts {
        session_id,
    })
    .await?;
    match r.prompts.filter(|_| r.ok) {
        Some(prompts) => Ok(Json(PromptList { prompts })),
        None => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the session's machine could not say what it asks",
        )),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    /// This once.
    Allow,
    Deny,
}

/// The first three are needed and nothing else is taken: a view that wants more (a rule, a changed
/// command) must not be heard as one that wants just this.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptAnswer {
    /// [`PermissionPrompt::id`] and [`PermissionPrompt::digest`], as the owner was shown it.
    id: String,
    digest: String,
    decision: Decision,
    /// For Claude, with a Deny.
    #[serde(default)]
    words: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Answered {
    ok: bool,
}

/// `POST`: the owner's Allow or Deny for exactly that prompt.
pub(super) async fn answer(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<Answered>, ApiError> {
    let p = owner(&state, &headers)?;
    let shape = r#"{"id": "…", "digest": "…", "decision": "allow"} (or "deny")"#;
    let req: PromptAnswer = json_body(&body, shape)?;
    let allow = req.decision == Decision::Allow;
    let words = req.words.map(|w| w.trim().to_owned());
    let words = words.filter(|w| !w.is_empty());
    if let Some(w) = &words {
        if allow || w.chars().count() > MAX_WORDS {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("words go with a deny, {MAX_WORDS} characters at most"),
            ));
        }
    }
    let r = call(&state, &session_id, |session_id| Command::AnswerPrompt {
        session_id,
        prompt: req.id,
        digest: req.digest,
        allow,
        words,
    })
    .await;
    let done = r.and_then(|r| outcome(&r));
    let said = done.as_ref().map_or_else(ApiError::message, |()| "ok");
    tracing::info!(
        session = %session_id, view = %p.name, allow, outcome = said,
        "answer to a permission prompt"
    );
    done.map(|()| Json(Answered { ok: true }))
}

/// Ask the machine that has the session.
async fn call(
    state: &Shared,
    session_id: &str,
    command: impl FnOnce(String) -> Command,
) -> Result<CommandResult, ApiError> {
    let holder = (state.snapshot().sessions.into_iter()).find(|s| s.info.session_id == session_id);
    let Some(machine) = holder.map(|s| s.machine) else {
        let (reg, now) = (state.registry(), Instant::now());
        let e = super::no_holder(&reg, session_id, now);
        return Err(match reg.offline_holder(session_id, now) {
            Some(_) => e.coded("offline"),
            None => e,
        });
    };
    let wait = state.settings.command_wait;
    let sent = state.call(&machine, command(session_id.to_owned()), wait);
    sent.await.map_err(|e| {
        match e {
        CallError::Enqueue(EnqueueError::Offline(_)) => {
            ApiError::new(StatusCode::CONFLICT, "the session's machine is offline").coded("offline")
        }
        CallError::Enqueue(EnqueueError::Unsupported(_)) => ApiError::new(
            StatusCode::CONFLICT,
            "the session's machine takes no answers to permission prompts: it is turned off there, \
             or its pooltime is too old",
        )
        .coded("unsupported"),
        CallError::Timeout => ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "the machine did not answer: look at the session before you answer again",
        )
        .coded("unsure"),
    }
    })
}

/// What became of an answer. Fixed words: the agent's own are not passed on.
fn outcome(r: &CommandResult) -> Result<(), ApiError> {
    if r.ok {
        return Ok(());
    }
    let conflict = |said: &str, code| ApiError::new(StatusCode::CONFLICT, said).coded(code);
    Err(match r.error.as_deref().unwrap_or_default() {
        MOVED_ON => conflict(
            "that prompt can't be answered from here any more: nothing was sent",
            "moved_on",
        ),
        ANSWERED_FIRST => conflict(
            "that prompt was answered already: your answer was not used",
            "answered_first",
        ),
        NO_HOOK => conflict(
            "that prompt can't be answered from here any more: answer it in the session",
            "no_hook",
        ),
        STOPPED_FOR_MOVE => conflict(
            "the session is stopped while it moves to another machine",
            "moving",
        ),
        ANSWER_UNSURE => ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "the session did not show that it took the answer: look there before you answer again",
        )
        .coded("unsure"),
        e if e.starts_with(BAD_ANSWER) => conflict(
            "not all of that prompt can be shown here, so it can't be allowed from here: open the \
             session",
            "not_whole",
        ),
        _ => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the session did not take the answer",
        ),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::Request;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::*;
    use crate::fleet::proto::{
        capability, MachineReport, PromptField, SessionInfo, PROTOCOL_VERSION, VERSION_HEADER,
    };
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, JOIN_TTL};
    use crate::fleet::server::{FleetState, Settings};

    const AT: &str = "/fleet/v1/sessions/s1/prompt";

    fn token(state: &FleetState, role: Role, name: &str) -> String {
        let url = "https://fleet.example";
        let auth = &state.auth;
        let code = auth.create_join_code(role, name, JOIN_TTL, url, CodeTrust::System);
        let code = JoinCode::decode(&code.unwrap()).unwrap().code;
        auth.redeem(&code).unwrap().0
    }

    fn prompt() -> PermissionPrompt {
        PermissionPrompt {
            id: "p1".into(),
            digest: "d1".into(),
            tool: "Bash".into(),
            input: vec![PromptField {
                name: "command".into(),
                text: "git push".into(),
                length: 8,
                lines: 1,
                ..PromptField::default()
            }],
            allowable: true,
            ..PermissionPrompt::default()
        }
    }

    /// A server with `s1` on `mini`, whose agent has `caps` and answers with `result`: what it was
    /// asked to do.
    struct Fleet {
        state: Arc<FleetState>,
        seen: Arc<Mutex<Vec<Command>>>,
        mini: String,
        agent: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
    }

    impl Drop for Fleet {
        fn drop(&mut self) {
            self.agent.abort();
        }
    }

    fn fleet(caps: &[&str], result: CommandResult) -> Fleet {
        fleet_that_waits(Duration::from_secs(3600), caps, result)
    }

    /// The same, whose machines count as offline `stale_after` their last word.
    fn fleet_that_waits(stale_after: Duration, caps: &[&str], result: CommandResult) -> Fleet {
        let dir = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let settings = Settings {
            stale_after,
            fleet_db: Some(dir.path().join("fleet.db")),
            ..Settings::default()
        };
        let state = FleetState::new(auth, settings);
        let mini = token(&state, Role::Machine, "mini");
        for (name, id, prompt) in [("mini", "s1", "p1"), ("other", "s2", "p2")] {
            let session = SessionInfo {
                session_id: id.into(),
                prompt_hooks: vec![prompt.into()],
                project: "acme/shop".into(),
                ..SessionInfo::default()
            };
            let report = MachineReport {
                machine: name.into(),
                capabilities: caps.iter().map(|c| (*c).into()).collect(),
                sessions: vec![session],
                ..MachineReport::default()
            };
            state.registry().report(name, report, Instant::now());
        }
        let seen: Arc<Mutex<Vec<Command>>> = Arc::default();
        let agent = tokio::spawn({
            let (state, seen) = (state.clone(), seen.clone());
            async move {
                loop {
                    let cmds = state.registry().take_commands("mini");
                    for q in cmds {
                        seen.lock().unwrap().push(q.command);
                        state.complete("mini", &q.id, result.clone());
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        });
        Fleet {
            state,
            seen,
            mini,
            agent,
            _dir: dir,
        }
    }

    impl Fleet {
        async fn ask(&self, uri: &str, token: &str, body: Option<Value>) -> (u16, Value) {
            let method = if body.is_some() { "POST" } else { "GET" };
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
                .unwrap();
            let router = crate::fleet::server::router(self.state.clone());
            let resp = router.oneshot(req).await.unwrap();
            let status = resp.status().as_u16();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await;
            let v = serde_json::from_slice(&bytes.unwrap()).unwrap_or_default();
            (status, v)
        }

        fn seen(&self) -> Vec<Command> {
            self.seen.lock().unwrap().clone()
        }
    }

    fn yes() -> Value {
        json!({"id": "p1", "digest": "d1", "decision": "allow"})
    }

    fn ok() -> CommandResult {
        CommandResult {
            ok: true,
            prompts: Some(vec![prompt()]),
            ..CommandResult::default()
        }
    }

    const ABLE: &[&str] = &[capability::PROMPT_ANSWERS];

    #[tokio::test]
    async fn a_view_reads_a_prompt_and_answers_exactly_that() {
        let f = fleet(ABLE, ok());
        for role in [Role::View, Role::Admin] {
            let view = token(&f.state, role, role.as_str());
            let (status, v) = f.ask(AT, &view, None).await;
            assert_eq!(status, 200);
            let want = json!([{"id": "p1", "digest": "d1", "tool": "Bash",
                "input": [{"name": "command", "type": "string", "text": "git push",
                    "length": 8, "lines": 1}], "cwd": "", "asked_at": 0,
                "allowable": true}]);
            assert_eq!(v["prompts"], want);
            for allow in [true, false] {
                f.seen.lock().unwrap().clear();
                let mut body = yes();
                body["decision"] = json!(if allow { "allow" } else { "deny" });
                assert_eq!(
                    f.ask(AT, &view, Some(body)).await,
                    (200, json!({"ok": true}))
                );
                let want = Command::AnswerPrompt {
                    session_id: "s1".into(),
                    prompt: "p1".into(),
                    digest: "d1".into(),
                    allow,
                    words: None,
                };
                assert_eq!(f.seen(), [want]);
            }
        }
        let snap = f.state.snapshot();
        assert!(snap
            .server_capabilities
            .iter()
            .any(|c| c == "prompt_answers_2"));
    }

    #[tokio::test]
    async fn words_go_with_a_no_alone() {
        let f = fleet(ABLE, ok());
        let view = token(&f.state, Role::View, "phone");
        let long = "é".repeat(MAX_WORDS);
        for (decision, words, status, sent) in [
            ("deny", json!(" not on main\n"), 200, Some("not on main")),
            ("deny", json!(long), 200, Some(long.as_str())),
            ("deny", json!(" "), 200, None),
            ("deny", Value::Null, 200, None),
            ("allow", Value::Null, 200, None),
            ("allow", json!(""), 200, None),
            ("allow", json!("but not on main"), 400, None),
            ("deny", json!(format!("{long}e")), 400, None),
            ("deny", json!(["no"]), 400, None),
        ] {
            f.seen.lock().unwrap().clear();
            let mut body = yes();
            body["decision"] = json!(decision);
            body["words"] = words;
            let got = f.ask(AT, &view, Some(body)).await.0;
            assert_eq!(got, status, "{decision}");
            let seen = f.seen();
            let heard = seen.iter().map(|c| match c {
                Command::AnswerPrompt { words, .. } => words.as_deref(),
                c => panic!("{c:?}"),
            });
            let want: Vec<_> = (status == 200).then_some(sent).into_iter().collect();
            assert_eq!(heard.collect::<Vec<_>>(), want);
        }
    }

    /// Sessions can use their machine's token, and a plugin acts for whoever writes to it.
    #[tokio::test]
    async fn no_machine_and_no_plugin_reads_or_answers_a_prompt() {
        let f = fleet(ABLE, ok());
        let plugin = f
            .state
            .auth
            .issue_internal("plugins:x", Role::View)
            .unwrap();
        for (who, token, want) in [
            ("its machine", f.mini.as_str(), 403),
            ("a plugin", plugin.as_str(), 403),
            ("nobody", "ptf_no", 401),
        ] {
            assert_eq!(f.ask(AT, token, None).await.0, want, "{who} reads");
            assert_eq!(f.ask(AT, token, Some(yes())).await.0, want, "{who} answers");
        }
        // Nor through what a view does with a session otherwise.
        let view = token(&f.state, Role::View, "phone");
        for action in ["answer_prompt", "prompts"] {
            let uri = format!("/fleet/v1/sessions/s1/{action}");
            assert!(f.ask(&uri, &view, Some(yes())).await.0 >= 400, "{action}");
        }
        assert_eq!(f.seen(), [], "nothing went to the machine");
    }

    /// Every tool a session has here, and none is about a prompt.
    #[tokio::test]
    async fn sessions_have_no_tool_for_it() {
        let f = fleet(ABLE, ok());
        let ask = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
        let (_, v) = f
            .ask("/fleet/v1/fleet-mcp/personal", &f.mini, Some(ask))
            .await;
        let tools = v["result"]["tools"].as_array().expect("its tools");
        assert!(!tools.is_empty());
        for t in tools {
            let all = t.to_string().to_lowercase();
            assert!(!all.contains("permission prompt"), "{}", t["name"]);
            assert!(!all.contains("\"decision\""), "{}", t["name"]);
        }
        for name in ["fleet_prompt", "fleet_allow", "fleet_answer_prompt"] {
            let args = json!({"session": "s1", "id": "p1", "digest": "d1", "decision": "allow"});
            let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": name, "arguments": args}});
            f.ask("/fleet/v1/fleet-mcp/personal", &f.mini, Some(call))
                .await;
        }
        assert_eq!(f.seen(), []);
    }

    #[tokio::test]
    async fn an_answer_that_says_more_or_less_is_none() {
        let f = fleet(ABLE, ok());
        let view = token(&f.state, Role::View, "phone");
        for (k, v) in [
            ("decision", json!("always")),
            ("decision", json!(true)),
            ("decision", Value::Null),
            ("digest", Value::Null),
            ("id", json!(1)),
            ("always", json!(true)),
            ("input", json!({"command": "rm -rf x"})),
        ] {
            let mut body = yes();
            body[k] = v;
            assert_eq!(f.ask(AT, &view, Some(body)).await.0, 400, "{k}");
        }
        for k in ["id", "digest", "decision"] {
            let mut body = yes();
            body.as_object_mut().unwrap().remove(k);
            assert_eq!(f.ask(AT, &view, Some(body)).await.0, 400, "no {k}");
        }
        assert_eq!(f.seen(), []);
        let gone = "/fleet/v1/sessions/s9/prompt";
        let (status, v) = f.ask(gone, &view, Some(yes())).await;
        assert_eq!((status, v.get("code")), (404, None));
    }

    #[tokio::test]
    async fn a_refusal_says_what_became_of_the_answer() {
        for (error, status, code) in [
            (MOVED_ON, 409, "moved_on"),
            (ANSWERED_FIRST, 409, "answered_first"),
            (NO_HOOK, 409, "no_hook"),
            (STOPPED_FOR_MOVE, 409, "moving"),
            (ANSWER_UNSURE, 504, "unsure"),
            ("the answer does not fit the dialog: x", 409, "not_whole"),
        ] {
            let f = fleet(ABLE, CommandResult::err(error));
            let view = token(&f.state, Role::View, "phone");
            let (got, v) = f.ask(AT, &view, Some(yes())).await;
            assert_eq!((got, &v["code"]), (status, &json!(code)), "{error}");
        }
        // The agent's own words go nowhere.
        let f = fleet(ABLE, CommandResult::err("git push went wrong"));
        let view = token(&f.state, Role::View, "phone");
        let (got, v) = f.ask(AT, &view, Some(yes())).await;
        assert!(got == 502 && !v.to_string().contains("git push"), "{v}");
        assert_eq!(f.ask(AT, &view, None).await.0, 502);
        // One that is too old, or where it is off.
        let f = fleet(&[capability::REPLY], ok());
        let view = token(&f.state, Role::View, "phone");
        let (got, v) = f.ask(AT, &view, Some(yes())).await;
        assert_eq!((got, &v["code"]), (409, &json!("unsupported")));
        assert_eq!(f.seen(), []);
    }

    #[tokio::test]
    async fn a_machine_that_is_away_was_sent_nothing() {
        let f = fleet_that_waits(Duration::ZERO, ABLE, ok());
        let view = token(&f.state, Role::View, "phone");
        for body in [None, Some(yes())] {
            let (status, v) = f.ask(AT, &view, body).await;
            assert_eq!((status, &v["code"]), (404, &json!("offline")));
        }
        assert_eq!(f.seen(), []);
    }

    #[tokio::test]
    async fn a_machine_is_told_which_of_its_own_prompts_are_listed() {
        let f = fleet(ABLE, ok());
        let at = "/fleet/v1/prompts";
        assert_eq!(
            f.ask(at, &f.mini, None).await,
            (200, json!({"ids": ["p1"]}))
        );
        let view = token(&f.state, Role::View, "phone");
        assert_eq!(f.ask(at, &view, None).await.0, 403);
        let mut report = f.state.registry().report_of("mini").unwrap().clone();
        report.sessions[0].prompt_hooks.clear();
        f.state.registry().report("mini", report, Instant::now());
        assert_eq!(f.ask(at, &f.mini, None).await, (200, json!({"ids": []})));
    }

    /// From the hook's input to the file: neither has a value of the call, or all of a command.
    #[tokio::test]
    async fn what_is_counted_has_no_value_in_the_file_or_for_a_view() {
        use crate::fleet::{prompt, prompt_kind};
        let f = fleet(ABLE, ok());
        let (to, at) = ("/fleet/v1/prompts/counted", "/fleet/v1/prompts/counts");
        let view = token(&f.state, Role::View, "phone");
        let commands = [
            "./gradlew :app:test --tests '*hunter2*'",
            "cd /w/hunter2 && git log hunter2; ./hunter2 --hunter2=hunter2",
        ];
        for command in commands {
            let hook = json!({"session_id": "s1", "cwd": "/w/shop", "permission_mode": "default",
                "hook_event_name": "PermissionRequest", "tool_name": "Bash",
                "tool_input": {"command": command, "description": "hunter2"}});
            let shown = prompt::shown(&hook, "p1", 0).unwrap();
            let kind = prompt_kind::of(&hook, &shown, std::path::Path::new("/w/shop"));
            for allowed in [None, Some(true), None, Some(false), None] {
                let c = PromptCounted {
                    session_id: "s1".into(),
                    kind: kind.clone().unwrap(),
                    allowed,
                };
                let body = serde_json::to_value(c).unwrap();
                assert_eq!(f.ask(to, &f.mini, Some(body)).await.0, 204);
            }
        }
        let (status, v) = f.ask(at, &view, None).await;
        assert_eq!(status, 200);
        let counts: PromptCounts = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(counts.counts.len(), 2);
        for c in &counts.counts {
            assert_eq!((c.asked, c.allowed, c.denied), (3, 1, 1));
            assert_eq!(c.project, "acme/shop");
        }
        let words = |i: usize| counts.counts[i].kind.words.join(" ");
        let mut all = [words(0), words(1)];
        all.sort();
        let want = [
            "./gradlew :app:test --tests [value]",
            "cd git log [program]",
        ];
        assert_eq!(all, want);
        for file in std::fs::read_dir(f._dir.path()).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains("hunter2") && !commands.iter().any(|c| text.contains(c)));
        }
        assert!(!v.to_string().contains("hunter2"));
    }

    #[tokio::test]
    async fn only_a_machine_counts_and_only_its_own_and_only_the_owner_reads() {
        let f = fleet(ABLE, ok());
        let (to, at) = ("/fleet/v1/prompts/counted", "/fleet/v1/prompts/counts");
        let view = token(&f.state, Role::View, "phone");
        let body = |id: &str, word: &str| json!({"session_id": id, "kind": {"tool": "Bash", "words": [word]}});
        for (token, body, status) in [
            (&view, body("s1", "make"), 403),
            // Another machine's, and nobody's.
            (&f.mini, body("s2", "make"), 404),
            (&f.mini, body("s9", "make"), 404),
            (&f.mini, body("s1", "echo 'a b'"), 400),
            (&f.mini, json!({}), 400),
        ] {
            assert_eq!(
                f.ask(to, token, Some(body.clone())).await.0,
                status,
                "{body}"
            );
        }
        assert_eq!(f.ask(at, &f.mini, None).await.0, 403);
        assert_eq!(f.ask(at, &view, None).await, (200, json!({"counts": []})));
    }
}
