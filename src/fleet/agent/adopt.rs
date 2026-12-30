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
//! 2. It is taken out of Claude Code's store (its `.credentials.json`; a sign-in in the macOS
//!    Keychain stays where it is, see below), a copy kept by this machine
//!    (`<fleet dir>/mcp-adopt-held-<profile>.json`, 0600), so no running session can refresh it
//!    while the broker does (two refreshers of one rotating refresh token sign each other out).
//!    With sessions running, the store is looked at again a moment later: a session that
//!    refreshed it just then wrote its successor back, which stays (moved at a later pass).
//! 3. Its client id (and secret) and refresh token go to the fleet server over this machine's
//!    own authenticated channel (`POST /fleet/v1/mcp-broker/{profile}/{name}/adopt`), which
//!    refreshes once to prove them and stores them as `server mcp login` would.
//! 4. Once the server took it, the name is recorded as adopted
//!    (`<fleet dir>/mcp-adopted-<profile>.json`), so this machine uses the broker for it whatever
//!    `[mcp_broker] use` says (the broker's entry replaces the server's and the upstream URL is
//!    denied, so Claude Code here never reaches it, nor refreshes, again; a running session's
//!    next connection goes through the broker). Anything a session wrote back meanwhile goes too:
//!    the broker's proved sign-in wins. Refused or failed: the copy goes back into the store as
//!    it was. No answer: the copy stays held and the next pass asks again.
//!
//! Claude Code's Keychain item (macOS) is only ever read, never written: a sign-in there moves
//! while Claude Code's copy stays in the item, and the deny keeps Claude Code here off it once
//! the broker has it. Nothing is taken out of the Keychain, so nothing is put back; a sign-in an
//! older version took out of it is handed to the broker, never written back. The same goes for a
//! store that can't be edited: a sign-in moves while it stays in the store only if no session
//! would refresh it meanwhile (no session runs, or its access token is good for longer than a
//! move takes).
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
    /// The hash of the refresh token the broker took from here (never the token): a copy of it
    /// a session writes back into Claude Code's store is used up, and taken out again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handed: Option<String>,
    /// Handed over from Claude Code's Keychain item with no answer: denied here until the fleet
    /// server says whether it took it (kept) or never used it (let go).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unsettled: bool,
    /// An unsettled one: when the server is asked again (ms since the epoch), and how many
    /// times it couldn't say (its own backoff: other names keep moving).
    #[serde(skip_serializing_if = "is_zero")]
    pub next_check_ms: u64,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub checks: u32,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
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

/// The names this machine handed to the broker for `profile` (none when the record can't be
/// read: [`adopted_checked`] for anything that would let go of a deny).
pub fn adopted(state_dir: &Path, profile: &str) -> Vec<AdoptedName> {
    adopted_checked(state_dir, profile).unwrap_or_default()
}

/// [`adopted`], failing when the record exists but can't be read or parsed: whoever would let
/// go of a deny on it then changes nothing (fail closed).
pub fn adopted_checked(state_dir: &Path, profile: &str) -> Result<Vec<AdoptedName>> {
    use anyhow::Context;
    let f = adopted_file(state_dir, profile);
    match std::fs::read(&f) {
        Ok(b) => serde_json::from_slice::<AdoptedFile>(&b)
            .map(|f| f.adopted)
            .with_context(|| format!("{} can't be read", f.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("{} can't be read", f.display())),
    }
}

/// Of `names` (handed over from here), those whose used-up sign-in Claude Code's store still
/// holds: the same refresh token, known by the hash recorded at the hand-over (never the token),
/// for the same URL. A Claude Code allowed to reach the upstream would refresh it and sign the
/// broker out, so their deny stays (only `pooltime agent mcp forget NAME --force` lifts it: a
/// denied URL can't be signed in to again). A store that can't be read counts as holding it
/// (fail closed); so does a hand-over still unsettled. Also whether a store couldn't be read.
pub fn still_held_copies<'a>(
    names: &[&'a AdoptedName],
    stores: &[Box<dyn mcp_oauth::Store>],
) -> (Vec<&'a AdoptedName>, bool) {
    let mut creds = Vec::new();
    let mut unreadable = false;
    for s in stores {
        match s.read() {
            Ok(Some(body)) => match mcp_oauth::parse(&body) {
                Ok(c) => creds.extend(c),
                Err(_) => unreadable = true,
            },
            Ok(None) => {}
            Err(_) => unreadable = true,
        }
    }
    let kept = names
        .iter()
        .copied()
        .filter(|a| {
            a.unsettled
                || a.handed.is_some()
                    && (unreadable
                        || creds.iter().any(|c| {
                            same_url(&a.url, &c.server_url)
                                && token_hash(c.refresh_token.as_deref()) == a.handed
                        }))
        })
        .collect();
    (kept, unreadable)
}

/// The names handed over from here whose deny may have to stay ([`still_held_copies`]): no
/// longer brokered here (`brokered_here`, name and repo), and either still served by the broker
/// (`listed`; unknown: assumed so, fail closed) or unsettled. One the broker no longer serves
/// holds no successor there, so its deny goes.
pub fn released_to_guard(
    adopted: &[AdoptedName],
    brokered_here: &[(String, Option<String>)],
    listed: Option<&[(String, Option<String>)]>,
) -> Vec<AdoptedName> {
    let at = |l: &[(String, Option<String>)], a: &AdoptedName| {
        l.iter().any(|(n, r)| *n == a.name && *r == a.repo)
    };
    adopted
        .iter()
        .filter(|a| a.handed.is_some() || a.unsettled)
        .filter(|a| !at(brokered_here, a))
        .filter(|a| a.unsettled || listed.is_none_or(|l| at(l, a)))
        .cloned()
        .collect()
}

/// What is said (once) of a deny kept for [`still_held_copies`].
pub fn kept_deny_line(a: &AdoptedName) -> String {
    format!(
        "{}: its upstream stays denied here: Claude Code's store still holds the sign-in handed \
         to the broker, which the broker has used, so Claude Code here must never refresh it; \
         pooltime agent mcp forget {} --force lifts the deny (the provider may then revoke the \
         broker's sign-in for every machine)",
        a.label(),
        a.name
    )
}

/// Wait up to [`LOCK_WAIT`] for the adopt pass lock of `profile` (outside a pass: `--drop`,
/// `forget`).
fn lock_now(state_dir: &Path, profile: &str) -> Result<crate::fsutil::FileLock> {
    crate::fsutil::create_private_dir(state_dir)?;
    let path = lock_file(state_dir, profile);
    let until = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match crate::fsutil::FileLock::try_acquire(&path)? {
            Some(l) => return Ok(l),
            None if std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            None => anyhow::bail!(
                "another pass is moving sign-ins (the agent's, or another terminal's): nothing \
                 changed; try again in a minute"
            ),
        }
    }
}

/// `pooltime agent mcp forget NAME --force`: stop treating `names` (a name, or its label with
/// the repo) as handed over from here, so the agent lifts their deny at its next broker pass.
/// The labels forgotten. Claude Code here may then refresh a sign-in the broker already used.
pub fn forget(state_dir: &Path, profile: &str, names: &[String]) -> Result<Vec<String>> {
    let _one = lock_now(state_dir, profile)?;
    let list = adopted_checked(state_dir, profile)?;
    let (gone, kept): (Vec<AdoptedName>, Vec<AdoptedName>) = list
        .into_iter()
        .partition(|a| names.iter().any(|n| *n == a.name || *n == a.label()));
    if !gone.is_empty() {
        save_adopted(state_dir, profile, kept)?;
    }
    Ok(gone.iter().map(AdoptedName::label).collect())
}

/// The names handed over from here whose deny a release would keep, for refusing `use --skip`
/// ([`still_held_copies`] with Claude Code's stores as a terminal reads them).
pub fn skip_blocked(
    state_dir: &Path,
    profile: &str,
    stores: &[Box<dyn mcp_oauth::Store>],
    skip: &[String],
) -> Result<Vec<String>> {
    let list = adopted_checked(state_dir, profile)?;
    let named: Vec<&AdoptedName> = list.iter().filter(|a| skip.contains(&a.name)).collect();
    if named.is_empty() {
        return Ok(Vec::new());
    }
    Ok(still_held_copies(&named, stores)
        .0
        .iter()
        .map(|a| a.name.clone())
        .collect())
}

fn record_name(state_dir: &Path, profile: &str, a: AdoptedName) -> Result<()> {
    // Never over a record that can't be read: that would drop every name (and its deny).
    let mut list = adopted_checked(state_dir, profile)?;
    list.retain(|x| !(x.name == a.name && x.repo == a.repo));
    list.push(a);
    save_adopted(state_dir, profile, list)
}

/// Let go of a name recorded as handed over (the server never used what was sent).
fn forget_name(state_dir: &Path, profile: &str, a: &AdoptedName) -> Result<()> {
    let mut list = adopted_checked(state_dir, profile)?;
    list.retain(|x| !(x.name == a.name && x.repo == a.repo));
    save_adopted(state_dir, profile, list)
}

fn save_adopted(state_dir: &Path, profile: &str, list: Vec<AdoptedName>) -> Result<()> {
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
    /// A hand-over failed in a way worth trying again later, not each minute (the agent backs
    /// off).
    pub back_off: bool,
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
    /// They don't stop a pass: with any running, a sign-in taken out of the store is left
    /// [`SETTLE`]-long before it is handed over.
    pub sessions: fn(&Path, &Path) -> Vec<String>,
    /// [`SETTLE`] (tests: none).
    pub settle: std::time::Duration,
    /// Try again the held sign-ins an earlier pass stopped trying ([`Pending::stuck`]): a
    /// terminal's run; never the agent's.
    pub retry_stuck: bool,
}

/// Profiles whose sign-ins are never read or moved: a work profile's belong to another account.
fn refused_profile(profile: &str, config_dir: &Path) -> bool {
    profile == crate::fleet::server::mcp::WORK_PROFILE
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
/// a running session may refresh a sign-in while it moves. `ps` failing counts as one running.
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

/// A copy of Claude Code's sign-ins this machine holds while one is out of Claude Code's store
/// (handed to the broker, its answer not settled yet): put back as it was unless the broker took
/// it. A credential file (0600 in the fleet dir, like Claude Code's own `.credentials.json`),
/// gone once the hand-over is settled.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Pending {
    /// What is recorded once the broker took it.
    record: AdoptedName,
    keys: Vec<String>,
    held: Vec<mcp_oauth::Held>,
    /// The store key and the hash of the refresh token sent (or about to be): a retry sends
    /// exactly that one, whatever else is held.
    sent_key: String,
    sent_hash: Option<String>,
    /// When it left Claude Code's store (ms since the epoch).
    at_ms: u64,
    /// Why passes stopped trying it (the broker can't take it, and it never goes back into
    /// Claude Code's Keychain item): said once, then left alone until a terminal's run.
    #[serde(skip_serializing_if = "Option::is_none")]
    stuck: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct PendingFile {
    pending: Vec<Pending>,
}

fn pending_file(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir.join(format!("mcp-adopt-held-{profile}.json"))
}

fn lock_file(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir.join(format!("mcp-adopt-{profile}.lock"))
}

/// How long a pass waits for another to finish before it gives up.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// One pass at a time (the agent's tick and a terminal's run): each takes sign-ins out of the
/// store and keeps them in one file. Waits a little: a child process another thread is just
/// starting holds a copy of the lock's descriptor until it runs its program.
async fn one_pass(p: &Pass<'_>) -> std::result::Result<crate::fsutil::FileLock, String> {
    crate::fsutil::create_private_dir(p.state_dir).map_err(|e| format!("{e:#}"))?;
    let path = lock_file(p.state_dir, p.profile);
    let until = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match crate::fsutil::FileLock::try_acquire(&path) {
            Ok(Some(l)) => return Ok(l),
            Ok(None) if std::time::Instant::now() < until => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await
            }
            Ok(None) => {
                return Err("another pass is moving sign-ins (the agent's, or another \
                            terminal's): nothing moved; try again in a minute"
                    .into())
            }
            Err(e) => return Err(format!("{e:#}")),
        }
    }
}

/// The sign-ins this machine holds out of Claude Code's store, with how long (names only), for
/// `pooltime agent doctor` and `agent mcp list`.
pub fn held_lines(state_dir: &Path, profile: &str, now_ms: u64) -> Vec<String> {
    load_pending(state_dir, profile)
        .iter()
        .map(|p| {
            let mins = now_ms.saturating_sub(p.at_ms) / 60_000;
            let age = match mins {
                0 => "under a minute".to_owned(),
                m if m < 120 => format!("{m} min"),
                m => format!("{} h", m / 60),
            };
            let keychain = p.held.iter().any(|h| mcp_oauth::is_keychain(&h.store));
            match &p.stuck {
                Some(why) => format!(
                    "{}: held out of Claude Code's store for {age}, not tried again by the agent: \
                     {why} (pooltime agent mcp adopt --drop {} deletes the copy)",
                    p.record.label(),
                    p.record.name
                ),
                None if keychain => format!(
                    "{}: held out of Claude Code's Keychain item for {age} by an older pooltime \
                     (never put back there): handed to the broker at the next pass; signing in \
                     to it again with /mcp replaces it, and pooltime agent mcp adopt --drop {} \
                     deletes the copy",
                    p.record.label(),
                    p.record.name
                ),
                None => format!(
                    "{}: held out of Claude Code's store for {age} by a move the fleet server \
                     hasn't settled (asked again each pass; pooltime agent mcp adopt --restore \
                     puts it back)",
                    p.record.label()
                ),
            }
        })
        .collect()
}

/// Whether this machine holds sign-ins out of Claude Code's store (a hand-over not settled).
pub fn holds(state_dir: &Path, profile: &str) -> bool {
    !load_pending(state_dir, profile).is_empty()
}

/// Whether it holds one the agent still tries to settle (not [`Pending::stuck`]).
pub fn holds_to_settle(state_dir: &Path, profile: &str) -> bool {
    load_pending(state_dir, profile)
        .iter()
        .any(|p| p.stuck.is_none())
}

/// Delete the held copies of `names` (a name, or its label with the repo), whatever their state
/// (`pooltime agent mcp adopt --drop`): the labels dropped. Nothing is put back anywhere.
pub fn drop_held(state_dir: &Path, profile: &str, names: &[String]) -> Result<Vec<String>> {
    let _one = lock_now(state_dir, profile)?;
    let list = load_pending(state_dir, profile);
    let (gone, kept): (Vec<Pending>, Vec<Pending>) = list.into_iter().partition(|p| {
        names
            .iter()
            .any(|n| *n == p.record.name || *n == p.record.label())
    });
    if !gone.is_empty() {
        save_pending(state_dir, profile, kept)?;
    }
    Ok(gone.iter().map(|p| p.record.label()).collect())
}

/// Mark a held sign-in as one passes no longer try ([`Pending::stuck`]).
fn mark_stuck(state_dir: &Path, profile: &str, record: &AdoptedName, why: &str) -> Result<()> {
    let mut list = load_pending(state_dir, profile);
    for x in list.iter_mut().filter(|x| same_place(&x.record, record)) {
        x.stuck = Some(why.to_owned());
    }
    save_pending(state_dir, profile, list)
}

/// What `--restore` (or adopting turned off) says of a sign-in an older pooltime took out of
/// Claude Code's Keychain item.
const NO_KEYCHAIN_RESTORE: &str = "an older pooltime took it out of Claude Code's Keychain \
     item; pooltime no longer edits the Keychain, so it isn't put back (this machine keeps the \
     copy). Sign in to the server again with /mcp if you need it here, or run pooltime agent \
     mcp adopt to hand the copy to the broker";

/// Whether `item` was taken out of a store pooltime no longer edits (the Keychain item).
fn in_keychain(p: &Pass<'_>, item: &Pending) -> bool {
    mcp_oauth::held_in_unedited(&(p.stores)(p.config_dir, p.home), &item.held)
}

/// Settle a sign-in an older pooltime took out of Claude Code's Keychain item. It never goes
/// back there: handed to the broker (taken, or the broker has the name already: the held copy
/// is dropped); a dead copy is dropped; one the broker refuses stays held and passes stop
/// trying it (said once); no answer: asked again at the next pass.
async fn settle_keychain_held(
    p: &Pass<'_>,
    http: &reqwest::Client,
    item: &Pending,
    report: &mut Report,
) {
    let label = item.record.label();
    let stuck = |why: String, report: &mut Report| {
        let why = match mark_stuck(p.state_dir, p.profile, &item.record, &why) {
            Ok(()) => why,
            Err(e) => format!("{why} (and marking it here failed: {e:#})"),
        };
        report.failed.push(Note {
            label: label.clone(),
            why,
        });
    };
    let Some(c) = item.candidate() else {
        return stuck(
            "held out of Claude Code's Keychain item by an older pooltime, with no sign-in that \
             can be sent: this machine keeps the copy and stops trying; sign in to the server \
             again with /mcp if you need it here"
                .into(),
            report,
        );
    };
    match hand_over(http, p, &c).await {
        Handed::Outcome(o) if used_up(&o) => {
            settle(p, &c, &item.held, Handed::Outcome(o), report).await
        }
        // The broker serves the name with another sign-in: this one isn't needed.
        Handed::Outcome(o) => {
            let mut record = record_of(&c);
            record.at_ms = crate::util::now_ms();
            match record_name(p.state_dir, p.profile, record)
                .and_then(|()| drop_pending(p.state_dir, p.profile, &item.record))
            {
                Ok(()) => report.moved.push((label, o)),
                Err(e) => report.failed.push(Note {
                    label,
                    why: format!("the broker has it, but recording that here failed ({e:#})"),
                }),
            }
        }
        // Dead only for `invalid_grant`; a refused client (`invalid_client`,
        // `unauthorized_client`) may be the server's registration, not the sign-in.
        Handed::Refused(why) if why.contains("invalid_grant") => {
            let _ = drop_pending(p.state_dir, p.profile, &item.record);
            report.failed.push(Note {
                label,
                why: format!(
                    "{why}: the held copy is dead and was dropped; sign in to the server again \
                     with /mcp if you need it here"
                ),
            });
        }
        Handed::NotAllowed(why) => stuck(
            format!(
                "{why}: the broker can't take the copy held out of Claude Code's Keychain item \
                 (pooltime no longer edits it, so it isn't put back): this machine keeps it and \
                 stops trying; run pooltime agent mcp adopt to try again, or sign in to the \
                 server again with /mcp"
            ),
            report,
        ),
        Handed::Refused(why)
        | Handed::Failed(why)
        | Handed::Unreached(why)
        | Handed::Unknown(why) => {
            report.back_off = true;
            report.failed.push(Note {
                label,
                why: format!("{why}; the held copy is kept and handed over again later"),
            });
        }
    }
}

/// The first wait before an unsettled hand-over is asked about again; it doubles each time the
/// server can't say, up to [`UNSETTLED_WAIT_MAX`].
const UNSETTLED_WAIT_FIRST_MS: u64 = 2 * 60 * 1000;
const UNSETTLED_WAIT_MAX_MS: u64 = 4 * 60 * 60 * 1000;

/// Whether an unsettled hand-over is due to be asked about ([`settle_unsettled`]).
pub fn unsettled_due(state_dir: &Path, profile: &str) -> bool {
    let now = crate::util::now_ms();
    adopted(state_dir, profile)
        .iter()
        .any(|a| a.unsettled && a.next_check_ms <= now)
}

/// Hand-overs from the Keychain that got no answer (denied here meanwhile), asked about through
/// `adopt-check` (no Keychain involved): kept once the server says it took it, let go once it
/// says it never used it. One it can't say for is asked again later on its own backoff, so other
/// names keep moving.
async fn settle_unsettled(p: &Pass<'_>, http: &reqwest::Client, report: &mut Report) {
    let now = crate::util::now_ms();
    let due: Vec<AdoptedName> = adopted(p.state_dir, p.profile)
        .into_iter()
        .filter(|a| a.unsettled && a.next_check_ms <= now)
        .collect();
    for a in due {
        let Some(hash) = a.handed.as_deref() else {
            continue;
        };
        match check_hash(http, p, &a.name, a.repo.as_deref(), hash).await {
            Some(true) => {
                let mut a = a.clone();
                a.unsettled = false;
                a.next_check_ms = 0;
                a.checks = 0;
                if record_name(p.state_dir, p.profile, a.clone()).is_ok() {
                    report.moved.push((a.label(), "adopted-before".into()));
                }
            }
            Some(false) => {
                if forget_name(p.state_dir, p.profile, &a).is_ok() {
                    report.kept.push(Note {
                        label: a.label(),
                        why: "the fleet server never used the sign-in sent without an answer: \
                              its deny goes, and Claude Code here uses its own again"
                            .into(),
                    });
                }
            }
            None => {
                let mut a = a.clone();
                let wait = UNSETTLED_WAIT_FIRST_MS
                    .saturating_mul(1u64 << a.checks.min(16))
                    .min(UNSETTLED_WAIT_MAX_MS);
                a.checks = a.checks.saturating_add(1);
                a.next_check_ms = now + wait;
                let _ = record_name(p.state_dir, p.profile, a);
            }
        }
    }
}

/// A sign-in held out of the Keychain item that Claude Code has a fresh one for now (a new
/// sign-in: another refresh token under one of its keys): the held copy is superseded.
fn superseded(stores: &[Box<dyn mcp_oauth::Store>], item: &Pending) -> bool {
    let held: Vec<Option<String>> = item
        .held
        .iter()
        .map(|h| h.cred().and_then(|c| c.refresh_token))
        .collect();
    // Only Claude Code's Keychain item: a copy in `.credentials.json` says nothing about it.
    let keychain: Vec<&dyn mcp_oauth::Store> = stores
        .iter()
        .map(|s| s.as_ref())
        .filter(|s| !s.editable())
        .collect();
    keychain.iter().any(|s| {
        let Ok(Some(body)) = s.read() else {
            return false;
        };
        mcp_oauth::parse(&body).is_ok_and(|creds| {
            creds.iter().any(|c| {
                item.keys.contains(&c.key)
                    && c.refresh_token.is_some()
                    && !held.contains(&c.refresh_token)
            })
        })
    })
}

/// Put the sign-ins this machine holds out of Claude Code's store back into it: for a fleet
/// server that is gone, or a move no longer wanted (`pooltime agent mcp adopt --restore`; and by
/// itself when adopting is turned off or the agent is uninstalled). The fleet server is asked
/// first, by the refresh token's hash, whether it took each one: one it took is used up, so it
/// is recorded as moved instead (putting it back would have a session refresh a dead token, and
/// a provider that catches reuse would revoke the broker's too). Put back when the server says
/// it never took it; when the server can't say (unreachable, or too old to be asked), only with
/// `force` (the owner's explicit `--restore`), else kept held. Never over a sign-in Claude Code
/// saved meanwhile.
pub async fn restore(p: &Pass<'_>, force: bool) -> Report {
    let mut report = Report::default();
    if refused_profile(p.profile, p.config_dir) {
        return report;
    }
    let _one = match one_pass(p).await {
        Ok(l) => l,
        Err(why) => {
            report.blocked = Some(why);
            return report;
        }
    };
    if let Err(e) = adopted_checked(p.state_dir, p.profile) {
        report.blocked = Some(format!("{e:#}: nothing changed until it can be read"));
        return report;
    }
    let http = p.client.clone().map_or_else(|| http(p.cfg), Ok).ok();
    // Unsettled hand-overs are settled with adopting off too (the fleet server only).
    if let Some(h) = &http {
        settle_unsettled(p, h, &mut report).await;
    }
    let pending = load_pending(p.state_dir, p.profile);
    if pending.is_empty() {
        return report;
    }
    for item in pending {
        let label = item.record.label();
        let keychain = in_keychain(p, &item);
        if keychain && item.stuck.is_some() && !force && !p.retry_stuck {
            continue;
        }
        let c = item.candidate();
        let taken = match (&c, &http) {
            (Some(c), Some(http)) => check_taken(http, p, c).await,
            _ => None,
        };
        if keychain && taken != Some(true) {
            // Never written back into Claude Code's Keychain item.
            let why = match mark_stuck(p.state_dir, p.profile, &item.record, NO_KEYCHAIN_RESTORE) {
                Ok(()) => NO_KEYCHAIN_RESTORE.to_owned(),
                Err(e) => format!("{NO_KEYCHAIN_RESTORE} (marking it here failed: {e:#})"),
            };
            report.failed.push(Note { label, why });
            continue;
        }
        match (taken, c) {
            (Some(true), Some(c)) => {
                settle(
                    p,
                    &c,
                    &item.held,
                    Handed::Outcome("adopted-before".into()),
                    &mut report,
                )
                .await
            }
            (Some(false), _) | (None, _) if taken.is_some() || force => {
                let r = blocking(p, {
                    let item = item.clone();
                    move |h| give_back_all(&h, &h.stores(), &item.held, &item.record, false)
                })
                .await;
                match r {
                    Ok(()) => report.moved.push((
                        label,
                        if taken.is_some() {
                            "restored"
                        } else {
                            "restored-unasked"
                        }
                        .into(),
                    )),
                    Err(why) => report.failed.push(Note { label, why }),
                }
            }
            _ => report.failed.push(Note {
                label,
                why: "kept out of Claude Code's store: the fleet server couldn't be asked whether \
                      it took this sign-in (if it did, putting it back would sign a session out); \
                      pooltime agent mcp adopt --restore puts it back anyway"
                    .into(),
            }),
        }
    }
    report
}

/// Whether the fleet server took `c`'s sign-in from here (by its refresh token's hash); `None`
/// when it can't say (unreachable, no answer, or a server too old to be asked).
async fn check_taken(http: &reqwest::Client, p: &Pass<'_>, c: &Candidate) -> Option<bool> {
    let hash = token_hash(c.cred.refresh_token.as_deref())?;
    check_hash(http, p, &c.name, c.repo.as_deref(), &hash).await
}

/// [`check_taken`] by the name and the refresh token's hash.
async fn check_hash(
    http: &reqwest::Client,
    p: &Pass<'_>,
    name: &str,
    repo: Option<&str>,
    hash: &str,
) -> Option<bool> {
    let body = crate::fleet::proto::McpAdoptCheck {
        repo: repo.map(str::to_owned),
        token_hash: hash.to_owned(),
    };
    let path = format!(
        "/fleet/v1/mcp-broker/{}/{}/adopt-check",
        crate::fleet::server::mcp::form_value(p.profile),
        crate::fleet::server::mcp::form_value(name)
    );
    let r = req(http, p.cfg, reqwest::Method::POST, &path)
        .timeout(ADOPT_ANSWER_WAIT)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&body).ok()?)
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    match json_of::<McpAdoptAnswer>(r).await.ok()?.outcome.as_str() {
        "adopted-before" => Some(true),
        "not-taken" => Some(false),
        _ => None,
    }
}

fn load_pending(state_dir: &Path, profile: &str) -> Vec<Pending> {
    std::fs::read(pending_file(state_dir, profile))
        .ok()
        .and_then(|b| serde_json::from_slice::<PendingFile>(&b).ok())
        .map(|f| f.pending)
        .unwrap_or_default()
}

fn save_pending(state_dir: &Path, profile: &str, list: Vec<Pending>) -> Result<()> {
    let f = pending_file(state_dir, profile);
    if list.is_empty() {
        return match std::fs::remove_file(&f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    crate::fsutil::create_private_dir(state_dir)?;
    crate::fsutil::atomic_write(
        &f,
        &serde_json::to_vec(&PendingFile { pending: list })?,
        0o600,
    )?;
    Ok(())
}

fn same_place(a: &AdoptedName, b: &AdoptedName) -> bool {
    a.name == b.name && a.repo == b.repo
}

fn put_pending(state_dir: &Path, profile: &str, mut p: Pending) -> Result<()> {
    if p.at_ms == 0 {
        p.at_ms = crate::util::now_ms();
    }
    let mut list = load_pending(state_dir, profile);
    list.retain(|x| !same_place(&x.record, &p.record));
    list.push(p);
    save_pending(state_dir, profile, list)
}

fn drop_pending(state_dir: &Path, profile: &str, record: &AdoptedName) -> Result<()> {
    let mut list = load_pending(state_dir, profile);
    list.retain(|x| !same_place(&x.record, record));
    save_pending(state_dir, profile, list)
}

/// The hash a hand-over is known by (as the fleet server keeps it): never the token.
fn token_hash(refresh_token: Option<&str>) -> Option<String> {
    refresh_token.map(|t| crate::fleet::sync::sha256_hex(t.as_bytes()))
}

fn record_of(c: &Candidate) -> AdoptedName {
    AdoptedName {
        name: c.name.clone(),
        repo: c.repo.clone(),
        url: c.url.clone(),
        path: c.source.path().map(|p| p.to_string_lossy().into_owned()),
        source: c.source.describe(),
        at_ms: 0,
        handed: None,
        unsettled: false,
        next_check_ms: 0,
        checks: 0,
    }
}

fn source_of(a: &AdoptedName) -> Source {
    let path = || PathBuf::from(a.path.clone().unwrap_or_default());
    match a.source.as_str() {
        "local" => Source::Local(path()),
        "project" => Source::Project(path()),
        s => match s.strip_prefix("plugin ") {
            Some(p) => Source::Plugin(p.to_owned()),
            None => Source::User,
        },
    }
}

impl Pending {
    fn candidate(&self) -> Option<Candidate> {
        let cred = self
            .held
            .iter()
            .filter_map(mcp_oauth::Held::cred)
            .find(|c| {
                c.key == self.sent_key
                    && c.refresh_token.is_some()
                    && token_hash(c.refresh_token.as_deref()) == self.sent_hash
            })?;
        Some(Candidate {
            name: self.record.name.clone(),
            repo: self.record.repo.clone(),
            url: self.record.url.clone(),
            source: source_of(&self.record),
            cred,
            keys: self.keys.clone(),
        })
    }
}

/// The sign-ins in Claude Code's store that the broker took from here before (the same
/// refresh token, by its hash), written back by a session that held an older copy of the store:
/// used up, so they go. Never one of a name kept here (`--skip`).
pub fn stale_copies(creds: &[McpCred], adopted: &[AdoptedName], skip: &[String]) -> Vec<String> {
    creds
        .iter()
        .filter(|c| {
            let h = token_hash(c.refresh_token.as_deref());
            h.is_some()
                && adopted.iter().any(|a| {
                    a.handed.is_some()
                        && a.handed == h
                        && !skip.contains(&a.name)
                        && same_url(&a.url, &c.server_url)
                })
        })
        .map(|c| c.key.clone())
        .collect()
}

/// How long a sign-in's access token must still be good for it to be moved while it stays in
/// Claude Code's store (when the store can't be edited): Claude Code refreshes one only near its
/// expiry (or after the server turned it down), so no session refreshes it while it moves.
const COPY_MARGIN_MS: u64 =
    REFRESH_WINDOW_MS + ADOPT_ANSWER_WAIT.as_millis() as u64 + 5 * 60 * 1000;

/// Whether no session will refresh `c` for longer than a move takes.
fn lasts_the_move(c: &McpCred, now_ms: u64) -> bool {
    c.expires_ms == 0 || c.expires_ms > now_ms + COPY_MARGIN_MS
}

/// How long a sign-in taken out of the store is left before it is handed over, while sessions
/// run: a session refreshing it at that moment writes its successor back meanwhile.
pub const SETTLE: std::time::Duration = std::time::Duration::from_secs(3);

/// One pass: plan, then hand each sign-in over and switch this machine to the broker for it.
///
/// Claude Code sessions may keep running. Each sign-in is first taken out of Claude Code's
/// store (a copy kept by this machine, [`Pending`]) so no session can refresh it while the
/// broker does; a session that wrote a newer one back meanwhile keeps it (moved at a later
/// pass). It is put back as it was unless the broker took it; once the broker took it, the
/// name's upstream is denied here (the agent's next pass), so a running session never reaches
/// it again and uses the broker at its next connection.
pub async fn run(p: &Pass<'_>) -> Report {
    let mut report = Report::default();
    if refused_profile(p.profile, p.config_dir) {
        report.blocked = Some(format!(
            "{}: a work profile's sign-ins are never read or moved",
            p.profile
        ));
        return report;
    }
    // No hand-over without a record of it that can be written.
    if let Err(e) = adopted_checked(p.state_dir, p.profile) {
        report.blocked = Some(format!("{e:#}: nothing moved until it can be read"));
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
        let stale = stale_copies(&creds, &adopted, &skip);
        Ok((c, notes, errors, stale))
    })
    .await;
    let (cands, notes, errors, stale) = match planned {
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
    if p.dry_run {
        report.moved = cands
            .iter()
            .map(|c| (c.label(), "would be moved".to_owned()))
            .collect();
        return report;
    }
    let _one = match one_pass(p).await {
        Ok(l) => l,
        Err(why) => {
            report.blocked = Some(why);
            return report;
        }
    };
    if !stale.is_empty() {
        let (stores_of, config_dir, home) =
            (p.stores, p.config_dir.to_path_buf(), p.home.to_path_buf());
        let gone = tokio::task::spawn_blocking(move || {
            mcp_oauth::remove(&stores_of(&config_dir, &home), &stale)
        })
        .await;
        if let Ok(Ok(w)) = gone {
            if !w.is_empty() {
                report.kept.push(Note {
                    label: "credential store".into(),
                    why: "a used-up copy of a sign-in the broker took from here came back (a session wrote an older store): taken out again".into(),
                });
            }
        }
    }
    let pending = load_pending(p.state_dir, p.profile);
    if cands.is_empty() && pending.is_empty() && !unsettled_due(p.state_dir, p.profile) {
        return report;
    }
    let http = match p.client.clone().map_or_else(|| http(p.cfg), Ok) {
        Ok(h) => h,
        Err(e) => {
            report.blocked = Some(format!("{e:#}"));
            return report;
        }
    };
    // Hand-overs a pass before left unsettled (no answer, or this machine stopped): asked
    // about again with the same sign-in, which the server knows by its hash.
    settle_unsettled(p, &http, &mut report).await;
    let stores_now = (p.stores)(p.config_dir, p.home);
    for item in &pending {
        // A fresh sign-in (another refresh token) replaced one held out of the Keychain item:
        // the held copy is superseded, and the fresh one moves below.
        if in_keychain(p, item) && superseded(&stores_now, item) {
            if drop_pending(p.state_dir, p.profile, &item.record).is_ok() {
                report.kept.push(Note {
                    label: item.record.label(),
                    why: "Claude Code has a new sign-in for it: the copy held out of its Keychain \
                          item was dropped"
                        .into(),
                });
            }
            continue;
        }
        if item.stuck.is_some() && !p.retry_stuck {
            continue;
        }
        if in_keychain(p, item) {
            settle_keychain_held(p, &http, item, &mut report).await;
            continue;
        }
        match item.candidate() {
            Some(c) => {
                // This machine may have stopped before the sign-in left the store, or a session
                // may have written it back: out of the store again (or settled without sending,
                // if a session saved a newer one) before it is sent again.
                let settle_for = if (p.sessions)(p.config_dir, p.home).is_empty() {
                    std::time::Duration::ZERO
                } else {
                    p.settle
                };
                let again = blocking(p, {
                    let (c, item) = (c.clone(), item.clone());
                    move |h| Ok(take_out(&h, &h.stores(), &c, &item.held, settle_for))
                })
                .await
                .unwrap_or_else(Hidden::Unwritable);
                match again {
                    Hidden::Held(held) => {
                        // Not reaching the server now says nothing about the earlier send: still
                        // held.
                        let handed = match hand_over(&http, p, &c).await {
                            Handed::Unreached(_) => Handed::Unknown(
                                "couldn't reach the fleet server to settle an earlier hand-over"
                                    .into(),
                            ),
                            h => h,
                        };
                        settle(p, &c, &held, handed, &mut report).await;
                    }
                    Hidden::Changed => report.kept.push(Note {
                        label: c.label(),
                        why: "Claude Code saved a newer sign-in for it: that one is kept, and moves at a later pass".into(),
                    }),
                    // Only for a store pooltime edits (a Keychain one is settled above).
                    Hidden::Left => {}
                    Hidden::Unwritable(e) => report.failed.push(Note {
                        label: c.label(),
                        why: format!("Claude Code's store couldn't be edited to settle an earlier hand-over ({e}): tried again at the next pass"),
                    }),
                }
            }
            None => {
                let r = blocking(p, {
                    let item = item.clone();
                    move |h| give_back_all(&h, &h.stores(), &item.held, &item.record, false)
                })
                .await;
                if let Err(why) = r {
                    report.failed.push(Note {
                        label: item.record.label(),
                        why,
                    });
                }
            }
        }
    }
    // Settled above (a superseded copy dropped): those names may move now.
    let pending = load_pending(p.state_dir, p.profile);
    if cands.is_empty() {
        return report;
    }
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
    let running = (p.sessions)(p.config_dir, p.home);
    for c in cands {
        if pending
            .iter()
            .any(|x| same_place(&x.record, &record_of(&c)))
        {
            continue;
        }
        let brokered = list
            .iter()
            .find(|b| b.profile == p.profile && b.name == c.name && b.repo == c.repo);
        match brokered {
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
            // This machine's sign-in stays where it is, unused once the broker's entry and the
            // deny are in.
            Some(b) if b.status == "ok" && b.adopted_from.as_deref() != Some(&p.cfg.machine) => {
                match switch(p, &c, false).await {
                    Ok(()) => report.moved.push((c.label(), "already".into())),
                    Err(why) => report.failed.push(Note {
                        label: c.label(),
                        why,
                    }),
                }
                continue;
            }
            _ => {}
        }
        // Out of Claude Code's store first, so no session refreshes it while the broker does.
        let settle_for = if running.is_empty() {
            std::time::Duration::ZERO
        } else {
            p.settle
        };
        let hidden = blocking(p, {
            let c = c.clone();
            move |h| Ok(hide(&h, &c, settle_for))
        })
        .await
        .unwrap_or_else(Hidden::Unwritable);
        match hidden {
            Hidden::Held(held) => {
                let handed = hand_over(&http, p, &c).await;
                settle(p, &c, &held, handed, &mut report).await;
            }
            Hidden::Changed => report.kept.push(Note {
                label: c.label(),
                why: "Claude Code refreshed it just now: moved at the next pass".into(),
            }),
            // Claude Code's Keychain item (never edited): moved while its copy stays there, only
            // with no Claude Code session of the profile running (none can then be connected to
            // the server, nor refresh it, while it moves; a running one isn't relied on to drop a
            // server denied mid-session). A store that can't be edited here: only when no
            // session would refresh it meanwhile. The deny keeps Claude Code off it afterwards.
            Hidden::Left if !running.is_empty() => report.kept.push(Note {
                label: c.label(),
                why: "its sign-in is in Claude Code's Keychain item, which pooltime never edits, \
                      and a Claude Code session of this profile is running: moves at a pass with \
                      none running"
                    .into(),
            }),
            Hidden::Left if !lasts_the_move(&c.cred, crate::util::now_ms()) => {
                report.kept.push(Note {
                    label: c.label(),
                    why: "its sign-in is in Claude Code's Keychain item, which pooltime never \
                          edits, and Claude Code may refresh it soon: moves after its next refresh"
                        .into(),
                })
            }
            Hidden::Unwritable(_) | Hidden::Left
                if running.is_empty() || lasts_the_move(&c.cred, crate::util::now_ms()) =>
            {
                let left = matches!(hidden, Hidden::Left);
                let handed = hand_over(&http, p, &c).await;
                // A session that started while it moved may hold the Keychain copy: the deny is
                // in, but only a restart makes sure it stops using that copy.
                if left
                    && matches!(&handed, Handed::Outcome(o) if used_up(o))
                        | matches!(&handed, Handed::Unknown(_))
                    && !(p.sessions)(p.config_dir, p.home).is_empty()
                {
                    report.kept.push(Note {
                        label: c.label(),
                        why: "a Claude Code session of this profile started while it moved: its \
                              upstream is denied here now; restart that session so it stops \
                              using its old copy"
                            .into(),
                    });
                }
                match handed {
                    Handed::Outcome(o) => match switch(p, &c, used_up(&o)).await {
                        Ok(()) => report.moved.push((c.label(), o)),
                        Err(why) => report.failed.push(Note {
                            label: c.label(),
                            why,
                        }),
                    },
                    // The server may hold its successor while Claude Code's copy stays in the
                    // Keychain: denied here at once (fail closed), until the server confirms
                    // (kept) or says it never used it (let go) at a later pass.
                    Handed::Unknown(why) if left => {
                        let mut record = record_of(&c);
                        record.at_ms = crate::util::now_ms();
                        record.handed = token_hash(c.cred.refresh_token.as_deref());
                        record.unsettled = true;
                        let why = match record_name(p.state_dir, p.profile, record) {
                            Ok(()) => format!(
                                "{why}; denied here until the fleet server says whether it took it"
                            ),
                            Err(e) => format!("{why} (and recording it here failed: {e:#})"),
                        };
                        report.failed.push(Note {
                            label: c.label(),
                            why,
                        });
                    }
                    Handed::Failed(why)
                    | Handed::NotAllowed(why)
                    | Handed::Refused(why)
                    | Handed::Unreached(why)
                    | Handed::Unknown(why) => report.failed.push(Note {
                        label: c.label(),
                        why,
                    }),
                }
            }
            Hidden::Unwritable(e) => report.kept.push(Note {
                label: c.label(),
                why: format!(
                    "Claude Code's store can't be edited here ({e}) and a running session may \
                     refresh this sign-in soon: kept until its next refresh (it moves then)"
                ),
            }),
            // Caught above (a session runs).
            Hidden::Left => {}
        }
    }
    report
}

/// Where a pass works, owned for blocking jobs.
struct Here {
    state_dir: PathBuf,
    profile: String,
    config_dir: PathBuf,
    home: PathBuf,
    stores_of: fn(&Path, &Path) -> Vec<Box<dyn mcp_oauth::Store>>,
}

impl Here {
    fn stores(&self) -> Vec<Box<dyn mcp_oauth::Store>> {
        (self.stores_of)(&self.config_dir, &self.home)
    }
}

async fn blocking<T: Send + 'static>(
    p: &Pass<'_>,
    f: impl FnOnce(Here) -> std::result::Result<T, String> + Send + 'static,
) -> std::result::Result<T, String> {
    let h = Here {
        state_dir: p.state_dir.to_path_buf(),
        profile: p.profile.to_owned(),
        config_dir: p.config_dir.to_path_buf(),
        home: p.home.to_path_buf(),
        stores_of: p.stores,
    };
    tokio::task::spawn_blocking(move || f(h))
        .await
        .map_err(|e| e.to_string())?
}

/// What taking a sign-in out of Claude Code's store came to.
enum Hidden {
    /// Out of the store; this machine holds it ([`Pending`]).
    Held(Vec<mcp_oauth::Held>),
    /// Claude Code wrote another sign-in (it refreshed): nothing to do this pass.
    Changed,
    /// The store couldn't be edited (or the copy kept): nothing changed.
    Unwritable(String),
    /// In Claude Code's Keychain item, which pooltime never edits: left where it is.
    Left,
}

/// Take `c` out of Claude Code's store, keeping it as [`Pending`] first. `settle_for`: how long
/// to wait (sessions run) before checking no session wrote a refreshed one back meanwhile.
fn hide(h: &Here, c: &Candidate, settle_for: std::time::Duration) -> Hidden {
    let stores = h.stores();
    let held = match mcp_oauth::hold(&stores, &c.keys) {
        Ok(x) => x,
        Err(e) => return Hidden::Unwritable(format!("{e:#}")),
    };
    // Planned from an earlier read: Claude Code may have refreshed it since.
    let sent = c.cred.refresh_token.as_deref();
    if held.is_empty()
        || held.iter().any(|x| {
            x.key == c.cred.key && x.cred().and_then(|k| k.refresh_token).as_deref() != sent
        })
    {
        return Hidden::Changed;
    }
    // Claude Code's Keychain item is never written: the sign-in moves while its copy stays
    // there (the deny keeps Claude Code here off it once the broker has it).
    if mcp_oauth::held_in_unedited(&stores, &held) {
        return Hidden::Left;
    }
    if let Err(e) = put_pending(
        &h.state_dir,
        &h.profile,
        Pending {
            record: record_of(c),
            keys: c.keys.clone(),
            held: held.clone(),
            sent_key: c.cred.key.clone(),
            sent_hash: token_hash(sent),
            at_ms: 0,
            stuck: None,
        },
    ) {
        return Hidden::Unwritable(format!("keeping a copy here: {e:#}"));
    }
    take_out(h, &stores, c, &held, settle_for)
}

/// What the store holds for a held sign-in's keys now.
enum InStore {
    /// None of them: out of every session's reach.
    Clear,
    /// Only the held entries themselves (a session saving an older copy of the store).
    Held,
    /// Another sign-in under one of the keys: a refreshed one, or one Claude Code is starting.
    Other,
}

fn in_store(
    stores: &[Box<dyn mcp_oauth::Store>],
    keys: &[String],
    held: &[mcp_oauth::Held],
) -> InStore {
    let now = mcp_oauth::present(stores, keys);
    if now.is_empty() {
        return InStore::Clear;
    }
    let is_held = |k: &str, rt: &Option<String>| {
        rt.is_some()
            && held
                .iter()
                .any(|h| h.key == k && h.cred().and_then(|c| c.refresh_token) == *rt)
    };
    if now.iter().all(|(k, rt)| is_held(k, rt)) {
        InStore::Held
    } else {
        InStore::Other
    }
}

/// Take a held sign-in's entries out of the store (only while they are still exactly the held
/// ones: a newer one a session saves meanwhile is never taken), wait `settle_for`, and look
/// again. A newer one there: every held entry goes back (never over another) and nothing is
/// sent.
fn take_out(
    h: &Here,
    stores: &[Box<dyn mcp_oauth::Store>],
    c: &Candidate,
    held: &[mcp_oauth::Held],
    settle_for: std::time::Duration,
) -> Hidden {
    let record = record_of(c);
    let back = |why: Option<String>| {
        let _ = give_back_all(h, stores, held, &record, false);
        why.map_or(Hidden::Changed, Hidden::Unwritable)
    };
    if let Err(e) = mcp_oauth::remove_held(stores, held) {
        return back(Some(format!("{e:#}")));
    }
    if !settle_for.is_zero() {
        std::thread::sleep(settle_for);
    }
    match in_store(stores, &c.keys, held) {
        InStore::Clear => Hidden::Held(held.to_vec()),
        // A session refreshed it as it went (its successor is in the store, the held copy of
        // that key is used up), or is signing in again. Nothing was sent: every other held
        // entry goes back too.
        InStore::Other => back(None),
        // The same one written back: out again, or left for the next pass.
        InStore::Held => match mcp_oauth::remove_held(stores, held) {
            Ok(_) if matches!(in_store(stores, &c.keys, held), InStore::Clear) => {
                Hidden::Held(held.to_vec())
            }
            _ => back(None),
        },
    }
}

/// Put every held entry back into Claude Code's store (never over another entry), then drop
/// the held copy, unless one couldn't go back yet (an error, or a sign-in Claude Code is in the
/// middle of): then it stays held and the next pass tries again.
fn give_back_all(
    h: &Here,
    stores: &[Box<dyn mcp_oauth::Store>],
    held: &[mcp_oauth::Held],
    record: &AdoptedName,
    dead: bool,
) -> std::result::Result<(), String> {
    let mut wait = None;
    for x in held {
        match mcp_oauth::put_back(stores, x) {
            Ok(r) if r.settled() || dead => {}
            Ok(_) => wait = Some("Claude Code is signing in to it again".to_owned()),
            Err(e) => wait = Some(format!("{e:#}")),
        }
    }
    match wait {
        Some(e) => Err(format!(
            "its sign-in couldn't be put back in Claude Code's store yet ({e}); this machine \
             keeps it and tries again at the next pass"
        )),
        None => drop_pending(&h.state_dir, &h.profile, record).map_err(|e| format!("{e:#}")),
    }
}

/// Settle a hand-over of a sign-in taken out of the store: the broker took it (recorded, and
/// anything written back taken out: the broker's sign-in wins), it has its own (put back,
/// unused), it refused or failed (put back as it was), or no answer (kept held for the next
/// pass to ask again).
async fn settle(
    p: &Pass<'_>,
    c: &Candidate,
    held: &[mcp_oauth::Held],
    handed: Handed,
    report: &mut Report,
) {
    let label = c.label();
    let (c2, held) = (c.clone(), held.to_vec());
    let done = blocking(p, move |h| {
        let stores = h.stores();
        let mut record = record_of(&c2);
        record.at_ms = crate::util::now_ms();
        let give_back =
            |h: &Here, dead: bool| give_back_all(h, &stores, &held, &record_of(&c2), dead);
        match handed {
            Handed::Outcome(o) if used_up(&o) => {
                record.handed = token_hash(c2.cred.refresh_token.as_deref());
                record_name(&h.state_dir, &h.profile, record).map_err(|e| {
                    format!("the broker has it, but recording that here failed ({e:#}); run this again")
                })?;
                // Written back meanwhile with another refresh token: a session refreshed it
                // from a copy it read before. The broker's (proved) sign-in wins.
                let raced = matches!(in_store(&stores, &c2.keys, &held), InStore::Other);
                let removed = mcp_oauth::remove(&stores, &c2.keys);
                let _ = drop_pending(&h.state_dir, &h.profile, &record_of(&c2));
                if let Err(e) = removed {
                    return Err(format!("the broker has it and this machine uses the broker for it, but a copy written back couldn't be taken out of Claude Code's store ({e:#}); the deny entry keeps Claude Code from using it"));
                }
                Ok((o, raced))
            }
            Handed::Outcome(o) => {
                record_name(&h.state_dir, &h.profile, record).map_err(|e| {
                    format!("the broker has it, but recording that here failed ({e:#}); run this again")
                })?;
                give_back(&h, false)?;
                Ok((o, false))
            }
            Handed::Failed(why) | Handed::NotAllowed(why) | Handed::Unreached(why) => {
                give_back(&h, false).map_err(|e| format!("{why}; {e}"))?;
                Err(why)
            }
            // Dead: back only where nobody wrote since (an entry a session emptied or changed
            // stays as it is, and the copy is dropped).
            Handed::Refused(why) => {
                give_back(&h, true).map_err(|e| format!("{why}; {e}"))?;
                Err(why)
            }
            Handed::Unknown(why) => Err(format!(
                "{why}; until it is settled this machine keeps the sign-in (out of Claude Code's \
                 store) and asks again at the next pass"
            )),
        }
    })
    .await;
    match done {
        Ok((o, raced)) => {
            if raced {
                report.kept.push(Note {
                    label: label.clone(),
                    why: format!(
                        "a session refreshed it while it moved: the broker's sign-in is used \
                         here now; if it stops working, sign it in again through the broker \
                         (pooltime agent mcp login {})",
                        c.name
                    ),
                });
            }
            report.moved.push((label, o));
        }
        Err(why) => report.failed.push(Note { label, why }),
    }
}

/// Whether the server's answer means it used this machine's sign-in up (it holds its successor).
fn used_up(outcome: &str) -> bool {
    matches!(outcome, "adopted" | "adopted-before")
}

/// How long the machine waits for the answer to an adopt: longer than the server ever takes.
const ADOPT_ANSWER_WAIT: std::time::Duration =
    std::time::Duration::from_secs(crate::fleet::server::mcp::ADOPT_WORST_CASE.as_secs() + 60);

/// What handing a sign-in over came to.
enum Handed {
    /// The server's answer (`adopted`, `adopted-before`, `already`).
    Outcome(String),
    /// Refused (the server answered): this machine's sign-in wasn't used.
    Failed(String),
    /// The authorization server refused the refresh token: the copy is dead (put back only into
    /// a place nobody has touched since).
    Refused(String),
    /// This send never reached the server.
    Unreached(String),
    /// Sent twice with no answer: the server may have taken it.
    Unknown(String),
    /// Refused as not allowed or not valid (403, 400): sending it again won't change that.
    NotAllowed(String),
}

async fn hand_over(http: &reqwest::Client, p: &Pass<'_>, c: &Candidate) -> Handed {
    let answer = |r: std::result::Result<String, String>| match r {
        Ok(o) => Handed::Outcome(o),
        Err(e) => Handed::Failed(e),
    };
    match send_adopt(http, p, c).await {
        Sent::Answer(r) => answer(r),
        Sent::Refused(e) => Handed::Refused(e),
        Sent::NotAllowed(e) => Handed::NotAllowed(e),
        Sent::Unreachable(e) => Handed::Unreached(format!(
            "couldn't reach the fleet server ({e}); nothing changed here"
        )),
        // Sent, but no answer: the server may have taken it (it finishes an adopt whatever the
        // machine does). The same hand-over again is answered from the token's hash:
        // `adopted-before` if it took this sign-in, else as if it were new.
        Sent::NoAnswer(e) => match send_adopt(http, p, c).await {
            Sent::Answer(r) => answer(r),
            Sent::Refused(e) => Handed::Refused(e),
            Sent::NotAllowed(e) => Handed::NotAllowed(e),
            Sent::Unreachable(_) | Sent::NoAnswer(_) => Handed::Unknown(format!(
                "no answer from the fleet server ({e}): it may have moved the sign-in"
            )),
        },
    }
}

enum Sent {
    Answer(std::result::Result<String, String>),
    /// 403 or 400: this machine may not hand it over, or the request isn't valid.
    NotAllowed(String),
    /// The authorization server refused the refresh token: the sign-in is dead.
    Refused(String),
    /// Nothing reached the server.
    Unreachable(reqwest::Error),
    /// Sent, and no answer to go by: none, a 5xx (the server, or a proxy in front of it, failed
    /// with the adopt maybe done), or a body that isn't an answer.
    NoAnswer(String),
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
        Err(e) => return Sent::NoAnswer(e.to_string()),
    };
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Sent::Answer(Err(
            "the fleet server can't adopt sign-ins: update pooltime on it".into(),
        ));
    }
    if r.status().is_server_error() {
        let status = r.status();
        // A server that answers an adopt which used nothing with 424 says so on every answer;
        // an older one answered it with 502 and its `{"error": …}`, which is a refusal. Any other
        // 5xx (a proxy's, a crash's) is no answer.
        let current = r
            .headers()
            .contains_key(crate::fleet::proto::ADOPT_ANSWER_HEADER);
        let b = r.bytes().await.unwrap_or_default();
        let error = serde_json::from_slice::<Value>(&b)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned));
        return match error {
            Some(e) if !current && status == reqwest::StatusCode::BAD_GATEWAY => {
                Sent::Answer(Err(format!("the fleet server said: {e}")))
            }
            e => Sent::NoAnswer(format!(
                "the fleet server answered {status}{}",
                e.map(|e| format!(": {e}")).unwrap_or_default()
            )),
        };
    }
    if r.status() == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
        return Sent::Refused(format!("the fleet server said: {}", error_of(r).await));
    }
    if matches!(
        r.status(),
        reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::BAD_REQUEST
    ) {
        return Sent::NotAllowed(format!("the fleet server said: {}", error_of(r).await));
    }
    if !r.status().is_success() {
        return Sent::Answer(Err(format!("the fleet server said: {}", error_of(r).await)));
    }
    match r.bytes().await {
        Ok(b) => match serde_json::from_slice::<McpAdoptAnswer>(&b) {
            Ok(a) if matches!(a.outcome.as_str(), "adopted" | "adopted-before" | "already") => {
                Sent::Answer(Ok(a.outcome))
            }
            Ok(a) => Sent::NoAnswer(format!(
                "the fleet server's answer isn't one this machine knows ({:?})",
                a.outcome
            )),
            Err(e) => Sent::NoAnswer(format!("the fleet server's answer couldn't be read ({e})")),
        },
        Err(e) => Sent::NoAnswer(e.to_string()),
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
        let mut a = record_of(&c);
        a.at_ms = crate::util::now_ms();
        if used_up {
            a.handed = token_hash(c.cred.refresh_token.as_deref());
        }
        record_name(&state_dir, &profile, a)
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
            "restored" => format!("{label}: the fleet server never took it: its sign-in is back in Claude Code's store"),
            "restored-unasked" => format!("{label}: its sign-in is back in Claude Code's store without asking the fleet server (if the broker had taken it, it is used up: sign in again with /mcp)"),
            "already" => format!("{label}: the broker already had a working sign-in; this machine uses it now (pooltime agent mcp use --skip {} stops using the broker for it here)", label.split(' ').next().unwrap_or(label)),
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
