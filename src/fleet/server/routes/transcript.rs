//! Session transcripts for views: a live SSE stream (`GET …/transcript`), pages of history
//! (`GET …/transcript_page`), files for `@` mentions (`GET …/files`), and the route agents post
//! new entries to while a view watches (`POST /fleet/v1/transcript/{session_id}`).

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use serde::Deserialize;
use serde_json::json;

use super::{authorize, run_command, ApiError, Shared};
use crate::fleet::proto::{Command, CommandResult, FleetSession};
use crate::fleet::server::auth::Role;
use crate::fleet::transcript::{TranscriptPage, TranscriptPush};

/// The agent tails a watched session for this long after each renewal.
const LEASE_SECS: u32 = 60;
const RENEW_EVERY: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(20)
};
const KEEPALIVE: Duration = Duration::from_secs(15);
/// Forward pages fetched to catch a reconnecting view up before it streams.
const MAX_CATCH_UP_PAGES: usize = 20;
/// Largest batch an agent may post.
pub const PUSH_LIMIT: usize = 1 << 20;

#[derive(Deserialize)]
struct After {
    after: u64,
    #[serde(default)]
    reset: bool,
}

#[derive(Deserialize, Default)]
pub struct TranscriptQuery {
    before: Option<u64>,
    after: Option<u64>,
    /// `transcript_page`: from the first entry of this time (Unix ms) or later.
    at: Option<u64>,
    limit: Option<u32>,
    agent: Option<String>,
    /// The machine the caller saw the session on: its row is preferred when the session shows
    /// on more than one (a move in flight).
    machine: Option<String>,
    #[serde(default)]
    q: String,
}

fn holder(
    state: &Shared,
    session_id: &str,
    machine: Option<&str>,
) -> Result<(String, String), ApiError> {
    pick(state.snapshot().sessions, session_id, machine)
        .map(|s| {
            let dir = if s.info.cwd.is_empty() {
                s.info.project_dir.clone()
            } else {
                s.info.cwd.clone()
            };
            (s.machine, dir)
        })
        .ok_or_else(|| {
            let now = std::time::Instant::now();
            super::no_holder(&state.registry(), session_id, now)
        })
}

/// The row of session `session_id`: the one on `machine` when it is there, else the first.
fn pick(
    sessions: Vec<FleetSession>,
    session_id: &str,
    machine: Option<&str>,
) -> Option<FleetSession> {
    let mut rows = sessions
        .into_iter()
        .filter(|s| s.info.session_id == session_id);
    let first = rows.next()?;
    match machine.filter(|m| *m != first.machine) {
        Some(m) => Some(rows.find(|s| s.machine == m).unwrap_or(first)),
        None => Some(first),
    }
}

/// Whether the session is only on another machine than `machine` now: it moved. Not while it is on both,
/// nor while none shows it (its machine is away, say).
fn moved_away(state: &Shared, session_id: &str, machine: &str) -> bool {
    let sessions = state.registry().there(std::time::Instant::now());
    pick(sessions, session_id, Some(machine)).is_some_and(|s| s.machine != machine)
}

fn ok_result(result: CommandResult) -> Result<CommandResult, ApiError> {
    if result.ok {
        Ok(result)
    } else {
        Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            result.error.unwrap_or_else(|| "the agent refused".into()),
        ))
    }
}

async fn page(state: &Shared, machine: &str, command: Command) -> Result<TranscriptPage, ApiError> {
    let Json(out) = run_command(state, machine.to_owned(), command).await?;
    Ok(ok_result(out.result)?.transcript.unwrap_or_default())
}

/// `GET /fleet/v1/sessions/{id}/{transcript|transcript_page|files|rewind-points}`.
pub async fn session_get(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((session_id, action)): Path<(String, String)>,
    Query(q): Query<TranscriptQuery>,
) -> Result<Response, ApiError> {
    authorize(&state, &headers, Role::View)?;
    let (machine, dir) = holder(&state, &session_id, q.machine.as_deref())?;
    match action.as_str() {
        "transcript" => stream(state, session_id, machine, q).await,
        "transcript_page" => {
            let p = page(
                &state,
                &machine,
                Command::Transcript {
                    session_id: session_id.clone(),
                    before: q.before,
                    after: q.after,
                    at: q.at,
                    limit: q.limit,
                    agent_id: q.agent.filter(|a| !a.is_empty()),
                },
            )
            .await?;
            Ok(Json(p).into_response())
        }
        "files" => {
            if dir.is_empty() {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "the session has no folder",
                ));
            }
            let Json(out) =
                run_command(&state, machine, Command::ListFiles { dir, query: q.q }).await?;
            let files = ok_result(out.result)?.files.unwrap_or_default();
            Ok(Json(json!({ "files": files })).into_response())
        }
        "rewind-points" => {
            let Json(out) =
                run_command(&state, machine, Command::RewindPoints { session_id }).await?;
            let points = ok_result(out.result)?.rewind_points.ok_or_else(|| {
                ApiError::new(StatusCode::BAD_GATEWAY, "the agent sent no points")
            })?;
            Ok(Json(points).into_response())
        }
        _ => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown session action",
        )),
    }
}

fn watch(state: &Shared, machine: &str, session_id: &str, after: u64) {
    let (state, machine, session_id) = (state.clone(), machine.to_owned(), session_id.to_owned());
    tokio::spawn(async move {
        let cmd = Command::TranscriptWatch {
            session_id,
            after,
            lease_secs: LEASE_SECS,
        };
        if let Err(e) = run_command(&state, machine, cmd).await {
            tracing::debug!("transcript watch: {}", e.1);
        }
    });
}

/// History first (the newest page, or from `after` for a reconnecting view), then each batch
/// the agent posts, as SSE `history` / `entries` events with keepalive comments.
async fn stream(
    state: Shared,
    session_id: String,
    machine: String,
    q: TranscriptQuery,
) -> Result<Response, ApiError> {
    // Subscribe before reading history: whatever the agent posts meanwhile is not lost.
    let mut live = state.transcripts.subscribe(&session_id);
    let first = page(
        &state,
        &machine,
        Command::Transcript {
            session_id: session_id.clone(),
            before: None,
            after: q.after,
            at: None,
            limit: q.limit,
            agent_id: None,
        },
    )
    .await?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, Infallible>>(16);
    tokio::spawn(async move {
        let send = |event: &'static str, data: String| {
            let tx = tx.clone();
            async move { tx.send(Ok(crate::sse::encode(event, &data))).await.is_ok() }
        };
        let mut after = first.after;
        let mut more = first.more;
        let Ok(text) = serde_json::to_string(&first) else {
            return;
        };
        if !send("history", text).await {
            return;
        }
        // A reconnecting view catches up page by page before the live stream.
        let mut pages = 0;
        while more && pages < MAX_CATCH_UP_PAGES {
            pages += 1;
            let cmd = Command::Transcript {
                session_id: session_id.clone(),
                before: None,
                after: Some(after),
                at: None,
                limit: None,
                agent_id: None,
            };
            let Ok(p) = page(&state, &machine, cmd).await else {
                break;
            };
            after = p.after;
            more = p.more;
            // Rewound meanwhile: the page is the newest one, to start over with.
            let (event, text) = if p.reset {
                ("history", serde_json::to_string(&p))
            } else {
                let push = TranscriptPush {
                    entries: p.entries,
                    after,
                    ..TranscriptPush::default()
                };
                ("entries", serde_json::to_string(&push))
            };
            let Ok(text) = text else {
                break;
            };
            if !send(event, text).await {
                return;
            }
        }
        watch(&state, &machine, &session_id, after);
        let mut renew = tokio::time::interval(RENEW_EVERY);
        renew.tick().await;
        let mut keepalive = tokio::time::interval(KEEPALIVE);
        keepalive.tick().await;
        loop {
            tokio::select! {
                msg = live.recv() => match msg {
                    Ok(text) => {
                        let mut event = "entries";
                        if let Ok(a) = serde_json::from_str::<After>(&text) {
                            after = a.after;
                            // A rewind under the view: the push is the newest page, which a
                            // view takes as a fresh start in the shape of a `history` event.
                            if a.reset {
                                event = "history";
                            }
                        }
                        if !send(event, text.to_string()).await {
                            return;
                        }
                        keepalive.reset();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // Too slow to keep up: the view reconnects with its last `after`.
                        return;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                },
                // The old machine would say nothing more: the view reconnects with its last `after`.
                _ = renew.tick() => match moved_away(&state, &session_id, &machine) {
                    true => return,
                    false => watch(&state, &machine, &session_id, after),
                },
                _ = keepalive.tick() => {
                    if tx.send(Ok(Bytes::from_static(b": keepalive\n\n"))).await.is_err() {
                        return;
                    }
                }
                _ = tx.closed() => return,
            }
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

/// `POST /fleet/v1/transcript/{session_id}`: an agent's new entries for the views watching.
pub async fn push(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let (machine, _) = holder(&state, &session_id, Some(&p.name))?;
    if machine != p.name {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "that session is on another machine",
        ));
    }
    let push: TranscriptPush = serde_json::from_slice(&body)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "expected a transcript push"))?;
    let text: Arc<str> = Arc::from(serde_json::to_string(&push).unwrap_or_default());
    state.transcripts.publish(&session_id, text);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::SessionInfo;

    fn row(machine: &str, id: &str) -> FleetSession {
        FleetSession {
            machine: machine.into(),
            info: SessionInfo {
                session_id: id.into(),
                ..Default::default()
            },
            placement: None,
            offline_since: None,
        }
    }

    /// The view comes back then, and is told by the machine that has the session now.
    #[tokio::test]
    async fn a_stream_ends_once_its_session_is_on_another_machine() {
        use crate::fleet::proto::{capability, MachineReport};
        use crate::fleet::server::{auth::FleetAuth, FleetState, Settings};
        use std::time::Instant;
        let d = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&d.path().join("fleet.db")).unwrap();
        let state = FleetState::new(
            auth,
            Settings {
                stale_after: Duration::from_secs(3600),
                ..Settings::default()
            },
        );
        let report = |machine: &str, ids: &[&str]| {
            let report = MachineReport {
                machine: machine.into(),
                capabilities: vec![capability::TRANSCRIPT.into()],
                sessions: ids.iter().map(|id| row(machine, id).info).collect(),
                ..MachineReport::default()
            };
            state.registry().report(machine, report, Instant::now());
        };
        report("mini-1", &["a"]);
        // Answers the first page, and counts the renewals that reach the machine.
        let renewed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let agent = tokio::spawn({
            let (state, renewed) = (state.clone(), renewed.clone());
            async move {
                loop {
                    let queued = state.registry().take_commands("mini-1");
                    for q in queued {
                        let mut r = CommandResult {
                            ok: true,
                            ..CommandResult::default()
                        };
                        match q.command {
                            Command::Transcript { .. } => r.transcript = Some(Default::default()),
                            _ => drop(renewed.fetch_add(1, std::sync::atomic::Ordering::SeqCst)),
                        }
                        state
                            .registry()
                            .complete("mini-1", &q.id, r, Instant::now());
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        });
        let watching = async |when: &str| {
            let now = || renewed.load(std::sync::atomic::Ordering::SeqCst);
            let from = now();
            for _ in 0..4_000 {
                if now() >= from + 3 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("not watched any more {when}");
        };
        let q = TranscriptQuery::default();
        let resp = stream(state.clone(), "a".into(), "mini-1".into(), q).await;
        let Ok(resp) = resp else { panic!("no stream") };
        let body = tokio::spawn(axum::body::to_bytes(resp.into_body(), 1 << 20));
        watching("from the start").await;
        // On both while it moves, and on none for a moment.
        report("mini-2", &["a"]);
        watching("on both").await;
        report("mini-2", &[]);
        report("mini-1", &[]);
        watching("on none").await;
        assert!(!body.is_finished());
        report("mini-2", &["a"]);
        let all = tokio::time::timeout(Duration::from_secs(20), body).await;
        agent.abort();
        let all = all.expect("the stream goes on with the old machine");
        assert!(all.unwrap().unwrap().starts_with(b"event: history"));
    }

    #[test]
    fn the_row_on_the_machine_asked_for_is_preferred() {
        let rows = || vec![row("laptop", "a"), row("mini-1", "b"), row("mini-1", "a")];
        let on = |m: Option<&str>| pick(rows(), "a", m).map(|s| s.machine);
        assert_eq!(on(None).as_deref(), Some("laptop"));
        assert_eq!(on(Some("mini-1")).as_deref(), Some("mini-1"));
        assert_eq!(on(Some("laptop")).as_deref(), Some("laptop"));
        // A machine without the session: the first row still answers.
        assert_eq!(on(Some("mini-2")).as_deref(), Some("laptop"));
        assert!(pick(rows(), "c", None).is_none());
    }
}
