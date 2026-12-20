//! `/fleet/v1/actions/{id}/upload*`: the machine with an action's file
//! ([`crate::fleet::server::actions`]) uploads it for the other one: the target of a fetch for
//! the requesting machine, the requester of a show-app for its target. Chunks and status go
//! through `/fleet/v1/uploads`, as for a move's pack.
//!
//! `POST /fleet/v1/approvals/{id}`: the owner approves or denies a fetch that waits for them.

use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use bytes::Bytes;

use super::uploads::uploads;
use super::{authorize, json_body, ApiError, Shared};
use crate::fleet::proto::{UploadRequest, UploadStatus};
use crate::fleet::server::actions::{ActionKind, ActionRow, ActionState, Undecided};
use crate::fleet::server::auth::Role;

#[derive(serde::Deserialize)]
pub(super) struct Decision {
    approve: bool,
}

/// `POST /fleet/v1/approvals/{id}` (a joined view or admin: never a machine, never one of the
/// server's own tokens), `{"approve": true|false}`: answer the fetch waiting for the owner, once.
/// Logged with who answered.
pub(super) async fn decide(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    if p.is_internal() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only the owner's phone app or fleet view answers file requests",
        ));
    }
    let d: Decision = json_body(&body, r#"{"approve": true}"#)?;
    let gone = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "no such file request is open (it was answered, it expired, or the fleet server restarted)",
        )
    };
    let asked = state.actions.row(&id).ok_or_else(gone)?;
    // A session can read its own machine's view.toml: a view joined on the asking machine (or
    // named as it) never answers that machine's requests. The phone always can.
    let local = state
        .registry()
        .report_of(&asked.requester)
        .is_some_and(|r| r.local_views.contains(&p.name));
    if local || p.name == asked.requester {
        tracing::info!(action = %asked.id, to = %asked.requester, by = %p.name, "fleet fetch approval: refused an answer from the asking machine's own view");
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "a view on the machine that asks can't answer its file requests; answer on your phone or another machine's view",
        ));
    }
    let row = state
        .actions
        .decide(&id, d.approve, crate::util::now_ms())
        .map_err(|e| match e {
            Undecided::NotFound => gone(),
            Undecided::Expired => ApiError::new(StatusCode::NOT_FOUND, "that file request expired"),
        })?;
    state.publish_approvals();
    let paths: Vec<&str> = row
        .approval
        .iter()
        .flat_map(|a| a.files.iter().map(|f| f.path.as_str()))
        .collect();
    let decision = if d.approve { "approved" } else { "denied" };
    tracing::info!(
        action = %row.id,
        from = %row.target,
        to = %row.requester,
        paths = %paths.join(", "),
        by = %p.name,
        "fleet fetch approval: {decision}"
    );
    Ok(Json(
        serde_json::json!({ "id": row.id, "decision": decision }),
    ))
}

/// The action `id` for its uploading machine's calls ([`ActionRow::uploader`]): only that
/// machine, only while the action runs.
fn uploader_action(
    state: &Shared,
    headers: &HeaderMap,
    id: &str,
) -> Result<(ActionRow, String), ApiError> {
    let p = authorize(state, headers, Role::Machine)?;
    let row = state
        .actions
        .row(id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such action"))?;
    if row.uploader() != p.name {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only the machine with the action's file uploads it",
        ));
    }
    if row.state != ActionState::Running {
        return Err(ApiError::new(StatusCode::CONFLICT, "the action is over"));
    }
    Ok((row, format!("{}:{}", p.role.as_str(), p.name)))
}

/// `POST /fleet/v1/actions/{id}/upload` (the action's uploader), an [`UploadRequest`]: start
/// the file's upload for the other machine.
pub(super) async fn upload(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<UploadStatus>, ApiError> {
    let (row, owner) = uploader_action(&state, &headers, &id)?;
    if row.upload_id.is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the action's file is already uploaded",
        ));
    }
    let req: UploadRequest = json_body(
        &body,
        r#"{"name": "report.pdf", "size": 1234, "sha256": "<hex>"}"#,
    )?;
    let up = uploads(&state)?;
    let now = Instant::now();
    let st = match row.kind {
        ActionKind::Fetch => up.create_action(&owner, &row.id, row.downloader(), &req, now)?,
        ActionKind::ShowApp => up.create_app(&owner, &row.id, row.downloader(), &req, now)?,
    };
    if !state.actions.set_upload(&row.id, &st.upload_id) {
        // The action ended (or got its upload) since the check above.
        let _ = up.delete(&owner, &st.upload_id, Instant::now());
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "the action is over, or its file is already uploaded",
        ));
    }
    Ok(Json(st))
}

/// `POST /fleet/v1/actions/{id}/upload/{upload_id}/finish` (the action's uploader): check the
/// file whole (every chunk in, the hash right). The other machine then fetches it.
pub(super) async fn upload_finish(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, upload_id)): Path<(String, String)>,
) -> Result<Json<UploadStatus>, ApiError> {
    let (row, owner) = uploader_action(&state, &headers, &id)?;
    let (action_id, _) = uploads(&state)?.action_info(&owner, &upload_id, Instant::now())?;
    if action_id.as_deref() != Some(row.id.as_str()) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "that upload is not this action's file",
        ));
    }
    let st = state.clone();
    let (o, u) = (owner.clone(), upload_id.clone());
    tokio::task::spawn_blocking(move || {
        uploads(&st)?.check(&o, &u, Instant::now())?;
        Ok::<_, ApiError>(())
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(uploads(&state)?.status(
        &owner,
        &upload_id,
        Instant::now(),
    )?))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::Request;
    use serde_json::json;
    use tower::ServiceExt;

    use crate::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
    use crate::fleet::server::uploads::UploadSettings;
    use crate::fleet::server::{FleetState, Settings};

    use super::*;

    fn fleet(dir: &std::path::Path) -> Arc<FleetState> {
        let auth = FleetAuth::open(&dir.join("fleet.db")).unwrap();
        FleetState::new(
            auth,
            Settings {
                stale_after: Duration::from_secs(3600),
                uploads: Some(UploadSettings::under(dir.join("uploads"))),
                ..Settings::default()
            },
        )
    }

    fn token(state: &FleetState, name: &str) -> String {
        let code = state
            .auth
            .create_join_code(
                Role::Machine,
                name,
                JOIN_TTL,
                "https://fleet.example",
                CodeTrust::System,
            )
            .unwrap();
        let code = JoinCode::decode(&code).unwrap().code;
        state.auth.redeem(&code).unwrap().0
    }

    async fn post(state: &Arc<FleetState>, token: &str, uri: &str, body: &str) -> StatusCode {
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .body(Body::from(body.to_owned()))
            .unwrap();
        crate::fleet::server::router(state.clone())
            .oneshot(req)
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn only_the_actions_target_uploads_while_it_runs() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let (mini, laptop) = (token(&state, "mini-1"), token(&state, "laptop"));
        let id = state
            .actions
            .start(
                "personal",
                "laptop",
                "mini-1",
                "/Users/me/a.txt",
                "/Users/me/git/app",
                Instant::now(),
            )
            .unwrap();
        let body = json!({"name": "a.txt", "size": 5, "sha256": "ab".repeat(32)}).to_string();
        let start = format!("/fleet/v1/actions/{id}/upload");
        let finish =
            format!("/fleet/v1/actions/{id}/upload/0123456789abcdef0123456789abcdef/finish");
        assert_eq!(
            post(&state, &laptop, &start, &body).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post(&state, &laptop, &finish, "").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post(
                &state,
                &mini,
                "/fleet/v1/actions/a0123456789abcdef/upload",
                &body
            )
            .await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(post(&state, &mini, &start, &body).await, StatusCode::OK);
        let upload = state.actions.row(&id).unwrap().upload_id.expect("recorded");
        let up = state.uploads.as_ref().unwrap();
        assert!(up.status("machine:mini-1", &upload, Instant::now()).is_ok());
        assert_eq!(
            post(&state, &mini, &start, &body).await,
            StatusCode::CONFLICT
        );
        // Not every chunk is in yet.
        let finish = format!("/fleet/v1/actions/{id}/upload/{upload}/finish");
        assert_ne!(post(&state, &mini, &finish, "").await, StatusCode::OK);
        state.actions.finish(
            &id,
            ActionState::Failed {
                error: "machine laptop: offline".into(),
            },
        );
        assert_eq!(post(&state, &mini, &finish, "").await, StatusCode::CONFLICT);
    }

    fn view_token(state: &FleetState, role: Role, name: &str) -> String {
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

    #[tokio::test]
    async fn only_a_joined_view_answers_a_file_request_once() {
        use crate::fleet::proto::{ApprovalFile, FetchApproval};
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let id = state
            .actions
            .start(
                "personal",
                "laptop",
                "mini-1",
                "/Users/me/.claude-x/a.md",
                "/Users/me/git/app",
                Instant::now(),
            )
            .unwrap();
        let ask = FetchApproval {
            id: id.clone(),
            requester: "laptop".into(),
            target: "mini-1".into(),
            files: vec![ApprovalFile {
                path: "/Users/me/.claude-x/a.md".into(),
                size: 3,
            }],
            expires_at: u64::MAX,
            ..FetchApproval::default()
        };
        let answer = state.actions.ask(ask, Instant::now()).unwrap();
        state.publish_approvals();
        assert_eq!(state.snapshot().approvals.len(), 1);
        let uri = format!("/fleet/v1/approvals/{id}");
        let approve = r#"{"approve": true}"#;
        let machine = token(&state, "laptop");
        assert_eq!(
            post(&state, &machine, &uri, approve).await,
            StatusCode::FORBIDDEN
        );
        let internal = state
            .auth
            .issue_internal("plugins:slack", Role::View)
            .unwrap();
        assert_eq!(
            post(&state, &internal, &uri, approve).await,
            StatusCode::FORBIDDEN
        );
        let phone = view_token(&state, Role::View, "phone");
        assert_eq!(
            post(&state, &phone, &uri, "{}").await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(post(&state, &phone, &uri, approve).await, StatusCode::OK);
        assert!(answer.await.unwrap());
        assert!(state.snapshot().approvals.is_empty());
        let admin = view_token(&state, Role::Admin, "studio-view");
        assert_eq!(
            post(&state, &admin, &uri, r#"{"approve": false}"#).await,
            StatusCode::NOT_FOUND,
            "answered once"
        );
    }

    #[tokio::test]
    async fn the_asking_machines_own_view_cant_answer_and_late_answers_are_refused() {
        use crate::fleet::proto::{ApprovalFile, FetchApproval, MachineReport};
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        state.registry().report(
            "laptop",
            MachineReport {
                local_views: vec!["laptop-view".into()],
                ..MachineReport::default()
            },
            Instant::now(),
        );
        let ask = |id: &str, expires_at: u64| FetchApproval {
            id: id.into(),
            requester: "laptop".into(),
            target: "mini-1".into(),
            files: vec![ApprovalFile {
                path: "/Users/me/.claude-x/a.md".into(),
                size: 3,
            }],
            expires_at,
            ..FetchApproval::default()
        };
        let id = state
            .actions
            .start("personal", "laptop", "mini-1", "/a", "/b", Instant::now())
            .unwrap();
        let _rx = state
            .actions
            .ask(ask(&id, u64::MAX), Instant::now())
            .unwrap();
        let uri = format!("/fleet/v1/approvals/{id}");
        let approve = r#"{"approve": true}"#;
        let own = view_token(&state, Role::Admin, "laptop-view");
        assert_eq!(
            post(&state, &own, &uri, approve).await,
            StatusCode::FORBIDDEN
        );
        let same_name = view_token(&state, Role::View, "laptop");
        assert_eq!(
            post(&state, &same_name, &uri, approve).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(state.actions.approvals().len(), 1, "still open");
        let phone = view_token(&state, Role::View, "phone");
        let late = state
            .actions
            .start("personal", "laptop", "mini-1", "/c", "/b", Instant::now())
            .unwrap();
        let mut other = ask(&late, 1);
        other.files[0].path = "/Users/me/.claude-x/b.md".into();
        let _rx2 = state.actions.ask(other, Instant::now()).unwrap();
        let late_uri = format!("/fleet/v1/approvals/{late}");
        assert_eq!(
            post(&state, &phone, &late_uri, approve).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(post(&state, &phone, &uri, approve).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn only_the_requester_uploads_a_show_apps_app() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path());
        let (mini, laptop) = (token(&state, "mini-1"), token(&state, "laptop"));
        let id = state
            .actions
            .start_show_app(
                "personal",
                "laptop",
                "mini-1",
                "/Users/me/git/app/app.apk",
                Instant::now(),
            )
            .unwrap();
        // Bigger than a fetched file may be.
        let body =
            json!({"name": "app.apk", "size": 100u64 << 20, "sha256": "ab".repeat(32)}).to_string();
        let start = format!("/fleet/v1/actions/{id}/upload");
        assert_eq!(
            post(&state, &mini, &start, &body).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(post(&state, &laptop, &start, &body).await, StatusCode::OK);
        let upload = state.actions.row(&id).unwrap().upload_id.expect("recorded");
        let up = state.uploads.as_ref().unwrap();
        let (action, _) = up
            .action_info("machine:laptop", &upload, Instant::now())
            .unwrap();
        assert_eq!(action.as_deref(), Some(id.as_str()));
    }
}
