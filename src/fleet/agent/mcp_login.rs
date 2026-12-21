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
//! 1. The port is bound first (busy: a clear error before anything starts), on `127.0.0.1`
//!    (and `[::1]` at the same port where it can be, so `localhost` lands either way).
//! 2. The fleet server starts the sign-in (`POST …/login` with `callback_port` and `repo`) and
//!    answers the link; the browser opens it.
//! 3. [`catch`] takes the one `/callback` carrying the sign-in's `state` (any other is answered
//!    400 and doesn't end the wait), relays code and state to the fleet server
//!    (`POST /fleet/v1/mcp-broker/finish`, this machine's token), shows a plain page and stops.
//!    It gives up after [`LOCAL_WAIT`].
//!
//! The authorization code never reaches a log or the terminal. The sign-in link (whose
//! `state` names the pending sign-in) is printed for the owner to open, and nothing else of
//! the exchange is.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context};
use axum::http::StatusCode;
use futures_util::future::BoxFuture;
use serde_json::Value;

use super::mcp::{is_broker_entry, oauth_block, tracked, PluginServer};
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
    /// Not configured here: only on the broker (which can't use its sign-in).
    Broker,
}

impl Tier {
    pub fn describe(&self) -> String {
        match self {
            Tier::Plugin(p) => format!("plugin {p}"),
            Tier::User => "user scope".into(),
            Tier::Local => "local scope".into(),
            Tier::Project => "project .mcp.json".into(),
            Tier::Broker => "brokered, not configured here".into(),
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
    /// Why Claude Code doesn't use it here (a plugin not turned on, a `.mcp.json` server not
    /// approved or rejected, one turned off in a project): `--all` leaves it.
    pub off: Option<String>,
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
    /// The profile's `settings.json` (approvals of `.mcp.json` servers).
    pub user_settings: &'a Value,
    /// Only these repos' servers (`--all`: the repos config sync tracks and the current one);
    /// `None`: every project `.claude.json` knows.
    pub repos: Option<&'a [String]>,
    /// The machine's managed policy ([`Managed::read`]).
    pub managed: &'a Managed,
}

/// The settings keys of an admin policy that decide which MCP servers or plugins Claude Code
/// uses: a policy source with any of them makes `--all` sign nothing in ([`Managed::touching`]).
const POLICY_KEYS: &[&str] = &[
    "allowedMcpServers",
    "deniedMcpServers",
    "allowManagedMcpServersOnly",
    "managedMcpServers",
    "mcpServers",
    "strictPluginOnlyCustomization",
    "enabledPlugins",
    "enableAllProjectMcpServers",
    "enabledMcpjsonServers",
    "disabledMcpjsonServers",
    // A program that answers the policy: what it says can't be read here.
    "policyHelper",
    "strictKnownMarketplaces",
];

/// macOS's own `plutil`, by its path (never one found first on `PATH`).
const PLUTIL: &str = "/usr/bin/plutil";

/// Where an organisation's policy for Claude Code is on this machine ([`Managed::read`]).
#[derive(Clone, Debug, Default)]
pub struct PolicySources {
    /// `managed-settings.json`, `managed-settings.d/*.json` and `managed-mcp.json`.
    pub dir: PathBuf,
    /// Managed preferences (`com.anthropic.claudecode`, macOS: the device's and the user's).
    pub plists: Vec<PathBuf>,
    /// The settings Claude Code keeps from an organisation's server-managed policy
    /// (`remote-settings.json` in the profile's folder).
    pub remote: Option<PathBuf>,
}

impl PolicySources {
    /// This machine's, for the profile at `config_dir`.
    pub fn system(config_dir: &Path) -> PolicySources {
        let (dir, plists) = if cfg!(target_os = "macos") {
            let prefs = Path::new("/Library/Managed Preferences");
            let file = "com.anthropic.claudecode.plist";
            let mut plists = vec![prefs.join(file)];
            if let Ok(user) = std::env::var("USER") {
                if valid_name(&user) {
                    plists.push(prefs.join(user).join(file));
                }
            }
            (
                PathBuf::from("/Library/Application Support/ClaudeCode"),
                plists,
            )
        } else {
            (PathBuf::from("/etc/claude-code"), Vec::new())
        };
        PolicySources {
            dir,
            plists,
            remote: Some(config_dir.join("remote-settings.json")),
        }
    }
}

/// The machine's managed Claude Code policy: what its sources say, merged, and which of them say
/// anything about MCP servers or plugins. It outranks every other file.
#[derive(Clone, Debug, Default)]
pub struct Managed {
    pub settings: Value,
    /// A `managed-mcp.json` exists: only its servers load, none of the user's.
    pub exclusive: bool,
    /// Each policy source that says something about MCP servers or plugins (or can't be read),
    /// described: `--all` then signs nothing in (an organisation's rules are the owner's to
    /// weigh, a server at a time), and `login NAME` warns with what it can tell.
    pub touching: Vec<String>,
}

/// The [`POLICY_KEYS`] `v` has, at any depth.
fn policy_keys_in(v: &Value, out: &mut Vec<&'static str>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if let Some(p) = POLICY_KEYS.iter().find(|p| **p == k) {
                    if !out.contains(p) {
                        out.push(p);
                    }
                }
                policy_keys_in(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| policy_keys_in(x, out)),
        _ => {}
    }
}

/// `over` merged into `base`: objects key by key, lists joined, anything else replaced.
fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                merge(b.entry(k).or_insert(Value::Null), v);
            }
        }
        (Value::Array(b), Value::Array(o)) => b.extend(o),
        (b, o) => *b = o,
    }
}

impl Managed {
    pub fn read(src: &PolicySources) -> Managed {
        let mut m = Managed::default();
        let mut take = |what: String, v: Option<Value>| match v {
            Some(v) => {
                // At any depth: a source may wrap its settings.
                let mut keys: Vec<&str> = Vec::new();
                policy_keys_in(&v, &mut keys);
                if !keys.is_empty() {
                    m.touching.push(format!("{what} ({})", keys.join(", ")));
                }
                merge(&mut m.settings, v);
            }
            // There but not readable: it may say anything.
            None => m.touching.push(format!("{what} (unreadable)")),
        };
        let json = |p: &Path| -> Option<Value> {
            serde_json::from_slice::<Value>(&std::fs::read(p).ok()?)
                .ok()
                .filter(Value::is_object)
        };
        // Whether a source is there; `None`: it can't be told (no permission on its folder).
        let there = |p: &Path| -> Option<bool> { p.try_exists().ok() };
        let mut can_t_tell: Vec<String> = Vec::new();
        let file = src.dir.join("managed-settings.json");
        match there(&file) {
            Some(true) => take("managed-settings.json".into(), json(&file)),
            Some(false) => {}
            None => can_t_tell.push("managed-settings.json".into()),
        }
        match std::fs::read_dir(src.dir.join("managed-settings.d")) {
            Ok(entries) => {
                let mut dropins: Vec<PathBuf> = Vec::new();
                let mut listed = true;
                for e in entries {
                    match e {
                        Ok(e) => dropins.push(e.path()),
                        Err(_) => listed = false,
                    }
                }
                if !listed {
                    can_t_tell.push("managed-settings.d".into());
                }
                dropins.retain(|p| p.extension().is_some_and(|x| x == "json"));
                dropins.sort();
                for f in dropins {
                    let name = f.file_name().unwrap_or_default().to_string_lossy();
                    take(format!("managed-settings.d/{name}"), json(&f));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // There but not listed (no permission, not a folder): it may hold anything.
            Err(_) => can_t_tell.push("managed-settings.d".into()),
        }
        for plist in &src.plists {
            match there(plist) {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    can_t_tell.push("managed preferences (com.anthropic.claudecode)".into());
                    continue;
                }
            }
            let v = std::process::Command::new(PLUTIL)
                .args(["-convert", "json", "-o", "-", "--"])
                .arg(plist)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
                .filter(Value::is_object);
            take("managed preferences (com.anthropic.claudecode)".into(), v);
        }
        if let Some(remote) = src.remote.as_deref() {
            let what = "the organisation's server-managed settings";
            match there(remote) {
                Some(true) => take(what.into(), json(remote)),
                Some(false) => {}
                None => can_t_tell.push(what.into()),
            }
        }
        match there(&src.dir.join("managed-mcp.json")) {
            Some(true) => {
                m.exclusive = true;
                m.touching.push("managed-mcp.json".into());
            }
            Some(false) => {}
            None => can_t_tell.push("managed-mcp.json".into()),
        }
        m.touching.extend(
            can_t_tell
                .into_iter()
                .map(|w| format!("{w} (can't be read)")),
        );
        m
    }
}

/// `pattern` with `*` matching anything (any run of characters, none too).
fn glob(pattern: &str, s: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == s;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !s.starts_with(first) || s.len() < first.len() + last.len() || !s.ends_with(last) {
        return false;
    }
    let mut rest = &s[first.len()..s.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

/// Which list a `serverUrl` pattern is on: where a doubt falls, a deny list's catches the
/// server and an allowlist's doesn't.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    Deny,
    Allow,
}

/// Whether Claude Code's `serverUrl` pattern (`https://*.example.com/*`) covers `url`, part by
/// part, as its docs say ("How serverUrl entries match"): the scheme alike (`*`: any); the host
/// alike in any case and with or without a trailing dot, `*` matching within the host only; the
/// port (`host:*`: any; none in the pattern: every port for a host with a `*`, the scheme's own
/// for a full hostname); the path matched with `*`, case-sensitive (none in the pattern: any
/// path). A pattern or URL that can't be read: denied, never allowed.
fn url_pattern_matches(pattern: &str, url: &str, fit: Fit) -> bool {
    let deny = fit == Fit::Deny;
    let Ok(u) = reqwest::Url::parse(url) else {
        return deny;
    };
    let Some((scheme, rest)) = pattern.split_once("://") else {
        return deny && glob(&pattern.to_ascii_lowercase(), &url.to_ascii_lowercase());
    };
    // `*` as the whole scheme: any (each on its own default port, for a full hostname).
    if !glob(&scheme.to_ascii_lowercase(), u.scheme()) {
        return false;
    }
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], Some(&rest[i..])),
        None => (rest, None),
    };
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let Some((h, after)) = v6.split_once(']') else {
            return deny;
        };
        (format!("[{h}]"), after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p)),
            None => (authority.to_owned(), None),
        }
    };
    let norm = |h: &str| h.trim_end_matches('.').to_ascii_lowercase();
    let Some(u_host) = u.host_str() else {
        return deny;
    };
    if !glob(&norm(&host), &norm(u_host)) {
        return false;
    }
    let port_ok = match (port, u.port()) {
        (Some("*"), _) => true,
        // No port and a `*` in the host: every port.
        (None | Some(""), _) if host.contains('*') => true,
        // No port and a full hostname: the scheme's own only (`reqwest::Url` drops that one).
        (None | Some(""), p) => p.is_none(),
        (Some(p), None) => p.parse::<u16>().ok() == u.port_or_known_default(),
        (Some(p), Some(n)) => glob(p, &n.to_string()),
    };
    if !port_ok {
        return false;
    }
    let trim = |p: &str| -> String {
        let t = p.trim_end_matches('/');
        if t.is_empty() {
            "/".into()
        } else {
            t.to_owned()
        }
    };
    let u_path = trim(u.path());
    let with_query = match u.query() {
        Some(q) => format!("{u_path}?{q}"),
        None => u_path.clone(),
    };
    match path.map(|p| p.split('#').next().unwrap_or(p)) {
        // No path: any path.
        None => true,
        Some(p) => {
            let p = trim(p);
            glob(&p, &with_query) || (deny && glob(&p, &u_path))
        }
    }
}

/// Whether an `allowedMcpServers` / `deniedMcpServers` entry names the remote server `name` at
/// `url`. On an allowlist with `serverUrl` entries, a remote server must match one of those:
/// its name alone doesn't let it in (`names_count`).
fn list_matches(entry: &Value, name: &str, url: &str, fit: Fit, names_count: bool) -> bool {
    if let Some(n) = entry.get("serverName").and_then(Value::as_str) {
        return names_count && n == name;
    }
    if let Some(p) = entry.get("serverUrl").and_then(Value::as_str) {
        return url_pattern_matches(p, url, fit);
    }
    false
}

/// Why the policy keeps the server `name` at `url` from loading, if it does: a
/// `managed-mcp.json`, a `deniedMcpServers` entry in any of `files` (the managed settings come
/// first), or an allowlist it isn't on (the managed one alone with
/// `allowManagedMcpServersOnly`, else every file's merged).
fn policy_refuses(managed: &Managed, files: &[&Value], name: &str, url: &str) -> Option<String> {
    if managed.exclusive {
        return Some("managed-mcp.json controls the MCP servers on this machine".into());
    }
    let list = |f: &Value, key: &str| -> Vec<Value> {
        f.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let all = std::iter::once(&managed.settings).chain(files.iter().copied());
    if all.clone().any(|f| {
        list(f, "deniedMcpServers")
            .iter()
            .any(|e| list_matches(e, name, url, Fit::Deny, true))
    }) {
        return Some("denied by deniedMcpServers".into());
    }
    let managed_only =
        managed.settings.get("allowManagedMcpServersOnly") == Some(&Value::Bool(true));
    let lists: Vec<&Value> = if managed_only {
        vec![&managed.settings]
    } else {
        all.collect()
    };
    let has_list = lists.iter().any(|f| f.get("allowedMcpServers").is_some());
    let by_url = lists.iter().any(|f| {
        list(f, "allowedMcpServers")
            .iter()
            .any(|e| e.get("serverUrl").is_some())
    });
    if has_list
        && !lists.iter().any(|f| {
            list(f, "allowedMcpServers")
                .iter()
                .any(|e| list_matches(e, name, url, Fit::Allow, !by_url))
        })
    {
        return Some("not on the allowedMcpServers list".into());
    }
    None
}

fn read_json(p: &Path) -> Value {
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

fn names_in(v: &Value, key: &str, name: &str) -> bool {
    v.get(key)
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(name)))
}

/// Whether Claude Code connects the `.mcp.json` server `name` of `folder`.
///
/// A rejection counts from every file: `disabledMcpjsonServers` in the managed settings, the
/// folder's `.claude/settings.local.json` and `.claude/settings.json`, its `.claude.json` entry
/// (`project`) or the user's `settings.json`. Approvals (`enabledMcpjsonServers` naming it, or
/// `enableAllProjectMcpServers`) count only from files the folder's trust allows: the folder's
/// own `hasTrustDialogAccepted` (a trusted parent doesn't count). Untrusted: the managed and
/// user settings and the `.claude.json` entry. Trusted: also the repo's shared settings, and its
/// local settings when git doesn't track them (a tracked one is the repo's, not the user's).
/// For `enableAllProjectMcpServers`, the most specific of those files that sets it decides, the
/// managed settings above all; when untrusted a `true` in any is enough, but a managed `false`.
/// Else it waits for approval, and isn't used. `Err`: why not.
fn mcpjson_approved(
    name: &str,
    folder: &Path,
    project: &Value,
    user: &Value,
    managed: &Value,
) -> Result<(), String> {
    let local = read_json(&folder.join(".claude/settings.local.json"));
    let shared = read_json(&folder.join(".claude/settings.json"));
    if [managed, &local, &shared, project, user]
        .iter()
        .any(|f| names_in(f, "disabledMcpjsonServers", name))
    {
        return Err("rejected in Claude Code (disabledMcpjsonServers)".into());
    }
    let trusted = project.get("hasTrustDialogAccepted") == Some(&Value::Bool(true));
    let mut honoured: Vec<&Value> = vec![managed];
    if trusted {
        if !tracked(folder, ".claude/settings.local.json") {
            honoured.push(&local);
        }
        honoured.push(&shared);
    }
    honoured.push(project);
    honoured.push(user);
    if honoured
        .iter()
        .any(|f| names_in(f, "enabledMcpjsonServers", name))
    {
        return Ok(());
    }
    let all = |f: &Value| f.get("enableAllProjectMcpServers").and_then(Value::as_bool);
    let approved = match all(managed) {
        Some(v) => v,
        None if trusted => honoured.iter().find_map(|f| all(f)).unwrap_or(false),
        None => honoured.iter().any(|f| all(f) == Some(true)),
    };
    if approved {
        Ok(())
    } else {
        Err("not approved in Claude Code here (its .mcp.json servers wait for approval)".into())
    }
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

/// The project folders `.claude.json` knows and the extra ones, that are there.
fn folders(s: &Sources<'_>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = s
        .claude_json
        .get("projects")
        .and_then(Value::as_object)
        .map(|m| m.keys().map(PathBuf::from).collect())
        .unwrap_or_default();
    for f in s.extra_folders {
        if !out.contains(f) {
            out.push(f.clone());
        }
    }
    out.retain(|f| f.is_dir());
    out
}

/// A folder's entry in `.claude.json`.
fn project_entry(s: &Sources<'_>, folder: &Path) -> Value {
    s.claude_json
        .get("projects")
        .and_then(|p| p.get(folder.to_string_lossy().as_ref()))
        .cloned()
        .unwrap_or(Value::Null)
}

/// `url` as printed: without its query, fragment or user info (any may hold a key), a query
/// marked `?…`.
pub fn shown(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut u) => {
            let had_query = u.query().is_some();
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            let mut out = u.to_string();
            if had_query {
                out.push_str("?…");
            }
            out
        }
        Err(_) => "(an address that can't be read)".into(),
    }
}

/// Whether `url` carries what may be a key: a query or user info.
pub fn keyed_url(url: &str) -> bool {
    reqwest::Url::parse(url).map_or(true, |u| {
        u.query().is_some() || !u.username().is_empty() || u.password().is_some()
    })
}

/// Why `--all` leaves a server whose URL [carries a key](keyed_url).
const KEYED: &str = "its URL carries a query or user info (a key, maybe): --all leaves it; \
                     sign it in by name (pooltime agent mcp login NAME) if the broker is to hold it";

/// Every remote server configured here, each tier: projects' local scopes and tracked
/// `.mcp.json` (bound to their repo), the user scope, plugins. One per name and repo: a local
/// scope outranks a `.mcp.json` (as in Claude Code), in every checkout of the repo; checkouts of
/// one repo (worktrees) count once, one where Claude Code uses the server over one where it
/// doesn't; a plugin's server is left out for a user-scope one of the same name at another URL
/// (the broker serves a name once). Servers Claude Code doesn't use here are kept with the
/// reason ([`Target::off`]).
pub fn targets(s: &Sources<'_>) -> (Vec<Target>, Vec<Note>) {
    fn note(n: Note, notes: &mut Vec<Note>) {
        if !notes.contains(&n) {
            notes.push(n);
        }
    }
    fn add(t: Target, out: &mut Vec<Target>, notes: &mut Vec<Note>) {
        if !valid_name(&t.name) {
            return;
        }
        match out
            .iter_mut()
            .find(|o| o.name == t.name && o.repo == t.repo)
        {
            None => out.push(t),
            // One Claude Code uses wins over one it doesn't (another checkout's, a turned-on
            // plugin), whatever their tiers.
            Some(o) if o.off.is_some() && t.off.is_none() => *o = t,
            Some(o) if same_url(&o.url, &t.url) => {}
            Some(o) => {
                let why = format!(
                    "another server of the same name ({}) is used: {}",
                    o.tier.describe(),
                    shown(&o.url)
                );
                note(
                    Note {
                        label: t.label(),
                        why,
                    },
                    notes,
                );
            }
        }
    }
    let (mut out, mut notes): (Vec<Target>, Vec<Note>) = (Vec::new(), Vec::new());
    let (mut locals, mut shared): (Vec<Target>, Vec<Target>) = (Vec::new(), Vec::new());
    for folder in &folders(s) {
        let entry = project_entry(s, folder);
        let local = servers_of(&entry);
        let project = servers_of(&read_json(&folder.join(".mcp.json")));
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
            // --all reads only tracked repos and the current one: say so only for that.
            if s.repos.is_some() && !s.extra_folders.contains(folder) {
                continue;
            }
            for (tier, n, _) in found {
                let why = format!(
                    "configured for {}, which config sync can't key (no git origin there?)",
                    folder.display()
                );
                note(
                    Note {
                        label: format!("{n} ({})", tier.describe()),
                        why,
                    },
                    &mut notes,
                );
            }
            continue;
        };
        if s.repos.is_some_and(|r| !r.contains(&repo)) {
            continue;
        }
        let local_settings = read_json(&folder.join(".claude/settings.local.json"));
        let shared_settings = read_json(&folder.join(".claude/settings.json"));
        for (tier, name, def) in found {
            let (client_id, callback_port) = oauth_block(&def);
            let url = oauth_url(&def).unwrap_or_default();
            let policy = policy_refuses(
                s.managed,
                &[&local_settings, &shared_settings, s.user_settings],
                &name,
                url,
            );
            let off = if let Some(why) = policy {
                Some(why)
            } else if names_in(&entry, "disabledMcpServers", &name) {
                Some("turned off in Claude Code for this project (/mcp)".to_owned())
            } else if tier == Tier::Project {
                mcpjson_approved(&name, folder, &entry, s.user_settings, &s.managed.settings).err()
            } else {
                None
            };
            let t = Target {
                name,
                url: oauth_url(&def).unwrap_or_default().to_owned(),
                tier: tier.clone(),
                repo: Some(repo.clone()),
                path: Some(folder.clone()),
                client_id,
                callback_port,
                off,
            };
            if tier == Tier::Local {
                locals.push(t);
            } else {
                shared.push(t);
            }
        }
    }
    for t in locals.into_iter().chain(shared) {
        add(t, &mut out, &mut notes);
    }
    for (name, def) in servers_of(s.claude_json) {
        let Some(url) = oauth_url(&def) else {
            continue;
        };
        let (client_id, callback_port) = oauth_block(&def);
        let t = Target {
            name: name.clone(),
            url: url.to_owned(),
            tier: Tier::User,
            repo: None,
            path: None,
            client_id,
            callback_port,
            off: policy_refuses(s.managed, &[s.user_settings], &name, url),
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
            off: policy_refuses(s.managed, &[s.user_settings], &p.name, &p.url).or_else(|| {
                (!p.enabled).then(|| "its plugin is installed but not turned on".to_owned())
            }),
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
    /// Why Claude Code doesn't use that config here ([`Target::off`]), when the sign-in is for
    /// it: signing it in hands it to every machine, so the owner is asked first.
    pub off: Option<String>,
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
        .find(|t| t.off.is_none())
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
                .find(|t| same_url(&t.url, &url) && t.off.is_none() && t.client_id.is_some())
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
    let off = target
        .filter(|t| same_url(&t.url, &url))
        .and_then(|t| t.off.clone());
    Ok(Resolved {
        url,
        repo,
        client_id,
        callback_port,
        tier: target.map(|t| t.tier.clone()),
        from_config,
        off,
    })
}

/// What `agent mcp login --all` does with a server, given what the broker has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    SignIn,
    /// Left alone, and why.
    Skip(String),
}

/// `--all` for one server: sign in what Claude Code uses here and the broker lacks or can't
/// use for that name and repo (a repo's server is its own sign-in, whatever the broker has for
/// every repo: another account, often at the same URL); leave ones Claude Code doesn't use here,
/// the ones the broker has and that work, ones brokered at another URL (the owner's to change),
/// and names this machine keeps to itself.
pub fn plan_all(t: &Target, brokered: &[McpBrokered], skip: &[String]) -> Plan {
    if let Some(why) = &t.off {
        return Plan::Skip(why.clone());
    }
    if skip.iter().any(|s| s == &t.name) {
        return Plan::Skip("kept on this machine ([mcp_broker] skip)".into());
    }
    if keyed_url(&t.url) {
        return Plan::Skip(KEYED.into());
    }
    match brokered
        .iter()
        .find(|b| b.name == t.name && b.repo == t.repo)
    {
        Some(b) if !same_url(&b.url, &t.url) => Plan::Skip(format!(
            "brokered at another URL ({}): change it on the fleet server",
            shown(&b.url)
        )),
        Some(b) if b.status == "ok" => Plan::Skip("brokered and working".into()),
        Some(_) => Plan::SignIn,
        None => Plan::SignIn,
    }
}

/// Why Claude Code here wouldn't use a name only the broker has, as far as this machine can
/// tell: the policy (the managed and user settings, and for a repo's name the settings of each
/// checkout of that repo), or the name turned off (`/mcp`) or rejected
/// (`disabledMcpjsonServers`) in the user's settings or a checkout of its repo.
fn refusal(s: &Sources<'_>, name: &str, repo: Option<&str>, url: &str) -> Option<String> {
    if let Some(why) = policy_refuses(s.managed, &[s.user_settings], name, url) {
        return Some(why);
    }
    let repo = repo?;
    let rejected = || Some("rejected in Claude Code (disabledMcpjsonServers)".to_owned());
    if names_in(s.user_settings, "disabledMcpjsonServers", name) {
        return rejected();
    }
    for folder in folders(s) {
        if (s.repo_key)(&folder).as_deref() != Some(repo) {
            continue;
        }
        let entry = project_entry(s, &folder);
        let local = read_json(&folder.join(".claude/settings.local.json"));
        let shared = read_json(&folder.join(".claude/settings.json"));
        if let Some(why) = policy_refuses(s.managed, &[&local, &shared, s.user_settings], name, url)
        {
            return Some(why);
        }
        if names_in(&entry, "disabledMcpServers", name) {
            return Some("turned off in Claude Code for this project (/mcp)".into());
        }
        if [&local, &shared, &entry]
            .iter()
            .any(|f| names_in(f, "disabledMcpjsonServers", name))
        {
            return rejected();
        }
    }
    None
}

/// A server `--all` leaves: its label, and why.
pub type Left = (String, String);

/// `--all`'s list: each configured server planned ([`plan_all`]), then every name the broker
/// has for the profile that doesn't work (`needs_login`, `error`) and isn't configured here, to
/// sign in again at its URL, unless kept here, at a URL with a key, or [refused](refusal) here.
/// What to sign in, and what is left with why. Nothing at all where an organisation's policy is
/// on this machine ([`Managed::touching`]): its rules are more than this reads.
pub fn plan_everything(
    s: &Sources<'_>,
    targets: &[Target],
    brokered: &[McpBrokered],
    skip: &[String],
) -> anyhow::Result<(Vec<Target>, Vec<Left>)> {
    anyhow::ensure!(
        s.managed.touching.is_empty(),
        "an organisation's policy for Claude Code is on this machine ({}), and it decides which \
         MCP servers and plugins Claude Code may use: --all signs nothing in. Name each server \
         to sign in (pooltime agent mcp login NAME): it says what it can tell of the policy first",
        s.managed.touching.join("; ")
    );
    let (mut todo, mut left) = (Vec::new(), Vec::new());
    for t in targets {
        match plan_all(t, brokered, skip) {
            Plan::SignIn => todo.push(t.clone()),
            Plan::Skip(why) => left.push((t.label(), why)),
        }
    }
    for b in brokered {
        if b.status == "ok" || targets.iter().any(|t| t.name == b.name && t.repo == b.repo) {
            continue;
        }
        let t = Target {
            name: b.name.clone(),
            url: b.url.clone(),
            tier: Tier::Broker,
            repo: b.repo.clone(),
            path: None,
            client_id: None,
            callback_port: None,
            off: None,
        };
        let why = if skip.iter().any(|s| s == &b.name) {
            Some("kept on this machine ([mcp_broker] skip)".into())
        } else if keyed_url(&b.url) {
            Some(KEYED.into())
        } else {
            refusal(s, &b.name, b.repo.as_deref(), &b.url)
        };
        match why {
            Some(why) => left.push((t.label(), why)),
            None => todo.push(t),
        }
    }
    Ok((todo, left))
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
    crate::signin::callback::bind_loopback(port, crate::fleet::server::mcp::LOCAL_CALLBACK_PATH)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                anyhow!(
                    "port {port} is in use on this machine (a Claude Code sign-in to the same \
                     server waiting for its browser, say): close it and try again, or run with \
                     --no-listen and finish with `pbpaste | pooltime agent mcp finish` (the \
                     address the browser ends on)"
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
            // The code wasn't used if the fleet server never got it: the browser's address
            // still holds it.
            let got = relay(req).await.map_err(|e| {
                e.context(
                    "handing the sign-in to the fleet server failed; the browser's address bar \
                     still holds it: within 10 minutes, copy that whole address and run \
                     `pbpaste | pooltime agent mcp finish`",
                )
            });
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
                Ok(_) => (
                    StatusCode::BAD_GATEWAY,
                    "The sign-in failed: the terminal says why. Start it again.",
                ),
                Err(_) => (
                    StatusCode::BAD_GATEWAY,
                    "This machine couldn't reach the fleet server. Keep this tab: within 10 \
                     minutes, run pooltime agent mcp finish and paste this page's whole address.",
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
    /// worktree of the first, a local-scope server, user-scope ones and a plugin. app-a approves
    /// its sentry by name in `.claude.json` and leaves `pending` waiting; app-b (trusted)
    /// approves every server in its local settings but rejects `rejected` in its shared ones.
    struct Laptop {
        _d: tempfile::TempDir,
        app_a: PathBuf,
        app_b: PathBuf,
        json: Value,
    }

    fn write(p: &Path, v: Value) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, v.to_string()).unwrap();
    }

    fn laptop() -> Laptop {
        let d = tempfile::tempdir().unwrap();
        let (app_a, app_b, wt) = (
            d.path().join("app-a"),
            d.path().join("app-b"),
            d.path().join("app-a-wt"),
        );
        for (dir, org) in [(&app_a, "org-a"), (&app_b, "org-b"), (&wt, "org-a")] {
            write(
                &dir.join(".mcp.json"),
                json!({"mcpServers": {
                    "sentry": {"type": "http", "url": format!("https://mcp.sentry.example/{org}")},
                    "pending": {"type": "http", "url": "https://pending.example/mcp"},
                    "rejected": {"type": "http", "url": "https://rejected.example/mcp"},
                    "tool": {"command": "run-me"},
                }}),
            );
        }
        write(
            &app_b.join(".claude/settings.local.json"),
            json!({"enableAllProjectMcpServers": true}),
        );
        write(
            &app_b.join(".claude/settings.json"),
            json!({"disabledMcpjsonServers": ["rejected"]}),
        );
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
                app_a.to_string_lossy(): {
                    "enabledMcpjsonServers": ["sentry"],
                    "mcpServers": {
                        "notes": {"type": "http", "url": "https://notes.example/mcp",
                                  "oauth": {"clientId": "notes-client", "callbackPort": 4100}},
                    },
                },
                wt.to_string_lossy(): {},
                app_b.to_string_lossy(): {"hasTrustDialogAccepted": true},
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

    const A: &str = "git__example.com__acme__app-a";
    const B: &str = "git__example.com__acme__app-b";

    fn sources<'a>(
        l: &'a Laptop,
        key: &'a dyn Fn(&Path) -> Option<String>,
        plugins: &'a [PluginServer],
        repos: Option<&'a [String]>,
    ) -> Sources<'a> {
        Sources {
            claude_json: &l.json,
            plugins,
            extra_folders: &[],
            repo_key: key,
            user_settings: &Value::Null,
            repos,
            managed: &NO_POLICY,
        }
    }

    static NO_POLICY: std::sync::LazyLock<Managed> = std::sync::LazyLock::new(Managed::default);

    fn find<'a>(t: &'a [Target], name: &str, repo: Option<&str>) -> &'a Target {
        t.iter()
            .find(|t| t.name == name && t.repo.as_deref() == repo)
            .unwrap_or_else(|| panic!("{name} {repo:?} in {t:?}"))
    }

    #[test]
    fn every_tier_is_found_and_each_repos_server_stays_its_own() {
        let l = laptop();
        let key = key_of(&l);
        let plugins = [slack(true)];
        let (t, notes) = targets(&sources(&l, &key, &plugins, None));
        assert_eq!(find(&t, "notes", Some(A)).tier, Tier::Local);
        assert_eq!(find(&t, "sentry", Some(A)).tier, Tier::Project);
        assert_eq!(find(&t, "linear", None).tier, Tier::User);
        assert_eq!(find(&t, "slack", None).tier, Tier::User);
        // Each repo's sentry is its own, at its own org; the worktree of app-a counts once, and
        // as approved (app-a's checkout approves it, the worktree's doesn't).
        let (sa, sb) = (find(&t, "sentry", Some(A)), find(&t, "sentry", Some(B)));
        assert_eq!(sa.url, "https://mcp.sentry.example/org-a");
        assert_eq!(sb.url, "https://mcp.sentry.example/org-b");
        assert_eq!((&sa.off, &sb.off), (&None, &None));
        assert_eq!(t.iter().filter(|x| x.name == "sentry").count(), 2);
        // No stdio server, no broker entry, no server with its own Authorization header.
        for n in ["tool", "keyed", "brokered"] {
            assert!(!t.iter().any(|x| x.name == n), "{n}");
        }
        let notes_a = find(&t, "notes", Some(A));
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
    fn a_project_server_claude_code_doesnt_use_is_never_planned() {
        let l = laptop();
        let key = key_of(&l);
        let (t, _) = targets(&sources(&l, &key, &[], None));
        // app-a: waiting for approval. app-b: approved by enableAllProjectMcpServers in its
        // local settings, but rejected by its shared settings.
        let pa = find(&t, "pending", Some(A));
        assert!(
            pa.off.as_deref().unwrap().contains("not approved"),
            "{pa:?}"
        );
        assert_eq!(find(&t, "pending", Some(B)).off, None);
        let rb = find(&t, "rejected", Some(B));
        assert!(rb.off.as_deref().unwrap().contains("rejected"), "{rb:?}");
        let (todo, left) = plan_everything(&sources(&l, &key, &[], None), &t, &[], &[]).unwrap();
        let planned: Vec<String> = todo.iter().map(Target::label).collect();
        assert!(
            !planned.iter().any(|p| p.starts_with("rejected")),
            "{planned:?}"
        );
        assert!(
            !planned
                .iter()
                .any(|p| p.starts_with("pending") && p.contains(A)),
            "{planned:?}"
        );
        assert!(planned
            .iter()
            .any(|p| p.starts_with("pending") && p.contains(B)));
        assert!(left
            .iter()
            .any(|(l, w)| l.starts_with("rejected") && w.contains("disabledMcpjsonServers")));
        // Turned off with /mcp in a project: off too, a local-scope one included.
        let mut json = l.json.clone();
        json["projects"][l.app_a.to_string_lossy().as_ref()]["disabledMcpServers"] =
            json!(["notes", "sentry"]);
        let (t, _) = targets(&Sources {
            claude_json: &json,
            ..sources(&l, &key, &[], None)
        });
        assert!(find(&t, "notes", Some(A)).off.is_some());
        // The worktree doesn't turn it off, but doesn't approve it either.
        assert!(find(&t, "sentry", Some(A)).off.is_some());
        // An untrusted folder ignores enableAllProjectMcpServers in its shared settings.
        write(
            &l.app_a.join(".claude/settings.json"),
            json!({"enableAllProjectMcpServers": true}),
        );
        let (t, _) = targets(&sources(&l, &key, &[], None));
        assert!(find(&t, "pending", Some(A)).off.is_some());
        // The user's settings count anywhere.
        let user = json!({"enableAllProjectMcpServers": true});
        let (t, _) = targets(&Sources {
            user_settings: &user,
            ..sources(&l, &key, &[], None)
        });
        assert_eq!(find(&t, "pending", Some(A)).off, None);
    }

    #[test]
    fn a_repo_approves_its_own_servers_only_once_trusted() {
        let l = laptop();
        let key = key_of(&l);
        let pending = |l: &Laptop, json: &Value, repo: &str| {
            let (t, _) = targets(&Sources {
                claude_json: json,
                ..sources(l, &key, &[], None)
            });
            find(&t, "pending", Some(repo)).off.clone()
        };
        // app-a isn't trusted: its shared settings can't approve its own server by name, nor
        // its local settings approve them all.
        write(
            &l.app_a.join(".claude/settings.json"),
            json!({"enabledMcpjsonServers": ["pending"]}),
        );
        assert!(pending(&l, &l.json, A).is_some());
        write(
            &l.app_a.join(".claude/settings.local.json"),
            json!({"enableAllProjectMcpServers": true}),
        );
        assert!(pending(&l, &l.json, A).is_some());
        // A trusted parent folder doesn't trust it either.
        let mut json = l.json.clone();
        json["projects"][l.app_a.parent().unwrap().to_string_lossy().as_ref()] =
            json!({"hasTrustDialogAccepted": true});
        assert!(pending(&l, &json, A).is_some());
        // Its own trust does.
        json["projects"][l.app_a.to_string_lossy().as_ref()]["hasTrustDialogAccepted"] =
            json!(true);
        assert_eq!(pending(&l, &json, A), None);
        // app-b is trusted and approves everything in its local settings, but once git tracks
        // that file it is the repo's, not the owner's: not counted.
        assert_eq!(pending(&l, &l.json, B), None);
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(&l.app_b)
                .output()
                .unwrap()
                .status
                .success());
        };
        git(&["init", "-q"]);
        git(&["add", "-f", ".claude/settings.local.json"]);
        assert!(pending(&l, &l.json, B).is_some());
    }

    #[test]
    fn the_managed_policy_outranks_everything() {
        let l = laptop();
        let key = key_of(&l);
        let with = |m: Value, exclusive: bool| {
            let managed = Managed {
                settings: m,
                exclusive,
                touching: Vec::new(),
            };
            let (t, _) = targets(&Sources {
                managed: &managed,
                ..sources(&l, &key, &[], None)
            });
            t
        };
        // A managed rejection, and a managed `enableAllProjectMcpServers: false` over app-b's
        // local `true`.
        let t = with(
            json!({"disabledMcpjsonServers": ["sentry"], "enableAllProjectMcpServers": false}),
            false,
        );
        assert!(find(&t, "sentry", Some(A))
            .off
            .as_deref()
            .unwrap()
            .contains("rejected"));
        assert!(find(&t, "pending", Some(B)).off.is_some());
        // A denylist by URL pattern, any tier.
        let t = with(
            json!({"deniedMcpServers": [{"serverUrl": "https://mcp.linear.example/*"}]}),
            false,
        );
        assert!(find(&t, "linear", None)
            .off
            .as_deref()
            .unwrap()
            .contains("denied"));
        // The managed allowlist alone: what isn't on it is off, even if the user allows it.
        let t = with(
            json!({"allowManagedMcpServersOnly": true,
                   "allowedMcpServers": [{"serverName": "linear"}]}),
            false,
        );
        assert_eq!(find(&t, "linear", None).off, None);
        assert!(find(&t, "slack", None).off.is_some());
        // An allowlist with URLs: a name alone doesn't let a remote server in.
        let t = with(
            json!({"allowedMcpServers": [{"serverName": "linear"},
                                         {"serverUrl": "https://mcp.sentry.example/*"}]}),
            false,
        );
        assert!(find(&t, "linear", None).off.is_some());
        assert_eq!(find(&t, "sentry", Some(A)).off, None);
        // managed-mcp.json: none of the owner's servers load.
        let t = with(Value::Null, true);
        assert!(t.iter().all(|x| x.off.is_some()), "{t:?}");
    }

    #[test]
    fn a_url_pattern_is_matched_part_by_part() {
        let deny = |p: &str, u: &str| url_pattern_matches(p, u, Fit::Deny);
        let allow = |p: &str, u: &str| url_pattern_matches(p, u, Fit::Allow);
        let u = "https://mcp.linear.example/mcp";
        // In any case of host, with a trailing dot, and any port with `:*`.
        assert!(deny("https://mcp.linear.example", u));
        assert!(deny("https://MCP.Linear.Example/mcp", u));
        assert!(deny("https://mcp.linear.example./*", u));
        assert!(deny("https://mcp.linear.example:*", u));
        assert!(deny(
            "https://mcp.linear.example:*/mcp",
            "https://mcp.linear.example:8443/mcp"
        ));
        assert!(deny("https://mcp.linear.example:443/mcp", u));
        assert!(deny(
            "https://*.example/*",
            "https://MCP.LINEAR.EXAMPLE./mcp"
        ));
        // No port in the pattern: the scheme's own only.
        assert!(!deny(
            "https://mcp.linear.example/*",
            "https://mcp.linear.example:8443/mcp"
        ));
        // Another scheme, another host: no.
        assert!(!deny("http://mcp.linear.example/*", u));
        assert!(!deny("https://linear.example/*", u));
        // `*` stays within the host: a host named in the path isn't the host.
        assert!(!allow(
            "https://*.example.com/*",
            "https://evil.net/a.example.com/x"
        ));
        assert!(!deny(
            "https://*.example.com/*",
            "https://evil.net/a.example.com/x"
        ));
        assert!(allow("https://*.example.com/*", "https://a.example.com/x"));
        assert!(!allow(
            "https://*.example.com/*",
            "https://example.com.evil.net/x"
        ));
        // A pattern with no path matches any path, on either list; a path is matched with `*`,
        // case-sensitively.
        for f in [Fit::Allow, Fit::Deny] {
            assert!(url_pattern_matches("https://mcp.linear.example", u, f));
            assert!(url_pattern_matches(
                "https://mcp.linear.example",
                "https://mcp.linear.example/",
                f
            ));
            assert!(!url_pattern_matches("https://mcp.linear.example/MCP", u, f));
        }
        // `*` as the whole scheme: any scheme, each on its own default port for a full
        // hostname.
        assert!(allow("*://mcp.linear.example/*", u));
        assert!(allow(
            "*://mcp.linear.example/*",
            "http://mcp.linear.example/mcp"
        ));
        assert!(!allow(
            "*://mcp.linear.example/*",
            "https://mcp.linear.example:8443/mcp"
        ));
        assert!(deny(
            "*://mcp.linear.example:*/*",
            "http://mcp.linear.example:8080/mcp"
        ));
        assert!(!allow(
            "*://mcp.linear.example/*",
            "https://other.example/mcp"
        ));
        // A host with a `*` and no port: every port; a full hostname: the default one only.
        assert!(allow(
            "https://*.example.com/*",
            "https://a.example.com:8443/x"
        ));
        assert!(allow(
            "http://localhost:*/*",
            "http://localhost:3118/callback"
        ));
        assert!(!deny(
            "https://staging.example.com/*",
            "https://staging.example.com:8443/api"
        ));
        assert!(deny(
            "https://staging.example.com:*/*",
            "https://staging.example.com:8443/api"
        ));
        assert!(allow(
            "https://mcp.linear.example/mcp",
            "https://mcp.linear.example/mcp/"
        ));
        assert!(!allow(
            "https://mcp.linear.example/mcp",
            "https://mcp.linear.example/mcp/x"
        ));
        assert!(!allow(
            "https://mcp.linear.example/mcp",
            "https://mcp.linear.example/mcp?k=1"
        ));
        assert!(deny(
            "https://mcp.linear.example/mcp",
            "https://mcp.linear.example/mcp?k=1"
        ));
        // What can't be read is denied, never allowed.
        assert!(deny("https://[::1/x", u) && !allow("https://[::1/x", u));
        assert!(deny("*linear*", u) && !allow("*linear*", u));
    }

    #[test]
    fn policy_refusals_by_url_and_name() {
        let m = |settings: Value| Managed {
            settings,
            exclusive: false,
            touching: Vec::new(),
        };
        let u = "https://mcp.linear.example/mcp";
        for pattern in [
            "https://mcp.linear.example",
            "https://MCP.LINEAR.EXAMPLE/*",
            "https://mcp.linear.example:*",
        ] {
            let p = m(json!({"deniedMcpServers": [{"serverUrl": pattern}]}));
            assert!(policy_refuses(&p, &[], "linear", u).is_some(), "{pattern}");
        }
        let p = m(json!({"allowedMcpServers": [{"serverUrl": "https://*.example.com/*"}]}));
        assert!(policy_refuses(&p, &[], "x", "https://evil.net/a.example.com/x").is_some());
        assert!(policy_refuses(&p, &[], "x", "https://a.example.com/x").is_none());
        // With serverUrl entries, serverName doesn't let linear in at a URL not listed.
        let p = m(json!({"allowedMcpServers": [
            {"serverUrl": "https://allowed.example/*"},
            {"serverName": "linear"},
        ]}));
        assert!(policy_refuses(&p, &[], "linear", u).is_some());
        assert!(policy_refuses(&p, &[], "other", "https://allowed.example/mcp").is_none());
        // The serverUrl entries may come from another file than the name.
        let user = json!({"allowedMcpServers": [{"serverName": "linear"}]});
        let p = m(json!({"allowedMcpServers": [{"serverUrl": "https://allowed.example/*"}]}));
        assert!(policy_refuses(&p, &[&user], "linear", u).is_some());
        // Names only: the name lets it in.
        let p = m(json!({"allowedMcpServers": [{"serverName": "linear"}]}));
        assert!(policy_refuses(&p, &[], "linear", u).is_none());
        // A denied name, whatever its URL.
        let p = m(json!({"deniedMcpServers": [{"serverName": "linear"}]}));
        assert!(policy_refuses(&p, &[], "linear", u).is_some());
    }

    #[test]
    fn any_admin_policy_on_mcp_or_plugins_makes_all_sign_nothing_in() {
        let d = tempfile::tempdir().unwrap();
        let src = PolicySources {
            dir: d.path().join("ClaudeCode"),
            plists: vec![d.path().join("prefs/com.anthropic.claudecode.plist")],
            remote: Some(d.path().join("profile/remote-settings.json")),
        };
        // None: nothing in the way.
        let m = Managed::read(&src);
        assert!(m.touching.is_empty() && !m.exclusive, "{m:?}");
        // Settings that say nothing of MCP servers or plugins: still nothing.
        write(
            &src.dir.join("managed-settings.json"),
            json!({"permissions": {"deny": ["Bash(rm:*)"]}}),
        );
        assert!(Managed::read(&src).touching.is_empty());
        let l = laptop();
        let key = key_of(&l);
        let refused = |m: &Managed| {
            let s = Sources {
                managed: m,
                ..sources(&l, &key, &[], None)
            };
            let (t, _) = targets(&s);
            let on = [brokered(
                "wiki",
                None,
                "https://wiki.example/mcp",
                "needs_login",
            )];
            plan_everything(&s, &t, &on, &[]).unwrap_err().to_string()
        };
        // Each source, each key: a drop-in, the server-managed settings (wrapped too), a
        // managed-mcp.json, one that can't be read.
        let cases: Vec<(PathBuf, String)> = vec![
            (
                src.dir.join("managed-settings.d/10-mcp.json"),
                json!({"enabledPlugins": {"x@y": false}}).to_string(),
            ),
            (
                src.dir.join("managed-settings.json"),
                json!({"strictPluginOnlyCustomization": true}).to_string(),
            ),
            (
                src.remote.clone().unwrap(),
                json!({"settings": {"allowManagedMcpServersOnly": true}}).to_string(),
            ),
            (src.dir.join("managed-mcp.json"), "{}".into()),
            (
                src.dir.join("managed-settings.d/40-helper.json"),
                json!({"policyHelper": {"command": "/usr/local/bin/policy"}}).to_string(),
            ),
            (
                src.dir.join("managed-settings.d/50-markets.json"),
                json!({"strictKnownMarketplaces": []}).to_string(),
            ),
            (
                src.dir.join("managed-settings.d/20-broken.json"),
                "{".into(),
            ),
        ];
        for (file, body) in cases {
            let before = std::fs::read(&file).ok();
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, &body).unwrap();
            let m = Managed::read(&src);
            assert_eq!(m.touching.len(), 1, "{file:?}: {m:?}");
            let e = refused(&m);
            assert!(
                e.contains("organisation's policy") && e.contains("login NAME"),
                "{e}"
            );
            match before {
                Some(b) => std::fs::write(&file, b).unwrap(),
                None => std::fs::remove_file(&file).unwrap(),
            }
        }
        // Drop-ins are merged into the settings login NAME checks.
        write(
            &src.dir.join("managed-settings.d/30-deny.json"),
            json!({"deniedMcpServers": [{"serverName": "linear"}]}),
        );
        let m = Managed::read(&src);
        assert!(policy_refuses(&m, &[], "linear", "https://mcp.linear.example/mcp").is_some());
        std::fs::remove_file(src.dir.join("managed-settings.d/30-deny.json")).unwrap();
        // Managed preferences that can't be read (not a plist, or no plutil): touching.
        std::fs::create_dir_all(src.plists[0].parent().unwrap()).unwrap();
        std::fs::write(&src.plists[0], "not a plist").unwrap();
        let m = Managed::read(&src);
        assert!(
            m.touching.iter().any(|t| t.contains("managed preferences")),
            "{m:?}"
        );
        std::fs::remove_file(&src.plists[0]).unwrap();
        assert!(Managed::read(&src).touching.is_empty());
        // A managed-settings.d that can't be listed (here: not a folder): touching.
        let dropins = src.dir.join("managed-settings.d");
        std::fs::remove_dir_all(&dropins).unwrap();
        std::fs::write(&dropins, "").unwrap();
        let m = Managed::read(&src);
        assert_eq!(m.touching, vec!["managed-settings.d (can't be read)"]);
        std::fs::remove_file(&dropins).unwrap();
        // A folder with no permission to look in: every source there can't be told apart from
        // one that isn't there, so each counts (unless this runs as root, which reads anyway).
        use std::os::unix::fs::PermissionsExt;
        let lock = |mode: u32| {
            std::fs::set_permissions(&src.dir, std::fs::Permissions::from_mode(mode)).unwrap()
        };
        lock(0o000);
        let blocked = src.dir.join("managed-settings.json").try_exists().is_err();
        let m = Managed::read(&src);
        lock(0o755);
        if blocked {
            for what in [
                "managed-settings.json",
                "managed-settings.d",
                "managed-mcp.json",
            ] {
                assert!(
                    m.touching
                        .iter()
                        .any(|t| t.starts_with(what) && t.contains("can't be read")),
                    "{what}: {m:?}"
                );
            }
        }
    }

    #[test]
    fn a_turned_off_server_never_hides_a_usable_one_and_login_says_so() {
        let l = laptop();
        let key = key_of(&l);
        // The worktree has its own local-scope sentry, turned off there with /mcp: app-a's
        // approved .mcp.json one is still the one used.
        let mut json = l.json.clone();
        let wt = l.app_a.with_file_name("app-a-wt");
        json["projects"][wt.to_string_lossy().as_ref()] = json!({
            "disabledMcpServers": ["sentry"],
            "mcpServers": {"sentry": {"type": "http", "url": "https://mcp.sentry.example/off"}},
        });
        let (t, _) = targets(&Sources {
            claude_json: &json,
            ..sources(&l, &key, &[], None)
        });
        let s = find(&t, "sentry", Some(A));
        assert_eq!(
            (s.tier.clone(), s.url.as_str(), s.off.clone()),
            (Tier::Project, "https://mcp.sentry.example/org-a", None)
        );
        // login NAME on one Claude Code doesn't use: resolved with the reason, so it asks.
        let r = resolve("pending", &Flags::default(), Some(A), &[], &t).unwrap();
        assert!(r.off.as_deref().unwrap().contains("not approved"), "{r:?}");
        let r = resolve("sentry", &Flags::default(), Some(A), &[], &t).unwrap();
        assert_eq!(r.off, None);
    }

    #[test]
    fn all_says_nothing_about_folders_it_doesnt_read() {
        let l = laptop();
        let none = |_: &Path| None;
        let only_b = [B.to_owned()];
        let (_, notes) = targets(&sources(&l, &none, &[], Some(&only_b)));
        assert!(
            notes.iter().all(|n| !n.why.contains("can't key")),
            "{notes:?}"
        );
        let (_, notes) = targets(&sources(&l, &none, &[], None));
        assert!(notes.iter().any(|n| n.why.contains("can't key")));
    }

    #[test]
    fn all_reads_only_tracked_repos_and_local_scope_wins_in_every_checkout() {
        let l = laptop();
        let key = key_of(&l);
        let only_b = [B.to_owned()];
        let (t, _) = targets(&sources(&l, &key, &[], Some(&only_b)));
        assert!(t.iter().all(|x| x.repo.as_deref() != Some(A)), "{t:?}");
        assert!(t.iter().any(|x| x.repo.as_deref() == Some(B)));
        // A local-scope sentry in the worktree outranks app-a's .mcp.json one, whatever order
        // the checkouts come in.
        let mut json = l.json.clone();
        let wt = l.app_a.with_file_name("app-a-wt");
        json["projects"][wt.to_string_lossy().as_ref()]["mcpServers"] =
            json!({"sentry": {"type": "http", "url": "https://mcp.sentry.example/org-a-local"}});
        let (t, _) = targets(&Sources {
            claude_json: &json,
            ..sources(&l, &key, &[], None)
        });
        let s = find(&t, "sentry", Some(A));
        assert_eq!(
            (s.tier.clone(), s.url.as_str()),
            (Tier::Local, "https://mcp.sentry.example/org-a-local")
        );
    }

    #[test]
    fn inside_a_repo_its_own_server_is_meant() {
        let l = laptop();
        let key = key_of(&l);
        let (t, _) = targets(&sources(&l, &key, &[], None));
        let r = resolve("sentry", &Flags::default(), Some(B), &[], &t).unwrap();
        assert_eq!(r.repo.as_deref(), Some(B));
        assert_eq!(r.url, "https://mcp.sentry.example/org-b");
        assert_eq!(
            r.label("sentry"),
            format!("sentry (project .mcp.json, repo {B})")
        );
        // --repo picks the other one from anywhere.
        let f = Flags {
            repo: Some(A.into()),
            ..Flags::default()
        };
        let r = resolve("sentry", &f, Some(B), &[], &t).unwrap();
        assert_eq!(r.url, "https://mcp.sentry.example/org-a");
        // Outside a repo that defines it, a user-scope name is meant; sentry is nowhere then.
        let r = resolve("linear", &Flags::default(), Some(B), &[], &t).unwrap();
        assert_eq!((r.repo, r.tier), (None, Some(Tier::User)));
        let e = resolve("sentry", &Flags::default(), None, &[], &t).unwrap_err();
        assert!(e.to_string().contains("--repo"), "{e}");
        // A repo-bound name the broker has for this repo counts too.
        let on_broker = [brokered(
            "wiki",
            Some(B),
            "https://wiki.example/mcp",
            "needs_login",
        )];
        let r = resolve("wiki", &Flags::default(), Some(B), &on_broker, &t).unwrap();
        assert_eq!(
            (r.repo.as_deref(), r.url.as_str()),
            (Some(B), "https://wiki.example/mcp")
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
            user_settings: &Value::Null,
            repos: None,
            managed: &NO_POLICY,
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
            repo: Some(A.into()),
            path: None,
            client_id: None,
            callback_port: None,
            off: None,
        };
        assert_eq!(plan_all(&t, &[], &[]), Plan::SignIn);
        // Another repo's sentry, or a broken unbound one, is another sign-in.
        let other = [
            brokered("sentry", Some(B), &t.url, "ok"),
            brokered("sentry", None, &t.url, "needs_login"),
        ];
        assert_eq!(plan_all(&t, &other, &[]), Plan::SignIn);
        // A working sign-in for every repo at the same URL is another account: the repo's
        // own is still signed in.
        let every = [brokered("sentry", None, &t.url, "ok")];
        assert_eq!(plan_all(&t, &every, &[]), Plan::SignIn);
        let ok = [brokered("sentry", Some(A), &t.url, "ok")];
        assert!(matches!(plan_all(&t, &ok, &[]), Plan::Skip(w) if w.contains("working")));
        let lost = [brokered("sentry", Some(A), &t.url, "needs_login")];
        assert_eq!(plan_all(&t, &lost, &[]), Plan::SignIn);
        let moved = [brokered(
            "sentry",
            Some(A),
            "https://elsewhere.example/mcp",
            "ok",
        )];
        assert!(matches!(plan_all(&t, &moved, &[]), Plan::Skip(w) if w.contains("another URL")));
        assert!(matches!(
            plan_all(&t, &[], &["sentry".into()]),
            Plan::Skip(_)
        ));
        let off = Target {
            off: Some("its plugin is installed but not turned on".into()),
            ..t.clone()
        };
        assert!(matches!(plan_all(&off, &[], &[]), Plan::Skip(w) if w.contains("not turned on")));
    }

    #[test]
    fn all_also_signs_in_broken_names_only_the_broker_has() {
        let on = [
            brokered("wiki", None, "https://wiki.example/mcp", "needs_login"),
            brokered("docs", Some(B), "https://docs.example/mcp", "error"),
            brokered("fine", None, "https://fine.example/mcp", "ok"),
            brokered("mine", None, "https://mine.example/mcp", "needs_login"),
        ];
        let l = laptop();
        let key = key_of(&l);
        let s = sources(&l, &key, &[], None);
        let (todo, left) = plan_everything(&s, &[], &on, &["mine".into()]).unwrap();
        let got: Vec<(String, Option<String>, Tier)> = todo
            .iter()
            .map(|t| (t.name.clone(), t.repo.clone(), t.tier.clone()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("wiki".into(), None, Tier::Broker),
                ("docs".into(), Some(B.into()), Tier::Broker),
            ]
        );
        assert!(left.iter().any(|(l, _)| l.starts_with("mine")));
        // resolve signs such a name in at the broker's URL, for its repo.
        let r = resolve(
            "docs",
            &Flags {
                repo: Some(B.into()),
                ..Flags::default()
            },
            None,
            &on,
            &todo,
        )
        .unwrap();
        assert_eq!(
            (r.url.as_str(), r.repo.as_deref()),
            ("https://docs.example/mcp", Some(B))
        );
    }

    #[test]
    fn broker_only_names_go_through_the_same_checks() {
        let l = laptop();
        let key = key_of(&l);
        let mut json = l.json.clone();
        json["projects"][l.app_b.to_string_lossy().as_ref()]["disabledMcpServers"] =
            json!(["off-b"]);
        write(
            &l.app_b.join(".claude/settings.json"),
            json!({"disabledMcpjsonServers": ["rejected", "gone"]}),
        );
        let user = json!({"deniedMcpServers": [{"serverUrl": "https://denied.example"}]});
        let s = Sources {
            claude_json: &json,
            user_settings: &user,
            ..sources(&l, &key, &[], None)
        };
        let (t, _) = targets(&s);
        let on = [
            brokered("denied", None, "https://denied.example/mcp", "needs_login"),
            brokered("off-b", Some(B), "https://off.example/mcp", "error"),
            brokered("gone", Some(B), "https://gone.example/mcp", "needs_login"),
            brokered(
                "keyed",
                None,
                "https://k.example/mcp?key=placeholder",
                "needs_login",
            ),
            brokered("mine", None, "https://mine.example/mcp", "needs_login"),
            // Another repo's: nothing there turns these off.
            brokered("off-b", Some(A), "https://off.example/mcp", "error"),
            brokered("wiki", Some(A), "https://wiki.example/mcp", "needs_login"),
        ];
        let (todo, left) = plan_everything(&s, &t, &on, &["mine".into()]).unwrap();
        let got: Vec<(String, Option<String>)> = todo
            .iter()
            .filter(|t| t.tier == Tier::Broker)
            .map(|t| (t.name.clone(), t.repo.clone()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("off-b".into(), Some(A.into())),
                ("wiki".into(), Some(A.into()))
            ]
        );
        let why = |name: &str| {
            left.iter()
                .find(|(l, _)| l.starts_with(&format!("{name} ")))
                .map(|(_, w)| w.clone())
                .unwrap_or_else(|| panic!("{name} in {left:?}"))
        };
        assert!(why("denied").contains("deniedMcpServers"));
        assert!(why("off-b").contains("turned off"));
        assert!(why("gone").contains("disabledMcpjsonServers"));
        assert!(why("keyed").contains("query"));
        assert!(why("mine").contains("skip"));
        assert!(!format!("{left:?}").contains("placeholder"));
    }

    #[test]
    fn a_url_with_a_key_is_never_printed_nor_signed_in_by_all() {
        assert_eq!(
            shown("https://user:pw@k.example/mcp?key=placeholder#frag"),
            "https://k.example/mcp?…"
        );
        assert_eq!(shown("https://k.example/mcp"), "https://k.example/mcp");
        assert!(keyed_url("https://k.example/mcp?key=placeholder"));
        assert!(keyed_url("https://user@k.example/mcp"));
        assert!(!keyed_url("https://k.example/mcp"));
        let t = Target {
            name: "k".into(),
            url: "https://k.example/mcp?key=placeholder".into(),
            tier: Tier::User,
            repo: None,
            path: None,
            client_id: None,
            callback_port: None,
            off: None,
        };
        assert!(matches!(plan_all(&t, &[], &[]), Plan::Skip(w) if w.contains("query")));
        // Brokered at another URL with a key: said without it.
        let on = [brokered(
            "k",
            None,
            "https://other.example/mcp?key=placeholder",
            "ok",
        )];
        let plain = Target {
            url: "https://k.example/mcp".into(),
            ..t
        };
        let Plan::Skip(w) = plan_all(&plain, &on, &[]) else {
            panic!("skipped")
        };
        assert!(
            w.contains("other.example") && !w.contains("placeholder"),
            "{w}"
        );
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
    async fn a_relay_that_fails_says_how_to_finish_by_hand() {
        let bound = bind(0).unwrap();
        let port = bound.port();
        let relay: Relay = Arc::new(|_| Box::pin(async { anyhow::bail!("connection refused") }));
        let wait = tokio::spawn(catch(bound, "st".into(), relay, Duration::from_secs(10)));
        let (status, body) = hit(port, "?code=c&state=st").await;
        assert_eq!(status, 502);
        assert!(body.contains("pooltime agent mcp finish"), "{body}");
        let e = format!("{:#}", wait.await.unwrap().unwrap_err());
        assert!(
            e.contains("pooltime agent mcp finish") && e.contains("connection refused"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn localhost_lands_on_either_loopback_address() {
        let bound = bind(0).unwrap();
        let port = bound.port();
        let v6 = std::net::TcpStream::connect(("::1", port)).is_ok();
        let relay: Relay = Arc::new(|_| {
            Box::pin(async {
                Ok(McpFinishAnswer {
                    outcome: "signed-in".into(),
                    ..Default::default()
                })
            })
        });
        let wait = tokio::spawn(catch(bound, "st".into(), relay, Duration::from_secs(10)));
        let host = if v6 { "[::1]" } else { "127.0.0.1" };
        let r = reqwest::get(format!("http://{host}:{port}/callback?code=c&state=st"))
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 200);
        assert!(wait.await.unwrap().is_ok());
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
