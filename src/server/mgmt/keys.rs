//! Client keys ([`crate::client_keys`]) over the management API. The management key (or a
//! dashboard session) is needed for reads too: names and usage are local operational detail.
//!
//! | Route | Answer |
//! |---|---|
//! | `GET /api/v1/keys` | `{keys, base_url, pool, recorded_since}`, keys oldest first |
//! | `POST /api/v1/keys {"name"}` | the new entry with `key`, the only time it is ever answered; 409 when the name is taken |
//! | `DELETE /api/v1/keys/{name}` | `{removed}`; 404 when there is none |
//!
//! An entry is `{name, client, created_at, last_used, last_24h, last_7d, last_30d}`; the last three
//! are `{requests, errors, tokens, sessions, est_subs}` from the request journal, counted from when
//! the key was made (an earlier key of the same name is not mixed in). `est_subs` estimates what it
//! used in subscriptions (1.0 = one account's whole 7-day window,
//! [`crate::analytics::projects::client_quota`]); `null` when no account's usage was sampled then.
//! `pool` is the same for everything the pool served, `{accounts, last_24h, last_7d, last_30d}`
//! with `accounts` its size. `last_used` is `null` when the journal holds none of its requests.
//! `recorded_since` is the time of the journal's oldest request (`null`: it is empty): a window that
//! begins before it holds, and estimates, only what came after.
//! `base_url` is what a client sets as `ANTHROPIC_BASE_URL`, `null` when the pool has no public
//! address with a trusted certificate ([`crate::fleet::server::Hosted::client_base_url`]).
//!
//! With `POOLTIME_FIXTURE_STATE` set, `GET` answers the fixture's `keys` document.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::response::Response;
use http::HeaderMap;
use serde_json::{json, Value};
use time::OffsetDateTime;

use super::views::round4;
use super::{bad, blocking, internal, ok, read_object, ts};
use crate::analytics::pool_of;
use crate::analytics::projects::{client_quota, ClientQuota};
use crate::client_keys::{self, AddError, ClientKey};
use crate::providers::anthropic::anthropic_error;
use crate::server::AppState;
use crate::store::journal::{self, ClientUsage};

const DAY: i64 = 24 * 3600;

fn time_of(unix: i64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp(unix).ok().map(ts)
}

/// The windows reported, by their name in the answer.
const WINDOWS: [(&str, i64); 3] = [
    ("last_24h", DAY),
    ("last_7d", 7 * DAY),
    ("last_30d", 30 * DAY),
];

/// The `i`th key's entry; `quota` has one item per window.
fn entry(k: &ClientKey, u: &ClientUsage, quota: &[ClientQuota], i: usize) -> Value {
    let mut v = json!({
        "name": k.name,
        "client": k.client(),
        "created_at": time_of(k.created_at),
        "last_used": u.last_seen.and_then(time_of),
    });
    for (w, (name, _)) in WINDOWS.iter().enumerate() {
        let mut win = json!(u.windows.get(w).copied().unwrap_or_default());
        // Finer than the pool's: one session can be a few hundredths of a percent.
        let est = quota
            .get(w)
            .and_then(|q| q.clients.get(i).copied().flatten());
        win["est_subs"] = json!(est.map(|e| (e * 1e6).round() / 1e6));
        v[*name] = win;
    }
    v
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
        let since = WINDOWS.map(|(_, secs)| now - secs);
        let clients: Vec<_> = keys.iter().map(|k| (k.client(), k.created_at)).collect();
        let quota = if keys.is_empty() {
            Vec::new()
        } else {
            client_quota(&a.store, now, &clients, &since)?
        };
        let oldest = a.store.read(journal::oldest)?;
        let entries = a.store.read(|c| {
            keys.iter()
                .enumerate()
                .map(|(i, k)| {
                    let u = journal::client_usage(c, &k.client(), k.created_at, &since)?;
                    Ok(entry(k, &u, &quota, i))
                })
                .collect::<anyhow::Result<Vec<_>>>()
        })?;
        let mut pool = json!({ "accounts": pool_of(&a.registry).len() });
        for (w, (name, _)) in WINDOWS.iter().enumerate() {
            pool[*name] = json!({ "est_subs": quota.get(w).and_then(|q| q.pool).map(round4) });
        }
        let recorded_since = oldest.and_then(time_of);
        anyhow::Ok(json!({ "keys": entries, "pool": pool, "recorded_since": recorded_since }))
    });
    match read.await {
        Ok(Ok(mut v)) => {
            v["base_url"] = json!(base_url(&app));
            ok(v)
        }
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
            let mut v = entry(&made, &ClientUsage::default(), &[], 0);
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
