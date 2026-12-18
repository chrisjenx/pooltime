//! `/fleet/v1/sync/{profile}` and `/fleet/v1/secrets`: config bundles and secrets for agents
//! ([`super::super::sync`]). Machine tokens only; a revoked machine's token fails, so it gets
//! neither. Bodies and secret values are never logged.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use bytes::Bytes;
use serde::Deserialize;

use super::{authorize, internal, json_body, ApiError, Shared};
use crate::fleet::proto::{SecretsAnswer, SyncIndex, SyncOutcome, SyncPush, SyncPushAnswer};
use crate::fleet::server::auth::Role;
use crate::fleet::server::sync::SyncStore;
use crate::fleet::server::FleetState;

/// A push carries base64 bodies of at most 1 MiB each.
const PUSH_LIMIT: usize = 64 << 20;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/fleet/v1/sync/{profile}",
            get(pull)
                .post(push)
                .layer(axum::extract::DefaultBodyLimit::max(PUSH_LIMIT)),
        )
        .route("/fleet/v1/secrets", get(secrets))
}

fn store(state: &FleetState) -> Result<&SyncStore, ApiError> {
    state.sync.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "this fleet server keeps no config (update pooltime on it)",
        )
    })
}

/// A valid profile id that `machine` reported serving: a token can't fill the store with
/// bundles of made-up profiles.
fn profile_ok(state: &FleetState, machine: &str, profile: &str) -> Result<(), ApiError> {
    if !crate::fleet::sync::valid_profile(profile) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "not a profile id"));
    }
    if !state
        .reported_profiles(machine)
        .iter()
        .any(|p| p == profile)
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "this machine hasn't reported serving that profile (yet)",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    since: u64,
    #[serde(default)]
    limit: usize,
}

/// `GET /fleet/v1/sync/{profile}?since=N[&limit=M]`: files written after `N`, a page at a time.
async fn pull(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(profile): Path<String>,
    Query(q): Query<Since>,
) -> Result<Json<SyncIndex>, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let store = store(&state)?.clone();
    profile_ok(&state, &p.name, &profile)?;
    let idx = tokio::task::spawn_blocking(move || store.since(&profile, q.since, q.limit))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    Ok(Json(idx))
}

/// `POST /fleet/v1/sync/{profile}`: write changes, one outcome each.
async fn push(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(profile): Path<String>,
    body: Bytes,
) -> Result<Json<SyncPushAnswer>, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let store = store(&state)?.clone();
    profile_ok(&state, &p.name, &profile)?;
    let req: SyncPush = json_body(&body, "a sync push")?;
    let machine = p.name.clone();
    let prof = profile.clone();
    let outcomes = tokio::task::spawn_blocking(move || {
        store.push(&prof, &machine, &req.changes, crate::util::now_ms())
    })
    .await
    .map_err(|e| internal(e.into()))?
    .map_err(internal)?;
    let conflicts = outcomes
        .iter()
        .filter(|o| matches!(o, SyncOutcome::Won { .. } | SyncOutcome::Lost { .. }))
        .count();
    if conflicts > 0 {
        tracing::info!(machine = %p.name, profile = %profile, conflicts, "config sync: conflict copies kept");
    }
    Ok(Json(SyncPushAnswer { outcomes }))
}

/// `GET /fleet/v1/secrets`: the secrets this machine gets, to put in its settings' `env`.
async fn secrets(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<SecretsAnswer>, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let store = store(&state)?.clone();
    let secrets = tokio::task::spawn_blocking(move || store.secrets_for(&p.name))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    Ok(Json(SecretsAnswer { secrets }))
}
