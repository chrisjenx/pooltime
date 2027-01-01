//! Claude Code profiles pointed at a pool on another machine (`pooltime connect --remote URL`),
//! and the two ways back: this machine's pool (`connect --local`) and no pool at all
//! (`connect --direct`, Claude Code's own login).
//!
//! A remote-pointed profile is *not* recorded in `config.toml`'s `[[profiles]]`: those are the
//! profiles this machine's daemon keeps in sync (and `service uninstall` releases), and a local
//! daemon must never pull a remote-pointed profile back to itself. It is recorded instead in
//! `run/remote-profiles.json` (id, settings dir, base URL; never the token), which `doctor` reads
//! to know which pool to report on. The status line does not: it takes the pool's address from the
//! profile's own settings ([`pool_url`]), which Claude Code uses too, so a record that is missing
//! or out of date can't make it report the wrong pool.
//!
//! The `env` override uses the same snapshot machinery as a local connect
//! ([`super::settings_env::apply`]): the user's own values are saved once, so `--direct` (or a
//! plain disconnect) restores exactly what was there before any pool.
//!
//! Reachability for the status line: the status line itself makes no network call (it runs on
//! every refresh with a 150 ms budget). It reads `run/remote-health.json`; when that is older than
//! [`PROBE_EVERY`] it starts a detached `pooltime statusline --probe-remote` (at most one per
//! [`PROBE_EVERY`]), which checks the `/health` of each pool in use and rewrites the file.
//!
//! Nothing here logs or prints a token.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::connect::{current_context, deregister, unregister_mcp};
use super::pins::max_context;
use super::safe_write::{read_top_key, read_top_key_checked};
use super::settings_env::{apply, EnvBlock};
use super::{disconnect, patch_json, Profile};
use crate::config::Paths;
use crate::fsutil::WriteOutcome;

/// `run/remote-profiles.json`: the profiles pointed at a remote pool.
pub const RECORDS_FILE: &str = "remote-profiles.json";
/// `run/remote-health.json`: the last reachability check of each remote pool.
pub const HEALTH_FILE: &str = "remote-health.json";
/// Touched when the status line starts a probe, so it starts at most one per [`PROBE_EVERY`].
const PROBE_STAMP: &str = "remote-probe.stamp";
/// How often the status line has a remote pool checked.
pub const PROBE_EVERY: Duration = Duration::from_secs(30);
/// A check older than this is not shown (the status line says `remote pool ?`).
pub const HEALTH_STALE_AFTER: Duration = Duration::from_secs(120);
/// Bound on each request to a remote pool.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

const BASE_URL_KEY: &str = "ANTHROPIC_BASE_URL";
const AUTH_TOKEN_KEY: &str = "ANTHROPIC_AUTH_TOKEN";

/// One profile pointed at a remote pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProfile {
    pub id: String,
    pub settings_dir: PathBuf,
    pub base_url: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Records {
    #[serde(default)]
    profiles: Vec<RemoteProfile>,
}

fn records_path(paths: &Paths) -> PathBuf {
    paths.run.join(RECORDS_FILE)
}

/// Every recorded remote-pointed profile (empty when there is no file or it is unreadable).
pub fn records(paths: &Paths) -> Vec<RemoteProfile> {
    std::fs::read(records_path(paths))
        .ok()
        .and_then(|b| serde_json::from_slice::<Records>(&b).ok())
        .map(|r| r.profiles)
        .unwrap_or_default()
}

/// The record for profile `id`, if it is pointed at a remote pool.
pub fn record_for(paths: &Paths, id: &str) -> Option<RemoteProfile> {
    records(paths).into_iter().find(|r| r.id == id)
}

fn save_records(paths: &Paths, list: Vec<RemoteProfile>) -> anyhow::Result<()> {
    let path = records_path(paths);
    if list.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", path.display()))
            }
            _ => Ok(()),
        };
    }
    crate::fsutil::create_private_dir(&paths.run)
        .with_context(|| format!("creating {}", paths.run.display()))?;
    let mut body = serde_json::to_vec_pretty(&Records { profiles: list })?;
    body.push(b'\n');
    crate::fsutil::atomic_write(&path, &body, 0o600)
        .with_context(|| format!("writing {}", path.display()))
}

/// Record (or update) `r` by id.
pub fn record(paths: &Paths, r: RemoteProfile) -> anyhow::Result<()> {
    let _one = crate::config::config_write_lock();
    let mut list = records(paths);
    list.retain(|e| e.id != r.id);
    list.push(r);
    list.sort_by(|a, b| a.id.cmp(&b.id));
    save_records(paths, list)
}

/// Forget profile `id`'s remote record; whether there was one.
pub fn forget(paths: &Paths, id: &str) -> anyhow::Result<bool> {
    let _one = crate::config::config_write_lock();
    let mut list = records(paths);
    let before = list.len();
    list.retain(|e| e.id != id);
    if list.len() == before {
        return Ok(false);
    }
    save_records(paths, list)?;
    Ok(true)
}

/// Forget `p`'s remote record unless its settings still point at that pool (or can't be read):
/// whatever moved it (a connect, a sync pass, a disconnect) calls this for each profile it wrote.
/// `here`: the URL of this machine's own pool, when that is where it was moved; a record with the
/// same URL (a tunnel that was there before) doesn't hold either. Best effort: a record that can't
/// be written now is only logged, the profile itself is where it should be.
pub(crate) fn forget_if_moved(paths: &Paths, p: &Profile, here: Option<&str>) {
    let _one = crate::config::config_write_lock();
    let mut list = records(paths);
    let Some(i) = list.iter().position(|r| r.id == p.id) else {
        return;
    };
    let Ok(env) = read_top_key_checked(&p.settings_json, "env") else {
        return;
    };
    let now = env.and_then(|env| normalize_url(env.get(BASE_URL_KEY)?.as_str()?).ok());
    let recorded = normalize_url(&list[i].base_url).ok();
    if now.is_some() && now == recorded && now.as_deref() != here {
        return;
    }
    list.remove(i);
    if let Err(e) = save_records(paths, list) {
        tracing::warn!(profile = %p.id, error = %format!("{e:#}"), "stale remote pool record kept");
    }
}

/// `scheme://host[:port]` of a pool URL. Only `http`/`https`, a host, and no user info, path,
/// query or fragment are accepted (the pool's endpoints are fixed paths under its root).
pub fn normalize_url(s: &str) -> anyhow::Result<String> {
    let u = reqwest::Url::parse(s.trim()).map_err(|_| anyhow!("{s:?} is not a URL"))?;
    if !matches!(u.scheme(), "http" | "https") {
        bail!("{s:?}: the pool URL must start with http:// or https://");
    }
    if u.host_str().is_none_or(str::is_empty) {
        bail!("{s:?}: the pool URL has no host");
    }
    if !u.username().is_empty() || u.password().is_some() {
        bail!("the pool URL must not carry a user name or password");
    }
    if !matches!(u.path(), "" | "/") || u.query().is_some() || u.fragment().is_some() {
        bail!("{s:?}: give the pool's root URL only (like http://pool-host:3460)");
    }
    Ok(u.origin().ascii_serialization())
}

/// What a profile's `env` points at now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// No `ANTHROPIC_BASE_URL`: Claude Code uses its own login.
    Direct,
    /// `ANTHROPIC_BASE_URL` is set to this.
    Pool(String),
}

/// The route `p`'s settings select. An unreadable `settings.json` reads as [`Route::Direct`].
pub fn current_route(p: &Profile) -> Route {
    match read_top_key(&p.settings_json, "env")
        .and_then(|env| env.get(BASE_URL_KEY)?.as_str().map(str::to_string))
        .filter(|u| !u.is_empty())
    {
        Some(u) => Route::Pool(u),
        None => Route::Direct,
    }
}

/// The pool the profile at `dir` points at now, as its settings say (`scheme://host[:port]`);
/// `None` when it points at none, or at a URL that can't be a pooltime's.
pub fn pool_url(dir: &Path) -> Option<String> {
    // The profile's id plays no part here, so neither does the home folder.
    match current_route(&Profile::from_dir(dir, Path::new("/nonexistent"))) {
        Route::Pool(u) => normalize_url(&u).ok(),
        Route::Direct => None,
    }
}

/// The `ANTHROPIC_AUTH_TOKEN` in `p`'s settings, if any. A credential: never print it.
pub fn current_token(p: &Profile) -> Option<String> {
    read_top_key(&p.settings_json, "env")
        .and_then(|env| env.get(AUTH_TOKEN_KEY)?.as_str().map(str::to_string))
        .filter(|t| !t.is_empty())
}

/// Point `p` at the pool at `base_url` (normalized), sending `token`.
///
/// 1. `p` is dropped from `config.toml`'s `[[profiles]]`, so this machine's daemon (if one runs)
///    stops re-syncing it to itself, and its MCP entry for this machine's pool is removed (that
///    endpoint is loopback-only and would fail);
/// 2. the `env` block is applied with the same snapshot rules as a local connect: the context
///    fallback from `catalog` (the remote pool's `/v1/models` rows, when it had a live list),
///    else the one already in the profile is kept;
/// 3. `p` is recorded in `run/remote-profiles.json`.
///
/// A status line wrapper, if installed, is kept: it reports the remote pool from then on.
pub fn point_remote(
    paths: &Paths,
    p: &Profile,
    base_url: &str,
    token: &str,
    catalog: Option<&[Value]>,
) -> anyhow::Result<WriteOutcome> {
    if token.is_empty() {
        bail!("the pool key is empty");
    }
    deregister(paths, &[p.id.as_str()])?;
    let mcp = unregister_mcp(paths, p);
    let max_context = match catalog {
        Some(c) => max_context(c),
        None => current_context(p),
    };
    let block = EnvBlock {
        base_url: base_url.to_string(),
        auth_token: token.to_string(),
        max_context,
    };
    let env = apply(p, &block, paths)?;
    if env != WriteOutcome::GaveUp {
        record(
            paths,
            RemoteProfile {
                id: p.id.clone(),
                settings_dir: p.settings_dir.clone(),
                base_url: base_url.to_string(),
            },
        )?;
    }
    Ok(match (env, mcp) {
        (WriteOutcome::GaveUp, _) => WriteOutcome::GaveUp,
        (WriteOutcome::Written, _) | (_, WriteOutcome::Written) => WriteOutcome::Written,
        _ => WriteOutcome::Unchanged,
    })
}

/// What [`point_direct`] did.
#[derive(Debug)]
pub struct DirectOutcome {
    pub outcome: WriteOutcome,
    /// A copy of `settings.json` taken before pool keys that no snapshot accounted for were
    /// removed (for example ones `agent setup` wrote, or the user's own from before any pool).
    pub backup: Option<PathBuf>,
}

/// Take `p` off every pool: Claude Code uses its own login (`claude /login`) afterwards.
///
/// 1. A regular disconnect: the status line, `env` values and MCP entry are restored from the
///    snapshot and `p` leaves `config.toml`'s `[[profiles]]`;
/// 2. if an `ANTHROPIC_BASE_URL` or `ANTHROPIC_AUTH_TOKEN` is still set after that, a copy of
///    `settings.json` is saved next to it (`settings.json.pooltime-backup-<unix time>`, 0600) and
///    both keys are removed;
/// 3. the remote record is forgotten.
pub fn point_direct(paths: &Paths, p: &Profile) -> anyhow::Result<DirectOutcome> {
    let released = disconnect(paths, std::slice::from_ref(p))?;
    let mut outcome = released
        .first()
        .map(|(_, o)| *o)
        .unwrap_or(WriteOutcome::Unchanged);
    if outcome == WriteOutcome::GaveUp {
        return Ok(DirectOutcome {
            outcome,
            backup: None,
        });
    }
    let mut backup = None;
    let leftover = read_top_key(&p.settings_json, "env")
        .is_some_and(|env| env.get(BASE_URL_KEY).is_some() || env.get(AUTH_TOKEN_KEY).is_some());
    if leftover {
        let bytes = std::fs::read(&p.settings_json)
            .with_context(|| format!("reading {}", p.settings_json.display()))?;
        let stamp = time::OffsetDateTime::now_utc().unix_timestamp();
        let copy = p
            .settings_dir
            .join(format!("settings.json.pooltime-backup-{stamp}"));
        crate::fsutil::atomic_write(&copy, &bytes, 0o600)
            .with_context(|| format!("writing {}", copy.display()))?;
        backup = Some(copy);
        let stripped = patch_json(&p.settings_json, |settings| {
            let Some(Value::Object(env)) = settings.get_mut("env") else {
                return false;
            };
            let changed = env.remove(BASE_URL_KEY).is_some() | env.remove(AUTH_TOKEN_KEY).is_some();
            if env.is_empty() {
                settings.remove("env");
            }
            changed
        })?;
        outcome = match stripped {
            WriteOutcome::Unchanged => outcome,
            o => o,
        };
    }
    if outcome != WriteOutcome::GaveUp {
        forget(paths, &p.id)?;
    }
    Ok(DirectOutcome { outcome, backup })
}

// ---- reachability ------------------------------------------------------------------------------

/// What a pool's `/health` said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthState {
    Ok,
    /// Restarting: a new worker takes over in a moment.
    Draining,
    /// Something answered, but not a pooltime.
    NotPooltime,
    /// No answer; the reason in a few words (never the response body).
    Unreachable(String),
}

/// One `/health` check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    pub state: HealthState,
    pub accounts: Option<u64>,
    pub available: Option<u64>,
    pub version: Option<String>,
}

/// Whether the pool takes a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCheck {
    Accepted,
    Rejected,
    /// An answer that says neither (the HTTP status).
    Unclear(u16),
    Unreachable,
}

/// An HTTP client for remote-pool checks: [`PROBE_TIMEOUT`] per request, no proxy from the
/// environment (a tailnet or LAN address must be reached directly).
pub fn http_client() -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(PROBE_TIMEOUT)
        .timeout(PROBE_TIMEOUT)
        .no_proxy()
        .build()
        .context("building the HTTP client")
}

fn describe_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        format!("no answer within {} s", PROBE_TIMEOUT.as_secs())
    } else if e.is_connect() {
        "connection failed (refused or host unreachable)".into()
    } else {
        "request failed".into()
    }
}

/// The host of `url` when it is a name that this computer's DNS doesn't know now. `None` when it does, and
/// when it gives no answer in time, which says nothing about the name.
pub async fn unknown_name(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let host = u.host_str()?.trim_matches(['[', ']']);
    let port = u.port_or_known_default()?;
    let found = tokio::time::timeout(PROBE_TIMEOUT, tokio::net::lookup_host((host, port)));
    found.await.ok()?.err()?;
    Some(host.to_string())
}

/// Classify a `/health` answer: status code and body.
pub fn classify_health(status: u16, body: &[u8]) -> Health {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let num = |k: &str| v.get(k).and_then(Value::as_u64);
    let state = if v.get("service").and_then(Value::as_str) != Some("pooltime") {
        HealthState::NotPooltime
    } else if v.get("status").and_then(Value::as_str) == Some("draining") || status == 503 {
        HealthState::Draining
    } else if status == 200 && v.get("status").and_then(Value::as_str) == Some("ok") {
        HealthState::Ok
    } else {
        HealthState::NotPooltime
    };
    Health {
        state,
        accounts: num("accounts"),
        available: num("available"),
        version: v.get("version").and_then(Value::as_str).map(str::to_string),
    }
}

/// `GET {base_url}/health`.
pub async fn probe_health(http: &reqwest::Client, base_url: &str) -> Health {
    let resp = match http.get(format!("{base_url}/health")).send().await {
        Ok(r) => r,
        Err(e) => {
            let unknown = match e.is_connect() {
                true => unknown_name(base_url).await,
                false => None,
            };
            return Health {
                state: HealthState::Unreachable(match unknown {
                    Some(host) => format!(
                        "the name {host} can't be resolved on this computer; the DNS in use now \
                         doesn't know it"
                    ),
                    None => describe_error(&e),
                }),
                accounts: None,
                available: None,
                version: None,
            };
        }
    };
    let status = resp.status().as_u16();
    let body = resp.bytes().await.unwrap_or_default();
    classify_health(status, &body)
}

/// Whether the pool at `base_url` takes `token`, without spending any quota: a deliberately
/// malformed `POST /v1/messages/count_tokens` passes the key check first (401 on a wrong key)
/// and is then refused as malformed (400) before anything is sent upstream.
pub async fn check_key(http: &reqwest::Client, base_url: &str, token: &str) -> KeyCheck {
    let resp = http
        .post(format!("{base_url}/v1/messages/count_tokens"))
        .header(http::header::AUTHORIZATION, format!("Bearer {token}"))
        .header(http::header::CONTENT_TYPE, "application/json")
        .body("pooltime connect key check (not JSON on purpose)")
        .send()
        .await;
    match resp.map(|r| r.status().as_u16()) {
        Ok(400) => KeyCheck::Accepted,
        Ok(401) => KeyCheck::Rejected,
        Ok(s) => KeyCheck::Unclear(s),
        Err(_) => KeyCheck::Unreachable,
    }
}

/// The remote pool's `/v1/models` rows, only when its live Claude list was available (a listing
/// of stand-in rows must not replace what a real one gave). `None` on any failure.
pub async fn fetch_catalog(http: &reqwest::Client, base_url: &str) -> Option<Vec<Value>> {
    let resp = http
        .get(format!("{base_url}/v1/models"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&resp.bytes().await.ok()?).ok()?;
    let rows = v.get("data")?.as_array()?.clone();
    (!live_rows(&rows).is_empty()).then_some(rows)
}

/// The rows of a `/v1/models` listing that came from Anthropic's live list. The pool does not say
/// whether its live list was available, so they are told from the model table's stand-in rows,
/// which carry only `id`, `object`, `created: 0` and `owned_by`: a live row has a `display_name`,
/// a `max_input_tokens` or a non-zero `created`.
pub fn live_rows(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter(|r| {
            r["owned_by"] == crate::providers::anthropic::ANTHROPIC_OWNER
                && (r.get("display_name").is_some()
                    || r.get("max_input_tokens").is_some()
                    || r["created"].as_i64().is_some_and(|c| c != 0))
        })
        .cloned()
        .collect()
}

/// One pool's last check, as the status line reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedHealth {
    /// Unix seconds.
    pub at: i64,
    pub ok: bool,
    #[serde(default)]
    pub draining: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CachedHealth {
    pub fn from_health(h: &Health, at: i64) -> CachedHealth {
        let error = match &h.state {
            HealthState::Ok | HealthState::Draining => None,
            HealthState::NotPooltime => Some("not a pooltime".into()),
            HealthState::Unreachable(why) => Some(why.clone()),
        };
        CachedHealth {
            at,
            ok: h.state == HealthState::Ok,
            draining: h.state == HealthState::Draining,
            accounts: h.accounts,
            available: h.available,
            error,
        }
    }
}

/// Every pool's last check, by base URL.
pub fn read_health_cache(paths: &Paths) -> BTreeMap<String, CachedHealth> {
    std::fs::read(paths.run.join(HEALTH_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_health_cache(paths: &Paths, map: &BTreeMap<String, CachedHealth>) -> anyhow::Result<()> {
    crate::fsutil::create_private_dir(&paths.run)?;
    let body = serde_json::to_vec(map)?;
    crate::fsutil::atomic_write_relaxed(&paths.run.join(HEALTH_FILE), &body, 0o600)?;
    Ok(())
}

/// How long a pool no longer probed stays in the health cache.
const HEALTH_KEPT_SECS: i64 = 24 * 60 * 60;

/// The pools to check: those the profiles at `dirs` and the recorded ones point at now, and a
/// record's own URL when its profile says nothing.
fn urls_to_probe(paths: &Paths, dirs: &[PathBuf]) -> BTreeSet<String> {
    let recorded = records(paths)
        .into_iter()
        .map(|r| pool_url(&r.settings_dir).unwrap_or(r.base_url));
    dirs.iter()
        .filter_map(|d| pool_url(d))
        .chain(recorded)
        .collect()
}

/// Check every pool in use by the profiles at `dirs` or recorded, all at once, and update the
/// health cache (what `pooltime statusline --probe-remote` runs).
pub async fn probe_all_and_cache(paths: &Paths, dirs: &[PathBuf]) -> anyhow::Result<()> {
    let urls = urls_to_probe(paths, dirs);
    if urls.is_empty() {
        return Ok(());
    }
    let http = http_client()?;
    let checks = futures_util::future::join_all(urls.into_iter().map(|url| {
        let http = &http;
        async move {
            let h = probe_health(http, &url).await;
            (url, h)
        }
    }))
    .await;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    // Another profile's probe may know pools this one doesn't.
    let mut map = read_health_cache(paths);
    map.retain(|_, c| now - c.at <= HEALTH_KEPT_SECS);
    for (url, h) in checks {
        map.insert(url, CachedHealth::from_health(&h, now));
    }
    write_health_cache(paths, &map)
}

/// The profiles whose pool the status line may be asked about: the one this process runs in
/// (`$CLAUDE_CONFIG_DIR`, else `~/.claude`), and those under the home folder showing pooltime's status line.
fn status_line_dirs() -> Vec<PathBuf> {
    let home = crate::config::home_dir().unwrap_or_default();
    let mut dirs = vec![std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(|| home.join(".claude"), PathBuf::from)];
    dirs.extend(
        super::discover(&home)
            .into_iter()
            .filter(|p| {
                read_top_key(&p.settings_json, "statusLine")
                    .is_some_and(|v| super::statusline::is_wrapper(&v, &p.id))
            })
            .map(|p| p.settings_dir),
    );
    dirs
}

/// What `pooltime statusline --probe-remote` runs: [`probe_all_and_cache`] on its own runtime,
/// bounded so a hung name lookup (a blocking thread) cannot keep probes piling up. Called outside
/// any runtime.
pub fn probe_remote_now(paths: &Paths) -> anyhow::Result<()> {
    probe_now(paths, &status_line_dirs())
}

fn probe_now(paths: &Paths, dirs: &[PathBuf]) -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    // The timeout is built inside the runtime: its timer needs the runtime's time driver.
    let _ = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(20), probe_all_and_cache(paths, dirs)).await
    });
    rt.shutdown_timeout(Duration::from_secs(1));
    Ok(())
}

/// The status line's pool segment for a profile pointed at `base_url`, from `cache` at `now`.
pub fn segment(cache: &BTreeMap<String, CachedHealth>, base_url: &str, now: i64) -> String {
    let fresh = cache
        .get(base_url)
        .filter(|c| now - c.at <= HEALTH_STALE_AFTER.as_secs() as i64);
    match fresh {
        None => "remote pool ?".into(),
        Some(c) if c.draining => "remote pool restarting".into(),
        Some(c) if !c.ok => "⚠ remote pool unreachable".into(),
        Some(c) => match (c.available, c.accounts) {
            (Some(0), Some(n)) => format!("⚠ remote pool 0/{n} ready"),
            (Some(a), Some(n)) => format!("pool {a}/{n} · remote"),
            _ => "pool · remote".into(),
        },
    }
}

/// Whether a probe is due (the last one started more than [`PROBE_EVERY`] ago, or never), taking
/// this round when it is, so concurrent status lines start one probe between them.
fn claim_probe(paths: &Paths, now: std::time::SystemTime) -> bool {
    let stamp = paths.run.join(PROBE_STAMP);
    let due = std::fs::metadata(&stamp)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| now.duration_since(t).ok())
        .is_none_or(|age| age >= PROBE_EVERY);
    // A machine that never ran a pool may have no `run/` yet.
    due && crate::fsutil::create_private_dir(&paths.run).is_ok()
        && crate::fsutil::atomic_write_relaxed(&stamp, b"", 0o600).is_ok()
}

/// Start a detached `pooltime statusline --probe-remote` for the profile at `dir` (it checks the
/// others' pools too) when one is due ([`claim_probe`]). Best effort: any failure means no probe
/// this time.
pub fn maybe_spawn_probe(paths: &Paths, dir: &Path, now: std::time::SystemTime) {
    if !claim_probe(paths, now) {
        return;
    }
    let Ok(bin) = std::env::current_exe() else {
        return;
    };
    use std::os::unix::process::CommandExt;
    let _ = std::process::Command::new(bin)
        .args(["statusline", "--probe-remote"])
        .env("POOLTIME_HOME", &paths.home)
        .env("CLAUDE_CONFIG_DIR", dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn();
}

/// Read the first line of a key file (`-`: standard input), without its line ending. Empty is an
/// error. The key is never echoed.
pub fn read_key_file(path: &Path) -> anyhow::Result<String> {
    let text = if path.as_os_str() == "-" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)
            .context("reading the pool key from standard input")?;
        s
    } else {
        std::fs::read_to_string(path)
            .with_context(|| format!("reading the pool key file {}", path.display()))?
    };
    let key = text
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim_end_matches('\r')
        .trim()
        .to_string();
    if key.is_empty() {
        bail!("the pool key file is empty");
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn home() -> (tempfile::TempDir, Paths, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(&d.path().join("pooltime"));
        paths.ensure().unwrap();
        let user = d.path().join("home");
        std::fs::create_dir_all(&user).unwrap();
        (d, paths, user)
    }

    fn profile(user: &Path, name: &str, settings: Value) -> Profile {
        let dir = user.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
        Profile::from_dir(&dir, user)
    }

    fn env_of(p: &Profile) -> serde_json::Map<String, Value> {
        match read_top_key(&p.settings_json, "env") {
            Some(Value::Object(m)) => m,
            _ => Default::default(),
        }
    }

    #[test]
    fn urls_are_normalized_to_their_origin() {
        assert_eq!(
            normalize_url("http://pool-host:3460/").unwrap(),
            "http://pool-host:3460"
        );
        assert_eq!(
            normalize_url(" https://pool-host.example-tailnet.ts.net ").unwrap(),
            "https://pool-host.example-tailnet.ts.net"
        );
        assert_eq!(
            normalize_url("http://100.64.0.10:3460").unwrap(),
            "http://100.64.0.10:3460"
        );
        for bad in [
            "pool-host:3460",
            "ftp://pool-host",
            "http://user:pw@pool-host:3460",
            "http://pool-host:3460/v1",
            "http://pool-host:3460/?a=1",
            "nonsense",
        ] {
            assert!(normalize_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn records_round_trip_and_disappear_when_empty() {
        let (_d, paths, user) = home();
        assert!(records(&paths).is_empty());
        let r = |id: &str| RemoteProfile {
            id: id.into(),
            settings_dir: user.join(format!(".{id}")),
            base_url: "http://pool-host:3460".into(),
        };
        record(&paths, r("claude-b")).unwrap();
        record(&paths, r("claude-a")).unwrap();
        record(&paths, r("claude-a")).unwrap();
        let ids: Vec<String> = records(&paths).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["claude-a", "claude-b"]);
        assert_eq!(record_for(&paths, "claude-b"), Some(r("claude-b")));
        assert!(forget(&paths, "claude-a").unwrap());
        assert!(!forget(&paths, "claude-a").unwrap());
        assert!(forget(&paths, "claude-b").unwrap());
        assert!(!paths.run.join(RECORDS_FILE).exists());
    }

    #[test]
    fn remote_then_direct_restores_the_users_own_settings() {
        let (_d, paths, user) = home();
        let original = json!({"theme": "dark", "env": {"MY_VAR": "1"}});
        let p = profile(&user, ".claude-personal", original.clone());
        let o = point_remote(&paths, &p, "http://pool-host:3460", "KEY-ONE", None).unwrap();
        assert_eq!(o, WriteOutcome::Written);
        let env = env_of(&p);
        assert_eq!(env[BASE_URL_KEY], "http://pool-host:3460");
        assert_eq!(env[AUTH_TOKEN_KEY], "KEY-ONE");
        assert_eq!(env["MY_VAR"], "1");
        assert_eq!(
            current_route(&p),
            Route::Pool("http://pool-host:3460".into())
        );
        assert_eq!(
            record_for(&paths, "claude-personal").unwrap().base_url,
            "http://pool-host:3460"
        );
        let recorded = std::fs::read_to_string(paths.run.join(RECORDS_FILE)).unwrap();
        assert!(!recorded.contains("KEY-ONE"), "the token is never recorded");

        // Re-pointing keeps the snapshot of the user's own values.
        point_remote(&paths, &p, "http://other-host:3460", "KEY-TWO", None).unwrap();
        assert_eq!(env_of(&p)[AUTH_TOKEN_KEY], "KEY-TWO");

        let d = point_direct(&paths, &p).unwrap();
        assert_eq!(d.outcome, WriteOutcome::Written);
        assert!(d.backup.is_none(), "the snapshot accounted for everything");
        let now: Value = serde_json::from_slice(&std::fs::read(&p.settings_json).unwrap()).unwrap();
        assert_eq!(now, original);
        assert_eq!(current_route(&p), Route::Direct);
        assert!(record_for(&paths, "claude-personal").is_none());
    }

    #[test]
    fn remote_pins_no_model_and_keeps_the_context_without_a_catalog() {
        let (_d, paths, user) = home();
        // As an earlier pooltime left it.
        let p = profile(
            &user,
            ".claude-work",
            json!({"env": {
                "ANTHROPIC_DEFAULT_SONNET_MODEL": "claude-sonnet-5-5[1m]",
                "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME": "Sonnet",
                "ANTHROPIC_DEFAULT_SONNET_MODEL_DESCRIPTION": "Sonnet 5.5 with 1M context · Efficient for routine tasks",
            }}),
        );
        let catalog = vec![
            json!({
                "id": "claude-sonnet-9-9", "object": "model", "display_name": "Claude Sonnet 9.9",
                "created": 1_790_000_000, "owned_by": crate::providers::anthropic::ANTHROPIC_OWNER
            }),
            json!({
                "id": "gpt-x", "object": "model", "context_window": 272_000,
                "owned_by": crate::server::models_route::OPENAI_OWNER
            }),
        ];
        point_remote(&paths, &p, "http://pool-host:3460", "K", Some(&catalog)).unwrap();
        let env = env_of(&p);
        assert!(env.get("ANTHROPIC_DEFAULT_SONNET_MODEL").is_none());
        assert_eq!(env["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "272000");
        // No catalog: the context stays.
        point_remote(&paths, &p, "http://pool-host:3460", "K2", None).unwrap();
        assert_eq!(env_of(&p)["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "272000");
    }

    #[test]
    fn direct_strips_pool_keys_nothing_accounted_for_with_a_backup() {
        let (_d, paths, user) = home();
        // What `agent setup` writes: no snapshot behind it.
        let p = profile(
            &user,
            ".claude",
            json!({"env": {"ANTHROPIC_BASE_URL": "http://127.0.0.1:3460", "ANTHROPIC_AUTH_TOKEN": "SECRET"}, "model": "x"}),
        );
        let d = point_direct(&paths, &p).unwrap();
        assert_eq!(d.outcome, WriteOutcome::Written);
        let backup = d.backup.expect("a backup");
        let saved = std::fs::read_to_string(&backup).unwrap();
        assert!(saved.contains("SECRET"), "the backup is the file as it was");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let now: Value = serde_json::from_slice(&std::fs::read(&p.settings_json).unwrap()).unwrap();
        assert_eq!(now, json!({"model": "x"}));
        // Again: nothing left to do, no second backup.
        let d = point_direct(&paths, &p).unwrap();
        assert_eq!(d.outcome, WriteOutcome::Unchanged);
        assert!(d.backup.is_none());
    }

    #[test]
    fn remote_drops_the_profile_from_the_local_pools_sync_list() {
        let (_d, paths, user) = home();
        let p = profile(&user, ".claude-personal", json!({}));
        std::fs::write(
            &paths.config,
            format!(
                "[[profiles]]\nid = \"claude-personal\"\nsettings_dir = \"{}\"\n",
                p.settings_dir.display()
            ),
        )
        .unwrap();
        point_remote(&paths, &p, "http://pool-host:3460", "K", None).unwrap();
        let cfg = crate::config::Config::load_file(&paths).unwrap();
        assert!(cfg.profiles.is_empty());
    }

    #[test]
    fn health_answers_are_classified() {
        let ok =
            br#"{"service":"pooltime","status":"ok","version":"9.9.9","accounts":6,"available":5}"#;
        let h = classify_health(200, ok);
        assert_eq!(h.state, HealthState::Ok);
        assert_eq!((h.accounts, h.available), (Some(6), Some(5)));
        assert_eq!(h.version.as_deref(), Some("9.9.9"));
        let h = classify_health(503, br#"{"service":"pooltime","status":"draining"}"#);
        assert_eq!(h.state, HealthState::Draining);
        assert_eq!(
            classify_health(200, b"<html>").state,
            HealthState::NotPooltime
        );
        assert_eq!(
            classify_health(200, br#"{"service":"other","status":"ok"}"#).state,
            HealthState::NotPooltime
        );
    }

    #[test]
    fn segment_reports_fresh_checks_only() {
        let url = "http://pool-host:3460";
        let mut cache = BTreeMap::new();
        assert_eq!(segment(&cache, url, 1000), "remote pool ?");
        let c = |ok, available, error: Option<&str>| CachedHealth {
            at: 1000,
            ok,
            draining: false,
            accounts: Some(4),
            available,
            error: error.map(str::to_string),
        };
        cache.insert(url.to_string(), c(true, Some(3), None));
        assert_eq!(segment(&cache, url, 1010), "pool 3/4 · remote");
        assert_eq!(segment(&cache, url, 1000 + 121), "remote pool ?");
        cache.insert(url.to_string(), c(true, Some(0), None));
        assert_eq!(segment(&cache, url, 1010), "⚠ remote pool 0/4 ready");
        cache.insert(url.to_string(), c(false, None, Some("connection failed")));
        assert_eq!(segment(&cache, url, 1010), "⚠ remote pool unreachable");
        let mut d = c(false, None, None);
        d.draining = true;
        cache.insert(url.to_string(), d);
        assert_eq!(segment(&cache, url, 1010), "remote pool restarting");
    }

    /// `statusline --probe-remote` runs outside any runtime: it must write the health cache, not
    /// panic before probing (the timeout was once built outside its runtime, so the cache was
    /// never written and the status line stuck on `remote pool ?`).
    #[test]
    fn probe_now_writes_the_health_cache_outside_a_runtime() {
        let (_d, paths, user) = home();
        // A port nothing listens on: refused at once, no network.
        let url = format!("http://127.0.0.1:{}", crate::test_ports::reserve());
        record(
            &paths,
            RemoteProfile {
                id: "p".into(),
                settings_dir: user.join("p"),
                base_url: url.clone(),
            },
        )
        .unwrap();
        probe_now(&paths, &[]).unwrap();
        let cache = read_health_cache(&paths);
        let c = cache.get(&url).expect("the probe wrote the pool's check");
        assert!(!c.ok);
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        assert_eq!(segment(&cache, &url, now), "⚠ remote pool unreachable");
    }

    #[test]
    fn key_file_first_line_only() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("key");
        std::fs::write(&f, "  the-key \r\nsecond\n").unwrap();
        assert_eq!(read_key_file(&f).unwrap(), "the-key");
        std::fs::write(&f, "\n").unwrap();
        assert!(read_key_file(&f).is_err());
    }

    /// A fake pool on 127.0.0.1:0 (no network): `/health`, the key check and `/v1/models`.
    async fn fake_pool(key: &'static str) -> String {
        use axum::routing::{get, post};
        let app = axum::Router::new()
            .route(
                "/health",
                get(|| async {
                    r#"{"service":"pooltime","status":"ok","version":"9.9.9","accounts":3,"available":2}"#
                }),
            )
            .route(
                "/v1/messages/count_tokens",
                post(move |h: http::HeaderMap| async move {
                    let ok = h
                        .get(http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        == Some(&format!("Bearer {key}"));
                    if ok {
                        http::StatusCode::BAD_REQUEST
                    } else {
                        http::StatusCode::UNAUTHORIZED
                    }
                }),
            )
            .route(
                "/v1/models",
                get(|| async { r#"{"data":[{"id":"x","object":"model","created":0,"owned_by":"anthropic"}]}"# }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn probes_a_fake_pool() {
        let url = fake_pool("RIGHT").await;
        let http = http_client().unwrap();
        let h = probe_health(&http, &url).await;
        assert_eq!(h.state, HealthState::Ok);
        assert_eq!(check_key(&http, &url, "RIGHT").await, KeyCheck::Accepted);
        assert_eq!(check_key(&http, &url, "WRONG").await, KeyCheck::Rejected);
        assert!(
            fetch_catalog(&http, &url).await.is_none(),
            "stand-in rows only: no catalog"
        );

        let (_d, paths, user) = home();
        let p = profile(&user, ".claude-personal", json!({}));
        point_remote(&paths, &p, &url, "RIGHT", None).unwrap();
        probe_all_and_cache(&paths, &[]).await.unwrap();
        let cache = read_health_cache(&paths);
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        assert_eq!(segment(&cache, &url, now), "pool 2/3 · remote");
    }

    #[test]
    fn a_probe_is_claimed_once_per_round_even_with_no_run_folder_yet() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(&dir.path().join("fresh"));
        assert!(claim_probe(&paths, std::time::SystemTime::now()));
        let now = std::time::SystemTime::now() + Duration::from_secs(1);
        assert!(!claim_probe(&paths, now));
        assert!(claim_probe(&paths, now + PROBE_EVERY * 2));
    }

    /// A record naming another folder and an old address (as a test run once left behind) does not
    /// hide the pool the profile really uses.
    #[tokio::test]
    async fn the_profiles_own_address_is_probed_whatever_the_record_says() {
        let url = fake_pool("RIGHT").await;
        let (_d, paths, user) = home();
        let p = profile(
            &user,
            ".claude-personal",
            json!({"env": {"ANTHROPIC_BASE_URL": format!("{url}/")}}),
        );
        record(
            &paths,
            RemoteProfile {
                id: p.id.clone(),
                settings_dir: user.join("gone"),
                base_url: "http://127.0.0.1:9".into(),
            },
        )
        .unwrap();
        assert_eq!(pool_url(&p.settings_dir).as_deref(), Some(url.as_str()));
        probe_all_and_cache(&paths, &[p.settings_dir])
            .await
            .unwrap();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        assert_eq!(
            segment(&read_health_cache(&paths), &url, now),
            "pool 2/3 · remote"
        );
    }

    #[tokio::test]
    async fn an_unreachable_pool_is_reported_as_such() {
        // Nothing listens on it.
        let port = crate::test_ports::reserve();
        let url = format!("http://127.0.0.1:{port}");
        let http = http_client().unwrap();
        assert!(matches!(
            probe_health(&http, &url).await.state,
            HealthState::Unreachable(_)
        ));
        assert_eq!(check_key(&http, &url, "K").await, KeyCheck::Unreachable);
    }
}
