//! Moving this machine's own MCP sign-ins into the fleet server's broker
//! (`pooltime agent mcp adopt`, or every minute with `[mcp_broker] adopt = true`).
//!
//! Claude Code keeps an MCP server's OAuth sign-in in its credential store
//! ([`crate::claude_code::mcp_oauth`]). Refresh tokens rotate, so the sign-in can't be copied:
//! the laptop and the broker would sign each other out. It is moved instead:
//!
//! 1. Each signed-in HTTP server of the default profile is found in its config: a plugin's
//!    (`plugin:<plugin>:<server>`, brokered as `<server>`), the user scope's, or a repo's (local
//!    scope or `.mcp.json`, brokered bound to that repo, as `server mcp login --repo`).
//! 2. Its client id (and secret) and refresh token go to the fleet server over this machine's
//!    own authenticated channel (`POST /fleet/v1/mcp-broker/{profile}/{name}/adopt`), which
//!    refreshes once to prove them and stores them as `server mcp login` would.
//! 3. Only once the server answered does this machine stop using its copy: the name is recorded
//!    as adopted (`<fleet dir>/mcp-adopted-<profile>.json`), so this machine uses the broker for
//!    it whatever `[mcp_broker] use` says (the broker's entry replaces the server's and the
//!    upstream URL is denied, so Claude Code here never reaches it, nor refreshes, again), and the
//!    entry is taken out of Claude Code's credential store. A failure changes nothing here.
//!
//! The server answers `adopted-before` for this very sign-in handed over earlier (its answer
//! lost; the server finishes an adopt even when this machine stops waiting): this machine's copy
//! is used up and goes the same way. It answers `already` for a name it brokers and that works
//! with another sign-in (another machine's, or its own): this machine then switches to it and
//! keeps its own sign-in, unused. Nothing read from the store is ever logged or printed.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::claude_code::mcp_oauth::{self, McpCred};
use crate::fleet::proto::{McpAdoptAnswer, McpAdoptRequest, McpBrokerList, McpBrokered};
use crate::fleet::server::mcp::{check_url, is_loopback_url, same_url, valid_name};

/// A sign-in about to expire is left for this long around its expiry: Claude Code may be
/// refreshing it right now, and a refresh on both sides signs one of them out.
const REFRESH_WINDOW_MS: u64 = 5 * 60 * 1000;

/// A server this machine handed to the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdoptedName {
    pub name: String,
    /// The repo key a repo-bound one is bound to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub url: String,
    /// A repo-bound one's checkout here (where its local-scope entry goes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Where it was configured: `plugin <name>`, `user`, `local`, `project`.
    pub source: String,
    pub at_ms: u64,
}

impl AdoptedName {
    pub fn label(&self) -> String {
        match &self.repo {
            Some(r) => format!("{} (repo {r})", self.name),
            None => self.name.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct AdoptedFile {
    adopted: Vec<AdoptedName>,
}

fn adopted_file(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir.join(format!("mcp-adopted-{profile}.json"))
}

/// The names this machine handed to the broker for `profile`.
pub fn adopted(state_dir: &Path, profile: &str) -> Vec<AdoptedName> {
    std::fs::read(adopted_file(state_dir, profile))
        .ok()
        .and_then(|b| serde_json::from_slice::<AdoptedFile>(&b).ok())
        .map(|f| f.adopted)
        .unwrap_or_default()
}

fn record(state_dir: &Path, profile: &str, a: AdoptedName) -> Result<()> {
    let mut list = adopted(state_dir, profile);
    list.retain(|x| !(x.name == a.name && x.repo == a.repo));
    list.push(a);
    crate::fsutil::create_private_dir(state_dir)?;
    crate::fsutil::atomic_write(
        &adopted_file(state_dir, profile),
        &serde_json::to_vec_pretty(&AdoptedFile { adopted: list })?,
        0o600,
    )?;
    Ok(())
}

/// Whether this machine uses the broker for `name` (bound to `repo`) because it handed it over.
pub fn is_adopted(list: &[AdoptedName], name: &str, repo: Option<&str>) -> bool {
    list.iter()
        .any(|a| a.name == name && a.repo.as_deref() == repo)
}

/// Whether this machine (of `role`) uses the brokered `name` (bound to `repo`): when it uses
/// brokered servers at all, or when it handed that one over itself; never a skipped name.
pub fn used_here(
    broker: &super::mcp::BrokerConfig,
    role: crate::fleet::proto::MachineRole,
    list: &[AdoptedName],
    name: &str,
    repo: Option<&str>,
) -> bool {
    !broker.skip.iter().any(|s| s == name) && (broker.enabled(role) || is_adopted(list, name, repo))
}

/// Where a signed-in server is configured here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Plugin(String),
    User,
    /// A repo's local scope (`projects[<path>].mcpServers`).
    Local(PathBuf),
    /// A repo's `.mcp.json`.
    Project(PathBuf),
}

impl Source {
    fn describe(&self) -> String {
        match self {
            Source::Plugin(p) => format!("plugin {p}"),
            Source::User => "user".into(),
            Source::Local(_) => "local".into(),
            Source::Project(_) => "project".into(),
        }
    }

    fn path(&self) -> Option<&Path> {
        match self {
            Source::Local(p) | Source::Project(p) => Some(p),
            _ => None,
        }
    }
}

/// A sign-in that can be handed over.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// The name the broker serves it as.
    pub name: String,
    pub repo: Option<String>,
    pub url: String,
    pub source: Source,
    pub cred: McpCred,
    /// Every store key of this server (a plugin's and a user entry's sign-in of one URL): all go
    /// once it is handed over.
    pub keys: Vec<String>,
}

impl Candidate {
    pub fn label(&self) -> String {
        match &self.repo {
            Some(r) => format!("{} (repo {r})", self.name),
            None => self.name.clone(),
        }
    }
}

/// A sign-in left where it is, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub label: String,
    pub why: String,
}

/// What the planner looks at.
pub struct Scan<'a> {
    /// The profile's `.claude.json`.
    pub claude_json: &'a Value,
    /// Names this machine keeps to itself (`[mcp_broker] skip`).
    pub skip: &'a [String],
    /// Names handed over before.
    pub adopted: &'a [AdoptedName],
    /// Config sync's key for a folder (`git__host__owner__repo`).
    pub repo_key: &'a dyn Fn(&Path) -> Option<String>,
    pub now_ms: u64,
}

fn server_url(v: &Value) -> Option<&str> {
    v.get("url").and_then(Value::as_str)
}

fn is_http(v: &Value) -> bool {
    // Only remote servers sign in with OAuth; a `command` (stdio) one never has a sign-in.
    v.get("command").is_none() && server_url(v).is_some()
}

/// Which sign-ins can be handed over, and the others with the reason.
pub fn plan(creds: &[McpCred], s: &Scan<'_>) -> (Vec<Candidate>, Vec<Note>) {
    let (mut out, mut notes): (Vec<Candidate>, Vec<Note>) = (Vec::new(), Vec::new());
    let user = s
        .claude_json
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let projects = s
        .claude_json
        .get("projects")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for c in creds {
        let note = |why: &str| Note {
            label: c.server_name.clone(),
            why: why.to_owned(),
        };
        if c.server_name.is_empty() || c.server_url.is_empty() {
            continue;
        }
        if c.server_name.starts_with("claude.ai ") {
            notes.push(note("a claude.ai connector: signed in on claude.ai, not by Claude Code here; out of scope"));
            continue;
        }
        // Where it is configured.
        let (name, source) = if let Some(rest) = c.server_name.strip_prefix("plugin:") {
            match rest.split_once(':') {
                Some((plugin, server)) => (server.to_owned(), Source::Plugin(plugin.to_owned())),
                None => continue,
            }
        } else {
            let n = c.server_name.clone();
            let here = |m: &serde_json::Map<String, Value>| {
                m.get(&n)
                    .filter(|v| is_http(v))
                    .and_then(server_url)
                    .is_some_and(|u| same_url(u, &c.server_url))
            };
            if here(&user) {
                (n, Source::User)
            } else {
                let mut found = None;
                for (path, p) in &projects {
                    if p.get("mcpServers")
                        .and_then(Value::as_object)
                        .is_some_and(here)
                    {
                        found = Some(Source::Local(PathBuf::from(path)));
                        break;
                    }
                }
                if found.is_none() {
                    for path in projects.keys() {
                        let Ok(b) = std::fs::read(Path::new(path).join(".mcp.json")) else {
                            continue;
                        };
                        let Ok(v) = serde_json::from_slice::<Value>(&b) else {
                            continue;
                        };
                        if v.get("mcpServers")
                            .and_then(Value::as_object)
                            .is_some_and(here)
                        {
                            found = Some(Source::Project(PathBuf::from(path)));
                            break;
                        }
                    }
                }
                match found {
                    Some(src) => (n, src),
                    None => {
                        // Handed over before and its config already points at the broker: the
                        // entry came back (Claude Code wrote an older copy of its store).
                        match s
                            .adopted
                            .iter()
                            .find(|a| a.name == n && same_url(&a.url, &c.server_url))
                        {
                            Some(a) => (
                                n,
                                match &a.path {
                                    Some(p) => Source::Local(PathBuf::from(p)),
                                    None => Source::User,
                                },
                            ),
                            None => {
                                notes.push(note("not configured here any more: left alone"));
                                continue;
                            }
                        }
                    }
                }
            }
        };
        // A plugin's server brokered under a name the user scope uses for another server:
        // the broker's entry would hide that one.
        if matches!(source, Source::Plugin(_)) {
            if let Some(u) = user
                .get(&name)
                .filter(|v| !super::mcp::is_broker_entry(v))
                .map(|v| server_url(v).unwrap_or(""))
            {
                if !same_url(u, &c.server_url) {
                    notes.push(Note {
                        label: name.clone(),
                        why: "a user-scope server of the same name is another server: kept here"
                            .into(),
                    });
                    continue;
                }
            }
        }
        let label = |repo: &Option<String>| match repo {
            Some(r) => format!("{name} (repo {r})"),
            None => name.clone(),
        };
        let repo = match source.path() {
            Some(p) => match (s.repo_key)(p) {
                Some(k) => Some(k),
                None => {
                    notes.push(Note {
                        label: name.clone(),
                        why: format!(
                            "configured for {}, which config sync can't key (no git origin there?): kept here",
                            p.display()
                        ),
                    });
                    continue;
                }
            },
            None => None,
        };
        let keep = |why: String| Note {
            label: label(&repo),
            why,
        };
        if is_adopted(s.adopted, &name, repo.as_deref()) {
            notes.push(keep(
                "moved to the broker earlier: used here through it (a sign-in left here is not used)"
                    .into(),
            ));
            continue;
        }
        if !valid_name(&name) {
            notes.push(keep(
                "its name can't be brokered (letters, digits, '-', '_' and '.' only): kept here"
                    .into(),
            ));
            continue;
        }
        if s.skip.contains(&name) {
            notes.push(keep("kept here (pooltime agent mcp use --skip)".into()));
            continue;
        }
        match check_url(&c.server_url) {
            Ok(u) if is_loopback_url(&u) => {
                notes.push(keep(
                    "on this machine: the fleet server can't reach it, kept here".into(),
                ));
                continue;
            }
            Ok(_) if super::mcp::deny_url(&c.server_url).is_some() => {}
            _ => {
                notes.push(keep("its URL can't be brokered: kept here".into()));
                continue;
            }
        }
        if c.client_id.is_none() {
            notes.push(keep("not signed in here".into()));
            continue;
        }
        if c.refresh_token.is_none() {
            notes.push(keep(format!(
                "no refresh token (its server gave none), so it can't be moved: kept here; sign the fleet server in to it instead (pooltime server mcp login {name} --url {})",
                c.server_url
            )));
            continue;
        }
        if c.expires_ms != 0
            && c.expires_ms + 2 * 60 * 1000 > s.now_ms
            && c.expires_ms < s.now_ms + REFRESH_WINDOW_MS
        {
            notes.push(keep(
                "its access token is about to be refreshed by Claude Code: tried again on the next pass".into(),
            ));
            continue;
        }
        // One server, two sign-ins (a plugin's and a user entry's): handed over once.
        if let Some(o) = out.iter_mut().find(|o| o.name == name && o.repo == repo) {
            if same_url(&o.url, &c.server_url) {
                o.keys.push(c.key.clone());
                if c.expires_ms > o.cred.expires_ms {
                    o.cred = c.clone();
                }
            } else {
                notes.push(keep(format!(
                    "another server is signed in under the same name ({}): kept here",
                    o.url
                )));
            }
            continue;
        }
        out.push(Candidate {
            name,
            repo,
            url: c.server_url.clone(),
            source,
            cred: c.clone(),
            keys: vec![c.key.clone()],
        });
    }
    (out, notes)
}

/// What a pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Handed over now (`adopted`), or switched to the broker's working sign-in (`already`).
    pub moved: Vec<(String, String)>,
    /// Left here, with why (no refresh token, skipped, out of scope…).
    pub kept: Vec<Note>,
    /// Tried and refused or failed: nothing changed here.
    pub failed: Vec<Note>,
    /// Why nothing could be done at all.
    pub blocked: Option<String>,
}

/// Hand over the sign-ins of `profile` (config dir `config_dir`, `.claude.json` at
/// `claude_json`), only those named in `only` when given. `dry_run`: plan only.
pub struct Pass<'a> {
    pub cfg: &'a super::AgentConfig,
    pub state_dir: &'a Path,
    pub profile: &'a str,
    pub config_dir: &'a Path,
    pub claude_json: &'a Path,
    pub home: &'a Path,
    pub only: &'a [String],
    pub dry_run: bool,
    /// Claude Code's credential stores for a config dir and home
    /// ([`mcp_oauth::stores`]; tests give files only).
    pub stores: fn(&Path, &Path) -> Vec<Box<dyn mcp_oauth::Store>>,
    /// The HTTP client to the fleet server (default: the agent's own, as it trusts it).
    pub client: Option<reqwest::Client>,
    /// The Claude Code processes using the profile ([`claude_processes`]; tests give none).
    pub sessions: fn(&Path, &Path) -> Vec<String>,
}

/// Profiles whose sign-ins are never read or moved: a work profile's belong to another account.
fn refused_profile(profile: &str, config_dir: &Path) -> bool {
    profile == "claude-work"
        || config_dir
            .file_name()
            .is_some_and(|n| n.to_string_lossy() == ".claude-work")
}

/// Whether one process line (`ps` arguments, then on macOS the environment) is a Claude Code
/// process of the profile in `dir`: its daemon or a session host under the profile's socket
/// folder (`cc-daemon-<uid>/<hash>/`, the hash of the Keychain item's suffix), the profile's
/// `daemon.json`, or `CLAUDE_CONFIG_DIR` naming it (none at all: `~/.claude`). A viewer
/// (`claude attach`) holds no sign-in and doesn't count. Claude Code run by Node (`node
/// …/claude`, or the npm package's `cli.js`) counts as itself.
pub fn process_of_profile(line: &str, dir: &Path, home: &Path) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    let is_claude = |w: &str| {
        Path::new(w).file_name().is_some_and(|n| n == "claude")
            || w.contains("/claude/versions/")
            || w.contains("ClaudeCode.app/")
    };
    let Some(prog) = words.first() else {
        return false;
    };
    let node = Path::new(prog)
        .file_name()
        .is_some_and(|n| n == "node" || n == "bun");
    // The word Claude Code's own arguments follow.
    let at = if is_claude(prog) {
        0
    } else if node
        && words
            .get(1)
            .is_some_and(|w| is_claude(w) || (w.contains("claude-code") && w.ends_with("cli.js")))
    {
        1
    } else {
        return false;
    };
    if words.get(at + 1) == Some(&"attach") {
        return false;
    }
    let d = dir.to_string_lossy();
    let d = d.trim_end_matches('/');
    let hash = &crate::fleet::sync::sha256_hex(d.as_bytes())[..8];
    if words
        .iter()
        .any(|w| w.contains("/cc-daemon-") && w.contains(&format!("/{hash}/")))
    {
        return true;
    }
    if words.iter().any(|w| *w == format!("{d}/daemon.json")) {
        return true;
    }
    let env = words
        .iter()
        .find_map(|w| w.strip_prefix("CLAUDE_CONFIG_DIR="));
    match env {
        Some(v) => {
            v.trim_end_matches('/') == d
                || std::fs::canonicalize(v)
                    .ok()
                    .zip(std::fs::canonicalize(dir).ok())
                    .is_some_and(|(a, b)| a == b)
        }
        None => {
            dir == home.join(".claude")
                && !words.iter().any(|w| w.contains("/cc-daemon-"))
                && !words.iter().any(|w| w.ends_with("/daemon.json"))
        }
    }
}

/// The Claude Code processes of this user using the profile in `config_dir` (`pid: program`):
/// a running session may refresh a sign-in while it moves. `ps` failing counts as one running
/// (nothing is known, so nothing moves).
pub fn claude_processes(config_dir: &Path, home: &Path) -> Vec<String> {
    let me = std::process::id().to_string();
    // macOS: `-E` adds each process's environment after its arguments.
    let args: &[&str] = if cfg!(target_os = "macos") {
        &["-E", "-ww", "-x", "-o", "pid=,command="]
    } else {
        &["-ww", "-x", "-o", "pid=,args="]
    };
    let out = match std::process::Command::new("ps")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return vec!["unknown (ps couldn't list processes)".into()],
    };
    let mut found = Vec::new();
    for l in String::from_utf8_lossy(&out.stdout).lines() {
        let l = l.trim_start();
        let Some((pid, rest)) = l.split_once(' ') else {
            continue;
        };
        if pid == me {
            continue;
        }
        let mut line = rest.to_owned();
        if !cfg!(target_os = "macos") {
            if let Ok(env) = std::fs::read(format!("/proc/{pid}/environ")) {
                for v in env.split(|b| *b == 0) {
                    line.push(' ');
                    line.push_str(&String::from_utf8_lossy(v));
                }
            }
        }
        if process_of_profile(&line, config_dir, home) {
            let prog = rest.split_whitespace().next().unwrap_or("");
            let prog = Path::new(prog)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            found.push(format!("{pid} ({prog})"));
        }
    }
    found
}

/// The server's `{"error": …}`, or the status.
async fn error_of(r: reqwest::Response) -> String {
    let status = r.status();
    let b = r.bytes().await.unwrap_or_default();
    serde_json::from_slice::<Value>(&b)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| format!("HTTP {status}"))
}

async fn json_of<T: serde::de::DeserializeOwned>(r: reqwest::Response) -> Result<T> {
    Ok(serde_json::from_slice(&r.bytes().await?)?)
}

fn http(cfg: &super::AgentConfig) -> Result<reqwest::Client> {
    crate::fleet::tls::client_for(cfg.trust, &cfg.cert)
}

fn req(
    http: &reqwest::Client,
    cfg: &super::AgentConfig,
    method: reqwest::Method,
    path: &str,
) -> reqwest::RequestBuilder {
    use crate::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
    http.request(
        method,
        format!("{}{path}", cfg.server.trim_end_matches('/')),
    )
    .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
    .bearer_auth(&cfg.token)
    .timeout(std::time::Duration::from_secs(90))
}

/// One pass: plan, then hand each sign-in over and switch this machine to the broker for it.
pub async fn run(p: &Pass<'_>) -> Report {
    let mut report = Report::default();
    if refused_profile(p.profile, p.config_dir) {
        report.blocked = Some(format!(
            "{}: a work profile's sign-ins are never read or moved",
            p.profile
        ));
        return report;
    }
    if p.cfg.trust.is_pinned() {
        report.blocked = Some("the fleet server is pinned, not at a public https URL, so Claude Code here couldn't reach the broker: nothing moved (pooltime server join-url URL --trust system, then join again)".into());
        return report;
    }
    let (config_dir, home, cj, state_dir, profile) = (
        p.config_dir.to_path_buf(),
        p.home.to_path_buf(),
        p.claude_json.to_path_buf(),
        p.state_dir.to_path_buf(),
        p.profile.to_owned(),
    );
    let (skip, roots) = (p.cfg.mcp_broker.skip.clone(), p.cfg.sync_folders().1);
    let stores_of = p.stores;
    let planned = tokio::task::spawn_blocking(move || {
        let stores = stores_of(&config_dir, &home);
        let (creds, errors) = mcp_oauth::read_all(&stores);
        let json = match std::fs::read(&cj) {
            Ok(b) => serde_json::from_slice::<Value>(&b).ok(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Value::Null),
            Err(_) => None,
        };
        let Some(json) = json else {
            return Err(format!("{} couldn't be read: nothing moved this pass", cj.display()));
        };
        let adopted = adopted(&state_dir, &profile);
        let key = |d: &Path| super::sync::repo_key(d, &roots);
        let (c, mut notes) = plan(
            &creds,
            &Scan {
                claude_json: &json,
                skip: &skip,
                adopted: &adopted,
                repo_key: &key,
                now_ms: crate::util::now_ms(),
            },
        );
        for n in mcp_oauth::claude_ai_connectors(&json) {
            notes.push(Note {
                label: n,
                why: "a claude.ai connector: signed in on claude.ai, not by Claude Code here; out of scope".into(),
            });
        }
        Ok((c, notes, errors))
    })
    .await;
    let (cands, notes, errors) = match planned {
        Ok(Ok(x)) => x,
        Ok(Err(why)) => {
            report.blocked = Some(why);
            return report;
        }
        Err(e) => {
            report.blocked = Some(e.to_string());
            return report;
        }
    };
    let wanted = |label: &str, name: &str| {
        p.only.is_empty() || p.only.iter().any(|o| o == name || o == label)
    };
    report.kept = notes
        .into_iter()
        .filter(|n| wanted(&n.label, n.label.split(' ').next().unwrap_or("")))
        .collect();
    for e in errors {
        report.kept.push(Note {
            label: "credential store".into(),
            why: e,
        });
    }
    let cands: Vec<Candidate> = cands
        .into_iter()
        .filter(|c| wanted(&c.label(), &c.name))
        .collect();
    // A session still running may refresh a sign-in while it moves; providers that catch a
    // reused refresh token then sign out both copies. Wait until none runs.
    if !cands.is_empty() {
        let running = (p.sessions)(p.config_dir, p.home);
        if !running.is_empty() {
            let why = format!(
                "{} Claude Code process(es) use this profile ({}): one may refresh a sign-in while \
                 it moves. Quit them (and `claude daemon stop`), then run this again{}",
                running.len(),
                running.join(", "),
                if p.dry_run { "" } else { "; nothing moved" }
            );
            if !p.dry_run {
                report.blocked = Some(why);
                return report;
            }
            report.kept.push(Note {
                label: "sessions".into(),
                why,
            });
        }
    }
    if p.dry_run || cands.is_empty() {
        report.moved = cands
            .iter()
            .map(|c| (c.label(), "would be moved".to_owned()))
            .collect();
        return report;
    }
    let http = match p.client.clone().map_or_else(|| http(p.cfg), Ok) {
        Ok(h) => h,
        Err(e) => {
            report.blocked = Some(format!("{e:#}"));
            return report;
        }
    };
    let list: Vec<McpBrokered> = match req(
        &http,
        p.cfg,
        reqwest::Method::GET,
        &format!(
            "/fleet/v1/mcp-broker?profile={}&repos=1",
            crate::fleet::server::mcp::form_value(p.profile)
        ),
    )
    .send()
    .await
    {
        Ok(r) if r.status().is_success() => match json_of::<McpBrokerList>(r).await {
            Ok(l) => l.servers,
            Err(e) => {
                report.blocked = Some(format!("the fleet server's broker list: {e}"));
                return report;
            }
        },
        Ok(r) => {
            report.blocked = Some(format!("the fleet server said: {}", error_of(r).await));
            return report;
        }
        Err(e) => {
            report.blocked = Some(format!("reaching the fleet server: {e}"));
            return report;
        }
    };
    for c in cands {
        let brokered = list
            .iter()
            .find(|b| b.profile == p.profile && b.name == c.name && b.repo == c.repo);
        let outcome = match brokered {
            Some(b) if !same_url(&b.url, &c.url) => {
                report.kept.push(Note {
                    label: c.label(),
                    why: format!(
                        "the broker has this name at another URL ({}): kept here",
                        b.url
                    ),
                });
                continue;
            }
            // Brokered and working, and not from here: no need to send anything. One this
            // machine handed over (an answer lost) is asked about, so its used-up copy goes.
            Some(b) if b.status == "ok" && b.adopted_from.as_deref() != Some(&p.cfg.machine) => {
                "already".to_owned()
            }
            _ => match hand_over(&http, p, &c).await {
                Ok(o) => o,
                Err(why) => {
                    report.failed.push(Note {
                        label: c.label(),
                        why,
                    });
                    continue;
                }
            },
        };
        // Only a sign-in the broker took from here is used up: anything else (the broker's own,
        // another machine's) leaves this machine's sign-in where it is, unused once the broker's
        // entry and the deny are in.
        match switch(p, &c, used_up(&outcome)).await {
            Ok(()) => report.moved.push((c.label(), outcome)),
            Err(why) => report.failed.push(Note {
                label: c.label(),
                why,
            }),
        }
    }
    report
}

/// Whether the server's answer means it used this machine's sign-in up (it holds its successor).
fn used_up(outcome: &str) -> bool {
    matches!(outcome, "adopted" | "adopted-before")
}

/// How long the machine waits for the answer to an adopt: longer than the server ever takes.
const ADOPT_ANSWER_WAIT: std::time::Duration =
    std::time::Duration::from_secs(crate::fleet::server::mcp::ADOPT_WORST_CASE.as_secs() + 60);

async fn hand_over(
    http: &reqwest::Client,
    p: &Pass<'_>,
    c: &Candidate,
) -> std::result::Result<String, String> {
    match send_adopt(http, p, c).await {
        Sent::Answer(r) => r,
        Sent::Unreachable(e) => Err(format!(
            "couldn't reach the fleet server ({e}); nothing changed here"
        )),
        // Sent, but no answer: the server may have taken it (it finishes an adopt whatever the
        // machine does). The same hand-over again is answered from the token's hash:
        // `adopted-before` if it took this sign-in, else as if it were new.
        Sent::NoAnswer(e) => match send_adopt(http, p, c).await {
            Sent::Answer(r) => r,
            Sent::Unreachable(_) | Sent::NoAnswer(_) => Err(format!(
                "no answer from the fleet server ({e}): it may have moved the sign-in; run this \
                 again (nothing was changed here)"
            )),
        },
    }
}

enum Sent {
    Answer(std::result::Result<String, String>),
    /// Nothing reached the server.
    Unreachable(reqwest::Error),
    /// Sent, no answer.
    NoAnswer(reqwest::Error),
}

async fn send_adopt(http: &reqwest::Client, p: &Pass<'_>, c: &Candidate) -> Sent {
    let body = McpAdoptRequest {
        url: c.url.clone(),
        repo: c.repo.clone(),
        client_id: c.cred.client_id.clone().unwrap_or_default(),
        client_secret: c.cred.client_secret.clone(),
        refresh_token: c.cred.refresh_token.clone().unwrap_or_default(),
        scope: c.cred.scope.clone(),
        issuer: c.cred.issuer.clone(),
    };
    let path = format!(
        "/fleet/v1/mcp-broker/{}/{}/adopt",
        crate::fleet::server::mcp::form_value(p.profile),
        crate::fleet::server::mcp::form_value(&c.name)
    );
    let body = match serde_json::to_vec(&body) {
        Ok(b) => b,
        Err(e) => return Sent::Answer(Err(e.to_string())),
    };
    let sent = req(http, p.cfg, reqwest::Method::POST, &path)
        .timeout(ADOPT_ANSWER_WAIT)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await;
    let r = match sent {
        Ok(r) => r,
        Err(e) if e.is_connect() => return Sent::Unreachable(e),
        Err(e) => return Sent::NoAnswer(e),
    };
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Sent::Answer(Err(
            "the fleet server can't adopt sign-ins: update pooltime on it".into(),
        ));
    }
    if !r.status().is_success() {
        return Sent::Answer(Err(format!("the fleet server said: {}", error_of(r).await)));
    }
    match r.bytes().await {
        Ok(b) => Sent::Answer(
            serde_json::from_slice::<McpAdoptAnswer>(&b)
                .map(|a| a.outcome)
                .map_err(|e| e.to_string()),
        ),
        Err(e) => Sent::NoAnswer(e),
    }
}

/// After the server answered: record the name (so the broker's entry replaces it here at the
/// agent's next pass), then, for a sign-in it took from here (`used_up`), take it out of Claude
/// Code's store.
async fn switch(p: &Pass<'_>, c: &Candidate, used_up: bool) -> std::result::Result<(), String> {
    let (state_dir, profile, config_dir, home) = (
        p.state_dir.to_path_buf(),
        p.profile.to_owned(),
        p.config_dir.to_path_buf(),
        p.home.to_path_buf(),
    );
    let (c, stores_of) = (c.clone(), p.stores);
    tokio::task::spawn_blocking(move || {
        record(
            &state_dir,
            &profile,
            AdoptedName {
                name: c.name.clone(),
                repo: c.repo.clone(),
                url: c.url.clone(),
                path: c.source.path().map(|p| p.to_string_lossy().into_owned()),
                source: c.source.describe(),
                at_ms: crate::util::now_ms(),
            },
        )
        .map_err(|e| format!("the broker has it, but recording that here failed ({e:#}); run this again"))?;
        if !used_up {
            return Ok(());
        }
        let stores = stores_of(&config_dir, &home);
        mcp_oauth::remove(&stores, &c.keys)
            .map(|_| ())
            .map_err(|e| format!("the broker has it and this machine uses the broker for it, but its sign-in couldn't be taken out of Claude Code's store ({e:#}); the deny entry keeps Claude Code from using it"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The `agent mcp list` / doctor lines for what was handed over.
pub fn lines(state_dir: &Path, profile: &str) -> Vec<String> {
    adopted(state_dir, profile)
        .iter()
        .map(|a| {
            format!(
                "  {}: moved to the broker from this machine ({} sign-in), used here through it",
                a.label(),
                a.source
            )
        })
        .collect()
}

/// The report as lines for a terminal or the log (names and reasons only).
pub fn describe(r: &Report) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(b) = &r.blocked {
        out.push(b.clone());
    }
    for (label, outcome) in &r.moved {
        out.push(match outcome.as_str() {
            "adopted" => format!("{label}: moved to the broker; this machine uses it through the broker now"),
            "adopted-before" => format!("{label}: moved to the broker earlier (its answer was lost); this machine uses it through the broker now"),
            "already" => format!("{label}: the broker already had a working sign-in; this machine uses it now, and its own sign-in is kept unused (pooltime agent mcp use --skip {} goes back to it)", label.split(' ').next().unwrap_or(label)),
            other => format!("{label}: {other}"),
        });
    }
    for n in &r.failed {
        out.push(format!("{}: not moved: {}", n.label, n.why));
    }
    for n in &r.kept {
        out.push(format!("{}: {}", n.label, n.why));
    }
    out
}

#[cfg(test)]
mod tests;
