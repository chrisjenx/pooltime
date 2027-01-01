//! The `GET /api/v1/status` document and the JSON views of accounts, counters, tuning and
//! mappings it is built from.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::response::Response;
use http::HeaderMap;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use time::OffsetDateTime;

use super::{blocking, identity_json, internal, ok, ts, ts_opt};
use crate::accounts::status::window_duration;
use crate::accounts::{
    AccountId, AccountMeta, AccountState, AccountStatus, Counters, TimedOverride, Window,
};
use crate::config::{Config, Paths};
use crate::health::states::{derive_health, expiring_since, warn_window};
use crate::models::Mapping;
use crate::routing::Tuning;
use crate::server::AppState;

/// What [`gather`] could say about an account's stored credentials (never the tokens).
#[derive(Debug, Clone, PartialEq)]
pub enum CredsInfo {
    /// No `credentials.json`: never logged in (or logged out).
    Missing,
    /// The file exists but cannot be used (corrupt).
    Unreadable,
    Present {
        expires_at: Option<OffsetDateTime>,
        refresh_expires_at: Option<OffsetDateTime>,
        /// Subscription plan saved at sign-in (e.g. `max`), when the provider reported one.
        plan: Option<String>,
        /// Provider rate tier saved at sign-in (e.g. `default_claude_max_20x`).
        tier: Option<String>,
    },
}

/// Everything [`build_status`] shows for one account.
#[derive(Debug, Clone)]
pub struct AccountView {
    pub meta: AccountMeta,
    /// The one state shown (availability plus the `expiring` / `erroring` health layer).
    pub status: AccountStatus,
    /// Whether its routing availability is `ready` (true for every `expiring` account, and for an
    /// `erroring` one unless it is also rate-limited): `pool.available` counts these.
    pub available: bool,
    /// When the account entered `status`: latest timeline row; for `expiring` the start of the
    /// warn window, for `erroring` the first failure of the streak. `None` if unknown.
    pub status_since: Option<OffsetDateTime>,
    pub state: AccountState,
    pub creds: CredsInfo,
    pub in_flight: u32,
    pub sessions: u32,
}

#[derive(Debug, Clone)]
pub struct StatusInputs {
    pub accounts: Vec<AccountView>,
    pub tuning: Tuning,
    pub mapping_enabled: bool,
    pub mappings: Vec<Mapping>,
    /// `from` families of mappings whose target is missing ([`crate::models::ModelTable::inert_mappings`]).
    pub inert_mappings: Vec<String>,
    /// Login-expiry warn window (`alerts.warn_days[0]`), for the banner `counts`.
    pub expiry_warn: time::Duration,
}

pub(super) fn round4(x: f64) -> f64 {
    // `+ 0.0`: the sum of nothing is -0.0, which would be shown with its sign.
    (x * 10_000.0).round() / 10_000.0 + 0.0
}

/// Headroom left in the account-wide 7-day window (`1 - utilization`), `None` when unknown.
pub(super) fn seven_day_left(windows: &[Window]) -> Option<f64> {
    let week = time::Duration::days(7);
    windows
        .iter()
        .find(|w| w.model.is_none() && window_duration(&w.key) == Some(week))
        .map(|w| round4(1.0 - w.utilization.clamp(0.0, 1.0)))
}

/// Share used of the account-wide 7-day window (`utilization`), `None` when unknown. The
/// presentation twin of [`seven_day_left`]: the two always add up to 1.
pub(super) fn seven_day_used(windows: &[Window]) -> Option<f64> {
    seven_day_left(windows).map(|left| round4(1.0 - left))
}

/// The classified reason behind a non-ready status (`None` when ready).
pub(super) fn reason_of(v: &AccountView, now: OffsetDateTime) -> Option<String> {
    match &v.status {
        AccountStatus::Ready => None,
        AccountStatus::NeedsLogin => Some(
            match &v.creds {
                CredsInfo::Missing => "never_logged_in",
                CredsInfo::Unreadable => "credentials_unreadable",
                CredsInfo::Present { .. } if v.state.dead_refresh_fp.is_some() => {
                    "refresh_token_dead"
                }
                CredsInfo::Present { .. } if v.state.unverified => "state_unreadable",
                CredsInfo::Present {
                    refresh_expires_at: Some(t),
                    ..
                } if *t <= now => "refresh_token_expired",
                CredsInfo::Present { .. } => "credentials_unavailable",
            }
            .to_string(),
        ),
        AccountStatus::RateLimited {
            window: Some(w), ..
        } => Some(format!("quota:{w}")),
        AccountStatus::RateLimited { window: None, .. } => Some("quota".into()),
        AccountStatus::Billing => Some("billing".into()),
        AccountStatus::AccessDenied { .. } => Some("access_denied".into()),
        AccountStatus::Expiring { .. } => Some("refresh_token_expiring".into()),
        AccountStatus::Erroring { class, .. } => Some(class.clone()),
    }
}

pub(super) fn override_json(o: &TimedOverride) -> Value {
    json!({ "weight": o.weight, "until": ts(o.until) })
}

pub(super) fn account_json(v: &AccountView, now: OffsetDateTime) -> Value {
    let dead = v.status == AccountStatus::NeedsLogin;
    // A dead account never shows leftover usage as headroom (INV §10).
    let windows: &[Window] = match (&v.state.snapshot, dead) {
        (Some(s), false) => &s.windows,
        _ => &[],
    };
    let until = match &v.status {
        AccountStatus::RateLimited { until, .. }
        | AccountStatus::AccessDenied { until }
        | AccountStatus::Expiring { expires_at: until } => Some(*until),
        _ => None,
    };
    let (class, count) = match &v.status {
        AccountStatus::Erroring { class, count } => (Some(class.as_str()), Some(*count)),
        _ => (None, None),
    };
    let active = v.meta.weight_override.as_ref().filter(|o| o.until > now);
    let (expires_at, refresh_expires_at, plan, tier) = match &v.creds {
        CredsInfo::Present {
            expires_at,
            refresh_expires_at,
            plan,
            tier,
        } => (
            *expires_at,
            *refresh_expires_at,
            plan.as_deref(),
            tier.as_deref(),
        ),
        _ => (None, None, None, None),
    };
    // Usage freshness follows the windows: nothing for a dead account (INV §10).
    let snap = v.state.snapshot.as_ref().filter(|_| !dead);
    let check = v.state.usage_check.as_ref();
    json!({
        "id": v.meta.id.as_str(),
        "provider": v.meta.provider.as_str(),
        "status": v.status.label(),
        "status_since": ts_opt(v.status_since),
        "reason": reason_of(v, now),
        "until": ts_opt(until),
        "class": class,
        "count": count,
        "priority": v.meta.priority,
        "weight": v.meta.weight,
        "weight_override": active.map(override_json),
        "effective_weight": active.map_or(v.meta.weight, |o| o.weight),
        "windows": windows.iter().map(|w| json!({
            "key": w.key,
            "model": w.model,
            "utilization": w.utilization,
            "reset": ts_opt(w.reset),
            "reset_estimated": w.reset_synthetic,
        })).collect::<Vec<_>>(),
        "seven_day_left": seven_day_left(windows),
        "seven_day_used": seven_day_used(windows),
        "expires_at": ts_opt(expires_at),
        "refresh_expires_at": ts_opt(refresh_expires_at),
        "identity": identity_json(&v.meta.identity),
        "plan": plan,
        "tier": tier,
        "in_flight": v.in_flight,
        "sessions": v.sessions,
        "last_used_at": ts_opt(v.state.last_used_at),
        "usage_updated_at": ts_opt(snap.map(|s| s.updated_at)),
        "unified_status": snap.and_then(|s| s.unified_status.as_deref()),
        "usage_check": check.map(|c| json!({
            "at": ts(c.at),
            "ok": c.ok,
            "error": c.error,
        })),
        "counters": {
            "window_started_at": ts_opt(v.state.window_started_at),
            "window": counters_json(&v.state.window_counters),
            "lifetime": counters_json(&v.state.lifetime),
        },
        "last_error": v.state.last_error.as_ref().map(|e| json!({
            "at": ts(e.at),
            "reason": e.reason.detail(),
        })),
    })
}

/// Request and token counts (never content).
pub(super) fn counters_json(c: &Counters) -> Value {
    json!({
        "requests": c.requests,
        "successes": c.successes,
        "errors": c.errors,
        "input_tokens": c.input_tokens,
        "output_tokens": c.output_tokens,
        "cache_read": c.cache_read,
        "cache_write": c.cache_write,
    })
}

pub(super) fn tuning_json(t: &Tuning) -> Value {
    json!({
        "five_hour_exp": t.five_hour_exp,
        "min_headroom": t.min_headroom,
        "headroom_taper_start": t.headroom_taper_start,
    })
}

/// The mapping block; a row whose target is missing (`inert`, by `from` family) carries
/// `"inert": true` (it falls back to passthrough until the target exists).
pub(super) fn mapping_json(enabled: bool, mappings: &[Mapping], inert: &[String]) -> Value {
    let rows: Vec<Value> = mappings
        .iter()
        .map(|m| {
            let mut v = serde_json::to_value(m).unwrap_or(Value::Null);
            if inert.contains(&m.from) {
                v["inert"] = json!(true);
            }
            v
        })
        .collect();
    json!({ "enabled": enabled, "mappings": rows })
}

/// `from` families of the table's inert mappings.
pub(super) fn inert_families(t: &crate::models::ModelTable) -> Vec<String> {
    t.inert_mappings()
        .into_iter()
        .map(|m| m.from.clone())
        .collect()
}

/// The dashboard banner's numbers ("N accounts need login · M expire today"): `needs_login`
/// accounts; `expiring` = every other account whose known login expiry is within the warn
/// window (whatever state it shows, e.g. also rate-limited); `expiring_today` = those within
/// 24 h (or passed). An unknown expiry never counts.
pub(super) fn banner_counts(inputs: &StatusInputs, now: OffsetDateTime) -> Value {
    let needs_login = inputs
        .accounts
        .iter()
        .filter(|v| v.status == AccountStatus::NeedsLogin)
        .count();
    let left: Vec<time::Duration> = inputs
        .accounts
        .iter()
        .filter(|v| v.status != AccountStatus::NeedsLogin)
        .filter_map(|v| match v.creds {
            CredsInfo::Present {
                refresh_expires_at: Some(t),
                ..
            } => Some(t - now),
            _ => None,
        })
        .filter(|d| *d <= inputs.expiry_warn)
        .collect();
    json!({
        "needs_login": needs_login,
        "expiring_today": left.iter().filter(|d| **d <= time::Duration::DAY).count(),
        "expiring": left.len(),
    })
}

/// The `GET /api/v1/status` document at `now`. Pure: no clock, no I/O.
///
/// `pool.seven_day_left_total` counts one account as one subscription (spec §5): the sum of the
/// accounts' 7-day headroom, where an account with no known 7-day window (including every
/// account that needs login) contributes nothing. `pool.seven_day_used_total` is its mirror, what
/// the dashboard, `pooltime status` and the status line present: the accounts' 7-day usage
/// summed, so it is always `pool.accounts - seven_day_left_total`, "N of `pool.accounts`
/// subscriptions used". An account with no known 7-day window counts as fully used (it has no
/// headroom), exactly as it counts as empty in the headroom total, which keeps the figure in
/// step with the weekly burn.
pub fn build_status(inputs: &StatusInputs, now: OffsetDateTime) -> Value {
    let accounts: Vec<Value> = inputs
        .accounts
        .iter()
        .map(|v| account_json(v, now))
        .collect();
    let total: f64 = accounts
        .iter()
        .filter_map(|a| a["seven_day_left"].as_f64())
        .sum();
    let used: f64 = accounts
        .iter()
        .map(|a| a["seven_day_used"].as_f64().unwrap_or(1.0))
        .sum();
    let available = inputs.accounts.iter().filter(|v| v.available).count();
    json!({
        "accounts": accounts,
        "pool": {
            "seven_day_left_total": round4(total),
            "seven_day_used_total": round4(used),
            "accounts": inputs.accounts.len(),
            "available": available,
        },
        "counts": banner_counts(inputs, now),
        "expiry_warn_secs": inputs.expiry_warn.whole_seconds(),
        "tuning": tuning_json(&inputs.tuning),
        "mapping": mapping_json(inputs.mapping_enabled, &inputs.mappings, &inputs.inert_mappings),
        "version": env!("CARGO_PKG_VERSION"),
        "now": ts(now),
    })
}

/// Latest timeline row of `account`, when it is a move *into* `label`.
pub(super) fn status_since(
    app: &AppState,
    account: &AccountId,
    label: &str,
) -> Option<OffsetDateTime> {
    let account = account.to_string();
    let row = app
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT ts, to_state FROM timeline WHERE account = ?1 ORDER BY rowid DESC LIMIT 1",
                [account],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?)
        })
        .map_err(|e| tracing::warn!(error = %format!("{e:#}"), "timeline read failed"))
        .ok()??;
    (row.1 == label)
        .then(|| OffsetDateTime::from_unix_timestamp(row.0).ok())
        .flatten()
}

/// Read the live state `build_status` needs. Statuses are re-derived against the clock first, so
/// a cooldown that just ended (or credentials that just vanished) is reflected, and recorded in
/// the timeline, before `status_since` is read.
pub async fn gather(app: &Arc<AppState>, now: OffsetDateTime) -> Result<StatusInputs, Response> {
    try_gather(app, now).await.map_err(|e| {
        tracing::error!(error = %e, "management task failed");
        internal("internal error")
    })
}

/// [`gather`] with the failure itself (a blocking task that panicked or was cancelled), logged
/// by nobody: for callers that log it their own way.
pub async fn try_gather(
    app: &Arc<AppState>,
    now: OffsetDateTime,
) -> Result<StatusInputs, tokio::task::JoinError> {
    let a = app.clone();
    let metas = tokio::task::spawn_blocking(move || {
        a.registry
            .list()
            .into_iter()
            .map(|meta| {
                let creds = match a.registry.read_creds(&meta.id) {
                    Ok(Some(c)) => CredsInfo::Present {
                        expires_at: c.expires_at,
                        refresh_expires_at: c.refresh_expires_at,
                        plan: c.plan,
                        tier: c.tier,
                    },
                    Ok(None) => CredsInfo::Missing,
                    Err(_) => CredsInfo::Unreadable,
                };
                a.state
                    .reevaluate(&meta.id, matches!(creds, CredsInfo::Present { .. }), now);
                (meta, creds)
            })
            .collect::<Vec<_>>()
    })
    .await?;
    if let Err(e) = app.state.flush().await {
        tracing::warn!(error = %format!("{e:#}"), "state flush failed before status read");
    }
    let a = app.clone();
    let warn = warn_window(&app.cfg.alerts.warn_days);
    let accounts = tokio::task::spawn_blocking(move || {
        metas
            .into_iter()
            .map(|(meta, creds)| {
                let availability =
                    a.state
                        .status(&meta.id, matches!(creds, CredsInfo::Present { .. }), now);
                let available = availability == AccountStatus::Ready;
                let erroring = a.state.erroring(&meta.id, now);
                let refresh_expires_at = match &creds {
                    CredsInfo::Present {
                        refresh_expires_at, ..
                    } => *refresh_expires_at,
                    _ => None,
                };
                let status = derive_health(
                    availability,
                    erroring.as_ref(),
                    refresh_expires_at,
                    warn,
                    now,
                );
                // The health layer's states are not in the timeline: their start is known here.
                let since = match &status {
                    AccountStatus::Expiring { expires_at } => {
                        Some(expiring_since(*expires_at, warn))
                    }
                    AccountStatus::Erroring { .. } => erroring.map(|e| e.since),
                    s => status_since(&a, &meta.id, s.label()),
                };
                AccountView {
                    status_since: since,
                    available,
                    state: a.state.state(&meta.id, now),
                    in_flight: a.reservations.in_flight(&meta.id),
                    sessions: a.sessions.active_count(&meta.id, now),
                    meta,
                    status,
                    creds,
                }
            })
            .collect::<Vec<_>>()
    })
    .await?;
    let (mapping_enabled, mappings, inert_mappings) = {
        let models = app.models.read().unwrap_or_else(|e| e.into_inner());
        (
            models.mapping_enabled(),
            models.mappings().to_vec(),
            inert_families(&models),
        )
    };
    Ok(StatusInputs {
        accounts,
        tuning: app.tuning(),
        mapping_enabled,
        mappings,
        inert_mappings,
        expiry_warn: warn,
    })
}

pub(crate) async fn status(
    State(app): State<Arc<AppState>>,
    peer: crate::server::auth::Peer,
    headers: HeaderMap,
) -> Response {
    if let Some(fixture) = &app.fixture_state {
        return ok(fixture.clone());
    }
    let now = OffsetDateTime::now_utc();
    let inputs = match gather(&app, now).await {
        Ok(inputs) => inputs,
        Err(r) => return r,
    };
    let mut v = build_status(&inputs, now);
    if let Value::Object(o) = &mut v {
        o.insert(
            "network".into(),
            network_json(&app.upstream.dns().outages()),
        );
    }
    // Local paths (data dir, profile dirs) are for the key holder only; the pool view stays open.
    if super::is_admin(&app, &headers, peer) {
        let paths = app.paths.clone();
        let (profiles, storage) =
            match blocking(move || (profiles_on_file(&paths), storage_json(&paths))).await {
                Ok(x) => x,
                Err(r) => return r,
            };
        if let Value::Object(o) = &mut v {
            o.insert("profiles".into(), profiles);
            o.insert("storage".into(), storage);
        }
    }
    ok(v)
}

/// `network.dns_down`: upstream hosts whose DNS lookups have failed for
/// [`crate::dnswatch::DNS_PERSISTENT_AFTER`] or more (no account is blamed for them).
pub(super) fn network_json(outages: &[crate::dnswatch::DnsOutage]) -> Value {
    json!({
        "dns_down": outages
            .iter()
            .map(|o| json!({ "host": o.host, "since": ts(o.since) }))
            .collect::<Vec<_>>(),
    })
}

/// The connected Claude Code profiles as recorded in `config.toml` (`connect` keeps it current;
/// the startup copy in `AppState::cfg` would go stale). An unreadable config is `null` (unknown),
/// distinct from `[]` (none connected). Only the path is logged: parse errors quote file content.
pub(super) fn profiles_on_file(paths: &Paths) -> Value {
    match Config::load_file(paths) {
        Ok(c) => Value::Array(
            c.profiles
                .iter()
                .map(|p| json!({ "id": p.id, "settings_dir": p.settings_dir.to_string_lossy() }))
                .collect(),
        ),
        Err(_) => {
            tracing::warn!(path = %paths.config.display(), "could not read config.toml for status");
            Value::Null
        }
    }
}

/// Data dir and the bytes held by the database (with its WAL/SHM files) and the logs.
pub(crate) fn storage_json(paths: &Paths) -> Value {
    let db: u64 = ["", "-wal", "-shm"]
        .iter()
        .map(|suffix| {
            let mut p = paths.db.clone().into_os_string();
            p.push(suffix);
            fs::metadata(PathBuf::from(p)).map_or(0, |m| m.len())
        })
        .sum();
    json!({
        "home": paths.home.to_string_lossy(),
        "db_bytes": db,
        "logs_bytes": dir_size(&paths.logs),
    })
}

pub(super) fn dir_size(p: &std::path::Path) -> u64 {
    let Ok(rd) = fs::read_dir(p) else {
        return 0;
    };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}
