//! Brokered MCP servers on this machine: for every name the fleet server signs in to
//! (`pooltime server mcp login`), the agent writes an `mcpServers` entry into its default
//! profile's `.claude.json` that points at the fleet server's proxy, and keeps the upstream
//! from being reached directly.
//!
//! - The entry is `{"type": "http", "url": "<server>/fleet/v1/mcp/<profile>/<name>",
//!   "headersHelper": "<pooltime> agent mcp header --fleet-dir <dir>"}`. Claude Code runs the
//!   helper on each connection and sends the `Authorization` it prints (this machine's fleet
//!   token), so the token is never written into `.claude.json`, and an `Authorization` from a
//!   helper means Claude Code never starts its own OAuth for the server. While the agent's
//!   loopback relay listens, `<server>` is the relay ([`super::mcp_relay`]) and the helper gives
//!   a key only the relay takes.
//! - A plugin's server (Slack's, Linear's `.mcp.json`) is a different source: Claude Code keeps
//!   a user-scope server and a plugin server apart unless they point at the same URL, so the
//!   broker's entry doesn't shadow it. The agent adds `{"serverUrl": "<upstream>"}` to the
//!   profile's `settings.json` `deniedMcpServers` (honoured from user settings), which blocks
//!   whatever would talk to the upstream directly here, the plugin's copy included, and nothing
//!   else.
//! - What a name held before (an entry of the owner's own) is kept in
//!   `<fleet dir>/mcp-broker-<profile>.json` and put back when the name stops being brokered
//!   here (signed out on the server, `pooltime agent mcp use off`, skipped).
//! - Broker entries are machine-local for config sync (their URL names the proxy, and the
//!   laptop, which signs in itself, must not get them); so is `deniedMcpServers` while the agent
//!   has written to it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::fleet::proto::MachineRole;
use crate::fleet::proto::{FLEET_MCP_PREFIX, POOL_MCP_PATH};
use crate::fleet::server::mcp::{repo_segment, valid_name, PROXY_PREFIX};
use crate::fsutil::{atomic_write, Busy, WriteOutcome};

/// The `settings.json` key Claude Code reads MCP denials from.
pub const DENIED_KEY: &str = "deniedMcpServers";
const SERVERS_KEY: &str = "mcpServers";
/// `.claude.json`'s per-project state, whose `mcpServers` is Claude Code's local scope.
const PROJECTS_KEY: &str = "projects";

/// `[mcp_broker]`: whether this machine uses the fleet server's brokered MCP servers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerConfig {
    /// `auto` (the default: on, unless this machine's role is `light`, a laptop that signs in
    /// by itself), `on` or `off`.
    #[serde(rename = "use")]
    pub mode: BrokerMode,
    /// Names this machine keeps signing in to by itself.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skip: Vec<String>,
    /// Move the MCP sign-ins Claude Code makes here into the broker every minute
    /// (`pooltime agent mcp adopt --auto on`): the seed machine, where the owner signs in.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub adopt: bool,
}

impl BrokerConfig {
    pub fn is_default(&self) -> bool {
        *self == BrokerConfig::default()
    }

    /// Whether brokered names are used on a machine of `role`.
    pub fn enabled(&self, role: MachineRole) -> bool {
        match self.mode {
            BrokerMode::Auto => role != MachineRole::Light,
            BrokerMode::On => true,
            BrokerMode::Off => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum BrokerMode {
    #[default]
    Auto,
    On,
    Off,
}

/// The proxy URL of `profile`'s `name` on the fleet server at `server`.
pub fn broker_url(server: &str, profile: &str, name: &str) -> String {
    format!(
        "{}{PROXY_PREFIX}{profile}/{name}",
        server.trim_end_matches('/')
    )
}

/// The proxy URL of `profile`'s `name` bound to `repo` on the fleet server at `server`.
pub fn broker_repo_url(server: &str, profile: &str, name: &str, repo: &str) -> String {
    format!(
        "{}/repo/{}",
        broker_url(server, profile, name),
        repo_segment(repo)
    )
}

/// Whether an `mcpServers` entry points at a fleet server's MCP proxy (on any machine). A
/// repo-bound entry (`…/repo/<key>`) is one too, so config sync keeps it machine-local in
/// whichever scope it sits.
pub fn is_broker_entry(v: &Value) -> bool {
    v.get("url")
        .and_then(Value::as_str)
        .is_some_and(|u| u.contains(PROXY_PREFIX))
        && v.get("headersHelper").is_some()
}

/// The `headersHelper` command: this machine's `pooltime`, told where the agent's config is.
pub fn header_command(bin: &Path, fleet_dir: &Path) -> String {
    format!(
        "{} agent mcp header --fleet-dir {}",
        crate::util::shell_quote(&bin.to_string_lossy()),
        crate::util::shell_quote(&fleet_dir.to_string_lossy())
    )
}

fn entry(url: &str, helper: &str) -> Value {
    json!({ "type": "http", "url": url, "headersHelper": helper })
}

/// One scope's record: the names the agent points at the broker there, what each held before,
/// the entry it last wrote for each, and the names it let go because the owner changed their
/// entry there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Scope {
    names: Vec<String>,
    prior: BTreeMap<String, Value>,
    written: BTreeMap<String, Value>,
    released: Vec<String>,
    /// A project scope only: the agent made `projects[<path>]` itself (Claude Code hadn't
    /// opened the folder yet), so it goes again once nothing else is in it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    made_project: bool,
    /// A project scope only: the agent made its `mcpServers`, so an empty one goes again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    made_servers: bool,
}

impl Scope {
    fn is_empty(&self) -> bool {
        *self == Scope::default()
    }

    /// Take back the names let go here; whether there were any.
    fn clear_released(&mut self) -> bool {
        if self.released.is_empty() {
            return false;
        }
        // The next pass brokers them afresh, keeping the entry the owner made as what to give
        // back.
        let gone = std::mem::take(&mut self.released);
        self.names.retain(|n| !gone.contains(n));
        for n in &gone {
            self.written.remove(n);
            self.prior.remove(n);
        }
        true
    }
}

/// What the agent wrote: the user scope's record (flat, as before repo-bound sign-ins), the deny
/// entries it added (never one the owner had), and a record per project path whose local scope
/// holds repo-bound entries.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Written {
    names: Vec<String>,
    prior: BTreeMap<String, Value>,
    denied: Vec<String>,
    written: BTreeMap<String, Value>,
    released: Vec<String>,
    /// `projects[<path>]` of `.claude.json`: the repo-bound entries written there.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    projects: BTreeMap<String, Scope>,
}

impl Written {
    fn user(&self) -> Scope {
        Scope {
            names: self.names.clone(),
            prior: self.prior.clone(),
            written: self.written.clone(),
            released: self.released.clone(),
            ..Scope::default()
        }
    }

    fn set_user(&mut self, s: Scope) {
        self.names = s.names;
        self.prior = s.prior;
        self.written = s.written;
        self.released = s.released;
    }
}

fn written_file(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir.join(format!("mcp-broker-{profile}.json"))
}

fn load(state_dir: &Path, profile: &str) -> Written {
    std::fs::read(written_file(state_dir, profile))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(state_dir: &Path, profile: &str, w: &Written) -> Result<()> {
    crate::fsutil::create_private_dir(state_dir)?;
    atomic_write(
        &written_file(state_dir, profile),
        &serde_json::to_vec_pretty(w)?,
        0o600,
    )?;
    Ok(())
}

/// The names the agent points at the broker in `profile`'s user scope now.
pub fn brokered_here(state_dir: &Path, profile: &str) -> Vec<String> {
    load(state_dir, profile).names
}

/// The repo-bound names the agent points at the broker in `profile` now: (project path, name).
pub fn brokered_in_projects(state_dir: &Path, profile: &str) -> Vec<(String, String)> {
    load(state_dir, profile)
        .projects
        .into_iter()
        .flat_map(|(p, s)| s.names.into_iter().map(move |n| (p.clone(), n)))
        .collect()
}

/// The brokered names this machine let go because their entry was changed here (user scope).
pub fn released_here(state_dir: &Path, profile: &str) -> Vec<String> {
    load(state_dir, profile).released
}

/// The repo-bound names let go in a project because their entry was changed there.
pub fn released_in_projects(state_dir: &Path, profile: &str) -> Vec<(String, String)> {
    load(state_dir, profile)
        .projects
        .into_iter()
        .flat_map(|(p, s)| s.released.into_iter().map(move |n| (p.clone(), n)))
        .collect()
}

/// Take the broker back for names let go after an edit here (`pooltime agent mcp use`), in
/// every scope, the pool's MCP entry and the fleet MCP entry.
pub fn clear_released(state_dir: &Path, profile: &str) -> Result<()> {
    let mut w = load(state_dir, profile);
    let mut user = w.user();
    let mut changed = user.clear_released();
    w.set_user(user);
    for s in w.projects.values_mut() {
        changed |= s.clear_released();
    }
    if changed {
        save(state_dir, profile, &w)?;
    }
    let mut p = load_pool(state_dir, profile);
    if p.released {
        p.released = false;
        save_pool(state_dir, profile, &p)?;
    }
    let mut f = load_fleet(state_dir, profile);
    if f.released {
        f.released = false;
        save_state(state_dir, &fleet_file(state_dir, profile), &f)?;
    }
    Ok(())
}

/// Dotted settings keys config sync must keep on this machine: `deniedMcpServers` while the
/// agent has denied upstreams in it (they are this machine's choice, not the laptop's).
pub fn local_keys(state_dir: &Path, profile: &str) -> Vec<String> {
    if load(state_dir, profile).denied.is_empty() {
        Vec::new()
    } else {
        vec![DENIED_KEY.to_owned()]
    }
}

/// One brokered server as this machine uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub name: String,
    /// The upstream's URL (denied here so nothing reaches it directly).
    pub upstream: String,
}

/// A brokered server bound to one repo (a project-scoped server from that repo's tracked
/// `.mcp.json`): its entry goes into the local scope of that repo's projects only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoWanted {
    pub name: String,
    pub upstream: String,
    /// Config sync's key of the repo (`git__host__owner__repo`).
    pub repo: String,
    /// This machine's checkouts of the repo, each as Claude Code keys its local scope
    /// ([`local_scope_root`]): a git checkout's main worktree root (a session in a linked
    /// worktree or a subfolder uses that key too), a plain folder's own path. Only a plain
    /// folder's (`path__…`, not the repo roots folder `path__.`) projects below it get the
    /// entry too, unless they are in a git repo of their own.
    pub roots: Vec<PathBuf>,
}

/// Where Claude Code keeps the local scope of sessions in `dir` (`projects[<key>]` of
/// `.claude.json`), checked live: in a git checkout its main worktree's root (a linked
/// worktree's sessions and a subfolder's use it too; trust is keyed there as well; a linked
/// worktree of a bare repo, `app.git`, uses the bare repo's folder), outside git the folder
/// itself. A physical path: symlinks resolved, case as on disk. `None` for a folder that doesn't
/// exist, and for a plain-folder key (`path__…`, a repo with no origin) of a folder inside a git
/// repo rather than at its top (its sessions use the repo's key, which would bind the whole
/// repo).
pub fn local_scope_root(dir: &Path, repo_key: &str) -> Option<PathBuf> {
    let dir = std::fs::canonicalize(dir).ok()?;
    let git = |args: &[&str]| {
        crate::fleet::git::git(&dir, args)
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let Some(common) = git(&["rev-parse", "--git-common-dir"]) else {
        return Some(dir);
    };
    // A repo with no origin has a plain-folder key: delivered at its top only.
    if !repo_key.starts_with("git__") && git(&["rev-parse", "--show-prefix"]).is_some() {
        return None;
    }
    let common = std::fs::canonicalize(dir.join(common)).ok()?;
    if common.file_name().is_some_and(|n| n == ".git") {
        return common.parent().map(Path::to_path_buf);
    }
    let own =
        git(&["rev-parse", "--git-dir"]).and_then(|g| std::fs::canonicalize(dir.join(g)).ok());
    if own.as_ref() != Some(&common) {
        // A linked worktree of a bare repo (or one whose git dir isn't `.git`): Claude Code
        // keys it at the common git dir itself.
        return Some(common);
    }
    // The main checkout of a repo whose git dir lives elsewhere: its own top level.
    git(&["rev-parse", "--show-toplevel"]).and_then(|t| std::fs::canonicalize(t).ok())
}

/// The fleet's agreed entries for give-back, mirroring config sync: `user` is the shared
/// `mcpServers` as last agreed (see [`crate::fleet::agent::sync::agreed_mcp_servers`]);
/// `projects`, given a project path on this machine, its shared `projects[<path>].mcpServers`
/// once config sync shares project entries. A name given back takes the agreed entry (with
/// this machine's own fields from before) when there is one, else what it held before.
#[derive(Clone, Copy, Default)]
pub struct Agreed<'a> {
    pub user: Option<&'a Map<String, Value>>,
    pub projects: Option<ProjectAgreed<'a>>,
}

/// A project path on this machine → the fleet's agreed `mcpServers` there, if any.
pub type ProjectAgreed<'a> = &'a dyn Fn(&str) -> Option<Map<String, Value>>;

/// Where a profile's files are.
pub struct Place<'a> {
    pub claude_json: &'a Path,
    pub settings: &'a Path,
    pub state_dir: &'a Path,
    pub profile: &'a str,
    /// Upstream URLs whose deny entries stay even with nothing brokered for them (a used-up
    /// sign-in Claude Code still holds: [`crate::fleet::agent::adopt::still_held_copies`]).
    pub keep_denied: &'a [String],
    /// What its writes do while Claude Code is saving the same file.
    pub busy: Busy,
}

/// What [`apply`] left: the names pointed at the broker, and those let go after an edit here
/// (user scope), and the same as (project path, name) for repo-bound ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub names: Vec<String>,
    pub released: Vec<String>,
    pub projects: Vec<(String, String)>,
    pub projects_released: Vec<(String, String)>,
}

/// The deny entry for `upstream`: its normalised URL (Claude Code matches scheme, host case and
/// a trailing slash loosely, the host literally and a port-less pattern on the default port only).
pub fn deny_url(upstream: &str) -> Option<String> {
    crate::fleet::server::mcp::normalize_url(upstream)
}

/// Every deny entry written for `upstream`: the normalised URL with and without a trailing
/// slash (Claude Code's matching of a slash on one side only isn't proven both ways), and the
/// URL exactly as signed in when that differs (a query, upper case).
pub fn deny_urls(upstream: &str) -> Vec<String> {
    let Some(n) = deny_url(upstream) else {
        return Vec::new();
    };
    let mut v = vec![n.clone(), format!("{n}/")];
    if !v.iter().any(|x| x == upstream) {
        v.push(upstream.to_owned());
    }
    v
}

/// Whether a server at `url` is caught by the deny entries for `upstream` (the comparison
/// `pooltime agent mcp list` and the plugin warning use).
pub fn denied_by(url: &str, upstream: &str) -> bool {
    deny_url(url).is_some() && deny_url(url) == deny_url(upstream)
}

/// One scope's pass: what it brokers, what each name held before, and what it lets go.
struct Plan {
    before: Scope,
    /// The entries to write, by name (released ones left out).
    want: Vec<(String, Value)>,
    names: Vec<String>,
    prior: BTreeMap<String, Value>,
    released: Vec<String>,
    /// The helper entries count as the broker's with: an entry pointing at the same URL with
    /// this helper is the agent's (a moved binary rewrites it).
    helper: String,
}

impl Plan {
    /// What the agent would write for `n` now: the wanted entry, or (for a name given back) the
    /// one it wrote last, with today's helper.
    fn expect(&self, n: &str) -> Option<Value> {
        if let Some((_, e)) = self.want.iter().find(|(w, _)| w == n) {
            return Some(e.clone());
        }
        let url = self.before.written.get(n)?.get("url")?.as_str()?;
        Some(entry(url, &self.helper))
    }

    /// Whether `cur` (the entry `n` has now) is the agent's.
    fn ours(&self, n: &str, cur: Option<&Value>) -> bool {
        match cur {
            Some(c) => self.before.written.get(n) == Some(c) || self.expect(n).as_ref() == Some(c),
            None => false,
        }
    }

    /// Plan one scope: `current` is its `mcpServers` now (`exists`: the scope is there at all,
    /// so a missing entry is an owner's deletion), `wanted` the entries to point at the broker.
    fn new(
        before: Scope,
        current: &Map<String, Value>,
        exists: bool,
        wanted: Vec<(String, Value)>,
        helper: &str,
    ) -> Plan {
        let mut p = Plan {
            before,
            want: wanted,
            names: Vec::new(),
            prior: BTreeMap::new(),
            released: Vec::new(),
            helper: helper.to_owned(),
        };
        // A release lasts while the name stays brokered.
        let mut released: Vec<String> = p
            .before
            .released
            .iter()
            .filter(|n| p.want.iter().any(|(w, _)| w == *n))
            .cloned()
            .collect();
        for n in &p.before.names {
            // A name with no `written` entry was saved before a write that never happened (a
            // crash or a failed write): what is there is still the prior, not an owner's edit.
            if !exists
                || !p.before.written.contains_key(n)
                || released.contains(n)
                || !p.want.iter().any(|(w, _)| w == n)
            {
                continue;
            }
            if !p.ours(n, current.get(n)) {
                tracing::warn!(server = %n, "mcp broker: its entry was changed here; this machine keeps that and stops using the broker for it (pooltime agent mcp use takes it back)");
                released.push(n.clone());
            }
        }
        p.want.retain(|(n, _)| !released.contains(n));
        p.names = p.want.iter().map(|(n, _)| n.clone()).collect();
        // What each newly brokered name held, unless it was already the broker's.
        let mut prior = p.before.prior.clone();
        for n in p.names.iter().filter(|n| !p.before.names.contains(n)) {
            if let Some(x) = current.get(n) {
                if !is_broker_entry(x) {
                    prior.insert(n.clone(), x.clone());
                }
            }
        }
        p.prior = prior;
        p.released = released;
        p
    }

    /// The record saved before the write: old and new names together, only releases already
    /// on record. `written` changes only once the write has happened ([`Plan::after`]): an
    /// entry recorded before it would make a failed write look like the owner's edit on the
    /// next pass.
    fn during(&self) -> Scope {
        let mut d = Scope {
            names: self.before.names.clone(),
            prior: self.prior.clone(),
            written: self.before.written.clone(),
            released: self.before.released.clone(),
            made_project: self.before.made_project,
            made_servers: self.before.made_servers,
        };
        for (n, _) in &self.want {
            if !d.names.contains(n) {
                d.names.push(n.clone());
            }
        }
        d
    }

    /// The record once written.
    fn after(&self) -> Scope {
        let mut prior = self.prior.clone();
        prior.retain(|k, _| self.names.contains(k));
        // Once nothing is brokered there, what the agent made has gone with the last entry.
        let left = !self.names.is_empty();
        Scope {
            names: self.names.clone(),
            prior,
            written: self.want.iter().cloned().collect(),
            released: self.released.clone(),
            made_project: left && self.before.made_project,
            made_servers: left && self.before.made_servers,
        }
    }

    /// Give back the names no longer wanted (only an entry that is still the agent's: one the
    /// owner changed stays as it is) and write the wanted ones, in `servers`. `give_back`: what a
    /// name given back becomes (from what it held before). Whether anything changed.
    fn write(
        &self,
        servers: &mut Map<String, Value>,
        give_back: impl Fn(&str, Option<&Value>) -> Option<Value>,
    ) -> bool {
        let mut changed = false;
        for n in self.before.names.iter().filter(|n| !self.names.contains(n)) {
            if self.released.contains(n) || !self.ours(n, servers.get(n)) {
                continue;
            }
            match give_back(n, self.prior.get(n)) {
                Some(x) => {
                    servers.insert(n.clone(), x);
                }
                None => {
                    servers.shift_remove(n);
                }
            }
            changed = true;
        }
        for (n, e) in &self.want {
            if servers.get(n) != Some(e) {
                servers.insert(n.clone(), e.clone());
                changed = true;
            }
        }
        changed
    }
}

/// The project keys a grant bound to `repo` at `root` goes into: `root` itself and, for a plain
/// folder (`path__…`, never the repo roots folder `path__.`), the projects Claude Code keeps
/// below it that aren't in a git repo of their own (a session there uses that repo's key).
fn project_keys(projects: &Map<String, Value>, root: &Path, repo: &str) -> Vec<String> {
    let root_s = root.to_string_lossy();
    let root_s = root_s.trim_end_matches('/');
    let mut out = vec![root_s.to_owned()];
    if !repo.starts_with("path__") || repo == "path__." {
        return out;
    }
    for k in projects.keys() {
        if !k.strip_prefix(root_s).is_some_and(|r| r.starts_with('/')) || out.contains(k) {
            continue;
        }
        let nested = Path::new(k)
            .ancestors()
            .take_while(|a| *a != root)
            .any(|a| a.join(".git").exists());
        if !nested {
            out.push(k.clone());
        }
    }
    out
}

/// Point exactly `wanted` at the broker (`server`'s proxy, authenticated by `helper`) in the
/// profile at `place`'s user scope, and give back names pointed there earlier and no longer
/// wanted. Repo-bound ones given earlier are given back too ([`apply_all`] with none).
pub fn apply(
    place: &Place,
    server: &str,
    helper: &str,
    wanted: &[Wanted],
    agreed: Option<&Map<String, Value>>,
) -> Result<Applied> {
    apply_all(
        place,
        server,
        helper,
        wanted,
        &[],
        Agreed {
            user: agreed,
            projects: None,
        },
    )
}

/// Point exactly `wanted` (user scope) and `repo_wanted` (the local scope of each checkout of
/// their repo, `projects[<path>].mcpServers`, which outranks a project `.mcp.json` server of the
/// same name) at the broker, and give back what was pointed there earlier and is no longer
/// wanted.
///
/// - A user-scope name given back takes the fleet's agreed entry when config sync has one
///   (`agreed`: the shared `mcpServers` as last agreed), with this machine's own fields from
///   before; else what it held before; else it goes. So un-brokering never deletes, nor rolls
///   back, an entry the other machines have. A repo-bound one takes what it held before, or
///   goes.
/// - An entry the owner changed while brokered (neither the one last written nor the one to
///   write) is never overwritten: the name is let go in that scope (`released`) until
///   `pooltime agent mcp use`.
/// - Deny entries are normalised; one the owner already had is never taken over or removed.
///
/// The state file is saved (old and new together) before any profile file changes.
pub fn apply_all(
    place: &Place,
    server: &str,
    helper: &str,
    wanted: &[Wanted],
    repo_wanted: &[RepoWanted],
    agreed: Agreed<'_>,
) -> Result<Applied> {
    let _held = hold_entries();
    let before = load(place.state_dir, place.profile);
    let usable = |name: &str, upstream: &str| {
        let ok = valid_name(name) && deny_url(upstream).is_some();
        if !ok {
            tracing::warn!(server = %name, "mcp broker: not used here, its name or URL can't be brokered safely");
        }
        ok
    };
    let wanted: Vec<&Wanted> = wanted
        .iter()
        .filter(|w| usable(&w.name, &w.upstream))
        .collect();
    let repo_wanted: Vec<&RepoWanted> = repo_wanted
        .iter()
        .filter(|w| {
            crate::fleet::server::mcp::valid_repo_key(&w.repo) && usable(&w.name, &w.upstream)
        })
        .collect();
    if wanted.is_empty()
        && repo_wanted.is_empty()
        && place.keep_denied.is_empty()
        && before == Written::default()
    {
        return Ok(Applied::default());
    }
    // A missing file has no entries (and nothing is taken for an owner's edit); one that exists
    // but doesn't parse (half-written by Claude Code) ends the pass with nothing changed.
    let exists = place.claude_json.exists();
    if exists {
        let bytes = std::fs::read(place.claude_json)?;
        anyhow::ensure!(
            serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_ok(),
            "{} doesn't parse (being written?); brokered MCP servers left for the next pass",
            place.claude_json.display()
        );
    }
    let current: Map<String, Value> =
        crate::claude_code::read_top_key(place.claude_json, SERVERS_KEY)
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
    // `projects` is big: read only when a repo-bound entry is or was written.
    let touch_projects = !repo_wanted.is_empty() || !before.projects.is_empty();
    let projects: Map<String, Value> = if touch_projects {
        crate::claude_code::read_top_key(place.claude_json, PROJECTS_KEY)
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    } else {
        Map::new()
    };

    let user = Plan::new(
        before.user(),
        &current,
        exists,
        wanted
            .iter()
            .map(|w| {
                (
                    w.name.clone(),
                    entry(&broker_url(server, place.profile, &w.name), helper),
                )
            })
            .collect(),
        helper,
    );
    // Each project path: the repo-bound entries for the repo it belongs to. Where two grants of
    // one name reach a path (a plain folder's and one of a folder inside it), the one bound
    // deepest wins.
    let mut per_path: BTreeMap<String, Vec<(String, Value, usize)>> = BTreeMap::new();
    let mut upstream_of: BTreeMap<(String, String), String> = BTreeMap::new();
    for w in &repo_wanted {
        let e = entry(
            &broker_repo_url(server, place.profile, &w.name, &w.repo),
            helper,
        );
        for root in &w.roots {
            let depth = root.components().count();
            for path in project_keys(&projects, root, &w.repo) {
                let list = per_path.entry(path.clone()).or_default();
                match list.iter_mut().find(|(n, _, _)| n == &w.name) {
                    Some(have) if have.2 >= depth => continue,
                    Some(have) => *have = (w.name.clone(), e.clone(), depth),
                    None => list.push((w.name.clone(), e.clone(), depth)),
                }
                upstream_of.insert((path, w.name.clone()), w.upstream.clone());
            }
        }
    }
    let mut paths: Vec<String> = per_path.keys().cloned().collect();
    for p in before.projects.keys() {
        if !paths.contains(p) {
            paths.push(p.clone());
        }
    }
    let mut local: Vec<(String, Plan)> = Vec::new();
    for path in paths {
        let present = projects.contains_key(&path);
        let want: Vec<(String, Value)> = per_path
            .remove(&path)
            .unwrap_or_default()
            .into_iter()
            .map(|(n, e, _)| (n, e))
            .collect();
        let mut before_scope = before.projects.get(&path).cloned().unwrap_or_default();
        if !present && want.is_empty() {
            // The project is gone from Claude Code's list (a removed worktree): nothing to give
            // back there, and nothing to remember.
            continue;
        }
        let has_servers = projects
            .get(&path)
            .and_then(|p| p.get(SERVERS_KEY))
            .is_some();
        let cur: Map<String, Value> = projects
            .get(&path)
            .and_then(|p| p.get(SERVERS_KEY))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        // What the agent is about to make, remembered (with the record, before the write) so it
        // goes again with the last entry.
        if !want.is_empty() {
            before_scope.made_project |= !present;
            before_scope.made_servers |= !has_servers;
        }
        local.push((
            path,
            Plan::new(before_scope, &cur, exists && present, want, helper),
        ));
    }

    let mut denied: Vec<String> = Vec::new();
    let mut deny = |upstream: &str| {
        for u in deny_urls(upstream) {
            if !denied.contains(&u) {
                denied.push(u);
            }
        }
    };
    for w in wanted.iter().filter(|w| user.names.contains(&w.name)) {
        deny(&w.upstream);
    }
    for u in place.keep_denied {
        deny(u);
    }
    for (path, plan) in &local {
        for n in &plan.names {
            if let Some(u) = upstream_of.get(&(path.clone(), n.clone())) {
                deny(u);
            }
        }
    }

    let mut during = Written {
        denied: before.denied.clone(),
        ..Written::default()
    };
    during.set_user(user.during());
    for (path, plan) in &local {
        let d = plan.during();
        if !d.is_empty() {
            during.projects.insert(path.clone(), d);
        }
    }
    if during != before {
        save(place.state_dir, place.profile, &during)?;
    }

    // The fleet's agreed entries of each project given anything back (none until config sync
    // shares project entries): read once, as the write below may be retried.
    let agreed_local: BTreeMap<String, Option<Map<String, Value>>> = match agreed.projects {
        Some(f) => local
            .iter()
            .map(|(path, _)| (path.clone(), f(path)))
            .collect(),
        None => BTreeMap::new(),
    };
    let keys: &[&str] = if touch_projects {
        &[SERVERS_KEY, PROJECTS_KEY]
    } else {
        &[SERVERS_KEY]
    };
    let (file, busy) = (place.claude_json, place.busy);
    let out = crate::claude_code::patch_json_keys(file, 0o600, keys, busy, |top| {
        let mut changed = false;
        {
            let servers = top
                .entry(SERVERS_KEY.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(servers) = servers.as_object_mut() {
                changed |= user.write(servers, |n, prior| {
                    crate::fleet::agent::sync::unbroker_entry(n, prior, agreed.user)
                });
            }
        }
        if !local.is_empty() {
            let projects = top
                .entry(PROJECTS_KEY.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(projects) = projects.as_object_mut() {
                for (path, plan) in &local {
                    if plan.want.is_empty() && !projects.contains_key(path) {
                        continue;
                    }
                    let Some(project) = projects
                        .entry(path.clone())
                        .or_insert_with(|| Value::Object(Map::new()))
                        .as_object_mut()
                    else {
                        continue;
                    };
                    let had = project.contains_key(SERVERS_KEY);
                    let Some(servers) = project
                        .entry(SERVERS_KEY.to_owned())
                        .or_insert_with(|| Value::Object(Map::new()))
                        .as_object_mut()
                    else {
                        continue;
                    };
                    let shared = agreed_local.get(path).and_then(Option::as_ref);
                    let wrote = plan.write(servers, |n, prior| {
                        crate::fleet::agent::sync::unbroker_entry(n, prior, shared)
                    });
                    let empty = servers.is_empty();
                    if empty && (!had || (wrote && plan.before.made_servers)) {
                        project.shift_remove(SERVERS_KEY);
                    }
                    changed |= wrote;
                    // A project entry the agent made, with nothing else in it now.
                    if wrote && plan.before.made_project && project.is_empty() {
                        projects.shift_remove(path);
                    }
                }
            }
        }
        changed
    })?;
    anyhow::ensure!(
        out != WriteOutcome::GaveUp,
        ".claude.json kept changing; brokered MCP servers not written"
    );

    // Deny entries: ours are the ones this agent added; an identical one the owner had is theirs.
    let mut ours_now: Vec<String> = Vec::new();
    if place.settings.exists() || !denied.is_empty() {
        let out = crate::claude_code::patch_json_mode(place.settings, 0o644, place.busy, |top| {
            ours_now.clear();
            let had_key = top.contains_key(DENIED_KEY);
            let list = top
                .entry(DENIED_KEY.to_owned())
                .or_insert_with(|| Value::Array(Vec::new()));
            let Some(list) = list.as_array_mut() else {
                return false;
            };
            let is = |v: &Value, u: &str| {
                v.as_object().is_some_and(|o| o.len() == 1)
                    && v.get("serverUrl").and_then(Value::as_str) == Some(u)
            };
            let n0 = list.len();
            list.retain(|v| {
                !before
                    .denied
                    .iter()
                    .any(|u| !denied.contains(u) && is(v, u))
            });
            let mut changed = list.len() != n0;
            for u in &denied {
                if list.iter().any(|v| is(v, u)) {
                    if before.denied.contains(u) {
                        ours_now.push(u.clone());
                    }
                } else {
                    list.push(json!({ "serverUrl": u }));
                    ours_now.push(u.clone());
                    changed = true;
                }
            }
            if list.is_empty() {
                top.shift_remove(DENIED_KEY);
                changed |= had_key && n0 > 0;
            }
            changed
        })?;
        anyhow::ensure!(
            out != WriteOutcome::GaveUp,
            "settings.json kept changing; MCP denials not written"
        );
    }

    let mut after = Written {
        denied: ours_now,
        ..Written::default()
    };
    after.set_user(user.after());
    let mut applied = Applied {
        names: user.names.clone(),
        released: user.released.clone(),
        ..Applied::default()
    };
    for (path, plan) in &local {
        let a = plan.after();
        for n in &a.names {
            applied.projects.push((path.clone(), n.clone()));
        }
        for n in &a.released {
            applied.projects_released.push((path.clone(), n.clone()));
        }
        if !a.is_empty() {
            after.projects.insert(path.clone(), a);
        }
    }
    if after != during {
        save(place.state_dir, place.profile, &after)?;
    }
    Ok(applied)
}

/// The `mcpServers` entry for the pool's MCP through the fleet server (`server`'s
/// [`POOL_MCP_PATH`], authenticated by `helper`), under the pool's own name.
pub fn pool_entry(server: &str, helper: &str) -> Value {
    entry(
        &format!("{}{POOL_MCP_PATH}", server.trim_end_matches('/')),
        helper,
    )
}

/// Whether an `mcpServers` entry is the fleet server's pool MCP (on any machine).
pub fn is_pool_entry(v: &Value) -> bool {
    v.get("url")
        .and_then(Value::as_str)
        .is_some_and(|u| u.ends_with(POOL_MCP_PATH))
        && v.get("headersHelper").is_some()
}

/// What the agent did with the pool's MCP entry: the entry it wrote (none: it writes none
/// now), whether the owner took the name over (changed or deleted the agent's entry: left
/// alone until `pooltime agent mcp use`), and why there is none, for `pooltime agent doctor`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PoolState {
    pub written: Option<Value>,
    pub released: bool,
    /// `None` while the entry is written (or the broker isn't used here).
    pub why_not: Option<String>,
}

fn pool_file(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir.join(format!("mcp-pool-{profile}.json"))
}

/// What [`apply_pool`] last left in `profile`.
pub fn load_pool(state_dir: &Path, profile: &str) -> PoolState {
    load_state(&pool_file(state_dir, profile))
}

fn save_pool(state_dir: &Path, profile: &str, s: &PoolState) -> Result<()> {
    save_state(state_dir, &pool_file(state_dir, profile), s)
}

/// Write the pool's MCP entry (`want`), or take the agent's out again (`None`, saying
/// `why_not`), in the profile at `place`'s user scope. A `pooltime` entry that isn't the
/// agent's (a pool on this machine, `pooltime connect --mcp`) is never touched; one the owner
/// changed or deleted after the agent wrote it stays that way until `pooltime agent mcp use`.
/// A `.claude.json` that doesn't parse ends the pass with nothing changed. What it leaves.
pub fn apply_pool(
    place: &Place,
    want: Option<Value>,
    why_not: Option<String>,
) -> Result<PoolState> {
    apply_owned(
        place,
        &Owned {
            name: crate::claude_code::mcp::MCP_SERVER_NAME,
            file: pool_file(place.state_dir, place.profile),
            what: "the pool's MCP entry",
            theirs: "this machine has its own pooltime MCP entry (a pool here)",
            is_kind: is_pool_entry,
        },
        want,
        why_not,
    )
}

/// The name of the fleet server's own MCP (`fleet_start`, `fleet_machines`) in `mcpServers`.
pub const FLEET_MCP_NAME: &str = "pooltime-fleet";

/// The `mcpServers` entry for the fleet server's own MCP for `profile`
/// ([`FLEET_MCP_PREFIX`]`<profile>`, authenticated by `helper`).
pub fn fleet_entry(server: &str, profile: &str, helper: &str) -> Value {
    entry(
        &format!(
            "{}{FLEET_MCP_PREFIX}{profile}",
            server.trim_end_matches('/')
        ),
        helper,
    )
}

/// Whether an `mcpServers` entry is a fleet server's own MCP (on any machine).
pub fn is_fleet_entry(v: &Value) -> bool {
    v.get("url")
        .and_then(Value::as_str)
        .is_some_and(|u| u.contains(FLEET_MCP_PREFIX))
        && v.get("headersHelper").is_some()
}

fn fleet_file(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir.join(format!("mcp-fleet-{profile}.json"))
}

/// What [`apply_fleet`] last left in `profile`.
pub fn load_fleet(state_dir: &Path, profile: &str) -> PoolState {
    load_state(&fleet_file(state_dir, profile))
}

/// Forget what [`apply_fleet`] left in `profile`, once its entry is out: also that the owner took it out.
pub fn forget_fleet(state_dir: &Path, profile: &str) -> Result<()> {
    match std::fs::remove_file(fleet_file(state_dir, profile)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Write the fleet server's own MCP entry ([`FLEET_MCP_NAME`], `want`) or take the agent's out
/// again (`None`: peers off here, or the server pinned), like [`apply_pool`]: an entry of the
/// owner's under the name is never touched, and one they changed or deleted after the agent
/// wrote it stays theirs until `pooltime agent mcp use`.
pub fn apply_fleet(place: &Place, want: Option<Value>) -> Result<PoolState> {
    apply_owned(
        place,
        &Owned {
            name: FLEET_MCP_NAME,
            file: fleet_file(place.state_dir, place.profile),
            what: "the fleet MCP entry",
            theirs: "this profile has its own pooltime-fleet MCP entry",
            is_kind: is_fleet_entry,
        },
        want,
        None,
    )
}

/// One user-scope `mcpServers` name the agent owns while it wrote it ([`apply_owned`]).
struct Owned<'a> {
    name: &'a str,
    /// Its record ([`PoolState`]).
    file: PathBuf,
    /// For messages.
    what: &'a str,
    /// `why_not` when an entry not the agent's holds the name.
    theirs: &'a str,
    /// Whether an entry is one the agent writes (on any machine).
    is_kind: fn(&Value) -> bool,
}

/// Held while an `mcpServers` entry of the agent's and its record of it change together.
static ENTRIES: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn hold_entries() -> std::sync::MutexGuard<'static, ()> {
    ENTRIES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Point the agent's entries in `place`'s profile that name `from` at `to` instead (the fleet
/// server and the loopback relay, either way), and its records of them, without asking the
/// server: the relay stopped or started listening, or an older agent takes over.
/// It may have to wait for another pass.
pub fn repoint(place: &Place, from: &str, to: &str) -> Result<()> {
    let (from, to) = (from.trim_end_matches('/'), to.trim_end_matches('/'));
    // `v` at `to`, when it is an entry at `from`.
    let moved = |v: &Value| {
        let rest = v.get("url")?.as_str()?.strip_prefix(from)?;
        let mut v = v.clone();
        v["url"] = json!(rest.starts_with('/').then(|| format!("{to}{rest}"))?);
        Some(v)
    };
    let _held = hold_entries();
    let mut record = load(place.state_dir, place.profile);
    let files = [
        pool_file(place.state_dir, place.profile),
        fleet_file(place.state_dir, place.profile),
    ];
    let mut single = files.map(|f| (load_state(&f), f));
    // Only what is still as the agent wrote it, by name and scope: an entry changed since is the
    // owner's.
    let change = |servers: Option<&mut Value>, name: &str, written: &Value| -> bool {
        let Some(cur) = servers.and_then(|s| s.get_mut(name)) else {
            return false;
        };
        match moved(written).filter(|_| *cur == *written) {
            Some(new) => {
                *cur = new;
                true
            }
            None => false,
        }
    };
    if place.claude_json.exists() {
        let mut keys = vec![SERVERS_KEY];
        // Big: read only when something was written there.
        if !record.projects.is_empty() {
            keys.push(PROJECTS_KEY);
        }
        let file = place.claude_json;
        let out = crate::claude_code::patch_json_keys(file, 0o600, &keys, place.busy, |top| {
            let mut changed = false;
            for (n, w) in &record.written {
                changed |= change(top.get_mut(SERVERS_KEY), n, w);
            }
            let names = [crate::claude_code::mcp::MCP_SERVER_NAME, FLEET_MCP_NAME];
            for ((state, _), n) in single.iter().zip(names) {
                if let Some(w) = &state.written {
                    changed |= change(top.get_mut(SERVERS_KEY), n, w);
                }
            }
            for (path, scope) in &record.projects {
                for (n, w) in &scope.written {
                    let servers = top
                        .get_mut(PROJECTS_KEY)
                        .and_then(|p| p.get_mut(path))
                        .and_then(|p| p.get_mut(SERVERS_KEY));
                    changed |= change(servers, n, w);
                }
            }
            changed
        })?;
        // The records say what is in the file: left alone, the next pass finds its entries.
        anyhow::ensure!(
            !matches!(out, WriteOutcome::GaveUp),
            "{} kept changing; left for the next pass",
            place.claude_json.display()
        );
    }
    let scopes = record.projects.values_mut().map(|s| &mut s.written);
    for w in scopes
        .chain([&mut record.written])
        .flat_map(|m| m.values_mut())
    {
        if let Some(new) = moved(w) {
            *w = new;
        }
    }
    if record != Written::default() {
        save(place.state_dir, place.profile, &record)?;
    }
    for (state, file) in &mut single {
        if let Some(new) = state.written.as_ref().and_then(moved) {
            state.written = Some(new);
            save_state(place.state_dir, file, state)?;
        }
    }
    Ok(())
}

fn load_state(file: &Path) -> PoolState {
    std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_state(state_dir: &Path, file: &Path, s: &PoolState) -> Result<()> {
    crate::fsutil::create_private_dir(state_dir)?;
    atomic_write(file, &serde_json::to_vec_pretty(s)?, 0o600)?;
    Ok(())
}

fn apply_owned(
    place: &Place,
    o: &Owned,
    want: Option<Value>,
    why_not: Option<String>,
) -> Result<PoolState> {
    let _held = hold_entries();
    let before = load_state(&o.file);
    if want.is_none() && before.written.is_none() && before.why_not == why_not {
        return Ok(before);
    }
    if place.claude_json.exists() {
        let bytes = std::fs::read(place.claude_json)?;
        anyhow::ensure!(
            serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_ok(),
            "{} doesn't parse (being written?); {} left for the next pass",
            place.claude_json.display(),
            o.what
        );
    }
    let name = o.name;
    let current = crate::claude_code::read_top_key(place.claude_json, SERVERS_KEY)
        .and_then(|v| v.get(name).cloned());
    let ours = |cur: &Value| {
        before.written.as_ref() == Some(cur)
            || ((o.is_kind)(cur)
                && want
                    .as_ref()
                    .is_some_and(|w| w.get("url") == cur.get("url")))
    };
    let mut next = PoolState {
        written: None,
        released: before.released,
        why_not: why_not.clone(),
    };
    // The agent's entry changed or gone since it wrote it: the owner's call.
    if before.written.is_some() && !current.as_ref().is_some_and(ours) {
        if !next.released {
            tracing::warn!("mcp: {} was changed here; this machine keeps that (pooltime agent mcp use takes it back)", o.what);
        }
        next.released = true;
    }
    let write = match (&want, &current) {
        _ if next.released => None,
        (Some(w), None) => Some(Some(w.clone())),
        (Some(w), Some(c)) if ours(c) => (c != w).then(|| Some(w.clone())),
        (Some(_), Some(_)) => {
            next.why_not = Some(o.theirs.into());
            None
        }
        (None, Some(c)) if before.written.as_ref() == Some(c) || ours(c) => Some(None),
        (None, _) => None,
    };
    if !next.released {
        if let (Some(w), true) = (&want, next.why_not.is_none()) {
            next.written = Some(w.clone());
        }
    }
    if let Some(change) = write {
        // `written` is recorded only after the write: recorded before a write that then failed,
        // the missing entry would look like the owner's deletion next pass. A crash after the
        // write is still fine: an entry at the wanted URL counts as the agent's.
        let (file, keys, busy) = (place.claude_json, &[SERVERS_KEY], place.busy);
        let out = crate::claude_code::patch_json_keys(file, 0o600, keys, busy, |top| {
            let servers = top
                .entry(SERVERS_KEY.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(servers) = servers.as_object_mut() else {
                return false;
            };
            match &change {
                Some(w) => match servers.get(name) {
                    // Someone wrote one meanwhile.
                    Some(c) if !ours(c) => false,
                    Some(c) if c == w => false,
                    _ => {
                        servers.insert(name.to_owned(), w.clone());
                        true
                    }
                },
                None => match servers.get(name) {
                    Some(c) if ours(c) => {
                        servers.shift_remove(name);
                        true
                    }
                    _ => false,
                },
            }
        })?;
        anyhow::ensure!(
            out != WriteOutcome::GaveUp,
            ".claude.json kept changing; {} not written",
            o.what
        );
    }
    if next != before {
        save_state(place.state_dir, &o.file, &next)?;
    }
    Ok(next)
}

/// The MCP entries config sync keeps on this machine only because a credential is written out
/// in them: (project path or `None` for user scope, name), names only. They reach the other
/// machines once the credential is a `${VAR}` reference and the value a fleet secret
/// (`pooltime server secret set VAR`).
pub fn held_local(claude_json: &Path) -> Vec<(Option<String>, String)> {
    let held = |m: &Map<String, Value>| -> Vec<String> {
        m.iter()
            .filter(|(n, v)| crate::fleet::agent::sync::held_for_credential(n, v))
            .map(|(n, _)| n.clone())
            .collect()
    };
    let mut out: Vec<(Option<String>, String)> = Vec::new();
    if let Some(Value::Object(m)) = crate::claude_code::read_top_key(claude_json, SERVERS_KEY) {
        out.extend(held(&m).into_iter().map(|n| (None, n)));
    }
    if let Some(Value::Object(projects)) =
        crate::claude_code::read_top_key(claude_json, PROJECTS_KEY)
    {
        for (p, v) in &projects {
            if let Some(m) = v.get(SERVERS_KEY).and_then(Value::as_object) {
                out.extend(held(m).into_iter().map(|n| (Some(p.clone()), n)));
            }
        }
    }
    out
}

/// The servers in `folders`' `.mcp.json` that the deny entries the agent wrote keep from
/// connecting on this machine (Claude Code checks the deny list before loading any server, from
/// every scope, and drops a denied one without a word): (folder, name), each folder once. A name
/// the broker serves itself, at user scope or in that folder's local scope, outranks the
/// `.mcp.json` server and isn't lost.
pub fn denied_project_servers(
    state_dir: &Path,
    profile: &str,
    folders: &[PathBuf],
) -> Vec<(PathBuf, String)> {
    let state = load(state_dir, profile);
    let denied: Vec<String> = state.denied.iter().filter_map(|u| deny_url(u)).collect();
    if denied.is_empty() {
        return Vec::new();
    }
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    for f in folders {
        let dir = std::fs::canonicalize(f).unwrap_or_else(|_| f.clone());
        if seen.contains(&dir) {
            continue;
        }
        seen.push(dir.clone());
        let Some(servers) = std::fs::read(dir.join(".mcp.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v.get(SERVERS_KEY).and_then(Value::as_object).cloned())
        else {
            continue;
        };
        // The local scope sessions in this folder use (the repo's root, for a worktree).
        let key = local_scope_root(&dir, "git__")
            .unwrap_or_else(|| dir.clone())
            .to_string_lossy()
            .into_owned();
        let served = |n: &str| {
            state.names.iter().any(|x| x == n)
                || state
                    .projects
                    .get(&key)
                    .is_some_and(|s| s.names.iter().any(|x| x == n))
        };
        for (n, v) in &servers {
            let url = v.get("url").and_then(Value::as_str).and_then(deny_url);
            if url.is_some_and(|u| denied.contains(&u)) && !served(n) {
                out.push((dir.clone(), n.clone()));
            }
        }
    }
    out
}

/// What `pooltime agent mcp header` prints for Claude Code: for the agent's loopback `relay`, the
/// key it takes ([`super::mcp_relay::local_key`]); for the fleet `server` itself, the fleet token.
/// Only for a request to the MCP endpoints of one of the two (`server_url`, which Claude Code puts
/// in `CLAUDE_CODE_MCP_SERVER_URL`), so the helper can't be pointed elsewhere. For the fleet's own
/// MCP server also `session`, the one it is asked for.
pub fn header_json(
    server: &str,
    relay: &str,
    relay_key: impl FnOnce() -> Result<String>,
    token: &str,
    server_url: Option<&str>,
    session: Option<&str>,
) -> Result<String> {
    let at_relay = server_url
        .and_then(|u| u.strip_prefix(relay))
        .is_some_and(|rest| rest.starts_with('/'));
    let (base, key) = match at_relay {
        true => (relay, relay_key()?),
        false => (server.trim_end_matches('/'), token.to_owned()),
    };
    let prefix = format!("{base}{PROXY_PREFIX}");
    let pool = format!("{base}{POOL_MCP_PATH}");
    let fleet = format!("{base}{FLEET_MCP_PREFIX}");
    match server_url {
        Some(u) if u.starts_with(&prefix) || u == pool => {}
        Some(u) if u.len() > fleet.len() && u.starts_with(&fleet) => {}
        Some(_) => anyhow::bail!("refused: CLAUDE_CODE_MCP_SERVER_URL is not this agent's fleet server proxy ({prefix}…)"),
        None => anyhow::bail!(
            "refused: CLAUDE_CODE_MCP_SERVER_URL is not set (this is Claude Code's headersHelper for brokered MCP servers)"
        ),
    }
    let mut headers = json!({ "Authorization": format!("Bearer {key}") });
    let plain = |s: &&str| s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let own = server_url.is_some_and(|u| u.starts_with(&fleet));
    if let Some(s) = session.filter(|_| own).filter(plain) {
        headers[crate::fleet::proto::SESSION_HEADER] = json!(s);
    }
    Ok(serde_json::to_string(&headers)?)
}

/// The session whose Claude Code runs this process, by the `sessions/<pid>.json` that Claude Code
/// keeps in `config_dir`: Claude Code's own word, not the model's.
pub fn session_of_this(config_dir: &Path) -> Option<String> {
    let sessions = config_dir.join("sessions");
    let mut pid = std::os::unix::process::parent_id();
    // Claude Code runs the helper through a shell.
    for _ in 0..4 {
        let file = std::fs::read(sessions.join(format!("{pid}.json"))).ok();
        let said = file.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if let Some(id) = said.as_ref().and_then(|v| v["sessionId"].as_str()) {
            return Some(id.to_owned());
        }
        pid = parent_of(pid).filter(|p| *p > 1)?;
    }
    None
}

fn parent_of(pid: u32) -> Option<u32> {
    let ps = std::process::Command::new("/bin/ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8(ps.stdout).ok()?.trim().parse().ok()
}

/// The helper's refusals, for `pooltime agent mcp list` (Claude Code doesn't show them): one
/// line each, never a token, the file kept under [`HELPER_LOG_MAX`].
pub const HELPER_LOG: &str = "mcp-helper.log";
const HELPER_LOG_MAX: u64 = 64 << 10;

/// Append `reason` to the helper's log in `fleet_dir` (the older half dropped past the cap).
pub fn log_helper_refusal(fleet_dir: &Path, reason: &str) {
    use std::io::Write;
    let path = fleet_dir.join(HELPER_LOG);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > HELPER_LOG_MAX) {
        if let Ok(text) = std::fs::read_to_string(&path) {
            // The newer half of the lines (never cut inside a character).
            let lines: Vec<&str> = text.lines().collect();
            let mut keep = lines[lines.len() / 2..].join("\n");
            keep.push('\n');
            let _ = atomic_write(&path, keep.as_bytes(), 0o600);
        }
    }
    let line: String = reason
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    let when = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
    {
        let _ = writeln!(f, "{when} {line}");
    }
}

use std::os::unix::fs::OpenOptionsExt;

/// The helper's last refusals (newest last), at most `n`.
pub fn helper_refusals(fleet_dir: &Path, n: usize) -> Vec<String> {
    let text = std::fs::read_to_string(fleet_dir.join(HELPER_LOG)).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| (*l).to_owned())
        .collect()
}

/// Run an entry's `headersHelper` as Claude Code would (a shell, `CLAUDE_CODE_MCP_SERVER_URL`
/// set, stdout not a terminal) and say whether it gives an `Authorization` header. The header
/// itself is never returned or shown.
pub fn self_test(entry: &Value) -> std::result::Result<(), String> {
    let helper = entry
        .get("headersHelper")
        .and_then(Value::as_str)
        .ok_or("no headersHelper")?;
    let url = entry.get("url").and_then(Value::as_str).ok_or("no url")?;
    let out = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(helper)
        .env("CLAUDE_CODE_MCP_SERVER_URL", url)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run it ({e})"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        return Err(format!("it failed: {}", last.trim()));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| "it printed no JSON")?;
    if v.get("Authorization")
        .and_then(Value::as_str)
        .is_some_and(|a| a.starts_with("Bearer "))
    {
        Ok(())
    } else {
        Err("it printed no Authorization header".into())
    }
}

/// The URLs installed plugins' MCP servers use (`plugins/cache/<market>/<plugin>/<version>/
/// .mcp.json`, either `{"mcpServers": {…}}` or the servers at the top), normalised, with the
/// plugin's name. A brokered URL none of them (nor the name's earlier entry) uses gets a
/// warning: its deny entry may not catch the server meant.
pub fn plugin_urls(config_dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for s in plugin_servers(config_dir, None) {
        if let Some(u) = deny_url(&s.url) {
            let pair = (s.plugin, u);
            if !out.contains(&pair) {
                out.push(pair);
            }
        }
    }
    out
}

/// A server definition's `oauth` block (Claude Code's, in any scope's config or a plugin's
/// `.mcp.json`): the pre-registered client id it signs in with and the localhost port that
/// client's redirect is registered for (`http://localhost:PORT/callback`).
pub fn oauth_block(def: &Value) -> (Option<String>, Option<u16>) {
    let oauth = def.get("oauth");
    let client_id = oauth
        .and_then(|o| o.get("clientId"))
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    let callback_port = oauth
        .and_then(|o| o.get("callbackPort"))
        .and_then(|p| p.as_u64().or_else(|| p.as_str()?.parse().ok()))
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0);
    (client_id, callback_port)
}

/// An installed plugin's remote MCP server, as its `.mcp.json` defines it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginServer {
    pub plugin: String,
    /// Whether the profile's settings turn the plugin on (`enabledPlugins["<plugin>@<market>"]`).
    pub enabled: bool,
    /// The server's name (Claude Code shows it as `plugin:<plugin>:<name>`; brokered as `<name>`).
    pub name: String,
    pub url: String,
    /// Its `oauth` block: the public client id it signs in with (Slack's plugin ships one: the
    /// server offers no dynamic registration) and the localhost port that client's redirect is
    /// registered for (`http://localhost:PORT/callback`).
    pub client_id: Option<String>,
    pub callback_port: Option<u16>,
}

/// The remote servers in a plugin's `.mcp.json` (`{"mcpServers": {…}}` or the servers at the
/// top).
fn plugin_mcp_json(file: &Path, plugin: &str, enabled: bool) -> Vec<PluginServer> {
    let Some(v) = std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    else {
        return Vec::new();
    };
    let servers = v.get("mcpServers").unwrap_or(&v);
    let mut out = Vec::new();
    for (server, def) in servers.as_object().into_iter().flatten() {
        let Some(url) = def.get("url").and_then(Value::as_str) else {
            continue;
        };
        let (client_id, callback_port) = oauth_block(def);
        out.push(PluginServer {
            plugin: plugin.to_owned(),
            enabled,
            name: server.clone(),
            url: url.to_owned(),
            client_id,
            callback_port,
        });
    }
    out
}

/// Whether git tracks `rel` in `folder`.
pub(crate) fn tracked(folder: &Path, rel: &str) -> bool {
    crate::fleet::git::git(folder, &["ls-files", "--error-unmatch", "--", rel])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The folder Claude Code runs in, for the settings it reads there.
#[derive(Clone, Copy, Debug)]
pub struct Here<'a> {
    pub dir: &'a Path,
    /// The folder's own `hasTrustDialogAccepted` in `.claude.json` (a trusted parent doesn't
    /// count).
    pub trusted: bool,
}

/// `enabledPlugins` of the user's settings, overlaid by `here`'s (a repo's
/// `.claude/settings.json`, then `.claude/settings.local.json`), as Claude Code reads them there:
/// a plugin with no entry is off. A repo's files may turn a plugin on only where the owner
/// trusts the folder, and its local settings only while git doesn't track them (a tracked one
/// is the repo's, not the owner's); else they may only turn one off.
fn enabled_plugins(
    config_dir: &Path,
    here: Option<Here<'_>>,
) -> std::collections::BTreeMap<String, bool> {
    let mut files = vec![(config_dir.join("settings.json"), true)];
    if let Some(h) = here {
        files.push((h.dir.join(".claude/settings.json"), h.trusted));
        let local = ".claude/settings.local.json";
        files.push((h.dir.join(local), h.trusted && !tracked(h.dir, local)));
    }
    let mut out = std::collections::BTreeMap::new();
    for (f, may_turn_on) in files {
        let v = std::fs::read(&f)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .unwrap_or(Value::Null);
        for (k, on) in v
            .get("enabledPlugins")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            match on.as_bool() {
                Some(true) if may_turn_on => {
                    out.insert(k.clone(), true);
                }
                Some(false) => {
                    out.insert(k.clone(), false);
                }
                _ => {}
            }
        }
    }
    out
}

/// Every installed plugin's remote MCP server: each install `plugins/installed_plugins.json`
/// lists (the version Claude Code uses; one installed for a project only when `here` is in that
/// project), whether its settings turn it on (the user's, overlaid by `here`'s). With no such
/// file (an older Claude Code), every version in `plugins/cache/<market>/<plugin>/`, the most
/// recently installed first.
pub fn plugin_servers(config_dir: &Path, here: Option<Here<'_>>) -> Vec<PluginServer> {
    let enabled = enabled_plugins(config_dir, here);
    let here = here.map(|h| h.dir);
    let on = |id: &str| enabled.get(id).copied().unwrap_or(false);
    let mut out: Vec<PluginServer> = Vec::new();
    let push = |v: Vec<PluginServer>, out: &mut Vec<PluginServer>| {
        for s in v {
            if !out.contains(&s) {
                out.push(s);
            }
        }
    };
    let installed = std::fs::read(config_dir.join("plugins/installed_plugins.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    if let Some(plugins) = installed
        .as_ref()
        .and_then(|j| j.get("plugins"))
        .and_then(Value::as_object)
    {
        for (id, installs) in plugins {
            let name = id.split('@').next().unwrap_or(id);
            for i in installs.as_array().into_iter().flatten() {
                let Some(root) = i.get("installPath").and_then(Value::as_str) else {
                    continue;
                };
                // A project's (or local) install only inside that project; the user's and a
                // managed one everywhere.
                let scope = i.get("scope").and_then(Value::as_str).unwrap_or("user");
                if matches!(scope, "project" | "local") {
                    let Some(project) = i.get("projectPath").and_then(Value::as_str) else {
                        continue;
                    };
                    let project = Path::new(project);
                    if !here.is_some_and(|h| h.starts_with(project) || project.starts_with(h)) {
                        continue;
                    }
                }
                push(
                    plugin_mcp_json(&Path::new(root).join(".mcp.json"), name, on(id)),
                    &mut out,
                );
            }
        }
        return out;
    }
    let cache = config_dir.join("plugins").join("cache");
    let dirs = |p: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect()
    };
    let mut found: Vec<(std::time::SystemTime, Vec<PluginServer>)> = Vec::new();
    for market in dirs(&cache) {
        let market_name = market
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        for plugin in dirs(&market) {
            let name = plugin
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let enabled = on(&format!("{name}@{market_name}"));
            for version in dirs(&plugin) {
                let file = version.join(".mcp.json");
                let at = std::fs::metadata(&file)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                found.push((at, plugin_mcp_json(&file, &name, enabled)));
            }
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    for (_, v) in found {
        push(v, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place<'a>(d: &'a Path, cj: &'a Path, st: &'a Path) -> Place<'a> {
        Place {
            claude_json: cj,
            settings: st,
            state_dir: d,
            profile: "claude-personal",
            keep_denied: &[],
            busy: crate::fsutil::Busy::LATER,
        }
    }

    fn read(p: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
    }

    const HELPER: &str = "'/bin/pooltime' agent mcp header --fleet-dir '/f'";
    const SERVER: &str = "https://fleet.example.com";

    fn w(name: &str, upstream: &str) -> Wanted {
        Wanted {
            name: name.into(),
            upstream: upstream.into(),
        }
    }

    #[test]
    fn a_deny_kept_for_a_used_up_copy_stays_after_the_name_is_let_go() {
        let d = tempfile::tempdir().unwrap();
        let cj = d.path().join(".claude.json");
        let st = d.path().join("settings.json");
        let state = d.path().join("fleet");
        std::fs::write(&cj, "{}").unwrap();
        let p = place(&state, &cj, &st);
        let wanted = vec![w("tracker", "https://tracker.example.com/mcp")];
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        let denied = |st: &Path| {
            read(st)["deniedMcpServers"]
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0)
        };
        assert_eq!(denied(&st), 2);
        // Let go (`use --skip`, uninstall) while Claude Code still holds the used-up copy: the
        // entry goes, the deny stays.
        let keep = vec!["https://tracker.example.com/mcp".to_owned()];
        let kept = Place {
            keep_denied: &keep,
            busy: crate::fsutil::Busy::LATER,
            ..place(&state, &cj, &st)
        };
        apply(&kept, SERVER, "", &[], None).unwrap();
        assert!(read(&cj)["mcpServers"].get("tracker").is_none());
        assert_eq!(denied(&st), 2, "still denied");
        // Signed in again (the copy replaced): the deny goes.
        apply(&p, SERVER, "", &[], None).unwrap();
        assert_eq!(denied(&st), 0);
    }

    #[test]
    fn brokered_entries_replace_and_restore_and_deny_the_upstream() {
        let d = tempfile::tempdir().unwrap();
        let cj = d.path().join(".claude.json");
        let st = d.path().join("settings.json");
        let state = d.path().join("fleet");
        std::fs::write(
            &cj,
            r#"{"numStartups": 3, "mcpServers": {"ha": {"type": "http", "url": "https://ha.example.com/mcp"}, "other": {"command": "x"}}}"#,
        )
        .unwrap();
        std::fs::write(
            &st,
            r#"{"deniedMcpServers": [{"serverName": "mine"}], "model": "x"}"#,
        )
        .unwrap();
        let p = place(&state, &cj, &st);
        let wanted = vec![
            w("ha", "https://HA.example.com:443/mcp/"),
            w("slack", "https://mcp.slack.example/mcp"),
        ];
        let a = apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert_eq!(a.names, vec!["ha", "slack"]);
        let v = read(&cj);
        assert_eq!(v["numStartups"], 3, "the rest of the file is kept");
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(
            v["mcpServers"]["ha"],
            json!({"type": "http", "url": "https://fleet.example.com/fleet/v1/mcp/claude-personal/ha", "headersHelper": HELPER})
        );
        assert!(is_broker_entry(&v["mcpServers"]["slack"]));
        assert!(
            !std::fs::read_to_string(&cj).unwrap().contains("Bearer"),
            "no token lands in .claude.json"
        );
        let s = read(&st);
        assert_eq!(
            s["deniedMcpServers"],
            json!([
                {"serverName": "mine"},
                {"serverUrl": "https://ha.example.com/mcp"},
                {"serverUrl": "https://ha.example.com/mcp/"},
                {"serverUrl": "https://HA.example.com:443/mcp/"},
                {"serverUrl": "https://mcp.slack.example/mcp"},
                {"serverUrl": "https://mcp.slack.example/mcp/"}
            ]),
            "normalised with and without a trailing slash, and as signed in"
        );
        assert_eq!(local_keys(&state, "claude-personal"), vec![DENIED_KEY]);

        // Idempotent.
        let before = std::fs::read(&cj).unwrap();
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert_eq!(std::fs::read(&cj).unwrap(), before);

        // ha stops being brokered (no sync opinion): its own entry comes back, its denial goes.
        apply(&p, SERVER, HELPER, &wanted[1..], None).unwrap();
        let v = read(&cj);
        assert_eq!(v["mcpServers"]["ha"]["url"], "https://ha.example.com/mcp");
        let s = read(&st);
        assert!(!s["deniedMcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["serverUrl"].as_str().is_some_and(|u| u.contains("ha."))));

        // Nothing brokered: slack (which had no entry) goes; the owner's denial stays.
        assert!(apply(&p, SERVER, HELPER, &[], None)
            .unwrap()
            .names
            .is_empty());
        let v = read(&cj);
        assert!(v["mcpServers"].get("slack").is_none());
        assert_eq!(v["mcpServers"]["ha"]["url"], "https://ha.example.com/mcp");
        assert_eq!(
            read(&st)["deniedMcpServers"],
            json!([{"serverName": "mine"}])
        );
        assert!(local_keys(&state, "claude-personal").is_empty());
    }

    #[test]
    fn an_owners_identical_deny_entry_stays_theirs() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        std::fs::write(
            &st,
            r#"{"deniedMcpServers": [{"serverUrl": "https://mcp.linear.example/mcp"}]}"#,
        )
        .unwrap();
        let p = place(&state, &cj, &st);
        let wanted = [w("linear", "https://mcp.linear.example/mcp")];
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert_eq!(
            read(&st)["deniedMcpServers"],
            json!([
                {"serverUrl": "https://mcp.linear.example/mcp"},
                {"serverUrl": "https://mcp.linear.example/mcp/"}
            ]),
            "not added twice"
        );
        apply(&p, SERVER, HELPER, &[], None).unwrap();
        assert_eq!(
            read(&st)["deniedMcpServers"],
            json!([{"serverUrl": "https://mcp.linear.example/mcp"}]),
            "the owner's own entry is never removed"
        );
    }

    #[test]
    fn an_owners_edit_while_brokered_is_kept_and_the_name_let_go() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let p = place(&state, &cj, &st);
        let wanted = [w("linear", "https://mcp.linear.example/mcp")];
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        let mine = json!({"type": "http", "url": "https://elsewhere.example/mcp", "timeout": 5});
        crate::claude_code::patch_json(&cj, |top| {
            top["mcpServers"]["linear"] = mine.clone();
            true
        })
        .unwrap();
        // Still brokered on the server: the edit stays, the name is let go here.
        let a = apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert!(a.names.is_empty());
        assert_eq!(a.released, vec!["linear"]);
        assert_eq!(read(&cj)["mcpServers"]["linear"], mine);
        assert!(read(&st).get(DENIED_KEY).is_none(), "its denial goes");
        // And stays let go on later passes.
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert_eq!(read(&cj)["mcpServers"]["linear"], mine);
        assert_eq!(released_here(&state, "claude-personal"), vec!["linear"]);

        // `agent mcp use` takes it back: the owner's entry becomes what is given back later.
        clear_released(&state, "claude-personal").unwrap();
        let a = apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert_eq!(a.names, vec!["linear"]);
        assert!(is_broker_entry(&read(&cj)["mcpServers"]["linear"]));
        apply(&p, SERVER, HELPER, &[], None).unwrap();
        assert_eq!(read(&cj)["mcpServers"]["linear"], mine);
    }

    #[test]
    fn a_new_helper_path_is_ours_not_an_owners_edit() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let p = place(&state, &cj, &st);
        let wanted = [w("linear", "https://mcp.linear.example/mcp")];
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        let a = apply(
            &p,
            SERVER,
            "'/other/pooltime' agent mcp header",
            &wanted,
            None,
        )
        .unwrap();
        assert_eq!(a.names, vec!["linear"]);
        assert!(a.released.is_empty());
    }

    #[test]
    fn a_url_that_cant_be_denied_exactly_is_not_brokered() {
        assert_eq!(deny_url("https://x.example/*"), None);
        assert_eq!(deny_url("http://x.example/mcp"), None);
        assert_eq!(
            deny_url("HTTPS://X.Example:443/mcp/?a=b#f"),
            None,
            "a fragment is refused"
        );
        assert_eq!(
            deny_url("HTTPS://X.Example:443/mcp/?a=b").as_deref(),
            Some("https://x.example/mcp")
        );
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let a = apply(
            &place(&state, &cj, &st),
            SERVER,
            HELPER,
            &[w("x", "https://x.example/*")],
            None,
        )
        .unwrap();
        assert!(a.names.is_empty());
    }

    const RELAY: &str = "http://127.0.0.1:3466";

    fn key() -> Result<String> {
        Ok("key-1".into())
    }

    /// At the relay a session shows a key of no use anywhere else, never the token.
    #[test]
    fn the_relay_gets_its_own_key_and_only_its_mcp_endpoints_do() {
        let at = |u: &str| {
            header_json(
                "https://fleet.example.com",
                RELAY,
                key,
                "tok-1",
                Some(u),
                Some("s1"),
            )
        };
        for path in ["fleet-mcp/claude", "pool-mcp", "mcp/claude/linear"] {
            let h = at(&format!("{RELAY}/fleet/v1/{path}")).unwrap();
            assert!(!h.contains("tok-1"));
            let v: Value = serde_json::from_str(&h).unwrap();
            assert_eq!(v["Authorization"], "Bearer key-1");
            let session = (path == "fleet-mcp/claude").then(|| json!("s1"));
            assert_eq!(v.get(crate::fleet::proto::SESSION_HEADER).cloned(), session);
        }
        for no in [
            format!("{RELAY}/v1/messages"),
            format!("{RELAY}0/fleet/v1/pool-mcp"),
            "http://127.0.0.1:9999/fleet/v1/pool-mcp".to_owned(),
        ] {
            assert!(at(&no).is_err(), "{no}");
        }
    }

    /// The agent's entries follow the relay as it comes and goes; they stay the agent's.
    #[test]
    fn entries_move_to_the_relay_and_back() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
        );
        let place = Place {
            claude_json: &cj,
            settings: &st,
            state_dir: d.path(),
            profile: "claude",
            keep_denied: &[],
            busy: crate::fsutil::Busy::LATER,
        };
        let linear = [Wanted {
            name: "linear".into(),
            upstream: "https://mcp.linear.example/mcp".into(),
        }];
        for base in [
            "https://fleet.example.com",
            RELAY,
            "https://fleet.example.com",
            RELAY,
        ] {
            let a = apply(&place, base, "h", &linear, None).unwrap();
            assert!(a.released.is_empty(), "{base}");
            assert!(
                !apply_fleet(&place, Some(fleet_entry(base, "claude", "h")))
                    .unwrap()
                    .released
            );
            assert!(
                !apply_pool(&place, Some(pool_entry(base, "h")), None)
                    .unwrap()
                    .released
            );
            let v: Value = serde_json::from_slice(&std::fs::read(&cj).unwrap()).unwrap();
            let url = |n: &str| v["mcpServers"][n]["url"].as_str().unwrap().to_owned();
            assert_eq!(url("linear"), format!("{base}/fleet/v1/mcp/claude/linear"));
            assert_eq!(
                url(FLEET_MCP_NAME),
                format!("{base}/fleet/v1/fleet-mcp/claude")
            );
            assert_eq!(url("pooltime"), format!("{base}/fleet/v1/pool-mcp"));
        }
    }

    /// What the relay does to them at once when it stops or starts listening: repo-bound entries
    /// too, never anybody else's, and the next pass finds its own.
    #[test]
    fn entries_are_repointed_without_the_server() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
        );
        let root = d.path().join("app");
        let own = json!({"type": "http", "url": format!("{RELAY}/fleet/v1/pool-mcp")});
        let mine = json!({"mcpServers": {"own": own}, "projects": {}, "theme": "dark"});
        std::fs::write(&cj, mine.to_string()).unwrap();
        let place = Place {
            claude_json: &cj,
            settings: &st,
            state_dir: d.path(),
            profile: "claude",
            keep_denied: &[],
            busy: crate::fsutil::Busy::LATER,
        };
        let server = "https://fleet.example.com";
        let wanted = [Wanted {
            name: "linear".into(),
            upstream: "https://mcp.linear.example/mcp".into(),
        }];
        let bound = [RepoWanted {
            name: "sentry".into(),
            upstream: "https://mcp.sentry.example/mcp".into(),
            repo: "git__github.com__me__app".into(),
            roots: vec![root.clone()],
        }];
        let pass = |base: &str| {
            let agreed = Agreed {
                user: None,
                projects: None,
            };
            let a = apply_all(&place, base, "h", &wanted, &bound, agreed).unwrap();
            assert!(a.released.is_empty() && a.projects_released.is_empty());
            let e = fleet_entry(base, "claude", "h");
            assert!(!apply_fleet(&place, Some(e)).unwrap().released);
        };
        let read = || serde_json::from_slice::<Value>(&std::fs::read(&cj).unwrap()).unwrap();
        pass(RELAY);
        let at_relay = read();
        repoint(&place, RELAY, server).unwrap();
        let v = read();
        let at = |v: &Value, n: &str| v["mcpServers"][n]["url"].as_str().unwrap().to_owned();
        assert!(at(&v, "linear").starts_with(server));
        assert!(at(&v, FLEET_MCP_NAME).starts_with(server));
        let sentry = &v["projects"][root.to_str().unwrap()]["mcpServers"]["sentry"]["url"];
        assert!(sentry.as_str().unwrap().starts_with(server), "{v}");
        assert_eq!(v["mcpServers"]["own"], own);
        assert_eq!(v["theme"], "dark");
        // The pass after it, either way, still knows them as the agent's.
        pass(server);
        assert_eq!(read(), v);
        pass(RELAY);
        assert_eq!(read(), at_relay);
        // A file that can't be written leaves the records as they were: the agent's entries are
        // still its own once it can.
        let good = std::fs::read(&cj).unwrap();
        std::fs::write(&cj, "{half").unwrap();
        assert!(repoint(&place, RELAY, server).is_err());
        std::fs::write(&cj, good).unwrap();
        pass(server);
        // An entry the owner gave a helper of their own is theirs, at whatever address.
        let mut v = read();
        v["mcpServers"]["linear"]["headersHelper"] = json!("mine");
        std::fs::write(&cj, v.to_string()).unwrap();
        repoint(&place, server, RELAY).unwrap();
        let after = read();
        assert_eq!(after["mcpServers"]["linear"], v["mcpServers"]["linear"]);
        assert!(at(&after, FLEET_MCP_NAME).starts_with(RELAY));
    }

    #[test]
    fn the_header_is_only_given_for_this_fleet_servers_proxy() {
        let ok = header_json(
            "https://fleet.example.com/",
            RELAY,
            key,
            "tok-1",
            Some("https://fleet.example.com/fleet/v1/mcp/claude-personal/slack"),
            Some("s1"),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&ok).unwrap()["Authorization"],
            "Bearer tok-1"
        );
        let e = header_json(
            "https://fleet.example.com",
            RELAY,
            key,
            "tok-1",
            Some("https://evil.example/fleet/v1/mcp/x/y"),
            None,
        )
        .unwrap_err();
        assert!(!format!("{e:#}").contains("tok-1"));
        assert!(header_json("https://fleet.example.com", RELAY, key, "tok-1", None, None).is_err());
    }

    /// The state saved before the write names a new server; if that write then fails, the next
    /// pass brokers it instead of taking the prior entry for the owner's edit.
    #[cfg(unix)]
    #[test]
    fn a_failed_write_never_releases_a_new_name() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let (cj, st, state) = (
            home.join(".claude.json"),
            home.join("settings.json"),
            d.path().join("fleet"),
        );
        std::fs::write(
            &cj,
            r#"{"mcpServers":{"linear":{"type":"http","url":"https://mcp.linear.example/mcp"}}}"#,
        )
        .unwrap();
        let p = place(&state, &cj, &st);
        let wanted = [w("linear", "https://mcp.linear.example/mcp")];
        // No temp file can be made beside .claude.json: the write fails after the pre-save.
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o500)).unwrap();
        let r = apply(&p, SERVER, HELPER, &wanted, None);
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        if r.is_ok() {
            return; // running as root: permissions don't stop the write
        }
        assert_eq!(
            read(&cj)["mcpServers"]["linear"]["url"],
            "https://mcp.linear.example/mcp"
        );

        let a = apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert!(a.released.is_empty());
        assert_eq!(a.names, vec!["linear"]);
        assert!(is_broker_entry(&read(&cj)["mcpServers"]["linear"]));
        // And the owner's entry is still what giving it back restores.
        apply(&p, SERVER, HELPER, &[], None).unwrap();
        assert_eq!(
            read(&cj)["mcpServers"]["linear"]["url"],
            "https://mcp.linear.example/mcp"
        );
    }

    #[test]
    fn the_same_deny_comparison_everywhere() {
        assert!(denied_by(
            "https://MCP.example.com:443/mcp/",
            "https://mcp.example.com/mcp"
        ));
        assert!(!denied_by(
            "https://mcp.example.com/other",
            "https://mcp.example.com/mcp"
        ));
        assert_eq!(
            deny_urls("https://x.example/mcp?t=1"),
            vec![
                "https://x.example/mcp",
                "https://x.example/mcp/",
                "https://x.example/mcp?t=1"
            ]
        );
        assert!(deny_urls("https://x.example/*").is_empty());
    }

    /// A pass that finds `.claude.json` half-written changes nothing and releases nothing; a
    /// missing one is just empty.
    #[test]
    fn an_unreadable_or_missing_claude_json_releases_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let p = place(&state, &cj, &st);
        let wanted = [
            w("linear", "https://mcp.linear.example/mcp"),
            w("slack", "https://mcp.slack.example/mcp"),
        ];
        apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        let state_before = std::fs::read(written_file(&state, "claude-personal")).unwrap();

        let whole = std::fs::read(&cj).unwrap();
        std::fs::write(&cj, &whole[..whole.len() / 2]).unwrap();
        assert!(apply(&p, SERVER, HELPER, &wanted, None).is_err());
        assert_eq!(
            std::fs::read(written_file(&state, "claude-personal")).unwrap(),
            state_before,
            "no state from a failed pass"
        );
        assert!(released_here(&state, "claude-personal").is_empty());

        std::fs::remove_file(&cj).unwrap();
        let a = apply(&p, SERVER, HELPER, &wanted, None).unwrap();
        assert!(a.released.is_empty());
        assert_eq!(a.names, vec!["linear", "slack"]);
        assert!(is_broker_entry(&read(&cj)["mcpServers"]["slack"]));
        assert!(released_here(&state, "claude-personal").is_empty());
    }

    #[test]
    fn the_helper_log_is_trimmed_by_lines() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..2000 {
            log_helper_refusal(d.path(), &format!("refusé: é{i}é ünïcode"));
        }
        let text = std::fs::read_to_string(d.path().join(HELPER_LOG)).unwrap();
        assert!(
            text.lines().all(|l| l.contains("refusé: é")),
            "whole lines only"
        );
        assert!(text.ends_with("é1999é ünïcode\n"));
    }

    #[test]
    fn helper_refusals_are_logged_capped_and_tokenless() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..3000 {
            log_helper_refusal(d.path(), &format!("refused: reason {i}"));
        }
        let size = std::fs::metadata(d.path().join(HELPER_LOG)).unwrap().len();
        assert!(size <= HELPER_LOG_MAX + 200, "{size}");
        let last = helper_refusals(d.path(), 2);
        assert_eq!(last.len(), 2);
        assert!(last[1].ends_with("refused: reason 2999"));
    }

    #[test]
    fn self_test_runs_the_helper_as_claude_code_would() {
        let ok = json!({"url": "https://f.example/fleet/v1/mcp/p/n",
            "headersHelper": "test \"$CLAUDE_CODE_MCP_SERVER_URL\" = https://f.example/fleet/v1/mcp/p/n && echo '{\"Authorization\":\"Bearer x\"}'"});
        assert_eq!(self_test(&ok), Ok(()));
        let bad = json!({"url": "https://f.example/x", "headersHelper": "echo nope >&2; exit 1"});
        assert_eq!(self_test(&bad), Err("it failed: nope".into()));
    }

    #[test]
    fn a_plugins_oauth_block_gives_its_client_id_and_callback_port() {
        let d = tempfile::tempdir().unwrap();
        let v = d.path().join("plugins/cache/market/slack/1.0.0");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(
            v.join(".mcp.json"),
            r#"{"mcpServers": {"slack": {"type": "http", "url": "https://mcp.slack.example/mcp",
                "oauth": {"clientId": "1111.2222", "callbackPort": 3118}}}}"#,
        )
        .unwrap();
        let v = d.path().join("plugins/cache/market/linear/abc");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(
            v.join(".mcp.json"),
            r#"{"linear": {"type": "http", "url": "https://mcp.linear.example/mcp"},
                "local": {"command": "run-me"}}"#,
        )
        .unwrap();
        std::fs::write(
            d.path().join("settings.json"),
            r#"{"enabledPlugins": {"slack@market": true, "linear@market": false}}"#,
        )
        .unwrap();
        let mut got = plugin_servers(d.path(), None);
        got.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(
            got,
            vec![
                PluginServer {
                    plugin: "linear".into(),
                    enabled: false,
                    name: "linear".into(),
                    url: "https://mcp.linear.example/mcp".into(),
                    client_id: None,
                    callback_port: None,
                },
                PluginServer {
                    plugin: "slack".into(),
                    enabled: true,
                    name: "slack".into(),
                    url: "https://mcp.slack.example/mcp".into(),
                    client_id: Some("1111.2222".into()),
                    callback_port: Some(3118),
                },
            ]
        );
    }

    #[test]
    fn installed_plugins_json_names_the_version_and_a_repo_may_turn_one_on() {
        let d = tempfile::tempdir().unwrap();
        let (old, cur, proj) = (
            d.path().join("plugins/cache/mkt/slack/1.0.0"),
            d.path().join("plugins/cache/mkt/slack/0.9.0"),
            d.path().join("plugins/cache/mkt/notes/1.0.0"),
        );
        for (dir, url) in [
            (&old, "https://new-but-unused.example/mcp"),
            (&cur, "https://mcp.slack.example/mcp"),
            (&proj, "https://notes.example/mcp"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(
                dir.join(".mcp.json"),
                serde_json::json!({"mcpServers": {"s": {"type": "http", "url": url}}}).to_string(),
            )
            .unwrap();
        }
        let repo = d.path().join("repo");
        std::fs::create_dir_all(repo.join(".claude")).unwrap();
        std::fs::write(
            d.path().join("plugins/installed_plugins.json"),
            serde_json::json!({"version": 2, "plugins": {
                "slack@mkt": [{"scope": "user", "installPath": cur.to_string_lossy()}],
                "notes@mkt": [{"scope": "project", "projectPath": repo.to_string_lossy(),
                               "installPath": proj.to_string_lossy()}],
            }})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            d.path().join("settings.json"),
            r#"{"enabledPlugins": {"slack@mkt": true}}"#,
        )
        .unwrap();
        std::fs::write(
            repo.join(".claude/settings.local.json"),
            r#"{"enabledPlugins": {"notes@mkt": true, "slack@mkt": false}}"#,
        )
        .unwrap();
        // Away from the repo: the installed slack version only, turned on; no project plugin.
        let got = plugin_servers(d.path(), None);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            (got[0].url.as_str(), got[0].enabled),
            ("https://mcp.slack.example/mcp", true)
        );
        let in_repo = |trusted: bool| {
            let mut got = plugin_servers(
                d.path(),
                Some(Here {
                    dir: &repo,
                    trusted,
                }),
            );
            got.sort_by(|a, b| a.plugin.cmp(&b.plugin));
            got.iter()
                .map(|p| (p.plugin.clone(), p.enabled))
                .collect::<Vec<_>>()
        };
        let on = |notes: bool, slack: bool| {
            vec![("notes".to_owned(), notes), ("slack".to_owned(), slack)]
        };
        // In the trusted repo: its plugin, turned on there, and slack turned off there.
        assert_eq!(in_repo(true), on(true, false));
        // Untrusted: its files may turn a plugin off, not on.
        assert_eq!(in_repo(false), on(false, false));
        // A committed settings.json, untrusted: the same.
        std::fs::remove_file(repo.join(".claude/settings.local.json")).unwrap();
        std::fs::write(
            repo.join(".claude/settings.json"),
            r#"{"enabledPlugins": {"notes@mkt": true, "slack@mkt": false}}"#,
        )
        .unwrap();
        assert_eq!(in_repo(false), on(false, false));
        assert_eq!(in_repo(true), on(true, false));
        // Trusted, but its local settings tracked by git: the repo's, so off only.
        std::fs::remove_file(repo.join(".claude/settings.json")).unwrap();
        std::fs::write(
            repo.join(".claude/settings.local.json"),
            r#"{"enabledPlugins": {"notes@mkt": true, "slack@mkt": false}}"#,
        )
        .unwrap();
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap()
                .status
                .success());
        };
        git(&["init", "-q"]);
        git(&["add", "-f", ".claude/settings.local.json"]);
        assert_eq!(in_repo(true), on(false, false));
    }

    #[test]
    fn plugin_urls_are_read_from_installed_plugins() {
        let d = tempfile::tempdir().unwrap();
        let v = d.path().join("plugins/cache/market/linear/abc");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(
            v.join(".mcp.json"),
            r#"{"linear": {"type": "http", "url": "https://mcp.linear.example/mcp"}}"#,
        )
        .unwrap();
        let v = d.path().join("plugins/cache/market/slack/def");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(
            v.join(".mcp.json"),
            r#"{"mcpServers": {"slack": {"type": "http", "url": "https://MCP.slack.example/mcp/"}}}"#,
        )
        .unwrap();
        let mut got = plugin_urls(d.path());
        got.sort();
        assert_eq!(
            got,
            vec![
                (
                    "linear".to_owned(),
                    "https://mcp.linear.example/mcp".to_owned()
                ),
                (
                    "slack".to_owned(),
                    "https://mcp.slack.example/mcp".to_owned()
                ),
            ]
        );
    }

    fn rw(name: &str, upstream: &str, repo: &str, root: &str) -> RepoWanted {
        RepoWanted {
            name: name.into(),
            upstream: upstream.into(),
            repo: repo.into(),
            roots: vec![PathBuf::from(root)],
        }
    }

    const APP: &str = "git__github.com__acme__app";
    const OTHER: &str = "git__github.com__acme__other";

    /// Two orgs of one service at the same host, each bound to its repo: each checkout (and the
    /// projects Claude Code keeps under it) gets its own local-scope entry, nothing reaches the
    /// user scope, and everything comes back out as it was.
    #[test]
    fn repo_bound_entries_go_into_each_checkouts_local_scope_and_come_back_out() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let mine =
            json!({"type": "http", "url": "https://mcp.sentry.example/mcp/acme-a", "timeout": 9});
        std::fs::write(
            &cj,
            serde_json::to_vec(&json!({
                "mcpServers": {"other": {"command": "x"}},
                "projects": {
                    "/w/app": {"hasTrustDialogAccepted": true, "mcpServers": {"sentry": mine}},
                    "/w/app/.claude/worktrees/fix": {"allowedTools": []},
                    "/w/apple": {"allowedTools": []},
                    "/w/other": {"hasTrustDialogAccepted": true}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let p = place(&state, &cj, &st);
        let repo = [
            rw(
                "sentry",
                "https://mcp.sentry.example/mcp/acme-a",
                APP,
                "/w/app",
            ),
            rw(
                "sentry",
                "https://mcp.sentry.example/mcp/acme-b",
                OTHER,
                "/w/other/",
            ),
        ];
        let a = apply_all(&p, SERVER, HELPER, &[], &repo, Agreed::default()).unwrap();
        assert!(a.names.is_empty());
        assert_eq!(a.projects.len(), 2, "{a:?}");
        let v = read(&cj);
        assert_eq!(
            v["mcpServers"],
            json!({"other": {"command": "x"}}),
            "never user scope"
        );
        let url = |p: &str| v["projects"][p]["mcpServers"]["sentry"]["url"].clone();
        assert_eq!(
            url("/w/app"),
            "https://fleet.example.com/fleet/v1/mcp/claude-personal/sentry/repo/git__github.com__acme__app"
        );
        // Claude Code reads a git checkout's local scope at its root only, worktrees and
        // subfolders included: a worktree's own key is never written.
        assert!(
            v["projects"]["/w/app/.claude/worktrees/fix"]
                .get("mcpServers")
                .is_none(),
            "{v}"
        );
        assert_eq!(
            url("/w/other"),
            "https://fleet.example.com/fleet/v1/mcp/claude-personal/sentry/repo/git__github.com__acme__other"
        );
        assert!(
            v["projects"]["/w/apple"].get("mcpServers").is_none(),
            "not a prefix match"
        );
        assert_eq!(v["projects"]["/w/app"]["hasTrustDialogAccepted"], true);
        assert!(
            is_broker_entry(&v["projects"]["/w/app"]["mcpServers"]["sentry"]),
            "config sync's broker-entry rule keeps it machine-local"
        );
        let denied = read(&st)["deniedMcpServers"].clone();
        for u in [
            "https://mcp.sentry.example/mcp/acme-a",
            "https://mcp.sentry.example/mcp/acme-b",
        ] {
            assert!(
                denied
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|d| d["serverUrl"] == u),
                "{denied}"
            );
        }
        // Idempotent.
        let before = std::fs::read(&cj).unwrap();
        apply_all(&p, SERVER, HELPER, &[], &repo, Agreed::default()).unwrap();
        assert_eq!(std::fs::read(&cj).unwrap(), before);

        // The owner changes one checkout's entry: kept, and let go there only.
        crate::claude_code::patch_json(&cj, |top| {
            top["projects"]["/w/other"]["mcpServers"]["sentry"] = json!({"command": "own"});
            true
        })
        .unwrap();
        let a = apply_all(&p, SERVER, HELPER, &[], &repo, Agreed::default()).unwrap();
        assert_eq!(
            a.projects_released,
            vec![("/w/other".to_owned(), "sentry".to_owned())]
        );
        assert_eq!(a.projects.len(), 1);

        // Signed out: the checkout's own entry comes back, the owner's stays, denials go.
        let a = apply_all(&p, SERVER, HELPER, &[], &[], Agreed::default()).unwrap();
        assert!(a.projects.is_empty());
        let v = read(&cj);
        assert_eq!(v["projects"]["/w/app"]["mcpServers"]["sentry"], mine);
        assert_eq!(
            v["projects"]["/w/other"]["mcpServers"]["sentry"],
            json!({"command": "own"})
        );
        assert!(read(&st).get(DENIED_KEY).is_none());
        assert!(brokered_in_projects(&state, "claude-personal").is_empty());
    }

    /// A plain folder's grant reaches the projects below it, except those in a git repo of their
    /// own; the grant bound deepest wins; the repo roots folder's reaches only itself; a project
    /// Claude Code forgot is forgotten; what the agent made goes again with its last entry.
    #[test]
    fn plain_folders_reach_their_subfolders_but_not_a_repo_inside() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let roots = d.path().join("git");
        let notes = roots.join("notes");
        for sub in ["a/b", "inner/.git", "inner/x", "deep"] {
            std::fs::create_dir_all(notes.join(sub)).unwrap();
        }
        let key = |p: &Path| p.to_string_lossy().into_owned();
        let (a_b, inner, inner_x, deep) = (
            key(&notes.join("a/b")),
            key(&notes.join("inner")),
            key(&notes.join("inner/x")),
            key(&notes.join("deep")),
        );
        std::fs::write(
            &cj,
            serde_json::to_vec(&json!({"projects": {
                &a_b: {"allowedTools": []},
                &inner: {"allowedTools": []},
                &inner_x: {"allowedTools": []},
                &deep: {"allowedTools": []},
                key(&roots.join("other")): {"allowedTools": []},
            }}))
            .unwrap(),
        )
        .unwrap();
        let p = place(&state, &cj, &st);
        let notes_s = key(&notes);
        let repo = [
            rw(
                "db",
                "https://db.example.com/mcp/a",
                "path__notes",
                &notes_s,
            ),
            rw(
                "db",
                "https://db.example.com/mcp/b",
                "path__notes__deep",
                &deep,
            ),
            rw(
                "db",
                "https://db.example.com/mcp/c",
                "path__.",
                &key(&roots),
            ),
        ];
        let a = apply_all(&p, SERVER, HELPER, &[], &repo, Agreed::default()).unwrap();
        let mut got: Vec<&str> = a.projects.iter().map(|(p, _)| p.as_str()).collect();
        got.sort();
        let mut want = vec![a_b.as_str(), deep.as_str(), notes_s.as_str()];
        let roots_s = key(&roots);
        want.push(&roots_s);
        want.sort();
        assert_eq!(got, want, "not the repo inside, nor below the roots folder");
        let v = read(&cj);
        let url = |p: &str| v["projects"][p]["mcpServers"]["db"]["url"].clone();
        assert_eq!(url(&a_b), url(&notes_s));
        assert!(url(&deep).as_str().unwrap().ends_with("path__notes__deep"));
        assert!(v["projects"][&inner].get("mcpServers").is_none());
        assert!(v["projects"][&inner_x].get("mcpServers").is_none());
        assert_eq!(
            v["projects"][&notes_s],
            json!({"mcpServers": {"db": v["projects"][&notes_s]["mcpServers"]["db"].clone()}}),
            "made by the agent: Claude Code hadn't opened it"
        );

        // A project Claude Code dropped is forgotten.
        crate::claude_code::patch_json(&cj, |top| {
            top["projects"].as_object_mut().unwrap().shift_remove(&a_b);
            true
        })
        .unwrap();
        let a = apply_all(&p, SERVER, HELPER, &[], &repo, Agreed::default()).unwrap();
        assert!(!a.projects.iter().any(|(p, _)| p == &a_b));
        assert!(read(&cj)["projects"].get(&a_b).is_none());

        // Signed out: the entries it made go, with the project entries it made; the others stay.
        apply_all(&p, SERVER, HELPER, &[], &[], Agreed::default()).unwrap();
        let v = read(&cj);
        assert!(v["projects"].get(&notes_s).is_none(), "{v}");
        assert!(v["projects"].get(&roots_s).is_none(), "{v}");
        assert_eq!(v["projects"][&deep], json!({"allowedTools": []}));
    }

    /// A name given back in a project takes the fleet's agreed entry there when config sync
    /// shares one, else what it held before.
    #[test]
    fn give_back_in_a_project_takes_the_agreed_entry() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let mine = json!({"type": "http", "url": "https://db.example.com/mcp", "timeout": 9});
        std::fs::write(
            &cj,
            serde_json::to_vec(&json!({"projects": {
                "/w/app": {"mcpServers": {"db": mine}},
                "/w/other": {"mcpServers": {"db": mine}},
            }}))
            .unwrap(),
        )
        .unwrap();
        let p = place(&state, &cj, &st);
        let repo = [
            rw("db", "https://db.example.com/mcp", APP, "/w/app"),
            rw("db", "https://db.example.com/mcp", OTHER, "/w/other"),
        ];
        apply_all(&p, SERVER, HELPER, &[], &repo, Agreed::default()).unwrap();
        let theirs = json!({"type": "http", "url": "https://db.example.com/mcp/v2"});
        let lookup = |path: &str| {
            (path == "/w/app").then(|| {
                let mut m = Map::new();
                m.insert("db".into(), theirs.clone());
                m
            })
        };
        apply_all(
            &p,
            SERVER,
            HELPER,
            &[],
            &[],
            Agreed {
                user: None,
                projects: Some(&lookup),
            },
        )
        .unwrap();
        let v = read(&cj);
        let back = &v["projects"]["/w/app"]["mcpServers"]["db"];
        assert_eq!(back["url"], "https://db.example.com/mcp/v2", "{v}");
        assert_eq!(back["timeout"], 9, "this machine's own field kept");
        assert_eq!(v["projects"]["/w/other"]["mcpServers"]["db"], mine);
    }

    /// Where Claude Code keys a checkout's local scope: its main worktree's root, physical.
    #[test]
    fn the_local_scope_root_is_the_main_checkouts_physical_root() {
        let d = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(d.path()).unwrap();
        let app = base.join("App");
        std::fs::create_dir_all(app.join("sub")).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let o = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(o.status.success(), "{o:?}");
        };
        git(&app, &["init", "-q"]);
        git(&app, &["commit", "-q", "--allow-empty", "-m", "x"]);
        git(&app, &["worktree", "add", "-q", "../wt"]);
        std::os::unix::fs::symlink(&app, base.join("link")).unwrap();
        let k = "git__github.com__acme__app";
        assert_eq!(local_scope_root(&app, k), Some(app.clone()));
        assert_eq!(local_scope_root(&base.join("wt"), k), Some(app.clone()));
        assert_eq!(local_scope_root(&app.join("sub"), k), Some(app.clone()));
        assert_eq!(local_scope_root(&base.join("link"), k), Some(app.clone()));
        // A plain folder: itself; inside a repo, none (it would bind the whole repo).
        std::fs::create_dir(base.join("notes")).unwrap();
        assert_eq!(
            local_scope_root(&base.join("notes"), "path__notes"),
            Some(base.join("notes"))
        );
        assert_eq!(local_scope_root(&app.join("sub"), "path__App__sub"), None);
        assert_eq!(local_scope_root(&base.join("gone"), k), None);
    }

    /// A linked worktree of a bare repo not named `.git` is keyed at the bare repo's folder.
    #[test]
    fn a_bare_repos_worktree_is_keyed_at_the_bare_repo() {
        let d = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(d.path()).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let o = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(o.status.success(), "{o:?}");
        };
        let src = base.join("src");
        std::fs::create_dir(&src).unwrap();
        git(&src, &["init", "-q"]);
        git(&src, &["commit", "-q", "--allow-empty", "-m", "x"]);
        git(&base, &["clone", "-q", "--bare", "src", "other.git"]);
        let bare = base.join("other.git");
        git(&bare, &["worktree", "add", "-q", "../wt"]);
        std::fs::create_dir(base.join("wt/sub")).unwrap();
        let k = "git__github.com__acme__other";
        assert_eq!(local_scope_root(&base.join("wt"), k), Some(bare.clone()));
        assert_eq!(local_scope_root(&base.join("wt/sub"), k), Some(bare));
    }

    /// A repo with no origin has a plain-folder key: delivered at its top (its main worktree's
    /// root for a linked worktree), never for a folder inside it.
    #[test]
    fn a_repo_without_an_origin_is_delivered_at_its_top() {
        let d = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(d.path()).unwrap();
        let app = base.join("app");
        std::fs::create_dir_all(app.join("sub")).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let o = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(o.status.success(), "{o:?}");
        };
        git(&app, &["init", "-q"]);
        git(&app, &["commit", "-q", "--allow-empty", "-m", "x"]);
        git(&app, &["worktree", "add", "-q", "../wt"]);
        assert_eq!(local_scope_root(&app, "path__app"), Some(app.clone()));
        assert_eq!(
            local_scope_root(&base.join("wt"), "path__wt"),
            Some(app.clone())
        );
        assert_eq!(local_scope_root(&app.join("sub"), "path__app__sub"), None);
        // And the runner's key for it is that plain-folder key.
        assert_eq!(
            crate::fleet::agent::sync::repo_key(&app, std::slice::from_ref(&base)).as_deref(),
            Some("path__app")
        );
    }

    #[test]
    fn a_user_scope_name_and_a_repo_bound_one_live_side_by_side() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let p = place(&state, &cj, &st);
        let user = [w("linear", "https://mcp.linear.example/mcp")];
        let repo = [rw(
            "sentry",
            "https://mcp.sentry.example/mcp",
            APP,
            "/w/app",
        )];
        apply_all(&p, SERVER, HELPER, &user, &repo, Agreed::default()).unwrap();
        // The plain `apply` (an older caller, uninstall) gives the repo-bound one back.
        let a = apply(&p, SERVER, HELPER, &user, None).unwrap();
        assert_eq!(a.names, vec!["linear"]);
        let v = read(&cj);
        assert!(is_broker_entry(&v["mcpServers"]["linear"]));
        assert!(v["projects"]["/w/app"]["mcpServers"]
            .get("sentry")
            .is_none());
    }

    #[test]
    fn the_pools_mcp_entry_is_written_unless_a_pool_here_has_one() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let p = place(&state, &cj, &st);
        let e = pool_entry(SERVER, HELPER);
        assert_eq!(e["url"], "https://fleet.example.com/fleet/v1/pool-mcp");
        let s = apply_pool(&p, Some(e.clone()), None).unwrap();
        assert_eq!(s.written.as_ref(), Some(&e));
        assert_eq!(read(&cj)["mcpServers"]["pooltime"], e);
        assert!(!std::fs::read_to_string(&cj).unwrap().contains("Bearer"));
        // Offered no longer: taken out.
        let s = apply_pool(&p, None, Some("off".into())).unwrap();
        assert!(s.written.is_none());
        assert!(read(&cj)["mcpServers"].get("pooltime").is_none());

        // A pool on this machine registered its own: never touched.
        let local = json!({"type": "http", "url": "http://127.0.0.1:3460/mcp", "headers": {"Authorization": "Bearer local"}});
        crate::claude_code::patch_json(&cj, |top| {
            top["mcpServers"]["pooltime"] = local.clone();
            true
        })
        .unwrap();
        let s = apply_pool(&p, Some(e.clone()), None).unwrap();
        assert!(s.written.is_none());
        assert!(s.why_not.unwrap().contains("its own"));
        assert_eq!(read(&cj)["mcpServers"]["pooltime"], local);
        apply_pool(&p, None, None).unwrap();
        assert_eq!(read(&cj)["mcpServers"]["pooltime"], local);

        // The owner deletes the agent's entry: it stays deleted until `agent mcp use`.
        crate::claude_code::patch_json(&cj, |top| {
            top["mcpServers"]
                .as_object_mut()
                .unwrap()
                .shift_remove("pooltime");
            true
        })
        .unwrap();
        apply_pool(&p, Some(e.clone()), None).unwrap();
        crate::claude_code::patch_json(&cj, |top| {
            top["mcpServers"]
                .as_object_mut()
                .unwrap()
                .shift_remove("pooltime");
            true
        })
        .unwrap();
        let s = apply_pool(&p, Some(e.clone()), None).unwrap();
        assert!(s.released);
        assert!(read(&cj)["mcpServers"].get("pooltime").is_none());
        clear_released(&state, "claude-personal").unwrap();
        apply_pool(&p, Some(e.clone()), None).unwrap();
        assert_eq!(read(&cj)["mcpServers"]["pooltime"], e);
    }

    /// A failed write never releases a repo-bound name or the pool's entry: the next pass
    /// writes them instead of taking what is there for the owner's edit.
    #[cfg(unix)]
    #[test]
    fn a_failed_write_never_releases_a_repo_bound_name_or_the_pool_entry() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let (cj, st, state) = (
            home.join(".claude.json"),
            home.join("settings.json"),
            d.path().join("fleet"),
        );
        let mine = json!({"type": "http", "url": "https://mcp.sentry.example/mcp"});
        std::fs::write(
            &cj,
            serde_json::to_vec(&json!({"projects": {"/w/app": {"mcpServers": {"sentry": mine}}}}))
                .unwrap(),
        )
        .unwrap();
        let p = place(&state, &cj, &st);
        let repo = [rw(
            "sentry",
            "https://mcp.sentry.example/mcp",
            APP,
            "/w/app",
        )];
        let pool = pool_entry(SERVER, HELPER);
        // No temp file can be made beside .claude.json: the writes fail after the pre-save.
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o500)).unwrap();
        let r = apply_all(&p, SERVER, HELPER, &[], &repo, Agreed::default());
        let rp = apply_pool(&p, Some(pool.clone()), None);
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        if r.is_ok() || rp.is_ok() {
            return; // running as root: permissions don't stop the write
        }
        let a = apply_all(&p, SERVER, HELPER, &[], &repo, Agreed::default()).unwrap();
        assert!(a.projects_released.is_empty(), "{a:?}");
        assert!(is_broker_entry(
            &read(&cj)["projects"]["/w/app"]["mcpServers"]["sentry"]
        ));
        let s = apply_pool(&p, Some(pool.clone()), None).unwrap();
        assert!(!s.released);
        assert_eq!(read(&cj)["mcpServers"]["pooltime"], pool);
        // And the owner's entry is still what giving it back restores.
        apply_all(&p, SERVER, HELPER, &[], &[], Agreed::default()).unwrap();
        assert_eq!(
            read(&cj)["projects"]["/w/app"]["mcpServers"]["sentry"],
            mine
        );
    }

    #[test]
    fn the_header_is_given_for_the_pool_mcp_too() {
        assert!(header_json(
            "https://fleet.example.com",
            RELAY,
            key,
            "tok-1",
            Some("https://fleet.example.com/fleet/v1/pool-mcp"),
            None
        )
        .is_ok());
        assert!(header_json(
            "https://fleet.example.com",
            RELAY,
            key,
            "tok-1",
            Some("https://fleet.example.com/fleet/v1/pool-mcp-evil"),
            None
        )
        .is_err());
    }

    #[test]
    fn header_helper_allows_the_fleet_mcp_path() {
        let ok = |u: &str| {
            header_json(
                "https://fleet.example.com",
                RELAY,
                key,
                "tok-1",
                Some(u),
                None,
            )
            .is_ok()
        };
        assert!(ok(
            "https://fleet.example.com/fleet/v1/fleet-mcp/claude-personal"
        ));
        assert!(!ok("https://fleet.example.com/fleet/v1/fleet-mcp"));
        assert!(!ok("https://fleet.example.com/fleet/v1/fleet-mcp-evil/x"));
        assert!(!ok(
            "https://evil.example.com/fleet/v1/fleet-mcp/claude-personal"
        ));
    }

    /// Only the fleet's own MCP server is told which session asks.
    #[test]
    fn the_session_goes_to_the_fleets_own_tools_only() {
        let says = |path: &str, session: &str| {
            let url = format!("https://fleet.example.com/fleet/v1/{path}");
            let h = header_json(
                "https://fleet.example.com",
                RELAY,
                key,
                "t",
                Some(&url),
                Some(session),
            );
            let v: Value = serde_json::from_str(&h.unwrap()).unwrap();
            v.get(crate::fleet::proto::SESSION_HEADER).cloned()
        };
        assert_eq!(says("fleet-mcp/claude", "a1-b2"), Some(json!("a1-b2")));
        assert_eq!(says("fleet-mcp/claude", "a1\r\nX: y"), None);
        assert_eq!(says("mcp/claude/slack", "a1-b2"), None);
    }

    /// As Claude Code runs the helper: this test's process is a child of the one the file names.
    #[test]
    fn the_session_is_read_from_the_process_that_runs_it() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(session_of_this(d.path()), None);
        let sessions = d.path().join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        let above = std::os::unix::process::parent_id();
        let far = parent_of(above).filter(|p| *p > 1).unwrap_or(above);
        for (pid, id) in [(far, "far"), (above, "near")] {
            let said = json!({ "sessionId": id }).to_string();
            std::fs::write(sessions.join(format!("{pid}.json")), said).unwrap();
            assert_eq!(session_of_this(d.path()).as_deref(), Some(id));
        }
    }

    #[test]
    fn agent_writes_pooltime_fleet_entry_and_releases_edited_one() {
        let d = tempfile::tempdir().unwrap();
        let (cj, st, state) = (
            d.path().join(".claude.json"),
            d.path().join("settings.json"),
            d.path().join("fleet"),
        );
        let p = place(&state, &cj, &st);
        let e = fleet_entry(SERVER, "claude-personal", HELPER);
        assert_eq!(
            e,
            json!({
                "type": "http",
                "url": "https://fleet.example.com/fleet/v1/fleet-mcp/claude-personal",
                "headersHelper": HELPER,
            })
        );
        assert!(is_fleet_entry(&e));
        assert!(!is_pool_entry(&e) && !is_broker_entry(&e));
        let s = apply_fleet(&p, Some(e.clone())).unwrap();
        assert_eq!(s.written.as_ref(), Some(&e));
        assert_eq!(read(&cj)["mcpServers"][FLEET_MCP_NAME], e);
        assert!(state.join("mcp-fleet-claude-personal.json").exists());
        // Peers off (or the server pinned): taken out.
        let s = apply_fleet(&p, None).unwrap();
        assert!(s.written.is_none());
        assert!(read(&cj)["mcpServers"].get(FLEET_MCP_NAME).is_none());

        // An entry of the owner's under the name is never touched.
        let theirs = json!({"type": "http", "url": "https://mcp.example.com/x"});
        crate::claude_code::patch_json(&cj, |top| {
            top["mcpServers"][FLEET_MCP_NAME] = theirs.clone();
            true
        })
        .unwrap();
        let s = apply_fleet(&p, Some(e.clone())).unwrap();
        assert!(s.written.is_none());
        assert_eq!(read(&cj)["mcpServers"][FLEET_MCP_NAME], theirs);
        apply_fleet(&p, None).unwrap();
        assert_eq!(read(&cj)["mcpServers"][FLEET_MCP_NAME], theirs);
        crate::claude_code::patch_json(&cj, |top| {
            top["mcpServers"]
                .as_object_mut()
                .unwrap()
                .shift_remove(FLEET_MCP_NAME);
            true
        })
        .unwrap();

        // The owner edits the agent's entry: released, kept as they left it, also when peers go off.
        apply_fleet(&p, Some(e.clone())).unwrap();
        let edited = json!({"type": "http", "url": e["url"], "headers": {"X-Mine": "1"}});
        crate::claude_code::patch_json(&cj, |top| {
            top["mcpServers"][FLEET_MCP_NAME] = edited.clone();
            true
        })
        .unwrap();
        let s = apply_fleet(&p, Some(e.clone())).unwrap();
        assert!(s.released);
        assert_eq!(read(&cj)["mcpServers"][FLEET_MCP_NAME], edited);
        apply_fleet(&p, None).unwrap();
        assert_eq!(read(&cj)["mcpServers"][FLEET_MCP_NAME], edited);
        // `agent mcp use` takes it back.
        clear_released(&state, "claude-personal").unwrap();
        crate::claude_code::patch_json(&cj, |top| {
            top["mcpServers"]
                .as_object_mut()
                .unwrap()
                .shift_remove(FLEET_MCP_NAME);
            true
        })
        .unwrap();
        apply_fleet(&p, Some(e.clone())).unwrap();
        assert_eq!(read(&cj)["mcpServers"][FLEET_MCP_NAME], e);
    }

    #[test]
    fn the_laptop_opts_out_by_default() {
        let c = BrokerConfig::default();
        assert!(c.enabled(MachineRole::Heavy));
        assert!(!c.enabled(MachineRole::Light));
        let on = BrokerConfig {
            mode: BrokerMode::On,
            ..Default::default()
        };
        assert!(on.enabled(MachineRole::Light));
    }
}
