//! `/fleet/v1/app`: the phone app of this server's release ([`super::super::app`]), for the phones
//! joined to it.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use super::super::app::AppAnswer;
use super::super::auth::Role;
use super::{authorize, internal, ApiError, Shared, FILE_SIZE_HEADER};

/// `GET /fleet/v1/app` (views): the app this server can hand out now, if any.
pub(super) async fn offered(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<AppAnswer>, ApiError> {
    authorize(&state, &headers, Role::View)?;
    Ok(Json(state.app.answer()))
}

#[derive(Deserialize)]
pub(super) struct Part {
    #[serde(default)]
    offset: u64,
    len: u64,
}

/// `GET /fleet/v1/app/{version}?offset=&len=` (views): a part of that app, its whole size in
/// `x-pooltime-size`. 404 when this server has another version by now.
pub(super) async fn part(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(version): Path<String>,
    Query(q): Query<Part>,
) -> Result<Response, ApiError> {
    authorize(&state, &headers, Role::View)?;
    let app = state.app.clone();
    let read = tokio::task::spawn_blocking(move || app.part(&version, q.offset, q.len))
        .await
        .map_err(|e| internal(e.into()))?;
    match read {
        Ok(Some((bytes, size))) => {
            let mut resp = ([("content-type", "application/octet-stream")], bytes).into_response();
            resp.headers_mut()
                .insert(FILE_SIZE_HEADER, HeaderValue::from(size));
            Ok(resp)
        }
        Ok(None) => Err(gone()),
        Err(e) => {
            tracing::warn!("the kept phone app can't be read: {e:#}");
            state.app.forget();
            Err(gone())
        }
    }
}

fn gone() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "the fleet server doesn't have this version of the app any more",
    )
}
