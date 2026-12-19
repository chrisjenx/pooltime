//! `/fleet/v1/actions/{id}/upload*`: the machine with an action's file
//! ([`crate::fleet::server::actions`]) uploads it for the other one: the target of a fetch for
//! the requesting machine, the requester of a show-app for its target. Chunks and status go
//! through `/fleet/v1/uploads`, as for a move's pack.

use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use bytes::Bytes;

use super::uploads::uploads;
use super::{authorize, json_body, ApiError, Shared};
use crate::fleet::proto::{UploadRequest, UploadStatus};
use crate::fleet::server::actions::{ActionKind, ActionRow, ActionState};
use crate::fleet::server::auth::Role;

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
