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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// The server's write counter as of the last pass.
    seq: u64,
    files: BTreeMap<String, Agreed>,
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
    pub status: ShareStatus,
}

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
        self.extra_keys = keys;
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

    /// This machine's bundle, in shared form. Unreadable files are noted in the status.
    pub fn collect(&mut self) -> Bundle {
        fn add(
            out: &mut Bundle,
            problems: &mut Vec<String>,
            path: String,
            r: Result<Option<Local>>,
        ) {
            match r {
                Ok(Some(l)) => {
                    out.insert(path, l);
                }
                Ok(None) => {}
                Err(e) => problems.push(format!("{path}: {e:#}")),
            }
        }
        let mut out = Bundle::new();
        let mut problems = Vec::new();
        let cfg = self.ctx.cfg.clone();
        let settings = SETTINGS.to_owned();
        let r = self.read_place(&self.place(SETTINGS).expect("settings place"));
        add(&mut out, &mut problems, settings, r);
        for f in cfg.files.iter().filter(|f| *f != "settings.json") {
            let path = format!("config/{f}");
            let r = self.read_place(&Place::File(self.ctx.config_dir.join(f)));
            add(&mut out, &mut problems, path, r);
        }
        for d in &cfg.dirs {
            for (rel, file) in walk_files(&self.ctx.config_dir.join(d), &mut problems) {
                let path = format!("config/{d}/{rel}");
                let r = self.read_place(&Place::File(file));
                add(&mut out, &mut problems, path, r);
            }
        }
        let r = self.read_place(&Place::Mcp);
        add(&mut out, &mut problems, MCP.to_owned(), r);
        let own = format!("machines/{}/{MARKETS}", self.ctx.machine);
        let r = self.read_place(&Place::OwnMarkets);
        add(&mut out, &mut problems, own, r);
        for repo in self.repos.clone() {
            let mem = memory_dir(&self.ctx.config_dir, &repo.path);
            for (rel, file) in walk_files(&mem, &mut problems) {
                let path = format!("memory/{}/{rel}", repo.key);
                let r = self.read_place(&Place::File(file));
                add(&mut out, &mut problems, path, r);
            }
            for f in &cfg.repo_files {
                let path = format!("repos/{}/{f}", repo.key);
                if let Some(place) = self.place(&path) {
                    let r = self.read_place(&place);
                    add(&mut out, &mut problems, path, r);
                }
            }
        }
        // Other machines' files are what the cache holds.
        let cache = self.cache_dir();
        for (rel, file) in walk_files(&cache.join("machines"), &mut Vec::new()) {
            let path = format!("machines/{rel}");
            if self.place(&path) == Some(Place::Cache(file.clone())) {
                let r = self.read_place(&Place::Cache(file));
                add(&mut out, &mut problems, path, r);
            }
        }
        out.retain(|p, _| rules::valid_path(p));
        self.status.problems = problems;
        out
    }

    fn read_place(&self, place: &Place) -> Result<Option<Local>> {
        let (raw, file) = match place {
            Place::File(f) | Place::Cache(f) | Place::Settings { path: f, .. } => {
                (read_opt(f)?, f.clone())
            }
            Place::Mcp => (
                read_opt(&self.ctx.claude_json)?,
                self.ctx.claude_json.clone(),
            ),
            Place::OwnMarkets => {
                let f = self.ctx.config_dir.join("plugins/known_marketplaces.json");
                (read_opt(&f)?, f)
            }
        };
        let Some(raw) = raw else {
            return Ok(None);
        };
        if raw.len() > rules::MAX_FILE_BYTES && !matches!(place, Place::Mcp) {
            anyhow::bail!("over 1 MiB: not synced");
        }
        let meta = std::fs::metadata(&file).ok();
        let edited_ms = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .map_or(0, crate::util::unix_ms);
        let exec = meta.is_some_and(|m| m.permissions().mode() & 0o111 != 0)
            && matches!(place, Place::File(_));
        let body = match place {
            Place::File(_) | Place::Cache(_) => match std::str::from_utf8(&raw) {
                Ok(t) if matches!(place, Place::File(_)) => mark_home(t, &self.home).into_bytes(),
                _ => raw.clone(),
            },
            Place::Settings { profile, .. } => {
                self.settings_to_shared(std::str::from_utf8(&raw)?, *profile)?
            }
            Place::Mcp => match mcp_to_shared(&raw, &self.home)? {
                Some(b) => b,
                None => return Ok(None),
            },
            Place::OwnMarkets => markets_to_shared(&raw)?,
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
        self.rescan = false;
        self.status.conflicts.clear();
        self.status.synced = 0;
        for rf in idx.files {
            handled.insert(rf.path.clone());
            let Some(place) = self.place(&rf.path) else {
                continue;
            };
            let loc = local.get(&rf.path);
            if same(loc, &rf) {
                self.record(&rf.path, rf.seq, loc, rf.deleted);
                continue;
            }
            let agreed = self.state.files.get(&rf.path).cloned();
            if !self.changed_here(loc, agreed.as_ref()) {
                match self.apply(&place, &rf, loc) {
                    Ok(true) => {
                        self.record_remote(&rf);
                        self.status.synced += 1;
                    }
                    Ok(false) => retry_from = Some(retry_from.map_or(rf.seq, |s| s.min(rf.seq))),
                    Err(e) => {
                        self.status.problems.push(format!("{}: {e:#}", rf.path));
                        retry_from = Some(retry_from.map_or(rf.seq, |s| s.min(rf.seq)));
                    }
                }
                continue;
            }
            let Some(loc) = loc else {
                // Deleted here, changed there: the change comes back.
                if let Err(e) = self.apply(&place, &rf, None).map(|ok| {
                    if ok {
                        self.record_remote(&rf);
                    }
                }) {
                    self.status.problems.push(format!("{}: {e:#}", rf.path));
                }
                continue;
            };
            match agreed {
                None if self.ctx.cfg.seed => push.push(change(&rf.path, loc, rf.seq, true)),
                None => {
                    // First contact: the server's copy wins; ours is backed up here.
                    if let Err(e) = self.back_up(&place, &rf.path, loc) {
                        self.status.problems.push(format!("{}: {e:#}", rf.path));
                        continue;
                    }
                    match self.apply(&place, &rf, Some(loc)) {
                        Ok(true) => {
                            self.record_remote(&rf);
                            self.status.synced += 1;
                        }
                        Ok(false) => {
                            retry_from = Some(retry_from.map_or(rf.seq, |s| s.min(rf.seq)))
                        }
                        Err(e) => self.status.problems.push(format!("{}: {e:#}", rf.path)),
                    }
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
                                }
                                Ok(false) => {
                                    retry_from = Some(retry_from.map_or(rf.seq, |s| s.min(rf.seq)))
                                }
                                Err(e) => self.status.problems.push(format!("{}: {e:#}", rf.path)),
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
        let gone: Vec<(String, u64)> = self
            .state
            .files
            .iter()
            .filter(|(p, a)| !a.deleted && !local.contains_key(*p) && !handled.contains(*p))
            .filter(|(p, _)| self.place(p).is_some_and(|pl| pl.deletable()))
            .map(|(p, a)| (p.clone(), a.seq))
            .collect();
        for (path, base) in gone {
            push.push(SyncChange {
                path,
                base_seq: base,
                deleted: true,
                edited_ms: crate::util::now_ms(),
                ..Default::default()
            });
        }
        push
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
            },
        );
    }

    /// Keep this machine's copy before the server's replaces it on first contact.
    fn back_up(&self, place: &Place, path: &str, loc: &Local) -> Result<()> {
        if matches!(place, Place::OwnMarkets | Place::Cache(_)) {
            return Ok(());
        }
        let to = self
            .ctx
            .state_dir
            .join("sync-backup")
            .join(crate::util::now_ms().to_string())
            .join(path);
        if let Some(p) = to.parent() {
            crate::fsutil::create_private_dir(p)?;
        }
        atomic_write(&to, &loc.body, 0o600)?;
        Ok(())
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
                        let now = shared_servers(&current, &home);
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

/// Regular files under `dir`, as (path relative to `dir` with `/`, full path). Symlinks,
/// `.DS_Store` and temp files of atomic writes are left out.
fn walk_files(dir: &Path, problems: &mut Vec<String>) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    walk_into(dir, dir, &mut out, problems);
    out.sort();
    out
}

fn walk_into(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
    problems: &mut Vec<String>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == ".DS_Store" || name.starts_with(".tmp") {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        if ft.is_dir() {
            walk_into(root, &p, out, problems);
        } else if ft.is_file() {
            if let Ok(rel) = p.strip_prefix(root) {
                let rel = rel.to_string_lossy().into_owned();
                if !rel.contains('\\') {
                    out.push((rel, p));
                }
            }
        } else if ft.is_symlink() && p.is_dir() {
            // A folder linked by the shared-folder backend: follow it.
            walk_into(root, &p, out, problems);
        } else if ft.is_symlink() {
            problems.push(format!("{}: a symlink, not synced", p.display()));
        }
    }
}

/// Claude Code's folder for a project's auto-memory: `projects/<slug>/memory`. The slug is the
/// project path with every character but ASCII letters and digits as `-`; a folder already
/// there under the older `/`-and-`.`-only form is used as is.
pub fn memory_dir(config_dir: &Path, project: &Path) -> PathBuf {
    let projects = config_dir.join("projects");
    let s = project.to_string_lossy();
    let full: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let legacy = super::share::project_dir_name(project);
    if legacy != full && projects.join(&legacy).is_dir() && !projects.join(&full).is_dir() {
        return projects.join(legacy).join("memory");
    }
    projects.join(full).join("memory")
}

/// A repo's identity as one bundle path component, the same on every machine:
/// `git__<host>__<owner>__<repo>` from `remote.origin.url`; else, under a repo root,
/// `path__<path relative to the root>` (`path__.` for a root itself). `None` otherwise.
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
            return Some(format!("git__{}", id.replace('/', "__")));
        }
    }
    path_key(dir, roots)
}

/// `path__<rel>` for a folder under (or at) one of `roots`.
pub fn path_key(dir: &Path, roots: &[PathBuf]) -> Option<String> {
    for root in roots {
        if let Ok(rel) = dir.strip_prefix(root) {
            let rel = rel.to_string_lossy();
            let rel = if rel.is_empty() {
                ".".to_owned()
            } else {
                rel.replace('/', "__")
            };
            let key = format!("path__{rel}");
            return rules::valid_path(&format!("memory/{key}/x")).then_some(key);
        }
    }
    None
}

/// A git remote URL as `host/owner/repo` (host lower-cased; scheme, user, port and `.git`
/// dropped): `git@github.com:Acme/App.git`, `ssh://git@github.com/Acme/App` and
/// `https://github.com/Acme/App.git` all give `github.com/Acme/App`.
pub fn normalize_remote(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let (host, path) = rest.split_once('/')?;
        (host, path)
    } else {
        // scp-like `user@host:path`.
        let (host, path) = url.split_once(':')?;
        (host, path)
    };
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?.to_ascii_lowercase();
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let ok = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if host.is_empty() || !ok(&host) || path.is_empty() || !path.split('/').all(ok) {
        return None;
    }
    Some(format!("{host}/{path}"))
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
/// or one with a credential written out in its `command`, `args` or `url`.
fn local_entry(name: &str, v: &Value) -> bool {
    name == crate::claude_code::mcp::MCP_SERVER_NAME || loopback_entry(v) || inline_secret(v)
}

/// A flag or query parameter name that usually carries a credential.
fn secretish(name: &str) -> bool {
    let n = name.trim_start_matches('-').to_ascii_lowercase();
    [
        "key",
        "token",
        "secret",
        "password",
        "passwd",
        "pwd",
        "auth",
        "credential",
        "bearer",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// Whether `v` (an MCP server entry) has a literal credential in its `command`, `args` or
/// `url`: a value after a secret-sounding flag (`--api-key X`, `--token=X`), a secret-sounding
/// query parameter, or a password in the URL. `${VAR}` references are not literal.
fn inline_secret(v: &Value) -> bool {
    let mut words: Vec<String> = Vec::new();
    if let Some(c) = v.get("command").and_then(Value::as_str) {
        words.extend(c.split_whitespace().map(str::to_owned));
    }
    if let Some(a) = v.get("args").and_then(Value::as_array) {
        words.extend(a.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    let literal_value = |s: &str| !s.is_empty() && !s.contains("${");
    for (i, w) in words.iter().enumerate() {
        if !w.starts_with('-') {
            continue;
        }
        match w.split_once('=') {
            Some((flag, val)) => {
                if secretish(flag) && literal_value(val) {
                    return true;
                }
            }
            None => {
                if secretish(w)
                    && words
                        .get(i + 1)
                        .is_some_and(|n| !n.starts_with('-') && literal_value(n))
                {
                    return true;
                }
            }
        }
    }
    if let Some(url) = v.get("url").and_then(Value::as_str) {
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority
            .rsplit_once('@')
            .is_some_and(|(user, _)| user.contains(':') && literal_value(user))
        {
            return true;
        }
        if let Some((_, query)) = url.split_once('?') {
            let query = query.split('#').next().unwrap_or("");
            if query.split('&').any(|kv| {
                kv.split_once('=')
                    .is_some_and(|(k, val)| secretish(k) && literal_value(val))
            }) {
                return true;
            }
        }
    }
    false
}

/// A literal `headers`/`env` value: not built from `${VAR}` references, so it may be a
/// credential and stays on its machine.
fn literal(v: &Value) -> bool {
    !v.as_str().is_some_and(|s| s.contains("${"))
}

/// The shared part of `servers`: local entries out, literal header and env values out.
fn shared_servers(servers: &Map<String, Value>, _home: &str) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, v) in servers {
        if local_entry(name, v) {
            continue;
        }
        let mut v = v.clone();
        if let Some(o) = v.as_object_mut() {
            for field in ["headers", "env"] {
                if let Some(Value::Object(m)) = o.get_mut(field) {
                    m.retain(|_, x| !literal(x));
                    if m.is_empty() {
                        o.shift_remove(field);
                    }
                }
            }
        }
        out.insert(name.clone(), v);
    }
    out
}

fn servers_bytes(servers: &Map<String, Value>, home: &str) -> Vec<u8> {
    let text = serde_json::to_string_pretty(&Value::Object(servers.clone())).unwrap_or_default();
    mark_home(&(text + "\n"), home).into_bytes()
}

/// `mcpServers` of a `.claude.json` in shared form; `None` without a usable file.
fn mcp_to_shared(raw: &[u8], home: &str) -> Result<Option<Vec<u8>>> {
    let v: Value = serde_json::from_slice(raw).context(".claude.json is not valid JSON")?;
    let Some(top) = v.as_object() else {
        return Ok(None);
    };
    let servers = top
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let shared = shared_servers(&servers, home);
    if shared.is_empty() && !top.contains_key("mcpServers") {
        return Ok(None);
    }
    Ok(Some(servers_bytes(&shared, home)))
}

/// The local `mcpServers` after taking `shared`: the shared entries with this machine's literal
/// header and env values put back, then this machine's own entries.
fn merge_servers(current: &Map<String, Value>, shared: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, v) in shared {
        if local_entry(name, v) {
            continue;
        }
        let mut v = v.clone();
        if let (Some(o), Some(cur)) = (v.as_object_mut(), current.get(name)) {
            for field in ["headers", "env"] {
                let Some(Value::Object(cm)) = cur.get(field) else {
                    continue;
                };
                for (k, x) in cm.iter().filter(|(_, x)| literal(x)) {
                    let m = o
                        .entry(field.to_owned())
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(m) = m.as_object_mut() {
                        m.entry(k.clone()).or_insert_with(|| x.clone());
                    }
                }
            }
        }
        out.insert(name.clone(), v);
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
/// `extraKnownMarketplaces`, else another machine's published list.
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
    let mut lists = Vec::new();
    walk_into(
        &cache.join("machines"),
        &cache.join("machines"),
        &mut lists,
        &mut Vec::new(),
    );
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

/// The names of the secrets the agent last wrote into `profile`'s settings (never values).
pub fn written_secrets(state_dir: &Path, profile: &str) -> Vec<String> {
    std::fs::read(state_dir.join(format!("secrets-{profile}.json")))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_written(state_dir: &Path, profile: &str, names: &[String]) -> Result<()> {
    crate::fsutil::create_private_dir(state_dir)?;
    atomic_write(
        &state_dir.join(format!("secrets-{profile}.json")),
        &serde_json::to_vec(names)?,
        0o600,
    )?;
    Ok(())
}

/// Put `secrets` into `settings`' `env` and take out the ones written before that the server no
/// longer has. Returns the names now written (also saved, names only). Names the store would
/// refuse are skipped. Values are never logged.
pub fn apply_secrets(
    settings: &Path,
    state_dir: &Path,
    profile: &str,
    secrets: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    let before = written_secrets(state_dir, profile);
    let names: Vec<String> = secrets
        .keys()
        .filter(|n| rules::valid_secret_name(n))
        .cloned()
        .collect();
    let outcome = crate::claude_code::patch_json(settings, |top| {
        let mut changed = false;
        let env = top
            .entry("env".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(env) = env.as_object_mut() else {
            return false;
        };
        for n in &before {
            if !names.contains(n) && env.shift_remove(n).is_some() {
                changed = true;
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
    if before != names {
        save_written(state_dir, profile, &names)?;
    }
    Ok(names)
}

/// The dotted keys (`env.NAME`) that delivered secrets occupy: machine-local for every backend.
pub fn secret_keys(names: &[String]) -> Vec<String> {
    names.iter().map(|n| format!("env.{n}")).collect()
}

#[cfg(test)]
mod tests;
