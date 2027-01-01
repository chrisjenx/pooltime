//! `pooltime agent doctor`: is this machine ready to run the fleet's sessions? One line per check
//! (`✓` fine, `!` worth a look, `✗` broken, `i` for information), like `pooltime doctor`.

use crate::fleet::launcher::{
    adopt,
    slots::{self, Slots},
};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use super::config::{AgentConfig, OwnWorktrees};
use super::runner::RelayFault;
use super::trust;
use crate::claude_code::Profile;
use crate::fleet::proto::{FleetUpdate, MachineUpdate, PROTOCOL_VERSION, VERSION_HEADER};
use crate::version::Version;

const TIMEOUT: Duration = Duration::from_secs(10);
/// How long a message that couldn't be sent on is something to look at.
const RELAY_FAULT_COUNTS: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Ok,
    Warn,
    Fail,
    /// For information only: something not set up that is optional.
    Info,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub mark: Mark,
    pub text: String,
}

impl Check {
    pub(in crate::fleet::agent) fn ok(text: impl Into<String>) -> Check {
        Check {
            mark: Mark::Ok,
            text: text.into(),
        }
    }
    pub(in crate::fleet::agent) fn warn(text: impl Into<String>) -> Check {
        Check {
            mark: Mark::Warn,
            text: text.into(),
        }
    }
    fn fail(text: impl Into<String>) -> Check {
        Check {
            mark: Mark::Fail,
            text: text.into(),
        }
    }
}

impl std::fmt::Display for Check {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mark = match self.mark {
            Mark::Ok => "✓",
            Mark::Warn => "!",
            Mark::Fail => "✗",
            Mark::Info => "i",
        };
        write!(f, "{mark} {}", self.text)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub lines: Vec<Check>,
}

impl Report {
    /// What two checks say in the same words, once.
    pub fn once(&mut self) {
        let mut said = std::collections::HashSet::new();
        self.lines.retain(|c| said.insert(c.text.clone()));
    }

    /// Any `✗`.
    pub fn failed(&self) -> bool {
        self.lines.iter().any(|c| c.mark == Mark::Fail)
    }
}

/// Where the prompt to enter a worktree of the same project is answered here (`[prompts]`).
pub fn check_own_worktrees(on: &OwnWorktrees) -> Check {
    let what = "entering a worktree of the same project";
    let asks = format!("{what}: asks you when Claude Code does");
    let known = |p: &&String| crate::fleet::proto::valid_github_project(p);
    let (of, odd) = match on {
        OwnWorktrees::Unknown(v) => {
            return Check::warn(format!(
                "{asks} ([prompts] own_worktrees is {v}: it takes true, false or a list of \
                 \"owner/repo\")"
            ))
        }
        on if on.is_off() => {
            return Check {
                mark: Mark::Info,
                text: format!("{asks} ([prompts] own_worktrees is off)"),
            }
        }
        OwnWorktrees::All(_) => ("every project on this machine".to_owned(), vec![]),
        OwnWorktrees::Of(projects) => {
            let (good, odd): (Vec<_>, Vec<_>) = projects.iter().partition(known);
            let good: Vec<&str> = good.into_iter().map(String::as_str).collect();
            (good.join(", "), odd)
        }
    };
    let odd = (!odd.is_empty()).then(|| {
        format!(
            "[prompts] own_worktrees has {odd:?}, which can't be listed and covers nothing: it takes \
             \"owner/repo\", and no name that starts with a dot"
        )
    });
    if let (true, Some(odd)) = (of.is_empty(), &odd) {
        return Check::warn(format!("{asks} ({odd})"));
    }
    let yes = format!(
        "{what}: yes without asking you in {of}, also one with somebody else's pull request, whose \
         CLAUDE.md, settings and hooks are then loaded ([prompts] own_worktrees)"
    );
    match odd {
        Some(odd) => Check::warn(format!("{yes}; {odd}")),
        None => Check::ok(yes),
    }
}

/// Whether a view can allow or deny a permission prompt of a session here (`[prompts] answers`).
pub fn check_prompt_answers(on: bool) -> Check {
    if on {
        Check::ok(
            "permission prompts: a view can allow or deny them ([prompts] answers is on; an agent \
             started with it off needs a restart)",
        )
    } else {
        Check {
            mark: Mark::Info,
            text: "permission prompts: answered in the session only ([prompts] answers is off)"
                .into(),
        }
    }
}

/// The checks of `[prompts]`, in the order `run` says them.
pub fn check_prompts(cfg: &AgentConfig) -> Vec<Check> {
    vec![
        check_own_worktrees(&cfg.prompts.own_worktrees),
        check_prompt_answers(cfg.prompts.answers),
    ]
}

/// Every check, the network ones included (the fleet server, the inference endpoint).
pub async fn run(cfg: &AgentConfig) -> Report {
    let home = crate::config::home_dir().unwrap_or_default();
    let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let mut lines = vec![Check::ok(format!(
        "agent.toml: machine {} of {}",
        cfg.machine, cfg.server
    ))];
    let (fleet_profiles, fleet_update) = match whoami(cfg).await {
        Ok((check, ids, update)) => {
            lines.push(check);
            (ids, update)
        }
        Err(check) => {
            lines.push(check);
            (None, None)
        }
    };
    lines.extend(check_path(cfg).await);
    lines.push(check_claude(&cfg.claude, std::env::var_os("PATH")));
    let dirs = cfg.profile_dirs(env_dir.clone());
    lines.push(check_pooltime_update(
        cfg.auto_update,
        crate::cli::update::this_install()
            .ok()
            .map(|(_, m)| m)
            .as_ref(),
        fleet_update.as_ref(),
        super::update::load(&super::runner::state_dir(cfg)),
    ));
    let cc_dir = dirs
        .first()
        .cloned()
        .unwrap_or_else(|| home.join(".claude"));
    let cc = cfg.claude_cli();
    let cc_version = cc
        .run(&["--version"], None)
        .await
        .ok()
        .and_then(|out| super::runner::parse_version(&out));
    if let Some(c) = check_claude_version(
        cc_version.as_deref(),
        fleet_update.as_ref(),
        super::update::claude_hold(
            &cc_dir,
            super::update::resolve_program(&cfg.claude).as_deref(),
        ),
    ) {
        lines.push(c);
    }
    lines.extend(check_shell_waits(cfg, &cc, &home).await);
    lines.extend(check_repos(cfg, &dirs, &home));
    lines.extend(check_prompts(cfg));
    {
        use super::resume::comes_back;
        let start = tokio::task::spawn_blocking(comes_back::look).await;
        let state = super::runner::state_dir(cfg);
        lines.extend(comes_back::sessions(cfg.resume.enabled, &state));
        lines.extend(comes_back::check(start.unwrap_or_default(), cfg.location));
    }
    let default_dir = dirs
        .first()
        .cloned()
        .unwrap_or_else(|| home.join(".claude"));
    lines.push(check_inference(&default_dir, &home).await);
    let (d, cj) = (default_dir.clone(), trust::claude_json(&default_dir, &home));
    if let Ok(Some(c)) = tokio::task::spawn_blocking(move || check_orphan_memory(&d, &cj)).await {
        lines.push(c);
    }
    let id = Profile::from_dir(&default_dir, &home).id;
    if let Some(c) = check_profile(&id, fleet_profiles.as_deref().unwrap_or(&[])) {
        lines.push(c);
    }
    let state = super::runner::state_dir(cfg);
    let profiles: Vec<(String, PathBuf)> = dirs
        .iter()
        .map(|d| (Profile::from_dir(d, &home).id, d.clone()))
        .collect();
    let (cfg2, version) = (cfg.clone(), cc_version.clone());
    if let Ok(peers) = tokio::task::spawn_blocking(move || {
        let standins = super::peers::running_standins(&state.join("peers.json"));
        check_peers(
            &cfg2,
            std::env::consts::OS,
            &profiles,
            version.as_deref(),
            standins.len(),
            super::runner::last_relay_error(&state.join(super::runner::RELAY_ERROR_FILE)),
        )
    })
    .await
    {
        lines.extend(peers);
    }
    if super::peer_settings::wanted(&cfg.peers, &id, std::env::consts::OS) {
        let settings = default_dir.join("settings.json");
        if let Ok(line) =
            tokio::task::spawn_blocking(move || super::peer_settings::describe(&settings)).await
        {
            lines.push(Check::ok(format!("peers: {line}")));
        }
    }
    Report { lines }
}

/// The profiles in which no waiting shell can be checked ([`super::shell_waits`]) for how this
/// machine is set up, and why. Nothing when all is well.
async fn check_shell_waits(
    cfg: &AgentConfig,
    base: &crate::fleet::claude::ClaudeCli,
    home: &Path,
) -> Vec<Check> {
    // A set that can't be made stops the agent itself, which says why.
    let Ok(set) = super::profiles::ProfileSet::new(cfg, base, home) else {
        return Vec::new();
    };
    let work = super::model_run::work_dir(&super::runner::state_dir(cfg));
    let mut out = Vec::new();
    for p in set.all().iter().filter(|p| p.dir.is_dir()) {
        if let Err(e) = super::model_run::ready(&p.cli, &work).await {
            out.push(Check::warn(format!(
                "can't tell in profile {} whether a waiting shell needs you: {e:#}",
                p.id
            )));
        }
    }
    out
}

/// Claude memory folders whose project folder is gone (a moved repo): names and file counts.
fn check_orphan_memory(config_dir: &Path, claude_json: &Path) -> Option<Check> {
    let orphans = super::sync::orphaned_memory(config_dir, claude_json);
    if orphans.is_empty() {
        return None;
    }
    let list: Vec<String> = orphans
        .iter()
        .map(|(slug, n)| format!("{slug} ({n} files)"))
        .collect();
    Some(Check::warn(format!(
        "memory of projects whose folder is gone: {}; merge one into its repo with pooltime agent share --adopt-memory SLUG REPO",
        list.join(", ")
    )))
}

/// Which way this machine reaches the fleet server, when there is more than its name, and whether
/// that name leads outside although the server is in this network.
async fn check_path(cfg: &AgentConfig) -> Vec<Check> {
    let route = crate::fleet::route::Route::of(&cfg.server, cfg.trust, &cfg.cert, &cfg.token);
    let Ok(route) = route else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if route.offered() {
        out.push(match route.direct_now().await {
            Some(at) => Check::ok(format!("fleet server reached directly, at {at}")),
            None => Check {
                mark: Mark::Info,
                text: "fleet server reached by its name: not in its network, or its port is \
                       closed there"
                    .into(),
            },
        });
    }
    if let Ok(Some(at)) = route.outside().await {
        out.push(Check::warn(format!(
            "the fleet server is in this network, at {at}, but its name leads outside ({}): \
             connections by the name go out and come back, and stop when the internet line does. \
             Have your DNS give its internal address here",
            route.dialed()
        )));
    }
    out
}

/// What `whoami` said: the check, the profile ids the other machines serve, and the fleet's
/// version target (none from an older server).
type Whoami = (Check, Option<Vec<String>>, Option<FleetUpdate>);

/// `GET /fleet/v1/whoami` with the agent's token.
async fn whoami(cfg: &AgentConfig) -> Result<Whoami, Check> {
    let http = crate::fleet::route::Http::by_name_only(cfg)
        .map_err(|e| Check::fail(format!("fleet server: {e:#}")))?;
    let url = format!("{}/fleet/v1/whoami", cfg.server.trim_end_matches('/'));
    let resp = http
        .get(&url)
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(&cfg.token)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| {
            let dialed = e
                .dialed()
                .map(|d| format!(" (dialed {d})"))
                .unwrap_or_default();
            Check::fail(format!("fleet server {} unreachable{dialed}", cfg.server))
        })?;
    match resp.status().as_u16() {
        200 => {}
        401 => {
            return Err(Check::fail(
                "fleet server refuses this machine's token (revoked or replaced?): join again with a new code",
            ))
        }
        404 => {
            return Ok((
                Check::warn(format!(
                    "fleet server {} reachable, but too old to check the token (update it)",
                    cfg.server
                )),
                None,
                None,
            ))
        }
        s => return Err(Check::fail(format!("fleet server answered {s}"))),
    }
    let v: Value = match resp.bytes().await {
        Ok(b) => serde_json::from_slice(&b).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    let ids = v["fleet_profiles"].as_array().map(|a| {
        a.iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect()
    });
    let update = serde_json::from_value(v["update"].clone()).ok();
    Ok((
        Check::ok(format!(
            "fleet server {} reachable, token valid ({} {})",
            cfg.server,
            v["role"].as_str().unwrap_or("?"),
            v["name"].as_str().unwrap_or("?")
        )),
        ids,
        update,
    ))
}

/// This machine's update to `version` failed: said the same whether the server or the launcher
/// tells of it, and then only once ([`Report::once`]).
fn check_failed_update(version: &str, current: &str, why: &str) -> Check {
    let why = crate::fleet::proto::update_cause(version, why);
    Check::warn(format!(
        "update to {version} failed here, still on {current}: {why}; run pooltime fleet update to \
         try again"
    ))
}

/// The version and why, when what the server says this machine waits for is its own failure.
fn own_failure(waits: Option<&str>) -> Option<(&str, &str)> {
    waits?
        .strip_prefix(crate::fleet::server::rollout::OWN_FAILURE)?
        .split_once(" failed: ")
}

/// This machine's pooltime against the fleet's version: auto-update on or off, behind or not,
/// why it can't update, and the last attempt.
pub fn check_pooltime_update(
    auto_update: bool,
    method: Option<&crate::cli::update::Method>,
    fleet: Option<&FleetUpdate>,
    last: Option<MachineUpdate>,
) -> Check {
    use super::update::{plan, target_of, Plan, Target};
    let current = Version::parse(env!("CARGO_PKG_VERSION")).expect("own version");
    let last_words = last
        .as_ref()
        .and_then(|l| {
            let result = l.result.as_deref()?;
            let when = l
                .attempt_ms
                .map(|ms| {
                    let ago = Duration::from_millis(crate::util::now_ms().saturating_sub(ms));
                    format!(" ({} ago)", crate::util::human_duration(ago))
                })
                .unwrap_or_default();
            Some(format!("; last update: {result}{when}"))
        })
        .unwrap_or_default();
    let (target, pinned, policy) = match target_of(fleet) {
        Some(Target::Version { version, pinned }) => {
            let servers = |f: &FleetUpdate| f.version.as_ref() == Some(&f.server_version);
            let policy = if pinned {
                "pinned"
            } else if !fleet.is_some_and(servers) {
                "the newest release"
            } else {
                "the server's version"
            };
            (Some(version), pinned, policy)
        }
        Some(Target::Latest) if fleet.is_none() => {
            (None, false, "the newest release (older server)")
        }
        Some(Target::Latest) => (None, false, "the newest release"),
        None => (None, false, "a policy this agent doesn't know"),
    };
    let waits = fleet.and_then(|f| f.waits.as_deref());
    let fleet_words = match &target {
        _ if waits.is_some() => format!("waits to update: {}", waits.unwrap_or_default()),
        Some(t) => format!("fleet: {t}, {policy}"),
        None => format!("fleet: {policy}"),
    };
    if !auto_update {
        return Check::warn(format!(
            "pooltime {current} ({fleet_words}); auto-update off: pooltime agent set --auto-update on{last_words}"
        ));
    }
    let Some(target) = target else {
        return Check::ok(format!(
            "pooltime {current} ({fleet_words}); auto-update on{last_words}"
        ));
    };
    let unknown = crate::cli::update::Method::Unknown {
        why: "could not locate the binary".into(),
    };
    match plan(method.unwrap_or(&unknown), &current, &target, pinned) {
        // This machine's own update is what failed.
        Plan::Current if own_failure(waits).is_some() => {
            let (version, why) = own_failure(waits).unwrap_or_default();
            check_failed_update(version, &current.to_string(), why)
        }
        Plan::Current => Check::ok(format!(
            "pooltime {current} ({fleet_words}); auto-update on{last_words}"
        )),
        Plan::Install(_) => Check::warn(format!(
            "pooltime {current} is behind the fleet's {target}; the agent updates it within the \
             hour (or once running turns finish){last_words}"
        )),
        Plan::Blocked(why) => Check::warn(format!(
            "pooltime {current} ({fleet_words}) can't update itself: {why}{last_words}"
        )),
    }
}

/// This machine's Claude Code against the newest one in the fleet, and whether its own updates
/// are off. `None` when there is nothing to say (no version from either side).
pub fn check_claude_version(
    mine: Option<&str>,
    fleet: Option<&FleetUpdate>,
    hold: Option<super::update::ClaudeHold>,
) -> Option<Check> {
    use super::update::ClaudeHold;
    let newest = fleet.and_then(|f| f.claude_code_newest.as_deref());
    let Some(m) = mine else {
        return Some(Check::warn("Claude Code: `claude --version` failed"));
    };
    let older = newest.filter(|n| {
        Version::parse(m)
            .zip(Version::parse(n))
            .is_some_and(|(m, n)| m < n)
    });
    Some(match (older, hold) {
        // The owner turned its updates off: worth a look every time.
        (_, Some(h @ ClaudeHold::Off(_))) => Check::warn(format!(
            "Claude Code {m}{}; {}, so it won't keep up by itself",
            older
                .map(|n| format!(", older than the fleet's newest {n}"))
                .unwrap_or_default(),
            h.why()
        )),
        // It updates on its own schedule: said, not warned about.
        (Some(n), Some(h)) => Check::ok(format!(
            "Claude Code {m} (the fleet's newest is {n}; {})",
            h.why()
        )),
        (Some(n), None) => Check::warn(format!(
            "Claude Code {m}, older than the fleet's newest {n}: claude update"
        )),
        (None, _) if newest.is_some() => Check::ok(format!("Claude Code {m} (the fleet's newest)")),
        (None, _) => Check::ok(format!("Claude Code {m}")),
    })
}

/// The program of a `claude` command line: past a leading `env` and its `VAR=value` words.
pub(crate) fn program(argv: &[String]) -> Option<&str> {
    let mut words = argv.iter().map(String::as_str);
    let first = words.next()?;
    if first.rsplit('/').next() != Some("env") {
        return Some(first);
    }
    words.find(|w| !w.contains('=') && !w.starts_with('-'))
}

fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Whether the agent's `claude` resolves. A bare name works only where its folder is on `PATH`,
/// which a launchd service's may not be (`~/.local/bin`): worth pinning to an absolute path.
pub fn check_claude(argv: &[String], path: Option<OsString>) -> Check {
    let Some(prog) = program(argv) else {
        return Check::fail("claude command is empty (pooltime agent set --claude ...)");
    };
    if prog.contains('/') {
        return if executable(Path::new(prog)) {
            Check::ok(format!("claude: {prog}"))
        } else {
            Check::fail(format!("claude: {prog} is not an executable file"))
        };
    }
    let found = path.as_ref().and_then(|p| {
        std::env::split_paths(p)
            .map(|d| d.join(prog))
            .find(|f| executable(f))
    });
    match found {
        Some(abs) => Check::warn(format!(
            "claude is the bare name `{prog}` (here {}); a service's PATH may not find it: pooltime agent set --claude \"$(command -v {prog})\"",
            abs.display()
        )),
        None => Check::fail(format!(
            "claude: `{prog}` is not on PATH; install Claude Code (curl -fsSL https://claude.ai/install.sh | bash)"
        )),
    }
}

/// Each named repo exists and is trusted in every served profile (`dirs`).
pub fn check_repos(cfg: &AgentConfig, dirs: &[PathBuf], home: &Path) -> Vec<Check> {
    let mut out = Vec::new();
    for dir in dirs {
        if !dir.is_dir() {
            out.push(Check::fail(format!(
                "profile {} is missing",
                trust::shown(dir, home)
            )));
        }
    }
    if cfg.repos.is_empty() {
        out.push(Check::warn(
            "no repos (pooltime agent set --repo NAME=PATH)",
        ));
    }
    for (name, path) in &cfg.repos {
        let path = super::config::expand_home(path);
        if !path.is_dir() {
            out.push(Check::fail(format!(
                "repo {name}: {} is missing",
                path.display()
            )));
            continue;
        }
        let untrusted: Vec<String> = dirs
            .iter()
            .filter(|d| !trust::is_trusted(&trust::claude_json(d, home), &path))
            .map(|d| trust::shown(d, home))
            .collect();
        if untrusted.is_empty() {
            out.push(Check::ok(format!(
                "repo {name}: {} (trusted)",
                path.display()
            )));
        } else {
            out.push(Check::fail(format!(
                "repo {name} not trusted in {}: pooltime agent trust {name}",
                untrusted.join(", ")
            )));
        }
    }
    out
}

/// `env.ANTHROPIC_BASE_URL` and `env.ANTHROPIC_AUTH_TOKEN` of a profile's `settings.json`.
pub fn inference_settings(settings: &Path) -> Option<(String, String)> {
    let v: Value = serde_json::from_slice(&std::fs::read(settings).ok()?).ok()?;
    let env = v.get("env")?;
    let get = |k: &str| {
        env.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    };
    Some((get("ANTHROPIC_BASE_URL")?, get("ANTHROPIC_AUTH_TOKEN")?))
}

/// The default profile reaches inference with its key (never printed).
async fn check_inference(dir: &Path, home: &Path) -> Check {
    let settings = dir.join("settings.json");
    let Some((base, token)) = inference_settings(&settings) else {
        return Check::fail(format!(
            "inference not configured in {}: run `pooltime agent setup --base-url URL --auth-token-file FILE --claude-config-dir {}`",
            trust::shown(&settings, home),
            trust::shown(dir, home)
        ));
    };
    let url = format!("{}/v1/models", base.trim_end_matches('/'));
    let http = match reqwest::Client::builder().timeout(TIMEOUT).build() {
        Ok(h) => h,
        Err(e) => return Check::fail(format!("inference: {e}")),
    };
    match http
        .get(&url)
        .bearer_auth(&token)
        .header("x-api-key", &token)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => Check::ok(format!("inference: {base} answers")),
        Ok(r) if matches!(r.status().as_u16(), 401 | 403) => {
            Check::fail(format!("inference: {base} refused the key"))
        }
        Ok(r) => Check::fail(format!("inference: {base} answered {}", r.status())),
        Err(_) => Check::fail(format!("inference: {base} unreachable")),
    }
}

/// `!` when other machines serve profiles and none of them has this machine's default
/// profile's `id`: its sessions would show as a profile of their own.
pub fn check_profile(id: &str, fleet: &[String]) -> Option<Check> {
    if fleet.is_empty() {
        return None;
    }
    Some(if fleet.iter().any(|f| f == id) {
        Check::ok(format!("profile {id} matches the fleet"))
    } else {
        Check::warn(format!(
            "profile {id} is served by no other machine (they serve {}): its sessions show as a separate profile",
            fleet.join(", ")
        ))
    })
}

/// The `[peers]` section: off and why, or each peered profile's version gate (`profiles`: id and
/// settings dir; `cc_version` this machine's Claude Code), how many stand-ins run and the last
/// relay error.
pub fn check_peers(
    cfg: &AgentConfig,
    os: &str,
    profiles: &[(String, PathBuf)],
    cc_version: Option<&str>,
    standins: usize,
    last_error: Option<RelayFault>,
) -> Vec<Check> {
    let p = &cfg.peers;
    if !p.enabled {
        return vec![Check::ok("peers: off")];
    }
    if os != "macos" {
        return vec![Check::ok("peers: off (macOS only)")];
    }
    // Stand-in entries carry the marker: the reader leaves them out.
    let skip: std::collections::HashSet<u32> = Default::default();
    let mut lines: Vec<Check> = profiles
        .iter()
        .filter(|(id, _)| p.wants_profile(id))
        .map(|(id, dir)| {
            let live = super::peers::gate_entries(&dir.join("sessions"), &skip);
            match super::peers::peers_gate(cc_version, &live) {
                Ok(()) => Check::ok(format!("peers in {id}: on")),
                Err(why) => Check::warn(format!("peers in {id}: off: {why}")),
            }
        })
        .collect();
    if lines.is_empty() {
        return vec![Check::warn(
            "peers: no served profile is listed in [peers] profiles",
        )];
    }
    let onoff = |b: bool| if b { "on" } else { "off" };
    lines.push(Check::ok(format!(
        "peers: {standins} stand-ins running; messages in {}, starts {}",
        onoff(p.inbound),
        onoff(p.accept_starts)
    )));
    if let Some(e) = last_error {
        let when = e.ago.map_or(String::new(), |d| {
            format!(", {} ago", crate::util::human_duration(d))
        });
        let text = format!("peers: last relay error{when}: {}", e.error);
        lines.push(match e.ago.is_some_and(|d| d >= RELAY_FAULT_COUNTS) {
            true => Check::ok(text),
            false => Check::warn(text),
        });
    }
    lines
}

/// The agent's service (installed, running) and how many `pooltime agent run` processes there
/// are: checks on this machine only, no network.
pub fn local_checks(paths: &crate::config::Paths) -> Vec<Check> {
    use crate::fleet::service;
    let job = service::Job::new(service::Role::Agent);
    let log = paths.logs.join("fleet-agent.log");
    let mut lines = vec![match service::status(&job, paths) {
        Ok(s) => check_service(&s, &log),
        Err(e) => Check::warn(format!("agent service: couldn't tell ({e:#})")),
    }];
    let fleet = paths.fleet_dir();
    if let Ok(service::Status::Installed { at, .. }) = service::status(&job, paths) {
        let on = std::fs::read_to_string(&at).is_ok_and(|d| {
            d.contains(&*service::xml(
                &slots::launcher_bin(&fleet).to_string_lossy(),
            ))
        });
        lines.extend(check_launcher(
            on,
            at.starts_with("/Library/LaunchDaemons"),
            &Slots::load(&fleet).unwrap_or_default(),
            adopt::Failed::load(&fleet).as_ref(),
        ));
    }
    let ps = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "args="])
        .output();
    if let Some(out) = ps.ok().filter(|o| o.status.success()) {
        if let Some(c) = check_processes(&agent_processes(&String::from_utf8_lossy(&out.stdout))) {
            lines.push(c);
        }
    }
    if let Ok((exe, method @ crate::cli::update::Method::Homebrew { .. })) =
        crate::cli::update::this_install()
    {
        let bin = crate::cli::update::installed_bin(&method, &exe);
        let stuck = crate::brew::stuck(&crate::brew::ps(), crate::brew::STUCK_AFTER);
        lines.extend(check_homebrew(&bin, bin.exists(), &stuck));
    }
    lines
}

/// Whether the launcher runs the service (`on`), so that a failed update goes back by itself, and
/// what went back.
fn check_launcher(
    on: bool,
    headless: bool,
    slots: &Slots,
    failed: Option<&adopt::Failed>,
) -> Vec<Check> {
    if !on {
        let install = match headless {
            true => "pooltime agent service install --headless",
            false => "pooltime agent service install",
        };
        let why = match (failed, headless) {
            (Some(f), _) => format!("moving to it failed ({})", f.why),
            (None, true) => {
                "a headless daemon needs root for it, and not over `pooltime ssh`".into()
            }
            (None, false) => "the agent moves to it by itself soon".into(),
        };
        return vec![Check::warn(format!(
            "an update that fails can't go back by itself: the service doesn't use the launcher \
             yet; {why}: {install}"
        ))];
    }
    let mut lines = vec![Check::ok(match (&slots.trial, &slots.previous) {
        (Some(t), _) => format!("launcher: {t} is on trial, {} waits", slots.current),
        (None, Some(p)) => format!(
            "launcher: {} runs, {p} is kept to go back to",
            slots.current
        ),
        (None, None) => format!("launcher: {} runs", slots.current),
    })];
    lines.extend(
        slots
            .refused
            .iter()
            .map(|(v, why)| check_failed_update(v, &slots.current, why)),
    );
    lines
}

/// A Homebrew upgrade that hangs, and a command it took away: `None` when neither.
pub fn check_homebrew(bin: &Path, there: bool, stuck: &[u32]) -> Option<Check> {
    let pids: Vec<String> = stuck.iter().map(u32::to_string).collect();
    let end = format!("kill -9 {}", pids.join(" "));
    match (there, stuck.is_empty()) {
        (true, true) => None,
        (true, false) => Some(Check::warn(format!(
            "a Homebrew upgrade of pooltime is stuck: {end}"
        ))),
        (false, true) => Some(Check::fail(format!(
            "{} is missing (a Homebrew upgrade that didn't finish): brew link pooltime",
            bin.display()
        ))),
        (false, false) => Some(Check::fail(format!(
            "{} is missing and the Homebrew upgrade that took it is stuck: {end}; brew link pooltime",
            bin.display()
        ))),
    }
}

/// The service check: installed and running is fine; installed but stopped is broken; not
/// installed is worth a look (the agent may run in a terminal on purpose).
pub fn check_service(status: &crate::fleet::service::Status, log: &Path) -> Check {
    use crate::fleet::service::{Status, Trouble};
    match status {
        Status::NotInstalled => Check::warn(
            "agent service not installed: nothing runs the agent after a restart (pooltime agent service install --headless)",
        ),
        Status::Installed {
            kind,
            running: Some(true),
            ..
        } => Check::ok(format!("agent service running ({kind})")),
        Status::Installed {
            kind,
            trouble: Some(t),
            ..
        } => Check::fail(match t {
            Trouble::Refused => format!(
                "launchd refuses to start the agent service ({kind}): it still expects the binary \
                 an update replaced (EX_CONFIG): pooltime agent restart"
            ),
            Trouble::Missing(p) => format!(
                "the agent service ({kind}) can't start: {} is missing (with Homebrew: brew link \
                 pooltime; else reinstall pooltime)",
                p.display()
            ),
            Trouble::CantStart => format!(
                "launchd can't start the agent service ({kind}, EX_CONFIG): pooltime agent restart"
            ),
        }),
        Status::Installed {
            kind,
            at,
            running: Some(false),
            ..
        } => Check::fail(format!(
            "agent service installed ({kind}, {}) but not running: pooltime agent restart, or see {}",
            at.display(),
            log.display()
        )),
        Status::Installed {
            kind, running: None, ..
        } => Check::warn(format!(
            "agent service installed ({kind}); couldn't ask whether it runs"
        )),
    }
}

/// The pids of the agents in `ps -A -o pid= -o args=` output: `pooltime agent run` processes, and
/// launchers in place of those they run (two during an update).
pub fn agent_processes(ps: &str) -> Vec<u32> {
    ps.lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let prog = words.next()?;
            let is_pooltime = prog.rsplit('/').next() == Some("pooltime");
            let agent = is_pooltime
                && words.next() == Some("agent")
                && match words.next() {
                    Some("launch") => true,
                    Some("run") => !words.any(|w| w == "--control-fd"),
                    _ => false,
                };
            agent.then_some(pid)
        })
        .collect()
}

/// More than one agent running: each would take the server's commands.
pub fn check_processes(pids: &[u32]) -> Option<Check> {
    (pids.len() > 1).then(|| {
        let list: Vec<String> = pids.iter().map(u32::to_string).collect();
        Check::warn(format!(
            "{} `pooltime agent run` processes are running (pids {}): one per POOLTIME_HOME is expected; a second copy (a service plus a foreground run, or a stale one) can run commands twice",
            pids.len(),
            list.join(", ")
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::agent::profiles::fake::FakeProfiles;

    #[test]
    fn it_says_where_a_worktree_is_entered_without_asking() {
        let of = |p: &[&str]| OwnWorktrees::Of(p.iter().map(|p| (*p).into()).collect());
        for (on, mark, says) in [
            (OwnWorktrees::default(), Mark::Info, "asks you"),
            (of(&[]), Mark::Info, "asks you"),
            (true.into(), Mark::Ok, "in every project on this machine"),
            (of(&["acme/app", "acme/x"]), Mark::Ok, "in acme/app, acme/x"),
            (
                of(&["acme/app", "app"]),
                Mark::Warn,
                "you in acme/app, also",
            ),
            (of(&["acme/app", "app"]), Mark::Warn, "has [\"app\"]"),
            (of(&["app"]), Mark::Warn, "asks you"),
            (of(&["acme/.github"]), Mark::Warn, "can't be listed"),
            (
                OwnWorktrees::Unknown("acme/app".into()),
                Mark::Warn,
                "asks you",
            ),
            (
                OwnWorktrees::Unknown("acme/app".into()),
                Mark::Warn,
                "is \"acme/app\"",
            ),
        ] {
            let c = check_own_worktrees(&on);
            assert_eq!(c.mark, mark, "{on:?}");
            assert!(c.text.contains(says), "{on:?}: {}", c.text);
            let named = c.text.contains("somebody else's pull request");
            assert_eq!(
                named,
                on.covers(|| Some("github.com/acme/app".into())),
                "{on:?}"
            );
        }
    }

    #[test]
    fn prompt_answers_are_said_on_or_off() {
        let on = check_prompt_answers(true);
        assert_eq!(on.mark, Mark::Ok);
        assert!(on.text.contains("[prompts] answers is on"), "{}", on.text);
        assert!(on.text.contains("needs a restart"), "{}", on.text);
        let off = check_prompt_answers(false);
        assert_eq!(off.mark, Mark::Info);
        assert!(off.text.contains("answers is off"), "{}", off.text);
    }

    #[test]
    fn the_prompts_of_the_config_are_both_checked() {
        let mut cfg = AgentConfig::new(
            "https://fleet.example".into(),
            "t".into(),
            "mini".into(),
            "cert.pem".into(),
        );
        let says = |cfg: &AgentConfig| {
            check_prompts(cfg)
                .iter()
                .map(|c| c.text.clone())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let off = says(&cfg);
        assert!(
            off.contains("own_worktrees is off") && off.contains("answers is off"),
            "{off}"
        );
        cfg.prompts.own_worktrees = crate::fleet::agent::config::OwnWorktrees::All(true);
        cfg.prompts.answers = true;
        let on = says(&cfg);
        assert!(
            on.contains("every project") && on.contains("answers is on"),
            "{on}"
        );
    }

    #[test]
    fn the_service_and_extra_agents_are_checked() {
        use crate::fleet::service::Status;
        let log = Path::new("/Users/me/.pooltime/logs/fleet-agent.log");
        assert_eq!(check_service(&Status::NotInstalled, log).mark, Mark::Warn);
        let installed = |running| Status::Installed {
            kind: "headless launchd daemon",
            at: "/Library/LaunchDaemons/dev.pooltime.fleet-agent.plist".into(),
            running,
            trouble: None,
        };
        assert_eq!(check_service(&installed(Some(true)), log).mark, Mark::Ok);
        let refused = check_service(
            &Status::Installed {
                kind: "login-session launchd agent",
                at: "/x.plist".into(),
                running: Some(false),
                trouble: Some(crate::fleet::service::Trouble::Refused),
            },
            log,
        );
        assert_eq!(refused.mark, Mark::Fail);
        assert!(refused.text.contains("EX_CONFIG"), "{refused}");
        assert!(
            refused.text.ends_with("pooltime agent restart"),
            "{refused}"
        );
        let stopped = check_service(&installed(Some(false)), log);
        assert_eq!(stopped.mark, Mark::Fail);
        assert!(stopped.text.contains("fleet-agent.log"), "{}", stopped.text);
        assert_eq!(check_service(&installed(None), log).mark, Mark::Warn);

        let ps = "  101 /opt/homebrew/bin/pooltime agent run\n  102 pooltime agent doctor\n  103 /Users/me/.local/bin/pooltime agent run\n  104 vim pooltime agent run\n  105 /bin/sh -c pooltime agent run\n";
        assert_eq!(agent_processes(ps), vec![101, 103]);
        let ps = "  1 /f/launcher/pooltime agent launch --command /x/pooltime\n  2 /f/slots/1.70.0/pooltime agent run --control-fd 7\n  3 /f/slots/1.71.0/pooltime agent run --control-fd 9\n";
        assert_eq!(agent_processes(ps), vec![1]);
        assert_eq!(check_processes(&[101]), None);
        let two = check_processes(&[101, 103]).unwrap();
        assert_eq!(two.mark, Mark::Warn);
        assert!(two.text.contains("101, 103"), "{}", two.text);
    }

    #[test]
    fn the_launcher_and_what_it_refused_are_told() {
        let mut slots = Slots {
            current: "1.70.0".into(),
            previous: Some("1.69.0".into()),
            ..Default::default()
        };
        let one = check_launcher(true, false, &slots, None);
        assert_eq!((one.len(), one[0].mark), (1, Mark::Ok));
        slots.refused.insert("1.71.0".into(), "it exited".into());
        let two = check_launcher(true, false, &slots, None);
        assert_eq!(two[1].mark, Mark::Warn);
        // As the server's side of it says it, so that it shows once.
        let why = "1.71.0 did not work here: it exited; still on 1.70.0";
        assert_eq!(two[1], check_failed_update("1.71.0", "1.70.0", why));
        let root = check_launcher(false, true, &Slots::default(), None);
        assert!(root[0].text.ends_with("install --headless"), "{}", root[0]);
        let failed = adopt::Failed {
            version: "1.70.0".into(),
            why: "no report".into(),
        };
        let f = check_launcher(false, false, &Slots::default(), Some(&failed));
        assert!(f[0].text.contains("no report"), "{}", f[0]);
    }

    #[test]
    fn a_stuck_upgrade_and_a_missing_command_name_their_fix() {
        let bin = Path::new("/opt/homebrew/bin/pooltime");
        assert_eq!(check_homebrew(bin, true, &[]), None);
        let c = check_homebrew(bin, true, &[7, 8]).unwrap();
        assert_eq!(c.mark, Mark::Warn);
        assert!(c.text.ends_with("kill -9 7 8"), "{c}");
        let c = check_homebrew(bin, false, &[]).unwrap();
        assert_eq!(c.mark, Mark::Fail);
        assert!(c.text.ends_with(": brew link pooltime"), "{c}");
        let c = check_homebrew(bin, false, &[7]).unwrap();
        assert!(c.text.ends_with("kill -9 7; brew link pooltime"), "{c}");
    }

    fn exe(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn claude_resolution() {
        let d = tempfile::tempdir().unwrap();
        let abs = exe(d.path(), "claude");
        let path = Some(OsString::from(d.path()));
        let s = |v: &[&str]| v.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(
            check_claude(&s(&[abs.to_str().unwrap()]), None).mark,
            Mark::Ok
        );
        assert_eq!(
            check_claude(
                &s(&["env", "CLAUDE_CONFIG_DIR=/x", abs.to_str().unwrap()]),
                None
            )
            .mark,
            Mark::Ok
        );
        let bare = check_claude(&s(&["claude"]), path.clone());
        assert_eq!(bare.mark, Mark::Warn);
        assert!(bare.text.contains("pooltime agent set --claude"), "{bare}");
        assert_eq!(check_claude(&s(&["claude"]), None).mark, Mark::Fail);
        assert_eq!(check_claude(&s(&["/nope/claude"]), path).mark, Mark::Fail);
        std::fs::write(d.path().join("plain"), "").unwrap();
        let plain = d.path().join("plain").to_string_lossy().into_owned();
        assert_eq!(check_claude(&[plain], None).mark, Mark::Fail);
        assert_eq!(check_claude(&[], None).mark, Mark::Fail);
    }

    #[test]
    fn inference_settings_need_both_keys() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("settings.json");
        assert_eq!(inference_settings(&f), None);
        std::fs::write(
            &f,
            r#"{"env":{"ANTHROPIC_BASE_URL":"http://pool.example.lan:3460"}}"#,
        )
        .unwrap();
        assert_eq!(inference_settings(&f), None);
        std::fs::write(
            &f,
            r#"{"env":{"ANTHROPIC_BASE_URL":"http://pool.example.lan:3460","ANTHROPIC_AUTH_TOKEN":"k"}}"#,
        )
        .unwrap();
        assert_eq!(
            inference_settings(&f),
            Some(("http://pool.example.lan:3460".into(), "k".into()))
        );
    }

    #[tokio::test]
    async fn doctor_says_why_no_waiting_shell_can_be_checked() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let (mut cfg, home) = (f.cfg(), f.home());
        assert_eq!(check_shell_waits(&cfg, &f.base(), &home).await, []);
        std::fs::write(f.dir(1).join("settings.json"), "{SECRET").unwrap();
        let said = check_shell_waits(&cfg, &f.base(), &home).await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].mark, Mark::Warn);
        assert!(said[0].text.contains("claude-b") && said[0].text.contains("settings.json"));
        assert!(!said[0].text.contains("SECRET"));
        assert!(!said[0].text.contains("Assistant"), "{said:?}");

        // Told the folder, but the script picks its own.
        cfg.claude_profiles.clear();
        cfg.claude = vec![f.pinning_wrapper(0)];
        cfg.claude_config_dir = Some(f.dir(0));
        let mut base = f.base();
        base.argv = cfg.claude.clone();
        let said = check_shell_waits(&cfg, &base, &home).await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].text.contains("CLAUDE_CONFIG_DIR"), "{said:?}");
    }

    #[test]
    fn repos_must_exist_and_be_trusted_in_every_profile() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let repo = home.join("git/app");
        std::fs::create_dir_all(&repo).unwrap();
        let a = home.join(".claude-a");
        let b = home.join(".claude-b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let mut cfg = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        cfg.repos
            .insert("app".into(), repo.to_string_lossy().into_owned());
        cfg.repos.insert("gone".into(), "/nope/gone".into());
        let dirs = vec![a.clone(), b.clone()];
        trust::trust(&trust::claude_json(&a, home), &repo).unwrap();
        let checks = check_repos(&cfg, &dirs, home);
        let app = checks.iter().find(|c| c.text.contains("repo app")).unwrap();
        assert_eq!(app.mark, Mark::Fail);
        assert!(app.text.contains("~/.claude-b"), "{app}");
        assert!(!app.text.contains("~/.claude-a"), "{app}");
        let gone = checks
            .iter()
            .find(|c| c.text.contains("repo gone"))
            .unwrap();
        assert_eq!(gone.mark, Mark::Fail);
        trust::trust(&trust::claude_json(&b, home), &repo).unwrap();
        let checks = check_repos(&cfg, &dirs, home);
        let app = checks.iter().find(|c| c.text.contains("repo app")).unwrap();
        assert_eq!(app.mark, Mark::Ok);
        // A served profile that isn't there.
        let checks = check_repos(&cfg, &[home.join(".claude-missing")], home);
        assert!(checks
            .iter()
            .any(|c| c.text.contains("profile ~/.claude-missing is missing")));
    }

    #[test]
    fn the_profile_is_checked_against_the_fleets() {
        let fleet = vec!["claude-personal".to_string(), "default".to_string()];
        assert_eq!(check_profile("x", &[]), None);
        assert_eq!(
            check_profile("claude-personal", &fleet).unwrap().mark,
            Mark::Ok
        );
        let w = check_profile("claude-fleet", &fleet).unwrap();
        assert_eq!(w.mark, Mark::Warn);
        assert!(w.text.contains("claude-personal, default"), "{w}");
    }

    #[test]
    fn doctor_shows_the_peers_gate_standins_and_last_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        let profiles = vec![
            ("claude-a".to_string(), dir.path().join("a")),
            ("claude-b".to_string(), dir.path().join("b")),
        ];
        let text = |c: &[Check]| {
            c.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let on = check_peers(
            &cfg,
            "macos",
            &profiles,
            Some("2.1.353"),
            2,
            Some(RelayFault {
                error: "timed out".into(),
                ago: Some(Duration::from_secs(5)),
            }),
        );
        let t = text(&on);
        assert!(t.contains("✓ peers in claude-a: on"), "{t}");
        assert!(t.contains("✓ peers in claude-b: on"), "{t}");
        assert!(t.contains("2 stand-ins"), "{t}");
        assert!(
            t.contains("! peers: last relay error, 5s ago: timed out"),
            "{t}"
        );

        // One from long ago is no fault of now.
        let past = RelayFault {
            error: "refused: too many messages".into(),
            ago: Some(Duration::from_secs(38 * 3600)),
        };
        let past = check_peers(&cfg, "macos", &profiles, Some("2.1.353"), 2, Some(past));
        let t = text(&past);
        assert!(
            t.contains("✓ peers: last relay error, 1d ago: refused: too many messages"),
            "{t}"
        );

        let old = text(&check_peers(
            &cfg,
            "macos",
            &profiles,
            Some("2.1.352"),
            0,
            None,
        ));
        assert!(
            old.contains("! peers in claude-a: off: Claude Code 2.1.352 is older than 2.1.353"),
            "{old}"
        );
        assert!(!old.contains("relay error"), "{old}");

        cfg.peers.profiles = vec!["claude-b".into()];
        let one = text(&check_peers(
            &cfg,
            "macos",
            &profiles,
            Some("2.1.353"),
            0,
            None,
        ));
        assert!(
            !one.contains("claude-a") && one.contains("claude-b: on"),
            "{one}"
        );

        assert!(text(&check_peers(
            &cfg,
            "linux",
            &profiles,
            Some("2.1.353"),
            0,
            None
        ))
        .contains("macOS only"));
        cfg.peers.enabled = false;
        assert_eq!(
            text(&check_peers(
                &cfg,
                "macos",
                &profiles,
                Some("2.1.353"),
                0,
                None
            )),
            "✓ peers: off"
        );
    }

    #[test]
    fn report_fails_on_any_cross() {
        let mut r = Report::default();
        r.lines.push(Check::warn("w"));
        assert!(!r.failed());
        r.lines.push(Check::fail("f"));
        assert!(r.failed());
        assert_eq!(r.lines[1].to_string(), "✗ f");
    }

    #[test]
    fn doctor_reports_where_pooltime_updates_stand() {
        use crate::cli::update::Method;
        use crate::fleet::proto::{TargetPolicy, UpdateState};
        let own = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
        let ahead = Version::parse("999.0.0").unwrap();
        let fleet = |v: &Version| FleetUpdate {
            policy: TargetPolicy::Server,
            version: Some(v.to_string()),
            server_version: v.to_string(),
            ..Default::default()
        };
        let script = Method::Script { dir: "/x".into() };
        let c = check_pooltime_update(true, Some(&script), Some(&fleet(&own)), None);
        assert_eq!(c.mark, Mark::Ok, "{c}");
        assert!(c.text.contains("the server's version"), "{c}");
        let c = check_pooltime_update(true, Some(&script), Some(&fleet(&ahead)), None);
        assert_eq!(c.mark, Mark::Warn);
        assert!(c.text.contains("behind the fleet's 999.0.0"), "{c}");
        let read_only = Method::ReadOnly {
            dir: "/usr/local/bin".into(),
        };
        let last = MachineUpdate {
            state: UpdateState::Blocked,
            result: Some("failed: checksum mismatch".into()),
            attempt_ms: Some(crate::util::now_ms()),
            ..Default::default()
        };
        let c = check_pooltime_update(true, Some(&read_only), Some(&fleet(&ahead)), Some(last));
        assert!(c.text.contains("needs root"), "{c}");
        assert!(
            c.text.contains("last update: failed: checksum mismatch ("),
            "{c}"
        );
        let waits = FleetUpdate {
            waits: Some("mini updates first".into()),
            ..fleet(&own)
        };
        let c = check_pooltime_update(true, Some(&script), Some(&waits), None);
        assert_eq!(c.mark, Mark::Ok);
        assert!(
            c.text.contains("(waits to update: mini updates first)"),
            "{c}"
        );
        let failed = FleetUpdate {
            waits: Some("its update to 9.9.9 failed: no".into()),
            ..fleet(&own)
        };
        let c = check_pooltime_update(true, Some(&script), Some(&failed), None);
        assert_eq!(c.mark, Mark::Warn);
        let says = format!("update to 9.9.9 failed here, still on {own}: no; run pooltime fleet");
        assert!(c.text.starts_with(&says), "{c}");
        let c = check_pooltime_update(false, Some(&script), Some(&fleet(&own)), None);
        assert_eq!(c.mark, Mark::Warn);
        assert!(c.text.contains("auto-update off"), "{c}");
        // An older server: the newest release.
        let c = check_pooltime_update(true, Some(&script), None, None);
        assert!(c.text.contains("older server"), "{c}");
    }

    #[test]
    fn doctor_compares_claude_code_with_the_fleets_newest() {
        let fleet = FleetUpdate {
            claude_code_newest: Some("2.1.400".into()),
            ..Default::default()
        };
        let c = check_claude_version(Some("2.1.390"), Some(&fleet), None).unwrap();
        assert_eq!(c.mark, Mark::Warn);
        assert!(
            c.text.contains("older than the fleet's newest 2.1.400"),
            "{c}"
        );
        let c = check_claude_version(Some("2.1.400"), Some(&fleet), None).unwrap();
        assert_eq!(c.mark, Mark::Ok, "{c}");
        let off = Some(super::super::update::ClaudeHold::Off("DISABLE_AUTOUPDATER"));
        let c = check_claude_version(Some("2.1.400"), Some(&fleet), off).unwrap();
        assert_eq!(c.mark, Mark::Warn);
        assert!(c.text.contains("DISABLE_AUTOUPDATER is set"), "{c}");
        // Behind, but on the stable channel or a Homebrew cask: said, not warned about.
        for hold in [
            super::super::update::ClaudeHold::Stable,
            super::super::update::ClaudeHold::Homebrew,
        ] {
            let c = check_claude_version(Some("2.1.390"), Some(&fleet), Some(hold)).unwrap();
            assert_eq!(c.mark, Mark::Ok, "{c}");
            assert!(c.text.contains("the fleet's newest is 2.1.400"), "{c}");
        }
        assert_eq!(
            check_claude_version(None, None, None).unwrap().mark,
            Mark::Warn
        );
    }
}
