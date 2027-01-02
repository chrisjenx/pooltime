//! Claude Code profiles (connect, disconnect, resolving names to settings directories) and the
//! model catalog refresh.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::response::Response;
use http::HeaderMap;
use serde_json::{json, Map, Value};

use super::{bad, blocking, internal, ok, read_object};
use crate::claude_code::{discover, profile_of, Profile};
use crate::config::{Config, ProfileRef};
use crate::fsutil::WriteOutcome;
use crate::providers::anthropic::anthropic_error;
use crate::providers::ProviderId;
use crate::server::models_route::build_listing;
use crate::server::AppState;

pub(super) fn outcome_label(o: WriteOutcome) -> &'static str {
    match o {
        WriteOutcome::Written => "written",
        WriteOutcome::Unchanged => "unchanged",
        WriteOutcome::GaveUp => "gave_up",
    }
}

pub(super) const PROFILES_MSG: &str =
    "profiles must be an array of profile ids or absolute settings-directory paths";

/// The optional `profiles` array of strings (absent = empty).
pub(super) fn profile_names(body: &Map<String, Value>) -> Result<Vec<String>, Response> {
    match body.get("profiles") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| bad(PROFILES_MSG))
            })
            .collect(),
        Some(_) => Err(bad(PROFILES_MSG)),
    }
}

/// The profile id an argument without `/` stands for: leading dots are dropped (`.claude-work`
/// -> `claude-work`) and `claude` / `.claude` mean `default` (`~/.claude`). Such an argument is
/// never a path, so `.claude` typed inside a repository cannot pick that repository's
/// `.claude/` directory.
pub fn profile_id_arg(name: &str) -> String {
    match name.trim_start_matches('.') {
        "" => name.to_string(),
        "claude" => "default".to_string(),
        id => id.to_string(),
    }
}

/// `p` with symlinks resolved when it exists (macOS temp dirs live behind `/var` ->
/// `/private/var`); a missing file is resolved through its parent.
pub(super) fn canonical(p: &std::path::Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    match (p.parent(), p.file_name()) {
        (Some(dir), Some(name)) => std::fs::canonicalize(dir)
            .map(|d| d.join(name))
            .unwrap_or_else(|_| p.to_path_buf()),
        _ => p.to_path_buf(),
    }
}

/// Resolve profile names against the daemon's `$HOME` ([`resolve_profiles_in`]).
pub fn resolve_profiles(
    names: &[String],
    configured: &[ProfileRef],
) -> Result<Vec<Profile>, String> {
    resolve_profiles_in(names, configured, crate::config::home_dir().as_deref())
}

/// Refuse to connect two settings directories under one profile id (`/a/.claude-x` and
/// `/b/.claude-x`): the id keys the snapshot and the config entry, so they would share both.
/// Checked among `profiles` and against the already configured ones. Disconnect does not
/// check, so a pair connected before this rule can still be released.
pub fn check_unique_ids(profiles: &[Profile], configured: &[ProfileRef]) -> Result<(), String> {
    let configured: Vec<Profile> = configured.iter().map(profile_of).collect();
    for (i, p) in profiles.iter().enumerate() {
        let dir = canonical(&p.settings_dir);
        let others = profiles[..i].iter().chain(configured.iter());
        for q in others {
            if q.id == p.id && canonical(&q.settings_dir) != dir {
                return Err(format!(
                    "{} has the same profile id '{}' as {}; rename one of the directories",
                    p.settings_dir.display(),
                    p.id,
                    q.settings_dir.display()
                ));
            }
        }
    }
    Ok(())
}

/// Resolve profile names. A name containing `/` is a settings directory ([`profile_at`]).
/// Anything else is an id ([`profile_id_arg`]), looked up among the configured profiles first
/// and then the `~/.claude*` directories discovered under `home` (only read when needed). A
/// profile whose `.claude.json` would be another profile's is refused. Duplicates (same
/// settings dir) collapse.
pub fn resolve_profiles_in(
    names: &[String],
    configured: &[ProfileRef],
    home: Option<&std::path::Path>,
) -> Result<Vec<Profile>, String> {
    let mut discovered: Option<Vec<Profile>> = None;
    let mut out: Vec<Profile> = Vec::new();
    for name in names {
        let p = if name.contains('/') {
            profile_at(name, home)?
        } else {
            let id = profile_id_arg(name);
            if let Some(r) = configured.iter().find(|r| r.id == id) {
                profile_of(r)
            } else {
                let found =
                    discovered.get_or_insert_with(|| home.map(discover).unwrap_or_default());
                match found.iter().find(|p| p.id == id) {
                    Some(p) => p.clone(),
                    None => {
                        let mut known: Vec<&str> =
                            configured.iter().map(|r| r.id.as_str()).collect();
                        for p in found.iter() {
                            if !known.contains(&p.id.as_str()) {
                                known.push(&p.id);
                            }
                        }
                        let known = if known.is_empty() {
                            "none found".to_string()
                        } else {
                            known.join(", ")
                        };
                        return Err(format!("unknown profile '{name}' (known: {known})"));
                    }
                }
            }
        };
        let (dir, state) = (canonical(&p.settings_dir), canonical(&p.claude_json));
        let others = configured.iter().map(profile_of).chain(out.iter().cloned());
        for q in others {
            if canonical(&q.settings_dir) != dir && canonical(&q.claude_json) == state {
                return Err(format!(
                    "{} would share {} with profile '{}'",
                    p.settings_dir.display(),
                    p.claude_json.display(),
                    q.id
                ));
            }
        }
        if !out.iter().any(|q| canonical(&q.settings_dir) == dir) {
            out.push(p);
        }
    }
    Ok(out)
}

/// The profile at directory `name`: absolute, holding a `settings.json` (the discovery rule),
/// never `home` itself, and never a directory whose `.claude.json` is `~/.claude.json` other than
/// `~/.claude` (however spelled, that one is the default profile).
pub(super) fn profile_at(name: &str, home: Option<&std::path::Path>) -> Result<Profile, String> {
    let dir = std::path::Path::new(name);
    if !dir.is_absolute() {
        return Err(format!("profile path must be absolute: {name}"));
    }
    if !dir.is_dir() {
        return Err(format!("profile directory not found: {name}"));
    }
    if !dir.join("settings.json").is_file() {
        return Err(format!(
            "{name} has no settings.json, so it is not a Claude Code profile directory"
        ));
    }
    let Some(home) = home else {
        return Ok(Profile::from_dir(dir, std::path::Path::new("")));
    };
    let dir_c = canonical(dir);
    if dir_c == canonical(home) {
        return Err(format!(
            "{name} is your home directory, not a Claude Code profile (did you mean {}?)",
            home.join(".claude").display()
        ));
    }
    if dir_c == canonical(&home.join(".claude")) {
        return Ok(Profile::from_dir(&home.join(".claude"), home));
    }
    let p = Profile::from_dir(dir, home);
    if canonical(&p.claude_json) == canonical(&home.join(".claude.json")) {
        return Err(format!(
            "{name} would share ~/.claude.json with the default profile"
        ));
    }
    Ok(p)
}

/// Response rows for `profiles` and the `(id, outcome)` pairs `connect` / `disconnect` returned.
/// Those come back in `profiles` order (failed ones skipped), so each pair is matched to the next
/// profile with its id: two directories sharing an id keep their own directories.
pub fn profiles_json(profiles: &[Profile], outcomes: &[(String, WriteOutcome)]) -> Value {
    let mut rest = profiles.iter();
    Value::Array(
        outcomes
            .iter()
            .map(|(id, o)| {
                let dir = rest
                    .by_ref()
                    .find(|p| p.id == *id)
                    .map(|p| p.settings_dir.to_string_lossy().into_owned());
                json!({ "id": id, "settings_dir": dir, "outcome": outcome_label(*o) })
            })
            .collect(),
    )
}

/// The binary the status line wrapper names: this daemon's own, by its stable path
/// ([`crate::service::stable_bin`]: Homebrew's `<prefix>/bin/pooltime`, not the versioned keg).
pub(super) fn statusline_bin() -> Option<PathBuf> {
    let bin = crate::fsutil::current_bin().ok()?;
    Some(crate::service::stable_bin(&bin))
}

/// `{profiles: [id | absolute dir, ...]}` or `{all: true}` (every `~/.claude*` profile found under
/// the daemon's `$HOME`): point them at this pool ([`crate::claude_code::connect`]). Naming
/// nothing is refused rather than read as "all", so no profile is ever connected by accident.
/// `statusline: true` also installs the status line wrapper and `mcp: true` registers the MCP
/// server in each profile's `.claude.json` ([`crate::claude_code::connect_with`]).
pub(super) async fn profiles_connect(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let body = match read_object(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let names = match profile_names(&body) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let all = match body.get("all") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return bad("all must be a boolean"),
    };
    let mcp = match body.get("mcp") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return bad("mcp must be a boolean"),
    };
    let statusline = match body.get("statusline") {
        None | Some(Value::Bool(false)) => None,
        Some(Value::Bool(true)) => match statusline_bin() {
            Some(b) => Some(b),
            None => return internal("could not locate the pooltime binary for the status line"),
        },
        Some(_) => return bad("statusline must be a boolean"),
    };
    if names.is_empty() && !all {
        return bad(
            "name the profiles to connect (ids or absolute settings-directory paths), or pass all: true",
        );
    }
    let paths = app.paths.clone();
    let resolved = blocking(move || -> Result<Vec<Profile>, Response> {
        let cfg = Config::load_file(&paths).map_err(|e| {
            tracing::error!(error = %format!("{e:#}"), "could not read config.toml");
            internal("could not read config.toml")
        })?;
        let mut profiles = resolve_profiles(&names, &cfg.profiles).map_err(bad)?;
        if all {
            for p in crate::config::home_dir()
                .map(|h| discover(&h))
                .unwrap_or_default()
            {
                if !profiles.iter().any(|q| q.settings_dir == p.settings_dir) {
                    profiles.push(p);
                }
            }
            if profiles.is_empty() {
                return Err(bad(
                    "no Claude Code profiles found (~/.claude*/settings.json)",
                ));
            }
        }
        check_unique_ids(&profiles, &cfg.profiles).map_err(bad)?;
        Ok(profiles)
    })
    .await;
    let profiles = match resolved {
        Ok(Ok(p)) => p,
        Ok(Err(r)) | Err(r) => return r,
    };
    match crate::claude_code::connect_with(&app, &profiles, statusline.as_deref(), mcp).await {
        Ok(outcomes) => {
            tracing::info!(profiles = outcomes.len(), "profiles connected");
            ok(json!({ "ok": true, "profiles": profiles_json(&profiles, &outcomes) }))
        }
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "connect failed");
            internal(&format!("connect failed: {e:#}"))
        }
    }
}

/// `{profiles?: [id | absolute dir, ...]}`: restore the named profiles
/// ([`crate::claude_code::disconnect`]); none named = every connected (configured) profile.
pub(super) async fn profiles_disconnect(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let body = match read_object(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let names = match profile_names(&body) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let result = blocking(move || -> Result<Value, Response> {
        // Held across the read and disconnect's load → save of config.toml (file I/O, and a
        // second at most for each file Claude Code is saving).
        let _write = app.config_write.blocking_lock();
        let paths = &app.paths;
        let cfg = Config::load_file(paths).map_err(|e| {
            tracing::error!(error = %format!("{e:#}"), "could not read config.toml");
            internal("could not read config.toml")
        })?;
        let profiles = if names.is_empty() {
            cfg.profiles.iter().map(profile_of).collect()
        } else {
            resolve_profiles(&names, &cfg.profiles).map_err(bad)?
        };
        let outcomes = crate::claude_code::disconnect(paths, &profiles).map_err(|e| {
            tracing::warn!(error = %format!("{e:#}"), "disconnect failed");
            internal(&format!("disconnect failed: {e:#}"))
        })?;
        Ok(profiles_json(&profiles, &outcomes))
    })
    .await;
    match result {
        Ok(Ok(list)) => {
            tracing::info!("profiles disconnected");
            ok(json!({ "ok": true, "profiles": list }))
        }
        Ok(Err(r)) | Err(r) => r,
    }
}

/// Re-fetch the live Claude catalog now (bypassing the listing cache) and run Codex catalog
/// discovery (runtime rows, applied live), independently of each other, then re-sync the
/// context hints and Fable rows of every connected profile.
///
/// A failed Claude fetch keeps the last good list for the listing (`models` is what `/v1/models`
/// serves) and is reported as a classified `live_error` with `live: 0`. The Codex outcome is
/// under `codex`: `{accounts, added, updated, failed: [{account, reason}]}`, or `{error}` when
/// every account failed. Codex counts as answered only with `accounts > 0`. 502 (classified
/// reasons only) when no catalog answered; 503 when neither provider runs.
pub(super) async fn models_refresh(State(app): State<Arc<AppState>>) -> Response {
    let anthropic = app.providers.get(&ProviderId::Anthropic).cloned();
    let has_openai = app.providers.contains_key(&ProviderId::OpenAi);
    if anthropic.is_none() && !has_openai {
        return anthropic_error(503, "api_error", "pooltime: no model provider is running");
    }
    let live = match &anthropic {
        Some(p) => Some(p.refresh_live_models().await),
        None => None,
    };
    let discovery = if has_openai {
        let d = crate::providers::openai::discover_codex_models(&app).await;
        crate::providers::openai::warn_inert_mappings(&app);
        Some(d)
    } else {
        None
    };
    let live_err = live
        .as_ref()
        .and_then(|r| r.as_ref().err())
        .map(|e| format!("{e:#}"));
    let codex_err = discovery
        .as_ref()
        .and_then(|r| r.as_ref().err())
        .map(|e| format!("{e:#}"));
    let live_ok = live.as_ref().is_some_and(|r| r.is_ok());
    // Codex counts as answered only when at least one ChatGPT account was asked.
    let codex_ok = matches!(&discovery, Some(Ok(d)) if d.accounts > 0);
    if !live_ok && !codex_ok {
        let mut reasons: Vec<String> = [live_err, codex_err].into_iter().flatten().collect();
        if reasons.is_empty() {
            reasons.push("no model catalog could be asked".into());
        }
        return anthropic_error(
            502,
            "api_error",
            &format!("pooltime: {}", reasons.join("; ")),
        );
    }
    let live_n = live
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map_or(0, Vec::len);
    // What `/v1/models` serves: after a failed refresh, the last good (cached) live list.
    let listed_live = match (live.and_then(Result::ok), &anthropic) {
        (Some(l), _) => Some(l),
        (None, Some(p)) => p.live_models().await.ok(),
        (None, None) => None,
    }
    .filter(|v| !v.is_empty());
    let codex = discovery.map(codex_json);
    let ids: Vec<Value> = {
        let table = app.models.read().unwrap_or_else(|e| e.into_inner());
        build_listing(listed_live.as_deref(), &table.rows_for_listing())
            .into_iter()
            .map(|m| m["id"].clone())
            .collect()
    };
    let mut out = json!({ "ok": true, "live": live_n, "models": ids });
    if let Some(e) = live_err {
        out["live_error"] = json!(e);
    }
    if let Some(c) = codex {
        out["codex"] = c;
    }
    match crate::claude_code::sync_once(&app).await {
        Ok(v) => out["profiles_synced"] = json!(v.len()),
        Err(e) => {
            // The chain may quote config.toml; the response carries only a fixed reason.
            tracing::warn!(error = %format!("{e:#}"), "profile sync after models refresh failed");
            out["profiles_synced"] = json!(0);
            out["sync_error"] = json!("profile_sync_failed");
        }
    }
    tracing::info!(live = live_n, "model catalog refreshed");
    ok(out)
}

/// The `codex` part of the refresh response (classified reasons only).
pub(super) fn codex_json(r: anyhow::Result<crate::providers::openai::CodexDiscovery>) -> Value {
    match r {
        Ok(d) => json!({
            "accounts": d.accounts,
            "added": d.added,
            "updated": d.updated,
            "failed": d.failed.iter()
                .map(|(a, reason)| json!({ "account": a.as_str(), "reason": reason }))
                .collect::<Vec<_>>(),
        }),
        Err(e) => json!({ "error": format!("{e:#}") }),
    }
}
