//! The Claude Code profiles (settings dirs) one agent serves, each driven through its own
//! [`ClaudeCli`] with an explicit `CLAUDE_CONFIG_DIR`, so nothing one profile does reaches
//! another.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail};

use super::config::AgentConfig;
use crate::claude_code::Profile;
use crate::fleet::claude::ClaudeCli;
use crate::fleet::proto::{CommandInfo, ProfileInfo, SessionInfo};

const CONFIG_DIR_VAR: &str = "CLAUDE_CONFIG_DIR";
/// How long a session a dispatch just started routes by its record while listings don't show
/// it yet.
const RECORD_TTL: Duration = Duration::from_secs(120);
/// How long an alias found in the job files is reused ([`ProfileSet::canonical`]).
const ALIAS_TTL: Duration = Duration::from_secs(60);
const MAX_ALIASES: usize = 256;

/// One profile and the only way the agent runs Claude Code in it.
#[derive(Clone, Debug)]
pub struct ProfileCli {
    /// The settings dir's basename without leading dots; `default` for `~/.claude`.
    pub id: String,
    pub label: String,
    pub dir: PathBuf,
    /// The first configured profile: new sessions start here unless told otherwise, and it is
    /// the only one the agent writes to (sharing, plugin installs, join).
    pub default: bool,
    /// Runs with `CLAUDE_CONFIG_DIR` set to `dir`, whatever the agent's own environment says.
    pub cli: ClaudeCli,
    /// What a view runs to attach to one of its sessions.
    pub attach_cmd: String,
}

/// Every profile's sessions, as one listing.
#[derive(Debug, Default)]
pub struct Listing {
    /// Each tagged with its profile; ids listed by two profiles are left out.
    pub sessions: Vec<SessionInfo>,
    /// Profiles whose folder isn't there (not listed).
    pub missing: Vec<String>,
    /// Profiles whose listing failed this time (their last good one is used, if any).
    pub failed: Vec<String>,
}

/// Every profile this agent serves, the default first, and which profile each session is in.
#[derive(Debug)]
pub struct ProfileSet {
    profiles: Vec<ProfileCli>,
    /// Which profile each session is in, from the newest listing to finish.
    table: Mutex<RouteTable>,
    /// The generation of the next listing to start.
    next_gen: AtomicU64,
    /// Sessions dispatches started (session id → profile id), until listings show them.
    recorded: Mutex<HashMap<String, (String, Instant)>>,
    /// Each profile's last good listing (and its generation), for when one fails.
    last_good: Mutex<HashMap<String, (u64, Vec<SessionInfo>)>>,
    /// Other ids of resumed sessions seen lately (id → the reported one, when), so a view that
    /// keeps naming one doesn't scan the job files every time.
    aliases: Mutex<HashMap<String, (String, Instant)>>,
    /// Pids never listed (the peer stand-ins), see [`ProfileSet::hide_pids`].
    hidden: HiddenPids,
    /// The hooks that wait beside their sessions' question dialogs.
    dialogs: Arc<super::dialogs::Dialogs>,
    /// The hooks that wait beside their sessions' permission prompts.
    prompts: Arc<super::prompts::Prompts>,
}

/// Where [`ProfileSet::list`] gets the pids it leaves out.
type PidSource = Arc<dyn Fn() -> HashSet<u32> + Send + Sync>;

#[derive(Default)]
struct HiddenPids(std::sync::OnceLock<PidSource>);

impl std::fmt::Debug for HiddenPids {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.get().is_some() {
            "HiddenPids(set)"
        } else {
            "HiddenPids(none)"
        })
    }
}

/// The route table of one listing, kept whole: a listing that started earlier but finishes
/// later never replaces a newer one.
#[derive(Debug, Default)]
struct RouteTable {
    generation: u64,
    /// Session id → profile id.
    routes: HashMap<String, String>,
    /// Session ids found in more than one profile: never routed.
    dups: HashSet<String>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl ProfileSet {
    /// One [`ProfileCli`] per [`AgentConfig::profile_dirs`] (with no `claude_profiles`, the dir
    /// `base` resolves), each a copy of `base` pinned to its dir. A command that pins the dir
    /// in a way that can't be rewritten (a wrapper script) serves one profile only; two dirs
    /// with the same id are refused. `home` decides which dir is `default`.
    pub fn new(cfg: &AgentConfig, base: &ClaudeCli, home: &Path) -> anyhow::Result<ProfileSet> {
        // Serving the one profile of old: a dir the command's `env` prefix pins is that profile
        // (it is stripped below and set explicitly), unless a dir is configured.
        let single = base
            .config_dir
            .clone()
            .or_else(|| super::config::prefix_config_dir(&base.argv))
            .unwrap_or_else(|| base.resolved_config_dir());
        let dirs = cfg.profile_dirs(Some(single));
        let argv = without_config_dir(&base.argv);
        if dirs.len() > 1 && is_wrapper(&argv) {
            bail!(
                "a wrapper claude command can serve one profile; list the claude binary itself \
                 to serve several"
            );
        }
        let mut seen = HashSet::new();
        let mut profiles = Vec::with_capacity(dirs.len());
        for (i, dir) in dirs.into_iter().enumerate() {
            let id = Profile::from_dir(&dir, home).id;
            if !seen.insert(id.clone()) {
                bail!(
                    "two configured profiles have the id {id} ({}): give each settings folder \
                     its own name",
                    dir.display()
                );
            }
            let mut cli = base.clone();
            cli.argv = argv.clone();
            cli.config_dir = Some(dir.clone());
            cli.env
                .insert(CONFIG_DIR_VAR.into(), dir.to_string_lossy().into_owned());
            cli.prs = Arc::default();
            // Each forgets what its own listing doesn't name.
            cli.boards = Arc::default();
            cli.dialogs = Arc::default();
            profiles.push(ProfileCli {
                label: Self::label_for(&id, &cfg.profile_labels),
                attach_cmd: super::config::attach_cmd_for(&argv, &dir),
                id,
                dir,
                default: i == 0,
                cli,
            });
        }
        Ok(ProfileSet {
            profiles,
            table: Mutex::default(),
            next_gen: AtomicU64::new(1),
            recorded: Mutex::default(),
            last_good: Mutex::default(),
            aliases: Mutex::default(),
            hidden: HiddenPids::default(),
            dialogs: Arc::default(),
            prompts: Arc::default(),
        })
    }

    pub fn prompts(&self) -> &Arc<super::prompts::Prompts> {
        &self.prompts
    }

    pub fn dialogs(&self) -> &Arc<super::dialogs::Dialogs> {
        &self.dialogs
    }

    /// Leave rows whose process is one of `source()`'s pids out of every listing from now on
    /// (the peer stand-ins: Claude Code doesn't list them today, this keeps it so). Set once;
    /// later calls are ignored.
    pub fn hide_pids(&self, source: PidSource) {
        let _ = self.hidden.0.set(source);
    }

    /// Every profile's sessions, each tagged with its profile (id, label and attach command).
    /// A profile whose folder is gone is reported missing and not run; one whose listing fails
    /// keeps its last good listing. Replaces the route table; a session id seen in two
    /// profiles is logged, left out and refused until a listing shows it in one.
    pub async fn list(&self) -> Listing {
        let generation = self.next_gen.fetch_add(1, Ordering::SeqCst);
        let runs = self.profiles.iter().map(|p| async move {
            if !p.dir.is_dir() {
                return (p, None);
            }
            let res = match p.cli.list().await {
                Ok(list) => Ok(list),
                Err(e) => Err((e, self.last_rows(p).await)),
            };
            (p, Some(res))
        });
        let results = futures_util::future::join_all(runs).await;
        let mut out = Listing::default();
        let mut rows: Vec<SessionInfo> = Vec::new();
        {
            let mut last = locked(&self.last_good);
            for (p, res) in results {
                match res {
                    None => {
                        last.remove(&p.id);
                        out.missing.push(p.id.clone());
                    }
                    Some(Ok(mut list)) => {
                        for s in &mut list {
                            s.profile = Some(p.id.clone());
                            s.profile_label = Some(p.label.clone());
                            s.attach_cmd = Some(p.attach_cmd.clone());
                        }
                        if last.get(&p.id).is_none_or(|(g, _)| *g < generation) {
                            last.insert(p.id.clone(), (generation, list.clone()));
                        }
                        rows.extend(list);
                    }
                    Some(Err((e, old))) => {
                        tracing::warn!(profile = %p.id, "claude agents failed: {e:#}");
                        out.failed.push(p.id.clone());
                        rows.extend(old);
                    }
                }
            }
        }
        if let Some(source) = self.hidden.0.get() {
            let hidden = source();
            if !hidden.is_empty() {
                rows.retain(|s| !s.pid.is_some_and(|p| hidden.contains(&p)));
            }
        }
        let mut seen: HashMap<String, String> = HashMap::new();
        let mut dups: HashSet<String> = HashSet::new();
        for s in &rows {
            let profile = s.profile.clone().unwrap_or_default();
            if let Some(other) = seen.insert(s.session_id.clone(), profile.clone()) {
                if other != profile && dups.insert(s.session_id.clone()) {
                    tracing::error!(
                        session = %s.session_id,
                        "a session is listed by more than one profile; refusing it"
                    );
                }
            }
        }
        rows.retain(|s| !dups.contains(&s.session_id));
        let routes: HashMap<String, String> = rows
            .iter()
            .filter_map(|s| Some((s.session_id.clone(), s.profile.clone()?)))
            .collect();
        let listed: HashSet<String> = routes.keys().cloned().collect();
        if self.install(generation, routes, dups) {
            let mut rec = locked(&self.recorded);
            rec.retain(|sid, (_, at)| at.elapsed() < RECORD_TTL && !listed.contains(sid));
        }
        out.sessions = rows;
        out
    }

    /// The last good listing of `p`, but what a board says, and whether it is live, is as its file
    /// is now.
    async fn last_rows(&self, p: &ProfileCli) -> Vec<SessionInfo> {
        let last = || {
            let all = locked(&self.last_good);
            all.get(&p.id).map(|(_, l)| l.clone()).unwrap_or_default()
        };
        let (mut rows, boards, dir) = (last(), p.cli.boards.clone(), p.dir.clone());
        let read = tokio::task::spawn_blocking(move || {
            boards.apply(&dir, &mut rows);
            rows
        });
        read.await.unwrap_or_else(|_| {
            let mut rows = last();
            rows.iter_mut().for_each(|s| s.board = None);
            rows
        })
    }

    /// The profile `session_id` is in: per the latest listing (or a dispatch's record), else
    /// per one fresh listing, else an error. Never the default profile by default.
    pub async fn route(&self, session_id: &str) -> anyhow::Result<&ProfileCli> {
        if let Some(p) = self.lookup(session_id)? {
            return Ok(p);
        }
        self.list().await;
        self.lookup(session_id)?
            .ok_or_else(|| anyhow!("unknown session {session_id}"))
    }

    /// A session to attach to and its profile: from the last good listings, else one fresh
    /// listing. Refused when unknown, listed by two profiles, or its job id is not one that can
    /// go in an argv.
    pub async fn session(&self, session_id: &str) -> anyhow::Result<(SessionInfo, ProfileCli)> {
        let found = match self.last_listed(session_id)? {
            Some(found) => Some(found),
            None => {
                self.list().await;
                self.last_listed(session_id)?
            }
        };
        let (info, p) = found.ok_or_else(|| anyhow!("unknown session {session_id}"))?;
        if !crate::fleet::claude::jobfiles::valid_job_id(&info.job_id) {
            bail!("session {session_id} has no job id that can be attached to");
        }
        Ok((info, p.clone()))
    }

    /// `session_id`'s row and profile in the last good listings, refusing one listed by two
    /// profiles (now or in the route table, as [`Self::route`] does).
    fn last_listed(&self, session_id: &str) -> anyhow::Result<Option<(SessionInfo, &ProfileCli)>> {
        let dup = || {
            anyhow!(
                "session {session_id} is listed by more than one profile; refusing to act on it"
            )
        };
        if locked(&self.table).dups.contains(session_id) {
            return Err(dup());
        }
        let last = locked(&self.last_good);
        let mut hits = self.profiles.iter().filter_map(|p| {
            let (_, rows) = last.get(&p.id)?;
            let row = rows.iter().find(|s| s.session_id == session_id)?;
            Some((row.clone(), p))
        });
        let first = hits.next();
        if hits.next().is_some() {
            return Err(dup());
        }
        Ok(first)
    }

    /// Make the routes of listing `generation` the table, unless a newer listing's already
    /// is. Whether it did.
    fn install(
        &self,
        generation: u64,
        routes: HashMap<String, String>,
        dups: HashSet<String>,
    ) -> bool {
        let mut t = locked(&self.table);
        if generation <= t.generation {
            return false;
        }
        *t = RouteTable {
            generation,
            routes,
            dups,
        };
        true
    }

    fn lookup(&self, session_id: &str) -> anyhow::Result<Option<&ProfileCli>> {
        let listed = {
            let t = locked(&self.table);
            if t.dups.contains(session_id) {
                bail!(
                    "session {session_id} is listed by more than one profile; refusing to act on it"
                );
            }
            t.routes.get(session_id).cloned()
        };
        let id = listed.or_else(|| {
            locked(&self.recorded)
                .get(session_id)
                .filter(|(_, at)| at.elapsed() < RECORD_TTL)
                .map(|(id, _)| id.clone())
        });
        Ok(id.and_then(|id| self.get(&id)))
    }

    /// With several profiles, check that each one's `claude` really lists from its own
    /// folder: a command that pins its own config dir (a wrapper named `claude`) passes the
    /// name check but would run every profile in one. Refused when two profiles list the same
    /// sessions, or a profile lists a session whose job folder is in another served profile and
    /// not its own. A listing that fails proves nothing and is only logged.
    pub async fn verify(&self) -> anyhow::Result<()> {
        if self.profiles.len() < 2 {
            return Ok(());
        }
        let runs = self
            .profiles
            .iter()
            .filter(|p| p.dir.is_dir())
            .map(|p| async move { (p, p.cli.list_without_prs().await) });
        let mut listed: Vec<(&ProfileCli, Vec<SessionInfo>)> = Vec::new();
        for (p, res) in futures_util::future::join_all(runs).await {
            match res {
                Ok(rows) => listed.push((p, rows)),
                Err(e) => tracing::warn!(profile = %p.id, "claude agents failed: {e:#}"),
            }
        }
        let refuse = |p: &ProfileCli, q: &ProfileCli| {
            anyhow!(
                "profile {} lists the sessions of profile {}: the claude command picks its own \
                 config dir (a wrapper?), so it can serve one profile; list the claude binary \
                 itself to serve several",
                p.id,
                q.id
            )
        };
        let ids = |rows: &[SessionInfo]| {
            let mut v: Vec<String> = rows.iter().map(|s| s.session_id.clone()).collect();
            v.sort();
            v
        };
        for (i, (p, rows)) in listed.iter().enumerate() {
            for (q, other) in &listed[i + 1..] {
                if !rows.is_empty() && ids(rows) == ids(other) {
                    return Err(refuse(q, p));
                }
            }
            for s in rows {
                if !crate::fleet::claude::jobfiles::valid_job_id(&s.job_id)
                    || p.dir.join("jobs").join(&s.job_id).is_dir()
                {
                    continue;
                }
                if let Some(q) = self
                    .profiles
                    .iter()
                    .find(|q| q.id != p.id && q.dir.join("jobs").join(&s.job_id).is_dir())
                {
                    return Err(refuse(p, q));
                }
            }
        }
        Ok(())
    }

    /// Each profile for a report, the default first: `versions` and `commands` by profile id,
    /// and whether its settings point at one of the pooltime `endpoints`.
    pub fn infos(
        &self,
        versions: &HashMap<String, Option<String>>,
        commands: &HashMap<String, Vec<CommandInfo>>,
        endpoints: &[String],
    ) -> Vec<ProfileInfo> {
        self.profiles
            .iter()
            .map(|p| {
                let missing = !p.dir.is_dir();
                ProfileInfo {
                    id: p.id.clone(),
                    label: p.label.clone(),
                    default: p.default,
                    pooled: !missing && pooled(&p.dir.join("settings.json"), endpoints),
                    missing,
                    claude_version: versions.get(&p.id).cloned().flatten(),
                    commands: commands.get(&p.id).cloned().unwrap_or_default(),
                    default_model: (!missing)
                        .then(|| default_model(&p.dir.join("settings.json")))
                        .flatten(),
                }
            })
            .collect()
    }

    /// The id this agent reports `session_id` under. A view may hold another id of a resumed
    /// session (the transcript it runs now, from an older agent's report): that maps to the job's
    /// stable id, found in the profiles' job files. An id the route table knows is already the
    /// reported one (nothing read); one no job names is returned as it is.
    pub async fn canonical(&self, session_id: &str) -> String {
        let known = locked(&self.table).routes.contains_key(session_id)
            || locked(&self.recorded).contains_key(session_id);
        if known || session_id.is_empty() {
            return session_id.to_owned();
        }
        if let Some((id, _)) = locked(&self.aliases)
            .get(session_id)
            .filter(|(_, at)| at.elapsed() < ALIAS_TTL)
        {
            return id.clone();
        }
        let dirs: Vec<PathBuf> = self.profiles.iter().map(|p| p.dir.clone()).collect();
        let sid = session_id.to_owned();
        let found = tokio::task::spawn_blocking(move || {
            dirs.iter()
                .find_map(|d| crate::fleet::claude::peek::canonical_session(d, &sid))
        })
        .await
        .ok()
        .flatten();
        match found {
            Some(id) if id != session_id => {
                let mut a = locked(&self.aliases);
                a.retain(|_, (_, at)| at.elapsed() < ALIAS_TTL);
                if a.len() < MAX_ALIASES {
                    a.insert(session_id.to_owned(), (id.clone(), Instant::now()));
                }
                id
            }
            _ => session_id.to_owned(),
        }
    }

    /// `session_id` (a session a dispatch just started) is in profile `profile_id`.
    pub fn record(&self, session_id: &str, profile_id: &str) {
        if self.get(profile_id).is_none() {
            return;
        }
        let mut rec = locked(&self.recorded);
        rec.retain(|_, (_, at)| at.elapsed() < RECORD_TTL);
        rec.insert(
            session_id.to_owned(),
            (profile_id.to_owned(), Instant::now()),
        );
    }

    pub fn default(&self) -> &ProfileCli {
        &self.profiles[0]
    }

    pub fn get(&self, id: &str) -> Option<&ProfileCli> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn all(&self) -> &[ProfileCli] {
        &self.profiles
    }

    #[cfg(test)]
    pub(crate) fn all_mut(&mut self) -> &mut [ProfileCli] {
        &mut self.profiles
    }

    /// The configured name, else `Default` for `default`, else the id without a leading
    /// `claude-`, capitalised (`claude-work` → `Work`).
    pub fn label_for(id: &str, overrides: &BTreeMap<String, String>) -> String {
        if let Some(l) = overrides.get(id).filter(|l| !l.trim().is_empty()) {
            return l.trim().to_owned();
        }
        let base = id
            .strip_prefix("claude-")
            .filter(|b| !b.is_empty())
            .unwrap_or(id);
        let mut chars = base.chars();
        match chars.next() {
            Some(c) => c.to_uppercase().chain(chars).collect(),
            None => id.to_owned(),
        }
    }
}

/// The `model` setting in a profile's `settings.json`, when it has one.
pub fn default_model(settings_json: &Path) -> Option<String> {
    let text = std::fs::read_to_string(settings_json).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("model")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
}

/// Whether the settings file points Claude Code at one of `endpoints` (this machine's pool,
/// the fleet's inference gateway): `env.ANTHROPIC_BASE_URL` alone is read, and nothing of the
/// file is ever logged.
pub fn pooled(settings_json: &Path, endpoints: &[String]) -> bool {
    let Ok(text) = std::fs::read_to_string(settings_json) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let Some(url) = v
        .get("env")
        .and_then(|e| e.get("ANTHROPIC_BASE_URL"))
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    let norm = |u: &str| u.trim().trim_end_matches('/').to_owned();
    let url = norm(url);
    !url.is_empty() && endpoints.iter().any(|e| norm(e) == url)
}

/// The pooltime endpoints a profile may use: this machine's pool (per the config of the
/// pooltime home `pooltime_home`, the agent's own), the fleet's inference gateway recorded
/// at join, the agent's inference relay, and every pool `pooltime agent setup` pointed a profile
/// at.
pub fn pool_endpoints(cfg: &AgentConfig, pooltime_home: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(c) = crate::config::Config::load(&crate::config::Paths::under(pooltime_home)) {
        out.push(crate::claude_code::pool_base_url(&c));
    }
    out.extend(cfg.gateway_url.clone().filter(|u| !u.trim().is_empty()));
    // The inference relay reaches the fleet's pool (any configured port: a profile left on it
    // by a run with the relay on is still the pool's).
    out.push(cfg.inference.relay_url());
    out.extend(setup_endpoints(&pooltime_home.join("fleet")));
    out
}

/// In the fleet dir: the base URLs `pooltime agent setup` wrote into a profile (a JSON list).
/// Kept apart from `agent.toml` because setup may run before the machine joins.
const SETUP_ENDPOINTS: &str = "setup-endpoints.json";
/// Base URLs remembered; the oldest drop first.
const SETUP_ENDPOINTS_MAX: usize = 16;

/// The base URLs `pooltime agent setup` pointed profiles at, oldest first.
pub fn setup_endpoints(fleet_dir: &Path) -> Vec<String> {
    std::fs::read_to_string(fleet_dir.join(SETUP_ENDPOINTS))
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|u| !u.trim().is_empty())
        .collect()
}

/// Remember `url` as a pooltime endpoint (`pooltime agent setup` just pointed a profile at it),
/// so a profile using it counts as pooled.
pub fn record_setup_endpoint(fleet_dir: &Path, url: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    let url = url.trim().trim_end_matches('/');
    if url.is_empty() {
        return Ok(());
    }
    let mut all = setup_endpoints(fleet_dir);
    all.retain(|u| u.trim().trim_end_matches('/') != url);
    all.push(url.to_owned());
    let drop = all.len().saturating_sub(SETUP_ENDPOINTS_MAX);
    all.drain(..drop);
    crate::fsutil::create_private_dir(fleet_dir)
        .with_context(|| format!("create {}", fleet_dir.display()))?;
    let text = serde_json::to_string_pretty(&all)? + "\n";
    crate::fsutil::atomic_write(&fleet_dir.join(SETUP_ENDPOINTS), text.as_bytes(), 0o600)
        .context("record the pool endpoint")
}

/// `argv` without a leading `env`'s `CLAUDE_CONFIG_DIR=` assignment (each profile sets its
/// own), and without the `env` when nothing else is left for it to set.
fn without_config_dir(argv: &[String]) -> Vec<String> {
    let Some((first, rest)) = argv.split_first() else {
        return Vec::new();
    };
    if basename(first) != "env" {
        return argv.to_vec();
    }
    let assigns = rest.iter().take_while(|w| is_assignment(w)).count();
    let kept: Vec<String> = rest[..assigns]
        .iter()
        .filter(|w| !w.starts_with(&format!("{CONFIG_DIR_VAR}=")))
        .cloned()
        .collect();
    let mut out = Vec::with_capacity(argv.len());
    if !kept.is_empty() || assigns == rest.len() {
        out.push(first.clone());
    }
    out.extend(kept);
    out.extend(rest[assigns..].iter().cloned());
    out
}

/// Whether the program `argv` runs (after an `env K=V …` prefix) is something other than
/// `claude` itself, which could pick its own config dir.
fn is_wrapper(argv: &[String]) -> bool {
    let mut words = argv.iter();
    let Some(mut program) = words.next() else {
        return false;
    };
    if basename(program) == "env" {
        match words.find(|w| !is_assignment(w)) {
            Some(p) => program = p,
            None => return true,
        }
    }
    basename(program) != "claude"
}

/// Fail when the command is a wrapper and nothing says which folder it is to use: an Assistant run
/// reads its profile's settings itself, and a wrapper may well run Claude Code in another one.
pub(super) fn assistant_folder(cfg: &AgentConfig) -> anyhow::Result<()> {
    let given = cfg.claude_config_dir.is_some()
        || !cfg.claude_profiles.is_empty()
        || super::config::prefix_config_dir(&cfg.claude).is_some();
    if !given && is_wrapper(&cfg.claude) {
        bail!(
            "the claude command is a wrapper, so the agent can't tell which Claude Code folder it \
             uses: name the folder with `pooltime agent set --claude-config-dir DIR`"
        );
    }
    Ok(())
}

/// Whether `argv` could run Claude Code in another folder than `CLAUDE_CONFIG_DIR` says: a wrapper,
/// or a program that is a script or isn't found, whatever its name.
pub(super) fn may_pick_folder(argv: &[String]) -> bool {
    use std::io::Read;
    let script = |p: &Path| {
        let mut start = [0; 2];
        std::fs::File::open(p)
            .and_then(|mut f| f.read_exact(&mut start))
            .map_or(true, |()| start == *b"#!")
    };
    is_wrapper(argv) || super::update::resolve_program(argv).is_none_or(|p| script(&p))
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Fake profiles in a temp dir and a fake `claude` that logs the `CLAUDE_CONFIG_DIR` it was
/// given; nothing here reads or writes a real profile.
#[cfg(test)]
pub(crate) mod fake {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use super::{AgentConfig, ClaudeCli, ProfileSet};

    /// Logs `dir|cwd|args` per run; `agents` lists `<dir>/agents.json`; `attach` prints its
    /// `TERM_PROGRAM` when `<dir>/attach-env` exists; `--bg` starts the job
    /// named in `<dir>/bg-job` for the session in `<dir>/bg-session`, writing its state.json; `-p`
    /// prints `<dir>/judge-out.json`.
    const SCRIPT: &str = r#"#!/bin/sh
printf '%s|%s|%s\n' "${CLAUDE_CONFIG_DIR-<unset>}" "$PWD" "$*" >> "$FAKE_LOG"
case "$1" in
  --version) echo "2.1.99 (Claude Code)" ;;
  agents) cat "$CLAUDE_CONFIG_DIR/agents.json" 2>/dev/null || { : > "$CLAUDE_CONFIG_DIR/.claude.json"; echo '[]'; } ;;
  -p) cat "$CLAUDE_CONFIG_DIR/judge-out.json" 2>/dev/null ;;
  --bg)
    job=$(cat "$CLAUDE_CONFIG_DIR/bg-job" 2>/dev/null || echo ffff6666)
    mkdir -p "$CLAUDE_CONFIG_DIR/jobs/$job"
    printf '{"sessionId":"%s","name":"new","state":"working","cwd":"%s"}' "$(cat "$CLAUDE_CONFIG_DIR/bg-session" 2>/dev/null || echo ffff6666-0000-0000-0000-00000000000f)" "$PWD" > "$CLAUDE_CONFIG_DIR/jobs/$job/state.json"
    printf 'backgrounded · %s · placed\n  claude agents ...\n' "$job" ;;
  attach)
    [ -f "$CLAUDE_CONFIG_DIR/attach-env" ] && printf 'env TERM_PROGRAM=%s TERM_PROGRAM_VERSION=%s|\n' "${TERM_PROGRAM-<unset>}" "${TERM_PROGRAM_VERSION-<unset>}"
    [ -f "$CLAUDE_CONFIG_DIR/attach-wait" ] && { echo "attached $$."; sleep 20; } ;;
  *) true ;;
esac
"#;

    #[derive(Debug, Clone, PartialEq)]
    pub(crate) struct Call {
        pub dir: String,
        pub cwd: String,
        pub args: String,
    }

    pub(crate) struct FakeProfiles {
        pub tmp: tempfile::TempDir,
        names: Vec<String>,
    }

    impl FakeProfiles {
        /// Profile dirs `names` (e.g. `.claude-a`) under a temp home, each listing no sessions.
        pub fn new(names: &[&str]) -> FakeProfiles {
            Self::in_dir(tempfile::tempdir().unwrap(), names)
        }

        /// [`Self::new`] outside the system temp folder (under the crate's `target/`), where
        /// the agent's file reads don't reach by default.
        pub fn outside_tmp(names: &[&str]) -> FakeProfiles {
            let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
            std::fs::create_dir_all(&base).unwrap();
            Self::in_dir(tempfile::tempdir_in(base).unwrap(), names)
        }

        fn in_dir(tmp: tempfile::TempDir, names: &[&str]) -> FakeProfiles {
            use std::os::unix::fs::PermissionsExt;
            let f = FakeProfiles {
                tmp,
                names: names.iter().map(|n| (*n).to_owned()).collect(),
            };
            for i in 0..names.len() {
                std::fs::create_dir_all(f.dir(i)).unwrap();
                std::fs::write(f.dir(i).join("agents.json"), "[]").unwrap();
            }
            std::fs::create_dir_all(f.root().join("bin")).unwrap();
            std::fs::create_dir_all(f.root().join("fleet")).unwrap();
            let bin = f.root().join("bin/claude");
            std::fs::write(&bin, SCRIPT).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            f
        }

        pub fn root(&self) -> PathBuf {
            self.tmp.path().canonicalize().unwrap()
        }

        pub fn home(&self) -> PathBuf {
            self.root().join("home")
        }

        pub fn dir(&self, i: usize) -> PathBuf {
            self.home().join(&self.names[i])
        }

        pub fn argv(&self) -> Vec<String> {
            vec![self
                .root()
                .join("bin/claude")
                .to_string_lossy()
                .into_owned()]
        }

        pub fn base(&self) -> ClaudeCli {
            let mut cli = ClaudeCli::new(self.argv());
            cli.env.insert(
                "FAKE_LOG".into(),
                self.root().join("calls.log").to_string_lossy().into_owned(),
            );
            cli
        }

        pub fn cfg(&self) -> AgentConfig {
            let mut cfg = AgentConfig::new(
                "https://fleet.invalid".into(),
                "t".into(),
                "m".into(),
                self.root().join("fleet/agent-server.pem"),
            );
            cfg.claude = self.argv();
            cfg.claude_profiles = (0..self.names.len())
                .map(|i| self.dir(i).to_string_lossy().into_owned())
                .collect();
            cfg
        }

        pub fn set(&self) -> ProfileSet {
            ProfileSet::new(&self.cfg(), &self.base(), &self.home()).unwrap()
        }

        /// A script named `claude` that always runs the fake in profile `i`'s dir, whatever
        /// it is given (an opaque wrapper).
        pub fn pinning_wrapper(&self, i: usize) -> String {
            use std::os::unix::fs::PermissionsExt;
            let dir = self.root().join(format!("pin-{i}"));
            std::fs::create_dir_all(&dir).unwrap();
            let bin = dir.join("claude");
            std::fs::write(
                &bin,
                format!(
                    "#!/bin/sh\nCLAUDE_CONFIG_DIR='{}' exec '{}' \"$@\"\n",
                    self.dir(i).display(),
                    self.argv()[0]
                ),
            )
            .unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            bin.to_string_lossy().into_owned()
        }

        pub fn calls(&self) -> Vec<Call> {
            std::fs::read_to_string(self.root().join("calls.log"))
                .unwrap_or_default()
                .lines()
                .map(|l| {
                    let mut p = l.splitn(3, '|');
                    let mut next = || p.next().unwrap_or("").to_owned();
                    Call {
                        dir: next(),
                        cwd: next(),
                        args: next(),
                    }
                })
                .collect()
        }

        /// Profile `i` lists these `(job id, session id, cwd)` sessions.
        pub fn sessions(&self, i: usize, rows: &[(&str, &str, &str)]) {
            let rows: Vec<_> = rows
                .iter()
                .map(|(job, sid, cwd)| {
                    serde_json::json!({
                        "id": job, "sessionId": sid, "name": format!("s-{job}"),
                        "cwd": cwd, "kind": "background", "state": "working",
                    })
                })
                .collect();
            std::fs::write(
                self.dir(i).join("agents.json"),
                serde_json::to_string(&rows).unwrap(),
            )
            .unwrap();
        }

        /// Every file under profile `i`, for byte-for-byte comparisons.
        pub fn snapshot(&self, i: usize) -> BTreeMap<PathBuf, Vec<u8>> {
            fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
                let Ok(rd) = std::fs::read_dir(dir) else {
                    return;
                };
                for e in rd.flatten() {
                    let p = e.path();
                    let meta = std::fs::symlink_metadata(&p).unwrap();
                    if meta.is_dir() {
                        out.insert(p.clone(), Vec::new());
                        walk(&p, out);
                    } else if meta.file_type().is_symlink() {
                        let to = std::fs::read_link(&p).unwrap();
                        out.insert(p, to.to_string_lossy().as_bytes().to_vec());
                    } else {
                        out.insert(p.clone(), std::fs::read(&p).unwrap());
                    }
                }
            }
            let mut out = BTreeMap::new();
            walk(&self.dir(i), &mut out);
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeProfiles;
    use super::*;

    #[tokio::test]
    async fn each_profile_cli_sets_its_own_config_dir() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        // What the agent was started with says otherwise; it must never reach a profile's run.
        let mut base = f.base();
        base.env
            .insert("CLAUDE_CONFIG_DIR".into(), "/conflicting/.claude-z".into());
        base.config_dir = Some("/conflicting/.claude-z".into());
        let set = ProfileSet::new(&f.cfg(), &base, &f.home()).unwrap();
        for p in set.all() {
            p.cli.run(&["--version"], None).await.unwrap();
        }
        let calls = f.calls();
        let dirs: Vec<&str> = calls.iter().map(|c| c.dir.as_str()).collect();
        assert_eq!(
            dirs,
            [f.dir(0).to_str().unwrap(), f.dir(1).to_str().unwrap()],
            "each run carries its own profile's dir, never the agent's"
        );
        assert_eq!(set.default().id, "claude-a");
        assert!(set.default().default && !set.all()[1].default);
        assert_eq!(set.get("claude-b").unwrap().dir, f.dir(1));
        assert!(set.get("claude-c").is_none());
    }

    #[test]
    fn env_prefix_config_dir_is_replaced() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let cfg = f.cfg();
        let bin = f.argv()[0].clone();
        let mut base = f.base();
        base.argv = vec![
            "env".into(),
            "CLAUDE_CONFIG_DIR=/elsewhere".into(),
            "FOO=1".into(),
            bin.clone(),
        ];
        let set = ProfileSet::new(&cfg, &base, &f.home()).unwrap();
        for (i, p) in set.all().iter().enumerate() {
            assert_eq!(p.cli.argv, ["env", "FOO=1", bin.as_str()]);
            let dir = f.dir(i).to_string_lossy().into_owned();
            assert_eq!(p.cli.env.get("CLAUDE_CONFIG_DIR"), Some(&dir));
            assert_eq!(p.cli.resolved_config_dir(), f.dir(i));
        }
        // Only the dir: `env` with nothing else left is dropped.
        base.argv = vec!["env".into(), "CLAUDE_CONFIG_DIR=/x".into(), bin.clone()];
        let set = ProfileSet::new(&cfg, &base, &f.home()).unwrap();
        assert_eq!(set.default().cli.argv, [bin.as_str()]);
    }

    #[tokio::test]
    async fn single_profile_env_prefix_dir_is_kept() {
        let f = FakeProfiles::new(&[".claude-x"]);
        let mut cfg = f.cfg();
        cfg.claude_profiles.clear();
        cfg.claude_config_dir = None;
        let bin = f.argv()[0].clone();
        let mut base = f.base();
        let x = f.dir(0).to_string_lossy().into_owned();
        base.argv = vec!["env".into(), format!("CLAUDE_CONFIG_DIR={x}"), bin.clone()];
        // The agent's own environment says otherwise: the command's dir still wins.
        base.env
            .insert("CLAUDE_CONFIG_DIR".into(), "/elsewhere/.claude-y".into());
        let set = ProfileSet::new(&cfg, &base, &f.home()).unwrap();
        assert_eq!(set.all().len(), 1);
        let p = set.default();
        assert_eq!((p.dir.clone(), p.id.as_str()), (f.dir(0), "claude-x"));
        assert_eq!(p.cli.argv, [bin.as_str()]);
        p.cli.run(&["--version"], None).await.unwrap();
        assert_eq!(
            f.calls()[0].dir,
            x,
            "everything still runs in the prefix's dir"
        );
        // A configured dir wins over the prefix, as before.
        cfg.claude_config_dir = Some("/cfg/.claude-z".into());
        let set = ProfileSet::new(&cfg, &base, &f.home()).unwrap();
        assert_eq!(set.default().dir, PathBuf::from("/cfg/.claude-z"));
    }

    #[tokio::test]
    async fn wrapper_pinning_one_dir_is_refused_at_start() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        f.sessions(0, &[("aaaa1111", SA, "/r")]);
        std::fs::create_dir_all(f.dir(0).join("jobs/aaaa1111")).unwrap();
        // A script named `claude` that sets its own dir: the name check can't see it.
        let mut base = f.base();
        base.argv = vec![f.pinning_wrapper(0)];
        let set = ProfileSet::new(&f.cfg(), &base, &f.home()).unwrap();
        let err = set.verify().await.err().unwrap().to_string();
        assert!(
            err.contains("claude-b") && err.contains("claude-a"),
            "{err}"
        );
        assert!(err.contains("claude binary itself"), "{err}");
        // With one profile there is nothing to mix up.
        let one = FakeProfiles::new(&[".claude-a"]);
        let mut base = one.base();
        base.argv = vec![one.pinning_wrapper(0)];
        let set = ProfileSet::new(&one.cfg(), &base, &one.home()).unwrap();
        set.verify().await.unwrap();
    }

    #[tokio::test]
    async fn distinct_profiles_pass_the_check() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        f.sessions(0, &[("aaaa1111", SA, "/r")]);
        f.sessions(1, &[("bbbb2222", SB, "/r")]);
        std::fs::create_dir_all(f.dir(0).join("jobs/aaaa1111")).unwrap();
        std::fs::create_dir_all(f.dir(1).join("jobs/bbbb2222")).unwrap();
        f.set().verify().await.unwrap();
        // Nothing listed anywhere: nothing to tell them apart by, and nothing wrong either.
        FakeProfiles::new(&[".claude-a", ".claude-b"])
            .set()
            .verify()
            .await
            .unwrap();
    }

    #[test]
    fn wrapper_with_two_profiles_is_refused() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let cfg = f.cfg();
        let mut base = f.base();
        base.argv = vec!["/usr/local/bin/claude-work-wrapper".into()];
        let err = ProfileSet::new(&cfg, &base, &f.home())
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("wrapper"), "{err}");
        base.argv = vec!["env".into(), "X=1".into(), "my-claude".into()];
        assert!(ProfileSet::new(&cfg, &base, &f.home()).is_err());
    }

    #[test]
    fn the_assistant_needs_a_wrappers_folder_named() {
        let f = FakeProfiles::new(&[".claude-a"]);
        let mut cfg = f.cfg();
        cfg.claude_profiles.clear();
        let words = |c: &str| c.split(' ').map(str::to_owned).collect::<Vec<_>>();
        for (claude, wrapper) in [
            ("claude", false),
            ("env X=1 /opt/claude", false),
            ("env CLAUDE_CONFIG_DIR=/a my-wrapper", false),
            ("my-wrapper", true),
            ("sh /opt/claude", true),
            ("env -u NAME X=1 claude", true),
        ] {
            cfg.claude = words(claude);
            cfg.claude_config_dir = None;
            let said = assistant_folder(&cfg).err().map(|e| e.to_string());
            assert_eq!(
                said.is_some_and(|e| e.contains("--claude-config-dir")),
                wrapper,
                "{claude}"
            );
            cfg.claude_config_dir = Some("/a".into());
            assert!(assistant_folder(&cfg).is_ok(), "{claude}");
        }
    }

    #[test]
    fn wrapper_with_one_profile_is_allowed() {
        let f = FakeProfiles::new(&[".claude-a"]);
        let mut base = f.base();
        base.argv = vec!["sh".into(), "/opt/claude-wrapper.sh".into()];
        let set = ProfileSet::new(&f.cfg(), &base, &f.home()).unwrap();
        assert_eq!(set.all().len(), 1);
        let p = set.default();
        // Still told its dir explicitly.
        assert_eq!(
            p.cli.env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            f.dir(0).to_str()
        );
    }

    #[test]
    fn duplicate_profile_ids_are_refused() {
        let f = FakeProfiles::new(&[".claude-a"]);
        let other = f.tmp.path().join("elsewhere/.claude-a");
        let mut cfg = f.cfg();
        cfg.claude_profiles
            .push(other.to_string_lossy().into_owned());
        let err = ProfileSet::new(&cfg, &f.base(), &f.home())
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("claude-a"), "{err}");
    }

    const SA: &str = "aaaa1111-0000-0000-0000-00000000000a";
    const SB: &str = "bbbb2222-0000-0000-0000-00000000000b";

    fn agents_calls(f: &FakeProfiles) -> Vec<String> {
        f.calls()
            .into_iter()
            .filter(|c| c.args.starts_with("agents"))
            .map(|c| c.dir)
            .collect()
    }

    #[tokio::test]
    async fn list_tags_each_session_with_its_profile() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        // Same folder in both profiles.
        f.sessions(0, &[("aaaa1111", SA, "/r/app")]);
        f.sessions(1, &[("bbbb2222", SB, "/r/app")]);
        let set = f.set();
        let l = set.list().await;
        assert!(l.missing.is_empty() && l.failed.is_empty());
        let by = |sid: &str| l.sessions.iter().find(|s| s.session_id == sid).unwrap();
        let (a, b) = (by(SA), by(SB));
        assert_eq!(
            (a.profile.as_deref(), a.profile_label.as_deref()),
            (Some("claude-a"), Some("A"))
        );
        assert_eq!(
            (b.profile.as_deref(), b.profile_label.as_deref()),
            (Some("claude-b"), Some("B"))
        );
        let attach_a = a.attach_cmd.as_deref().unwrap();
        assert!(
            attach_a.starts_with(&format!("env CLAUDE_CONFIG_DIR={} ", f.dir(0).display())),
            "{attach_a}"
        );
        assert!(b
            .attach_cmd
            .as_deref()
            .unwrap()
            .contains(&format!("CLAUDE_CONFIG_DIR={} ", f.dir(1).display())));
        // Each profile was listed through its own dir, once.
        let mut dirs = agents_calls(&f);
        dirs.sort();
        assert_eq!(
            dirs,
            [f.dir(0).to_str().unwrap(), f.dir(1).to_str().unwrap()]
        );
    }

    /// The last good listing stands in then, but a board is as live as its file is now.
    #[tokio::test]
    async fn a_board_goes_stale_while_the_listing_fails() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let set = f.set();
        let all = set.all();
        assert!(!Arc::ptr_eq(&all[0].cli.boards, &all[1].cli.boards));
        f.sessions(0, &[("aaaa1111", SA, "/tmp")]);
        let tmp = f.dir(0).join("jobs/aaaa1111/tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("board.json");
        let text = serde_json::json!({"v": 1, "questions": [{"id": "Q1", "text": "a"}],
            "manages": ["s1"], "covers": [{"session": "s1", "dialog": "d1"}]});
        std::fs::write(&file, text.to_string()).unwrap();
        let seen = async || {
            let l = set.list().await;
            let b = l.sessions[0].board.clone().unwrap();
            let named = (b.manages.len(), b.covers.len());
            (l.failed.len(), b.live, named)
        };
        assert_eq!(seen().await, (0, true, (1, 1)));
        std::fs::write(f.dir(0).join("agents.json"), "junk").unwrap();
        assert_eq!(seen().await, (1, true, (1, 1)));
        let then = std::time::SystemTime::now() - crate::fleet::proto::BOARD_LIVE;
        let file = std::fs::File::options().append(true).open(&file).unwrap();
        file.set_modified(then).unwrap();
        assert_eq!(seen().await, (1, false, (0, 0)));
    }

    #[tokio::test]
    async fn route_relists_once_then_fails_closed() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        f.sessions(0, &[("aaaa1111", SA, "/r")]);
        f.sessions(1, &[("bbbb2222", SB, "/r")]);
        let set = f.set();
        // Nothing listed yet: one listing finds it.
        assert_eq!(set.route(SB).await.unwrap().id, "claude-b");
        assert_eq!(agents_calls(&f).len(), 2);
        assert_eq!(set.route(SA).await.unwrap().id, "claude-a");
        assert_eq!(agents_calls(&f).len(), 2, "known now: no listing");
        // Unknown: one more listing, then an error, never the default profile.
        let err = set.route("cccc3333-0000-0000-0000-00000000000c").await;
        assert_eq!(
            err.err().unwrap().to_string(),
            "unknown session cccc3333-0000-0000-0000-00000000000c"
        );
        assert_eq!(agents_calls(&f).len(), 4);
        // Recorded (a dispatch's new session) routes without a listing.
        set.record("dddd4444-0000-0000-0000-00000000000d", "claude-b");
        assert_eq!(
            set.route("dddd4444-0000-0000-0000-00000000000d")
                .await
                .unwrap()
                .id,
            "claude-b"
        );
        assert_eq!(agents_calls(&f).len(), 4);
        // A session gone from its profile is unknown after the next listing.
        f.sessions(1, &[]);
        set.list().await;
        assert!(set.route(SB).await.is_err());
    }

    #[tokio::test]
    async fn a_resumed_sessions_other_id_maps_to_the_reported_one_and_routes() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let resumed = "bbbb9999-0000-0000-0000-00000000000b";
        let job = f.dir(1).join("jobs/bbbb2222");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            serde_json::json!({"sessionId": SB, "resumeSessionId": resumed}).to_string(),
        )
        .unwrap();
        // `claude agents` lists it under the transcript it runs now; the fleet under its first id.
        f.sessions(1, &[("bbbb2222", resumed, "/r")]);
        let set = f.set();
        let listed = set.list().await;
        assert_eq!(listed.sessions.len(), 1);
        assert_eq!(listed.sessions[0].session_id, SB);
        assert_eq!(set.canonical(SB).await, SB);
        assert_eq!(set.canonical(resumed).await, SB);
        assert_eq!(
            set.route(&set.canonical(resumed).await).await.unwrap().id,
            "claude-b"
        );
        let unknown = "cccc3333-0000-0000-0000-00000000000c";
        assert_eq!(set.canonical(unknown).await, unknown);
    }

    #[tokio::test]
    async fn an_older_listing_never_overwrites_a_newer_route_table() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let set = f.set();
        let routes = |sid: &str, id: &str| HashMap::from([(sid.to_owned(), id.to_owned())]);
        // Listings 1 and 2 start; 2 finishes first, then the slower 1.
        let g1 = set.next_gen.fetch_add(1, Ordering::SeqCst);
        let g2 = set.next_gen.fetch_add(1, Ordering::SeqCst);
        assert!(set.install(g2, routes(SA, "claude-b"), HashSet::new()));
        assert!(!set.install(g1, routes(SA, "claude-a"), HashSet::new()));
        assert_eq!(set.route(SA).await.unwrap().id, "claude-b");
        assert!(!set.install(g1, HashMap::new(), HashSet::from([SA.to_owned()])));
        assert!(
            set.route(SA).await.is_ok(),
            "the old listing's dups don't apply either"
        );
        // A real listing starts after both, so it wins.
        f.sessions(0, &[("aaaa1111", SA, "/r")]);
        set.list().await;
        assert_eq!(set.route(SA).await.unwrap().id, "claude-a");
    }

    #[tokio::test]
    async fn duplicate_session_id_across_profiles_is_dropped_and_unroutable() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        f.sessions(0, &[("aaaa1111", SA, "/r"), ("bbbb2222", SB, "/r")]);
        f.sessions(1, &[("bbbb2222", SB, "/r")]);
        let set = f.set();
        let l = set.list().await;
        let ids: Vec<&str> = l.sessions.iter().map(|s| s.session_id.as_str()).collect();
        assert_eq!(ids, [SA]);
        let err = set.route(SB).await.err().unwrap().to_string();
        assert!(err.contains("more than one profile"), "{err}");
        // A dispatch's record doesn't make it routable either.
        set.record(SB, "claude-a");
        assert!(set.route(SB).await.is_err());
        assert_eq!(set.route(SA).await.unwrap().id, "claude-a");
    }

    #[tokio::test]
    async fn missing_profile_dir_is_reported_and_others_still_list() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        f.sessions(0, &[("aaaa1111", SA, "/r")]);
        f.sessions(1, &[("bbbb2222", SB, "/r")]);
        let set = f.set();
        assert_eq!(set.list().await.sessions.len(), 2);
        std::fs::remove_dir_all(f.dir(1)).unwrap();
        let l = set.list().await;
        assert_eq!(l.missing, ["claude-b"]);
        let ids: Vec<&str> = l.sessions.iter().map(|s| s.session_id.as_str()).collect();
        assert_eq!(ids, [SA], "its sessions vanish, the others stay");
        assert!(set.route(SB).await.is_err());
        assert_eq!(set.route(SA).await.unwrap().id, "claude-a");
        // Never run in a dir that isn't there.
        let before = f.calls().len();
        set.list().await;
        assert!(f.calls()[before..]
            .iter()
            .all(|c| c.dir == f.dir(0).to_str().unwrap()));
    }

    #[tokio::test]
    async fn profile_list_drops_standin_pids() {
        let f = FakeProfiles::new(&[".claude-a"]);
        let rows = serde_json::json!([
            {"id": "aaaa1111", "sessionId": SA, "name": "real", "cwd": "/r", "kind": "background",
             "state": "working", "pid": 4001},
            {"id": "bbbb2222", "sessionId": SB, "name": "stand-in", "cwd": "/r",
             "kind": "background", "state": "working", "pid": 4002},
        ]);
        std::fs::write(f.dir(0).join("agents.json"), rows.to_string()).unwrap();
        let set = f.set();
        assert_eq!(set.list().await.sessions.len(), 2);
        set.hide_pids(Arc::new(|| HashSet::from([4002])));
        let l = set.list().await;
        let ids: Vec<&str> = l.sessions.iter().map(|s| s.session_id.as_str()).collect();
        assert_eq!(ids, [SA]);
        assert!(
            set.route(SB).await.is_err(),
            "a stand-in is never routed to"
        );
    }

    #[test]
    fn pooled_true_for_local_pool_or_gateway_url_only() {
        let d = tempfile::tempdir().unwrap();
        let settings = d.path().join("settings.json");
        let endpoints = [
            "http://127.0.0.1:3456".to_string(),
            "https://fleet.example.test/inference".to_string(),
        ];
        let with = |url: &str| {
            std::fs::write(
                &settings,
                serde_json::json!({"env": {"ANTHROPIC_BASE_URL": url}}).to_string(),
            )
            .unwrap();
            pooled(&settings, &endpoints)
        };
        assert!(with("http://127.0.0.1:3456"));
        assert!(
            with("http://127.0.0.1:3456/"),
            "a trailing slash is the same"
        );
        assert!(with("https://fleet.example.test/inference"));
        assert!(!with("https://api.example.test"));
        assert!(!with("http://127.0.0.1:9999"));
        assert!(!pooled(&d.path().join("missing.json"), &endpoints));
        // An unknown gateway (older install): only the local pool counts.
        std::fs::write(
            &settings,
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://fleet.example.test/inference"}}"#,
        )
        .unwrap();
        assert!(!pooled(&settings, &endpoints[..1]));
    }

    #[test]
    fn a_pool_agent_setup_pointed_a_profile_at_counts_as_pooled() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("pooltime");
        let fleet = home.join("fleet");
        let settings = d.path().join("settings.json");
        std::fs::write(
            &settings,
            r#"{"env":{"ANTHROPIC_BASE_URL":"http://pool.example.lan:3460/"}}"#,
        )
        .unwrap();
        let cfg = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        assert!(!pooled(&settings, &pool_endpoints(&cfg, &home)));

        record_setup_endpoint(&fleet, "http://pool.example.lan:3460").unwrap();
        // Recording it again keeps one copy.
        record_setup_endpoint(&fleet, "http://pool.example.lan:3460/").unwrap();
        assert_eq!(setup_endpoints(&fleet), ["http://pool.example.lan:3460"]);
        assert!(pooled(&settings, &pool_endpoints(&cfg, &home)));
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(fleet.join(SETUP_ENDPOINTS))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);

        // Only the newest few are kept.
        for i in 0..SETUP_ENDPOINTS_MAX {
            record_setup_endpoint(&fleet, &format!("http://pool-{i}.example.lan")).unwrap();
        }
        let all = setup_endpoints(&fleet);
        assert_eq!(all.len(), SETUP_ENDPOINTS_MAX);
        assert!(!all.iter().any(|u| u.contains("pool.example.lan:3460")));
    }

    #[test]
    fn a_profile_on_the_inference_relay_counts_as_pooled() {
        let d = tempfile::tempdir().unwrap();
        let settings = d.path().join("settings.json");
        std::fs::write(
            &settings,
            r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:3466"}}"#,
        )
        .unwrap();
        let mut cfg = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        let home = d.path().join("pooltime");
        assert!(pooled(&settings, &pool_endpoints(&cfg, &home)));
        cfg.inference.port = 3999;
        assert!(!pooled(&settings, &pool_endpoints(&cfg, &home)));
    }

    #[test]
    fn pooled_check_ignores_other_settings_keys() {
        let d = tempfile::tempdir().unwrap();
        let settings = d.path().join("settings.json");
        let endpoints = ["http://127.0.0.1:3456".to_string()];
        for body in [
            r#"{"env":{"OTHER_URL":"http://127.0.0.1:3456"}}"#,
            r#"{"ANTHROPIC_BASE_URL":"http://127.0.0.1:3456"}"#,
            r#"{"apiKeyHelper":"http://127.0.0.1:3456","env":{}}"#,
            r#"{"env":{"ANTHROPIC_BASE_URL":null}}"#,
            r#"{"env":"http://127.0.0.1:3456"}"#,
            "not json http://127.0.0.1:3456",
        ] {
            std::fs::write(&settings, body).unwrap();
            assert!(!pooled(&settings, &endpoints), "{body}");
        }
        assert!(!pooled(&settings, &[]));
    }

    #[tokio::test]
    async fn report_lists_every_profile_with_default_first() {
        let f = FakeProfiles::new(&[".claude-work", ".claude-b"]);
        std::fs::write(
            f.dir(1).join("settings.json"),
            r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:3456"}}"#,
        )
        .unwrap();
        let set = f.set();
        let mut versions = HashMap::new();
        versions.insert("claude-work".to_string(), Some("2.1.99".to_string()));
        let mut commands = HashMap::new();
        commands.insert(
            "claude-b".to_string(),
            vec![crate::fleet::proto::CommandInfo {
                name: "only-b".into(),
                kind: "skill".into(),
                ..Default::default()
            }],
        );
        let endpoints = ["http://127.0.0.1:3456".to_string()];
        let infos = set.infos(&versions, &commands, &endpoints);
        let ids: Vec<&str> = infos.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["claude-work", "claude-b"]);
        let (w, b) = (&infos[0], &infos[1]);
        assert!(w.default && !b.default);
        assert_eq!((w.label.as_str(), b.label.as_str()), ("Work", "B"));
        assert!(!w.pooled && b.pooled);
        assert_eq!(w.claude_version.as_deref(), Some("2.1.99"));
        assert!(w.commands.is_empty());
        assert_eq!(b.commands[0].name, "only-b");
        assert!(!w.missing && !b.missing);
        std::fs::remove_dir_all(f.dir(1)).unwrap();
        let infos = set.infos(&versions, &commands, &endpoints);
        assert!(infos[1].missing && !infos[1].pooled);
        // In the report: the machine's command is the default profile's.
        let mut r = crate::fleet::proto::MachineReport::default();
        super::super::report::add_profiles(&mut r, &set, infos);
        assert_eq!(r.profiles.len(), 2);
        assert_eq!(
            r.claude_cmd.as_deref(),
            Some(set.default().attach_cmd.as_str())
        );
        assert!(r.claude_cmd.unwrap().contains(".claude-work"));
    }

    #[test]
    fn labels_derive_and_override() {
        let none = BTreeMap::new();
        assert_eq!(ProfileSet::label_for("claude-work", &none), "Work");
        assert_eq!(ProfileSet::label_for("claude-personal", &none), "Personal");
        assert_eq!(ProfileSet::label_for("default", &none), "Default");
        assert_eq!(ProfileSet::label_for("other", &none), "Other");
        let mut over = BTreeMap::new();
        over.insert("claude-work".to_string(), "Office".to_string());
        assert_eq!(ProfileSet::label_for("claude-work", &over), "Office");
        // The default profile's id from the home dir.
        let f = FakeProfiles::new(&[".claude"]);
        let set = f.set();
        assert_eq!(
            (set.default().id.as_str(), set.default().label.as_str()),
            ("default", "Default")
        );
    }
}
