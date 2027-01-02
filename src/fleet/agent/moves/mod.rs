//! The moves of sessions this agent is part of, either side ([`AgentMove`]), kept on disk so
//! a restarted agent reports them again (the server re-sends its commands and expects every
//! move an agent holds in its report) and carries on.
//!
//! While a source's move of a session is unfinished the session is marked as moving
//! ([`crate::fleet::claude::lock::set_moving`]): stops, removals and rewinds are refused, replies
//! still go through until the move stops it. While any move here is unfinished, updates of the
//! agent wait ([`super::update::Shared::hold_move`]).
//!
//! The drivers ([`source`], [`target`]) run each move's steps in the background, started by the
//! server's commands ([`MoveCtx`]); progress goes out in the agent's report.

pub mod check;
pub mod conversation;
pub mod crons;
pub mod git;
pub mod gitssh;
pub mod home;
pub mod inbox;
pub mod jobtmp;
pub mod looked;
pub mod pack;
pub mod record;
pub mod restore;
pub mod secrets;
pub mod ship;
pub mod source;
pub mod target;
pub mod transfer;
pub mod tree;
pub mod verify;

#[cfg(test)]
mod driver_tests;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use tokio::sync::Notify;

pub use record::AgentMove;

pub use super::runner::Link;
use super::update::{MoveGuard, Shared};
use crate::fleet::claude::{lock, ClaudeCli};
use crate::fleet::proto::{MoveProgress, MoveSide, MoveStep};

/// How long a finished move is kept (and reported) before it is forgotten.
pub const KEEP_FINISHED: Duration = Duration::from_secs(7 * 24 * 3600);

/// `p` is relative and has only plain components (no `..`, no root, not empty).
pub(crate) fn clean_rel(p: &Path) -> bool {
    !p.as_os_str().is_empty()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Create `dir` and its missing parents 0700, leaving existing folders as they are (unlike
/// [`crate::fleet::tls::create_private_dir`], which also tightens them: wrong for folders of
/// Claude Code's config dir).
pub(crate) fn create_dirs(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

/// The records' folder in the agent's folder.
pub(crate) const DIR: &str = "moves";

struct Held {
    rec: AgentMove,
    /// Holds updates while the move is unfinished.
    _hold: Option<MoveGuard>,
}

pub struct Moves {
    dir: PathBuf,
    updates: Arc<Shared>,
    held: Mutex<BTreeMap<String, Held>>,
    /// Held from a record's change in memory to its write, so that the disk gets them in the same
    /// order: a move's driver and the server's command for it both keep its record. Taken before
    /// `held`.
    writing: Mutex<()>,
}

impl Moves {
    /// The records in `state_dir` (the agent's folder): the finished ones older than
    /// [`KEEP_FINISHED`] are forgotten, the unfinished ones mark their session and hold updates
    /// again.
    pub fn load(state_dir: &Path, updates: Arc<Shared>) -> Moves {
        let moves = Moves {
            dir: state_dir.join(DIR),
            updates,
            held: Mutex::new(BTreeMap::new()),
            writing: Mutex::new(()),
        };
        {
            let mut held = moves.lock();
            for rec in record::load_all(&moves.dir) {
                moves.apply(&mut held, rec);
            }
        }
        moves.prune(KEEP_FINISHED, SystemTime::now());
        moves
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Held>> {
        self.held.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Keep `m` (replacing the move's earlier record): in memory at once, then on disk (and
    /// forget the finished moves past [`KEEP_FINISHED`]); the error says when the disk write failed (or the id is not one a move has).
    pub fn put(&self, m: &AgentMove) -> Result<()> {
        if !record::valid_id(&m.id) {
            anyhow::bail!("not a move id");
        }
        let saved = {
            let _writing = self.writing.lock().unwrap_or_else(|p| p.into_inner());
            self.apply(&mut self.lock(), m.clone());
            record::save(&self.dir, m)
        };
        self.prune(KEEP_FINISHED, SystemTime::now());
        saved
    }

    /// Hold `rec`, and mark its session and hold updates as its step says.
    fn apply(&self, held: &mut BTreeMap<String, Held>, rec: AgentMove) {
        let hold = (!rec.finished()).then(|| self.updates.hold_move());
        let sid = rec.session_id.clone();
        held.insert(rec.id.clone(), Held { rec, _hold: hold });
        match marked(held, &sid) {
            Some(r) => {
                lock::set_moving(&sid, &r.peer);
                if !matches!(r.step, MoveStep::Requested | MoveStep::WindingDown) {
                    lock::set_move_stopped(&sid);
                }
            }
            None => lock::clear_moving(&sid),
        }
    }

    pub fn get(&self, id: &str) -> Option<AgentMove> {
        self.lock().get(id).map(|h| h.rec.clone())
    }

    /// Whether the session of move `id` (this machine its source) came back here with a newer
    /// move that started it here, or began to.
    pub fn came_back(&self, id: &str) -> bool {
        let held = self.lock();
        held.get(id).is_some_and(|h| came_back(&held, &h.rec))
    }

    /// Whether any move held here still needs the server's commands: an unfinished one, or a
    /// target whose start failed after the commit and can still be tried again (its manifest is
    /// kept until the session runs).
    pub fn any_unfinished(&self) -> bool {
        self.lock().values().any(|h| {
            !h.rec.finished()
                || (h.rec.side == MoveSide::Target
                    && h.rec.step == MoveStep::Failed
                    && self
                        .dir
                        .join(format!("{}.manifest.json", h.rec.id))
                        .is_file())
        })
    }

    /// The machine `session_id` is being moved to from here, while it is.
    pub fn moving(&self, session_id: &str) -> Option<String> {
        marked(&self.lock(), session_id).map(|r| r.peer.clone())
    }

    /// Every unfinished move held (an agent's start carries them on).
    pub fn unfinished(&self) -> Vec<AgentMove> {
        self.lock()
            .values()
            .filter(|h| !h.rec.finished())
            .map(|h| h.rec.clone())
            .collect()
    }

    /// Let go of the old copies kept after a cleanup gave up whose job is gone now (the owner
    /// removed it): the session is no longer marked, and the report says the copy is gone from
    /// `machine`, this one.
    pub fn sweep_kept(&self, machine: &str) {
        let gone: Vec<AgentMove> = self
            .lock()
            .values()
            .map(|h| &h.rec)
            .filter(|r| r.kept && r.kept_job.as_deref().is_none_or(|j| !j.is_dir()))
            .cloned()
            .collect();
        for mut rec in gone {
            rec.kept = false;
            rec.kept_job = None;
            // The folder kept for its files is still there, `claude rm` or not.
            let left = rec.folder_stays.as_deref().map(|n| format!("; {n}"));
            rec.detail = Some(server_note(&format!(
                "old copy removed from {machine}{}",
                left.unwrap_or_default()
            )));
            rec.updated_at = SystemTime::now();
            if let Err(e) = self.put(&rec) {
                tracing::warn!(move_id = %rec.id, "{e:#}");
            }
        }
    }

    /// The moves held that are over here, whichever way they went (their ids).
    pub fn finished(&self) -> std::collections::BTreeSet<String> {
        let held = self.lock();
        let over = held.values().filter(|h| h.rec.finished());
        over.map(|h| h.rec.id.clone()).collect()
    }

    /// Every move held, for the report (by move id, so an unchanged set reads the same).
    pub fn progress(&self) -> Vec<MoveProgress> {
        self.lock().values().map(|h| h.rec.progress()).collect()
    }

    /// Forget the finished moves last changed more than `keep` before `now`.
    /// The folders that go with them are renamed out of the way under the lock
    /// ([`inbox::tomb`]) and removed once it is let go: off the async runtime when called on one.
    pub fn prune(&self, keep: Duration, now: SystemTime) {
        let mut gone = Vec::new();
        let pushed: std::collections::BTreeSet<String>;
        {
            let mut held = self.lock();
            let old: Vec<String> = held
                .values()
                .filter(|h| {
                    h.rec.finished()
                        && !h.rec.kept
                        && now.duration_since(h.rec.updated_at).unwrap_or_default() > keep
                })
                .map(|h| h.rec.id.clone())
                .collect();
            for id in old {
                held.remove(&id);
                gone.extend(
                    record::remove(&self.dir, &id)
                        .iter()
                        .filter_map(|p| inbox::tomb(p)),
                );
            }
            // Files a source sent with rsync for a move this agent never heard of.
            if let Some(state) = self.dir.parent() {
                gone.extend(inbox::orphans(state, &|id| held.contains_key(id), now));
            }
            pushed = held.keys().cloned().collect();
        }
        // Commits a source pushed for a move this agent never heard of.
        if let Some(state) = self.dir.parent() {
            let held = |id: &str| pushed.contains(id);
            gitssh::orphan_pushes(state, &held, inbox::ORPHAN_AFTER, now);
        }
        if !gone.is_empty() {
            remove_dirs(gone);
        }
    }
}

/// Remove the folders `dirs`: on a blocking thread when called on the async runtime (they
/// may be big), else here.
fn remove_dirs(dirs: Vec<PathBuf>) {
    let rm = move || dirs.iter().for_each(|d| _ = std::fs::remove_dir_all(d));
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => drop(rt.spawn_blocking(rm)),
        Err(_) => rm(),
    }
}

/// A profile a move acts in.
#[derive(Clone, Debug)]
pub struct MoveProfile {
    pub id: String,
    /// Its Claude Code folder.
    pub dir: PathBuf,
    pub cli: ClaudeCli,
}

/// How long the drivers wait, and how often they look.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// The longest a session may take to wind down before the move fails.
    pub wind_down: Duration,
    /// How often a winding-down session is looked at.
    pub poll: Duration,
    /// How long a session has to sit idle after its handover before the move goes on without Claude Code's
    /// word that its turn is over.
    pub unsaid: Duration,
    /// How long a resumed session may take to read its first message, each time.
    pub first: Duration,
    /// How often that is looked for.
    pub first_poll: Duration,
    /// How long a resumed session's schedules may take to come back, each time.
    pub verify: Duration,
    /// How often they are looked for.
    pub verify_poll: Duration,
    /// How many times the source's cleanup is tried before the old copy is kept for the owner
    /// to remove by hand.
    pub cleanup_tries: u32,
    /// The wait before the cleanup's second try; doubled before each later one.
    pub cleanup_backoff: Duration,
    /// How long a target waits for the source to put the commits on the git remote
    /// ([`crate::fleet::proto::Command::MoveGitPush`]) before it takes the pack's bundle.
    pub git_answer_wait: Duration,
    /// The biggest pack ([`pack::PACK_MAX`], the server's limit; smaller in tests).
    pub pack_max: u64,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            wind_down: Duration::from_secs(10 * 60),
            poll: Duration::from_secs(5),
            unsaid: Duration::from_secs(30),
            // Claude Code starts one whose process ended again after 10 s.
            first: Duration::from_secs(60),
            first_poll: Duration::from_millis(500),
            verify: Duration::from_secs(90),
            verify_poll: Duration::from_secs(3),
            // Three tries over about a minute (20 s, then 40 s).
            cleanup_tries: 3,
            cleanup_backoff: Duration::from_secs(20),
            // Longer than the source may take to answer, so the target never gives up on a
            // push still under way.
            git_answer_wait: gitssh::ANSWER_WITHIN,
            pack_max: pack::PACK_MAX,
        }
    }
}

/// The configured repos (name to folder), read when a target needs one.
pub type RepoList = Box<dyn Fn() -> BTreeMap<String, String> + Send + Sync>;

/// Whether this machine's config sync is on (as `agent.toml` says now; a blocking call).
pub type MemorySyncs = Arc<dyn Fn() -> bool + Send + Sync>;

/// Reads Bitwarden's Deploy collection here (a blocking call), for the keys of the env files in a
/// moved session's checkout.
pub type DeployRead = Arc<dyn Fn() -> Result<crate::secrets::Entries> + Send + Sync>;

/// [`DeployRead`] through `pooltime secrets`' login in `home` (`~/.pooltime/secrets/creds`),
/// waiting at most `lock_wait` for another `bw` user.
pub fn deploy_reader_with(home: &Path, lock_wait: Duration) -> DeployRead {
    let home = home.to_path_buf();
    Arc::new(move || {
        use crate::secrets::{bw, store::creds_path, BwSource, CredStore, FileStore, SecretSource};
        let creds = FileStore::new(creds_path(&home)).load()?.with_context(|| {
            "this machine has no Bitwarden login for the fleet: run pooltime secrets setup here"
        })?;
        BwSource::new(bw::state_dir(&home), creds)?
            .reload_from(creds_path(&home))
            .with_lock_wait(lock_wait)
            .entries(crate::secrets::DEPLOY)
    })
}

/// [`deploy_reader_with`] for the agent whose agent.toml was read from `loaded_from`, its state
/// in `state_dir`: the login in this user's own home only, and only for an agent.toml read
/// from there ([`crate::secrets::home::agent_login_home`]).
fn deploy_reader_for(
    loaded_from: Option<PathBuf>,
    state_dir: &Path,
    lock_wait: Duration,
) -> DeployRead {
    let state_dir = state_dir.to_path_buf();
    Arc::new(move || {
        let home = crate::secrets::home::agent_login_home(loaded_from.as_deref(), &state_dir)?;
        deploy_reader_with(&home, lock_wait)()
    })
}

/// A move's restore running: its stop flag, and a lock held while it runs.
#[derive(Default)]
struct Restoring {
    stop: Arc<std::sync::atomic::AtomicBool>,
    lock: Arc<tokio::sync::Mutex<()>>,
}

/// What the move drivers work with.
pub struct MoveCtx {
    pub moves: Arc<Moves>,
    pub link: Link,
    /// This machine's name in the fleet.
    pub machine: String,
    /// The agent's folder (records, packs while they are in use).
    pub state_dir: PathBuf,
    /// The home folder (for profiles' `.claude.json`).
    pub home: PathBuf,
    /// Where a repo the target lacks is cloned.
    pub clone_root: PathBuf,
    pub repos: RepoList,
    /// The profiles served here, the default one first.
    pub profiles: Vec<MoveProfile>,
    /// Makes the agent report now.
    pub nudge: Arc<Notify>,
    pub timing: Timing,
    /// The peers manager, when peers are on here: a moved session's stand-in goes before the
    /// session is resumed here.
    pub peers: Option<Arc<super::peers::PeerManager>>,
    /// The driver running for each move, by move id.
    active: Mutex<HashMap<String, tokio::task::AbortHandle>>,
    /// Held while a pack is made (in a blocking task an abort can't stop): an abort cleans up
    /// after it.
    pub(crate) packing: Arc<tokio::sync::Mutex<()>>,
    /// Held while a conversation is put in a profile (a blocking task too): an abort takes it
    /// out only after.
    pub(crate) installing: Arc<tokio::sync::Mutex<()>>,
    /// Each move's restore of its checkout's env keys running (in a blocking task an abort
    /// can't stop): an abort tells it to stop ([`MoveCtx::stop_restore`]), waits for it, then
    /// undoes it.
    restores: Mutex<HashMap<String, Restoring>>,
    /// Where the keys of a moved checkout's env files come from here.
    pub deploy: DeployRead,
    /// The hooks beside the sessions' permission prompts: let go when a move stops a session.
    pub prompts: Arc<super::prompts::Prompts>,
    /// Deploy read by a source's check to compare the checkout's env keys with: never waits for
    /// another `bw` user.
    pub deploy_compare: DeployRead,
    /// How a source sends a move's files with rsync over fleet SSH; `None` (no shells here,
    /// rsync or ssh missing): always the pack.
    pub ship: Option<Arc<ship::Ship>>,
    /// The move checks running here ([`check::Running`]).
    pub checks: check::Running,
    /// Whether config sync carries the default profile's project memory here (a move carries
    /// none): the check says so when it doesn't.
    pub memory_syncs: MemorySyncs,
}

impl MoveCtx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        moves: Arc<Moves>,
        link: Link,
        machine: String,
        state_dir: PathBuf,
        home: PathBuf,
        clone_root: PathBuf,
        repos: RepoList,
        profiles: Vec<MoveProfile>,
        nudge: Arc<Notify>,
    ) -> MoveCtx {
        // Until [`MoveCtx::with_login_from`] says where agent.toml was read: none.
        let (deploy, deploy_compare) = (
            deploy_reader_for(None, &state_dir, crate::secrets::bw::LOCK_WAIT),
            deploy_reader_for(None, &state_dir, Duration::ZERO),
        );
        MoveCtx {
            moves,
            link,
            machine,
            state_dir,
            clone_root,
            repos,
            profiles,
            nudge,
            timing: Timing::default(),
            peers: None,
            active: Mutex::new(HashMap::new()),
            packing: Arc::default(),
            installing: Arc::default(),
            restores: Mutex::default(),
            deploy,
            prompts: Arc::default(),
            deploy_compare,
            ship: None,
            checks: check::Running::default(),
            memory_syncs: Arc::new(|| true),
            home,
        }
    }

    /// Let the hooks of `prompts` go for a session a move stops.
    pub fn with_prompts(mut self, prompts: Arc<super::prompts::Prompts>) -> MoveCtx {
        self.prompts = prompts;
        self
    }

    /// Deploy keys through the login, for an agent whose agent.toml was read from
    /// `loaded_from` ([`crate::fleet::agent::config::AgentConfig::loaded_from`]).
    pub fn with_login_from(mut self, loaded_from: Option<PathBuf>) -> MoveCtx {
        self.deploy = deploy_reader_for(
            loaded_from.clone(),
            &self.state_dir,
            crate::secrets::bw::LOCK_WAIT,
        );
        self.deploy_compare = deploy_reader_for(loaded_from, &self.state_dir, Duration::ZERO);
        self
    }

    /// The profile `id` (the default one for `None`).
    pub fn profile(&self, id: Option<&str>) -> Result<&MoveProfile> {
        match id {
            Some(id) => self
                .profiles
                .iter()
                .find(|p| p.id == id)
                .with_context(|| format!("profile {id} isn't served on {}", self.machine)),
            None => self.profiles.first().context("no profile is served here"),
        }
    }

    /// Start move `id`'s restore: its stop flag, and the guard an abort waits for (held until
    /// the restore ends). No wait: nothing can cut in before the blocking task starts.
    pub(crate) fn restore_begin(
        &self,
        id: &str,
    ) -> (
        Arc<std::sync::atomic::AtomicBool>,
        tokio::sync::OwnedMutexGuard<()>,
    ) {
        let r = Restoring::default();
        let guard = r.lock.clone().try_lock_owned().expect("a new lock is free");
        let stop = r.stop.clone();
        self.restores
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.to_owned(), r);
        (stop, guard)
    }

    /// Tell move `id`'s restore, if one runs, to stop before its next file, and wait until it
    /// has.
    pub(crate) async fn stop_restore(&self, id: &str) {
        let lock = {
            let map = self.restores.lock().unwrap_or_else(|p| p.into_inner());
            map.get(id).map(|r| {
                r.stop.store(true, std::sync::atomic::Ordering::SeqCst);
                r.lock.clone()
            })
        };
        if let Some(lock) = lock {
            let _ended = lock.lock().await;
        }
    }

    /// Forget move `id`'s restore (it ended).
    pub(crate) fn restore_done(&self, id: &str) {
        self.restores
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
    }

    /// Whether config sync carries the project memory of the sessions in profile `id` here: only
    /// the default profile's, and only when it is on.
    pub async fn memory_syncs_for(&self, id: &str) -> bool {
        if self.profiles.first().is_none_or(|p| p.id != id) {
            return false;
        }
        let syncs = self.memory_syncs.clone();
        tokio::task::spawn_blocking(move || syncs())
            .await
            .unwrap_or(true)
    }

    /// Keep `rec` (stamped now) and report it at once.
    pub fn save(&self, rec: &mut AgentMove) -> Result<()> {
        rec.updated_at = SystemTime::now();
        let saved = self.moves.put(rec);
        self.nudge.notify_one();
        saved.context("saving the move's record")
    }

    /// Report again what this agent holds (a command it has done already came again).
    pub fn report_again(&self) {
        self.nudge.notify_one();
    }

    /// The move's files in the agent's folder: `<state>/moves/<id>.<ext>`.
    pub fn file(&self, id: &str, ext: &str) -> PathBuf {
        self.state_dir.join(DIR).join(format!("{id}.{ext}"))
    }

    /// Whether a driver of move `id` is running.
    pub fn driving(&self, id: &str) -> bool {
        self.active_lock().get(id).is_some_and(|h| !h.is_finished())
    }

    /// Run `driver` for move `id` in the background, unless one is running for it already.
    pub fn spawn<F>(&self, id: &str, driver: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut active = self.active_lock();
        active.retain(|_, h| !h.is_finished());
        if active.contains_key(id) {
            return;
        }
        active.insert(id.to_owned(), tokio::spawn(driver).abort_handle());
    }

    /// Stop move `id`'s running driver, if any, and run `driver` instead once it has stopped.
    pub fn replace<F>(&self, id: &str, driver: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut active = self.active_lock();
        let old = active.remove(id);
        if let Some(old) = &old {
            old.abort();
        }
        let run = async move {
            if let Some(old) = old {
                while !old.is_finished() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            driver.await;
        };
        active.insert(id.to_owned(), tokio::spawn(run).abort_handle());
    }

    fn active_lock(&self) -> MutexGuard<'_, HashMap<String, tokio::task::AbortHandle>> {
        self.active.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Carry on the unfinished moves after the agent started: the source's own steps and cleanups,
/// a target's resume and aborts; and sweep the temporary branches of moves that are over
/// ([`gitssh::sweep`]). A target cut off while unpacking can't carry on (the command
/// with the pack's details is gone): it undoes what it made and fails, so the server aborts the
/// move and the source runs the session again.
pub fn resume(ctx: &Arc<MoveCtx>) {
    // The temporary branches this agent pushed for moves that are over.
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        let c = ctx.clone();
        rt.spawn_blocking(move || {
            let done = |id: &str| c.moves.get(id).is_none_or(|r| r.finished());
            gitssh::sweep(&c.state_dir, &done)
        });
    }
    for rec in ctx.moves.unfinished() {
        match (rec.side, rec.step) {
            (MoveSide::Source, MoveStep::CleaningUp) => source::finish(ctx, &rec.id).map(drop),
            (MoveSide::Source | MoveSide::Target, MoveStep::Aborting) => {
                abort(ctx, &rec.id).map(drop)
            }
            (MoveSide::Source, s) if source::before_upload(s) => source::carry_on(ctx, &rec.id),
            (MoveSide::Target, MoveStep::Resuming) => target::go(ctx, &rec.id).map(drop),
            (MoveSide::Target, s) if target::unpacking(s) => target::cut_off(ctx, &rec.id),
            _ => Ok(()),
        }
        .unwrap_or_else(|e| tracing::warn!(move_id = %rec.id, "carrying a move on: {e:#}"));
    }
}

/// `MoveFinish`: on the source, clean up after the move; on the target, close its record (the
/// server saw the session run here).
pub fn finish(ctx: &Arc<MoveCtx>, id: &str) -> Result<()> {
    match ctx.moves.get(id) {
        Some(r) if r.side == MoveSide::Target => target::close(ctx, id),
        _ => source::finish(ctx, id),
    }
}

/// `MoveAbort`: give the move up on whichever side this agent is. A move it never heard of is
/// kept as aborted, so a late command for it is refused.
pub fn abort(ctx: &Arc<MoveCtx>, id: &str) -> Result<()> {
    abort_because(ctx, id, None)
}

/// [`abort`], the server saying why (a side's failure): the session's note says so.
pub fn abort_because(ctx: &Arc<MoveCtx>, id: &str, reason: Option<&str>) -> Result<()> {
    match ctx.moves.get(id) {
        Some(r) if r.side == MoveSide::Source => source::abort(ctx, id, reason),
        Some(_) => target::abort(ctx, id),
        None => {
            let mut rec = AgentMove::new(id, "", MoveSide::Unknown, "");
            rec.step = MoveStep::Aborted;
            // Files a source sent with rsync before the move was given up, and its commits.
            let _ = std::fs::remove_dir_all(ctx.file(id, inbox::EXT));
            gitssh::forget_push(&ctx.state_dir, id, true);
            ctx.save(&mut rec)
        }
    }
}

/// `git -C dir args…`'s trimmed stdout, or an error with git's first meaningful line.
pub(crate) fn git_out(dir: &Path, args: &[&str]) -> Result<String> {
    let out = crate::fleet::git::command()
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .context("running git (is git installed?)")?;
    if !out.status.success() {
        anyhow::bail!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            said(
                &String::from_utf8_lossy(&out.stderr),
                &String::from_utf8_lossy(&out.stdout)
            )
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The longest line of a command's output a failure says.
const SAID_MAX: usize = 200;

/// What a failed command said, for a failure note: the first meaningful line of its `stderr`
/// (else its `stdout`), trimmed: a git `fatal:` or `error:` line first wherever it is (the
/// `warning:` and `hint:` lines before it skipped), else the first that isn't a hint; that
/// prefix dropped; at most [`SAID_MAX`] characters; `(no output)` when it said nothing.
pub(crate) fn said(stderr: &str, stdout: &str) -> String {
    let lines: Vec<&str> = [stderr, stdout]
        .into_iter()
        .flat_map(str::lines)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let line = lines
        .iter()
        .find_map(|l| {
            l.strip_prefix("fatal: ")
                .or_else(|| l.strip_prefix("error: "))
        })
        .or_else(|| lines.iter().copied().find(|l| !l.starts_with("hint:")));
    match line {
        Some(l) => bounded(l, SAID_MAX),
        None => "(no output)".into(),
    }
}

/// `s`, at most `max` characters (a cut one ends with `…`).
fn bounded(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// The longest failure text a move's record carries to the server (room for the secrets
/// refusal's instructions).
pub const NOTE_MAX: usize = 600;

/// A failure text for the move's record, which the server and the owner's views see: on one
/// line, at most [`NOTE_MAX`] characters, naming no one's folders: this user's home folder said
/// `~` (as rsync's fallback reasons say it), every other absolute path said `<path>`. The
/// session's own note and this agent's log keep the whole text.
pub fn server_note(text: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    server_note_in(text, home.trim_end_matches('/'))
}

fn server_note_in(text: &str, home: &str) -> String {
    let quote = |c: &char| matches!(c, '"' | '\'' | '`');
    let toks: Vec<&str> = text.split_whitespace().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i];
        let mut word = String::new();
        let mut pos = 0;
        // The last word the word's last path runs into.
        let mut j = i;
        // Every path in the word, one after another (`a=/x:/y`).
        while let Some(at) = path_start(t, pos) {
            let lead = &t[pos..at];
            word.push_str(lead);
            // In quotes, the path ends at the closing quote (it may hold spaces); else the next
            // path in the word ends it, at the separator before that.
            let q = lead.chars().rev().find(quote);
            let closed = q.and_then(|q| t[at + 1..].find(q).map(|p| at + 1 + p));
            let next = path_start(t, at + 1).map(|n| n - 1);
            let end = match (closed, next) {
                (Some(c), Some(n)) => Some(c.min(n)),
                (c, n) => c.or(n),
            };
            let path = &t[at..end.unwrap_or(t.len())];
            pos = at + path.len();
            if let Some(rest) = under_home(path, home) {
                // The home folder is said `~`; the rest of a home path may stay (it names
                // nobody).
                word.push('~');
                word.push_str(rest);
                continue;
            }
            word.push_str("<path>");
            if end.is_some() {
                continue;
            }
            // The word's last path is masked to its end: in quotes, to the closing quote in a
            // later word; else to the end of the word and any following words that go on like
            // a path (`My Drive/x`).
            match q {
                Some(q) => {
                    let tail = loop {
                        if j + 1 == toks.len() {
                            break trailing(toks[j]);
                        }
                        j += 1;
                        if let Some(p) = toks[j].find(q) {
                            break toks[j][p..].to_owned();
                        }
                    };
                    word.push_str(&tail);
                }
                None => {
                    let mut tail = trailing(path);
                    while j + 1 < toks.len()
                        && toks[j + 1].contains('/')
                        && path_start(toks[j + 1], 0).is_none()
                    {
                        j += 1;
                        tail = trailing(toks[j]);
                    }
                    word.push_str(&tail);
                }
            }
            pos = t.len();
        }
        word.push_str(&t[pos..]);
        out.push(word);
        i = j + 1;
    }
    bounded(&out.join(" "), NOTE_MAX)
}

/// Where the next absolute path starts in the word `t`, at `from` or after: a `/` at its start
/// or after `=`, `:`, a quote or a bracket (`--git-dir=/x`, `host:/x`, `file:///x`, `"/x"`), or
/// the path of an `ssh://host/x` URL (and the like); not a web URL's `//host/…` nor the `/`
/// inside a name (`origin/main`, `owner/repo`).
fn path_start(t: &str, from: usize) -> Option<usize> {
    let b = t.as_bytes();
    let mut i = from;
    while i < b.len() {
        if b[i] == b'/' {
            let after_sep = i == 0 || b"=:\"'`([<,".contains(&b[i - 1]);
            // `scheme://host/…`: a host follows.
            let url_host = b.get(i + 1) == Some(&b'/') && b.get(i + 2).is_some_and(|c| *c != b'/');
            if after_sep && !url_host {
                return Some(i);
            }
            if after_sep && url_host {
                // A remote machine's path follows the host: said `<path>` too.
                let scheme = t[..i.saturating_sub(1)]
                    .rsplit(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let host_end = t[i + 2..].find('/').map(|k| i + 2 + k);
                if matches!(
                    scheme.as_str(),
                    "ssh" | "git+ssh" | "ssh+git" | "sftp" | "rsync" | "scp"
                ) {
                    if let Some(k) = host_end {
                        return Some(k);
                    }
                }
                // A web URL: past its `//`, its `/`s are the site's own.
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    None
}

/// `path` without the home folder `home` it starts with (as a whole: `/Users/user` is not in
/// `/Users/username`).
fn under_home<'a>(path: &'a str, home: &str) -> Option<&'a str> {
    if home.len() < 2 {
        return None;
    }
    let rest = path.strip_prefix(home)?;
    let whole = rest.chars().next().is_none_or(|c| {
        c == '/'
            || matches!(
                c,
                '"' | '\'' | '`' | ')' | ']' | '>' | ',' | ';' | ':' | '.'
            )
    });
    whole.then_some(rest)
}

/// The punctuation that ends the word `w` (`").`), kept after a masked path.
fn trailing(w: &str) -> String {
    let n = w
        .chars()
        .rev()
        .take_while(|c| {
            matches!(
                c,
                '"' | '\'' | '`' | ')' | ']' | '>' | ',' | ';' | ':' | '.'
            )
        })
        .count();
    w.chars().skip(w.chars().count() - n).collect()
}

/// The unfinished source move of `session_id`, or a done one whose old copy is kept here, while
/// there is one (and the session did not come back here since: see [`came_back`]).
fn marked<'a>(held: &'a BTreeMap<String, Held>, session_id: &str) -> Option<&'a AgentMove> {
    held.values().map(|h| &h.rec).find(|r| {
        r.side == MoveSide::Source
            && r.session_id == session_id
            && (!r.finished() || r.kept)
            && !came_back(held, r)
    })
}

/// Whether the session of the source move `rec` was moved back here by a newer move that
/// started it here (or began to): the old move must then never stop, mark or remove it.
fn came_back(held: &BTreeMap<String, Held>, rec: &AgentMove) -> bool {
    rec.side == MoveSide::Source
        && held.values().map(|h| &h.rec).any(|r| {
            r.id != rec.id
                && r.session_id == rec.session_id
                && r.created_at > rec.created_at
                && r.resumed_here()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(id: &str, sid: &str, step: MoveStep) -> AgentMove {
        let mut m = AgentMove::new(id, sid, MoveSide::Source, "mini-1");
        m.step = step;
        m
    }

    #[test]
    fn a_failure_says_what_the_command_said_on_one_bounded_line() {
        assert_eq!(
            said("\nhint: try this\nfatal: not a git repository\n", "x"),
            "not a git repository"
        );
        // A warning before the error is not what failed.
        assert_eq!(
            said(
                "warning: refname is ambiguous\nerror: pathspec 'x' did not match\n",
                ""
            ),
            "pathspec 'x' did not match"
        );
        assert_eq!(
            said("warning: only a warning\n", ""),
            "warning: only a warning"
        );
        assert_eq!(
            said("  \n", "kept abcd1234: it has changes\n"),
            "kept abcd1234: it has changes"
        );
        assert_eq!(said("", ""), "(no output)");
        let long = said(&"e".repeat(500), "");
        assert_eq!(long.chars().count(), SAID_MAX + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn a_note_for_the_server_names_no_ones_folders() {
        let note = |s: &str| server_note_in(s, "/Users/me");
        assert_eq!(
            note(
                "unpacking failed on mini-1: writing /Users/me/.pooltime/agent/moves/m1.json: \
                  disk full"
            ),
            "unpacking failed on mini-1: writing ~/.pooltime/agent/moves/m1.json: disk full"
        );
        assert_eq!(
            note("reading `/opt/data/x.bin` (in \"/tmp/a b\")\nand more"),
            "reading `<path>` (in \"<path>\") and more"
        );
        assert_eq!(
            note("kept in ~/notes and /Users/me. Also /Users/meg/x."), // pooltime-allow-private: a sibling of the placeholder home
            "kept in ~/notes and ~. Also <path>."
        );
        // Inside a word: after `=`, `:` and in a `file://` URL.
        assert_eq!(
            note("git --git-dir=/srv/repo.git failed"),
            "git --git-dir=<path> failed"
        );
        assert_eq!(note("ssh host:/srv/x failed"), "ssh host:<path> failed");
        assert_eq!(
            note("fetching file:///srv/x.git failed"),
            "fetching file:<path> failed"
        );
        assert_eq!(
            note("--work-tree=/Users/me/app: no"),
            "--work-tree=~/app: no"
        );
        // A path with spaces is masked whole.
        assert_eq!(
            note("copying /Volumes/My Drive/proj/f failed"),
            "copying <path> failed"
        );
        assert_eq!(
            note("reading '/Volumes/My Drive' failed"),
            "reading '<path>' failed"
        );
        // Every path in a word, and the path of an ssh URL.
        assert_eq!(
            note("PATH=/Users/me/bin:/opt/x/bin:/Users/me/y, then"),
            "PATH=~/bin:<path>:~/y, then"
        );
        assert_eq!(note("a=/srv/x:/srv/y"), "a=<path>:<path>");
        assert_eq!(note("(\"/srv/a\",/srv/b)"), "(\"<path>\",<path>)");
        assert_eq!(
            note("cloning ssh://git@host:22/srv/repo.git failed"),
            "cloning ssh://git@host:22<path> failed"
        );
        assert_eq!(note("git+ssh://host/x/y"), "git+ssh://host<path>");
        assert_eq!(note("ssh://host"), "ssh://host");
        // Branch names, remotes and URLs are not paths.
        assert_eq!(
            note("fetching origin/main from https://github.com/owner/repo failed: owner/repo"),
            "fetching origin/main from https://github.com/owner/repo failed: owner/repo"
        );
        let long = note(&"word ".repeat(200));
        assert_eq!(long.chars().count(), NOTE_MAX + 1);
    }

    #[test]
    fn records_survive_reload_and_rebuild_marker() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "moves-test-reload";
        let updates = Arc::new(Shared::default());
        let moves = Moves::load(dir.path(), updates.clone());
        moves
            .put(&source("m-reload", sid, MoveStep::WindingDown))
            .unwrap();
        assert_eq!(moves.moving(sid).as_deref(), Some("mini-1"));
        assert_eq!(lock::moving_to(sid).as_deref(), Some("mini-1"));
        assert!(updates.busy(true).is_some());
        drop(moves);
        assert!(updates.busy(true).is_none());

        // A restart: the process-wide marker is gone, the record brings it back.
        lock::clear_moving(sid);
        let updates = Arc::new(Shared::default());
        let moves = Moves::load(dir.path(), updates.clone());
        assert_eq!(lock::moving_to(sid).as_deref(), Some("mini-1"));
        assert_eq!(moves.moving(sid).as_deref(), Some("mini-1"));
        assert_eq!(
            moves.get("m-reload").map(|m| m.step),
            Some(MoveStep::WindingDown)
        );
        assert!(updates.busy(true).is_some());
        let p = moves.progress();
        assert_eq!(p.len(), 1);
        assert_eq!(
            (p[0].move_id.as_str(), p[0].side),
            ("m-reload", MoveSide::Source)
        );

        // Finishing unmarks the session and lets updates go, but the record stays reported.
        moves.put(&source("m-reload", sid, MoveStep::Done)).unwrap();
        assert_eq!(lock::moving_to(sid), None);
        assert_eq!(moves.moving(sid), None);
        assert!(updates.busy(true).is_none());
        assert_eq!(moves.progress()[0].step, MoveStep::Done);
    }

    /// The driver that says the session runs and the server's word that the move is over come at the
    /// same time: after a restart the agent must not find the older of them.
    #[test]
    fn the_disk_keeps_the_record_that_memory_does() {
        let dir = tempfile::tempdir().unwrap();
        let moves = Moves::load(dir.path(), Arc::default());
        for n in 0..100 {
            let id = format!("m-order{n}");
            let both = std::sync::Barrier::new(2);
            std::thread::scope(|s| {
                for step in [MoveStep::Running, MoveStep::Done] {
                    let (moves, both, id) = (&moves, &both, &id);
                    s.spawn(move || {
                        both.wait();
                        let rec = source(id, &format!("moves-test-order{n}"), step);
                        moves.put(&rec).unwrap();
                    });
                }
            });
            let kept = moves.get(&id).unwrap().step;
            assert_eq!(record::load(&moves.dir, &id).unwrap().step, kept, "{id}");
            lock::clear_moving(&format!("moves-test-order{n}"));
        }
    }

    #[test]
    fn move_capability_stays_for_a_target_that_failed_after_commit() {
        let dir = tempfile::tempdir().unwrap();
        let moves = Moves::load(dir.path(), Arc::new(Shared::default()));
        let mut m = AgentMove::new(
            "m-failed-go",
            "moves-test-failed-go",
            MoveSide::Target,
            "laptop",
        );
        m.step = MoveStep::Failed;
        moves.put(&m).unwrap();
        // Failed before it was ready (no manifest): nothing more comes for it.
        assert!(!moves.any_unfinished());
        // Failed to start after the commit: Go comes again, so `move` must stay advertised.
        std::fs::write(dir.path().join("moves/m-failed-go.manifest.json"), "{}").unwrap();
        assert!(moves.any_unfinished());
        let mut r = crate::fleet::proto::MachineReport::default();
        crate::fleet::agent::report::add_moves(&mut r, moves.progress(), moves.any_unfinished());
        assert!(r.capabilities.iter().any(|c| c == "move"));
    }

    #[test]
    fn a_target_move_holds_updates_without_marking() {
        let dir = tempfile::tempdir().unwrap();
        let sid = "moves-test-target";
        let updates = Arc::new(Shared::default());
        let moves = Moves::load(dir.path(), updates.clone());
        let mut m = AgentMove::new("m-target", sid, MoveSide::Target, "laptop");
        m.step = MoveStep::Cloning;
        moves.put(&m).unwrap();
        assert_eq!(moves.moving(sid), None);
        assert_eq!(lock::moving_to(sid), None);
        assert!(updates.busy(true).is_some());
        // A bad id is refused, and not held.
        assert!(moves
            .put(&source("../m", "moves-test-bad", MoveStep::Packing))
            .is_err());
        assert_eq!(moves.progress().len(), 1);
        assert_eq!(lock::moving_to("moves-test-bad"), None);
    }

    #[test]
    fn finished_records_pruned_after_seven_days() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let old = now - KEEP_FINISHED - Duration::from_secs(60);
        let moves = Moves::load(dir.path(), Arc::new(Shared::default()));
        let mut done = source("m-done-old", "moves-test-prune-1", MoveStep::Done);
        done.updated_at = old;
        let mut fresh = source("m-done-new", "moves-test-prune-2", MoveStep::Failed);
        fresh.updated_at = now - Duration::from_secs(60);
        // Unfinished: kept however old (its driver carries it on or fails it).
        let mut stuck = source("m-stuck", "moves-test-prune-3", MoveStep::Packing);
        stuck.updated_at = old;
        // Files sent with rsync that the old move never took, and its replaced files.
        for d in ["m-done-old.in/home", "m-done-old.replaced"] {
            std::fs::create_dir_all(dir.path().join("moves").join(d)).unwrap();
        }
        // What its start was to have: what the session had said is in both.
        for f in ["m-done-old.manifest.json", "m-done-old.note"] {
            std::fs::write(dir.path().join("moves").join(f), "{}").unwrap();
        }
        for m in [&done, &fresh, &stuck] {
            moves.put(m).unwrap();
        }
        moves.prune(KEEP_FINISHED, now);
        let ids: Vec<String> = moves.progress().into_iter().map(|p| p.move_id).collect();
        assert_eq!(ids, ["m-done-new", "m-stuck"]);
        let left = std::fs::read_dir(dir.path().join("moves")).unwrap();
        let left = left.map(|e| e.unwrap().file_name().into_string().unwrap());
        let left: Vec<String> = left.filter(|f| f.starts_with("m-done-old")).collect();
        assert!(left.is_empty(), "{left:?}");

        // Loading prunes too (a record left by an agent stopped for a week).
        let mut older = source("m-done-older", "moves-test-prune-4", MoveStep::Aborted);
        older.updated_at = old;
        drop(moves);
        record::save(&dir.path().join(DIR), &older).unwrap();
        let again = Moves::load(dir.path(), Arc::new(Shared::default()));
        assert_eq!(again.get("m-done-older"), None);
        assert!(!dir.path().join("moves/m-done-older.json").exists());
        assert!(again.get("m-stuck").is_some());
        lock::clear_moving("moves-test-prune-3");
    }
}
