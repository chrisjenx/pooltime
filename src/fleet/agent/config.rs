//! `fleet/agent.toml`: where the server is, who this machine is, and how to run Claude Code here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::fsutil::atomic_write;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentConfig {
    pub server: String,
    /// A credential: never logged (see `Debug`).
    pub token: String,
    pub machine: String,
    /// Pinned server certificate (read only under `trust = "pinned"`; its folder is the fleet dir).
    pub cert: PathBuf,
    /// How the server is trusted: absent (pinned to `cert`) unless the join code said `system`.
    #[serde(default, skip_serializing_if = "crate::fleet::tls::Trust::is_pinned")]
    pub trust: crate::fleet::tls::Trust,
    /// `pooltime assistant` turned fleet mode on here, for this one machine ([`crate::cli::alone`]):
    /// Claude Code reaches the server's tools through the loopback relay, as the server's own
    /// certificate is one it doesn't take.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alone: bool,
    #[serde(default = "default_claude")]
    pub claude: Vec<String>,
    /// Claude Code config dir when it isn't `~/.claude`; passed as `CLAUDE_CONFIG_DIR`.
    #[serde(default)]
    pub claude_config_dir: Option<PathBuf>,
    /// Claude Code profiles (settings dirs, `~` allowed) this agent serves; the first is the
    /// default for new sessions and the only one the agent ever writes to. Empty: the one
    /// profile `claude_config_dir` (else the environment's, else `~/.claude`) names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claude_profiles: Vec<String>,
    /// The fleet server's inference gateway this machine was pointed at when it joined, so a
    /// profile using it counts as pooled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_url: Option<String>,
    /// `[user@]host` a view uses to attach to this machine.
    #[serde(default)]
    pub ssh: Option<String>,
    /// Repo name to directory.
    #[serde(default)]
    pub repos: BTreeMap<String, String>,
    /// Folders whose subfolders are offered too (git repos or not; hidden ones aren't), e.g. `~/git`.
    /// Only `repos` are ever cleaned up automatically.
    #[serde(default)]
    pub repo_roots: Vec<String>,
    /// Where a GitHub project a new session asks for is cloned when this machine has no copy
    /// (`~` allowed); by default the first of `repo_roots`, else `~/git`. With no
    /// `repo_roots`, the git checkouts directly in it are offered as repos too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_root: Option<String>,
    /// Hidden folders directly in home (`~` allowed, e.g. `~/.mytool`) whose files a session's
    /// references open, and where a session's work tree can be a root, as if they weren't
    /// hidden. Credentials and settings folders (`.ssh`, `.config`, `.claude*`, …) never are:
    /// they are ignored, with a warning when the agent starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub share_hidden: Vec<PathBuf>,
    #[serde(default)]
    pub custom_probe: Option<Vec<String>>,
    /// The old capacity setting: the default 8 (written into every `agent.toml`) counts as
    /// unset; any other value is an explicit capacity ([`AgentConfig::capacity_for`]).
    #[serde(default = "default_max_sessions")]
    pub max_sessions: u32,
    /// `heavy` (the default: a desktop or mini) or `light` (too little memory for builds:
    /// placement sends light sessions there and keeps those that build off it).
    #[serde(default, skip_serializing_if = "is_heavy")]
    pub role: crate::fleet::proto::MachineRole,
    /// `local` (the machine the owner works at: a laptop) or `remote`. Unset is not written and
    /// counts as `remote`; a headless service install sets `remote`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<crate::fleet::proto::MachineLocation>,
    /// Project weight units this machine carries; unset derives it from the hardware.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<u32>,
    /// Install new pooltime releases on its own and restart onto them.
    #[serde(default = "default_auto_update")]
    pub auto_update: bool,
    #[serde(default)]
    pub cleanup: CleanupConfig,
    /// Claude Code files shared with the other machines through a mounted folder.
    #[serde(default)]
    pub share: super::share::ShareConfig,
    /// Whether sessions may be rewound here.
    #[serde(default, skip_serializing_if = "RewindConfig::is_default")]
    pub rewind: RewindConfig,
    /// Whether idle sessions move to a newly installed Claude Code by themselves.
    #[serde(default, skip_serializing_if = "RespawnConfig::is_default")]
    pub respawn: RespawnConfig,
    /// Whether sessions go on by themselves after a reboot or a power cut.
    #[serde(default, skip_serializing_if = "ResumeConfig::is_default")]
    pub resume: ResumeConfig,
    /// Whether files views upload are fetched into sessions' folders here.
    #[serde(default, skip_serializing_if = "UploadsConfig::is_default")]
    pub uploads: UploadsConfig,
    /// Display names by profile id, over the derived ones ("claude-work" → "Work").
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profile_labels: BTreeMap<String, String>,
    /// Port tunnels to this machine's loopback dev servers.
    #[serde(default, skip_serializing_if = "TunnelConfig::is_default")]
    pub tunnel: TunnelConfig,
    /// Opening this machine's sessions in a view through the server (no ssh).
    #[serde(default, skip_serializing_if = "AttachConfig::is_default")]
    pub attach: AttachConfig,
    /// `[shell]`: shells other fleet machines and the admin view open here through the server
    /// (`pooltime ssh`).
    #[serde(default, skip_serializing_if = "ShellConfig::is_default")]
    pub shell: ShellConfig,
    /// `[colors]`: folder (`~` allowed) → the colour a new session in it, or anywhere under it,
    /// gets (`/color`'s names); the deepest folder wins. See [`super::colors`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub colors: BTreeMap<String, String>,
    /// `[mcp_broker]`: whether the fleet server's brokered MCP servers are used here.
    #[serde(default, skip_serializing_if = "super::mcp::BrokerConfig::is_default")]
    pub mcp_broker: super::mcp::BrokerConfig,
    /// `[credentials]`: command-line sign-ins (gh, …) this machine publishes to the fleet.
    #[serde(
        default,
        skip_serializing_if = "super::credentials::CredentialsConfig::is_default"
    )]
    pub credentials: super::credentials::CredentialsConfig,
    /// `[peers]`: sessions on other machines listed as local peers (macOS only).
    #[serde(default, skip_serializing_if = "PeersConfig::is_default")]
    pub peers: PeersConfig,
    /// `[secrets]`: whether this machine takes the fleet server's Bitwarden login.
    #[serde(default, skip_serializing_if = "SecretsConfig::is_default")]
    pub secrets: SecretsConfig,
    /// `[inference]`: the loopback relay that carries Claude Code's inference to the pool over
    /// the fleet server's TLS ([`super::inference`]).
    #[serde(default, skip_serializing_if = "InferenceConfig::is_default")]
    pub inference: InferenceConfig,
    /// `[dialogs]`: answers to each question of a session's dialog ([`super::dialogs`]).
    #[serde(default, skip_serializing_if = "DialogsConfig::is_default")]
    pub dialogs: DialogsConfig,
    /// `[prompts]`: Claude Code's permission prompts ([`super::prompts`], [`super::own_worktree`]).
    #[serde(default, skip_serializing_if = "PromptsConfig::is_default")]
    pub prompts: PromptsConfig,
    /// How often the agent looks for changes to report; not configurable (tests slow it down).
    #[serde(skip, default = "default_report_every")]
    pub report_every: std::time::Duration,
    /// The fleet folder this agent.toml was read from ([`AgentConfig::load`]), resolved (no
    /// links) when it was read; never a field of the file: `cert`'s folder is the file's own
    /// word.
    #[serde(skip)]
    pub loaded_from: LoadedFrom,
}

/// Where an [`AgentConfig`] was read from (`None`: made in code, not read). Not part of what a
/// config is: two configs equal but for this are equal.
#[derive(Clone, Debug, Default)]
pub struct LoadedFrom(pub Option<PathBuf>);

impl PartialEq for LoadedFrom {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

pub fn default_report_every() -> std::time::Duration {
    std::time::Duration::from_secs(2)
}

/// `[cleanup]`: what the agent may delete on its own (only work that is safe elsewhere).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanupConfig {
    pub enabled: bool,
    /// A merged, clean, pushed worktree is removed once untouched this long.
    pub worktree_idle_hours: u64,
    /// Look after the worktrees of every project on the machine, not only the listed ones
    /// (`--repo`): in the others, those in `.claude/worktrees/`.
    pub every_repo: bool,
    pub interval_minutes: u64,
    /// Caches trimmed to a cap; one at the path of a built-in cache replaces it.
    pub caches: Vec<CacheConfig>,
    /// Delete the build output (untracked, git-ignored `target/` and `build/` folders) of
    /// merged worktrees at once, without the idle wait; the source stays.
    pub build_output: bool,
    /// Build output nothing wrote to for this many hours goes, merged or not
    /// ([`super::cleanup::idle_builds`]). 0 (the default) turns it off.
    pub build_output_hours: u64,
    /// Trim the usual build caches when they exist: Xcode DerivedData (40 GB), Gradle's build
    /// cache and transforms (20 GB each), cargo's registry cache (10 GB).
    pub builtin_caches: bool,
    /// Below this much free disk, old builds and caches go until this much is free again
    /// ([`super::cleanup::headroom`]). 0 turns it off.
    pub keep_free_percent: u64,
    /// A build or cache entry counts as old once nothing wrote to it for this many days (at
    /// least 1). When those aren't enough, ones older than a day go too.
    pub old_days: u64,
    /// `on` (the default), `report` (every cleaner plans and logs, nothing is deleted) or `off`.
    pub mode: CleanupMode,
    /// Cleaner ids turned off on this machine (`worktrees`, `build-output`, `caches`,
    /// `session-folders`, `temp-folders`, `conversations`).
    pub off: Vec<String>,
    /// Cleaner ids that only plan and log here.
    pub report_only: Vec<String>,
    /// A worktree whose HEAD is on a remote branch but not merged goes after this many idle days.
    pub on_remote_days: u64,
    /// A worktree with commits only on its local branch goes after this many idle days (a
    /// backup ref under `refs/pooltime/kept/` keeps the commits).
    pub local_days: u64,
    /// But one in a `.claude/worktrees/` goes after this many idle days, however its work is
    /// kept, also while a session has it.
    pub stale_days: u64,
    /// A subagent's worktree (`agent-<17 hex>`), never pushed, goes after this many idle days
    /// (with a backup ref).
    pub subagent_days: u64,
    /// A clean worktree in a `.claude/worktrees/` whose work landed goes after this many hours when
    /// only sessions that are done, or quiet subagents, have it. One that no session has goes once
    /// nothing changed in it for 10 minutes, merged or not (a backup ref keeps commits that didn't land)
    /// ([`super::cleanup::claims`]).
    pub unclaimed_hours: u64,
    /// A finished session whose pull request merged loses its worktree after this many quiet
    /// minutes (unless pinned).
    pub merged_settle_minutes: u64,
    /// Ask `gh` whether a branch's pull request was merged with exactly the worktree's HEAD
    /// (squash merges leave no ancestry); without it only git ancestry counts.
    pub gh: bool,
    /// Where sessions with no project get their folders.
    pub sessions_root: PathBuf,
    /// A no-project folder goes to the trash this many days after its session finished.
    pub folder_finished_days: u64,
    /// And is deleted from the trash this many days later.
    pub folder_trash_days: u64,
    /// Old leftovers in the system's temporary folders: `on` (delete them), `report` (plan and
    /// log only) or `off`.
    pub temp_folders: CleanupMode,
    /// A leftover there counts as old once nothing in it changed for this many days (at least 1).
    pub temp_days: u64,
    /// One that holds a git repository with no remote waits this many days instead (never less
    /// than `temp_days`); 0 keeps them all. One with a remote always stays.
    pub temp_repo_days: u64,
    /// Of a session on no list any more, untouched this many days, its subagents' conversations
    /// and the tool output kept in files go; 0 keeps them as long as the conversation.
    pub conversation_extras_days: u64,
    /// And its conversation after this many; 0 keeps it. Text is kept of all that goes.
    pub conversation_days: u64,
    /// That text goes this many days after it was saved; 0 keeps it for good.
    pub conversation_text_days: u64,
}

/// `[cleanup] mode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupMode {
    #[default]
    On,
    Report,
    Off,
}

impl Default for CleanupConfig {
    fn default() -> Self {
        CleanupConfig {
            enabled: true,
            worktree_idle_hours: 24,
            every_repo: true,
            interval_minutes: 30,
            caches: Vec::new(),
            build_output: true,
            build_output_hours: 0,
            builtin_caches: true,
            keep_free_percent: 50,
            old_days: 3,
            mode: CleanupMode::On,
            off: Vec::new(),
            report_only: Vec::new(),
            on_remote_days: 30,
            local_days: 30,
            stale_days: 3,
            subagent_days: 2,
            unclaimed_hours: 3,
            merged_settle_minutes: 30,
            gh: true,
            sessions_root: PathBuf::from("~/pooltime-sessions"),
            folder_finished_days: 7,
            folder_trash_days: 2,
            temp_folders: CleanupMode::On,
            temp_days: 7,
            temp_repo_days: 30,
            conversation_extras_days: 1,
            conversation_days: 7,
            conversation_text_days: 365,
        }
    }
}

impl CleanupConfig {
    /// How cleaner `id` runs here: `off` and `report_only` name single cleaners, `mode` all.
    /// `temp_folders` can hold back the temporary folder cleaner too.
    pub fn mode_of(&self, id: &str) -> CleanupMode {
        let temp = id == super::cleanup::temp::ID;
        if self.mode == CleanupMode::Off
            || self.off.iter().any(|o| o == id)
            || temp && self.temp_folders == CleanupMode::Off
        {
            CleanupMode::Off
        } else if self.mode == CleanupMode::Report || self.report_only.iter().any(|o| o == id) {
            CleanupMode::Report
        } else if temp {
            self.temp_folders
        } else {
            CleanupMode::On
        }
    }

    /// The worktree idle limits per removal tier.
    pub fn limits(&self) -> super::worktrees::Limits {
        let days = |d: u64| std::time::Duration::from_secs(d.saturating_mul(86_400));
        super::worktrees::Limits {
            merged: std::time::Duration::from_secs(self.worktree_idle_hours.saturating_mul(3600)),
            on_remote: days(self.on_remote_days),
            local: days(self.local_days),
            stale: days(self.stale_days),
            subagent: days(self.subagent_days),
            unclaimed: std::time::Duration::from_secs(self.unclaimed_hours.saturating_mul(3600)),
        }
    }

    /// [`CleanupConfig::sessions_root`] with `~/` expanded against `home`. `None` (no folder
    /// sessions, nothing cleaned there) unless the result is an absolute folder below the home
    /// folder or elsewhere: never a relative path, `/`, the home folder itself or one of its
    /// parents, and never `..` anywhere (a cleaner deletes inside this folder).
    pub fn sessions_root_in(&self, home: Option<&std::path::Path>) -> Option<PathBuf> {
        let home = home.filter(|h| h.is_absolute() && h.parent().is_some());
        let root = match (self.sessions_root.strip_prefix("~"), home) {
            (Ok(rest), Some(h)) if !rest.as_os_str().is_empty() => h.join(rest),
            (Ok(_), _) => return None,
            (Err(_), _) => self.sessions_root.clone(),
        };
        let plain = root.is_absolute()
            && root.parent().is_some()
            && root
                .components()
                .all(|c| !matches!(c, std::path::Component::ParentDir));
        if !plain || home.is_some_and(|h| h.starts_with(&root)) {
            return None;
        }
        Some(root)
    }
}

/// `[rewind]`: rewinding sessions to an earlier prompt (`docs/fleet.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RewindConfig {
    pub enabled: bool,
    /// Try on Claude Code versions outside the tested range.
    pub any_claude_version: bool,
}

impl Default for RewindConfig {
    fn default() -> Self {
        RewindConfig {
            enabled: true,
            any_claude_version: false,
        }
    }
}

impl RewindConfig {
    fn is_default(&self) -> bool {
        *self == RewindConfig::default()
    }

    pub fn gate(&self) -> crate::fleet::claude::rewind::Gate {
        crate::fleet::claude::rewind::Gate {
            enabled: self.enabled,
            any_version: self.any_claude_version,
        }
    }
}

/// `[respawn]`: idle sessions restarted on a newly installed Claude Code (`docs/fleet.md`,
/// [`crate::fleet::claude::refresh`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RespawnConfig {
    pub enabled: bool,
    /// How long a session must have done nothing.
    pub idle_minutes: u64,
}

impl Default for RespawnConfig {
    fn default() -> Self {
        RespawnConfig {
            enabled: true,
            idle_minutes: 10,
        }
    }
}

impl RespawnConfig {
    fn is_default(&self) -> bool {
        *self == RespawnConfig::default()
    }

    /// How long a session must be idle to be respawned; `None` when only asked-for ones are.
    pub fn idle(&self) -> Option<std::time::Duration> {
        self.enabled
            .then(|| std::time::Duration::from_secs(self.idle_minutes.saturating_mul(60)))
    }
}

/// `[resume]`: sessions that go on by themselves once the machine is back (`docs/fleet.md`,
/// [`super::resume`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResumeConfig {
    pub enabled: bool,
}

impl Default for ResumeConfig {
    fn default() -> Self {
        ResumeConfig { enabled: true }
    }
}

impl ResumeConfig {
    fn is_default(&self) -> bool {
        *self == ResumeConfig::default()
    }
}

/// `[dialogs]`: whether views can answer each question of a session's dialog, through the pooltime
/// plugin's hook (`docs/fleet.md`, [`super::dialogs`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DialogsConfig {
    /// Off: the hook ends at once, and an answer goes as one text.
    pub answers: bool,
}

impl Default for DialogsConfig {
    fn default() -> Self {
        DialogsConfig { answers: true }
    }
}

impl DialogsConfig {
    fn is_default(&self) -> bool {
        *self == DialogsConfig::default()
    }
}

/// `[prompts]`: what the pooltime plugin's hook may do with Claude Code's permission prompts
/// (`docs/fleet.md`, "Entering a worktree without asking" and "Allow and Deny from a view").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptsConfig {
    /// In which projects entering a worktree of the session's own is answered yes
    /// ([`super::own_worktree`]). Read by the hook each time, so a change counts at once.
    pub own_worktrees: OwnWorktrees,
    /// A view can allow or deny a prompt ([`super::prompts`]). Off: the hook ends at once.
    pub answers: bool,
}

/// `[prompts] own_worktrees`: `true` for every project on the machine, or a list of GitHub projects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OwnWorktrees {
    All(bool),
    /// `owner/repo`, as the project's `origin` has it.
    Of(Vec<String>),
    /// Neither, so off. Kept as it is written, and no reason to refuse the rest of the file.
    Unknown(toml::Value),
}

impl Default for OwnWorktrees {
    fn default() -> Self {
        OwnWorktrees::All(false)
    }
}

impl From<bool> for OwnWorktrees {
    fn from(on: bool) -> Self {
        OwnWorktrees::All(on)
    }
}

impl OwnWorktrees {
    pub fn is_off(&self) -> bool {
        match self {
            OwnWorktrees::All(on) => !on,
            OwnWorktrees::Of(projects) => projects.is_empty(),
            OwnWorktrees::Unknown(_) => true,
        }
    }

    /// Whether it is on for the project whose `origin` is `host/owner/repo` in lower case (`None`: it
    /// has none that can be told). Only asked for where there is a list.
    pub fn covers(&self, origin: impl FnOnce() -> Option<String>) -> bool {
        match self {
            OwnWorktrees::All(on) => *on,
            OwnWorktrees::Of(projects) => origin().is_some_and(|o| {
                let named = |p: &String| {
                    crate::fleet::proto::valid_github_project(p)
                        && o == format!("github.com/{}", p.to_ascii_lowercase())
                };
                projects.iter().any(named)
            }),
            OwnWorktrees::Unknown(_) => false,
        }
    }
}

impl PromptsConfig {
    fn is_default(&self) -> bool {
        *self == PromptsConfig::default()
    }
}

/// What `pooltime agent set` changes in `[prompts]`; `None` leaves a key as it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PromptsChange {
    pub own_worktrees: Option<OwnWorktrees>,
    pub answers: Option<bool>,
}

impl PromptsChange {
    pub fn is_empty(&self) -> bool {
        self.own_worktrees.is_none() && self.answers.is_none()
    }

    /// `text` (an `agent.toml`) with these keys of `[prompts]` set and nothing else touched: every other
    /// setting, comment and blank line stays as it is, and so does a comment beside a key that is replaced.
    pub fn edit(&self, text: &str) -> anyhow::Result<String> {
        use toml_edit::{Array, Item, Table, TableLike, Value};
        fn put(table: &mut dyn TableLike, key: &str, mut new: Value) {
            match table.get_mut(key) {
                Some(old) => {
                    if let Some(old) = old.as_value() {
                        *new.decor_mut() = old.decor().clone();
                    }
                    *old = Item::Value(new);
                }
                None => {
                    table.insert(key, Item::Value(new));
                }
            }
        }
        let mut doc = crate::config::parse_to_edit(text).context("parse agent.toml")?;
        let root = doc.as_table_mut();
        if !root.contains_key("prompts") {
            root.insert("prompts", Item::Table(Table::new()));
        }
        let prompts = root["prompts"]
            .as_table_like_mut()
            .context("[prompts] in agent.toml is not a table")?;
        match &self.own_worktrees {
            None => {}
            Some(OwnWorktrees::All(on)) => put(prompts, "own_worktrees", (*on).into()),
            Some(OwnWorktrees::Of(projects)) => {
                let list: Array = projects.iter().map(String::as_str).collect();
                put(prompts, "own_worktrees", list.into());
            }
            Some(OwnWorktrees::Unknown(_)) => anyhow::bail!("own_worktrees takes a bool or a list"),
        }
        if let Some(on) = self.answers {
            put(prompts, "answers", on.into());
        }
        Ok(doc.to_string())
    }
}

/// `[tunnel]`: opening this machine's loopback ports in a view's browser (`docs/fleet.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TunnelConfig {
    /// Report the ports sessions listen on and open tunnels to them.
    pub enabled: bool,
    /// Also open ports no session owns, when a view asks for one by number.
    pub any_port: bool,
}

impl Default for TunnelConfig {
    fn default() -> Self {
        TunnelConfig {
            enabled: true,
            any_port: false,
        }
    }
}

impl TunnelConfig {
    fn is_default(&self) -> bool {
        *self == TunnelConfig::default()
    }
}

/// `[inference]`: Claude Code's inference to the pool through the fleet server
/// ([`super::inference`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InferenceConfig {
    /// Serve the loopback relay and point the profiles using the fleet's pool at it, while the
    /// server relays inference. Off: profiles use the pool's own URL (`gateway_url`).
    pub relay: bool,
    /// The relay's port on 127.0.0.1. Not the pool's 3460, so a pool on this machine keeps it.
    pub port: u16,
}

impl Default for InferenceConfig {
    fn default() -> Self {
        InferenceConfig {
            relay: true,
            port: super::inference::DEFAULT_PORT,
        }
    }
}

impl InferenceConfig {
    fn is_default(&self) -> bool {
        *self == InferenceConfig::default()
    }

    /// The URL profiles use for the relay.
    pub fn relay_url(&self) -> String {
        super::inference::relay_url(self.port)
    }
}

/// `[peers]`: other machines' sessions as local peers (`docs/fleet.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeersConfig {
    /// Publish stand-ins for other machines' sessions (macOS only).
    pub enabled: bool,
    /// Profile ids peered; empty = every served profile.
    pub profiles: Vec<String>,
    /// Others may start sessions here through `fleet_start`.
    pub accept_starts: bool,
    /// Sessions on other machines may message sessions here.
    pub inbound: bool,
    /// pooltime tells a session here of its commands that never end.
    pub stuck_notices: bool,
}

impl Default for PeersConfig {
    fn default() -> Self {
        PeersConfig {
            enabled: true,
            profiles: Vec::new(),
            accept_starts: true,
            inbound: true,
            stuck_notices: true,
        }
    }
}

impl PeersConfig {
    pub fn is_default(&self) -> bool {
        *self == PeersConfig::default()
    }

    /// Whether profile `id` is peered (by the `profiles` filter only).
    pub fn wants_profile(&self, id: &str) -> bool {
        self.profiles.is_empty() || self.profiles.iter().any(|p| p == id)
    }
}

/// `[attach]`: a view opening this machine's sessions' `claude attach` through the fleet
/// server, with no ssh (`docs/fleet.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AttachConfig {
    pub enabled: bool,
}

impl Default for AttachConfig {
    fn default() -> Self {
        AttachConfig { enabled: true }
    }
}

impl AttachConfig {
    fn is_default(&self) -> bool {
        *self == AttachConfig::default()
    }
}

/// `[shell]`: the SSH server inside the agent, reached only through the fleet server
/// (`pooltime ssh`, `docs/fleet.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    /// Lists the `ssh` capability: this machine takes shells and may open them elsewhere.
    pub enabled: bool,
    /// SSH connections open here at once.
    pub max_sessions: u32,
    /// Minutes without any channel data either way before a connection is closed; 0: never.
    pub idle_minutes: u64,
    /// The shell to run instead of the user's login shell (its absolute path).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_shell: Option<String>,
    /// Who may open a shell here: machine names, and `view:NAME` for the admin's view NAME.
    /// Empty: every fleet machine and the admin's view. Checked here, not only by the server.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow_from: Vec<String>,
}

impl Default for ShellConfig {
    fn default() -> Self {
        ShellConfig {
            enabled: true,
            max_sessions: 8,
            idle_minutes: 60,
            login_shell: None,
            allow_from: Vec::new(),
        }
    }
}

impl ShellConfig {
    fn is_default(&self) -> bool {
        *self == ShellConfig::default()
    }
}

/// `[secrets]`: `pooltime secrets` on this machine (`docs/secrets.md`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretsConfig {
    /// Take the fleet server's Bitwarden login into `~/.pooltime/secrets/creds`. Unset: every
    /// macOS machine but a `light` one does; `false` keeps the login typed here
    /// (`pooltime secrets setup`) and never changes it; `true` takes it on a light one too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet_login: Option<bool>,
}

impl SecretsConfig {
    fn is_default(&self) -> bool {
        *self == SecretsConfig::default()
    }
}

impl AgentConfig {
    /// This machine takes the fleet server's Bitwarden login (`os`: `std::env::consts::OS`;
    /// `pooltime secrets` is macOS only; `fleet_dir`: where agent.toml is). Unset: every Mac but
    /// a light one, and but one whose setup left secrets off (`--no-secrets`: its marker there
    /// with no `secrets_profile`), or couldn't ask yet.
    pub fn takes_secrets_login(&self, os: &str, fleet_dir: &std::path::Path) -> bool {
        os == "macos"
            && self.secrets.fleet_login.unwrap_or_else(|| {
                let opted_out = self.share.secrets_profile.is_empty()
                    && fleet_dir.join(SETUP_SECRETS_MARK).exists()
                    || fleet_dir.join(SETUP_ASK_MARK).exists();
                self.role != crate::fleet::proto::MachineRole::Light && !opted_out
            })
    }
}

/// What the setup script leaves beside agent.toml once it decided about secrets for the machine.
pub const SETUP_SECRETS_MARK: &str = "setup-secrets.done";

/// What it leaves there while the owner still has to be asked about them (no terminal).
pub const SETUP_ASK_MARK: &str = "setup-login.ask";

/// `[uploads]`: files a view uploads into a session's folder (`docs/fleet.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UploadsConfig {
    pub enabled: bool,
}

impl Default for UploadsConfig {
    fn default() -> Self {
        UploadsConfig { enabled: true }
    }
}

impl UploadsConfig {
    fn is_default(&self) -> bool {
        *self == UploadsConfig::default()
    }
}

/// A directory whose oldest top-level entries are deleted while it is over `max_gb`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CacheConfig {
    pub path: PathBuf,
    pub max_gb: f64,
}

fn default_claude() -> Vec<String> {
    vec!["claude".into()]
}

/// `max_sessions` when nobody set it.
pub const DEFAULT_MAX_SESSIONS: u32 = 8;

fn default_max_sessions() -> u32 {
    DEFAULT_MAX_SESSIONS
}

fn is_heavy(r: &crate::fleet::proto::MachineRole) -> bool {
    *r == crate::fleet::proto::MachineRole::Heavy
}

/// Capacity from the hardware: `min(cores / 1.5, memory GiB / 5)`, halved on a `light`
/// machine, at least 1. `None` when the cores are unknown.
pub fn derived_capacity(
    cores: u32,
    mem_bytes: Option<u64>,
    role: crate::fleet::proto::MachineRole,
) -> Option<u32> {
    if cores == 0 {
        return None;
    }
    let by_cpu = f64::from(cores) / 1.5;
    let by_mem = mem_bytes.map_or(f64::INFINITY, |b| b as f64 / f64::from(1u32 << 30) / 5.0);
    let mut cap = by_cpu.min(by_mem).floor();
    if role == crate::fleet::proto::MachineRole::Light {
        cap = (cap / 2.0).floor();
    }
    Some((cap as u32).max(1))
}

fn default_auto_update() -> bool {
    true
}

impl std::fmt::Debug for AgentConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentConfig")
            .field("server", &self.server)
            .field("token", &"<redacted>")
            .field("machine", &self.machine)
            .field("claude", &self.claude)
            .field("ssh", &self.ssh)
            .field("repos", &self.repos)
            .finish_non_exhaustive()
    }
}

impl AgentConfig {
    pub fn new(server: String, token: String, machine: String, cert: PathBuf) -> AgentConfig {
        AgentConfig {
            server,
            token,
            machine,
            cert,
            trust: Default::default(),
            alone: false,
            claude: default_claude(),
            claude_config_dir: None,
            claude_profiles: Vec::new(),
            gateway_url: None,
            ssh: None,
            repos: BTreeMap::new(),
            repo_roots: Vec::new(),
            clone_root: None,
            share_hidden: Vec::new(),
            custom_probe: None,
            max_sessions: default_max_sessions(),
            role: Default::default(),
            location: None,
            capacity: None,
            auto_update: default_auto_update(),
            cleanup: CleanupConfig::default(),
            share: Default::default(),
            rewind: RewindConfig::default(),
            respawn: RespawnConfig::default(),
            resume: ResumeConfig::default(),
            uploads: UploadsConfig::default(),
            profile_labels: BTreeMap::new(),
            tunnel: TunnelConfig::default(),
            attach: AttachConfig::default(),
            shell: ShellConfig::default(),
            colors: BTreeMap::new(),
            mcp_broker: Default::default(),
            credentials: Default::default(),
            peers: PeersConfig::default(),
            secrets: SecretsConfig::default(),
            loaded_from: LoadedFrom::default(),
            inference: InferenceConfig::default(),
            dialogs: DialogsConfig::default(),
            prompts: PromptsConfig::default(),
            report_every: default_report_every(),
        }
    }

    /// The capacity this machine reports: `capacity` when set, else a `max_sessions` other than
    /// the default 8, else [`derived_capacity`] (else the default 8). Explicit values are never
    /// halved for the `light` role.
    pub fn capacity_for(&self, cores: u32, mem_bytes: Option<u64>) -> u32 {
        if let Some(c) = self.capacity {
            return c.max(1);
        }
        if self.max_sessions != DEFAULT_MAX_SESSIONS {
            return self.max_sessions.max(1);
        }
        derived_capacity(cores, mem_bytes, self.role).unwrap_or(DEFAULT_MAX_SESSIONS)
    }

    /// How the agent runs Claude Code: the configured command, with `CLAUDE_CONFIG_DIR` set when
    /// a config dir is configured, and a UTF-8 locale when the agent has none (launchd gives it
    /// none, and the sessions' shells and scripts inherit that).
    pub fn claude_cli(&self) -> crate::fleet::claude::ClaudeCli {
        self.claude_cli_in(|k| std::env::var_os(k))
    }

    fn claude_cli_in(
        &self,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> crate::fleet::claude::ClaudeCli {
        let mut cli = crate::fleet::claude::ClaudeCli::new(self.claude.clone());
        if let Some((k, v)) = crate::util::utf8_locale(env) {
            cli.env.insert(k.into(), v.into());
        }
        if let Some(dir) = &self.claude_config_dir {
            cli.config_dir = Some(dir.clone());
            cli.env.insert(
                "CLAUDE_CONFIG_DIR".into(),
                dir.to_string_lossy().into_owned(),
            );
        }
        cli
    }

    /// The settings dirs of the profiles this agent serves, the default first: the expanded
    /// `claude_profiles`, else the one of `claude_config_dir`, the `claude` command's
    /// `env CLAUDE_CONFIG_DIR=…` prefix, `env_dir` (the environment's `CLAUDE_CONFIG_DIR`) or
    /// `~/.claude`.
    pub fn profile_dirs(&self, env_dir: Option<PathBuf>) -> Vec<PathBuf> {
        if !self.claude_profiles.is_empty() {
            return self
                .claude_profiles
                .iter()
                .map(|p| expand_home(p))
                .collect();
        }
        let dir = self
            .claude_config_dir
            .clone()
            .or_else(|| prefix_config_dir(&self.claude))
            .or(env_dir.filter(|d| !d.as_os_str().is_empty()))
            .unwrap_or_else(|| {
                crate::config::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".claude")
            });
        vec![dir]
    }

    /// The command a view runs (locally or over ssh) to attach here; split on whitespace. It
    /// pins what this agent itself uses, so the view's own shell cannot pick another Claude
    /// Code: the program as an absolute path, and the config dir (configured, else the one in
    /// the agent's environment).
    pub fn attach_cmd(&self) -> String {
        self.attach_cmd_in(
            std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from),
            std::env::var_os("PATH"),
        )
    }

    fn attach_cmd_in(&self, env_dir: Option<PathBuf>, path: Option<std::ffi::OsString>) -> String {
        let cmd = resolved_words(&self.claude, path).join(" ");
        match self
            .claude_config_dir
            .clone()
            .or(env_dir.filter(|d| !d.as_os_str().is_empty()))
        {
            Some(dir) => format!("env CLAUDE_CONFIG_DIR={} {cmd}", dir.display()),
            None => cmd,
        }
    }

    /// The configured repos plus every folder directly under `repo_roots` (configured names
    /// win). Plain folders count too, so a new project folder can get its first session before
    /// it is a git repo; hidden ones (`.cache`, …) don't.
    ///
    /// With no `repo_roots`, the git checkouts in [`Self::clone_root`] count too: where a repo
    /// cloned for a session goes (and what setup cloned there).
    pub fn all_repos(&self) -> BTreeMap<String, String> {
        let mut all = self.repos.clone();
        for root in &self.repo_roots {
            add_folders(&mut all, &expand_home(root), false);
        }
        // Unit tests never read the home folder.
        if self.repo_roots.is_empty() && (self.clone_root.is_some() || !cfg!(test)) {
            add_folders(&mut all, &self.clone_root(), true);
        }
        all
    }

    /// The folders projects are in: `repo_roots` and [`Self::clone_root`].
    pub fn project_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = self.repo_roots.iter().map(|r| expand_home(r)).collect();
        // Unit tests never read the home folder.
        if self.clone_root.is_some() || !cfg!(test) {
            roots.push(self.clone_root());
        }
        roots
    }

    /// Where a repo cloned for a session goes: `clone_root`, else the first of `repo_roots`,
    /// else `~/git`.
    pub fn clone_root(&self) -> PathBuf {
        let root = self
            .clone_root
            .as_deref()
            .or(self.repo_roots.first().map(String::as_str))
            .unwrap_or("~/git");
        expand_home(root)
    }

    /// Folders whose Claude memory config sync maps by repo, in priority order (configured
    /// repos, folders in the repo roots, the roots themselves), and the expanded roots.
    pub fn sync_folders(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let roots: Vec<PathBuf> = self.repo_roots.iter().map(|r| expand_home(r)).collect();
        let mut out: Vec<PathBuf> = self.repos.values().map(|p| expand_home(p)).collect();
        for p in self.all_repos().into_values() {
            let p = expand_home(&p);
            if !out.contains(&p) {
                out.push(p);
            }
        }
        for r in &roots {
            if !out.contains(r) {
                out.push(r.clone());
            }
        }
        (out, roots)
    }

    pub fn path(fleet_dir: &Path) -> PathBuf {
        fleet_dir.join("agent.toml")
    }

    pub fn load(fleet_dir: &Path) -> anyhow::Result<AgentConfig> {
        // Resolved once, here: the folder the file is read from is the one recorded, whatever
        // a link on the way points at later.
        let dir = std::fs::canonicalize(fleet_dir).unwrap_or_else(|_| fleet_dir.to_path_buf());
        let path = Self::path(&dir);
        let text = match crate::fsutil::read_own_file(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => anyhow::bail!(
                "this machine is not in a fleet yet: run `pooltime agent join CODE` with a code from `pooltime server add-machine NAME` on \
                 the fleet server (no {})",
                path.display()
            ),
            r => r.with_context(|| format!("read {}", path.display()))?,
        };
        let mut cfg: AgentConfig = toml::from_str(&text)
            .map_err(|e| crate::config::unquoted(&text, &e))
            .with_context(|| format!("parse {}", path.display()))?;
        cfg.loaded_from = LoadedFrom(Some(dir));
        Ok(cfg)
    }

    pub fn save(&self, fleet_dir: &Path) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self).context("serialize agent.toml")?;
        atomic_write(&Self::path(fleet_dir), text.as_bytes(), 0o600).context("write agent.toml")
    }

    /// Set keys of `[prompts]` in the file itself, as it is written: no other setting and no comment of it
    /// changes, as `save` would (it writes the whole config anew). Atomic, and mode 0600 as `save` makes it.
    pub fn save_prompts(fleet_dir: &Path, change: &PromptsChange) -> anyhow::Result<()> {
        let path = Self::path(fleet_dir);
        let text = crate::fsutil::read_own_file(&path)
            .with_context(|| format!("read {}", path.display()))?;
        let next = change.edit(&text)?;
        // The result must still be a config this agent can load.
        toml::from_str::<AgentConfig>(&next)
            .map_err(|e| crate::config::unquoted(&next, &e))
            .with_context(|| format!("{} would not parse after the edit", path.display()))?;
        // 0600 as `save` writes it: the file holds this machine's token.
        atomic_write(&path, next.as_bytes(), 0o600).context("write agent.toml")
    }

    /// Hold this while changing `agent.toml` from load to write, so that two `pooltime agent set` (or one beside
    /// another command that saves) don't each write from what they read before the other's change. A lock on a
    /// file of its own: `agent.toml` is replaced by a rename, and a lock on it would be on the old file.
    /// Waits up to [`LOCK_WAIT`] for another command to let go, then fails: a command that holds it must not
    /// leave this one hanging without a word. `None` when the folder isn't there (`load` then says what is wrong).
    pub fn lock(fleet_dir: &Path) -> anyhow::Result<Option<crate::fsutil::FileLock>> {
        Self::lock_within(fleet_dir, LOCK_WAIT)
    }

    /// [`Self::lock`], waiting `wait` at most.
    pub fn lock_within(
        fleet_dir: &Path,
        wait: std::time::Duration,
    ) -> anyhow::Result<Option<crate::fsutil::FileLock>> {
        if !fleet_dir.is_dir() {
            return Ok(None);
        }
        let until = std::time::Instant::now() + wait;
        loop {
            match Self::try_lock(fleet_dir)? {
                Some(lock) => return Ok(Some(lock)),
                None if std::time::Instant::now() >= until => anyhow::bail!(
                    "another pooltime command is changing agent.toml; nothing was changed"
                ),
                None => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
    }

    /// The lock if nobody holds it now, else `None`, with no wait: for the running agent, which must never stand
    /// still for a command. The folder has to be there.
    pub fn try_lock(fleet_dir: &Path) -> anyhow::Result<Option<crate::fsutil::FileLock>> {
        let path = fleet_dir.join("agent.toml.lock");
        crate::fsutil::FileLock::try_acquire(&path)
            .with_context(|| format!("lock {}", path.display()))
    }

    /// Change `agent.toml` as it is now: lock, read it again, let `change` set what that command is about and
    /// nothing else, write it, and give back what was written. A command that read its config earlier and
    /// saved it would bring back what another changed meanwhile (`agent set --own-worktrees off`, say).
    pub fn update(
        fleet_dir: &Path,
        change: impl FnOnce(&mut AgentConfig) -> anyhow::Result<()>,
    ) -> anyhow::Result<AgentConfig> {
        let _lock = Self::lock(fleet_dir)?;
        let mut cfg = Self::load(fleet_dir)?;
        change(&mut cfg)?;
        cfg.save(fleet_dir)?;
        Ok(cfg)
    }

    /// [`Self::update`] for a file that may not be there (or not read): `make` gets what is there, if anything.
    pub fn update_or_new(
        fleet_dir: &Path,
        make: impl FnOnce(Option<AgentConfig>) -> anyhow::Result<AgentConfig>,
    ) -> anyhow::Result<AgentConfig> {
        let lock = Self::lock(fleet_dir)?.context("the folder of agent.toml is not there")?;
        Self::update_or_new_held(fleet_dir, &lock, make)
    }

    /// [`Self::update_or_new`] by one that holds the lock already (`_held`), over more than the write: a join
    /// holds it from before the code is redeemed.
    pub fn update_or_new_held(
        fleet_dir: &Path,
        _held: &crate::fsutil::FileLock,
        make: impl FnOnce(Option<AgentConfig>) -> anyhow::Result<AgentConfig>,
    ) -> anyhow::Result<AgentConfig> {
        let cfg = make(Self::load(fleet_dir).ok())?;
        cfg.save(fleet_dir)?;
        Ok(cfg)
    }
}

/// How long a command that changes `agent.toml` waits for another to finish.
pub const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The command a view runs to attach to a session of the profile in `dir`, run as `argv`:
/// the program as an absolute path (per `PATH`) and the profile's dir always given.
pub fn attach_cmd_for(argv: &[String], dir: &Path) -> String {
    attach_cmd_with(argv, dir, std::env::var_os("PATH"))
}

fn attach_cmd_with(argv: &[String], dir: &Path, path: Option<std::ffi::OsString>) -> String {
    format!(
        "env CLAUDE_CONFIG_DIR={} {}",
        dir.display(),
        resolved_words(argv, path).join(" ")
    )
}

/// `words` with a bare program name swapped for where `path` finds it.
fn resolved_words(words: &[String], path: Option<std::ffi::OsString>) -> Vec<String> {
    let mut words = words.to_vec();
    if let Some(first) = words.first_mut().filter(|w| !w.contains('/')) {
        let found = path.as_ref().and_then(|p| {
            std::env::split_paths(p)
                .map(|d| d.join(&*first))
                .find(|f| f.is_file())
        });
        if let Some(abs) = found {
            *first = abs.to_string_lossy().into_owned();
        }
    }
    words
}

/// The dir a leading `env CLAUDE_CONFIG_DIR=…` in `argv` sets (the last one, as `env` does).
pub(crate) fn prefix_config_dir(argv: &[String]) -> Option<PathBuf> {
    let (first, rest) = argv.split_first()?;
    if first.rsplit('/').next() != Some("env") {
        return None;
    }
    let assignment = |w: &&String| {
        w.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    rest.iter()
        .take_while(assignment)
        .filter_map(|w| w.strip_prefix("CLAUDE_CONFIG_DIR="))
        .filter(|d| !d.is_empty())
        .last()
        .map(PathBuf::from)
}

/// `~/x` under the home directory.
pub(crate) fn expand_home(p: &str) -> PathBuf {
    if p == "~" {
        if let Some(home) = crate::config::home_dir() {
            return home;
        }
    }
    match (p.strip_prefix("~/"), crate::config::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

/// Add the folders directly in `root` to `all` (names already there win); hidden ones never,
/// and only git checkouts when `git_only`.
fn add_folders(all: &mut BTreeMap<String, String>, root: &Path, git_only: bool) {
    let Ok(dir) = std::fs::read_dir(root) else {
        return;
    };
    for e in dir.flatten() {
        let p = e.path();
        if !p.is_dir() || (git_only && !p.join(".git").exists()) {
            continue;
        }
        if let Some(name) = p
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.starts_with('.'))
        {
            all.entry(name.to_owned())
                .or_insert_with(|| p.to_string_lossy().into_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_toml_is_never_read_through_a_link() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real");
        std::fs::create_dir(&real).unwrap();
        AgentConfig::new(
            "https://fleet.example.com".into(),
            "FAKE-T".into(),
            "m".into(),
            "/c".into(),
        )
        .save(&real)
        .unwrap();
        assert_eq!(AgentConfig::load(&real).unwrap().machine, "m");
        // POOLTIME_HOME=/tmp/p with its agent.toml linked to the real one: refused.
        let p = d.path().join("p");
        std::fs::create_dir(&p).unwrap();
        std::os::unix::fs::symlink(real.join("agent.toml"), p.join("agent.toml")).unwrap();
        let e = format!("{:#}", AgentConfig::load(&p).unwrap_err());
        assert!(e.contains("symlink"), "{e}");
        std::fs::remove_file(p.join("agent.toml")).unwrap();
        std::fs::hard_link(real.join("agent.toml"), p.join("agent.toml")).unwrap();
        let e = format!("{:#}", AgentConfig::load(&p).unwrap_err());
        assert!(e.contains("hard links") && !e.contains("FAKE"), "{e}");
        assert!(
            AgentConfig::load(&real).is_err(),
            "the original has two names too"
        );
    }

    #[test]
    fn temporary_folders_are_cleaned_unless_held_back() {
        use CleanupMode::{Off, On, Report};
        for (text, want) in [
            ("", On),
            ("temp_folders = \"report\"", Report),
            ("temp_folders = \"off\"", Off),
            ("mode = \"report\"", Report),
            ("mode = \"off\"\ntemp_folders = \"on\"", Off),
            ("mode = \"report\"\ntemp_folders = \"off\"", Off),
            ("report_only = [\"temp-folders\"]", Report),
            ("off = [\"temp-folders\"]", Off),
        ] {
            let c: CleanupConfig = toml::from_str(text).unwrap();
            assert_eq!(c.mode_of("temp-folders"), want, "{text}");
        }
    }

    #[test]
    fn a_sessions_root_must_be_a_plain_folder_away_from_home() {
        let root = |s: &str, home: Option<&str>| {
            let c = CleanupConfig {
                sessions_root: s.into(),
                ..CleanupConfig::default()
            };
            c.sessions_root_in(home.map(Path::new))
        };
        let home = Some("/home/u");
        assert_eq!(
            root("~/pooltime-sessions", home),
            Some(PathBuf::from("/home/u/pooltime-sessions"))
        );
        assert_eq!(root("/srv/s", home), Some(PathBuf::from("/srv/s")));
        for bad in [
            "~",
            "~/",
            "/home/u",
            "/home",
            "/",
            "s",
            "./s",
            "/home/u/../x",
        ] {
            assert_eq!(root(bad, home), None, "{bad}");
        }
        // No home, or one that isn't a real absolute folder: no `~` root.
        assert_eq!(root("~/pooltime-sessions", None), None);
        assert_eq!(
            root("~/pooltime-sessions", Some("")),
            None,
            "unwrap_or_default"
        );
        assert_eq!(root("~/pooltime-sessions", Some("/")), None);
    }

    #[test]
    fn round_trips_with_every_field() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = AgentConfig::new(
            "https://h:3470".into(),
            "tok".into(),
            "mini".into(),
            "/f/agent-server.pem".into(),
        );
        c.claude = vec!["env".into(), "CLAUDE_CONFIG_DIR=/x".into(), "claude".into()];
        c.ssh = Some("me@mini".into());
        c.repos.insert("app".into(), "/r/app".into());
        c.custom_probe = Some(vec!["probe".into(), "-q".into()]);
        c.share_hidden = vec!["~/.mytool".into(), "/home/u/.other".into()];
        c.cleanup.worktree_idle_hours = 48;
        c.colors.insert("/r/app".into(), "green".into());
        c.cleanup.caches.push(CacheConfig {
            path: "/c/cache".into(),
            max_gb: 20.0,
        });
        c.save(dir.path()).unwrap();
        assert_eq!(AgentConfig::load(dir.path()).unwrap(), c);
    }

    #[test]
    fn defaults_fill_missing_fields_and_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            AgentConfig::path(dir.path()),
            "server = \"s\"\ntoken = \"t\"\nmachine = \"m\"\ncert = \"/c\"\n",
        )
        .unwrap();
        let c = AgentConfig::load(dir.path()).unwrap();
        assert_eq!(c.claude, vec!["claude"]);
        assert_eq!(c.max_sessions, 8);
        assert!(c.ssh.is_none() && c.repos.is_empty());
        assert_eq!(c.cleanup, CleanupConfig::default());
        assert!(c.cleanup.enabled);
        assert_eq!(
            (c.cleanup.worktree_idle_hours, c.cleanup.interval_minutes),
            (24, 30)
        );
        c.save(dir.path()).unwrap();
        let mode = std::fs::metadata(AgentConfig::path(dir.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    const MINIMAL: &str = "server = \"s\"\ntoken = \"t\"\nmachine = \"m\"\ncert = \"/c\"\n";

    fn prompts_of(text: &str) -> PromptsConfig {
        toml::from_str::<AgentConfig>(text).unwrap().prompts
    }

    #[test]
    fn prompts_are_added_to_a_file_with_no_prompts_table() {
        let change = |own: Option<OwnWorktrees>, answers| PromptsChange {
            own_worktrees: own,
            answers,
        };
        for (own, want) in [
            (OwnWorktrees::All(true), OwnWorktrees::All(true)),
            (OwnWorktrees::All(false), OwnWorktrees::All(false)),
            (
                OwnWorktrees::Of(vec!["acme/shop".into(), "acme/api".into()]),
                OwnWorktrees::Of(vec!["acme/shop".into(), "acme/api".into()]),
            ),
        ] {
            let out = change(Some(own), Some(true)).edit(MINIMAL).unwrap();
            assert!(out.starts_with(MINIMAL), "{out}");
            let p = prompts_of(&out);
            assert_eq!((p.own_worktrees, p.answers), (want, true), "{out}");
        }
        let out = change(None, Some(true)).edit(MINIMAL).unwrap();
        let p = prompts_of(&out);
        assert!(p.own_worktrees.is_off() && p.answers, "{out}");
    }

    #[test]
    fn prompts_edit_keeps_everything_else_and_the_comments() {
        let text = "# this machine\nserver = \"s\"  # the server\ntoken = \"t\"\nmachine = \"m\"\ncert = \"/c\"\n\n\
                    [cleanup]\n# how long\nworktree_idle_hours = 5  # hours\n\n\
                    [prompts]                         # see the docs\n\
                    # which projects\n\
                    own_worktrees = [\"acme/old\"]     # the list\n\
                    answers = false                   # views\n\n\
                    [shell]\nmax_sessions = 3\n";
        let change = PromptsChange {
            own_worktrees: Some(OwnWorktrees::Of(vec![
                "acme/shop".into(),
                "acme/api".into(),
            ])),
            answers: Some(true),
        };
        let out = change.edit(text).unwrap();
        let want = text
            .replace("[\"acme/old\"]", "[\"acme/shop\", \"acme/api\"]")
            .replace("answers = false", "answers = true");
        assert_eq!(out, want);
        let p = prompts_of(&out);
        assert!(
            p.answers
                && p.own_worktrees
                    .covers(|| Some("github.com/acme/api".into()))
        );
        // One key only: the other stays as written.
        let out = PromptsChange {
            own_worktrees: Some(OwnWorktrees::All(true)),
            answers: None,
        }
        .edit(text)
        .unwrap();
        assert_eq!(out, text.replace("[\"acme/old\"]", "true"));
        // Putting it back to what it was changes nothing else.
        assert_eq!(change.edit(&out).unwrap().len(), want.len());
    }

    #[test]
    fn prompts_edit_turns_crlf_into_lf_and_says_so() {
        // Documented in docs/fleet.md: the one change besides the keys.
        let text = MINIMAL.replace('\n', "\r\n");
        let out = PromptsChange {
            own_worktrees: None,
            answers: Some(true),
        }
        .edit(&text)
        .unwrap();
        assert!(prompts_of(&out).answers);
        assert!(!out.contains('\r'), "{out:?}");
    }

    #[test]
    fn prompts_edit_adds_a_missing_key_to_a_table_and_refuses_a_wrong_table() {
        let text = format!("{MINIMAL}\n[prompts]\nanswers = true\n");
        let out = PromptsChange {
            own_worktrees: Some(OwnWorktrees::All(true)),
            answers: None,
        }
        .edit(&text)
        .unwrap();
        let p = prompts_of(&out);
        assert!(
            p.answers && p.own_worktrees == OwnWorktrees::All(true),
            "{out}"
        );
        let bad = format!("{MINIMAL}prompts = 3\n");
        let err = PromptsChange {
            own_worktrees: None,
            answers: Some(true),
        }
        .edit(&bad)
        .unwrap_err();
        assert!(format!("{err:#}").contains("not a table"), "{err:#}");
    }

    #[test]
    fn save_prompts_writes_the_file_in_place_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = AgentConfig::path(dir.path());
        let text = format!("# mine\n{MINIMAL}");
        std::fs::write(&path, &text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let change = PromptsChange {
            own_worktrees: Some(OwnWorktrees::All(true)),
            answers: Some(true),
        };
        AgentConfig::save_prompts(dir.path(), &change).unwrap();
        let now = std::fs::read_to_string(&path).unwrap();
        assert!(now.starts_with(&text), "{now}");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "the file holds a token"
        );
        let p = AgentConfig::load(dir.path()).unwrap().prompts;
        assert!(p.answers && p.own_worktrees == OwnWorktrees::All(true));
        let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 1, "no temporary file is left");
        // A file that doesn't parse is left alone.
        std::fs::write(&path, "server = ").unwrap();
        assert!(AgentConfig::save_prompts(dir.path(), &change).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "server = ");
    }

    #[test]
    fn update_changes_the_file_as_it_is_now() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        c.prompts.own_worktrees = OwnWorktrees::All(true);
        c.save(dir.path()).unwrap();
        // What a command read before another changed the file.
        let stale = AgentConfig::load(dir.path()).unwrap();
        assert!(!stale.prompts.own_worktrees.is_off());
        let after = AgentConfig::update(dir.path(), |c| {
            c.prompts.own_worktrees = OwnWorktrees::All(false);
            Ok(())
        })
        .unwrap();
        assert!(after.prompts.own_worktrees.is_off());
        // Its own change goes on the new file, and what the other set stays.
        let after = AgentConfig::update(dir.path(), |c| {
            c.share.seed = true;
            Ok(())
        })
        .unwrap();
        let now = AgentConfig::load(dir.path()).unwrap();
        assert!(now.share.seed && now.prompts.own_worktrees.is_off());
        assert!(after == now);
        // A change that fails writes nothing; a missing file is an error, not a new one.
        let err = AgentConfig::update(dir.path(), |_| anyhow::bail!("no")).unwrap_err();
        assert!(format!("{err:#}").contains("no"));
        assert!(AgentConfig::load(dir.path()).unwrap() == now);
        let empty = tempfile::tempdir().unwrap();
        assert!(AgentConfig::update(empty.path(), |_| Ok(())).is_err());
        assert!(!AgentConfig::path(empty.path()).exists());
        // `update_or_new` makes one from what it finds.
        let made = AgentConfig::update_or_new(empty.path(), |old| {
            assert!(old.is_none());
            Ok(AgentConfig::new(
                "s".into(),
                "t".into(),
                "m".into(),
                "/c".into(),
            ))
        })
        .unwrap();
        assert!(AgentConfig::load(empty.path()).unwrap() == made);
    }

    #[test]
    fn the_lock_on_agent_toml_is_held_by_one_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let first = AgentConfig::lock(dir.path()).unwrap().unwrap();
        let file = dir.path().join("agent.toml.lock");
        assert!(crate::fsutil::FileLock::try_acquire(&file)
            .unwrap()
            .is_none());
        drop(first);
        assert!(crate::fsutil::FileLock::try_acquire(&file)
            .unwrap()
            .is_some());
        // One that doesn't let go: the other fails after the wait, and says so.
        let held = AgentConfig::lock(dir.path()).unwrap().unwrap();
        let t = std::time::Instant::now();
        let err = AgentConfig::lock_within(dir.path(), std::time::Duration::from_millis(300))
            .unwrap_err();
        assert!(
            format!("{err:#}")
                .contains("another pooltime command is changing agent.toml; nothing was changed"),
            "{err:#}"
        );
        assert!(t.elapsed() >= std::time::Duration::from_millis(300));
        drop(held);
        // No folder: nothing to lock, and `load` says what is wrong.
        assert!(AgentConfig::lock(&dir.path().join("none"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_partial_cleanup_table_keeps_the_other_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            AgentConfig::path(dir.path()),
            "server = \"s\"\ntoken = \"t\"\nmachine = \"m\"\ncert = \"/c\"\n\
             [cleanup]\nworktree_idle_hours = 72\n\
             [[cleanup.caches]]\npath = \"/x/cache\"\nmax_gb = 20\n",
        )
        .unwrap();
        let c = AgentConfig::load(dir.path()).unwrap().cleanup;
        assert!(c.enabled);
        assert_eq!((c.worktree_idle_hours, c.interval_minutes), (72, 30));
        assert_eq!(c.caches[0].max_gb, 20.0);
        assert!(c.build_output && c.builtin_caches, "on by default");
    }

    #[test]
    fn trust_is_pinned_unless_saved_as_system_and_old_files_stay_pinned() {
        use crate::fleet::tls::Trust;
        let dir = tempfile::tempdir().unwrap();
        let c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        c.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(AgentConfig::path(dir.path())).unwrap();
        // A pinned agent.toml is byte-for-byte what earlier versions wrote: no `trust` key.
        assert!(!text.contains("trust"), "{text}");
        assert_eq!(AgentConfig::load(dir.path()).unwrap().trust, Trust::Pinned);
        AgentConfig {
            trust: Trust::System,
            ..c
        }
        .save(dir.path())
        .unwrap();
        let text = std::fs::read_to_string(AgentConfig::path(dir.path())).unwrap();
        assert!(text.contains(r#"trust = "system""#), "{text}");
        assert_eq!(AgentConfig::load(dir.path()).unwrap().trust, Trust::System);
    }

    #[test]
    fn the_bitwarden_login_is_taken_on_macs_but_light_ones_unless_set() {
        use crate::fleet::proto::MachineRole;
        let dir = tempfile::tempdir().unwrap();
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        let fd = dir.path();
        assert!(c.takes_secrets_login("macos", fd));
        // Setup left secrets off (its marker, no secrets profile): not by default.
        std::fs::write(fd.join(SETUP_SECRETS_MARK), "").unwrap();
        assert!(!c.takes_secrets_login("macos", fd));
        c.share.secrets_profile = "claude-personal".into();
        assert!(c.takes_secrets_login("macos", fd));
        c.share.secrets_profile.clear();
        c.secrets.fleet_login = Some(true);
        assert!(c.takes_secrets_login("macos", fd));
        c.secrets.fleet_login = None;
        std::fs::remove_file(fd.join(SETUP_SECRETS_MARK)).unwrap();
        assert!(!c.takes_secrets_login("linux", fd));
        // Setup had nobody to ask.
        std::fs::write(fd.join(SETUP_ASK_MARK), "").unwrap();
        assert!(!c.takes_secrets_login("macos", fd));
        std::fs::remove_file(fd.join(SETUP_ASK_MARK)).unwrap();
        c.role = MachineRole::Light;
        assert!(!c.takes_secrets_login("macos", fd));
        c.secrets.fleet_login = Some(true);
        assert!(c.takes_secrets_login("macos", fd));
        assert!(!c.takes_secrets_login("linux", fd));
        c.role = MachineRole::Heavy;
        c.secrets.fleet_login = Some(false);
        assert!(!c.takes_secrets_login("macos", fd));
        c.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(AgentConfig::path(dir.path())).unwrap();
        assert!(text.contains("[secrets]\nfleet_login = false"), "{text}");
        assert_eq!(
            AgentConfig::load(dir.path()).unwrap().secrets.fleet_login,
            Some(false)
        );
        // Unset: not written at all.
        c.secrets = Default::default();
        c.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(AgentConfig::path(dir.path())).unwrap();
        assert!(!text.contains("[secrets]"), "{text}");
    }

    #[test]
    fn tunnel_defaults_on_without_any_port_and_stays_out_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        assert!(c.tunnel.enabled && !c.tunnel.any_port);
        c.save(dir.path()).unwrap();
        let path = AgentConfig::path(dir.path());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("tunnel"), "{text}");
        std::fs::write(&path, format!("{text}\n[tunnel]\nany_port = true\n")).unwrap();
        let t = AgentConfig::load(dir.path()).unwrap().tunnel;
        assert!(t.enabled && t.any_port);
    }

    #[test]
    fn peers_config_defaults_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        let p = &c.peers;
        assert!(p.enabled && p.accept_starts && p.inbound && p.profiles.is_empty());
        assert!(p.wants_profile("claude-personal"));
        c.save(dir.path()).unwrap();
        let path = AgentConfig::path(dir.path());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("peers"), "{text}");
        std::fs::write(
            &path,
            format!("{text}\n[peers]\nprofiles = [\"claude-personal\"]\ninbound = false\n"),
        )
        .unwrap();
        let loaded = AgentConfig::load(dir.path()).unwrap();
        let p = &loaded.peers;
        assert!(p.enabled && p.accept_starts && !p.inbound);
        assert!(p.wants_profile("claude-personal") && !p.wants_profile("claude-work"));
        loaded.save(dir.path()).unwrap();
        assert_eq!(AgentConfig::load(dir.path()).unwrap().peers, loaded.peers);
    }

    #[test]
    fn an_actions_section_from_an_older_version_is_ignored() {
        // `[actions]` configured fleet_fetch and fleet_show_app, removed for `pooltime ssh`.
        let dir = tempfile::tempdir().unwrap();
        let c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        c.save(dir.path()).unwrap();
        let path = AgentConfig::path(dir.path());
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            format!("{text}\n[actions]\nfetch = false\nfetch_roots = [\"~/Documents\"]\nshow_apps = false\nandroid_avd = \"Pixel_8\"\n"),
        )
        .unwrap();
        assert_eq!(AgentConfig::load(dir.path()).unwrap(), c);
    }

    #[test]
    fn attach_defaults_on_and_stays_out_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        assert!(c.attach.enabled);
        c.save(dir.path()).unwrap();
        let path = AgentConfig::path(dir.path());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("attach"), "{text}");
        std::fs::write(&path, format!("{text}\n[attach]\nenabled = false\n")).unwrap();
        let c = AgentConfig::load(dir.path()).unwrap();
        assert!(!c.attach.enabled);
        c.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[attach]"), "{text}");
    }

    #[test]
    fn debug_hides_the_token() {
        let c = AgentConfig::new("s".into(), "secret-token".into(), "m".into(), "/c".into());
        assert!(!format!("{c:?}").contains("secret-token"));
    }

    #[test]
    fn config_dir_reaches_claude_and_the_attach_command() {
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        assert_eq!(c.attach_cmd_in(None, None), "claude");
        assert!(!c.claude_cli().env.contains_key("CLAUDE_CONFIG_DIR"));

        c.claude_config_dir = Some("/u/cc-config".into());
        assert_eq!(
            c.attach_cmd_in(None, None),
            "env CLAUDE_CONFIG_DIR=/u/cc-config claude"
        );
        let cli = c.claude_cli();
        assert_eq!(
            cli.env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/u/cc-config")
        );
        assert_eq!(cli.resolved_config_dir(), PathBuf::from("/u/cc-config"));
    }

    #[test]
    fn claude_gets_a_utf8_locale_when_the_agent_has_none() {
        let c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        let bare = c.claude_cli_in(|_| None);
        assert!(bare.env["LC_CTYPE"].ends_with(".UTF-8"));
        let set = c.claude_cli_in(|k| (k == "LANG").then(|| "de_DE.UTF-8".into()));
        assert!(!set.env.contains_key("LC_CTYPE"));
    }

    #[test]
    fn profile_dirs_falls_back_to_the_single_config_dir() {
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        let home = crate::config::home_dir().unwrap_or_else(|| PathBuf::from("."));
        assert_eq!(c.profile_dirs(None), vec![home.join(".claude")]);
        assert_eq!(
            c.profile_dirs(Some("/env/cc".into())),
            vec![PathBuf::from("/env/cc")]
        );
        assert_eq!(
            c.profile_dirs(Some("".into())),
            vec![home.join(".claude")],
            "an empty CLAUDE_CONFIG_DIR is unset"
        );
        // The command's own `env CLAUDE_CONFIG_DIR=` prefix comes before the environment.
        c.claude = vec![
            "env".into(),
            "CLAUDE_CONFIG_DIR=/pinned".into(),
            "claude".into(),
        ];
        assert_eq!(
            c.profile_dirs(Some("/env/cc".into())),
            vec![PathBuf::from("/pinned")]
        );
        c.claude_config_dir = Some("/u/cc-config".into());
        assert_eq!(
            c.profile_dirs(Some("/env/cc".into())),
            vec![PathBuf::from("/u/cc-config")]
        );
    }

    #[test]
    fn profile_dirs_expands_tilde_and_keeps_order() {
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        c.claude_config_dir = Some("/ignored".into());
        c.claude_profiles = vec!["~/.claude-b".into(), "/abs/.claude-a".into()];
        let dirs = c.profile_dirs(Some("/env/cc".into()));
        let home = crate::config::home_dir().unwrap();
        assert_eq!(
            dirs,
            vec![home.join(".claude-b"), PathBuf::from("/abs/.claude-a")]
        );
    }

    #[test]
    fn old_agent_toml_without_profiles_loads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            AgentConfig::path(dir.path()),
            "server = \"s\"\ntoken = \"t\"\nmachine = \"m\"\ncert = \"/c\"\n\
             claude_config_dir = \"/u/cc\"\n",
        )
        .unwrap();
        let c = AgentConfig::load(dir.path()).unwrap();
        assert!(c.claude_profiles.is_empty() && c.profile_labels.is_empty());
        assert_eq!(c.gateway_url, None);
        assert_eq!(c.profile_dirs(None), vec![PathBuf::from("/u/cc")]);
        // Saving it again adds none of the new keys.
        c.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(AgentConfig::path(dir.path())).unwrap();
        for k in [
            "claude_profiles",
            "profile_labels",
            "gateway_url",
            "share_hidden",
            "colors",
        ] {
            assert!(!text.contains(k), "{k} in {text}");
        }
        // And a new one round-trips.
        let mut n = c.clone();
        n.claude_profiles = vec!["~/.claude-a".into(), "~/.claude-b".into()];
        n.profile_labels.insert("claude-b".into(), "Office".into());
        n.gateway_url = Some("https://fleet.example.test/v1".into());
        n.save(dir.path()).unwrap();
        assert_eq!(AgentConfig::load(dir.path()).unwrap(), n);
    }

    #[test]
    fn the_clone_root_lists_only_its_git_checkouts() {
        let t = tempfile::tempdir().unwrap();
        for d in ["cloned/.git", "plain", ".app.cloning-1/.git"] {
            std::fs::create_dir_all(t.path().join(d)).unwrap();
        }
        let mut all = BTreeMap::from([("cloned".to_string(), "/elsewhere".to_string())]);
        add_folders(&mut all, t.path(), true);
        assert_eq!(
            all.len(),
            1,
            "configured names win; plain and hidden folders don't count"
        );
        all.clear();
        add_folders(&mut all, t.path(), true);
        assert_eq!(
            all.keys().collect::<Vec<_>>(),
            vec!["cloned"],
            "a half clone is hidden"
        );
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), PathBuf::new());
        c.repo_roots = vec!["/r1".into(), "/r2".into()];
        assert_eq!(c.clone_root(), PathBuf::from("/r1"));
    }

    #[test]
    fn repo_roots_add_their_folders() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("one/.git")).unwrap();
        // A new project folder, not yet a git repo: sessions can start there too.
        std::fs::create_dir_all(root.path().join("plain")).unwrap();
        std::fs::create_dir_all(root.path().join("app/.git")).unwrap();
        std::fs::create_dir_all(root.path().join(".cache")).unwrap();
        std::fs::write(root.path().join("notes.md"), "").unwrap();
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        c.repos.insert("app".into(), "/configured/app".into());
        c.repo_roots
            .push(root.path().to_string_lossy().into_owned());
        let all = c.all_repos();
        assert_eq!(all.keys().collect::<Vec<_>>(), ["app", "one", "plain"]);
        assert_eq!(all["app"], "/configured/app");
    }

    #[test]
    fn attach_pins_the_agents_own_claude_and_config_dir() {
        let bin = tempfile::tempdir().unwrap();
        std::fs::write(bin.path().join("claude"), "").unwrap();
        let path =
            Some(std::env::join_paths(["/nonexistent", bin.path().to_str().unwrap()]).unwrap());
        let c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        let abs = bin.path().join("claude");
        assert_eq!(
            c.attach_cmd_in(Some("/home/me/.claude-x".into()), path.clone()),
            format!("env CLAUDE_CONFIG_DIR=/home/me/.claude-x {}", abs.display())
        );
        assert_eq!(c.attach_cmd_in(None, None), "claude", "nothing to pin");
        assert_eq!(
            c.attach_cmd_in(Some("".into()), path.clone()),
            abs.display().to_string()
        );
        // Per profile: its own dir, always.
        assert_eq!(
            attach_cmd_with(&["claude".into()], Path::new("/p/.claude-b"), path),
            format!("env CLAUDE_CONFIG_DIR=/p/.claude-b {}", abs.display())
        );
    }

    #[test]
    fn capacity_derives_from_hardware_and_halves_only_derived_light() {
        use crate::fleet::proto::MachineRole;
        const GIB: u64 = 1 << 30;
        // A 12-core 48 GB mini: min(8, 9.6) = 8.
        assert_eq!(
            derived_capacity(12, Some(48 * GIB), MachineRole::Heavy),
            Some(8)
        );
        // A 10-core 32 GB laptop: 6, halved for the light role.
        assert_eq!(
            derived_capacity(10, Some(32 * GIB), MachineRole::Heavy),
            Some(6)
        );
        assert_eq!(
            derived_capacity(10, Some(32 * GIB), MachineRole::Light),
            Some(3)
        );
        // Memory bound, never below 1, unknown cores unknown.
        assert_eq!(
            derived_capacity(32, Some(16 * GIB), MachineRole::Heavy),
            Some(3)
        );
        assert_eq!(derived_capacity(1, Some(GIB), MachineRole::Light), Some(1));
        assert_eq!(derived_capacity(0, Some(GIB), MachineRole::Heavy), None);

        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        c.role = MachineRole::Light;
        assert_eq!(c.capacity_for(16, Some(128 * GIB)), 5, "default 8 is unset");
        c.max_sessions = 6;
        assert_eq!(
            c.capacity_for(16, Some(128 * GIB)),
            6,
            "an explicit max is kept, not halved"
        );
        c.capacity = Some(7);
        assert_eq!(
            c.capacity_for(16, Some(128 * GIB)),
            7,
            "--capacity wins, not halved"
        );
        c.capacity = None;
        c.max_sessions = DEFAULT_MAX_SESSIONS;
        assert_eq!(c.capacity_for(0, None), 8, "nothing known: the old default");
    }

    #[test]
    fn role_and_capacity_stay_out_of_the_file_until_set() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        c.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(AgentConfig::path(dir.path())).unwrap();
        assert!(
            !text.contains("role") && !text.contains("capacity"),
            "{text}"
        );
        c.role = crate::fleet::proto::MachineRole::Light;
        c.capacity = Some(4);
        c.save(dir.path()).unwrap();
        let back = AgentConfig::load(dir.path()).unwrap();
        assert_eq!(back.role, crate::fleet::proto::MachineRole::Light);
        assert_eq!(back.capacity, Some(4));
    }

    #[test]
    fn location_round_trips_and_unset_is_omitted() {
        use crate::fleet::proto::MachineLocation;
        let dir = tempfile::tempdir().unwrap();
        let mut c = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        c.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(AgentConfig::path(dir.path())).unwrap();
        assert!(!text.contains("location"), "{text}");
        assert_eq!(AgentConfig::load(dir.path()).unwrap().location, None);
        c.location = Some(MachineLocation::Local);
        c.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(AgentConfig::path(dir.path())).unwrap();
        assert!(text.contains("location = \"local\""), "{text}");
        let back = AgentConfig::load(dir.path()).unwrap();
        assert_eq!(back.location, Some(MachineLocation::Local));
    }
}
