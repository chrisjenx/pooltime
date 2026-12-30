//! `/fleet/v1/sync/{profile}` and `/fleet/v1/secrets`: config bundles and secrets for agents,
//! and `/fleet/v1/secrets/login`, the fleet account's Bitwarden login for `pooltime secrets`
//! ([`super::super::sync`]). Machine tokens only; a revoked machine's token fails, so it gets
//! neither. Bodies and secret values are never logged.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use serde::Deserialize;

use super::{authorize, internal, json_body, ApiError, Shared};
use crate::fleet::proto::{
    SecretAdoptAnswer, SecretAdoptRequest, SecretsAnswer, SecretsLogin, SecretsLoginAnswer,
    SecretsLoginShareAnswer, SyncIndex, SyncOutcome, SyncPush, SyncPushAnswer,
};
use crate::fleet::server::auth::Role;
use crate::fleet::server::sync::SyncStore;
use crate::fleet::server::FleetState;

/// A push carries base64 bodies of at most 1 MiB each.
const PUSH_LIMIT: usize = 64 << 20;
/// An adopted sign-in: a few short values.
const ADOPT_LIMIT: usize = 64 << 10;
/// At most this many names per adopted sign-in, each value at most [`MAX_VALUE`] bytes.
const MAX_NAMES: usize = 16;
const MAX_VALUE: usize = 8 << 10;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/fleet/v1/sync/{profile}",
            get(pull)
                .post(push)
                .layer(axum::extract::DefaultBodyLimit::max(PUSH_LIMIT)),
        )
        .route("/fleet/v1/secrets", get(secrets))
        .route(
            "/fleet/v1/secrets/adopt",
            post(adopt).layer(axum::extract::DefaultBodyLimit::max(ADOPT_LIMIT)),
        )
        .route(
            "/fleet/v1/secrets/login",
            get(login)
                .put(share_login)
                .layer(axum::extract::DefaultBodyLimit::max(ADOPT_LIMIT)),
        )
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

/// `POST /fleet/v1/secrets/adopt`: a sign-in a machine's agent read from one of its
/// command-line tools (`pooltime agent credentials adopt`), stored as secrets every machine that
/// takes secrets gets. Only a machine the owner allowed (`pooltime server secret allow-adopt`)
/// may, so a stolen machine token alone can't put values in every machine's settings. The body
/// holds credentials: never logged (names only).
async fn adopt(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SecretAdoptAnswer>, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let store = store(&state)?.clone();
    let req: SecretAdoptRequest =
        json_body(&body, r#"{"tool": "gh", "values": {"GH_TOKEN": "…"}}"#)?;
    let bad = |m: String| ApiError::new(StatusCode::BAD_REQUEST, m);
    if req.tool.is_empty()
        || req.tool.len() > 40
        || !req
            .tool
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(bad("a tool name is 1 to 40 letters, digits, - or _".into()));
    }
    if req.values.is_empty() || req.values.len() > MAX_NAMES {
        return Err(bad(format!(
            "an adopted sign-in has 1 to {MAX_NAMES} names"
        )));
    }
    for (name, value) in &req.values {
        if !crate::fleet::sync::valid_secret_name(name) {
            return Err(bad(format!(
                "{name}: not a name a secret may have (an environment variable name, not one that changes what programs run)"
            )));
        }
        if value.is_empty()
            || value.len() > MAX_VALUE
            || value.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(bad(format!(
                "{name}: a value is one word of at most {MAX_VALUE} bytes"
            )));
        }
    }
    let (s2, machine) = (store.clone(), p.name.clone());
    let allowed = tokio::task::spawn_blocking(move || s2.may_adopt_secrets(&machine))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    if !allowed {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!(
                "{} may not publish its sign-ins: on the fleet server, pooltime server secret allow-adopt {}",
                p.name, p.name
            ),
        ));
    }
    let (machine, tool) = (p.name.clone(), req.tool.clone());
    let done = tokio::task::spawn_blocking(move || {
        store.adopt_secrets(&machine, &tool, &req.values, crate::util::now_ms())
    })
    .await
    .map_err(|e| internal(e.into()))?
    .map_err(|e| bad(e.to_string()))?;
    if !done.changed.is_empty() {
        tracing::info!(machine = %p.name, tool = %req.tool, names = ?done.changed, "secrets: sign-in adopted");
    }
    Ok(Json(SecretAdoptAnswer {
        changed: done.changed,
        unchanged: done.unchanged,
        kept: done.kept,
    }))
}

/// `GET /fleet/v1/secrets/login`: the fleet account's Bitwarden login, which the machine's agent
/// saves for `pooltime secrets` (`login: null` when the server holds none, and the agent takes
/// out the copy it saved). Machine tokens only. Never logged.
async fn login(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<SecretsLoginAnswer>, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let store = store(&state)?.clone();
    // Only to a machine that says it takes it: a token of a light, opted-out or non-macOS
    // machine (or one that hasn't reported yet) gets nothing.
    if !state.takes_secrets_login(&p.name) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, NOT_TAKEN));
    }
    let machine = p.name.clone();
    let (got, first) = tokio::task::spawn_blocking(move || {
        let got = store.secrets_login()?;
        let first = match &got {
            Some((_, at)) => store.note_login_fetch(&machine, *at)?,
            None => false,
        };
        anyhow::Ok((got, first))
    })
    .await
    .map_err(|e| internal(e.into()))?
    .map_err(internal)?;
    if first {
        tracing::info!(machine = %p.name, "secrets: Bitwarden login handed out");
    }
    Ok(Json(match got {
        Some((login, updated_ms)) => SecretsLoginAnswer {
            login: Some(login),
            updated_ms,
        },
        None => SecretsLoginAnswer::default(),
    }))
}

/// What `PUT /fleet/v1/secrets/login` says to a login of another account than the server's.
pub const OTHER_ACCOUNT: &str = "the fleet server has another Bitwarden account's login: a \
     machine may only send one of the same account; to switch accounts, on the fleet server: \
     pooltime server secrets-login set";

/// What `GET /fleet/v1/secrets/login` says to a machine whose last report doesn't take the login.
pub const NOT_TAKEN: &str = "this machine's last report doesn't take the fleet's Bitwarden login \
     (a light, opted-out or non-macOS machine, or none reported yet)";

/// `PUT /fleet/v1/secrets/login`: a machine shares the login it has (`pooltime secrets share`),
/// so the owner seeds the server without typing it again. Only a machine the owner allowed to
/// publish its sign-ins (`pooltime server secret allow-adopt`) may: whoever sets this login
/// chooses what every machine's deploys read. The server can't check that a login works (that
/// needs Bitwarden; `share` checks it before sending), so a well-formed one isn't enough: once
/// the server has a login, a machine may only send another of the same account (a rotated
/// key or password), never switch the fleet to another account. That is the owner's, on the
/// server (`pooltime server secrets-login set`). The body holds credentials: never logged.
async fn share_login(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SecretsLoginShareAnswer>, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    let store = store(&state)?.clone();
    let req: SecretsLogin = json_body(
        &body,
        r#"{"client_id": "…", "client_secret": "…", "password": "…"}"#,
    )?;
    crate::fleet::server::sync::check_login(&req)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let (s2, machine) = (store.clone(), p.name.clone());
    let allowed = tokio::task::spawn_blocking(move || s2.may_adopt_secrets(&machine))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    if !allowed {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!(
                "{} may not share the Bitwarden login: on the fleet server, pooltime server \
                 secret allow-adopt {} (or set it there: pooltime server secrets-login set)",
                p.name, p.name
            ),
        ));
    }
    let machine = p.name.clone();
    let changed = tokio::task::spawn_blocking(move || {
        if let Some((now, _)) = store.secrets_login()? {
            if !crate::fleet::server::sync::same_account(&now, &req) {
                return anyhow::Ok(None);
            }
        }
        store
            .set_secrets_login(&req, &machine, crate::util::now_ms())
            .map(Some)
    })
    .await
    .map_err(|e| internal(e.into()))?
    .map_err(internal)?
    .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, OTHER_ACCOUNT))?;
    if changed {
        tracing::info!(machine = %p.name, "secrets: Bitwarden login shared");
    }
    Ok(Json(SecretsLoginShareAnswer { changed }))
}
