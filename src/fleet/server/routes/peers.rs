//! `POST /fleet/v1/peers/send`: relay one session's message to a session on another machine
//! ([`crate::fleet::server::peers`]). Never touches the assistant, push or transcripts.

use std::time::Instant;

use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::json;

use super::{authorize, json_body, ApiError, Shared};
use crate::fleet::server::auth::Role;
use crate::fleet::server::peers::{
    deliver_failure, route_send, scrub, sender_name, SendBody, SendRefusal, SEND_LIMIT, SEND_WAIT,
};
use crate::fleet::server::registry::EnqueueError;
use crate::fleet::server::CallError;

pub(super) fn routes() -> Router<Shared> {
    // The body is read here, so an oversized one gets a JSON error like every other refusal.
    Router::new().route(
        "/fleet/v1/peers/send",
        post(send).layer(axum::extract::DefaultBodyLimit::disable()),
    )
}

fn refused(r: SendRefusal) -> ApiError {
    let status = StatusCode::from_u16(r.status()).unwrap_or(StatusCode::BAD_REQUEST);
    ApiError::new(status, r.to_string())
}

/// No machine names: the text is shown to the sending session.
fn call_error(e: CallError) -> ApiError {
    match e {
        CallError::Enqueue(EnqueueError::Offline(_)) => refused(SendRefusal::UnknownTarget),
        CallError::Enqueue(EnqueueError::Unsupported(_)) => refused(SendRefusal::Inbound),
        CallError::Timeout => ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "the target machine did not answer within 75 s; the message may still arrive",
        ),
    }
}

async fn send(
    axum::extract::State(state): axum::extract::State<Shared>,
    headers: axum::http::HeaderMap,
    body: axum::body::Body,
) -> Result<Response, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let now = Instant::now();
    // Every attempt costs a token, refused or not, before any parsing.
    let taken = state
        .peer_sends
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(&p.name, state.peer_clock(now));
    if let Err(wait) = taken {
        let secs = wait.as_secs_f64().ceil().max(1.0) as u64;
        let mut resp = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            format!("too many messages from this machine: try again in {secs} s"),
        )
        .into_response();
        if let Ok(v) = HeaderValue::from_str(&secs.to_string()) {
            resp.headers_mut().insert("retry-after", v);
        }
        return Ok(resp);
    }
    let body = axum::body::to_bytes(body, SEND_LIMIT)
        .await
        .map_err(|_| refused(SendRefusal::TooBig))?;
    let mut req: SendBody = json_body(
        &body,
        r#"{"profile":…,"to_machine":…,"to_session":…,"from_session":…,"line":…}"#,
    )?;
    let (to_machine, from_name) = {
        let reg = state.registry();
        // The target's machine, or the one it moved to.
        let to = route_send(&reg, reg.recent(), &p.name, &req, now).or_else(|e| {
            // Sent to the conversation the session ran before it moved: it runs under its first
            // id now.
            let now_id = reg
                .session_named(&req.to_session, now)
                .map(|s| s.info.session_id)
                .filter(|id| *id != req.to_session);
            match (e, now_id) {
                (SendRefusal::UnknownTarget, Some(id)) => {
                    req.to_session = id;
                    route_send(&reg, reg.recent(), &p.name, &req, now)
                }
                (e, _) => Err(e),
            }
        });
        let to = to.map_err(refused)?;
        (to, sender_name(&reg, &p.name, &req))
    };
    let command = crate::fleet::proto::Command::PeerDeliver {
        profile: req.profile,
        to_session: req.to_session,
        from_machine: p.name,
        from_session: req.from_session,
        from_name,
        hop: 1,
        line: req.line,
        wakes: false,
    };
    match state.call(&to_machine, command, SEND_WAIT).await {
        Ok(r) if r.ok => Ok(Json(json!({ "ok": true })).into_response()),
        Ok(r) => {
            let (status, text) =
                deliver_failure(&r.error.as_deref().map(scrub).unwrap_or_default());
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            Err(ApiError::new(status, text))
        }
        Err(e) => Err(call_error(e)),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::Request;
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;
    use crate::fleet::proto::{
        capability, Command, CommandResult, MachineReport, PeerEntry, ProfileInfo,
        PROTOCOL_VERSION, VERSION_HEADER,
    };
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, JOIN_TTL};
    use crate::fleet::server::{FleetState, Settings};

    const LINE: &str = r#"{"msgV":1,"type":"user"}"#;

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

    async fn post(
        state: &Arc<FleetState>,
        path: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Option<String>, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = crate::fleet::server::router(state.clone())
            .oneshot(req)
            .await
            .unwrap();
        let status = resp.status();
        let retry = resp
            .headers()
            .get("retry-after")
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, retry, v)
    }

    fn report(machine: &str, session: &str, name: &str) -> Value {
        let r = MachineReport {
            machine: machine.into(),
            capabilities: vec![capability::PEERS.into(), capability::PEERS_INBOUND.into()],
            profiles: vec![ProfileInfo {
                id: "personal".into(),
                ..ProfileInfo::default()
            }],
            peers: vec![PeerEntry {
                profile: "personal".into(),
                session_id: session.into(),
                name: name.into(),
                ..PeerEntry::default()
            }],
            ..MachineReport::default()
        };
        serde_json::to_value(r).unwrap()
    }

    /// Two machines that each report one session; their tokens.
    async fn two(state: &Arc<FleetState>) -> (String, String) {
        let laptop = token(state, Role::Machine, "laptop");
        let mini = token(state, Role::Machine, "mini-1");
        let (s, _, _) = post(
            state,
            "/fleet/v1/report",
            &laptop,
            report("laptop", "s-laptop", "api"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, _) = post(
            state,
            "/fleet/v1/report",
            &mini,
            report("mini-1", "s-mini", "web"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        (laptop, mini)
    }

    fn body(to_session: &str, from_session: &str) -> Value {
        json!({
            "profile": "personal",
            "to_machine": "mini-1",
            "to_session": to_session,
            "from_session": from_session,
            "line": LINE,
        })
    }

    /// Answer every `PeerDeliver` for `mini-1` with `answer` until dropped; the commands seen.
    fn answer_deliveries(
        state: &Arc<FleetState>,
        answer: CommandResult,
    ) -> (
        tokio::task::JoinHandle<()>,
        Arc<std::sync::Mutex<Vec<Command>>>,
    ) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (state, seen2) = (state.clone(), seen.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = state.registry().take_commands("mini-1");
                for q in cmds {
                    if matches!(q.command, Command::PeerDeliver { .. }) {
                        seen2.lock().unwrap().push(q.command.clone());
                        state
                            .registry()
                            .complete("mini-1", &q.id, answer.clone(), Instant::now());
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        (task, seen)
    }

    #[tokio::test]
    async fn send_round_trip_enqueues_peer_deliver_and_returns_result() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let (laptop, _) = two(&state).await;
        let ok = CommandResult {
            ok: true,
            ..CommandResult::default()
        };
        let (task, seen) = answer_deliveries(&state, ok);
        let (s, _, v) = post(
            &state,
            "/fleet/v1/peers/send",
            &laptop,
            body("s-mini", "s-laptop"),
        )
        .await;
        task.abort();
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v, json!({"ok": true}));
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.as_slice(),
            [Command::PeerDeliver {
                profile: "personal".into(),
                to_session: "s-mini".into(),
                from_machine: "laptop".into(),
                from_session: "s-laptop".into(),
                from_name: "api".into(),
                hop: 1,
                line: LINE.into(),
                wakes: false,
            }]
        );
    }

    #[tokio::test]
    async fn a_send_to_the_conversation_a_session_ran_before_it_moved_reaches_it() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let (laptop, mini) = two(&state).await;
        // The session on mini-1 ran `s-before` on the machine it came from.
        let mut r = report("mini-1", "s-mini", "web");
        r["sessions"] = json!([{"session_id": "s-mini", "other_ids": ["s-before"], "name": "web"}]);
        let (s, _, v) = post(&state, "/fleet/v1/report", &mini, r).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let ok = CommandResult {
            ok: true,
            ..CommandResult::default()
        };
        let (task, seen) = answer_deliveries(&state, ok);
        let mut b = body("s-before", "s-laptop");
        b["to_machine"] = json!("mini-9");
        let (s, _, v) = post(&state, "/fleet/v1/peers/send", &laptop, b).await;
        task.abort();
        assert_eq!(s, StatusCode::OK, "{v}");
        let seen = seen.lock().unwrap();
        assert!(
            matches!(seen.as_slice(), [Command::PeerDeliver { to_session, .. }] if to_session == "s-mini"),
            "{seen:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_delivery_answers_by_kind_of_failure() {
        for (error, status, text) in [
            (
                "session is not running",
                StatusCode::NOT_FOUND,
                SendRefusal::UnknownTarget.to_string(),
            ),
            (
                "delivery unconfirmed: the stand-in did not answer; it may still arrive",
                StatusCode::GATEWAY_TIMEOUT,
                "the target machine could not confirm the delivery; the message may still arrive"
                    .to_string(),
            ),
            (
                "refused: unknown format",
                StatusCode::UNPROCESSABLE_ENTITY,
                "refused: unknown format".to_string(),
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path());
            let (laptop, _) = two(&state).await;
            let failed = CommandResult {
                ok: false,
                error: Some(error.into()),
                ..CommandResult::default()
            };
            let (task, _) = answer_deliveries(&state, failed);
            let (s, _, v) = post(
                &state,
                "/fleet/v1/peers/send",
                &laptop,
                body("s-mini", "s-laptop"),
            )
            .await;
            task.abort();
            assert_eq!(s, status, "{error}");
            assert_eq!(v["error"], text.as_str());
        }
    }

    #[tokio::test]
    async fn refusals_carry_their_status_and_text() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let (laptop, _) = two(&state).await;
        let (s, _, v) = post(
            &state,
            "/fleet/v1/peers/send",
            &laptop,
            body("s-mini", "s-unknown"),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT);
        assert!(v["error"].as_str().unwrap().contains("unknown sender"));
        let (s, _, _) = post(
            &state,
            "/fleet/v1/peers/send",
            &laptop,
            body("s-gone", "s-laptop"),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _, _) = post(&state, "/fleet/v1/peers/send", &laptop, json!({"x": 1})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let view = token(&state, Role::View, "phone");
        let (s, _, _) = post(
            &state,
            "/fleet/v1/peers/send",
            &view,
            body("s-mini", "s-laptop"),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "machines only");
    }

    /// A fleet whose limiter never refills: the clock it reads stands still, so a burst that takes
    /// long on a busy machine gets no token back.
    fn fleet_with_held_clock(dir: &std::path::Path) -> Arc<FleetState> {
        let state = fleet(dir);
        *state.peer_clock.lock().unwrap() = Some(Instant::now());
        state
    }

    #[tokio::test]
    async fn rate_limit_429_after_burst() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_with_held_clock(d.path());
        let (laptop, _) = two(&state).await;
        let ok = CommandResult {
            ok: true,
            ..CommandResult::default()
        };
        let (task, _) = answer_deliveries(&state, ok);
        for _ in 0..crate::fleet::server::peers::SEND_BURST {
            let (s, _, v) = post(
                &state,
                "/fleet/v1/peers/send",
                &laptop,
                body("s-mini", "s-laptop"),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{v}");
        }
        let (s, retry, v) = post(
            &state,
            "/fleet/v1/peers/send",
            &laptop,
            body("s-mini", "s-laptop"),
        )
        .await;
        task.abort();
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{v}");
        assert_eq!(retry.as_deref(), Some("1"));
        assert!(v["error"].is_string());
    }

    #[tokio::test]
    async fn an_oversized_body_is_a_413_with_a_json_error() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let (laptop, _) = two(&state).await;
        let mut b = body("s-mini", "s-laptop");
        b["line"] = Value::String("x".repeat(SEND_LIMIT + 1));
        let (s, _, v) = post(&state, "/fleet/v1/peers/send", &laptop, b).await;
        assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(v["error"].as_str().unwrap().contains("too big"), "{v}");
    }

    #[tokio::test(start_paused = true)]
    async fn no_answer_within_75s_is_a_504() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let (laptop, _) = two(&state).await;
        let (s, _, v) = post(
            &state,
            "/fleet/v1/peers/send",
            &laptop,
            body("s-mini", "s-laptop"),
        )
        .await;
        assert_eq!(s, StatusCode::GATEWAY_TIMEOUT);
        assert!(v["error"].as_str().unwrap().contains("may still arrive"));
        assert!(
            state
                .registry()
                .take_commands("mini-1")
                .iter()
                .all(|q| !matches!(q.command, Command::PeerDeliver { .. })),
            "the timed-out delivery is withdrawn"
        );
    }

    #[test]
    fn a_target_gone_between_check_and_queue_maps_to_its_refusal() {
        let offline = call_error(CallError::Enqueue(EnqueueError::Offline("mini-1".into())));
        assert_eq!(offline.0, StatusCode::NOT_FOUND);
        assert!(!offline.1.contains("mini-1"), "no machine names");
        let unsupported = call_error(CallError::Enqueue(EnqueueError::Unsupported(
            "mini-1".into(),
        )));
        assert_eq!(unsupported.0, StatusCode::FORBIDDEN);
        assert_eq!(
            call_error(CallError::Timeout).0,
            StatusCode::GATEWAY_TIMEOUT
        );
    }

    #[tokio::test]
    async fn refusals_cost_rate_limit_tokens() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_with_held_clock(d.path());
        let (laptop, _) = two(&state).await;
        for _ in 0..crate::fleet::server::peers::SEND_BURST {
            let (s, _, _) = post(
                &state,
                "/fleet/v1/peers/send",
                &laptop,
                body("s-gone", "s-laptop"),
            )
            .await;
            assert_eq!(s, StatusCode::NOT_FOUND);
        }
        let (s, _, _) = post(
            &state,
            "/fleet/v1/peers/send",
            &laptop,
            body("s-gone", "s-laptop"),
        )
        .await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn a_report_queues_the_other_machine_its_peers() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        two(&state).await;
        let cmds = state.registry().take_commands("laptop");
        let peers: Vec<_> = cmds
            .iter()
            .filter_map(|q| match &q.command {
                Command::Peers { peers, .. } => Some(peers.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].len(), 1);
        assert_eq!(peers[0][0].machine, "mini-1");
        assert_eq!(peers[0][0].entry.session_id, "s-mini");
    }
}
