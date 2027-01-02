//! Claude Code config kept in step through the fleet server (`[share] server = true`): the
//! default profile's settings, instruction files, skills and other folders, user-scope MCP
//! servers, per-repo memory and plugin marketplaces, as a bundle of files the server stores per
//! profile (`server::sync`). Credentials never enter the bundle; see
//! `docs/superpowers/specs/2026-12-18-fleet-config-sync-design.md`.
//!
//! One pass: collect the local bundle ([`Engine::collect`]), take what changed on the server
//! since the last pass and apply it where this machine didn't change the file
//! ([`Engine::reconcile`]), push this machine's changes, and record the outcomes
//! ([`Engine::settle`]). The engine does no network itself; the runner moves the requests.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::share::{
    get_key, mark_home, merge3, normalize_home, remove_key, set_key, ShareConfig, HOME_MARK,
};
use crate::fleet::proto::{ShareStatus, SyncChange, SyncFile, SyncIndex, SyncOutcome};
use crate::fleet::sync as rules;
use crate::fsutil::{atomic_write, guarded_patch, Busy, Patch, WriteOutcome};

/// Stands for this machine's own `pooltime` in a shared pooltime `statusLine`.
pub const BIN_MARK: &str = "@@POOLTIME_BIN@@";

const SETTINGS: &str = "config/settings.json";
const MCP: &str = "mcp/servers.json";
const MARKETS: &str = "marketplaces.json";
/// A repo's local-scope Claude Code state (`repos/<key>/claude-project.json`):
/// `projects[<repo>].{mcpServers,disabledMcpServers}` of the profile's `.claude.json`.
const PROJECT_FILE: &str = "claude-project.json";
/// A repo the owner trusted in Claude Code (`repos/<key>/trust.json`): every machine that syncs
/// trusts it too.
const TRUST_FILE: &str = "trust.json";
/// The status line the pooltime wrapper runs inside: the profile snapshot's prior one.
const PRIOR: &str = "config/statusline-prior.json";
/// The agent's default session colours by project (`[colors]` of `agent.toml`).
const COLORS: &str = "config/project-colors.json";
/// Where Claude Code's mods keep their own state, in the config dir.
const MOD_STORES: &str = "plugins/store";
/// The store of Claude Code's built-in diff mod (`cc-plugin-diff_builtin-<hash>.json`): whether
/// its diff panel is open. Until it says closed, the panel opens by itself once Claude edits a
/// file in a terminal 144 columns wide or more, so a machine that never had it closed there
/// opens it in every session shown wide enough. Other mods' stores hold the machine's own state.
const DIFF_STORE: &str = "cc-plugin-diff_builtin-";

/// Whether `rel` (relative to the config dir) is the diff mod's store ([`DIFF_STORE`]).
fn diff_store(rel: &str) -> bool {
    rel.strip_prefix(MOD_STORES)
        .and_then(|r| r.strip_prefix('/'))
        .and_then(|name| name.strip_prefix(DIFF_STORE))
        .and_then(|r| r.strip_suffix(".json"))
        .is_some_and(|hash| !hash.is_empty() && hash.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// How long a repo's identity (its origin URL) is trusted before git is asked again.
const KEY_TTL: Duration = Duration::from_secs(600);
/// Deletions one pass spreads without `pooltime agent share --confirm-deletes`: a folder that lost
/// more than this many, or more than a quarter of its files (two or more), waits, and so do the
/// deletions in the other folders when they are more than this many together.
pub const MAX_DELETES: usize = 5;
/// Tries at applying one server change before it is skipped until it changes again.
const MAX_APPLY_TRIES: u32 = 3;
/// The file `pooltime agent share --confirm-deletes` makes in the agent's fleet dir: the next
/// pass spreads the deletions (and shrunk settings) it would otherwise hold back.
pub const CONFIRM_FILE: &str = "sync-confirm";

/// What the engine needs to know about this machine.
#[derive(Clone, Debug)]
pub struct Ctx {
    /// Profile id (`claude-personal`): which bundle on the server.
    pub profile: String,
    pub config_dir: PathBuf,
    /// The profile's `.claude.json` (`~/.claude.json` for `~/.claude`).
    pub claude_json: PathBuf,
    pub home: PathBuf,
    pub machine: String,
    pub cfg: ShareConfig,
    /// This machine's `pooltime`, for a shared pooltime `statusLine`; `None`: keep our own.
    pub pooltime_bin: Option<PathBuf>,
    /// The agent's fleet dir: sync state, backups, other machines' files.
    pub state_dir: PathBuf,
    /// This profile's pooltime snapshot (`<pooltime home>/run/profiles/<id>.json`), which holds
    /// the status line the pooltime wrapper runs inside; `None`: only the fleet dir's copy.
    pub snapshot: Option<PathBuf>,
}

/// A repo or folder whose Claude memory and repo files sync, in priority order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoPlace {
    pub path: PathBuf,
    /// [`repo_key`]: the same on every machine.
    pub key: String,
}

/// One bundle file as this machine has it, in shared form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    pub body: Vec<u8>,
    pub sha256: String,
    pub edited_ms: u64,
    pub exec: bool,
    /// SHA-256 of the local file's own bytes when it was read: a write is skipped if the file
    /// changed since (Claude Code wrote it meanwhile).
    raw_sha: Option<String>,
}

pub type Bundle = BTreeMap<String, Local>;

/// What both sides last agreed on for one bundle file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Agreed {
    seq: u64,
    sha256: String,
    deleted: bool,
    exec: bool,
    /// The agreed text of a JSON file: the base of a three-way merge.
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    /// Deleted on the server before this machine ever agreed on it: the copy here (`sha256`)
    /// is kept, neither deleted nor sent back, until it is edited here.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    kept: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// The server's write counter as of the last pass.
    seq: u64,
    files: BTreeMap<String, Agreed>,
    /// A pass has reached the server: a seed's copies are forced only before that.
    seeded: bool,
    /// The paths rule (`rules/portable-paths.md`) was offered once; never again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    paths_rule: bool,
    /// sha256 of the fleet rule (`rules/pooltime-fleet.md`) as last written here, `""` once it
    /// was found the user's own; `None`: never offered.
    #[serde(skip_serializing_if = "Option::is_none")]
    fleet_rule: Option<String>,
    /// Each repo key's local folder as Claude Code keys it, when its local-scope state was last
    /// agreed: a clone that moved meets the fleet's copy again as at first contact.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    project_roots: BTreeMap<String, String>,
    /// Repo settings files pushed with `[share] repo_permissions` on: until then their rules
    /// join the fleet's instead of replacing them.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    permissions_joined: BTreeSet<String>,
    /// Each repo key's memory folder here whose index goes with the fleet's, `""` once it was seen gone.
    /// Any other one is a folder that came back, or that of a clone that moved: its index first meets the
    /// fleet's ([`Engine::meet_index`]).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    memory_at: BTreeMap<String, String>,
}

/// How a folder whose files sync read in the last collect. Files under one that isn't `Ok`
/// (or `Empty`, with a confirmation) are never taken for deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Root {
    Ok,
    Empty,
    Missing,
    Unreadable,
}

/// A memory folder that is here again, or another one than before ([`State::memory_at`]).
struct Back {
    dir: String,
    root: Root,
    /// Its index as it is now.
    sha256: Option<String>,
    /// Passes in which that could not meet the fleet's: at most [`MAX_APPLY_TRIES`], and again once the
    /// index or what can be read of the folder changes, or the agent starts anew.
    tries: u32,
}

impl Back {
    fn due(&self) -> bool {
        self.tries < MAX_APPLY_TRIES
    }
}

/// Where a bundle file lives here.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// A file of its own (home paths swapped in text).
    File(PathBuf),
    /// A JSON settings file: machine-local keys kept out (and, for the profile's own settings,
    /// the pooltime `statusLine` rewritten). `bundle` is its bundle path.
    Settings {
        path: PathBuf,
        profile: bool,
        bundle: String,
    },
    /// A memory file of the repo cloned at `root`: the repo's folder swapped for a marker too.
    Memory { file: PathBuf, root: PathBuf },
    /// `mcpServers` of the profile's `.claude.json`.
    Mcp,
    /// `projects[<repo>].{mcpServers,disabledMcpServers}` of the profile's `.claude.json`, for
    /// the repo `key` (every local clone and worktree of it on write).
    ProjectMcp { key: String },
    /// The status line the pooltime wrapper runs inside (the snapshot's, or the fleet dir's).
    Prior,
    /// Whether the owner trusted the repo `key` (`hasTrustDialogAccepted` set by Claude Code,
    /// not by the agent); applied as the agent's own trust.
    Trust { key: String },
    /// This machine's known marketplaces (derived, never written).
    OwnMarkets,
    /// `[colors]` of the agent's `agent.toml`: default session colours by project.
    Colors,
    /// Another machine's file, kept in the fleet dir.
    Cache(PathBuf),
}

impl Place {
    fn json(&self) -> bool {
        matches!(
            self,
            Place::Settings { .. } | Place::Mcp | Place::ProjectMcp { .. } | Place::Colors
        )
    }

    /// Whether a deletion here spreads (settings, MCP servers and derived files never delete).
    fn deletable(&self) -> bool {
        matches!(self, Place::File(_) | Place::Memory { .. })
    }
}

pub struct Engine {
    ctx: Ctx,
    home: String,
    state: State,
    state_file: PathBuf,
    /// Keys kept local on top of `[share]`'s: `env.NAME` of each delivered secret.
    extra_keys: Vec<String>,
    keys: HashMap<PathBuf, (Option<String>, Instant)>,
    /// Places the last collect found, by bundle path (memory and repo files map through repos).
    repos: Vec<RepoPlace>,
    /// Each repo folder's main checkout root as Claude Code keys `projects` (canonical), and
    /// when git was last asked.
    mains: HashMap<PathBuf, (PathBuf, Instant)>,
    /// `projects` of `.claude.json` as last read, by the file's (mtime, size): every repo's
    /// local-scope state comes from one read.
    projects_memo: RefCell<Option<ProjectsMemo>>,
    /// Ask the server for everything on the next pass: at start, and when this machine gained
    /// a repo (files skipped before because they mapped nowhere map somewhere now).
    rescan: bool,
    /// How each folder read in the last collect ([`root_of`] names them), and the one before.
    roots: HashMap<String, Root>,
    prev_roots: HashMap<String, Root>,
    /// By repo key, as of the last collect.
    back: BTreeMap<String, Back>,
    /// Bundle paths whose file couldn't be read in the last collect: never taken for deleted.
    unread: HashSet<String>,
    /// What each place read as, by its (mtime, size): unchanged files aren't read again.
    read_cache: RefCell<HashMap<String, (Stamp, Option<Local>)>>,
    /// Bumped when the local keys change (the shared form of settings changes with them).
    keys_gen: u64,
    /// Failed tries at applying a server change, by path.
    failures: HashMap<String, u32>,
    /// The last `apply` was skipped because a command holds the lock on agent.toml: not a failed try.
    lock_busy: std::sync::atomic::AtomicBool,
    /// This pass may spread what the guards would hold back ([`CONFIRM_FILE`]).
    confirmed: bool,
    pub status: ShareStatus,
}

/// When it changed, its size, whether it can be run, and what else its reading depends on.
type Stamp = (Option<SystemTime>, u64, bool, u64);
/// `.claude.json`'s (mtime, size) and its `projects`, or why it couldn't be read.
type ProjectsMemo = (
    (Option<SystemTime>, u64),
    std::result::Result<Option<Value>, String>,
);

impl Engine {
    /// `None` when the home directory can't stand for home paths (empty or `/`).
    pub fn new(ctx: Ctx) -> Option<Engine> {
        let home = normalize_home(&ctx.home)?;
        let state_file = ctx
            .state_dir
            .join(format!("sync-state-{}.json", ctx.profile));
        let state = std::fs::read(&state_file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Some(Engine {
            status: ShareStatus {
                server: true,
                seed: ctx.cfg.seed,
                ..Default::default()
            },
            ctx,
            home,
            state,
            state_file,
            extra_keys: Vec::new(),
            keys: HashMap::new(),
            repos: Vec::new(),
            mains: HashMap::new(),
            projects_memo: RefCell::new(None),
            rescan: true,
            roots: HashMap::new(),
            prev_roots: HashMap::new(),
            back: BTreeMap::new(),
            unread: HashSet::new(),
            read_cache: RefCell::new(HashMap::new()),
            keys_gen: 0,
            failures: HashMap::new(),
            lock_busy: std::sync::atomic::AtomicBool::new(false),
            confirmed: false,
        })
    }

    pub fn profile(&self) -> &str {
        &self.ctx.profile
    }

    /// Where the next pull starts: the server's write counter this machine has seen up to, or
    /// 0 for a full pass. Also for a seed until its files are sent: they win over every file there.
    pub fn since(&self) -> u64 {
        if self.rescan || (self.ctx.cfg.seed && !self.state.seeded) {
            0
        } else {
            self.state.seq
        }
    }

    pub fn set_extra_keys(&mut self, keys: Vec<String>) {
        if keys != self.extra_keys {
            self.keys_gen += 1;
        }
        self.extra_keys = keys;
    }

    fn confirm_file(&self) -> PathBuf {
        self.ctx.state_dir.join(CONFIRM_FILE)
    }

    fn local_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .ctx
            .cfg
            .local_keys()
            .into_iter()
            .map(str::to_owned)
            .collect();
        for k in &self.extra_keys {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
        keys
    }

    /// Set the repos whose memory and repo files sync, from candidate folders in priority
    /// order (repos, then folders in repo roots, then the roots themselves). A folder whose key
    /// another one already took is left out.
    pub fn set_repos(&mut self, candidates: &[PathBuf], roots: &[PathBuf]) {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for p in candidates {
            let key = match self.keys.get(p) {
                Some((k, at)) if at.elapsed() < KEY_TTL => k.clone(),
                _ => {
                    let k = repo_key(p, roots);
                    self.keys.insert(p.clone(), (k.clone(), Instant::now()));
                    k
                }
            };
            if let Some(key) = key {
                if seen.insert(key.clone()) {
                    out.push(RepoPlace {
                        path: p.clone(),
                        key,
                    });
                }
            }
        }
        for r in &out {
            let fresh = self
                .mains
                .get(&r.path)
                .is_some_and(|(_, at)| at.elapsed() < KEY_TTL);
            if !fresh {
                let m = project::main_root(&r.path, Some(&r.key));
                self.mains.insert(r.path.clone(), (m, Instant::now()));
            }
        }
        if out.iter().any(|r| !self.repos.contains(r)) {
            self.rescan = true;
        }
        self.repos = out;
    }

    #[cfg(test)]
    fn set_repo_places(&mut self, repos: Vec<RepoPlace>) {
        for r in &repos {
            let m = project::main_root(&r.path, Some(&r.key));
            self.mains.insert(r.path.clone(), (m, Instant::now()));
        }
        if repos.iter().any(|r| !self.repos.contains(r)) {
            self.rescan = true;
        }
        self.repos = repos;
    }

    /// The folder Claude Code keys a repo's `projects` entry (local-scope MCP servers, trust)
    /// by: the main checkout's git root with symlinks resolved (a plain folder: itself).
    fn main_of(&self, repo: &RepoPlace) -> PathBuf {
        self.mains
            .get(&repo.path)
            .map_or_else(|| repo.path.clone(), |(m, _)| m.clone())
    }

    fn repo(&self, key: &str) -> Option<&RepoPlace> {
        self.repos.iter().find(|r| r.key == key)
    }

    fn cache_dir(&self) -> PathBuf {
        self.ctx
            .state_dir
            .join("sync-cache")
            .join(&self.ctx.profile)
    }

    /// Where `path` lives here; `None` for a file this machine doesn't hold (a repo it hasn't
    /// got, a folder `[share]` doesn't list).
    fn place(&self, path: &str) -> Option<Place> {
        if !rules::valid_path(path) {
            return None;
        }
        let cfg = &self.ctx.cfg;
        let (top, rest) = path.split_once('/')?;
        match top {
            "config" => {
                if rest == "settings.json" {
                    return Some(Place::Settings {
                        path: self.ctx.config_dir.join(rest),
                        profile: true,
                        bundle: path.to_owned(),
                    });
                }
                if path == PRIOR {
                    return Some(Place::Prior);
                }
                if path == COLORS {
                    return Some(Place::Colors);
                }
                if cfg.files.iter().any(|f| f == rest) {
                    return Some(Place::File(self.ctx.config_dir.join(rest)));
                }
                if let Some((dir, _)) = rest.split_once('/') {
                    if cfg.dirs.iter().any(|d| d == dir) {
                        return Some(Place::File(self.ctx.config_dir.join(rest)));
                    }
                }
                if diff_store(rest) {
                    return Some(Place::File(self.ctx.config_dir.join(rest)));
                }
                // A script a status line or hook runs.
                project::script_rel_ok(rest).then(|| Place::File(self.ctx.config_dir.join(rest)))
            }
            "mcp" => (rest == "servers.json").then_some(Place::Mcp),
            "memory" => {
                let (key, file) = rest.split_once('/')?;
                let repo = self.repo(key)?;
                Some(Place::Memory {
                    file: memory_dir(&self.ctx.config_dir, &repo.path).join(file),
                    root: repo.path.clone(),
                })
            }
            "repos" => {
                let (key, file) = rest.split_once('/')?;
                if file == PROJECT_FILE {
                    self.repo(key)?;
                    return Some(Place::ProjectMcp {
                        key: key.to_owned(),
                    });
                }
                if file == TRUST_FILE {
                    self.repo(key)?;
                    return Some(Place::Trust {
                        key: key.to_owned(),
                    });
                }
                if !cfg.repo_files.iter().any(|f| f == file) {
                    return None;
                }
                let at = self.repo(key)?.path.join(file);
                Some(if file.ends_with(".json") {
                    Place::Settings {
                        path: at,
                        profile: false,
                        bundle: path.to_owned(),
                    }
                } else {
                    Place::File(at)
                })
            }
            "machines" => {
                let (machine, file) = rest.split_once('/')?;
                if machine == self.ctx.machine {
                    (file == MARKETS).then_some(Place::OwnMarkets)
                } else {
                    Some(Place::Cache(self.cache_dir().join(path)))
                }
            }
            _ => None,
        }
    }

    /// This machine's bundle, in shared form. Unreadable files are noted in the status (and
    /// never taken for deleted), as are folders that couldn't be read whole.
    pub fn collect(&mut self) -> Bundle {
        fn add(
            out: &mut Bundle,
            problems: &mut Vec<String>,
            unread: &mut HashSet<String>,
            path: String,
            r: Result<Option<Local>>,
        ) {
            match r {
                Ok(Some(l)) => {
                    out.insert(path, l);
                }
                Ok(None) => {}
                Err(e) => {
                    problems.push(format!("{}: {e:#}", shown_path(&path)));
                    unread.insert(path);
                }
            }
        }
        let mut out = Bundle::new();
        let mut problems = Vec::new();
        let mut unread = HashSet::new();
        let mut roots = HashMap::new();
        let mut back = BTreeMap::new();
        let cfg = self.ctx.cfg.clone();
        let within = std::fs::canonicalize(&self.ctx.config_dir)
            .unwrap_or_else(|_| self.ctx.config_dir.clone());
        roots.insert(
            "config".to_owned(),
            match std::fs::read_dir(&self.ctx.config_dir) {
                Ok(_) => Root::Ok,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Root::Missing,
                Err(_) => Root::Unreadable,
            },
        );
        self.add_paths_rule(&mut problems);
        self.keep_fleet_rule(&mut problems);
        self.join_permissions(&mut problems);
        self.seed_trust(&mut problems);
        let settings = SETTINGS.to_owned();
        let r = self.read_place(&self.place(SETTINGS).expect("settings place"));
        add(&mut out, &mut problems, &mut unread, settings, r);
        let r = self.read_place(&Place::Prior);
        add(&mut out, &mut problems, &mut unread, PRIOR.to_owned(), r);
        let r = self.read_place(&Place::Colors);
        add(&mut out, &mut problems, &mut unread, COLORS.to_owned(), r);
        // Scripts a status line or hook runs, and those agreed on before that are still here.
        for d in ["scripts", "bin"] {
            let at = self.ctx.config_dir.join(d);
            roots.insert(
                format!("config/{d}"),
                if at.is_dir() { Root::Ok } else { Root::Missing },
            );
        }
        for rel in self.script_files() {
            let file = self.ctx.config_dir.join(&rel);
            if std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
                let r = self.read_place(&Place::File(file));
                add(
                    &mut out,
                    &mut problems,
                    &mut unread,
                    format!("config/{rel}"),
                    r,
                );
            }
        }
        for f in cfg.files.iter().filter(|f| *f != "settings.json") {
            let path = format!("config/{f}");
            let r = self.read_place(&Place::File(self.ctx.config_dir.join(f)));
            add(&mut out, &mut problems, &mut unread, path, r);
        }
        // Of the mods' stores only the diff mod's travels ([`DIFF_STORE`]).
        let stores = self.ctx.config_dir.join(MOD_STORES);
        roots.insert(
            "config/plugins".to_owned(),
            if stores.is_dir() {
                Root::Ok
            } else {
                Root::Missing
            },
        );
        if let Ok(entries) = std::fs::read_dir(&stores) {
            for name in entries.flatten().map(|e| e.file_name()) {
                let rel = format!("{MOD_STORES}/{}", name.to_string_lossy());
                let file = self.ctx.config_dir.join(&rel);
                if diff_store(&rel) && std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
                    let r = self.read_place(&Place::File(file));
                    add(
                        &mut out,
                        &mut problems,
                        &mut unread,
                        format!("config/{rel}"),
                        r,
                    );
                }
            }
        }
        for d in &cfg.dirs {
            let (files, root) = walk_files(&self.ctx.config_dir.join(d), &within, &mut problems);
            roots.insert(format!("config/{d}"), root);
            for (rel, file) in files {
                let path = format!("config/{d}/{rel}");
                let r = self.read_place(&Place::File(file));
                add(&mut out, &mut problems, &mut unread, path, r);
            }
        }
        let r = self.read_place(&Place::Mcp);
        add(&mut out, &mut problems, &mut unread, MCP.to_owned(), r);
        // Only the seed publishes its marketplaces: the only list other machines add from.
        if cfg.seed {
            let own = format!("machines/{}/{MARKETS}", self.ctx.machine);
            let r = self.read_place(&Place::OwnMarkets);
            add(&mut out, &mut problems, &mut unread, own, r);
        }
        for repo in self.repos.clone() {
            let mem = memory_dir(&self.ctx.config_dir, &repo.path);
            let (files, root) = walk_files(&mem, &within, &mut problems);
            let dir = mem.to_string_lossy().into_owned();
            let in_memory = format!("memory/{}/", repo.key);
            let agreed = |(p, a): (&String, &Agreed)| p.starts_with(&in_memory) && !a.deleted;
            match (root, self.state.memory_at.get(&repo.key)) {
                (Root::Missing, _) if self.state.files.iter().any(agreed) => {
                    let gone = String::new();
                    self.state.memory_at.insert(repo.key.clone(), gone);
                }
                (Root::Ok | Root::Empty, None) => {
                    self.state.memory_at.insert(repo.key.clone(), dir);
                }
                (Root::Ok | Root::Empty | Root::Unreadable, Some(at)) if *at != dir => {
                    back.insert(repo.key.clone(), (dir, root));
                }
                _ => {}
            }
            roots.insert(format!("memory/{}", repo.key), root);
            for (rel, file) in files {
                let path = format!("memory/{}/{rel}", repo.key);
                // A marker left in the file itself (an older pooltime's): this clone's path.
                if let Err(e) = self.unmark_literal(&file, &repo.path) {
                    problems.push(format!("{}: {e:#}", shown_path(&path)));
                }
                let r = self.read_place(&Place::Memory {
                    file,
                    root: repo.path.clone(),
                });
                add(&mut out, &mut problems, &mut unread, path, r);
            }
            // A clone that moved (or a repo now found elsewhere): its local-scope state meets
            // the fleet's again as at first contact (a union), never as "all removed here".
            let main = self.main_of(&repo).to_string_lossy().into_owned();
            let path = project_path(&repo.key);
            if self
                .state
                .project_roots
                .get(&repo.key)
                .is_some_and(|r| *r != main)
            {
                self.state.files.remove(&path);
                self.rescan = true;
            }
            self.state.project_roots.insert(repo.key.clone(), main);
            let r = self.read_place(&Place::ProjectMcp {
                key: repo.key.clone(),
            });
            add(&mut out, &mut problems, &mut unread, path, r);
            let path = format!("repos/{}/{TRUST_FILE}", repo.key);
            let r = self.read_place(&Place::Trust {
                key: repo.key.clone(),
            });
            add(&mut out, &mut problems, &mut unread, path, r);
            roots.insert(
                format!("repos/{}", repo.key),
                if repo.path.is_dir() {
                    Root::Ok
                } else {
                    Root::Missing
                },
            );
            for f in &cfg.repo_files {
                let path = format!("repos/{}/{f}", repo.key);
                if let Some(place) = self.place(&path) {
                    let r = self.read_place(&place);
                    add(&mut out, &mut problems, &mut unread, path, r);
                }
            }
        }
        // Other machines' files are what the cache holds.
        let cache = self.cache_dir();
        let cache_root = std::fs::canonicalize(&cache).unwrap_or_else(|_| cache.clone());
        let (cached, _) = walk_files(&cache.join("machines"), &cache_root, &mut Vec::new());
        for (rel, file) in cached {
            let path = format!("machines/{rel}");
            if self.place(&path) == Some(Place::Cache(file.clone())) {
                let r = self.read_place(&Place::Cache(file));
                add(&mut out, &mut problems, &mut unread, path, r);
            }
        }
        out.retain(|p, _| rules::valid_path(p));
        // A memory folder that is back meets everything the fleet has.
        let mut before = std::mem::take(&mut self.back);
        for (key, (dir, root)) in back {
            let sha256 = out.get(&index_path(&key)).map(|l| l.sha256.clone());
            let same = |b: &Back| b.dir == dir && b.root == root && b.sha256 == sha256;
            let tries = before
                .remove(&key)
                .filter(same)
                .map_or(0, |b: Back| b.tries);
            let b = Back {
                dir,
                root,
                sha256,
                tries,
            };
            self.rescan |= b.due();
            self.back.insert(key, b);
        }
        self.status.problems = problems;
        self.prev_roots = std::mem::replace(&mut self.roots, roots);
        self.unread = unread;
        out
    }

    /// Replace a literal repo marker in a memory file here with this clone's path (as written
    /// by a sync), so it is never read, or sent on, as the marker itself.
    fn unmark_literal(&self, file: &Path, root: &Path) -> Result<()> {
        let Some(raw) = read_opt(file)? else {
            return Ok(());
        };
        let Ok(text) = std::str::from_utf8(&raw) else {
            return Ok(());
        };
        if !text.contains(project::REPO_MARK) {
            return Ok(());
        }
        let fixed = project::unmark_repo(text, root, &self.home, true);
        guarded_write(file, &Some(rules::sha256_hex(&raw)), |_| {
            Ok(Some(fixed.clone().into_bytes()))
        })?;
        Ok(())
    }

    /// With `[share] repo_permissions` just turned on (or a repo newly seen), each repo
    /// settings file's rules first join the fleet's: the agreed rules this file lacks are added
    /// to it (the file kept first, privately), so this machine's rules add to the fleet's
    /// rather than replace them. From then on a removal is a removal.
    fn join_permissions(&mut self, problems: &mut Vec<String>) {
        if !self.ctx.cfg.repo_permissions {
            self.state.permissions_joined.clear();
            return;
        }
        let jsons: Vec<String> = self
            .ctx
            .cfg
            .repo_files
            .iter()
            .filter(|f| f.ends_with(".json"))
            .cloned()
            .collect();
        let bundles: Vec<String> = self
            .repos
            .iter()
            .flat_map(|r| jsons.iter().map(move |f| format!("repos/{}/{f}", r.key)))
            .filter(|b| !self.state.permissions_joined.contains(b))
            .collect();
        for bundle in bundles {
            let Some(Place::Settings { path, .. }) = self.place(&bundle) else {
                continue;
            };
            let agreed = self
                .state
                .files
                .get(&bundle)
                .filter(|a| !a.deleted)
                .and_then(|a| a.base.as_deref())
                .and_then(|b| serde_json::from_str::<Value>(&b.replace(HOME_MARK, &self.home)).ok())
                .and_then(|mut a| a.get_mut("permissions").map(Value::take));
            let joined = match (agreed, read_opt(&path)) {
                (Some(a), Ok(Some(raw))) => {
                    let expect = Some(rules::sha256_hex(&raw));
                    let r = guarded_write(&path, &expect, |cur| {
                        let Some(cur) = cur else { return Ok(None) };
                        let mut v: Value = serde_json::from_slice(cur).context("not valid JSON")?;
                        let Some(o) = v.as_object_mut() else {
                            anyhow::bail!("not a JSON object");
                        };
                        let mine = o.get("permissions").cloned();
                        let mut all = mine.clone().unwrap_or_else(|| Value::Object(Map::new()));
                        union_rules(&mut all, &a);
                        if Some(&all) == mine.as_ref() {
                            return Ok(None);
                        }
                        let mut b = Map::new();
                        b.insert(bundle.clone(), Value::Object(o.clone()));
                        save_backup_value(&self.ctx.state_dir, "repo-settings", &Value::Object(b))
                            .context("backing up the repo's settings; not changed")?;
                        o.insert("permissions".into(), all);
                        Ok(Some(
                            (serde_json::to_string_pretty(&v)? + "\n").into_bytes(),
                        ))
                    });
                    match r {
                        Ok(done) => done,
                        Err(e) => {
                            problems.push(format!("{bundle}: {e:#}"));
                            false
                        }
                    }
                }
                // Nothing agreed (this machine's rules are the first), or no file here (the
                // fleet's copy is written whole): nothing to join.
                (None, _) | (_, Ok(None)) => true,
                (_, Err(e)) => {
                    problems.push(format!("{bundle}: {e:#}"));
                    false
                }
            };
            if joined {
                self.state.permissions_joined.insert(bundle);
            }
        }
    }

    /// Add `rules/portable-paths.md` (as the folder backend does) once, on the seed, when
    /// `rules` syncs and the folder is there; the others get it through sync. An edit or
    /// deletion of it afterwards is left alone.
    fn add_paths_rule(&mut self, problems: &mut Vec<String>) {
        if self.state.paths_rule
            || !self.ctx.cfg.seed
            || !self.ctx.cfg.dirs.iter().any(|d| d == "rules")
        {
            return;
        }
        let rules = self.ctx.config_dir.join("rules");
        if !rules.is_dir() {
            return;
        }
        let file = rules.join(super::share::PATHS_RULE);
        if !file.exists() {
            if let Err(e) = atomic_write(&file, super::share::PATHS_RULE_TEXT.as_bytes(), 0o644) {
                problems.push(format!("paths rule: {e:#}"));
                return;
            }
        }
        self.state.paths_rule = true;
    }

    /// Keep `rules/pooltime-fleet.md` current on the seed, when `rules` syncs and the folder is
    /// there ([`super::share::keep_fleet_rule`]); the others get it through sync.
    fn keep_fleet_rule(&mut self, problems: &mut Vec<String>) {
        // Only after a pass reached the server, so the agreed files show whether the rule was
        // deleted before: a rebuilt or new seed doesn't bring back a rule the user removed.
        if !self.ctx.cfg.seed
            || !self.state.seeded
            || !self.ctx.cfg.dirs.iter().any(|d| d == "rules")
        {
            return;
        }
        let rules = self.ctx.config_dir.join("rules");
        if !rules.is_dir() {
            return;
        }
        let key = format!("config/rules/{}", super::share::FLEET_RULE);
        if self.state.fleet_rule.is_none() && self.state.files.get(&key).is_some_and(|a| a.deleted)
        {
            self.state.fleet_rule = Some(String::new());
            return;
        }
        match super::share::keep_fleet_rule(&rules, self.state.fleet_rule.as_deref()) {
            Ok(v) => self.state.fleet_rule = v,
            Err(e) => problems.push(format!("fleet rule: {e:#}")),
        }
    }

    /// Files of the config dir (relative paths) that sync as scripts: those this profile's
    /// status line, its prior one or a hook runs, and any agreed on before.
    fn script_files(&self) -> BTreeSet<String> {
        let read = |p: &Path| -> Value {
            std::fs::read(p)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or(Value::Null)
        };
        let mut commands =
            project::settings_commands(&read(&self.ctx.config_dir.join("settings.json")));
        if let Some(c) = self
            .local_prior()
            .as_ref()
            .and_then(|p| p["command"].as_str())
        {
            commands.push(c.to_owned());
        }
        let mut out = project::referenced_files(&commands, &self.ctx.config_dir, &self.ctx.home);
        for (p, a) in &self.state.files {
            if let Some(rel) = p.strip_prefix("config/") {
                if !a.deleted {
                    out.insert(rel.to_owned());
                }
            }
        }
        let cfg = &self.ctx.cfg;
        out.retain(|rel| {
            project::script_rel_ok(rel)
                && !cfg.files.iter().any(|f| f == rel)
                && !rel
                    .split_once('/')
                    .is_some_and(|(d, _)| cfg.dirs.iter().any(|x| x == d))
        });
        out
    }

    /// Where the status line prior lives here: the profile's snapshot when there is one, else a
    /// file in the fleet dir (which the wrapper reads when the snapshot has none).
    fn prior_file(&self) -> PathBuf {
        match &self.ctx.snapshot {
            Some(s) if s.exists() => s.clone(),
            _ => prior_fallback(&self.ctx.state_dir, &self.ctx.profile),
        }
    }

    /// The status line prior in `raw` (the bytes of `file`, the snapshot or the fleet dir's
    /// copy): `None` when there is none, or it is the pooltime wrapper itself.
    fn prior_in(&self, raw: &[u8], file: &Path) -> Result<Option<Value>> {
        let v: Value = serde_json::from_slice(raw).context("not valid JSON")?;
        let prior = if self.ctx.snapshot.as_deref() == Some(file) {
            v.get("statusline_prior").cloned().unwrap_or(Value::Null)
        } else {
            v
        };
        let wrapper = crate::claude_code::statusline::is_wrapper(&prior, &self.ctx.profile);
        Ok((!prior.is_null() && !wrapper).then_some(prior))
    }

    /// This machine's status line prior as it is (home paths not swapped), if any.
    fn local_prior(&self) -> Option<Value> {
        let file = self.prior_file();
        let v: Value = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
        let prior = if Some(&file) == self.ctx.snapshot.as_ref() {
            v.get("statusline_prior").cloned().unwrap_or(Value::Null)
        } else {
            v
        };
        (!prior.is_null()).then_some(prior)
    }

    /// `projects[<path>]` of the profile's `.claude.json`, read once per change of the file.
    /// `Ok(None)` when the file, `projects` or the entry is missing; an error when the file
    /// can't be read or isn't JSON (then nothing of it is synced or written).
    fn project_entry(&self, path: &Path) -> Result<Option<Map<String, Value>>> {
        let file = &self.ctx.claude_json;
        let stamp = match std::fs::metadata(file) {
            Ok(m) => (m.modified().ok(), m.len()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
        };
        let mut memo = self.projects_memo.borrow_mut();
        if memo.as_ref().is_none_or(|(s, _)| *s != stamp) {
            let r = crate::claude_code::read_top_key_checked(file, "projects")
                .map_err(|e| format!("{e:#}"));
            *memo = Some((stamp, r));
        }
        match &memo.as_ref().expect("just set").1 {
            Err(e) => anyhow::bail!("{e}; local-scope MCP servers not synced"),
            Ok(projects) => Ok(projects
                .as_ref()
                .and_then(Value::as_object)
                .and_then(|p| p.get(&project_key_in(p, path)?))
                .and_then(Value::as_object)
                .cloned()),
        }
    }

    /// A first pass (no sync state) without a record of the agent's grants: everything trusted
    /// now goes into the record, so a wiped or re-joined fleet dir never passes the agent's own
    /// earlier grants on as the owner's.
    fn seed_trust(&self, problems: &mut Vec<String>) {
        if !self.fresh() || super::trust::granted_known(&self.ctx.state_dir, &self.ctx.profile) {
            return;
        }
        let mains: Vec<PathBuf> = self.repos.iter().map(|r| self.main_of(r)).collect();
        if let Err(e) = super::trust::seed_granted(
            &self.ctx.claude_json,
            &self.ctx.state_dir,
            &self.ctx.profile,
            &mains,
        ) {
            problems.push(format!("trust record: {e:#}"));
        }
    }

    /// No pass has agreed on anything with the server yet.
    fn fresh(&self) -> bool {
        !self.state.seeded && self.state.files.is_empty()
    }

    /// Whether the owner trusted repo `key` here, as a bundle file: trusted in `.claude.json`
    /// and not by the agent itself (no grant of ours is ever passed on as the owner's).
    fn read_trust(&self, key: &str) -> Result<Option<Local>> {
        let Some(repo) = self.repo(key) else {
            return Ok(None);
        };
        let main = self.main_of(repo);
        // No record of the agent's own grants: nothing here can be told for the owner's.
        if !super::trust::granted_known(&self.ctx.state_dir, &self.ctx.profile) && self.fresh() {
            return Ok(None);
        }
        let accepted = self
            .project_entry(&main)?
            .is_some_and(|e| e.get("hasTrustDialogAccepted") == Some(&Value::Bool(true)));
        let ours = super::trust::granted(&self.ctx.state_dir, &self.ctx.profile)
            .contains(main.to_string_lossy().as_ref());
        // Trusted here because the fleet's record said so: that record stands as agreed (it is
        // not this machine's to pass on, nor to take back).
        let agreed = self
            .state
            .files
            .get(&format!("repos/{key}/{TRUST_FILE}"))
            .is_some_and(|a| !a.deleted);
        if !accepted || (ours && !agreed) {
            return Ok(None);
        }
        let body = b"{\n  \"trusted\": true\n}\n".to_vec();
        Ok(Some(Local {
            sha256: rules::sha256_hex(&body),
            body,
            edited_ms: 0,
            exec: false,
            raw_sha: None,
        }))
    }

    /// The repos (as Claude Code keys them) the owner trusted on some machine: the fleet's
    /// trust records this machine agreed on. Plugins a repo enables are installed only for
    /// these and the ones trusted by hand here.
    pub fn trusted_repos(&self) -> Vec<PathBuf> {
        self.repos
            .iter()
            .filter(|r| {
                self.state
                    .files
                    .get(&format!("repos/{}/{TRUST_FILE}", r.key))
                    .is_some_and(|a| !a.deleted)
            })
            .map(|r| self.main_of(r))
            .collect()
    }

    /// The agreed copy of a repo's local-scope state (shared form), if any.
    fn project_base(&self, key: &str) -> Option<Value> {
        self.state
            .files
            .get(&project_path(key))
            .filter(|a| !a.deleted)
            .and_then(|a| a.base.as_deref())
            .and_then(|b| serde_json::from_str(b).ok())
    }

    /// The shared form of a repo's local-scope state from its `.claude.json` entry: servers as
    /// [`Engine::mcp_shared`] makes user-scope ones (a local server carries the agreed entry of
    /// its name), the repo's folder and home paths marked.
    fn project_shared(
        &self,
        key: &str,
        root: &Path,
        entry: &Map<String, Value>,
    ) -> Option<Vec<u8>> {
        let (servers, disabled) = project::project_parts(entry)?;
        // A disable of a server that never leaves this machine stays here too.
        let disabled = disabled.map(|d| {
            Value::Array(
                d.as_array()
                    .into_iter()
                    .flatten()
                    .filter(|n| {
                        !n.as_str()
                            .and_then(|n| servers.get(n).map(|v| local_entry(n, v)))
                            .unwrap_or(false)
                    })
                    .cloned()
                    .collect(),
            )
        });
        let disabled = disabled.filter(|d| d.as_array().is_some_and(|a| !a.is_empty()));
        let mut shared = shared_servers(&servers);
        let base = self.project_base(key);
        if let Some(b) = base.as_ref().and_then(|b| b["mcpServers"].as_object()) {
            for (name, v) in &servers {
                if local_entry(name, v) && !shared.contains_key(name) {
                    if let Some(x) = b.get(name) {
                        shared.insert(name.clone(), x.clone());
                    }
                }
            }
        }
        // Nothing shareable and nothing disabled: no opinion (see `project_parts`).
        if shared.is_empty() && disabled.is_none() {
            return None;
        }
        let v = project::project_value(&shared, disabled.as_ref());
        let text = serde_json::to_string_pretty(&v).ok()? + "\n";
        Some(project::mark_repo(&text, root, &self.home).into_bytes())
    }

    /// What this machine says about a repo's local-scope state: its shared form, or, where its
    /// entry has no opinion (none, or Claude Code's empty one), the agreed copy, so a new or
    /// moved clone neither removes the fleet's servers nor misses their changes.
    fn project_body(
        &self,
        key: &str,
        root: &Path,
        entry: Option<&Map<String, Value>>,
    ) -> Option<Vec<u8>> {
        entry
            .and_then(|e| self.project_shared(key, root, e))
            .or_else(|| {
                self.state
                    .files
                    .get(&project_path(key))
                    .filter(|a| !a.deleted)
                    .and_then(|a| a.base.clone())
                    .map(String::into_bytes)
            })
    }

    /// The agreed copy of the MCP servers (shared form), if any.
    fn mcp_base(&self) -> Option<Map<String, Value>> {
        self.state
            .files
            .get(MCP)
            .filter(|a| !a.deleted)
            .and_then(|a| a.base.as_deref())
            .and_then(|b| serde_json::from_str(b).ok())
    }

    /// The shared form of this machine's `mcpServers`. A server that is local here (it holds a
    /// credential, or names this machine) takes no part in sync: where the agreed copy has a
    /// server of that name (another machine's, shareable), it is carried as agreed, so this
    /// machine never removes it from the others.
    fn mcp_shared(&self, current: &Map<String, Value>) -> Map<String, Value> {
        let mut shared = shared_servers(current);
        let Some(base) = self.mcp_base() else {
            return shared;
        };
        let mut carried = false;
        for (name, v) in current {
            if local_entry(name, v) && !shared.contains_key(name) {
                if let Some(b) = base.get(name) {
                    shared.insert(name.clone(), b.clone());
                    carried = true;
                }
            }
        }
        if carried {
            let sorted: BTreeMap<String, Value> = shared.into_iter().collect();
            shared = sorted.into_iter().collect();
        }
        shared
    }

    /// The local file a place reads.
    fn file_of(&self, place: &Place) -> PathBuf {
        match place {
            Place::File(f)
            | Place::Cache(f)
            | Place::Settings { path: f, .. }
            | Place::Memory { file: f, .. } => f.clone(),
            Place::Mcp | Place::ProjectMcp { .. } | Place::Trust { .. } => {
                self.ctx.claude_json.clone()
            }
            Place::OwnMarkets => self.ctx.config_dir.join("plugins/known_marketplaces.json"),
            Place::Prior => self.prior_file(),
            Place::Colors => super::config::AgentConfig::path(&self.ctx.state_dir),
        }
    }

    /// A place's shared form; the last read's when the file's (mtime, size) didn't change.
    fn read_place(&self, place: &Place) -> Result<Option<Local>> {
        let file = self.file_of(place);
        if let Place::Trust { key } = place {
            // Depends on the record of the agent's own grants too: read each time (from the
            // `projects` read once per change of `.claude.json`).
            return self.read_trust(key);
        }
        let key = format!("{place:?}");
        let meta = match std::fs::metadata(&file) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.read_cache.borrow_mut().remove(&key);
                return Ok(None);
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
        };
        // The MCP servers' and a repo's settings' shared form also depend on the agreed copy
        // (see `mcp_shared`, `project_shared`, `settings_to_shared`).
        let based = match place {
            Place::Mcp => Some(MCP.to_owned()),
            Place::ProjectMcp { key } => Some(project_path(key)),
            Place::Settings {
                profile: false,
                bundle,
                ..
            } => Some(bundle.clone()),
            _ => None,
        };
        let gen = match based {
            Some(path) => {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                self.state
                    .files
                    .get(&path)
                    .and_then(|a| a.base.as_deref())
                    .hash(&mut h);
                self.state.permissions_joined.contains(&path).hash(&mut h);
                self.keys_gen ^ h.finish()
            }
            None => self.keys_gen,
        };
        // `chmod` leaves the time and the size.
        let exec = meta.permissions().mode() & 0o111 != 0;
        let stamp: Stamp = (meta.modified().ok(), meta.len(), exec, gen);
        if let Some((s, l)) = self.read_cache.borrow().get(&key) {
            if *s == stamp {
                return Ok(l.clone());
            }
        }
        let r = self.read_fresh(place, &file, &meta)?;
        self.read_cache.borrow_mut().insert(key, (stamp, r.clone()));
        Ok(r)
    }

    fn read_fresh(
        &self,
        place: &Place,
        file: &Path,
        meta: &std::fs::Metadata,
    ) -> Result<Option<Local>> {
        let edited_ms = meta.modified().ok().map_or(0, crate::util::unix_ms);
        let exec = meta.permissions().mode() & 0o111 != 0
            && matches!(place, Place::File(_) | Place::Memory { .. });
        if let Place::ProjectMcp { key } = place {
            let Some(repo) = self.repo(key) else {
                return Ok(None);
            };
            let main = self.main_of(repo);
            let entry = self.project_entry(&main)?;
            let Some(body) = self.project_body(key, &main, entry.as_ref()) else {
                return Ok(None);
            };
            if body.len() > rules::MAX_FILE_BYTES {
                anyhow::bail!("over 1 MiB: not synced");
            }
            return Ok(Some(Local {
                sha256: rules::sha256_hex(&body),
                body,
                edited_ms,
                exec: false,
                raw_sha: None,
            }));
        }
        if let Place::Mcp = place {
            // Only `mcpServers`: the rest of `.claude.json` is never built.
            let Some(v) = crate::claude_code::read_top_key(file, "mcpServers") else {
                return Ok(None);
            };
            let servers = v.as_object().cloned().unwrap_or_default();
            let body = servers_bytes(&self.mcp_shared(&servers), &self.home);
            if body.len() > rules::MAX_FILE_BYTES {
                anyhow::bail!("over 1 MiB: not synced");
            }
            return Ok(Some(Local {
                sha256: rules::sha256_hex(&body),
                body,
                edited_ms,
                exec: false,
                raw_sha: None,
            }));
        }
        let Some(raw) = read_opt(file)? else {
            return Ok(None);
        };
        if raw.len() > rules::MAX_FILE_BYTES {
            anyhow::bail!("over 1 MiB: not synced");
        }
        let body = match place {
            Place::File(_) | Place::Cache(_) => match std::str::from_utf8(&raw) {
                Ok(t) if matches!(place, Place::File(_)) => mark_home(t, &self.home).into_bytes(),
                _ => raw.clone(),
            },
            Place::Memory { root, .. } => match std::str::from_utf8(&raw) {
                Ok(t) => project::mark_repo(t, root, &self.home).into_bytes(),
                Err(_) => raw.clone(),
            },
            Place::Settings {
                profile, bundle, ..
            } => self.settings_to_shared(std::str::from_utf8(&raw)?, *profile, bundle)?,
            Place::OwnMarkets => markets_to_shared(&raw)?,
            Place::Colors => {
                let text = std::str::from_utf8(&raw).context("agent.toml is not UTF-8")?;
                let cfg: toml::Table = toml::from_str(text)
                    .map_err(|e| crate::config::unquoted(text, &e))
                    .context("agent.toml")?;
                let colors: BTreeMap<String, String> = cfg
                    .get("colors")
                    .and_then(toml::Value::as_table)
                    .map(|t| {
                        t.iter()
                            .filter_map(|(d, c)| Some((d.clone(), c.as_str()?.to_owned())))
                            .collect()
                    })
                    .unwrap_or_default();
                super::colors::to_shared(&colors, &self.home)
            }
            Place::Prior => {
                let Some(prior) = self.prior_in(&raw, file)? else {
                    return Ok(None);
                };
                let text = serde_json::to_string_pretty(&prior)? + "\n";
                mark_home(&text, &self.home).into_bytes()
            }
            Place::Mcp | Place::ProjectMcp { .. } | Place::Trust { .. } => {
                unreachable!("read above")
            }
        };
        if body.len() > rules::MAX_FILE_BYTES {
            anyhow::bail!("over 1 MiB: not synced");
        }
        Ok(Some(Local {
            sha256: rules::sha256_hex(&body),
            body,
            edited_ms,
            exec,
            raw_sha: Some(rules::sha256_hex(&raw)),
        }))
    }

    /// Settings as the bundle holds them: local keys out, the pooltime `statusLine` made
    /// portable, home paths marked.
    fn settings_to_shared(&self, text: &str, profile: bool, bundle: &str) -> Result<Vec<u8>> {
        let mut v: Value = serde_json::from_str(text).context("not valid JSON")?;
        for key in self.local_keys() {
            remove_key(&mut v, &key);
        }
        // Credentials written out in `env` stay here, whatever their key list says.
        rules::strip_secret_env(&mut v);
        // A repo's approved commands often hold a token typed into one: they stay here, unless
        // `[share] repo_permissions` is on, and then only the rules that look like no credential
        // go. With it off, the agreed copy's rules are carried as they are, so a machine with it
        // on keeps its rules and nothing goes back and forth.
        if !profile {
            if let Some(o) = v.as_object_mut() {
                // The agreed copy's rules (already in shared form: home paths marked).
                let agreed = self
                    .state
                    .files
                    .get(bundle)
                    .filter(|a| !a.deleted)
                    .and_then(|a| a.base.as_deref())
                    .and_then(|b| {
                        serde_json::from_str::<Value>(&b.replace(HOME_MARK, &self.home)).ok()
                    })
                    .and_then(|mut a| a.get_mut("permissions").map(Value::take));
                if self.ctx.cfg.repo_permissions {
                    if let Some(p) = o.get_mut("permissions") {
                        shareable_permissions(p);
                    }
                    // Until this machine's rules first joined the fleet's, they add to them
                    // (a second machine turning it on never replaces the first's rules).
                    if !self.state.permissions_joined.contains(bundle) {
                        if let Some(a) = agreed {
                            let mine = o.shift_remove("permissions");
                            let mut all = a;
                            if let Some(m) = mine {
                                union_rules(&mut all, &m);
                            }
                            o.insert("permissions".into(), all);
                        }
                    }
                } else {
                    o.shift_remove("permissions");
                    if let Some(p) = agreed {
                        o.insert("permissions".into(), p);
                    }
                }
            }
        }
        if profile {
            if let Some(sl) = v.get_mut("statusLine") {
                portable_statusline(sl, &self.ctx.profile);
            }
        } else if v
            .get("statusLine")
            .is_some_and(crate::claude_code::statusline::is_project_wrapper)
        {
            // A repo's pooltime status line names this machine's pooltime and is put there by
            // each machine itself: it never leaves. The agreed copy's own line (never ours)
            // stands in, so a line of the owner's elsewhere isn't taken for deleted.
            remove_key(&mut v, "statusLine");
            let agreed = self
                .state
                .files
                .get(bundle)
                .filter(|a| !a.deleted)
                .and_then(|a| a.base.as_deref())
                .and_then(|b| serde_json::from_str::<Value>(&b.replace(HOME_MARK, &self.home)).ok())
                .and_then(|a| a.get("statusLine").cloned());
            if let Some(sl) = agreed {
                set_key(&mut v, "statusLine", sl);
            }
        }
        let out = serde_json::to_string_pretty(&v)? + "\n";
        Ok(mark_home(&out, &self.home).into_bytes())
    }

    /// A shared settings copy as this machine keeps it: home paths filled in, this machine's
    /// own keys (from `current`) put back, the `statusLine` pointed at this machine's pooltime.
    fn settings_to_local(
        &self,
        shared: &str,
        current: Option<&str>,
        profile: bool,
        joined: bool,
    ) -> Result<String> {
        let repo_permissions = self.ctx.cfg.repo_permissions;
        let text = shared.replace(HOME_MARK, &self.home);
        let mut v: Value = serde_json::from_str(&text).context("shared copy is not valid JSON")?;
        let cur = current.and_then(|c| serde_json::from_str::<Value>(c).ok());
        for key in self.local_keys() {
            remove_key(&mut v, &key);
            if let Some(x) = cur.as_ref().and_then(|c| get_key(c, &key)) {
                set_key(&mut v, &key, x.clone());
            }
        }
        rules::restore_secret_env(&mut v, cur.as_ref());
        if !profile {
            // This machine's pooltime status line stays while the fleet's copy has none.
            let is_ours = crate::claude_code::statusline::is_project_wrapper;
            if v.get("statusLine").is_some_and(is_ours) {
                remove_key(&mut v, "statusLine");
            }
            if v.get("statusLine").is_none() {
                if let Some(own) = cur
                    .as_ref()
                    .and_then(|c| c.get("statusLine"))
                    .filter(|s| is_ours(s))
                {
                    set_key(&mut v, "statusLine", own.clone());
                }
            }
            let mine = cur.as_ref().and_then(|c| c.get("permissions"));
            match (repo_permissions, v.get_mut("permissions"), mine) {
                // The shared rules, and this machine's own that never left it; before its rules
                // first joined the fleet's, all of its own.
                (true, Some(theirs), Some(mine)) if !joined => union_rules(theirs, mine),
                (true, Some(theirs), Some(mine)) => keep_local_rules(theirs, mine),
                (true, Some(_), None) => {}
                // A shared copy without rules has no opinion about them.
                _ => {
                    remove_key(&mut v, "permissions");
                    if let Some(x) = mine {
                        set_key(&mut v, "permissions", x.clone());
                    }
                }
            }
        }
        if profile {
            let shared_sl = v
                .get("statusLine")
                .and_then(|s| s.get("command"))
                .and_then(Value::as_str)
                .is_some_and(|c| c.contains(BIN_MARK));
            if shared_sl {
                match &self.ctx.pooltime_bin {
                    Some(bin) => {
                        let sl = v.get_mut("statusLine").expect("checked");
                        local_statusline(sl, bin);
                    }
                    // No pooltime here: keep this machine's own status line (or none).
                    None => match cur.as_ref().and_then(|c| c.get("statusLine")) {
                        Some(own) => set_key(&mut v, "statusLine", own.clone()),
                        None => remove_key(&mut v, "statusLine"),
                    },
                }
            }
        }
        Ok(serde_json::to_string_pretty(&v)? + "\n")
    }

    /// Take the server's changes since the last pass, applying each where this machine didn't
    /// change the file, and return what to push.
    pub fn reconcile(&mut self, local: &Bundle, idx: SyncIndex) -> Vec<SyncChange> {
        let mut push = Vec::new();
        let mut handled = HashSet::new();
        let mut retry_from: Option<u64> = None;
        // A seed's copies win only at its first contact, never again.
        let force_seed = self.ctx.cfg.seed && !self.state.seeded;
        self.confirmed = self.confirm_file().exists();
        self.rescan = false;
        self.status.conflicts.clear();
        self.status.synced = 0;
        // Memory folders whose index met the fleet's in this pass, and those where it couldn't.
        let (mut met, mut unmet) = (BTreeSet::new(), BTreeSet::new());
        // Where there was none: a session that saw none may still write its own before the next pass.
        let mut put = BTreeSet::new();
        for rf in idx.files {
            let Some(place) = self.place(&rf.path) else {
                handled.insert(rf.path.clone());
                continue;
            };
            // A repo's local-scope state while `.claude.json` can't be read (not JSON): never
            // written, asked for again.
            if matches!(place, Place::ProjectMcp { .. }) && self.unread.contains(&rf.path) {
                handled.insert(rf.path.clone());
                retry_from = Some(retry_from.map_or(rf.seq, |s| s.min(rf.seq)));
                continue;
            }
            let loc = local.get(&rf.path);
            // Unless it came back as it was: then the fleet's newer copy replaces it as ever.
            let as_it_was =
                loc.is_some() && !self.changed_here(loc, self.state.files.get(&rf.path));
            let back = index_of(&rf.path)
                .filter(|k| self.back.contains_key(*k))
                .filter(|_| !rf.deleted && !as_it_was && !same(loc, &rf))
                .filter(|_| loc.is_some() || !self.confirmed);
            if let Some(key) = back {
                handled.insert(rf.path.clone());
                match self.meet_index(&place, &rf, loc) {
                    Ok(Some(c)) => {
                        match loc {
                            Some(_) => met.insert(key.to_owned()),
                            None => put.insert(key.to_owned()),
                        };
                        self.record_remote(&rf);
                        push.extend(c);
                        self.status.synced += 1;
                    }
                    r => {
                        unmet.insert(key.to_owned());
                        if let Err(e) = r {
                            self.status
                                .problems
                                .push(format!("{}: {e:#}", shown_path(&rf.path)));
                        }
                    }
                }
                continue;
            }
            if same(loc, &rf) {
                handled.insert(rf.path.clone());
                self.record(&rf.path, rf.seq, loc, rf.deleted);
                self.failures.remove(&rf.path);
                continue;
            }
            let agreed = self.state.files.get(&rf.path).cloned();
            let here = self.changed_here(loc, agreed.as_ref());
            // Unchanged on the server since both agreed (a full pass lists every file): only
            // this machine changed it, so it is pushed (or its deletion spread) below. And a copy kept
            // from before it joined stays for as long as the deletion is the one it was kept over.
            if agreed
                .as_ref()
                .is_some_and(|a| a.seq == rf.seq && (here || a.kept))
            {
                continue;
            }
            handled.insert(rf.path.clone());
            if !here {
                if let (Some(l), true) = (loc, agreed.as_ref().is_some_and(|a| a.kept)) {
                    // A copy this machine kept from before it joined: backed up before it goes.
                    if let Err(e) = self.back_up(&place, &rf.path, l) {
                        self.status
                            .problems
                            .push(format!("{}: {e:#}", shown_path(&rf.path)));
                        continue;
                    }
                }
                let r = self.apply(&place, &rf, loc);
                self.applied(&rf, r, &mut retry_from);
                continue;
            }
            let Some(loc) = loc else {
                // Deleted here, changed there: the change comes back.
                let r = self.apply(&place, &rf, None);
                self.applied(&rf, r, &mut retry_from);
                continue;
            };
            match agreed {
                // Deleted on the server before this machine ever agreed on it: a file never
                // agreed on is never deleted here, nor brought back until it is edited here.
                None if rf.deleted => {
                    self.state.files.insert(
                        rf.path.clone(),
                        Agreed {
                            seq: rf.seq,
                            sha256: loc.sha256.clone(),
                            deleted: true,
                            exec: loc.exec,
                            base: None,
                            kept: true,
                        },
                    );
                }
                // MCP servers at first contact (a seed's too): every server either side has, so
                // nothing this machine has is dropped; the union goes back to the server.
                // Default colours too: every folder either side has, the server's colour where
                // both name one.
                None if matches!(place, Place::Mcp | Place::ProjectMcp { .. } | Place::Colors)
                    && !rf.deleted =>
                {
                    let theirs = rules::decode(&rf.body).unwrap_or_default();
                    let union = match place {
                        Place::Mcp => rules::union_servers(&theirs, &loc.body, false, None),
                        Place::Colors => self.union_colors(&theirs, &loc.body),
                        _ => project::union_project(&theirs, &loc.body),
                    };
                    match union {
                        Some(u) if u != theirs => {
                            let file = SyncFile {
                                path: rf.path.clone(),
                                seq: rf.seq,
                                sha256: rules::sha256_hex(&u),
                                body: rules::encode(&u),
                                ..Default::default()
                            };
                            match self.apply(&place, &file, Some(loc)) {
                                Ok(true) => {
                                    self.record_remote(&rf);
                                    let mut l = loc.clone();
                                    l.sha256 = file.sha256.clone();
                                    l.body = u;
                                    l.edited_ms = crate::util::now_ms();
                                    push.push(change(&rf.path, &l, rf.seq, false));
                                    self.status.synced += 1;
                                }
                                Ok(false) => self.hold(&rf.path, rf.seq, None, &mut retry_from),
                                Err(e) => self.hold(&rf.path, rf.seq, Some(e), &mut retry_from),
                            }
                        }
                        _ => {
                            let r = self.apply(&place, &rf, Some(loc));
                            self.applied(&rf, r, &mut retry_from);
                        }
                    }
                }
                None if force_seed => push.push(change(&rf.path, loc, rf.seq, true)),
                None => {
                    // First contact: the server's copy wins; ours is backed up here.
                    if let Err(e) = self.back_up(&place, &rf.path, loc) {
                        self.status
                            .problems
                            .push(format!("{}: {e:#}", shown_path(&rf.path)));
                        continue;
                    }
                    let r = self.apply(&place, &rf, Some(loc));
                    self.applied(&rf, r, &mut retry_from);
                }
                Some(a) => {
                    let merged = (place.json() && !rf.deleted)
                        .then(|| {
                            let base = a.base.as_deref()?;
                            let theirs = String::from_utf8(rules::decode(&rf.body).ok()?).ok()?;
                            let mine = std::str::from_utf8(&loc.body).ok()?;
                            merge3(base, mine, &theirs, true)
                        })
                        .flatten();
                    match merged {
                        Some(m) => {
                            // Both changed different keys: write the merge here, push it as
                            // made from the server's copy.
                            let file = SyncFile {
                                path: rf.path.clone(),
                                seq: rf.seq,
                                sha256: rules::sha256_hex(m.as_bytes()),
                                body: rules::encode(m.as_bytes()),
                                exec: rf.exec,
                                ..Default::default()
                            };
                            match self.apply(&place, &file, Some(loc)) {
                                Ok(true) => {
                                    let mut l = loc.clone();
                                    l.body = m.into_bytes();
                                    l.sha256 = file.sha256.clone();
                                    l.edited_ms = crate::util::now_ms();
                                    push.push(change(&rf.path, &l, rf.seq, false));
                                    self.status.synced += 1;
                                    self.failures.remove(&rf.path);
                                }
                                Ok(false) => self.hold(&rf.path, rf.seq, None, &mut retry_from),
                                Err(e) => self.hold(&rf.path, rf.seq, Some(e), &mut retry_from),
                            }
                        }
                        // Pushed against the copy we had: the server keeps the newer edit and the
                        // other as a conflict copy.
                        None => push.push(change(&rf.path, loc, a.seq, false)),
                    }
                }
            }
        }
        // A file that couldn't be applied yet is asked for again next pass.
        self.state.seq = match retry_from {
            Some(s) => s.saturating_sub(1),
            None => idx.seq.max(self.state.seq),
        };
        // This machine's own changes.
        for (path, loc) in local {
            if handled.contains(path) || matches!(self.place(path), None | Some(Place::Cache(_))) {
                continue;
            }
            if self.held_index(path) {
                continue;
            }
            let agreed = self.state.files.get(path);
            if self.changed_here(Some(loc), agreed) {
                let base = agreed.map_or(0, |a| a.seq);
                push.push(change(path, loc, base, false));
            }
        }
        push.extend(self.deletions(local, &handled));
        for (key, b) in &mut self.back {
            if put.contains(key) {
                continue;
            }
            let whole = matches!(b.root, Root::Ok | Root::Empty);
            if whole && !unmet.contains(key) && (b.due() || met.contains(key)) {
                self.state.memory_at.insert(key.clone(), b.dir.clone());
            } else {
                b.tries = (b.tries + 1).min(MAX_APPLY_TRIES);
                // For as long as it is held back.
                if !b.due() && whole {
                    self.status.problems.push(format!(
                        "{} couldn't be brought up to date on {} in {MAX_APPLY_TRIES} tries; skipped until it changes again",
                        shown_path(&index_path(key)),
                        self.ctx.machine
                    ));
                }
            }
        }
        // Last look at every outgoing copy: one that holds a credential, or settings or MCP
        // servers that lost most of their keys, stays here.
        let mut problems = Vec::new();
        let scripts = self.script_files();
        let machine = &self.ctx.machine;
        push.retain(|c| {
            if c.deleted {
                return true;
            }
            let body = rules::decode(&c.body).unwrap_or_default();
            if let Some(kind) = rules::text_has_secret(&String::from_utf8_lossy(&body)) {
                // A script the status line or a hook runs: the machines screen says what breaks.
                let script = c
                    .path
                    .strip_prefix("config/")
                    .is_some_and(|r| scripts.contains(r));
                if script {
                    problems.push(format!(
                        "{}, which a hook or the status line runs, isn't sent from {machine} to the other machines: it seems to hold {kind} · take that out of the file to send it",
                        shown_path(&c.path)
                    ));
                    return false;
                }
                problems.push(format!(
                    "{} isn't sent from {machine} to the other machines: it seems to hold {kind} · take that out of the file to send it",
                    shown_path(&c.path)
                ));
                return false;
            }
            if !self.confirmed && self.shrinks(&c.path, &body) {
                problems.push(format!(
                    "{} lost most of its entries on {machine}; the other machines keep theirs · if you meant it: {}",
                    shown_path(&c.path),
                    self.confirm_command()
                ));
                return false;
            }
            true
        });
        self.status.problems.extend(problems);
        push
    }

    /// Whether `path` is the index of a memory folder that is back, and the fleet has one that it hasn't
    /// met, or could not: it never goes out as an edit of that.
    fn held_index(&self, path: &str) -> bool {
        let agreed = self.state.files.get(path).is_some_and(|a| !a.deleted);
        let back = index_of(path).and_then(|k| self.back.get(k));
        back.is_some_and(|b| agreed || !b.due())
    }

    /// The index of a memory folder that was gone is a new session's own short one: it gets the
    /// fleet's lines back, its own below them, and never replaces them. `Some`: written here, with
    /// what to push (nothing when the fleet has every line); `None`: the file changed meanwhile.
    fn meet_index(
        &self,
        place: &Place,
        rf: &SyncFile,
        loc: Option<&Local>,
    ) -> Result<Option<Option<SyncChange>>> {
        let Some(loc) = loc else {
            return Ok(self.apply(place, rf, None)?.then_some(None));
        };
        let theirs = rules::decode(&rf.body).context("body is not base64")?;
        let (all, added) = project::add_lines(
            &String::from_utf8_lossy(&theirs),
            &String::from_utf8_lossy(&loc.body),
        );
        if added == 0 {
            return Ok(self.apply(place, rf, Some(loc))?.then_some(None));
        }
        let file = SyncFile {
            path: rf.path.clone(),
            seq: rf.seq,
            sha256: rules::sha256_hex(all.as_bytes()),
            body: rules::encode(all.as_bytes()),
            exec: rf.exec,
            ..Default::default()
        };
        if !self.apply(place, &file, Some(loc))? {
            return Ok(None);
        }
        let mut l = loc.clone();
        l.sha256 = file.sha256;
        l.body = all.into_bytes();
        l.exec = rf.exec;
        l.edited_ms = crate::util::now_ms();
        Ok(Some(Some(change(&rf.path, &l, rf.seq, false))))
    }

    /// Deletions to spread: files this machine agreed on that are gone here. None under a
    /// folder that is missing or couldn't be read, and only with a confirmation when there are
    /// many, a big part of one folder, or all of it. A note moved within its memory folder is no
    /// deletion ([`Engine::moved`]).
    fn deletions(&mut self, local: &Bundle, handled: &HashSet<String>) -> Vec<SyncChange> {
        let mut dels: Vec<(String, u64, String)> = Vec::new();
        let mut gone: BTreeMap<String, Vec<(String, u64)>> = BTreeMap::new();
        for (p, a) in &self.state.files {
            if a.deleted || local.contains_key(p) || handled.contains(p) || self.unread.contains(p)
            {
                continue;
            }
            if !self.place(p).is_some_and(|pl| pl.deletable()) {
                continue;
            }
            if self.held_index(p) && !self.confirmed {
                continue;
            }
            gone.entry(root_of(p)).or_default().push((p.clone(), a.seq));
        }
        // A folder of the config dir that is gone while the config dir is there reads as
        // emptied: its files come back from the server unless the deletion is confirmed.
        let config_ok = self.roots.get("config") == Some(&Root::Ok);
        let mut fresh = Vec::new();
        for (root, files) in gone {
            let now = match self.roots.get(&root).copied() {
                Some(Root::Missing) if config_ok && root.starts_with("config/") => {
                    Some(Root::Empty)
                }
                r => r,
            };
            let was_missing = self.prev_roots.get(&root) == Some(&Root::Missing)
                || root
                    .strip_prefix("memory/")
                    .and_then(|k| self.back.get(k))
                    .is_some_and(Back::due);
            match now {
                // A folder that was missing in the last collect (a wiped and recreated config
                // dir): its files are new here again, and the server's copies come back. Never
                // tombstones, unless the deletion is confirmed.
                Some(Root::Ok | Root::Empty) if was_missing && !self.confirmed => {
                    fresh.extend(files.into_iter().map(|(p, _)| p));
                }
                Some(Root::Ok | Root::Empty) => {
                    dels.extend(files.into_iter().map(|(p, s)| (p, s, root.clone())))
                }
                // Nothing to do about a missing folder, and why one couldn't be read is said
                // where it was walked.
                _ => {}
            }
        }
        if !fresh.is_empty() {
            for p in &fresh {
                self.state.files.remove(p);
            }
            // Asked for again in full next pass, where they apply as at first contact.
            self.rescan = true;
        }
        let mut out = Vec::new();
        if !self.confirmed {
            (out, dels) = self.moved(local, dels);
        }
        let mut per_root: BTreeMap<&str, usize> = BTreeMap::new();
        for (_, _, r) in &dels {
            *per_root.entry(r.as_str()).or_default() += 1;
        }
        let mut over = HashSet::new();
        let mut emptied = HashSet::new();
        for (r, n) in &per_root {
            let had = self
                .state
                .files
                .iter()
                .filter(|(p, a)| !a.deleted && root_of(p) == *r)
                .count()
                - out.iter().filter(|(_, _, m)| m == r).count();
            if *n > MAX_DELETES || (*n > 1 && n * 4 > had) {
                over.insert(guard_of(r).to_owned());
            }
            if *n == had {
                emptied.insert((*r).to_owned());
            }
        }
        // A profile that lost much may have been wiped, its memory with it: a folder that lost
        // its only file waits as long as the profile's own do.
        let wiped = over.contains("config");
        let (mut held, mut spread): (Vec<_>, Vec<_>) = dels.into_iter().partition(|(_, _, r)| {
            !self.confirmed && (over.contains(guard_of(r)) || (wiped && emptied.contains(r)))
        });
        if spread.len() > MAX_DELETES && !self.confirmed {
            held.append(&mut spread);
        }
        if !held.is_empty() {
            let folders: BTreeSet<&str> = held.iter().map(|(_, _, r)| r.as_str()).collect();
            let folders: Vec<String> = folders.into_iter().map(shown_path).collect();
            let files = match held.len() {
                1 => "1 file".to_owned(),
                n => format!("{n} files"),
            };
            self.status.problems.push(format!(
                "{files} deleted on {} are still on the other machines ({}) · if you meant to delete them everywhere: {}",
                self.ctx.machine,
                folders.join(", "),
                self.confirm_command()
            ));
        }
        out.append(&mut spread);
        out.into_iter()
            .map(|(path, base, _)| SyncChange {
                path,
                base_seq: base,
                deleted: true,
                edited_ms: crate::util::now_ms(),
                ..Default::default()
            })
            .collect()
    }

    /// The deletions among `dels` that are one half of a move within a memory folder (a note put
    /// into `archive/`), and the other deletions. A note moved when the folder has a file with
    /// just its content for each one gone: none is lost. Only once the server has those copies;
    /// until then such a note is in neither list and waits for the next pass. Memory only, where
    /// every file stands alone: a skill's `LICENSE` is in many skills, and going by it would take
    /// half of a deleted skill off the other machines.
    #[allow(clippy::type_complexity)]
    fn moved(
        &self,
        local: &Bundle,
        dels: Vec<(String, u64, String)>,
    ) -> (Vec<(String, u64, String)>, Vec<(String, u64, String)>) {
        if !dels.iter().any(|(_, _, r)| r.starts_with("memory/")) {
            return (Vec::new(), dels);
        }
        // By folder and content: how many are gone, how many are here, how many of those the
        // server has.
        let mut count: HashMap<(String, &str), (usize, usize, usize)> = HashMap::new();
        for (p, _, r) in &dels {
            let sha = self.state.files[p].sha256.as_str();
            count.entry((r.clone(), sha)).or_default().0 += 1;
        }
        for (p, l) in local {
            if let Some(c) = count.get_mut(&(root_of(p), l.sha256.as_str())) {
                let agreed = self.state.files.get(p);
                // One where another was deleted before (a note back out of `archive/`) goes to
                // the server; a kept one never does.
                c.1 += usize::from(!agreed.is_some_and(|a| a.kept));
                c.2 += usize::from(agreed.is_some_and(|a| !a.deleted && a.sha256 == l.sha256));
            }
        }
        let (mut moved, mut rest) = (Vec::new(), Vec::new());
        for d in dels {
            let sha = self.state.files[&d.0].sha256.as_str();
            let (gone, here, shared) = count[&(d.2.clone(), sha)];
            if !d.2.starts_with("memory/") || gone > here {
                rest.push(d);
            } else if gone <= shared {
                moved.push(d);
            }
        }
        (moved, rest)
    }

    /// What lets the next pass spread what it held back, from any machine.
    fn confirm_command(&self) -> String {
        format!(
            "pooltime ssh {} -- pooltime agent share --confirm-deletes",
            self.ctx.machine
        )
    }

    /// Whether `body` (a JSON place's new shared copy) keeps under half the top-level keys of
    /// the agreed one: settings with 4 keys or more, MCP servers with 2 or more.
    fn shrinks(&self, path: &str, body: &[u8]) -> bool {
        if !self.place(path).is_some_and(|p| p.json()) {
            return false;
        }
        let Some(base) = self.state.files.get(path).and_then(|a| a.base.as_deref()) else {
            return false;
        };
        let project = matches!(self.place(path), Some(Place::ProjectMcp { .. }));
        let count = |v: Option<Value>| {
            v.and_then(|v| {
                let v = if project {
                    v.get("mcpServers")?.clone()
                } else {
                    v
                };
                v.as_object().map(Map::len)
            })
            .unwrap_or(0)
        };
        let before = count(serde_json::from_str(base).ok());
        let after = count(serde_json::from_slice(body).ok());
        let least = if path == MCP || project { 2 } else { 4 };
        before >= least && after * 2 < before
    }

    /// The outcome of applying a server change: recorded, or held for a later pass (at most
    /// [`MAX_APPLY_TRIES`] times).
    fn applied(&mut self, rf: &SyncFile, r: Result<bool>, retry_from: &mut Option<u64>) {
        match r {
            Ok(true) => {
                self.record_remote(rf);
                self.status.synced += 1;
                self.failures.remove(&rf.path);
            }
            Ok(false) => self.hold(&rf.path, rf.seq, None, retry_from),
            Err(e) => self.hold(&rf.path, rf.seq, Some(e), retry_from),
        }
    }

    fn hold(
        &mut self,
        path: &str,
        seq: u64,
        err: Option<anyhow::Error>,
        retry_from: &mut Option<u64>,
    ) {
        // Skipped for a command that holds the lock on agent.toml: asked for again next pass, and no try used up,
        // however long it takes (giving up would leave this machine with colours it never agreed on).
        if err.is_none()
            && self
                .lock_busy
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            *retry_from = Some(retry_from.map_or(seq, |s| s.min(seq)));
            return;
        }
        if let Some(e) = err {
            self.status
                .problems
                .push(format!("{}: {e:#}", shown_path(path)));
        }
        let n = self.failures.entry(path.to_owned()).or_default();
        *n += 1;
        if *n >= MAX_APPLY_TRIES {
            self.failures.remove(path);
            self.status.problems.push(format!(
                "{} couldn't be brought up to date on {} in {MAX_APPLY_TRIES} tries; skipped until it changes again",
                shown_path(path),
                self.ctx.machine
            ));
        } else {
            *retry_from = Some(retry_from.map_or(seq, |s| s.min(seq)));
        }
    }

    /// Record what the server made of a push; a lost change takes the server's copy.
    pub fn settle(&mut self, local: &Bundle, pushed: &[SyncChange], outcomes: Vec<SyncOutcome>) {
        let by_path: HashMap<&str, &SyncChange> =
            pushed.iter().map(|c| (c.path.as_str(), c)).collect();
        for o in outcomes {
            match o {
                SyncOutcome::Accepted { path, seq } => self.record_pushed(&path, seq, &by_path),
                SyncOutcome::Won {
                    path,
                    seq,
                    conflict,
                } => {
                    self.status.conflicts.push(format!(
                        "{path} (other copy kept on the server: {conflict})"
                    ));
                    self.record_pushed(&path, seq, &by_path);
                }
                SyncOutcome::Lost {
                    path,
                    conflict,
                    current,
                } => {
                    self.status
                        .conflicts
                        .push(format!("{path} (this copy kept on the server: {conflict})"));
                    let Some(place) = self.place(&path) else {
                        continue;
                    };
                    match self.apply(&place, &current, local.get(&path)) {
                        Ok(true) => self.record_remote(&current),
                        Ok(false) => {}
                        Err(e) => self
                            .status
                            .problems
                            .push(format!("{}: {e:#}", shown_path(&path))),
                    }
                }
                SyncOutcome::Merged { path, current } => {
                    let Some(place) = self.place(&path) else {
                        continue;
                    };
                    match self.apply(&place, &current, local.get(&path)) {
                        Ok(true) => self.record_remote(&current),
                        Ok(false) => {}
                        Err(e) => self
                            .status
                            .problems
                            .push(format!("{}: {e:#}", shown_path(&path))),
                    }
                }
                SyncOutcome::Refused { path, reason } => {
                    self.status
                        .problems
                        .push(format!("{}: {reason}", shown_path(&path)));
                }
            }
        }
        self.status.synced += pushed.len() as u32;
    }

    /// Save the state and finish the status of a pass.
    pub fn finish(&mut self, online: bool, error: Option<String>) {
        // A person knows a file by `~`, and the home folder is the machine's own business.
        let home = format!("{}/", self.ctx.home.display());
        for p in &mut self.status.problems {
            *p = p.replace(&home, "~/");
        }
        self.status.online = online;
        self.status.error = error;
        if online {
            self.state.seeded = true;
            if self.confirmed {
                // A confirmation is for one pass.
                let _ = std::fs::remove_file(self.confirm_file());
                self.confirmed = false;
            }
        }
        self.status.files = self.state.files.values().filter(|a| !a.deleted).count() as u32;
        if let Err(e) = self.save() {
            self.status
                .problems
                .push(format!("saving sync state: {e:#}"));
        }
    }

    fn save(&self) -> Result<()> {
        crate::fsutil::create_private_dir(&self.ctx.state_dir)?;
        atomic_write(&self.state_file, &serde_json::to_vec(&self.state)?, 0o600)?;
        Ok(())
    }

    fn changed_here(&self, loc: Option<&Local>, agreed: Option<&Agreed>) -> bool {
        match (loc, agreed) {
            (Some(l), Some(a)) if a.kept => l.sha256 != a.sha256 || l.exec != a.exec,
            (Some(l), Some(a)) => a.deleted || l.sha256 != a.sha256 || l.exec != a.exec,
            (None, Some(a)) => !a.deleted,
            (Some(_), None) => true,
            (None, None) => false,
        }
    }

    fn record(&mut self, path: &str, seq: u64, loc: Option<&Local>, deleted: bool) {
        let base = self
            .place(path)
            .filter(Place::json)
            .and(loc)
            .and_then(|l| String::from_utf8(l.body.clone()).ok());
        self.state.files.insert(
            path.to_owned(),
            Agreed {
                seq,
                sha256: loc.map(|l| l.sha256.clone()).unwrap_or_default(),
                deleted,
                exec: loc.is_some_and(|l| l.exec),
                base,
                kept: false,
            },
        );
    }

    fn record_remote(&mut self, rf: &SyncFile) {
        let body = rules::decode(&rf.body).unwrap_or_default();
        let base = self
            .place(&rf.path)
            .filter(Place::json)
            .filter(|_| !rf.deleted)
            .and_then(|_| String::from_utf8(body).ok());
        self.state.files.insert(
            rf.path.clone(),
            Agreed {
                seq: rf.seq,
                sha256: rf.sha256.clone(),
                deleted: rf.deleted,
                exec: rf.exec,
                base,
                kept: false,
            },
        );
    }

    fn record_pushed(&mut self, path: &str, seq: u64, by_path: &HashMap<&str, &SyncChange>) {
        let Some(c) = by_path.get(path) else {
            return;
        };
        let body = rules::decode(&c.body).unwrap_or_default();
        let base = self
            .place(path)
            .filter(Place::json)
            .filter(|_| !c.deleted)
            .and_then(|_| String::from_utf8(body).ok());
        self.state.files.insert(
            path.to_owned(),
            Agreed {
                seq,
                sha256: c.sha256.clone(),
                deleted: c.deleted,
                exec: c.exec,
                base,
                kept: false,
            },
        );
    }

    /// The union of two shared colour sets (`theirs` wins where both name a folder), shared
    /// form; `None` when either can't be read.
    fn union_colors(&self, theirs: &[u8], mine: &[u8]) -> Option<Vec<u8>> {
        let mut all = super::colors::from_shared(mine, &self.home).ok()?;
        all.extend(super::colors::from_shared(theirs, &self.home).ok()?);
        Some(super::colors::to_shared(&all, &self.home))
    }

    /// Keep this machine's copy before the server's replaces it on first contact: the file's
    /// shared form, or for MCP servers this machine's own `mcpServers` as they are (0600, in the
    /// private fleet dir).
    fn back_up(&self, place: &Place, path: &str, loc: &Local) -> Result<()> {
        if matches!(place, Place::OwnMarkets | Place::Cache(_)) {
            return Ok(());
        }
        if let Place::Mcp = place {
            let raw = crate::claude_code::read_top_key(&self.ctx.claude_json, "mcpServers")
                .unwrap_or(Value::Null);
            return save_mcp_backup(&self.ctx.state_dir, &raw);
        }
        save_backup(&self.ctx.state_dir, path, &loc.body)
    }

    /// Write (or delete) the server's copy here, unless the file changed since it was read
    /// (`loc`): false when skipped, so a later pass takes it.
    fn apply(&self, place: &Place, rf: &SyncFile, loc: Option<&Local>) -> Result<bool> {
        self.lock_busy
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let expect = loc.and_then(|l| l.raw_sha.clone());
        let body = if rf.deleted {
            None
        } else {
            Some(rules::decode(&rf.body).context("body is not base64")?)
        };
        match place {
            Place::OwnMarkets => Ok(true),
            Place::Cache(file) => {
                match body {
                    Some(b) => {
                        if let Some(p) = file.parent() {
                            crate::fsutil::create_private_dir(p)?;
                        }
                        atomic_write(file, &b, 0o600)?;
                    }
                    None => {
                        let _ = std::fs::remove_file(file);
                    }
                }
                Ok(true)
            }
            Place::File(file) | Place::Memory { file, .. } => {
                let Some(b) = body else {
                    // A deletion: only of the copy we read.
                    let now = read_opt(file)?;
                    if now.as_deref().map(rules::sha256_hex) != expect {
                        return Ok(false);
                    }
                    if now.is_some() {
                        std::fs::remove_file(file)
                            .with_context(|| format!("deleting {}", file.display()))?;
                    }
                    return Ok(true);
                };
                let text = match (String::from_utf8(b), place) {
                    (Ok(t), Place::Memory { root, .. }) => {
                        project::unmark_repo(&t, root, &self.home, true).into_bytes()
                    }
                    (Ok(t), _) => t.replace(HOME_MARK, &self.home).into_bytes(),
                    (Err(e), _) => e.into_bytes(),
                };
                if let Some(p) = file.parent() {
                    std::fs::create_dir_all(p)?;
                }
                let ok = guarded_write(file, &expect, |_| Ok(Some(text.clone())))?;
                if ok {
                    set_exec(file, rf.exec)?;
                }
                Ok(ok)
            }
            Place::Settings {
                path,
                profile,
                bundle,
            } => {
                let Some(b) = body else {
                    // Settings files are never deleted by a sync.
                    return Ok(true);
                };
                let shared = String::from_utf8(b).context("not UTF-8")?;
                if let Some(p) = path.parent() {
                    std::fs::create_dir_all(p)?;
                }
                let joined = self.state.permissions_joined.contains(bundle);
                guarded_write(path, &expect, |cur| {
                    let cur = cur.map(std::str::from_utf8).transpose()?;
                    let new = self.settings_to_local(&shared, cur, *profile, joined)?;
                    // A repo's settings as they were, before synced rules change them (0600:
                    // they may hold a credential typed into a rule).
                    if let Some(c) = cur.filter(|_| !*profile) {
                        let perms = |t: &str| {
                            serde_json::from_str::<Value>(t)
                                .ok()
                                .and_then(|v| v.get("permissions").cloned())
                        };
                        if perms(c) != perms(&new) {
                            let mut v = Map::new();
                            v.insert(
                                bundle.clone(),
                                serde_json::from_str(c).unwrap_or(Value::String(c.to_owned())),
                            );
                            save_backup_value(
                                &self.ctx.state_dir,
                                "repo-settings",
                                &Value::Object(v),
                            )
                            .context("backing up the repo's settings; not changed")?;
                        }
                    }
                    Ok(Some(new.into_bytes()))
                })
            }
            Place::Mcp => {
                let shared: Map<String, Value> = match body {
                    Some(b) => {
                        let text = String::from_utf8(b)
                            .context("not UTF-8")?
                            .replace(HOME_MARK, &self.home);
                        serde_json::from_str(&text).context("shared MCP servers")?
                    }
                    None => Map::new(),
                };
                let expect_shared = loc.map(|l| l.sha256.clone());
                let home = self.home.clone();
                let mut skipped = false;
                // This machine's servers as they are, before a copy from the server changes
                // them: literal values and fields that never sync included. Once per apply.
                if let Some(raw) =
                    crate::claude_code::read_top_key(&self.ctx.claude_json, "mcpServers")
                {
                    let current = raw.as_object().cloned().unwrap_or_default();
                    if merge_servers(&current, &shared) != current {
                        save_mcp_backup(&self.ctx.state_dir, &raw)
                            .context("backing up mcpServers; not changed")?;
                    }
                }
                let outcome = crate::claude_code::patch_json_keys(
                    &self.ctx.claude_json,
                    0o600,
                    &["mcpServers"],
                    Busy::LATER,
                    |top| {
                        let current = top
                            .get("mcpServers")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        let now = self.mcp_shared(&current);
                        let now_sha = (!now.is_empty() || top.contains_key("mcpServers"))
                            .then(|| rules::sha256_hex(&servers_bytes(&now, &home)));
                        if now_sha != expect_shared && expect_shared.is_some() {
                            skipped = true;
                            return false;
                        }
                        let merged = merge_servers(&current, &shared);
                        if top.get("mcpServers") == Some(&Value::Object(merged.clone())) {
                            return false;
                        }
                        top.insert("mcpServers".into(), Value::Object(merged));
                        true
                    },
                )?;
                Ok(outcome != WriteOutcome::GaveUp && !skipped)
            }
            Place::ProjectMcp { key } => self.apply_project(key, body, loc),
            Place::Colors => {
                let Some(b) = body else {
                    // Never deleted by a sync: a machine keeps its own.
                    return Ok(true);
                };
                let colors = super::colors::from_shared(&b, &self.home)?;
                let file = self.file_of(place);
                // A command that changes agent.toml holds this: the agent never waits for it. Skipped, as for
                // a file that changed since it was read, and tried again at a later pass.
                let _held = match file.parent().filter(|_| file.exists()) {
                    Some(dir) => match super::config::AgentConfig::try_lock(dir)? {
                        Some(lock) => Some(lock),
                        None => {
                            self.lock_busy
                                .store(true, std::sync::atomic::Ordering::Relaxed);
                            return Ok(false);
                        }
                    },
                    None => None,
                };
                // Nothing here may stay readable by others: the file holds the machine's token.
                if file.exists() {
                    crate::fsutil::ensure_mode(&file, 0o600)?;
                }
                guarded_write(&file, &expect, |cur| {
                    // No agent.toml: not an agent's folder; nothing to write into.
                    let Some(cur) = cur else { return Ok(None) };
                    let text = std::str::from_utf8(cur).context("agent.toml is not UTF-8")?;
                    let mut cfg: super::config::AgentConfig = toml::from_str(text)
                        .map_err(|e| crate::config::unquoted(text, &e))
                        .context("agent.toml")?;
                    if cfg.colors == colors {
                        return Ok(None);
                    }
                    cfg.colors = colors.clone();
                    let out = toml::to_string_pretty(&cfg).context("serialize agent.toml")?;
                    Ok(Some(out.into_bytes()))
                })
            }
            Place::Trust { key } => {
                let trusted = body
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .is_some_and(|v| v["trusted"] == true);
                if let (true, Some(repo)) = (trusted, self.repo(key)) {
                    super::trust::grant(
                        &self.ctx.claude_json,
                        &self.ctx.state_dir,
                        &self.ctx.profile,
                        &[self.main_of(repo)],
                        Busy::LATER,
                    )?;
                }
                Ok(true)
            }
            Place::Prior => {
                let Some(b) = body else {
                    // Never deleted by a sync: a machine without one just keeps its own.
                    return Ok(true);
                };
                let text = String::from_utf8(b)
                    .context("not UTF-8")?
                    .replace(HOME_MARK, &self.home);
                let prior: Value = serde_json::from_str(&text).context("not valid JSON")?;
                let file = self.prior_file();
                let in_snapshot = Some(&file) == self.ctx.snapshot.as_ref();
                if !in_snapshot {
                    crate::fsutil::create_private_dir(&self.ctx.state_dir)?;
                }
                // With none read here, the file may still be there without one (a snapshot
                // with no prior): written as long as it still has none.
                let expect = match &expect {
                    Some(e) => Some(e.clone()),
                    None => read_opt(&file)?
                        .filter(|raw| matches!(self.prior_in(raw, &file), Ok(None)))
                        .map(|raw| rules::sha256_hex(&raw)),
                };
                guarded_write(&file, &expect, |cur| {
                    let out = if in_snapshot {
                        // Only the prior: everything else in the snapshot stays as it is.
                        let mut snap: Map<String, Value> =
                            serde_json::from_slice(cur.unwrap_or(b"{}"))
                                .context("the pooltime snapshot is not a JSON object")?;
                        snap.insert("statusline_prior".into(), prior.clone());
                        serde_json::to_vec_pretty(&snap)?
                    } else {
                        serde_json::to_vec_pretty(&prior)?
                    };
                    Ok(Some([out, b"\n".to_vec()].concat()))
                })
            }
        }
    }

    /// Write a repo's shared local-scope state into `projects[<main root>]` of `.claude.json`:
    /// the key Claude Code reads local scope at (the main checkout's git root, resolved), made
    /// if missing. No other entry is touched: a worktree's or subfolder's key is never read. Only
    /// `mcpServers` and `disabledMcpServers` change; this machine's local servers, literal values
    /// and disables of its local servers stay. Skipped when the entry changed since it was read
    /// (`loc`).
    fn apply_project(&self, key: &str, body: Option<Vec<u8>>, loc: Option<&Local>) -> Result<bool> {
        let Some(repo) = self.repo(key) else {
            return Ok(true);
        };
        let Some(b) = body else {
            // Never deleted by a sync, like the user-scope servers.
            return Ok(true);
        };
        let main = self.main_of(repo);
        let text = String::from_utf8(b).context("not UTF-8")?;
        let text = project::unmark_repo(&text, &main, &self.home, false);
        let shared: Value = serde_json::from_str(&text).context("shared local-scope state")?;
        let servers = shared["mcpServers"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let disabled = shared.get("disabledMcpServers").cloned();
        let name = main.to_string_lossy().into_owned();
        let expect = loc.map(|l| l.sha256.clone());
        // The entry as it is (fresh `projects`, or the reason it can't be read: then nothing is
        // written), kept (0600) before a change.
        let before = self.project_entry(&main)?;
        let wanted = |cur: Option<&Map<String, Value>>| {
            let cur_servers = cur
                .and_then(|e| e.get("mcpServers"))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let locals: Vec<&str> = cur_servers
                .iter()
                .filter(|(n, v)| local_entry(n, v))
                .map(|(n, _)| n.as_str())
                .collect();
            let d = project::merge_disabled(
                disabled.as_ref(),
                cur.and_then(|e| e.get("disabledMcpServers")),
                &locals,
            );
            (merge_servers(&cur_servers, &servers), d)
        };
        if let Some(e) = &before {
            let (m, d) = wanted(Some(e));
            let changes = e.get("mcpServers") != Some(&Value::Object(m))
                || (d.is_some() && e.get("disabledMcpServers") != d.as_ref());
            if changes {
                let kept: Map<String, Value> = project::PROJECT_KEYS
                    .iter()
                    .filter_map(|k| Some(((*k).to_owned(), e.get(*k)?.clone())))
                    .collect();
                let mut v = Map::new();
                v.insert(name.clone(), Value::Object(kept));
                save_backup_value(&self.ctx.state_dir, "mcp-project", &Value::Object(v))
                    .context("backing up local-scope MCP servers; not changed")?;
            }
        }
        let mut skipped = false;
        let mut foreign = false;
        let outcome = crate::claude_code::patch_json_keys(
            &self.ctx.claude_json,
            0o600,
            &["projects"],
            Busy::LATER,
            |top| {
                let projects = top
                    .entry("projects")
                    .or_insert_with(|| Value::Object(Map::new()));
                let Some(projects) = projects.as_object_mut() else {
                    foreign = true;
                    return false;
                };
                // The entry as read: anything else means it changed meanwhile.
                let read = project_key_in(projects, &main);
                let now_sha = read
                    .as_ref()
                    .and_then(|k| projects.get(k))
                    .and_then(Value::as_object);
                let now_sha = self
                    .project_body(key, &main, now_sha)
                    .map(|b| rules::sha256_hex(&b));
                if now_sha != expect {
                    skipped = true;
                    return false;
                }
                // Seeded from an entry under another spelling of the same folder, if that is
                // the one there was; written under the resolved path.
                let seed = read
                    .filter(|k| *k != name)
                    .and_then(|k| projects.get(&k).cloned());
                let entry = projects
                    .entry(name.clone())
                    .or_insert_with(|| seed.unwrap_or_else(|| Value::Object(Map::new())));
                let Some(entry) = entry.as_object_mut() else {
                    foreign = true;
                    return false;
                };
                let (m, d) = wanted(Some(&*entry));
                let mut changed = false;
                let m = Value::Object(m);
                if entry.get("mcpServers") != Some(&m) {
                    entry.insert("mcpServers".into(), m);
                    changed = true;
                }
                if let Some(d) = d {
                    if entry.get("disabledMcpServers") != Some(&d) {
                        entry.insert("disabledMcpServers".into(), d);
                        changed = true;
                    }
                }
                changed
            },
        )?;
        if foreign {
            anyhow::bail!(
                "{}: `projects` or its entry for the repo is not an object; not changed",
                self.ctx.claude_json.display()
            );
        }
        Ok(outcome != WriteOutcome::GaveUp && !skipped)
    }
}

/// The lists of permission rules (`allow`, `deny`, `ask`) of a repo's settings without the
/// rules the outgoing credential check flags: those stay on their machine.
fn shareable_permissions(p: &mut Value) {
    for list in ["allow", "deny", "ask"] {
        if let Some(a) = p.get_mut(list).and_then(Value::as_array_mut) {
            a.retain(|r| {
                !r.as_str()
                    .is_some_and(|t| rules::text_has_secret(t).is_some())
            });
        }
    }
}

/// Add to `into` (permissions) every rule of `from` it lacks, list by list.
fn union_rules(into: &mut Value, from: &Value) {
    let Some(o) = into.as_object_mut() else {
        return;
    };
    for list in ["allow", "deny", "ask"] {
        let Some(add) = from.get(list).and_then(Value::as_array) else {
            continue;
        };
        let a = o
            .entry(list.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Some(a) = a.as_array_mut() {
            for r in add {
                if !a.contains(r) {
                    a.push(r.clone());
                }
            }
        }
    }
}

/// Put back into `theirs` (shared permissions) the rules of `mine` that never leave this
/// machine (they look like they hold a credential).
fn keep_local_rules(theirs: &mut Value, mine: &Value) {
    for list in ["allow", "deny", "ask"] {
        let own: Vec<Value> = mine
            .get(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|r| {
                r.as_str()
                    .is_some_and(|t| rules::text_has_secret(t).is_some())
            })
            .cloned()
            .collect();
        if own.is_empty() {
            continue;
        }
        let Some(o) = theirs.as_object_mut() else {
            return;
        };
        let a = o
            .entry(list.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Some(a) = a.as_array_mut() {
            for r in own {
                if !a.contains(&r) {
                    a.push(r);
                }
            }
        }
    }
}

/// The key of `projects` that stands for `main` (a resolved folder): `main` itself, else a key
/// that is another spelling of it (a symlinked path), if any.
fn project_key_in(projects: &Map<String, Value>, main: &Path) -> Option<String> {
    let exact = main.to_string_lossy();
    if projects.contains_key(exact.as_ref()) {
        return Some(exact.into_owned());
    }
    let name = main.file_name()?;
    projects
        .keys()
        .filter(|k| Path::new(k).file_name() == Some(name))
        .find(|k| std::fs::canonicalize(k).is_ok_and(|c| c == main))
        .cloned()
}

/// The bundle path of a repo's local-scope state.
fn project_path(key: &str) -> String {
    format!("repos/{key}/{PROJECT_FILE}")
}

/// Where the status line prior is kept when the profile has no pooltime snapshot: in the fleet
/// dir, where the status line wrapper looks next.
pub fn prior_fallback(fleet_dir: &Path, profile: &str) -> PathBuf {
    fleet_dir.join(format!("statusline-prior-{profile}.json"))
}

/// MCP server backups kept, at most, and for how long.
const MCP_BACKUPS_KEEP: usize = 10;
const MCP_BACKUPS_FOR: Duration = Duration::from_secs(30 * 24 * 3600);

/// Keep this machine's raw `mcpServers` as `sync-backup/mcp/<ms>.json` (0600; it may hold
/// literal credentials, so only the last [`MCP_BACKUPS_KEEP`] within 30 days are kept).
fn save_mcp_backup(state_dir: &Path, raw: &Value) -> Result<()> {
    save_backup_value(state_dir, "mcp", raw)
}

/// Keep `raw` as `sync-backup/<sub>/<ms>.json` (0600): the last [`MCP_BACKUPS_KEEP`] within 30
/// days.
fn save_backup_value(state_dir: &Path, sub: &str, raw: &Value) -> Result<()> {
    let dir = state_dir.join("sync-backup").join(sub);
    crate::fsutil::create_private_dir(&dir)?;
    let now = crate::util::now_ms();
    let mut to = dir.join(format!("{now}.json"));
    let mut n = 1;
    while to.exists() {
        to = dir.join(format!("{now}-{n}.json"));
        n += 1;
    }
    atomic_write(&to, &serde_json::to_vec_pretty(raw)?, 0o600)?;
    // Oldest first by the time in the name; drop what is over the count or too old.
    let mut all: Vec<(u64, PathBuf)> = std::fs::read_dir(&dir)?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let ms = name.split(['.', '-']).next()?.parse::<u64>().ok()?;
            Some((ms, e.path()))
        })
        .collect();
    all.sort();
    let cutoff = now.saturating_sub(MCP_BACKUPS_FOR.as_millis() as u64);
    let over = all.len().saturating_sub(MCP_BACKUPS_KEEP);
    for (i, (ms, p)) in all.iter().enumerate() {
        if i < over || *ms < cutoff {
            let _ = std::fs::remove_file(p);
        }
    }
    Ok(())
}

/// Keep `body` as `sync-backup/<ms>/<path>` in the agent's private fleet dir (0600).
fn save_backup(state_dir: &Path, path: &str, body: &[u8]) -> Result<()> {
    let base = state_dir
        .join("sync-backup")
        .join(crate::util::now_ms().to_string());
    let mut to = base.join(path);
    // Two backups of one file in the same millisecond don't overwrite each other.
    let mut n = 1;
    while to.exists() {
        to = base.join(format!("{path}.{n}"));
        n += 1;
    }
    if let Some(p) = to.parent() {
        crate::fsutil::create_private_dir(p)?;
    }
    atomic_write(&to, body, 0o600)?;
    Ok(())
}

/// Write `path` via `f(current)` unless its bytes no longer hash to `expect` (`None`: the file
/// was absent when read). False when skipped.
fn guarded_write(
    path: &Path,
    expect: &Option<String>,
    mut f: impl FnMut(Option<&[u8]>) -> Result<Option<Vec<u8>>>,
) -> Result<bool> {
    let mut skipped = false;
    let outcome = guarded_patch(path, 0o600, 2, Busy::LATER, |current| {
        if current.map(rules::sha256_hex) != *expect {
            skipped = true;
            return Ok(Patch::Unchanged);
        }
        Ok(match f(current)? {
            Some(b) => Patch::Write(b),
            None => Patch::Unchanged,
        })
    })
    .with_context(|| format!("writing {}", path.display()))?;
    Ok(outcome != WriteOutcome::GaveUp && !skipped)
}

fn set_exec(file: &Path, exec: bool) -> Result<()> {
    let mut perm = std::fs::metadata(file)?.permissions();
    let mode = perm.mode();
    let want = if exec {
        mode | ((mode & 0o444) >> 2) | 0o100
    } else {
        mode & !0o111
    };
    if want != mode {
        perm.set_mode(want);
        std::fs::set_permissions(file, perm)?;
    }
    Ok(())
}

fn same(loc: Option<&Local>, rf: &SyncFile) -> bool {
    match loc {
        Some(l) => !rf.deleted && l.sha256 == rf.sha256 && l.exec == rf.exec,
        None => rf.deleted,
    }
}

fn change(path: &str, loc: &Local, base: u64, force: bool) -> SyncChange {
    SyncChange {
        path: path.to_owned(),
        base_seq: base,
        sha256: loc.sha256.clone(),
        edited_ms: loc.edited_ms,
        exec: loc.exec,
        deleted: false,
        body: rules::encode(&loc.body),
        force,
    }
}

fn read_opt(p: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

/// The folder a bundle path's deletion is judged by: `config` for a file at the top of the
/// config dir, `config/<dir>`, `memory/<repo>` or `repos/<repo>`.
fn root_of(path: &str) -> String {
    let parts: Vec<&str> = path.splitn(3, '/').collect();
    match parts.as_slice() {
        ["config", _] => "config".to_owned(),
        [top, second, _] => format!("{top}/{second}"),
        _ => path.to_owned(),
    }
}

/// The repo key of a memory index (`memory/<repo>/MEMORY.md`).
fn index_of(path: &str) -> Option<&str> {
    path.strip_prefix("memory/")?.strip_suffix("/MEMORY.md")
}

fn index_path(key: &str) -> String {
    format!("memory/{key}/MEMORY.md")
}

/// The folders whose deletions wait together, by one's [`root_of`]: the profile's own ones, since
/// a config dir wiped and made anew empties them all at once; any other folder on its own.
fn guard_of(root: &str) -> &str {
    match root.split_once('/') {
        Some(("config", _)) => "config",
        _ => root,
    }
}

/// A bundle path as a person knows it: `app memory`, `app memory notes.md`, `CLAUDE.md`,
/// `MCP servers`.
fn shown_path(path: &str) -> String {
    let (top, rest) = path.split_once('/').unwrap_or((path, ""));
    match top {
        "config" if rest.is_empty() => "the profile's own files".to_owned(),
        "config" => rest.to_owned(),
        "mcp" => "MCP servers".to_owned(),
        "memory" | "repos" => {
            let (key, file) = rest.split_once('/').unwrap_or((rest, ""));
            let repo = key_name(key);
            match (top, file) {
                ("memory", "") => format!("{repo} memory"),
                ("memory", f) => format!("{repo} memory {f}"),
                (_, "") => repo,
                (_, PROJECT_FILE) => format!("{repo} MCP servers"),
                (_, TRUST_FILE) => format!("{repo} trust"),
                (_, f) => format!("{repo} {f}"),
            }
        }
        _ => path.to_owned(),
    }
}

/// The repo's own name in a [`repo_key`]: its last part, unescaped.
fn key_name(key: &str) -> String {
    let last = key.rsplit("__").next().unwrap_or(key);
    let mut out = Vec::with_capacity(last.len());
    let mut rest = last.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        let hex = (b == b'%')
            .then(|| tail.get(..2))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                rest = &tail[2..];
            }
            None => {
                out.push(b);
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Regular files under `dir`, as (path relative to `dir` with `/`, full path), and how the
/// folder read. Symlinked files, `.DS_Store` and temp files of atomic writes are left out;
/// symlinked folders are followed only inside `within` (the profile), each folder once.
fn walk_files(
    dir: &Path,
    within: &Path,
    problems: &mut Vec<String>,
) -> (Vec<(String, PathBuf)>, Root) {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    let root = match walk_into(dir, dir, within, &mut visited, &mut out, problems) {
        Ok(()) if out.is_empty() => Root::Empty,
        Ok(()) => Root::Ok,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !dir.exists() => Root::Missing,
        Err(e) => {
            problems.push(format!("{}: {e}", dir.display()));
            Root::Unreadable
        }
    };
    out.sort();
    (out, root)
}

fn walk_into(
    root: &Path,
    dir: &Path,
    within: &Path,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
    problems: &mut Vec<String>,
) -> std::io::Result<()> {
    if let Ok(c) = std::fs::canonicalize(dir) {
        if !visited.insert(c) {
            // Reached again through a link: a loop, or a folder already walked.
            return Ok(());
        }
    }
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name == ".DS_Store" || crate::fsutil::is_temp_name(&name) {
            continue;
        }
        let ft = e.file_type()?;
        let p = e.path();
        if ft.is_dir() {
            walk_into(root, &p, within, visited, out, problems)?;
        } else if ft.is_file() {
            if let Ok(rel) = p.strip_prefix(root) {
                let rel = rel.to_string_lossy().into_owned();
                if !rel.contains('\\') {
                    out.push((rel, p));
                }
            }
        } else if ft.is_symlink() {
            match std::fs::canonicalize(&p) {
                Ok(t) if t.is_dir() && t.starts_with(within) => {
                    walk_into(root, &p, within, visited, out, problems)?;
                }
                Ok(t) if t.is_dir() => problems.push(format!(
                    "{}: links outside the profile, not synced",
                    p.display()
                )),
                _ => problems.push(format!("{}: a symlink, not synced", p.display())),
            }
        }
    }
    Ok(())
}

/// Claude Code's folder for a project's auto-memory: `projects/<slug>/memory`. The slug is the
/// project path with every character but ASCII letters and digits as `-`. A folder under the
/// older `/`-and-`.`-only slug is used while it has the files and the newer one has none, so a
/// newer folder made empty can't make the files look deleted.
pub fn memory_dir(config_dir: &Path, project: &Path) -> PathBuf {
    let projects = config_dir.join("projects");
    let s = project.to_string_lossy();
    let full: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let legacy = super::share::project_dir_name(project);
    let has_files = |slug: &str| {
        std::fs::read_dir(projects.join(slug).join("memory")).is_ok_and(|mut rd| {
            rd.any(|e| e.is_ok_and(|e| e.file_type().is_ok_and(|t| t.is_file())))
        })
    };
    if legacy != full && !has_files(&full) && has_files(&legacy) {
        return projects.join(legacy).join("memory");
    }
    projects.join(full).join("memory")
}

/// One part of a repo key: letters, digits, `-` and `.` as they are, every other byte as `%XX`
/// (`_` included), so parts joined by `__` never run together.
fn key_part(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'.' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A repo's identity as one bundle path component, the same on every machine:
/// `git__<host>__<owner>__<repo>` from `remote.origin.url` (each part [`key_part`]-escaped);
/// else, under a repo root, `path__<path relative to the root>` (`path__.` for a root itself).
/// `None` otherwise.
pub fn repo_key(dir: &Path, roots: &[PathBuf]) -> Option<String> {
    let origin = crate::fleet::git::git(dir, &["config", "--get", "remote.origin.url"])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());
    // Only the repo's own origin: a folder inside a repo isn't that repo.
    let top = crate::fleet::git::git(dir, &["rev-parse", "--show-prefix"])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().is_empty());
    if let (Some(url), Some(true)) = (origin, top) {
        if let Some(id) = normalize_remote(&url) {
            let parts: Vec<String> = id.split('/').map(key_part).collect();
            return Some(format!("git__{}", parts.join("__")));
        }
    }
    path_key(dir, roots)
}

/// `path__<rel>` for a folder under (or at) one of `roots`, each part of `rel` escaped.
pub fn path_key(dir: &Path, roots: &[PathBuf]) -> Option<String> {
    for root in roots {
        if let Ok(rel) = dir.strip_prefix(root) {
            let parts: Vec<String> = rel
                .components()
                .map(|c| key_part(&c.as_os_str().to_string_lossy()))
                .collect();
            let rel = if parts.is_empty() {
                ".".to_owned()
            } else {
                parts.join("__")
            };
            let key = format!("path__{rel}");
            return rules::valid_path(&format!("memory/{key}/x")).then_some(key);
        }
    }
    None
}

/// A git remote URL as `host[:port]/owner/repo`, lower-cased (scheme, user and `.git` dropped,
/// a port kept): `git@github.com:Acme/App.git`, `ssh://git@github.com/Acme/App` and
/// `https://github.com/Acme/App.git` all give `github.com/acme/app`.
pub fn normalize_remote(url: &str) -> Option<String> {
    let url = url.trim();
    let (authority, path) = if let Some((_, rest)) = url.split_once("://") {
        rest.split_once('/')?
    } else {
        // scp-like `user@host:path` (no port).
        url.split_once(':')?
    };
    let authority = authority.rsplit('@').next()?;
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) if !p.is_empty() => {
            if !p.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            (h, Some(p))
        }
        Some((h, _)) => (h, None),
        None => (authority, None),
    };
    let host = host.to_ascii_lowercase();
    let path = path.trim_matches('/').to_ascii_lowercase();
    let path = path.strip_suffix(".git").unwrap_or(&path);
    let ok = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !ok(&host) || path.is_empty() || !path.split('/').all(ok) {
        return None;
    }
    Some(match port {
        Some(p) => format!("{host}:{p}/{path}"),
        None => format!("{host}/{path}"),
    })
}

/// Make a pooltime wrapper `statusLine` (`[POOLTIME_HOME=… ]<bin> statusline --wrap <id>`)
/// portable: `@@POOLTIME_BIN@@ statusline --wrap <id>`. Any other value is left alone.
fn portable_statusline(sl: &mut Value, profile: &str) {
    if crate::claude_code::statusline::is_wrapper(sl, profile) {
        let cmd =
            crate::claude_code::statusline::wrapper_command(Path::new(BIN_MARK), profile, None);
        if let Some(o) = sl.as_object_mut() {
            o.insert("command".into(), Value::String(cmd));
        }
    }
}

/// [`portable_statusline`] undone with this machine's `bin`.
fn local_statusline(sl: &mut Value, bin: &Path) {
    let Some(cmd) = sl.get("command").and_then(Value::as_str) else {
        return;
    };
    let word = crate::util::shell_quote(&bin.to_string_lossy());
    let word = if bin
        .to_string_lossy()
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%=,".contains(c))
    {
        bin.to_string_lossy().into_owned()
    } else {
        word
    };
    let cmd = cmd.replace(BIN_MARK, &word);
    if let Some(o) = sl.as_object_mut() {
        o.insert("command".into(), Value::String(cmd));
    }
}

/// This machine's `pooltime` for a shared status line: on `PATH`, else the usual install
/// places, else the running binary when it is a `pooltime`. An end-to-end test's agent takes only
/// the one in its own home folder.
pub fn find_pooltime(home: &Path) -> Option<PathBuf> {
    if crate::config::thread_home_is_set() {
        return Some(home.join(".local/bin/pooltime")).filter(|f| f.is_file());
    }
    let on_path = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join("pooltime"))
            .find(|f| f.is_file())
    });
    on_path
        .or_else(|| {
            [
                PathBuf::from("/opt/homebrew/bin/pooltime"),
                PathBuf::from("/usr/local/bin/pooltime"),
                home.join(".local/bin/pooltime"),
            ]
            .into_iter()
            .find(|f| f.is_file())
        })
        .or_else(|| {
            crate::fsutil::current_bin()
                .ok()
                .filter(|e| e.file_name().is_some_and(|n| n == "pooltime"))
        })
}

/// Whether an MCP server entry names this machine: a `url` on a loopback host.
fn loopback_entry(v: &Value) -> bool {
    let Some(url) = v.get("url").and_then(Value::as_str) else {
        return false;
    };
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(h) = host.strip_prefix('[') {
        h.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    let host = host.to_ascii_lowercase();
    host == "localhost" || host == "::1" || host.starts_with("127.") || host.ends_with(".localhost")
}

/// Whether the entry `name` stays on this machine whole: the pooltime entry, a loopback server,
/// a fleet MCP broker entry (the laptop signs in itself and must not get it), the fleet's own
/// MCP entry (`pooltime-fleet`, the agent's per machine), anything but an
/// object, or one with a credential written out in its `command`, `args` or `url`.
fn local_entry(name: &str, v: &Value) -> bool {
    name == crate::claude_code::mcp::MCP_SERVER_NAME
        || !v.is_object()
        || loopback_entry(v)
        || super::mcp::is_broker_entry(v)
        || super::mcp::is_fleet_entry(v)
        || inline_secret(v)
}

/// The shared `mcpServers` this machine and the fleet last agreed on for `profile` (home paths
/// put back for `home`), from the sync state in `state_dir`. `None`: config sync never agreed
/// on them here (off, or not yet), so it has no opinion about any server.
pub fn agreed_mcp_servers(
    state_dir: &Path,
    profile: &str,
    home: &Path,
) -> Option<Map<String, Value>> {
    let home = normalize_home(home)?;
    let b = std::fs::read(state_dir.join(format!("sync-state-{profile}.json"))).ok()?;
    let state: State = serde_json::from_slice(&b).ok()?;
    let a = state.files.get(MCP)?;
    if a.deleted {
        return Some(Map::new());
    }
    serde_json::from_str(&a.base.as_deref()?.replace(HOME_MARK, &home)).ok()
}

/// [`agreed_mcp_servers`] for a repo's local scope: the `mcpServers` this machine and the fleet
/// last agreed on for the repo whose main checkout here is `project` (a `projects` key of
/// `.claude.json`), with that checkout's path and home put back. `None`: config sync has no
/// opinion there (off, not agreed yet, or `project` isn't a repo it syncs).
pub fn agreed_project_servers(
    state_dir: &Path,
    profile: &str,
    home: &Path,
    project: &Path,
) -> Option<Map<String, Value>> {
    let home = normalize_home(home)?;
    let b = std::fs::read(state_dir.join(format!("sync-state-{profile}.json"))).ok()?;
    let state: State = serde_json::from_slice(&b).ok()?;
    let real = std::fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf());
    let (key, root) = state.project_roots.iter().find(|(_, r)| {
        Path::new(r.as_str()) == project || Path::new(r.as_str()) == real.as_path()
    })?;
    let a = state.files.get(&project_path(key))?;
    if a.deleted {
        return Some(Map::new());
    }
    let text = project::unmark_repo(a.base.as_deref()?, Path::new(root), &home, false);
    let v: Value = serde_json::from_str(&text).ok()?;
    Some(v["mcpServers"].as_object().cloned().unwrap_or_default())
}

/// What `name` becomes when the fleet MCP broker gives it back on this machine (`prior`: what
/// it held before the broker's entry; `agreed`: [`agreed_mcp_servers`]):
///
/// - the fleet has an entry for it: that one, over `prior`'s fields that don't sync (exactly
///   what applying the shared copy would give), so a newer edit elsewhere is never rolled back
///   and never looks like a deletion here;
/// - the fleet has none: `prior` only if it was this machine's own (local) entry, else nothing
///   (the fleet removed it meanwhile);
/// - sync has no opinion: `prior`, or nothing.
pub fn unbroker_entry(
    name: &str,
    prior: Option<&Value>,
    agreed: Option<&Map<String, Value>>,
) -> Option<Value> {
    let Some(agreed) = agreed else {
        return prior.cloned();
    };
    match agreed.get(name) {
        Some(theirs) => {
            let mut current = Map::new();
            if let Some(p) = prior {
                current.insert(name.to_owned(), p.clone());
            }
            let mut shared = Map::new();
            shared.insert(name.to_owned(), theirs.clone());
            merge_servers(&current, &shared).remove(name)
        }
        None => prior.filter(|p| local_entry(name, p)).cloned(),
    }
}

/// Fields of an MCP server entry that sync; any other stays on its machine.
const MCP_FIELDS: &[&str] = &["type", "command", "args", "url"];
/// Fields whose values sync only when made of `${VAR}` references.
const MCP_REF_FIELDS: &[&str] = &["env", "headers"];

/// Short flags that usually take a credential (`-k KEY`, `-t TOKEN`, `-u user:pass`).
const SECRET_SHORT_FLAGS: &[&str] = &["-k", "-K", "-t", "-T", "-a", "-A", "-u", "-P"];

/// Whether an `env` or `headers` value may sync: made only of `${VAR}` references (a header
/// may start with its auth scheme).
fn shareable_value(field: &str, x: &Value) -> bool {
    x.as_str().is_some_and(|s| {
        if field == "headers" {
            rules::header_ref(s)
        } else {
            rules::pure_ref(s)
        }
    })
}

/// Whether `text` has an `Authorization` or `Bearer` followed by a literal value (not only
/// `${VAR}` references).
fn auth_value_literal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    for word in ["authorization", "bearer"] {
        for (at, _) in lower.match_indices(word) {
            let rest = text[at + word.len()..].trim_start_matches(|c: char| {
                matches!(c, ':' | '=' | '"' | '\'') || c.is_whitespace()
            });
            let mut parts = rest.split_whitespace();
            let mut value = parts.next().unwrap_or("");
            if ["bearer", "basic", "token"]
                .iter()
                .any(|s| value.eq_ignore_ascii_case(s))
            {
                value = parts.next().unwrap_or("");
            }
            let value = value.trim_matches(|c: char| matches!(c, '"' | '\''));
            if !value.is_empty() && !rules::pure_ref(value) {
                return true;
            }
        }
    }
    false
}

/// Whether `v` (an MCP server entry) has a credential written out in its `command`, `args` or
/// `url`, in any of the usual forms: a value after a secret-sounding flag (`--api-key X`,
/// `--token=X`, `-k X`), a header (`--header "Authorization: Bearer X"`), an `Authorization` or
/// `Bearer` anywhere, a `NAME=value` assignment (`-e GITHUB_TOKEN=X`, `sh -c "API_KEY=X …"`), a
/// password in a URL (`postgresql://u:p@h`), a well-known token prefix, a token-looking URL path
/// segment or a long random-looking run. Only `${VAR}` references count as not literal.
fn inline_secret(v: &Value) -> bool {
    let mut raw: Vec<String> = Vec::new();
    if let Some(c) = v.get("command").and_then(Value::as_str) {
        raw.push(c.to_owned());
    }
    if let Some(a) = v.get("args").and_then(Value::as_array) {
        raw.extend(a.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    let url = v.get("url").and_then(Value::as_str).unwrap_or("");
    let literal =
        |s: Option<&String>| s.is_some_and(|n| !n.starts_with('-') && !rules::pure_ref(n));
    // Headers given as flags.
    for (i, a) in raw.iter().enumerate() {
        let value = match a.as_str() {
            "--header" | "--headers" | "-H" => raw.get(i + 1).map(String::as_str),
            _ => a
                .strip_prefix("--header=")
                .or_else(|| a.strip_prefix("--headers=")),
        };
        if let Some(val) = value {
            let after = val.split_once(':').map_or(val, |(_, v)| v).trim();
            if !after.is_empty() && !rules::header_ref(after) {
                return true;
            }
        }
    }
    if auth_value_literal(&raw.join(" ")) || auth_value_literal(url) {
        return true;
    }
    // Every word, with arguments that are whole command lines (`sh -c "…"`) split too.
    let words: Vec<String> = raw
        .iter()
        .flat_map(|a| a.split_whitespace())
        .map(|w| w.trim_matches(|c: char| matches!(c, '"' | '\'')).to_owned())
        .filter(|w| !w.is_empty())
        .collect();
    for (i, w) in words.iter().enumerate() {
        if rules::word_has_secret(w) {
            return true;
        }
        let takes_secret = (w.starts_with("--") && !w.contains('=') && rules::secretish(w))
            || SECRET_SHORT_FLAGS.contains(&w.as_str());
        if takes_secret && literal(words.get(i + 1)) {
            return true;
        }
    }
    !url.is_empty() && rules::word_has_secret(url)
}

/// The shared part of `servers`, deny-by-default: local entries out; of the others only
/// `type`, `command`, `args`, `url`, and the `env` and `headers` values made of `${VAR}`
/// references. Sorted, so every machine makes the same bytes from the same servers.
fn shared_servers(servers: &Map<String, Value>) -> Map<String, Value> {
    let mut names: Vec<&String> = servers.keys().collect();
    names.sort();
    let mut out = Map::new();
    for name in names {
        let v = &servers[name];
        if local_entry(name, v) {
            continue;
        }
        let Some(o) = v.as_object() else { continue };
        let mut e = Map::new();
        for f in MCP_FIELDS {
            if let Some(x) = o.get(*f) {
                e.insert((*f).to_owned(), x.clone());
            }
        }
        for f in MCP_REF_FIELDS {
            if let Some(Value::Object(m)) = o.get(*f) {
                let kept: BTreeMap<&String, &Value> =
                    m.iter().filter(|(_, x)| shareable_value(f, x)).collect();
                if !kept.is_empty() {
                    let kept: Map<String, Value> = kept
                        .into_iter()
                        .map(|(k, x)| (k.clone(), x.clone()))
                        .collect();
                    e.insert((*f).to_owned(), Value::Object(kept));
                }
            }
        }
        out.insert(name.clone(), Value::Object(e));
    }
    out
}

fn servers_bytes(servers: &Map<String, Value>, home: &str) -> Vec<u8> {
    let text = serde_json::to_string_pretty(&Value::Object(servers.clone())).unwrap_or_default();
    mark_home(&(text + "\n"), home).into_bytes()
}

/// The local `mcpServers` after taking `shared`: each shared entry over this machine's own copy
/// of it (fields that don't sync and literal `env` and `headers` values kept), then this
/// machine's own local entries.
fn merge_servers(current: &Map<String, Value>, shared: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, sv) in shared {
        let Some(so) = sv.as_object().filter(|_| !local_entry(name, sv)) else {
            continue;
        };
        let mut e = current
            .get(name)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for f in MCP_FIELDS {
            match so.get(*f) {
                Some(x) => {
                    e.insert((*f).to_owned(), x.clone());
                }
                None => {
                    e.shift_remove(*f);
                }
            }
        }
        for f in MCP_REF_FIELDS {
            let theirs = so.get(*f).and_then(Value::as_object);
            let mut m = Map::new();
            if let Some(cur) = e.get(*f).and_then(Value::as_object) {
                for (k, x) in cur {
                    match theirs.and_then(|t| t.get(k)) {
                        Some(t) if shareable_value(f, t) => {
                            m.insert(k.clone(), t.clone());
                        }
                        // This machine's literal value stays; a reference the others dropped goes.
                        _ if !shareable_value(f, x) => {
                            m.insert(k.clone(), x.clone());
                        }
                        _ => {}
                    }
                }
            }
            for (k, t) in theirs.into_iter().flatten() {
                if shareable_value(f, t) && !m.contains_key(k) {
                    m.insert(k.clone(), t.clone());
                }
            }
            if m.is_empty() {
                e.shift_remove(*f);
            } else {
                e.insert((*f).to_owned(), Value::Object(m));
            }
        }
        out.insert(name.clone(), Value::Object(e));
    }
    for (name, v) in current {
        if local_entry(name, v) {
            out.insert(name.clone(), v.clone());
        }
    }
    out
}

/// `plugins/known_marketplaces.json` as `{name: {"source": …}}`: no install paths or times.
fn markets_to_shared(raw: &[u8]) -> Result<Vec<u8>> {
    let v: Value = serde_json::from_slice(raw).context("known_marketplaces.json")?;
    let mut out = Map::new();
    for (name, m) in v.as_object().into_iter().flatten() {
        if let Some(src) = m.get("source") {
            out.insert(name.clone(), serde_json::json!({ "source": src }));
        }
    }
    Ok((serde_json::to_string_pretty(&Value::Object(out))? + "\n").into_bytes())
}

/// What `claude plugin marketplace add` takes for a marketplace `source`: `owner/repo` for
/// GitHub, the URL for git or a hosted `marketplace.json`. Values come from other machines, so
/// anything that could read as a flag or isn't a plain name or https URL is refused.
pub fn market_source_arg(source: &Value) -> Option<String> {
    let s = match source.get("source").and_then(Value::as_str)? {
        "github" => source.get("repo").and_then(Value::as_str)?.to_owned(),
        "git" | "url" => source.get("url").and_then(Value::as_str)?.to_owned(),
        _ => return None,
    };
    let plain = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-:@".contains(c));
    let ok = plain
        && !s.starts_with('-')
        && (s.starts_with("https://")
            || s.starts_with("git@")
            || (s.split('/').count() == 2 && !s.contains(':')));
    ok.then_some(s)
}

/// Where to add the marketplace `name` from, when this machine doesn't know it: the profile
/// settings' `extraKnownMarketplaces`, else the list the seed published (only a seed publishes
/// one). Never a repo's own settings: a cloned repo can't bring in a marketplace by itself.
pub fn market_source(config_dir: &Path, cache: &Path, name: &str) -> Option<String> {
    let read = |p: &Path| -> Value {
        std::fs::read(p)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null)
    };
    if let Some(s) = read(&config_dir.join("settings.json"))["extraKnownMarketplaces"][name]
        .get("source")
        .and_then(market_source_arg)
    {
        return Some(s);
    }
    let within = std::fs::canonicalize(cache).unwrap_or_else(|_| cache.to_path_buf());
    let (lists, _) = walk_files(&cache.join("machines"), &within, &mut Vec::new());
    lists
        .iter()
        .filter(|(rel, _)| rel.ends_with(MARKETS))
        .find_map(|(_, p)| read(p)[name].get("source").and_then(market_source_arg))
}

/// Marketplaces this machine has added (`plugins/known_marketplaces.json`).
pub fn known_markets(config_dir: &Path) -> HashSet<String> {
    std::fs::read(config_dir.join("plugins/known_marketplaces.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.as_object().map(|m| m.keys().cloned().collect()))
        .unwrap_or_default()
}

/// The cache of other machines' files for `profile` under the agent's fleet dir.
pub fn cache_dir(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir.join("sync-cache").join(profile)
}

// --- Secrets ---------------------------------------------------------------------------------

/// What the agent wrote into a profile's settings `env`: the secrets' names, and the values
/// those names had there before the first delivery (put back when a name goes).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Written {
    names: Vec<String>,
    prior: BTreeMap<String, Value>,
}

fn written_file(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir.join(format!("secrets-{profile}.json"))
}

fn load_written(state_dir: &Path, profile: &str) -> Written {
    let Ok(b) = std::fs::read(written_file(state_dir, profile)) else {
        return Written::default();
    };
    serde_json::from_slice::<Written>(&b)
        .or_else(|_| {
            // The first format: the names alone.
            serde_json::from_slice::<Vec<String>>(&b).map(|names| Written {
                names,
                ..Default::default()
            })
        })
        .unwrap_or_default()
}

/// The names of the secrets the agent last wrote into `profile`'s settings (never values).
pub fn written_secrets(state_dir: &Path, profile: &str) -> Vec<String> {
    load_written(state_dir, profile).names
}

fn save_written(state_dir: &Path, profile: &str, w: &Written) -> Result<()> {
    crate::fsutil::create_private_dir(state_dir)?;
    atomic_write(
        &written_file(state_dir, profile),
        &serde_json::to_vec(w)?,
        0o600,
    )?;
    Ok(())
}

/// Put `secrets` into `settings`' `env` and take out the ones written before that the server no
/// longer has (putting back what the name held before, if anything). Returns the names now
/// written. Names the store would refuse are skipped. Values are never logged. The names are
/// saved before the settings change (old and new together), so a value written is always known
/// as a secret and kept out of every shared copy.
pub fn apply_secrets(
    settings: &Path,
    state_dir: &Path,
    profile: &str,
    secrets: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    let before = load_written(state_dir, profile);
    let names: Vec<String> = secrets
        .keys()
        .filter(|n| rules::valid_secret_name(n))
        .cloned()
        .collect();
    let env_now = crate::claude_code::read_top_key(settings, "env");
    let mut prior = before.prior.clone();
    for n in names.iter().filter(|n| !before.names.contains(n)) {
        if let Some(x) = env_now.as_ref().and_then(|e| e.get(n)) {
            prior.insert(n.clone(), x.clone());
        }
    }
    let mut union = before.names.clone();
    for n in &names {
        if !union.contains(n) {
            union.push(n.clone());
        }
    }
    let during = Written {
        names: union,
        prior: prior.clone(),
    };
    if during != before {
        save_written(state_dir, profile, &during)?;
    }
    let outcome = crate::claude_code::patch_json_later(settings, |top| {
        let mut changed = false;
        let env = top
            .entry("env".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(env) = env.as_object_mut() else {
            return false;
        };
        for n in before.names.iter().filter(|n| !names.contains(n)) {
            match prior.get(n) {
                Some(x) => {
                    if env.get(n) != Some(x) {
                        env.insert(n.clone(), x.clone());
                        changed = true;
                    }
                }
                None => {
                    if env.shift_remove(n).is_some() {
                        changed = true;
                    }
                }
            }
        }
        for n in &names {
            let v = Value::String(secrets[n].clone());
            if env.get(n) != Some(&v) {
                env.insert(n.clone(), v);
                changed = true;
            }
        }
        if env.is_empty() {
            top.shift_remove("env");
        }
        changed
    })?;
    anyhow::ensure!(
        outcome != WriteOutcome::GaveUp,
        "settings.json kept changing; secrets not written"
    );
    prior.retain(|k, _| names.contains(k));
    let after = Written { names, prior };
    if after != during {
        save_written(state_dir, profile, &after)?;
    }
    Ok(after.names)
}

/// The dotted keys (`env.NAME`) that delivered secrets occupy: machine-local for every backend.
pub fn secret_keys(names: &[String]) -> Vec<String> {
    names.iter().map(|n| format!("env.{n}")).collect()
}

/// Whether config sync keeps the MCP entry `name` on this machine only because a credential is
/// written out in it (its `command`, `args` or `url`): it would sync once that is a `${VAR}`
/// reference (and the value a fleet secret). Entries kept local for another reason (the
/// pooltime entry, a loopback server, a broker entry) are not.
pub fn held_for_credential(name: &str, v: &Value) -> bool {
    name != crate::claude_code::mcp::MCP_SERVER_NAME
        && v.is_object()
        && !loopback_entry(v)
        && !super::mcp::is_broker_entry(v)
        && !super::mcp::is_fleet_entry(v)
        && inline_secret(v)
}

mod project;
pub use project::{adopt_memory, main_root, orphaned_memory};

#[cfg(test)]
mod tests;
