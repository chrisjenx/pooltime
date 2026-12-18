//! `pooltime connect [profile…]` / `pooltime disconnect [profile…]`.
//!
//! A profile is named by id (`default` for `~/.claude`, `claude-personal` for `~/.claude-personal`, …)
//! or by its settings directory. `connect` needs a running pool (spec §16) and connects only what
//! is named (or everything discovered with `--all`); with nothing named it lists what it found
//! and changes nothing, so no profile is connected by accident. `disconnect` with nothing named
//! releases every connected profile, and works with the pool down (offline, from the files).

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::{json, Value};

use super::client;
use crate::claude_code::remote::{self, current_route, HealthState, KeyCheck, Route};
use crate::claude_code::{discover, is_connected, pool_base_url, Profile};
use crate::config::{Config, Paths};
use crate::fsutil::WriteOutcome;
use crate::server::mgmt::{profile_id_arg, profiles_json, resolve_profiles};

/// An argument without `/` is always a profile id ([`profile_id_arg`]: `.claude` is `default`,
/// `.claude-work` is `claude-work`), never a directory relative to the cwd: `pooltime connect
/// .claude` inside a repository must not write the repository's `.claude/settings.json`. Ids
/// found among this user's `~/.claude*` dirs are sent as their directory (so the daemon need not
/// share `$HOME`); other ids pass through for the daemon to resolve from its config. Only an
/// argument containing `/` (`~/x`, `./x`, `x/y`, `/x`) is a path; it is made absolute.
fn normalize(args: &[String]) -> anyhow::Result<Vec<String>> {
    normalize_in(args, crate::config::home_dir().as_deref())
}

fn normalize_in(args: &[String], home: Option<&Path>) -> anyhow::Result<Vec<String>> {
    let found = home.map(discover).unwrap_or_default();
    args.iter()
        .map(|a| {
            if !a.contains('/') {
                let id = profile_id_arg(a);
                return Ok(found
                    .iter()
                    .find(|p| p.id == id)
                    .map_or(id, |p| p.settings_dir.to_string_lossy().into()));
            }
            let p = match (a.strip_prefix("~/"), home) {
                (Some(rest), Some(h)) => h.join(rest),
                (Some(_), None) => anyhow::bail!("HOME is not set; cannot resolve {a}"),
                _ => PathBuf::from(a),
            };
            let abs = std::path::absolute(&p).with_context(|| format!("resolving {a}"))?;
            Ok(abs.to_string_lossy().into_owned())
        })
        .collect()
}

fn describe(outcome: &str) -> &'static str {
    match outcome {
        "written" => "updated",
        "unchanged" => "already up to date",
        "gave_up" => "NOT changed: the file kept changing (is Claude Code writing it?); retry",
        _ => "done",
    }
}

fn print_profiles(verb: &str, list: &Value) {
    let rows = list.as_array().cloned().unwrap_or_default();
    if rows.is_empty() {
        println!("no profiles {verb}");
    }
    for p in rows {
        println!(
            "{verb} {} ({}): {}",
            p["id"].as_str().unwrap_or("?"),
            p["settings_dir"].as_str().unwrap_or("?"),
            describe(p["outcome"].as_str().unwrap_or(""))
        );
    }
}

/// `statusline`: also install the status line wrapper (`connect --statusline`); `mcp`: also
/// register the MCP server in each profile's `.claude.json` (`connect --mcp`).
pub async fn connect(
    paths: &Paths,
    profiles: Vec<String>,
    all: bool,
    statusline: bool,
    mcp: bool,
) -> anyhow::Result<i32> {
    let c = client::require(paths).await?;
    if profiles.is_empty() && !all {
        let found = crate::config::home_dir()
            .as_deref()
            .map(discover)
            .unwrap_or_default();
        eprintln!("Name the profiles to connect (or pass --all). Claude Code profiles found:");
        if found.is_empty() {
            eprintln!("  (none: no ~/.claude*/settings.json)");
        }
        for p in &found {
            let state = if is_connected(p, paths) {
                "connected"
            } else {
                "not connected"
            };
            eprintln!("  {:<12} {}  ({state})", p.id, p.settings_dir.display());
        }
        return Ok(2);
    }
    let v = c
        .post(
            "/api/v1/profiles/connect",
            json!({ "profiles": normalize(&profiles)?, "all": all, "statusline": statusline,
                "mcp": mcp }),
        )
        .await?;
    print_profiles("connected", &v["profiles"]);
    Ok(0)
}

pub async fn disconnect(paths: &Paths, profiles: Vec<String>) -> anyhow::Result<i32> {
    let names = normalize(&profiles)?;
    match client::locate(paths).await? {
        client::Located::Daemon(c) => {
            let v = c
                .post("/api/v1/profiles/disconnect", json!({ "profiles": names }))
                .await?;
            print_profiles("disconnected", &v["profiles"]);
            return Ok(0);
        }
        client::Located::Absent { addr, probe } => eprintln!(
            "warning: no pooltime answers on {addr} ({probe:?}); restoring the profiles offline"
        ),
    }
    // No pool to ask: restore from the files directly.
    let cfg = Config::load_file(paths)?;
    let targets = if names.is_empty() {
        cfg.profiles
            .iter()
            .map(crate::claude_code::profile_of)
            .collect()
    } else {
        resolve_profiles(&names, &cfg.profiles).map_err(anyhow::Error::msg)?
    };
    let outcomes = crate::claude_code::disconnect(paths, &targets)?;
    print_profiles("disconnected", &profiles_json(&targets, &outcomes));
    Ok(0)
}

// ---- --local / --remote / --direct --------------------------------------------------------------

/// Where `connect` points the profiles.
#[derive(Debug)]
pub enum Target {
    /// This machine's pool.
    Local,
    /// A pool on another machine.
    Remote {
        url: String,
        auth_token_file: Option<PathBuf>,
        no_check: bool,
    },
    /// No pool: Claude Code's own login.
    Direct,
}

/// `connect --local | --remote URL | --direct [--dry-run]`.
#[derive(Debug)]
pub struct RouteOpts {
    pub target: Target,
    pub all: bool,
    pub statusline: bool,
    pub mcp: bool,
    pub dry_run: bool,
}

/// How a route reads to the user.
fn route_label(r: &Route, local_url: Option<&str>) -> String {
    match r {
        Route::Direct => "own login (no pool)".into(),
        Route::Pool(u) if Some(u.as_str()) == local_url => format!("this machine's pool ({u})"),
        Route::Pool(u) => format!("pool at {u}"),
    }
}

/// The named profiles (or all found with `all`), resolved without asking a daemon: from the
/// `~/.claude*` dirs, the profiles this machine's pool has connected, and the remote records.
fn resolve_offline(
    paths: &Paths,
    names: &[String],
    all: bool,
    home: Option<&Path>,
) -> anyhow::Result<Vec<Profile>> {
    let found = home.map(discover).unwrap_or_default();
    if all {
        return Ok(found);
    }
    let cfg = Config::load_file(paths).unwrap_or_default();
    let remote = remote::records(paths);
    let from_dir = |dir: &Path| match home {
        Some(h) => Profile::from_dir(dir, h),
        None => Profile::from_dir(dir, Path::new("/nonexistent")),
    };
    normalize_in(names, home)?
        .into_iter()
        .map(|n| {
            if n.contains('/') {
                return Ok(from_dir(Path::new(&n)));
            }
            if let Some(p) = found.iter().find(|p| p.id == n) {
                return Ok(p.clone());
            }
            if let Some(r) = cfg.profiles.iter().find(|r| r.id == n) {
                return Ok(crate::claude_code::profile_of(r));
            }
            if let Some(r) = remote.iter().find(|r| r.id == n) {
                return Ok(from_dir(&r.settings_dir));
            }
            anyhow::bail!("no Claude Code profile {n:?} found (name it by its directory instead)")
        })
        .collect()
}

fn list_routes(found: &[Profile], local_url: Option<&str>) {
    eprintln!("Name the profiles (or pass --all). Claude Code profiles found:");
    if found.is_empty() {
        eprintln!("  (none: no ~/.claude*/settings.json)");
    }
    for p in found {
        eprintln!(
            "  {:<16} {}  ({})",
            p.id,
            p.settings_dir.display(),
            route_label(&current_route(p), local_url)
        );
    }
}

/// `connect --local | --remote URL | --direct`, and `--dry-run` of any of them.
pub async fn route(paths: &Paths, names: Vec<String>, opts: RouteOpts) -> anyhow::Result<i32> {
    let home = crate::config::home_dir();
    let local_url = Config::load(paths).ok().map(|c| pool_base_url(&c));
    if names.is_empty() && !opts.all {
        list_routes(
            &home.as_deref().map(discover).unwrap_or_default(),
            local_url.as_deref(),
        );
        return Ok(2);
    }
    let targets = resolve_offline(paths, &names, opts.all, home.as_deref())?;
    if targets.is_empty() {
        println!("no profiles found");
        return Ok(0);
    }
    let local = local_url.as_deref();
    match opts.target {
        Target::Local => route_local(paths, names, &targets, &opts, local).await,
        Target::Direct => route_direct(paths, &targets, opts.dry_run, local),
        Target::Remote {
            ref url,
            ref auth_token_file,
            no_check,
        } => {
            let url = remote::normalize_url(url)?;
            route_remote(
                paths,
                &targets,
                &url,
                auth_token_file.as_deref(),
                no_check,
                &opts,
                local,
            )
            .await
        }
    }
}

async fn route_local(
    paths: &Paths,
    names: Vec<String>,
    targets: &[Profile],
    opts: &RouteOpts,
    local_url: Option<&str>,
) -> anyhow::Result<i32> {
    let located = client::locate(paths).await?;
    let up = matches!(located, client::Located::Daemon(_));
    if opts.dry_run {
        let to = local_url.unwrap_or("this machine's pool");
        for p in targets {
            println!(
                "would point {} ({}): {} -> this machine's pool ({to})",
                p.id,
                p.settings_dir.display(),
                route_label(&current_route(p), local_url)
            );
        }
        return Ok(if up {
            println!("this machine's pool answers: ok");
            0
        } else {
            println!(
                "this machine's pool does NOT answer: start it first (`pooltime service install`)"
            );
            1
        });
    }
    let code = connect(paths, names, opts.all, opts.statusline, opts.mcp).await?;
    if code == 0 {
        for p in targets {
            remote::forget(paths, &p.id)?;
        }
    }
    Ok(code)
}

fn route_direct(
    paths: &Paths,
    targets: &[Profile],
    dry_run: bool,
    local_url: Option<&str>,
) -> anyhow::Result<i32> {
    let mut code = 0;
    for p in targets {
        let from = route_label(&current_route(p), local_url);
        if dry_run {
            println!(
                "would point {} ({}): {from} -> own login (no pool)",
                p.id,
                p.settings_dir.display()
            );
            continue;
        }
        let d = remote::point_direct(paths, p)?;
        if d.outcome == WriteOutcome::GaveUp {
            code = 1;
        }
        println!(
            "{} ({}): {from} -> own login: {}",
            p.id,
            p.settings_dir.display(),
            describe(outcome_str(d.outcome))
        );
        if let Some(b) = d.backup {
            println!("  pool keys no snapshot accounted for were removed; the file as it was is saved in {}", b.display());
        }
    }
    if !dry_run && code == 0 {
        println!(
            "Claude Code in these profiles now uses its own login: start `claude` (sessions already \
             running keep their old settings until restarted) and `/login` if it asks."
        );
    }
    Ok(code)
}

fn outcome_str(o: WriteOutcome) -> &'static str {
    match o {
        WriteOutcome::Written => "written",
        WriteOutcome::Unchanged => "unchanged",
        _ => "gave_up",
    }
}

async fn route_remote(
    paths: &Paths,
    targets: &[Profile],
    url: &str,
    key_file: Option<&Path>,
    no_check: bool,
    opts: &RouteOpts,
    local_url: Option<&str>,
) -> anyhow::Result<i32> {
    // One key from the file, else each profile's own.
    let given = key_file.map(remote::read_key_file).transpose()?;
    let mut plan: Vec<(&Profile, String)> = Vec::new();
    for p in targets {
        match given.clone().or_else(|| remote::current_token(p)) {
            Some(k) => plan.push((p, k)),
            None => anyhow::bail!(
                "profile {} sends no pool key yet: pass --auth-token-file PATH with the remote \
                 pool's key (its proxy_key, or the key `agent join` wrote for this machine)",
                p.id
            ),
        }
    }

    let http = remote::http_client()?;
    let health = remote::probe_health(&http, url).await;
    let mut problems = Vec::new();
    match &health.state {
        HealthState::Ok => println!(
            "{url}: pooltime {}, {} of {} accounts ready",
            health.version.as_deref().unwrap_or("?"),
            health.available.map_or("?".into(), |n| n.to_string()),
            health.accounts.map_or("?".into(), |n| n.to_string()),
        ),
        HealthState::Draining => problems.push(format!("{url} is restarting; retry in a moment")),
        HealthState::NotPooltime => problems.push(format!("{url} does not answer as a pooltime")),
        HealthState::Unreachable(why) => problems.push(format!("{url}: {why}")),
    }
    if health.state == HealthState::Ok {
        let mut keys: Vec<&String> = plan.iter().map(|(_, k)| k).collect();
        keys.sort();
        keys.dedup();
        for k in keys {
            let who: Vec<&str> = plan
                .iter()
                .filter(|(_, pk)| pk == k)
                .map(|(p, _)| p.id.as_str())
                .collect();
            match remote::check_key(&http, url, k).await {
                KeyCheck::Accepted => println!("key of {}: accepted", who.join(", ")),
                KeyCheck::Rejected => problems.push(format!(
                    "the pool refuses the key of {} (pass --auth-token-file with its key)",
                    who.join(", ")
                )),
                KeyCheck::Unclear(s) => problems.push(format!(
                    "the key check of {} got HTTP {s} (is this a current pooltime?)",
                    who.join(", ")
                )),
                KeyCheck::Unreachable => {
                    problems.push(format!("the key check of {} got no answer", who.join(", ")))
                }
            }
        }
        if health.available == Some(0) {
            eprintln!("warning: the remote pool has no account ready right now");
        }
    }
    for p in &problems {
        eprintln!("{}: {p}", if no_check { "warning" } else { "error" });
    }
    if !problems.is_empty() && !no_check {
        if !opts.dry_run {
            eprintln!("nothing was changed (--no-check switches anyway)");
        }
        return Ok(1);
    }
    let catalog = remote::fetch_catalog(&http, url).await;

    let mut code = 0;
    for (p, key) in &plan {
        let from = route_label(&current_route(p), local_url);
        if opts.dry_run {
            println!(
                "would point {} ({}): {from} -> pool at {url}",
                p.id,
                p.settings_dir.display()
            );
            continue;
        }
        let o = remote::point_remote(paths, p, url, key, catalog.as_deref())?;
        if o == WriteOutcome::GaveUp {
            code = 1;
        }
        println!(
            "{} ({}): {from} -> pool at {url}: {}",
            p.id,
            p.settings_dir.display(),
            describe(outcome_str(o))
        );
        if opts.statusline {
            let bin = std::env::current_exe().context("finding the pooltime binary")?;
            crate::claude_code::statusline::install(p, paths, &bin)
                .context("installing the status line")?;
        }
    }
    if !opts.dry_run && code == 0 {
        println!(
            "New Claude Code sessions use the remote pool; restart running ones. Back: \
             `pooltime connect --local <profile>` (this machine's pool) or `--direct` (own login)."
        );
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_become_absolute_dirs() {
        let home = tempfile::tempdir().unwrap();
        let prof = home.path().join(".claude-work2");
        std::fs::create_dir_all(&prof).unwrap();
        std::fs::write(prof.join("settings.json"), "{}").unwrap();
        let args: Vec<String> = [
            "/abs/dir",
            "rel/dir",
            "~/x",
            "claude-work2",
            "other",
            ".claude-work2",
            ".claude",
            "./.claude",
        ]
        .map(String::from)
        .to_vec();
        let out = normalize_in(&args, Some(home.path())).unwrap();
        assert_eq!(out[0], "/abs/dir");
        assert!(Path::new(&out[1]).is_absolute() && out[1].ends_with("rel/dir"));
        assert_eq!(out[2], home.path().join("x").to_string_lossy());
        assert_eq!(
            out[3],
            prof.to_string_lossy(),
            "a discovered id becomes its dir"
        );
        assert_eq!(out[4], "other", "unknown ids pass through to the daemon");
        assert_eq!(out[5], prof.to_string_lossy(), "a dotted name is an id");
        assert_eq!(out[6], "default", "`.claude` is never the cwd's .claude");
        assert!(
            Path::new(&out[7]).is_absolute() && out[7].ends_with(".claude"),
            "an explicit ./ path is a path"
        );
    }
}
