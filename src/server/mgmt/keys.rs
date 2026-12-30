//! Client keys ([`crate::client_keys`]) over the management API. The management key (or a
//! dashboard session) is needed for reads too: names and usage are local operational detail.
//!
//! | Route | Answer |
//! |---|---|
//! | `GET /api/v1/keys` | `{keys, base_url}`, keys oldest first |
//! | `POST /api/v1/keys {"name"}` | the new entry with `key`, the only time it is ever answered; 409 when the name is taken |
//! | `DELETE /api/v1/keys/{name}` | `{removed}`; 404 when there is none |
//!
//! An entry is `{name, client, created_at, last_used, last_24h, last_7d}`; the last two are
//! `{requests, errors, tokens}` from the request journal, counted from when the key was made (an
//! earlier key of the same name is not mixed in). `last_used` is `null` when the journal holds
//! none of its requests. `base_url` is what a client sets as `ANTHROPIC_BASE_URL`, `null` when the
//! pool has no public address with a trusted certificate
//! ([`crate::fleet::server::Hosted::client_base_url`]).
//!
//! With `POOLTIME_FIXTURE_STATE` set, `GET` answers the fixture's `keys` document.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::response::Response;
use http::HeaderMap;
use serde_json::{json, Value};
use time::OffsetDateTime;

use super::{bad, blocking, internal, ok, read_object, ts};
use crate::client_keys::{self, AddError, ClientKey};
use crate::providers::anthropic::anthropic_error;
use crate::server::AppState;
use crate::store::journal::{self, ClientUsage};

const DAY: i64 = 24 * 3600;

fn time_of(unix: i64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp(unix).ok().map(ts)
}

fn entry(k: &ClientKey, u: &ClientUsage) -> Value {
    let window = |i: usize| json!(u.windows.get(i).copied().unwrap_or_default());
    json!({
        "name": k.name,
        "client": k.client(),
        "created_at": time_of(k.created_at),
        "last_used": u.last_seen.and_then(time_of),
        "last_24h": window(0),
        "last_7d": window(1),
    })
}

fn base_url(app: &AppState) -> Option<String> {
    app.fleet.as_ref().and_then(|f| f.client_base_url())
}

fn unusable(e: &anyhow::Error) -> Response {
    tracing::warn!(error = %format!("{e:#}"), "client keys could not be read or written");
    internal("could not read or write the client keys (see `pooltime logs`)")
}

pub(super) async fn keys_list(State(app): State<Arc<AppState>>) -> Response {
    if let Some(f) = app.fixture_state.as_ref().map(|f| &f["keys"]) {
        if !f.is_null() {
            return ok(f.clone());
        }
    }
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let a = app.clone();
    let read = blocking(move || {
        let keys = client_keys::list(&a.paths.home)?;
        a.store.read(|c| {
            keys.iter()
                .map(|k| {
                    let since = [now - DAY, now - 7 * DAY];
                    let u = journal::client_usage(c, &k.client(), k.created_at, &since)?;
                    Ok(entry(k, &u))
                })
                .collect::<anyhow::Result<Vec<_>>>()
        })
    });
    match read.await {
        Ok(Ok(keys)) => ok(json!({ "keys": keys, "base_url": base_url(&app) })),
        Ok(Err(e)) => unusable(&e),
        Err(r) => r,
    }
}

pub(super) async fn keys_add(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let body = match read_object(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(name) = body.get("name").and_then(Value::as_str).map(str::to_owned) else {
        return bad("name is required");
    };
    let (home, wanted) = (app.paths.home.clone(), name.clone());
    match blocking(move || client_keys::add(&home, &wanted)).await {
        Ok(Ok((key, made))) => {
            tracing::info!(name = %made.name, "client key added");
            let mut v = entry(&made, &ClientUsage::default());
            v["key"] = Value::String(key);
            v["base_url"] = json!(base_url(&app));
            ok(v)
        }
        Ok(Err(AddError::BadName)) => {
            bad("a key name is 1-64 characters of letters, digits, `-`, `_` or `.`")
        }
        Ok(Err(AddError::Taken)) => anthropic_error(
            409,
            "invalid_request_error",
            &format!("there is already a key called {name}: remove it first, or pick another name"),
        ),
        Ok(Err(AddError::Io(e))) => unusable(&e),
        Err(r) => r,
    }
}

pub(super) async fn keys_remove(
    State(app): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> Response {
    let (home, wanted) = (app.paths.home.clone(), name.clone());
    match blocking(move || client_keys::remove(&home, &wanted)).await {
        Ok(Ok(true)) => {
            tracing::info!(name = %name, "client key removed");
            ok(json!({ "removed": name }))
        }
        Ok(Ok(false)) => anthropic_error(404, "not_found_error", &format!("no key called {name}")),
        Ok(Err(e)) => unusable(&e),
        Err(r) => r,
    }
}
