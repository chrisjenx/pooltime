//! `/fleet/v1/sessions/{id}/uploads` and `/fleet/v1/uploads/*`: a view uploads a file in chunks
//! for a session's machine, which fetches it into the session's folder ([`super::super::uploads`]).
//! A machine moving a session uploads its pack through the same chunk and status routes.

use std::convert::Infallible;
use std::io::Read;
use std::time::Instant;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;

use super::{authenticate, authorize, json_body, ApiError, Shared};
use crate::fleet::proto::{
    capability, Command, CommandResult, UploadRequest, UploadState, UploadStatus,
};
use crate::fleet::server::auth::{Principal, Role};
use crate::fleet::server::uploads::{UploadError, Uploads};
use crate::fleet::server::FleetState;

impl From<UploadError> for ApiError {
    fn from(e: UploadError) -> ApiError {
        let status = match &e {
            UploadError::NotFound => StatusCode::NOT_FOUND,
            UploadError::Forbidden(_) => StatusCode::FORBIDDEN,
            UploadError::BadRequest(_) => StatusCode::BAD_REQUEST,
            UploadError::TooBig(_) => StatusCode::PAYLOAD_TOO_LARGE,
            UploadError::Full(_) => StatusCode::INSUFFICIENT_STORAGE,
            UploadError::Conflict(_) => StatusCode::CONFLICT,
            UploadError::Mismatch => StatusCode::UNPROCESSABLE_ENTITY,
            UploadError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        ApiError::new(status, e.to_string())
    }
}

pub(super) fn uploads(state: &FleetState) -> Result<&Uploads, ApiError> {
    state.uploads.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "this fleet server takes no uploads (its uploads folder can't be set up; see its log)",
        )
    })
}

/// Who owns an upload: the view (or admin) token's role and name, or the machine's for a move
/// pack.
fn owner(p: &Principal) -> String {
    format!("{}:{}", p.role.as_str(), p.name)
}

/// Whoever may send an upload's chunks or ask its status: a view (or admin) for its own uploads,
/// a machine for the move packs it uploads. The store checks the upload is theirs.
fn uploader(state: &FleetState, headers: &HeaderMap) -> Result<Principal, ApiError> {
    let p = authenticate(state, headers)?;
    if p.role.allows(Role::View) || p.role == Role::Machine {
        Ok(p)
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "this needs a view or machine token",
        ))
    }
}

/// `POST /fleet/v1/sessions/{id}/uploads`: start one.
pub(super) async fn create(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Result<Json<UploadStatus>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    let up = uploads(&state)?;
    let req: UploadRequest = json_body(
        &body,
        r#"{"name": "clip.mp4", "size": 1234, "sha256": "<hex>", "mime": "video/mp4"}"#,
    )?;
    let machine = {
        let reg = state.registry();
        let now = Instant::now();
        let machine = reg
            .holder(&session_id, now)
            .ok_or_else(|| super::no_holder(&reg, &session_id, now))?;
        if !reg.has_capability(&machine, capability::UPLOADS) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                format!("machine {machine}'s agent can't take uploads (update pooltime there)"),
            ));
        }
        machine
    };
    Ok(Json(up.create(
        &owner(&p),
        &session_id,
        &machine,
        &req,
        Instant::now(),
    )?))
}

/// `PUT /fleet/v1/uploads/{id}/chunks/{index}`: one chunk, raw. Sending it again is fine.
pub(super) async fn put_chunk(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, index)): Path<(String, u32)>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let p = uploader(&state, &headers)?;
    uploads(&state)?;
    let st = state.clone();
    tokio::task::spawn_blocking(move || {
        uploads(&st)?.put_chunk(&owner(&p), &id, index, &body, Instant::now())?;
        Ok::<_, ApiError>(())
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /fleet/v1/uploads/{id}`: which chunks the server has, and where the file went.
pub(super) async fn status(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<UploadStatus>, ApiError> {
    let p = uploader(&state, &headers)?;
    Ok(Json(uploads(&state)?.status(
        &owner(&p),
        &id,
        Instant::now(),
    )?))
}

/// `DELETE /fleet/v1/uploads/{id}`: cancel it.
pub(super) async fn delete(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    uploads(&state)?.delete(&owner(&p), &id, Instant::now())?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /fleet/v1/uploads/{id}/finish`: once every chunk is in and the file checks out, the
/// session's machine fetches it. Waits a while for its answer: `200` with the path, `202` while it
/// still fetches (finish again), `502` with its error once (finishing again fetches again).
pub(super) async fn finish(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    let owner = owner(&p);
    let up = uploads(&state)?;
    let st = up.status(&owner, &id, Instant::now())?;
    if let Some(e) = up.untold_failure(&owner, &id, Instant::now()) {
        return Err(ApiError::new(StatusCode::BAD_GATEWAY, e));
    }
    if matches!(st.state, UploadState::Receiving | UploadState::Failed) {
        start_fetch(&state, &owner, &id).await?;
    }
    let deadline = tokio::time::Instant::now() + up.settings().finish_wait;
    loop {
        let st = up.status(&owner, &id, Instant::now())?;
        match st.state {
            UploadState::Done => return Ok(Json(st).into_response()),
            UploadState::Failed => {
                let e = up.untold_failure(&owner, &id, Instant::now());
                let e = e.or(st.error).unwrap_or_else(|| "the fetch failed".into());
                return Err(ApiError::new(StatusCode::BAD_GATEWAY, e));
            }
            _ if tokio::time::Instant::now() >= deadline => {
                return Ok((StatusCode::ACCEPTED, Json(st)).into_response())
            }
            _ => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
}

/// Check the upload and queue its fetch on the session's machine; the fetch's answer is
/// recorded whenever it comes, whether or not a view still waits.
async fn start_fetch(state: &Shared, owner: &str, id: &str) -> Result<(), ApiError> {
    let st = state.clone();
    let (o, i) = (owner.to_owned(), id.to_owned());
    let complete = tokio::task::spawn_blocking(move || {
        Ok::<_, ApiError>(uploads(&st)?.check(&o, &i, Instant::now())?)
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    let up = uploads(state)?;
    let machine = state
        .registry()
        .holder(&complete.session_id, Instant::now())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "no online machine has that session now; try again once it is back",
            )
        })?;
    if !up.fetching(id, &machine, Instant::now()) {
        // Another finish got there first.
        return Ok(());
    }
    let command = Command::FetchUpload {
        upload_id: id.to_owned(),
        session_id: complete.session_id,
        name: complete.name,
        size: complete.size,
        sha256: complete.sha256,
    };
    let queued = state.registry().enqueue(&machine, command, Instant::now());
    let (cmd, rx) = match queued {
        Ok(q) => q,
        Err(e) => {
            up.fetched(id, Err(e.to_string()), Instant::now());
            // Told now, not by the next finish.
            up.untold_failure(owner, id, Instant::now());
            return Err(e.into());
        }
    };
    let (state, id) = (state.clone(), id.to_owned());
    let wait = up.settings().fetch_wait;
    tokio::spawn(async move {
        let outcome = match tokio::time::timeout(wait, rx).await {
            Ok(Ok(CommandResult {
                ok: true,
                path: Some(path),
                ..
            })) => Ok(path),
            Ok(Ok(r)) if r.ok => Err(format!("{machine}: the agent sent no path")),
            Ok(Ok(r)) => Err(format!(
                "{machine}: {}",
                r.error.unwrap_or_else(|| "the fetch failed".into())
            )),
            Ok(Err(_)) => Err(format!("{machine} dropped the fetch")),
            Err(_) => {
                state.registry().cancel(&cmd);
                Err(format!("{machine} did not fetch it in time"))
            }
        };
        if let Some(up) = &state.uploads {
            up.fetched(&id, outcome, Instant::now());
        }
    });
    Ok(())
}

/// `bytes=N-` (the only range an agent asks for, to pick up a cut fetch).
fn range_start(headers: &HeaderMap) -> Result<Option<u64>, ApiError> {
    let Some(v) = headers.get("range") else {
        return Ok(None);
    };
    v.to_str()
        .ok()
        .and_then(|v| v.trim().strip_prefix("bytes="))
        .and_then(|v| v.strip_suffix('-'))
        .and_then(|n| n.parse().ok())
        .map(Some)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "only `Range: bytes=N-` is served",
            )
        })
}

/// `GET /fleet/v1/uploads/{id}/content` (machine token): the file, for the machine it is for,
/// from `Range: bytes=N-` on when asked.
pub(super) async fn content(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let from = range_start(&headers)?;
    let (mut file, size) =
        uploads(&state)?.content(&p.name, &id, from.unwrap_or(0), Instant::now())?;
    let start = from.unwrap_or(0);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, Infallible>>(4);
    tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; 256 << 10];
        loop {
            match file.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if tx
                        .blocking_send(Ok(Bytes::copy_from_slice(&buf[..n])))
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
    });
    let body = Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    let mut resp = Response::new(body);
    let h = resp.headers_mut();
    h.insert(
        "content-type",
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert("content-length", HeaderValue::from(size - start));
    if from.is_some() {
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
        let range = format!("bytes {start}-{}/{size}", size.saturating_sub(1));
        if let Ok(v) = HeaderValue::from_str(&range) {
            resp.headers_mut().insert("content-range", v);
        }
    }
    Ok(resp)
}
