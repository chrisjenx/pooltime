//! `pooltime agent mcp login` on the machine with the browser: sign the fleet server's broker
//! in to an MCP server the way Claude Code signs in to it here, so the browser comes back to
//! this machine (`http://localhost:PORT/callback`) and no app, secret or public URL is needed.
//!
//! Any remote server of any scope: a plugin's, the user scope's, a project's tracked
//! `.mcp.json` or a project's local scope ([`targets`]). A project's server is signed in bound
//! to its repo (config sync's repo key, as `pooltime server mcp login --repo`), so two repos'
//! `sentry` stay two sign-ins (different orgs, different accounts); inside a repo that defines
//! the name, that repo's is meant ([`resolve`]).
//!
//! A server whose config has an `oauth` block (Slack's plugin: `clientId`, `callbackPort`; its
//! server has no dynamic registration and its client is registered with
//! `http://localhost:3118/callback` only) is signed in with that public client and port, no
//! secret. Any other server registers a client dynamically with a localhost redirect on a free
//! port: what Claude Code does for it, so a server that accepts Claude Code accepts this, and
//! the fleet server's public URL need not be reachable from the browser.
//!
//! 1. The port is bound first (busy: a clear error before anything starts), on `127.0.0.1` as
//!    every pooltime callback listener.
//! 2. The fleet server starts the sign-in (`POST …/login` with `callback_port` and `repo`) and
//!    answers the link; the browser opens it.
//! 3. [`catch`] takes the one `/callback` carrying the sign-in's `state` (any other is answered
//!    400 and doesn't end the wait), relays code and state to the fleet server
//!    (`POST /fleet/v1/mcp-broker/finish`, this machine's token), shows a plain page and stops.
//!    It gives up after [`LOCAL_WAIT`].
//!
//! Codes and states are never logged or printed.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context};
use axum::http::StatusCode;
use futures_util::future::BoxFuture;
use serde_json::Value;

use super::mcp::{is_broker_entry, oauth_block, PluginServer};
use crate::fleet::proto::{McpBrokered, McpFinishAnswer, McpFinishRequest};
use crate::fleet::server::mcp::{same_url, valid_name};
use crate::signin::callback::{page_html, BoundCallback, CallbackEvent, Handler};

/// How long the listener waits for the browser.
pub const LOCAL_WAIT: Duration = Duration::from_secs(5 * 60);

/// Where a server is configured here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tier {
    Plugin(String),
    User,
    /// A project's local scope (`projects[<path>].mcpServers` in `.claude.json`).
    Local,
    /// A project's tracked `.mcp.json`.
    Project,
}

impl Tier {
    pub fn describe(&self) -> String {
        match self {
            Tier::Plugin(p) => format!("plugin {p}"),
            Tier::User => "user scope".into(),
            Tier::Local => "local scope".into(),
            Tier::Project => "project .mcp.json".into(),
        }
    }
}

/// A remote MCP server configured here, that the broker could sign in to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub name: String,
    pub url: String,
    pub tier: Tier,
    /// The repo a project's server is bound to (config sync's repo key).
    pub repo: Option<String>,
    /// The project folder it was found in.
    pub path: Option<PathBuf>,
    pub client_id: Option<String>,
    pub callback_port: Option<u16>,
    /// `false`: a plugin installed but not turned on.
    pub active: bool,
}

impl Target {
    /// `sentry (project .mcp.json, repo git__…)`.
    pub fn label(&self) -> String {
        let repo = self
            .repo
            .as_deref()
            .map(|r| format!(", repo {r}"))
            .unwrap_or_default();
        format!("{} ({}{repo})", self.name, self.tier.describe())
    }
}

/// A server left out, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub label: String,
    pub why: String,
}

/// Where [`targets`] looks.
pub struct Sources<'a> {
    /// The profile's `.claude.json`.
    pub claude_json: &'a Value,
    /// The profile's installed plugins' servers.
    pub plugins: &'a [PluginServer],
    /// Folders whose `.mcp.json` is read besides those `.claude.json` knows (the current repo).
    pub extra_folders: &'a [PathBuf],
    /// Config sync's repo key of a folder.
    pub repo_key: &'a dyn Fn(&Path) -> Option<String>,
}

/// A definition's URL when it is a remote server that may sign in with OAuth: not a command
/// (stdio), not the broker's own entry, and not one that sends its own `Authorization`
/// (a `headersHelper`, or a static header: an API key).
fn oauth_url(def: &Value) -> Option<&str> {
    if def.get("command").is_some()
        || def.get("type").and_then(Value::as_str) == Some("stdio")
        || is_broker_entry(def)
        || def.get("headersHelper").is_some()
    {
        return None;
    }
    let sends_auth = def
        .get("headers")
        .and_then(Value::as_object)
        .is_some_and(|h| h.keys().any(|k| k.eq_ignore_ascii_case("authorization")));
    if sends_auth {
        return None;
    }
    def.get("url")
        .and_then(Value::as_str)
        .filter(|u| crate::fleet::server::mcp::check_url(u).is_ok())
}

fn servers_of(v: &Value) -> Vec<(String, Value)> {
    v.get("mcpServers")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

/// Every remote server configured here, each tier: projects' local scopes and tracked
/// `.mcp.json` (bound to their repo), the user scope, plugins. One per name and repo: a
/// project's local scope outranks its `.mcp.json` (as in Claude Code), and checkouts of one
/// repo (worktrees) count once; a plugin's server is left out for a user-scope one of the same
/// name at another URL (the broker serves a name once).
pub fn targets(s: &Sources<'_>) -> (Vec<Target>, Vec<Note>) {
    fn add(t: Target, out: &mut Vec<Target>, notes: &mut Vec<Note>) {
        if !valid_name(&t.name) {
            return;
        }
        match out.iter().find(|o| o.name == t.name && o.repo == t.repo) {
            None => out.push(t),
            Some(o) if same_url(&o.url, &t.url) => {}
            Some(o) => {
                let why = format!(
                    "another server of the same name ({}) is used: {}",
                    o.tier.describe(),
                    o.url
                );
                let n = Note {
                    label: t.label(),
                    why,
                };
                if !notes.contains(&n) {
                    notes.push(n);
                }
            }
        }
    }
    let (mut out, mut notes): (Vec<Target>, Vec<Note>) = (Vec::new(), Vec::new());
    let mut folders: Vec<PathBuf> = s
        .claude_json
        .get("projects")
        .and_then(Value::as_object)
        .map(|m| m.keys().map(PathBuf::from).collect())
        .unwrap_or_default();
    for f in s.extra_folders {
        if !folders.contains(f) {
            folders.push(f.clone());
        }
    }
    for folder in &folders {
        if !folder.is_dir() {
            continue;
        }
        let local = s
            .claude_json
            .get("projects")
            .and_then(|p| p.get(folder.to_string_lossy().as_ref()))
            .map(servers_of)
            .unwrap_or_default();
        let project = std::fs::read(folder.join(".mcp.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .map(|v| servers_of(&v))
            .unwrap_or_default();
        let found: Vec<(Tier, String, Value)> = local
            .into_iter()
            .map(|(n, v)| (Tier::Local, n, v))
            .chain(project.into_iter().map(|(n, v)| (Tier::Project, n, v)))
            .filter(|(_, _, v)| oauth_url(v).is_some())
            .collect();
        if found.is_empty() {
            continue;
        }
        let Some(repo) = (s.repo_key)(folder) else {
            for (tier, n, _) in found {
                let n = Note {
                    label: format!("{n} ({})", tier.describe()),
                    why: format!(
                        "configured for {}, which config sync can't key (no git origin there?)",
                        folder.display()
                    ),
                };
                if !notes.contains(&n) {
                    notes.push(n);
                }
            }
            continue;
        };
        for (tier, name, def) in found {
            let (client_id, callback_port) = oauth_block(&def);
            let t = Target {
                name,
                url: oauth_url(&def).unwrap_or_default().to_owned(),
                tier,
                repo: Some(repo.clone()),
                path: Some(folder.clone()),
                client_id,
                callback_port,
                active: true,
            };
            add(t, &mut out, &mut notes);
        }
    }
    for (name, def) in servers_of(s.claude_json) {
        let Some(url) = oauth_url(&def) else {
            continue;
        };
        let (client_id, callback_port) = oauth_block(&def);
        let t = Target {
            name,
            url: url.to_owned(),
            tier: Tier::User,
            repo: None,
            path: None,
            client_id,
            callback_port,
            active: true,
        };
        add(t, &mut out, &mut notes);
    }
    // Turned-on plugins first: an installed, unused one of the same name counts only alone.
    let mut plugins: Vec<&PluginServer> = s.plugins.iter().collect();
    plugins.sort_by_key(|p| !p.enabled);
    for p in plugins {
        if crate::fleet::server::mcp::check_url(&p.url).is_err() {
            continue;
        }
        let t = Target {
            name: p.name.clone(),
            url: p.url.clone(),
            tier: Tier::Plugin(p.plugin.clone()),
            repo: None,
            path: None,
            client_id: p.client_id.clone(),
            callback_port: p.callback_port,
            active: p.enabled,
        };
        add(t, &mut out, &mut notes);
    }
    (out, notes)
}

/// What a sign-in uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub url: String,
    pub repo: Option<String>,
    pub client_id: Option<String>,
    pub callback_port: Option<u16>,
    /// Where the server is configured here (`None`: only on the broker, or `--url`).
    pub tier: Option<Tier>,
    /// Whether the `oauth` block of that config gave the client id or port.
    pub from_config: bool,
}

impl Resolved {
    /// `sentry (project .mcp.json, repo git__…)`, as [`Target::label`].
    pub fn label(&self, name: &str) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(t) = &self.tier {
            parts.push(t.describe());
        }
        if let Some(r) = &self.repo {
            parts.push(format!("repo {r}"));
        }
        if parts.is_empty() {
            name.to_owned()
        } else {
            format!("{name} ({})", parts.join(", "))
        }
    }
}

/// The flags given to `agent mcp login`.
#[derive(Clone, Debug, Default)]
pub struct Flags {
    pub url: Option<String>,
    pub client_id: Option<String>,
    pub callback_port: Option<u16>,
    /// A client secret was given: a confidential client, never a config's public one.
    pub client_secret: bool,
    /// `--repo` (a repo key).
    pub repo: Option<String>,
}

/// The repo, URL, client id and callback port for signing the broker in to `name`.
///
/// The repo: `--repo`, else `here` (the repo of the current folder) when a project's server of
/// that name is configured or brokered for it, else none. The URL: `--url`, else the broker's
/// for that name and repo (a machine may not point it elsewhere), else the configured one. The
/// client id and port: the flags, else the `oauth` block of a config of that server (same URL),
/// unless another client id was given.
pub fn resolve(
    name: &str,
    flags: &Flags,
    here: Option<&str>,
    brokered: &[McpBrokered],
    targets: &[Target],
) -> anyhow::Result<Resolved> {
    let repo = flags.repo.clone().or_else(|| {
        let here = here?;
        let known = targets
            .iter()
            .any(|t| t.name == name && t.repo.as_deref() == Some(here))
            || brokered
                .iter()
                .any(|b| b.name == name && b.repo.as_deref() == Some(here));
        known.then(|| here.to_owned())
    });
    let mine = |t: &&Target| t.name == name && t.repo == repo;
    let target = targets
        .iter()
        .filter(mine)
        .find(|t| t.active)
        .or_else(|| targets.iter().find(mine));
    let on_broker = brokered
        .iter()
        .find(|b| b.name == name && b.repo == repo)
        .map(|b| b.url.clone());
    let at = repo
        .as_deref()
        .map(|r| format!(" for repo {r}"))
        .unwrap_or_default();
    let url = match flags
        .url
        .clone()
        .or(on_broker)
        .or_else(|| target.map(|t| t.url.clone()))
    {
        Some(u) => u,
        None => anyhow::bail!(
            "no MCP server {name}{at} is configured here (user or local scope, a project's \
             .mcp.json, a plugin) or brokered: pass --url (and --repo for a project's), or run \
             this inside the repo that defines it"
        ),
    };
    // The config of this server (same URL) whose `oauth` block applies.
    let config = target
        .filter(|t| same_url(&t.url, &url))
        .or_else(|| {
            targets
                .iter()
                .find(|t| same_url(&t.url, &url) && t.active && t.client_id.is_some())
        })
        .filter(|t| t.client_id.is_some() || t.callback_port.is_some());
    let mut from_config = false;
    let client_id = match (&flags.client_id, config) {
        (Some(c), _) => Some(c.clone()),
        (None, Some(t)) if !flags.client_secret => {
            from_config |= t.client_id.is_some();
            t.client_id.clone()
        }
        (None, _) => None,
    };
    // A config's port goes with its client (a redirect is registered per client); with no
    // client id of its own, it is the port Claude Code registers dynamically with.
    let callback_port = match (flags.callback_port, config) {
        (Some(p), _) => Some(p),
        (None, Some(t)) if client_id.is_none() || client_id == t.client_id => {
            from_config |= t.callback_port.is_some();
            t.callback_port
        }
        (None, _) => None,
    };
    Ok(Resolved {
        url,
        repo,
        client_id,
        callback_port,
        tier: target.map(|t| t.tier.clone()),
        from_config,
    })
}

/// What `agent mcp login --all` does with a configured server, given what the broker has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    SignIn,
    /// Left alone, and why.
    Skip(String),
}

/// `--all`: sign in every turned-on server the broker lacks or can't use; leave the ones it
/// brokers and that work, ones brokered at another URL (the owner's to change), and names this
/// machine keeps to itself.
pub fn plan_all(t: &Target, brokered: &[McpBrokered], skip: &[String]) -> Plan {
    if !t.active {
        return Plan::Skip("its plugin is installed but not turned on".into());
    }
    if skip.iter().any(|s| s == &t.name) {
        return Plan::Skip("kept on this machine ([mcp_broker] skip)".into());
    }
    match brokered
        .iter()
        .find(|b| b.name == t.name && b.repo == t.repo)
    {
        Some(b) if !same_url(&b.url, &t.url) => Plan::Skip(format!(
            "brokered at another URL ({}): change it on the fleet server",
            b.url
        )),
        Some(b) if b.status == "ok" => Plan::Skip("brokered and working".into()),
        _ => Plan::SignIn,
    }
}

/// The `state` of a sign-in link (the last one: the broker appends its own).
pub fn state_of(authorize_url: &str) -> anyhow::Result<String> {
    reqwest::Url::parse(authorize_url)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .filter(|(k, _)| k == "state")
                .map(|(_, v)| v.into_owned())
                .last()
        })
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("the fleet server's sign-in link carries no state"))
}

/// Bind `127.0.0.1:port` for the callback, or say what holds it.
pub fn bind(port: u16) -> anyhow::Result<BoundCallback> {
    crate::signin::callback::bind_first(&[port], crate::fleet::server::mcp::LOCAL_CALLBACK_PATH)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                anyhow!(
                    "port {port} is in use on this machine (a Claude Code sign-in to the same \
                     server waiting for its browser, say): close it and try again, or run with \
                     --no-listen and finish with `pooltime agent mcp finish`"
                )
            } else {
                anyhow!("can't listen on port {port} for the sign-in's callback: {e}")
            }
        })
}

/// Relays what the browser came back with to the fleet server.
pub type Relay = Arc<
    dyn Fn(McpFinishRequest) -> BoxFuture<'static, anyhow::Result<McpFinishAnswer>> + Send + Sync,
>;

/// The request a callback event makes.
fn request(state: &str, ev: CallbackEvent) -> McpFinishRequest {
    match ev {
        CallbackEvent::Code(code) => McpFinishRequest {
            state: state.to_owned(),
            code: Some(code),
            error: None,
        },
        CallbackEvent::Denied { error, .. } => McpFinishRequest {
            state: state.to_owned(),
            code: None,
            error: Some(if error.is_empty() {
                "access_denied".into()
            } else {
                error
            }),
        },
    }
}

/// Serve the callback until the browser comes back with `state` (relayed with `relay`) or
/// `wait` passes; the fleet server's answer. Requests with another state, or none, get a 400
/// and the wait goes on; only the first good one is relayed.
pub async fn catch(
    bound: BoundCallback,
    state: String,
    relay: Relay,
    wait: Duration,
) -> anyhow::Result<McpFinishAnswer> {
    type Slot = Arc<Mutex<Option<tokio::sync::oneshot::Sender<anyhow::Result<McpFinishAnswer>>>>>;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let slot: Slot = Arc::new(Mutex::new(Some(tx)));
    let st = state.clone();
    let handler: Handler = Arc::new(move |ev| {
        let (relay, slot, req) = (relay.clone(), slot.clone(), request(&st, ev));
        Box::pin(async move {
            let got = relay(req).await;
            let (status, msg) = match &got {
                Ok(a) if a.outcome == "signed-in" => (
                    StatusCode::OK,
                    "Signed in: the fleet server has it, and every machine using its broker \
                     within a minute. You can close this tab.",
                ),
                Ok(a) if a.outcome == "unknown-state" => (
                    StatusCode::BAD_REQUEST,
                    "This sign-in is unknown to the fleet server, already used or expired: \
                     start it again.",
                ),
                _ => (
                    StatusCode::BAD_GATEWAY,
                    "The sign-in failed: the terminal says why. Start it again.",
                ),
            };
            if let Some(tx) = slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                let _ = tx.send(got);
            }
            (status, page_html(msg))
        })
    });
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let served = bound.serve(state, handler, async move {
        let _ = stopped.await;
    });
    let out = match tokio::time::timeout(wait, rx).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Err(anyhow!("the callback listener stopped")),
        Err(_) => Err(anyhow!(
            "no browser came back within {} minutes: start the sign-in again",
            wait.as_secs() / 60
        )),
    };
    let _ = stop.send(());
    // Let the page reach the browser (in-flight requests finish), but don't hang on it.
    let _ = tokio::time::timeout(Duration::from_secs(5), served).await;
    out
}

/// What to print for a relayed sign-in's answer, and whether it signed in.
pub fn describe(a: &McpFinishAnswer, name: &str) -> (bool, String) {
    match a.outcome.as_str() {
        "signed-in" => {
            let repo = a
                .repo
                .as_deref()
                .map(|r| format!(" (repo {r})"))
                .unwrap_or_default();
            (
                true,
                format!(
                    "the fleet server signed in to {}{repo} for {}; machines using its broker \
                     have it within a minute (pooltime agent mcp list)",
                    a.name.as_deref().unwrap_or(name),
                    a.profile.as_deref().unwrap_or("its profile"),
                ),
            )
        }
        "unknown-state" => (
            false,
            "the fleet server doesn't know this sign-in (already used or expired): start it again"
                .into(),
        ),
        _ => (
            false,
            format!(
                "the sign-in failed: {}",
                a.error.as_deref().unwrap_or("no reason given")
            ),
        ),
    }
}

/// The finish request for an address the browser ended on.
pub fn finish_request(pasted: &str) -> anyhow::Result<McpFinishRequest> {
    let p = crate::fleet::server::mcp::parse_callback(pasted).context("the pasted address")?;
    Ok(McpFinishRequest {
        state: p.state,
        code: p.code,
        error: p.error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    fn slack(enabled: bool) -> PluginServer {
        PluginServer {
            plugin: "slack".into(),
            enabled,
            name: "slack".into(),
            url: "https://mcp.slack.example/mcp".into(),
            client_id: Some("1111.2222".into()),
            callback_port: Some(3118),
        }
    }

    fn brokered(name: &str, repo: Option<&str>, url: &str, status: &str) -> McpBrokered {
        McpBrokered {
            profile: "claude-personal".into(),
            name: name.into(),
            url: url.into(),
            status: status.into(),
            repo: repo.map(str::to_owned),
            ..McpBrokered::default()
        }
    }

    /// Two repos, each with its own `sentry` (another org each) in its tracked `.mcp.json`, a
    /// worktree of the first, a local-scope server, user-scope ones and a plugin.
    struct Laptop {
        _d: tempfile::TempDir,
        app_a: PathBuf,
        app_b: PathBuf,
        json: Value,
    }

    fn laptop() -> Laptop {
        let d = tempfile::tempdir().unwrap();
        let (app_a, app_b, wt) = (
            d.path().join("app-a"),
            d.path().join("app-b"),
            d.path().join("app-a-wt"),
        );
        for (dir, org) in [(&app_a, "org-a"), (&app_b, "org-b"), (&wt, "org-a")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(
                dir.join(".mcp.json"),
                json!({"mcpServers": {
                    "sentry": {"type": "http", "url": format!("https://mcp.sentry.example/{org}")},
                    "tool": {"command": "run-me"},
                }})
                .to_string(),
            )
            .unwrap();
        }
        let json = json!({
            "mcpServers": {
                "linear": {"type": "http", "url": "https://mcp.linear.example/mcp"},
                "keyed": {"type": "http", "url": "https://api.example/mcp",
                          "headers": {"Authorization": "Bearer placeholder"}},
                "brokered": {"type": "http", "url": "https://fleet.example.com/fleet/v1/mcp/claude-personal/x",
                             "headersHelper": "pooltime agent mcp header"},
                "slack": {"type": "http", "url": "https://other-slack.example/mcp"},
            },
            "projects": {
                app_a.to_string_lossy(): {"mcpServers": {
                    "notes": {"type": "http", "url": "https://notes.example/mcp",
                              "oauth": {"clientId": "notes-client", "callbackPort": 4100}},
                }},
                wt.to_string_lossy(): {},
                app_b.to_string_lossy(): {},
                d.path().join("gone").to_string_lossy(): {},
            },
        });
        Laptop {
            _d: d,
            app_a,
            app_b,
            json,
        }
    }

    fn key_of(l: &Laptop) -> impl Fn(&Path) -> Option<String> + '_ {
        move |p: &Path| {
            if p.starts_with(&l.app_b) {
                Some("git__example.com__acme__app-b".into())
            } else if p.starts_with(&l.app_a) || p.ends_with("app-a-wt") {
                Some("git__example.com__acme__app-a".into())
            } else {
                None
            }
        }
    }

    #[test]
    fn every_tier_is_found_and_each_repos_server_stays_its_own() {
        let l = laptop();
        let key = key_of(&l);
        let plugins = [slack(true)];
        let (t, notes) = targets(&Sources {
            claude_json: &l.json,
            plugins: &plugins,
            extra_folders: &[],
            repo_key: &key,
        });
        let got: Vec<(String, Option<String>, String)> = t
            .iter()
            .map(|t| (t.name.clone(), t.repo.clone(), t.tier.describe()))
            .collect();
        let a = Some("git__example.com__acme__app-a".to_owned());
        let b = Some("git__example.com__acme__app-b".to_owned());
        for want in [
            ("notes".to_owned(), a.clone(), "local scope".to_owned()),
            (
                "sentry".to_owned(),
                a.clone(),
                "project .mcp.json".to_owned(),
            ),
            (
                "sentry".to_owned(),
                b.clone(),
                "project .mcp.json".to_owned(),
            ),
            ("linear".to_owned(), None, "user scope".to_owned()),
            ("slack".to_owned(), None, "user scope".to_owned()),
        ] {
            assert!(got.contains(&want), "{want:?} in {got:?}");
        }
        // The worktree of app-a is the same repo: one sentry for it. No stdio server, no
        // broker entry, no server with its own Authorization header.
        assert_eq!(t.len(), 5, "{got:?}");
        let sentry_b = t.iter().find(|t| t.repo == b).unwrap();
        assert_eq!(sentry_b.url, "https://mcp.sentry.example/org-b");
        let notes_a = t.iter().find(|t| t.name == "notes").unwrap();
        assert_eq!(
            (notes_a.client_id.as_deref(), notes_a.callback_port),
            (Some("notes-client"), Some(4100))
        );
        // The plugin's slack is another server than the user scope's: left out, said why.
        assert!(
            notes
                .iter()
                .any(|n| n.label.contains("plugin slack") && n.why.contains("user scope")),
            "{notes:?}"
        );
    }

    #[test]
    fn inside_a_repo_its_own_server_is_meant() {
        let l = laptop();
        let key = key_of(&l);
        let (t, _) = targets(&Sources {
            claude_json: &l.json,
            plugins: &[],
            extra_folders: &[],
            repo_key: &key,
        });
        let b = "git__example.com__acme__app-b";
        let r = resolve("sentry", &Flags::default(), Some(b), &[], &t).unwrap();
        assert_eq!(r.repo.as_deref(), Some(b));
        assert_eq!(r.url, "https://mcp.sentry.example/org-b");
        assert_eq!(
            r.label("sentry"),
            format!("sentry (project .mcp.json, repo {b})")
        );
        // --repo picks the other one from anywhere.
        let f = Flags {
            repo: Some("git__example.com__acme__app-a".into()),
            ..Flags::default()
        };
        let r = resolve("sentry", &f, Some(b), &[], &t).unwrap();
        assert_eq!(r.url, "https://mcp.sentry.example/org-a");
        // Outside a repo that defines it, a user-scope name is meant; sentry is nowhere then.
        let r = resolve("linear", &Flags::default(), Some(b), &[], &t).unwrap();
        assert_eq!((r.repo, r.tier), (None, Some(Tier::User)));
        let e = resolve("sentry", &Flags::default(), None, &[], &t).unwrap_err();
        assert!(e.to_string().contains("--repo"), "{e}");
        // A repo-bound name the broker has for this repo counts too.
        let on_broker = [brokered(
            "wiki",
            Some(b),
            "https://wiki.example/mcp",
            "needs_login",
        )];
        let r = resolve("wiki", &Flags::default(), Some(b), &on_broker, &t).unwrap();
        assert_eq!(
            (r.repo.as_deref(), r.url.as_str()),
            (Some(b), "https://wiki.example/mcp")
        );
    }

    #[test]
    fn an_oauth_block_needs_no_flags_and_flags_win() {
        let plugins = [slack(true)];
        let (t, _) = targets(&Sources {
            claude_json: &json!({}),
            plugins: &plugins,
            extra_folders: &[],
            repo_key: &|_| None,
        });
        let r = resolve("slack", &Flags::default(), None, &[], &t).unwrap();
        assert_eq!(
            (r.url.as_str(), r.client_id.as_deref(), r.callback_port),
            (
                "https://mcp.slack.example/mcp",
                Some("1111.2222"),
                Some(3118)
            )
        );
        assert!(r.from_config);
        assert_eq!(r.tier, Some(Tier::Plugin("slack".into())));
        // Already brokered at the same URL (a trailing slash aside): the same.
        let on = [brokered(
            "slack",
            None,
            "https://mcp.slack.example/mcp/",
            "needs_login",
        )];
        let r = resolve("slack", &Flags::default(), None, &on, &t).unwrap();
        assert_eq!(r.client_id.as_deref(), Some("1111.2222"));
        // Brokered at another URL: that one, nothing of the plugin's.
        let on = [brokered("slack", None, "https://other.example/mcp", "ok")];
        let r = resolve("slack", &Flags::default(), None, &on, &t).unwrap();
        assert_eq!((r.client_id, r.callback_port), (None, None));
        // The owner's own app: its client id, not the plugin's port.
        let f = Flags {
            client_id: Some("mine".into()),
            ..Flags::default()
        };
        let r = resolve("slack", &f, None, &[], &t).unwrap();
        assert_eq!(
            (r.client_id.as_deref(), r.callback_port),
            (Some("mine"), None)
        );
        // A secret: never the plugin's public client.
        let f = Flags {
            client_secret: true,
            ..Flags::default()
        };
        assert_eq!(resolve("slack", &f, None, &[], &t).unwrap().client_id, None);
        let f = Flags {
            callback_port: Some(4000),
            ..Flags::default()
        };
        assert_eq!(
            resolve("slack", &f, None, &[], &t).unwrap().callback_port,
            Some(4000)
        );
    }

    #[test]
    fn all_signs_in_what_the_broker_lacks_or_cant_use() {
        let t = Target {
            name: "sentry".into(),
            url: "https://mcp.sentry.example/org-a".into(),
            tier: Tier::Project,
            repo: Some("git__example.com__acme__app-a".into()),
            path: None,
            client_id: None,
            callback_port: None,
            active: true,
        };
        let a = Some("git__example.com__acme__app-a");
        assert_eq!(plan_all(&t, &[], &[]), Plan::SignIn);
        // Another repo's sentry, or the unbound one, is another sign-in.
        let other = [
            brokered(
                "sentry",
                Some("git__example.com__acme__app-b"),
                &t.url,
                "ok",
            ),
            brokered("sentry", None, &t.url, "ok"),
        ];
        assert_eq!(plan_all(&t, &other, &[]), Plan::SignIn);
        let ok = [brokered("sentry", a, &t.url, "ok")];
        assert!(matches!(plan_all(&t, &ok, &[]), Plan::Skip(w) if w.contains("working")));
        let lost = [brokered("sentry", a, &t.url, "needs_login")];
        assert_eq!(plan_all(&t, &lost, &[]), Plan::SignIn);
        let moved = [brokered("sentry", a, "https://elsewhere.example/mcp", "ok")];
        assert!(matches!(plan_all(&t, &moved, &[]), Plan::Skip(w) if w.contains("another URL")));
        assert!(matches!(
            plan_all(&t, &[], &["sentry".into()]),
            Plan::Skip(_)
        ));
        let off = Target {
            active: false,
            ..t.clone()
        };
        assert!(matches!(plan_all(&off, &[], &[]), Plan::Skip(w) if w.contains("not turned on")));
    }

    #[test]
    fn the_state_comes_from_the_link_and_a_pasted_address_is_read() {
        assert_eq!(
            state_of("https://as.example/authorize?client_id=c&state=s-1&x=y").unwrap(),
            "s-1"
        );
        assert!(state_of("https://as.example/authorize?client_id=c").is_err());
        let r = finish_request("  http://localhost:3118/callback?code=c-1&state=s-1\n").unwrap();
        assert_eq!(
            (r.state.as_str(), r.code.as_deref(), r.error.as_deref()),
            ("s-1", Some("c-1"), None)
        );
        let r = finish_request("?error=access_denied&state=s-2").unwrap();
        assert_eq!(r.error.as_deref(), Some("access_denied"));
        assert!(finish_request("http://localhost:3118/callback?code=c-1").is_err());
        assert!(finish_request("http://localhost:3118/callback?state=s").is_err());
    }

    async fn hit(port: u16, q: &str) -> (u16, String) {
        let r = reqwest::get(format!("http://127.0.0.1:{port}/callback{q}"))
            .await
            .unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    }

    #[tokio::test]
    async fn the_listener_relays_its_state_once_and_turns_others_away() {
        let bound = crate::signin::callback::bind_first(&[0], "/callback").unwrap();
        let port = bound.port();
        let seen: Arc<Mutex<Vec<McpFinishRequest>>> = Arc::default();
        let s = seen.clone();
        let relay: Relay = Arc::new(move |req| {
            s.lock().unwrap().push(req);
            Box::pin(async {
                Ok(McpFinishAnswer {
                    outcome: "signed-in".into(),
                    name: Some("slack".into()),
                    profile: Some("claude-personal".into()),
                    ..Default::default()
                })
            })
        });
        let wait = tokio::spawn(catch(bound, "good".into(), relay, Duration::from_secs(10)));
        // A wrong or missing state: refused, nothing relayed, still waiting.
        assert_eq!(hit(port, "?code=c&state=evil").await.0, 400);
        assert_eq!(hit(port, "?code=c").await.0, 400);
        assert!(seen.lock().unwrap().is_empty());
        let (status, body) = hit(port, "?code=c-1&state=good").await;
        assert_eq!(status, 200);
        assert!(body.contains("Signed in"), "{body}");
        let a = wait.await.unwrap().unwrap();
        assert!(describe(&a, "slack").0);
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].state.as_str(), got[0].code.as_deref()),
            ("good", Some("c-1"))
        );
        // The listener is gone once it is done.
        for _ in 0..100 {
            if tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_err()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the callback listener still accepts");
    }

    #[tokio::test]
    async fn the_listener_gives_up_and_a_busy_port_is_named() {
        let bound = crate::signin::callback::bind_first(&[0], "/callback").unwrap();
        let port = bound.port();
        let e = bind(port).err().expect("the port is taken");
        assert!(
            e.to_string().contains(&format!("port {port} is in use")),
            "{e}"
        );
        let relay: Relay = Arc::new(|_| Box::pin(async { anyhow::bail!("never called") }));
        let e = catch(bound, "s".into(), relay, Duration::from_millis(100))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("no browser came back"), "{e}");
    }

    #[tokio::test]
    async fn a_denied_sign_in_is_relayed_as_an_error() {
        let bound = crate::signin::callback::bind_first(&[0], "/callback").unwrap();
        let port = bound.port();
        let seen: Arc<Mutex<Vec<McpFinishRequest>>> = Arc::default();
        let s = seen.clone();
        let relay: Relay = Arc::new(move |req| {
            s.lock().unwrap().push(req);
            Box::pin(async {
                Ok(McpFinishAnswer {
                    outcome: "failed".into(),
                    error: Some("authorization was not granted (access_denied)".into()),
                    ..Default::default()
                })
            })
        });
        let wait = tokio::spawn(catch(bound, "st".into(), relay, Duration::from_secs(10)));
        assert_eq!(hit(port, "?error=access_denied&state=st").await.0, 502);
        let a = wait.await.unwrap().unwrap();
        let (ok, msg) = describe(&a, "slack");
        assert!(!ok && msg.contains("access_denied"), "{msg}");
        assert_eq!(
            seen.lock().unwrap()[0].error.as_deref(),
            Some("access_denied")
        );
    }
}
