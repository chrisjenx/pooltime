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
use crate::fsutil::{atomic_write, guarded_patch, Patch, WriteOutcome};

/// Stands for this machine's own `pooltime` in a shared pooltime `statusLine`.
pub const BIN_MARK: &str = "@@POOLTIME_BIN@@";

const SETTINGS: &str = "config/settings.json";
const MCP: &str = "mcp/servers.json";
const MARKETS: &str = "marketplaces.json";
/// How long a repo's identity (its origin URL) is trusted before git is asked again.
const KEY_TTL: Duration = Duration::from_secs(600);
/// Deletions one pass spreads without `pooltime agent share --confirm-deletes`: more than this
/// many, or more than a quarter of one folder's files (two or more), are held back.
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

/// Where a bundle file lives here.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// A file of its own (home paths swapped in text).
    File(PathBuf),
    /// A JSON settings file: machine-local keys kept out (and, for the profile's own settings,
    /// the pooltime `statusLine` rewritten).
    Settings { path: PathBuf, profile: bool },
    /// `mcpServers` of the profile's `.claude.json`.
    Mcp,
    /// This machine's known marketplaces (derived, never written).
    OwnMarkets,
    /// Another machine's file, kept in the fleet dir.
    Cache(PathBuf),
}

impl Place {
    fn json(&self) -> bool {
        matches!(self, Place::Settings { .. } | Place::Mcp)
    }

    /// Whether a deletion here spreads (settings, MCP servers and derived files never delete).
    fn deletable(&self) -> bool {
        matches!(self, Place::File(_))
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
    /// Ask the server for everything on the next pass: at start, and when this machine gained
    /// a repo (files skipped before because they mapped nowhere map somewhere now).
    rescan: bool,
    /// How each folder read in the last collect ([`root_of`] names them), and the one before.
    roots: HashMap<String, Root>,
    prev_roots: HashMap<String, Root>,
    /// Bundle paths whose file couldn't be read in the last collect: never taken for deleted.
    unread: HashSet<String>,
    /// What each place read as, by its (mtime, size): unchanged files aren't read again.
    read_cache: RefCell<HashMap<String, (Stamp, Option<Local>)>>,
    /// Bumped when the local keys change (the shared form of settings changes with them).
    keys_gen: u64,
    /// Failed tries at applying a server change, by path.
    failures: HashMap<String, u32>,
    /// This pass may spread what the guards would hold back ([`CONFIRM_FILE`]).
    confirmed: bool,
    pub status: ShareStatus,
}

type Stamp = (Option<SystemTime>, u64, u64);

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
            rescan: true,
            roots: HashMap::new(),
            prev_roots: HashMap::new(),
            unread: HashSet::new(),
            read_cache: RefCell::new(HashMap::new()),
            keys_gen: 0,
            failures: HashMap::new(),
            confirmed: false,
        })
    }

    pub fn profile(&self) -> &str {
        &self.ctx.profile
    }

    /// Where the next pull starts: the server's write counter this machine has seen up to, or
    /// 0 for a full pass.
    pub fn since(&self) -> u64 {
        if self.rescan {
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
        if out.iter().any(|r| !self.repos.contains(r)) {
            self.rescan = true;
        }
        self.repos = out;
    }

    #[cfg(test)]
    fn set_repo_places(&mut self, repos: Vec<RepoPlace>) {
        if repos.iter().any(|r| !self.repos.contains(r)) {
            self.rescan = true;
        }
        self.repos = repos;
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
                    });
                }
                if cfg.files.iter().any(|f| f == rest) {
                    return Some(Place::File(self.ctx.config_dir.join(rest)));
                }
                let (dir, _) = rest.split_once('/')?;
                cfg.dirs
                    .iter()
                    .any(|d| d == dir)
                    .then(|| Place::File(self.ctx.config_dir.join(rest)))
            }
            "mcp" => (rest == "servers.json").then_some(Place::Mcp),
            "memory" => {
                let (key, file) = rest.split_once('/')?;
                let repo = self.repo(key)?;
                Some(Place::File(
                    memory_dir(&self.ctx.config_dir, &repo.path).join(file),
                ))
            }
            "repos" => {
                let (key, file) = rest.split_once('/')?;
                if !cfg.repo_files.iter().any(|f| f == file) {
                    return None;
                }
                let at = self.repo(key)?.path.join(file);
                Some(if file.ends_with(".json") {
                    Place::Settings {
                        path: at,
                        profile: false,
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
                    problems.push(format!("{path}: {e:#}"));
                    unread.insert(path);
                }
            }
        }
        let mut out = Bundle::new();
        let mut problems = Vec::new();
        let mut unread = HashSet::new();
        let mut roots = HashMap::new();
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
        let settings = SETTINGS.to_owned();
        let r = self.read_place(&self.place(SETTINGS).expect("settings place"));
        add(&mut out, &mut problems, &mut unread, settings, r);
        for f in cfg.files.iter().filter(|f| *f != "settings.json") {
            let path = format!("config/{f}");
            let r = self.read_place(&Place::File(self.ctx.config_dir.join(f)));
            add(&mut out, &mut problems, &mut unread, path, r);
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
            roots.insert(format!("memory/{}", repo.key), root);
            for (rel, file) in files {
                let path = format!("memory/{}/{rel}", repo.key);
                let r = self.read_place(&Place::File(file));
                add(&mut out, &mut problems, &mut unread, path, r);
            }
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
        self.status.problems = problems;
        self.prev_roots = std::mem::replace(&mut self.roots, roots);
        self.unread = unread;
        out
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
            Place::File(f) | Place::Cache(f) | Place::Settings { path: f, .. } => f.clone(),
            Place::Mcp => self.ctx.claude_json.clone(),
            Place::OwnMarkets => self.ctx.config_dir.join("plugins/known_marketplaces.json"),
        }
    }

    /// A place's shared form; the last read's when the file's (mtime, size) didn't change.
    fn read_place(&self, place: &Place) -> Result<Option<Local>> {
        let file = self.file_of(place);
        let key = format!("{place:?}");
        let meta = match std::fs::metadata(&file) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.read_cache.borrow_mut().remove(&key);
                return Ok(None);
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
        };
        // The MCP servers' shared form also depends on the agreed copy (see `mcp_shared`).
        let gen = match place {
            Place::Mcp => {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                self.state
                    .files
                    .get(MCP)
                    .and_then(|a| a.base.as_deref())
                    .hash(&mut h);
                self.keys_gen ^ h.finish()
            }
            _ => self.keys_gen,
        };
        let stamp: Stamp = (meta.modified().ok(), meta.len(), gen);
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
        let exec = meta.permissions().mode() & 0o111 != 0 && matches!(place, Place::File(_));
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
            Place::Settings { profile, .. } => {
                self.settings_to_shared(std::str::from_utf8(&raw)?, *profile)?
            }
            Place::OwnMarkets => markets_to_shared(&raw)?,
            Place::Mcp => unreachable!("read above"),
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
    fn settings_to_shared(&self, text: &str, profile: bool) -> Result<Vec<u8>> {
        let mut v: Value = serde_json::from_str(text).context("not valid JSON")?;
        for key in self.local_keys() {
            remove_key(&mut v, &key);
        }
        // Credentials written out in `env` stay here, whatever their key list says.
        rules::strip_secret_env(&mut v);
        // A repo's approved commands often hold a token typed into one: they stay here.
        if !profile {
            if let Some(o) = v.as_object_mut() {
                o.shift_remove("permissions");
            }
        }
        if profile {
            if let Some(sl) = v.get_mut("statusLine") {
                portable_statusline(sl, &self.ctx.profile);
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
    ) -> Result<String> {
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
            remove_key(&mut v, "permissions");
            if let Some(x) = cur.as_ref().and_then(|c| c.get("permissions")) {
                set_key(&mut v, "permissions", x.clone());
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
        for rf in idx.files {
            let Some(place) = self.place(&rf.path) else {
                handled.insert(rf.path.clone());
                continue;
            };
            let loc = local.get(&rf.path);
            if same(loc, &rf) {
                handled.insert(rf.path.clone());
                self.record(&rf.path, rf.seq, loc, rf.deleted);
                self.failures.remove(&rf.path);
                continue;
            }
            let agreed = self.state.files.get(&rf.path).cloned();
            let here = self.changed_here(loc, agreed.as_ref());
            // Unchanged on the server since both agreed (a full pass lists every file): only
            // this machine changed it, so it is pushed (or its deletion spread) below.
            if here && agreed.as_ref().is_some_and(|a| a.seq == rf.seq) {
                continue;
            }
            handled.insert(rf.path.clone());
            if !here {
                if let (Some(l), true) = (loc, agreed.as_ref().is_some_and(|a| a.kept)) {
                    // A copy this machine kept from before it joined: backed up before it goes.
                    if let Err(e) = self.back_up(&place, &rf.path, l) {
                        self.status.problems.push(format!("{}: {e:#}", rf.path));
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
                None if place == Place::Mcp && !rf.deleted => {
                    let theirs = rules::decode(&rf.body).unwrap_or_default();
                    match rules::union_servers(&theirs, &loc.body, false, None) {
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
                        self.status.problems.push(format!("{}: {e:#}", rf.path));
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
            let agreed = self.state.files.get(path);
            if self.changed_here(Some(loc), agreed) {
                let base = agreed.map_or(0, |a| a.seq);
                push.push(change(path, loc, base, false));
            }
        }
        push.extend(self.deletions(local, &handled));
        // Last look at every outgoing copy: one that holds a credential, or settings or MCP
        // servers that lost most of their keys, stays here.
        let mut problems = Vec::new();
        push.retain(|c| {
            if c.deleted {
                return true;
            }
            let body = rules::decode(&c.body).unwrap_or_default();
            if let Some(kind) = rules::text_has_secret(&String::from_utf8_lossy(&body)) {
                problems.push(format!(
                    "{}: seems to hold {kind}; not synced (move it to a secret or an environment variable)",
                    c.path
                ));
                return false;
            }
            if !self.confirmed && self.shrinks(&c.path, &body) {
                problems.push(format!(
                    "{}: lost most of its keys or servers here; not synced (if that is meant, run `pooltime agent share --confirm-deletes`)",
                    c.path
                ));
                return false;
            }
            true
        });
        self.status.problems.extend(problems);
        push
    }

    /// Deletions to spread: files this machine agreed on that are gone here. None under a
    /// folder that is missing or couldn't be read, and only with a confirmation when there are
    /// many, a big part of one folder, or all of it.
    fn deletions(&mut self, local: &Bundle, handled: &HashSet<String>) -> Vec<SyncChange> {
        let mut dels: Vec<(String, u64, String)> = Vec::new();
        let mut blocked = BTreeSet::new();
        let mut gone: BTreeMap<String, Vec<(String, u64)>> = BTreeMap::new();
        for (p, a) in &self.state.files {
            if a.deleted || local.contains_key(p) || handled.contains(p) || self.unread.contains(p)
            {
                continue;
            }
            if !self.place(p).is_some_and(|pl| pl.deletable()) {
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
            let was_missing = self.prev_roots.get(&root) == Some(&Root::Missing);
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
                _ => {
                    blocked.insert(root);
                }
            }
        }
        if !fresh.is_empty() {
            for p in &fresh {
                self.state.files.remove(p);
            }
            // Asked for again in full next pass, where they apply as at first contact.
            self.rescan = true;
        }
        for r in blocked {
            self.status.problems.push(format!(
                "{r}: the folder is missing or couldn't be read here; its files aren't deleted elsewhere"
            ));
        }
        if dels.is_empty() {
            return Vec::new();
        }
        let mut per_root: BTreeMap<&str, usize> = BTreeMap::new();
        for (_, _, r) in &dels {
            *per_root.entry(r.as_str()).or_default() += 1;
        }
        let big_part = per_root.iter().any(|(r, n)| {
            let had = self
                .state
                .files
                .iter()
                .filter(|(p, a)| !a.deleted && root_of(p) == *r)
                .count();
            *n > 1 && n * 4 > had
        });
        if (dels.len() > MAX_DELETES || big_part) && !self.confirmed {
            let folders: Vec<&str> = per_root.keys().copied().collect();
            self.status.problems.push(format!(
                "{} deletions held back (in {}): if they are meant, run `pooltime agent share --confirm-deletes`; a folder gone since the last pass gets the server's copies back instead",
                dels.len(),
                folders.join(", ")
            ));
            return Vec::new();
        }
        dels.into_iter()
            .map(|(path, base, _)| SyncChange {
                path,
                base_seq: base,
                deleted: true,
                edited_ms: crate::util::now_ms(),
                ..Default::default()
            })
            .collect()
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
        let count = |v: Option<Value>| v.and_then(|v| v.as_object().map(Map::len)).unwrap_or(0);
        let before = count(serde_json::from_str(base).ok());
        let after = count(serde_json::from_slice(body).ok());
        let least = if path == MCP { 2 } else { 4 };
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
        if let Some(e) = err {
            self.status.problems.push(format!("{path}: {e:#}"));
        }
        let n = self.failures.entry(path.to_owned()).or_default();
        *n += 1;
        if *n >= MAX_APPLY_TRIES {
            self.failures.remove(path);
            self.status.problems.push(format!(
                "{path}: not applied after {MAX_APPLY_TRIES} tries; skipped until it changes again"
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
                        Err(e) => self.status.problems.push(format!("{path}: {e:#}")),
                    }
                }
                SyncOutcome::Merged { path, current } => {
                    let Some(place) = self.place(&path) else {
                        continue;
                    };
                    match self.apply(&place, &current, local.get(&path)) {
                        Ok(true) => self.record_remote(&current),
                        Ok(false) => {}
                        Err(e) => self.status.problems.push(format!("{path}: {e:#}")),
                    }
                }
                SyncOutcome::Refused { path, reason } => {
                    self.status.problems.push(format!("{path}: {reason}"));
                }
            }
        }
        self.status.synced += pushed.len() as u32;
    }

    /// Save the state and finish the status of a pass.
    pub fn finish(&mut self, online: bool, error: Option<String>) {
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
            Place::File(file) => {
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
                let text = match String::from_utf8(b) {
                    Ok(t) => t.replace(HOME_MARK, &self.home).into_bytes(),
                    Err(e) => e.into_bytes(),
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
            Place::Settings { path, profile } => {
                let Some(b) = body else {
                    // Settings files are never deleted by a sync.
                    return Ok(true);
                };
                let shared = String::from_utf8(b).context("not UTF-8")?;
                if let Some(p) = path.parent() {
                    std::fs::create_dir_all(p)?;
                }
                guarded_write(path, &expect, |cur| {
                    let cur = cur.map(std::str::from_utf8).transpose()?;
                    Ok(Some(
                        self.settings_to_local(&shared, cur, *profile)?.into_bytes(),
                    ))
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
        }
    }
}

/// MCP server backups kept, at most, and for how long.
const MCP_BACKUPS_KEEP: usize = 10;
const MCP_BACKUPS_FOR: Duration = Duration::from_secs(30 * 24 * 3600);

/// Keep this machine's raw `mcpServers` as `sync-backup/mcp/<ms>.json` (0600; it may hold
/// literal credentials, so only the last [`MCP_BACKUPS_KEEP`] within 30 days are kept).
fn save_mcp_backup(state_dir: &Path, raw: &Value) -> Result<()> {
    let dir = state_dir.join("sync-backup").join("mcp");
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
    let outcome = guarded_patch(path, 0o600, 2, |current| {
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
        if name == ".DS_Store" || name.starts_with(".tmp") {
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
/// places, else the running binary when it is a `pooltime`.
pub fn find_pooltime(home: &Path) -> Option<PathBuf> {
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
            std::env::current_exe()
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
/// a fleet MCP broker entry (the laptop signs in itself and must not get it), anything but an
/// object, or one with a credential written out in its `command`, `args` or `url`.
fn local_entry(name: &str, v: &Value) -> bool {
    name == crate::claude_code::mcp::MCP_SERVER_NAME
        || !v.is_object()
        || loopback_entry(v)
        || super::mcp::is_broker_entry(v)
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

/// Where to add the marketplace `name` from, when this machine doesn't know it: the settings'
/// `extraKnownMarketplaces`, else the list the seed published (only a seed publishes one).
pub fn market_source(config_dir: &Path, cache: &Path, name: &str) -> Option<String> {
    let read = |p: &Path| -> Value {
        std::fs::read(p)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null)
    };
    let settings = read(&config_dir.join("settings.json"));
    if let Some(s) = settings["extraKnownMarketplaces"][name]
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
    let outcome = crate::claude_code::patch_json(settings, |top| {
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
        && inline_secret(v)
}

#[cfg(test)]
mod tests;
