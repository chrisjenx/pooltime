//! The agent keeps this machine on the fleet's pooltime version: the version its fleet server
//! names in every report's answer ([`FleetUpdate`]), by default the server's own.
//!
//! - **Behind it** (never ahead: an agent newer than the target stays, unless the owner pinned
//!   an older version), the agent installs the target the way pooltime was installed here:
//!   Homebrew runs `brew update` (skipped when `HOMEBREW_NO_AUTO_UPDATE` is set), `brew fetch`
//!   and `brew upgrade chrisjenx/tap/pooltime` (a failed one links the old version back,
//!   [`crate::brew`]); a standalone binary gets the release tarball, checked
//!   against the release's signed `SHA256SUMS` ([`crate::release::ReleaseKeys`]) and run once before it replaces the old one
//!   ([`crate::release`]). A binary this user can't write is reported as needing root; nothing
//!   runs `sudo`. Builds from source never update.
//! - **Then**, run by the launcher ([`crate::fleet::launcher`]), it has the new version started on
//!   standby and hands over to it; the launcher goes back when it doesn't work. A pool service here
//!   follows once the new agent is heard. Without the launcher the pool moves first
//!   (`pooltime update --service-only`, its port stays open) and the agent re-executes itself in
//!   place (same pid, so launchd or systemd see no restart). Sessions keep running: they belong to Claude Code's
//!   own background supervisor, not to the agent.
//! - **When**: a minute after the agent starts, whenever the target changes, and every hour;
//!   while a session is running a turn, a command that changes sessions is running, or a
//!   session is moving (to or from this machine), the update waits (checked every 5 minutes),
//!   for at most 6 hours. So it does while an SSH connection it serves is in use (a copy, a
//!   build; not a terminal left open: [`Shells::in_use`]), as the restart ends it.
//! - **Answers streaming through the agent's inference relay** end with the process, so right
//!   before it re-executes itself (hurried or not) the agent lets them finish, for at most
//!   [`RELAY_DRAIN`]; new requests wait in the relay meanwhile ([`super::inference`]).
//!
//! An older fleet server names no target: the agent then follows the newest release, as agents
//! did before. What happened last is kept in `update.json` beside `agent.toml` and reported to
//! the server ([`MachineUpdate`]).

use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use async_trait::async_trait;
use tokio::sync::Notify;

use crate::brew::Relinked;
use crate::cli::update::{installed_bin, latest_release_tag, this_install, Method, FORMULA};
use crate::fleet::launcher::slots::{self, Slots};
use crate::fleet::proto::{
    ActivityKind, FleetUpdate, MachineUpdate, ReportAnswer, SessionInfo, SessionState,
    SessionStatus, TargetPolicy, UpdateState,
};
use crate::fleet::server::update::FIRST_FOLLOWING_RELEASE;
use crate::fleet::server::InFlight;
use crate::fleet::ssh::host::Shells;
use crate::version::Version;

use super::launched::{Launched, StandBy, Tried};

/// The first release with fleet mode: an older release (a hotfix of an earlier line) would replace
/// the agent with a binary that has no `agent` command.
const FIRST_FLEET_RELEASE: &str = "1.5.0";
const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// While deferred, how often it looks again.
const DEFER_RECHECK: Duration = Duration::from_secs(5 * 60);
/// The longest an update waits for turns to finish. Past it the agent updates anyway: restarting
/// it never stops a session.
const MAX_DEFER: Duration = Duration::from_secs(6 * 60 * 60);
/// The longest a restart waits for the answers streaming through the inference relay. New
/// requests are held meanwhile, so every session on this machine may wait this long: well below
/// the 10 minutes Claude Code waits for an answer to begin.
const RELAY_DRAIN: Duration = Duration::from_secs(5 * 60);
/// After the last relayed answer ended, for its last bytes to leave this process.
const RELAY_FLUSH: Duration = Duration::from_millis(100);
/// How often that wait looks again.
const RELAY_POLL: Duration = Duration::from_millis(100);
/// After a report answer carrying a nudge (`pooltime fleet update`), how long the agent is
/// hurried: it doesn't wait for session turns and retries every [`HURRY_RETRY`]. The server
/// keeps sending the nudge for 30 minutes, so a restarted agent is hurried again at once.
const HURRY_FOR: Duration = Duration::from_secs(10 * 60);
const HURRY_RETRY: Duration = Duration::from_secs(60);
/// `claude update` runs at most this often, when this machine's Claude Code is behind the
/// fleet's newest.
const CLAUDE_UPDATE_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const CLAUDE_UPDATE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const BREW_UPDATE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The download, before anything installed changes.
const BREW_FETCH_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// A prebuilt binary installs in seconds; past this brew is stuck and is ended ([`crate::brew`]).
const BREW_UPGRADE_TIMEOUT: Duration = crate::brew::STUCK_AFTER;
/// How often [`keep_command`] looks.
const COMMAND_EVERY: Duration = Duration::from_secs(60);
/// `pooltime update --service-only`, which waits for the pool supervisor's verdict.
pub const POOL_MOVE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// The last attempt, beside `agent.toml`.
pub const STATE_FILE: &str = "update.json";

/// What a report's answer said about the fleet's version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// The server's target.
    Target(FleetUpdate),
    /// An older server: a `204`, or a body without `update`.
    Older,
    /// The body couldn't be read or decoded: it says nothing, the last target stays.
    Unreadable,
}

/// What the body of a report's answer says about the fleet's version. One that can't be read says
/// nothing.
pub fn answer_target(body: &[u8]) -> Heard {
    match serde_json::from_slice::<ReportAnswer>(body) {
        Ok(answer) => answer.update.map_or(Heard::Older, Heard::Target),
        Err(_) => {
            // Not the error itself: serde's can quote a piece of the body.
            tracing::debug!("report answer not decodable");
            Heard::Unreadable
        }
    }
}

/// What the report, command and update loops share.
#[derive(Default)]
pub struct Shared {
    /// What the fleet server last said: `None` before any answer; `Some(None)` from a server
    /// that names no target (older).
    heard: Mutex<Option<Option<FleetUpdate>>>,
    /// The target changed.
    changed: Notify,
    /// Sessions running a turn, at the last listing.
    turns: AtomicUsize,
    /// Commands that change sessions, running now.
    commands: Arc<AtomicUsize>,
    /// Moves of a session this agent holds unfinished (either side).
    moves: Arc<AtomicUsize>,
    status: Mutex<Option<MachineUpdate>>,
    /// This machine's Claude Code (the default profile's), as last read.
    cc_version: Mutex<Option<String>>,
    /// The last nudge heard, and when an answer last carried one.
    nudge: Mutex<Option<(u64, Instant)>>,
    /// Run before the agent restarts onto an older pooltime, which may not know what this one
    /// set up (the inference relay).
    before_downgrade: Mutex<Option<DowngradeHook>>,
    /// Inference requests the agent's relay carries now.
    relayed: InFlight,
    /// The SSH connections the agent serves (`pooltime ssh`).
    shells: Shells,
    /// The launcher that started this agent, when one did.
    launched: Option<Arc<Launched>>,
    /// What the server last called this machine ([`super::rename`]).
    name: tokio::sync::watch::Sender<String>,
}

type DowngradeHook = Box<dyn Fn() + Send + Sync>;

impl Shared {
    pub fn launched_by(launched: Option<Arc<Launched>>) -> Shared {
        Shared {
            launched,
            ..Shared::default()
        }
    }

    pub fn is_launched(&self) -> bool {
        self.launched.is_some()
    }

    /// A report was sent, or not: the launcher goes by it.
    pub fn reported(&self, r: Result<(), &anyhow::Error>) {
        if let Some(l) = &self.launched {
            l.reported(r);
        }
    }

    /// The last `pooltime fleet update` heard of.
    fn nudged(&self) -> Option<u64> {
        let n = self.nudge.lock().unwrap_or_else(|e| e.into_inner());
        n.map(|(n, _)| n)
    }

    /// A report's answer came: `update` is what it said (`None`: an older server).
    pub fn heard(&self, update: Option<FleetUpdate>) {
        let mut h = self.heard.lock().unwrap_or_else(|e| e.into_inner());
        let target = |u: &Option<Option<FleetUpdate>>| {
            u.as_ref()
                .map(|u| u.as_ref().map(|u| (u.policy, u.version.clone())))
        };
        let mut moved = target(&h) != target(&Some(update.clone()));
        if let Some(n) = update.as_ref().and_then(|u| u.nudge_ms) {
            let mut last = self.nudge.lock().unwrap_or_else(|e| e.into_inner());
            moved |= last.is_none_or(|(seen, _)| seen != n);
            *last = Some((n, Instant::now()));
        }
        *h = Some(update);
        drop(h);
        if moved {
            self.changed.notify_one();
        }
    }

    /// A report's answer: an unreadable one changes nothing.
    pub fn answer(&self, heard: Heard) {
        match heard {
            Heard::Target(u) => self.heard(Some(u)),
            Heard::Older => self.heard(None),
            Heard::Unreadable => {}
        }
    }

    /// A report's answer called this machine `name`.
    pub fn name_heard(&self, name: String) {
        self.name.send_replace(name);
    }

    /// What the server calls this machine, once that isn't `known`.
    pub async fn called(&self, known: &str) -> String {
        let mut rx = self.name.subscribe();
        let name = rx.wait_for(|n| !n.is_empty() && n != known).await;
        name.map(|n| n.clone()).unwrap_or_default()
    }

    /// What the inference relay counts its requests in.
    pub fn relayed(&self) -> &InFlight {
        &self.relayed
    }

    /// Where the agent's SSH server keeps its connections.
    pub fn shells(&self) -> &Shells {
        &self.shells
    }

    /// Hold new relayed requests and wait for the running ones, at most [`RELAY_DRAIN`], or
    /// until `put_off` says the restart won't happen now. The relay takes requests again once
    /// the answer is dropped (the restart didn't happen).
    async fn drain_relay(&self, put_off: impl Fn() -> bool) -> RelayHeld<'_> {
        let held = RelayHeld(&self.relayed);
        self.relayed.close();
        let n = self.relayed.count();
        if n > 0 {
            tracing::info!(
                relayed = n,
                "restart: waiting for relayed answers to finish (up to {} min)",
                RELAY_DRAIN.as_secs() / 60
            );
        }
        let until = tokio::time::Instant::now() + RELAY_DRAIN;
        while self.relayed.count() > 0 {
            if put_off() {
                return held;
            }
            if tokio::time::Instant::now() >= until {
                tracing::warn!(
                    cut = self.relayed.count(),
                    "restart: relayed answers still running after {} min are cut off",
                    RELAY_DRAIN.as_secs() / 60
                );
                break;
            }
            tokio::time::sleep(RELAY_POLL).await;
        }
        tokio::time::sleep(RELAY_FLUSH).await;
        held
    }

    /// When a restart may go ahead, by the rules of an update ([`hold`]; `turns`: session turns
    /// count, `since`: when it first had to wait): new relayed requests are held until the answer is dropped. Else why it waits.
    pub(crate) async fn quiet(
        &self,
        turns: bool,
        since: &mut Option<Instant>,
    ) -> Result<impl Drop + '_, String> {
        if self.fleet().is_none() {
            return Err("the server hasn't answered yet".into());
        }
        if let Some(why) = hold(self.busy_with(turns, true), since) {
            return Err(why);
        }
        // As in an update: a turn that starts during this wait is held in the relay.
        let busy = || self.busy_with(false, true);
        let held = self
            .drain_relay(|| busy().is_some() && !deferred_enough(*since))
            .await;
        match hold(busy(), since) {
            Some(why) => Err(why),
            None => Ok(held),
        }
    }

    /// Run `f` before restarting onto an older pooltime.
    pub fn on_downgrade(&self, f: impl Fn() + Send + Sync + 'static) {
        *self
            .before_downgrade
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Box::new(f));
    }

    /// Right before the restart, on the agent's own task although it may wait some seconds for Claude
    /// Code to finish a save: were anything else to run now, a session could start that the restart
    /// cuts off, or a report could undo what this does.
    fn downgrading(&self) {
        if let Some(f) = self
            .before_downgrade
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            f();
        }
    }

    fn fleet(&self) -> Option<Option<FleetUpdate>> {
        self.heard.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The sessions of a listing, to count the turns running.
    pub fn listed(&self, sessions: &[SessionInfo]) {
        let n = sessions.iter().filter(|s| turn_running(s)).count();
        self.turns.store(n, Ordering::Relaxed);
    }

    pub fn set_cc_version(&self, v: Option<String>) {
        *self.cc_version.lock().unwrap_or_else(|e| e.into_inner()) = v;
    }

    /// Counts a command that changes sessions until dropped.
    pub fn command(&self) -> CommandGuard {
        self.commands.fetch_add(1, Ordering::SeqCst);
        CommandGuard(self.commands.clone())
    }

    /// Counts an unfinished move until dropped: the update waits for it, hurried or not.
    pub fn hold_move(&self) -> MoveGuard {
        self.moves.fetch_add(1, Ordering::SeqCst);
        MoveGuard(self.moves.clone())
    }

    /// Whether an admin asked for updates now (`pooltime fleet update`) lately.
    fn hurried(&self) -> bool {
        self.nudge
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|(_, at)| at.elapsed() < HURRY_FOR)
    }

    /// Why an update should wait now, if it should; `hurried`: session turns and SSH
    /// connections don't count, only commands that change sessions and moves.
    pub(crate) fn busy(&self, hurried: bool) -> Option<String> {
        self.busy_with(!hurried, !hurried)
    }

    /// [`Shared::busy`] for `claude update`, which ends no SSH connection.
    fn busy_running(&self) -> Option<String> {
        self.busy_with(true, false)
    }

    /// Commands that change sessions and moves, and with `turns` session turns, with `ssh` SSH
    /// connections in use.
    fn busy_with(&self, turns: bool, ssh: bool) -> Option<String> {
        let turns = if turns {
            self.turns.load(Ordering::Relaxed)
        } else {
            0
        };
        let ssh = if ssh { self.shells.in_use() } else { 0 };
        let commands = self.commands.load(Ordering::SeqCst);
        let mut why = Vec::new();
        if turns > 0 {
            why.push(plural(turns, "session turn", "session turns"));
        }
        if commands > 0 {
            why.push(plural(commands, "command", "commands"));
        }
        let mut why: Vec<String> = (!why.is_empty())
            .then(|| format!("{} running", why.join(" and ")))
            .into_iter()
            .collect();
        if self.moves.load(Ordering::SeqCst) > 0 {
            why.push("a session is moving".into());
        }
        if ssh > 0 {
            why.push(plural(
                ssh,
                "ssh connection in use",
                "ssh connections in use",
            ));
        }
        (!why.is_empty()).then(|| why.join(" and "))
    }

    /// What the report says about updates.
    pub fn status(&self) -> Option<MachineUpdate> {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_status(&self, s: MachineUpdate) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The relay holds new requests until this is dropped.
struct RelayHeld<'a>(&'a InFlight);

impl Drop for RelayHeld<'_> {
    fn drop(&mut self) {
        self.0.reopen();
    }
}

pub struct CommandGuard(Arc<AtomicUsize>);

impl Drop for CommandGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct MoveGuard(Arc<AtomicUsize>);

impl Drop for MoveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A session is in the middle of a turn: the agent's own reading says so, or (without one)
/// Claude Code says it is working and busy.
pub fn turn_running(s: &SessionInfo) -> bool {
    match &s.activity {
        Some(a) => a.kind == ActivityKind::Active,
        None => {
            s.state == SessionState::Working && matches!(s.status, None | Some(SessionStatus::Busy))
        }
    }
}

/// The version to move to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// This version; `pinned`: even when it is older than this binary.
    Version { version: Version, pinned: bool },
    /// The newest release (the `latest` policy, or an older server).
    Latest,
}

/// What the server's answer asks for; `None` when it can't be read.
pub fn target_of(update: Option<&FleetUpdate>) -> Option<Target> {
    let Some(u) = update else {
        return Some(Target::Latest);
    };
    let version = || u.version.as_deref().and_then(Version::parse);
    match u.policy {
        TargetPolicy::Latest => Some(Target::Latest),
        TargetPolicy::Server => Some(Target::Version {
            version: version()?,
            pinned: false,
        }),
        TargetPolicy::Pinned => Some(Target::Version {
            version: version()?,
            pinned: true,
        }),
        TargetPolicy::Unknown => None,
    }
}

/// What to do about `target` with a binary at `current` installed with `method`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing: on it, or ahead of an unpinned target (never downgrade).
    Current,
    Install(Version),
    /// It can't, and why.
    Blocked(String),
}

pub fn plan(method: &Method, current: &Version, target: &Version, pinned: bool) -> Plan {
    if target == current || (target < current && !pinned) {
        return Plan::Current;
    }
    let following = Version::parse(FIRST_FOLLOWING_RELEASE).expect("valid");
    let floor = Version::parse(FIRST_FLEET_RELEASE).expect("valid");
    if *target < following.clone().min(current.clone()) || *target < floor {
        return Plan::Blocked(format!(
            "{target} is older than {following}, the first release that follows the fleet's version"
        ));
    }
    // A signed-era binary (this one, in practice) installs only signed releases: a pin from
    // before signing would otherwise fail every hour with "has no signature".
    let signed = Version::parse(crate::release::FIRST_SIGNED_RELEASE).expect("valid");
    if *current >= signed {
        if let Some(why) = crate::release::unsigned_release(target) {
            return Plan::Blocked(why);
        }
    }
    match method {
        Method::Homebrew { .. } if target < current => Plan::Blocked(format!(
            "Homebrew installs only the newest release; it can't go back to {target}"
        )),
        Method::Homebrew { .. } | Method::Script { .. } => Plan::Install(target.clone()),
        Method::ReadOnly { dir } => Plan::Blocked(format!(
            "needs root: {} is not writable by this user (update it as its owner, or reinstall \
             where this user can write)",
            dir.display()
        )),
        Method::Cargo => Plan::Blocked("built with cargo install; update it from source".into()),
        Method::Dev => Plan::Blocked("a development build".into()),
        Method::Unknown { why } => Plan::Blocked(format!("can't replace this binary: {why}")),
    }
}

/// Everything an update does outside its own logic.
#[async_trait]
pub trait UpdateSys: Send + Sync {
    /// The newest release's version.
    async fn latest(&self) -> anyhow::Result<Version>;
    /// `brew update`.
    async fn brew_update(&self, brew: &Path) -> anyhow::Result<()>;
    /// `brew fetch chrisjenx/tap/pooltime`: the download, while the old version is still linked.
    async fn brew_fetch(&self, brew: &Path) -> anyhow::Result<()>;
    /// `brew upgrade chrisjenx/tap/pooltime`, keeping the version it replaces. Older ones than
    /// `current` go first.
    async fn brew_upgrade(&self, brew: &Path, current: &Version) -> anyhow::Result<()>;
    /// Link the newest version that runs back when Homebrew left `bin` missing or broken
    /// ([`crate::brew::relink`]).
    async fn relink(&self, bin: &Path) -> anyhow::Result<Relinked>;
    /// Download `version`, check it against the release's signed `SHA256SUMS` and install it in
    /// `dir`.
    async fn install_release(&self, dir: &Path, version: &Version) -> anyhow::Result<()>;
    /// What `bin --version` says.
    async fn version_of(&self, bin: &Path) -> Option<Version>;
    /// Move a pool service running here onto `bin` without closing its port.
    async fn move_pool(&self, bin: &Path) -> anyhow::Result<()>;
    /// The update lock for the binary in `dir` ([`crate::release::try_lock`]); `None` while
    /// another updater holds it.
    fn lock(&self, dir: &Path) -> anyhow::Result<Option<crate::fsutil::FileLock>>;
    /// Keep `status` for the restarted agent (and `agent doctor`).
    fn save(&self, status: &MachineUpdate);
    /// Hand over to the version [`UpdateSys::stand_by`] made ready, or without a launcher
    /// re-execute the agent from `bin`; returns only when that failed.
    fn restart(&self, bin: &Path) -> anyhow::Error;
    /// Whether the launcher runs this agent.
    fn launched(&self) -> bool {
        false
    }
    /// The version that didn't work here and that `target` would bring again, and why it didn't
    /// ([`super::launched::refused`]).
    fn refused(&self, _target: &Version, _nudge: Option<u64>) -> Option<(String, String)> {
        None
    }
    /// With the launcher: have `bin`, of `version`, started beside this agent, and wait until it
    /// can take over. An error: it couldn't even be started (a full disk, say).
    async fn stand_by(
        &self,
        _bin: &Path,
        _version: &Version,
        _tried: Tried,
    ) -> anyhow::Result<StandBy> {
        Ok(StandBy::Ready)
    }
    /// Put the command back where one that didn't work is still installed.
    async fn after_refusal(&self, _ctx: &Ctx) {}
    /// Put the `pooltime` command back on `current`, which runs, in place of `bad`.
    async fn put_back(&self, _ctx: &Ctx, _bad: &Version) -> anyhow::Result<()> {
        Ok(())
    }
}

/// This agent as an update sees it.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub current: Version,
    pub exe: PathBuf,
    pub method: Method,
    pub auto_update: bool,
    /// `HOMEBREW_NO_AUTO_UPDATE` is set: `brew update` is left out.
    pub brew_no_auto_update: bool,
}

/// One check, from the last `status`; `since` is when the update first had to wait. Returns
/// the new status (a successful update restarts and doesn't return).
pub async fn check(
    sys: &dyn UpdateSys,
    ctx: &Ctx,
    shared: &Shared,
    prev: Option<MachineUpdate>,
    since: &mut Option<Instant>,
    now_ms: u64,
) -> Option<MachineUpdate> {
    let mut status = MachineUpdate {
        auto_update: ctx.auto_update,
        ..prev.unwrap_or_default()
    };
    if !ctx.auto_update {
        status.state = UpdateState::Off;
        return Some(status);
    }
    let bin = installed_bin(&ctx.method, &ctx.exe);
    let homebrew = matches!(ctx.method, Method::Homebrew { .. });
    // Decided once: a long install doesn't make the restart wait for turns again.
    let hurried = shared.hurried();
    // No answer from the server yet: nothing to go by.
    let heard = shared.fleet()?;
    let say = |mut s: MachineUpdate, state, target: Option<&Version>, detail: Option<String>| {
        s.state = state;
        s.target = target.map(Version::to_string);
        s.detail = detail;
        s
    };
    let (target, pinned) = match target_of(heard.as_ref()) {
        None => {
            return Some(say(
                status,
                UpdateState::Unknown,
                None,
                Some("the fleet server names a policy this agent doesn't know".into()),
            ))
        }
        Some(Target::Version { version, pinned }) => (version, pinned),
        Some(Target::Latest) => match sys.latest().await {
            Ok(v) => (v, false),
            Err(e) => {
                return Some(say(
                    status,
                    UpdateState::Failed,
                    None,
                    Some(format!("finding the newest release: {e:#}")),
                ))
            }
        },
    };
    let target = match plan(&ctx.method, &ctx.current, &target, pinned) {
        Plan::Current => {
            *since = None;
            return Some(say(status, UpdateState::Current, None, None));
        }
        Plan::Blocked(why) => {
            return Some(say(status, UpdateState::Blocked, Some(&target), Some(why)))
        }
        Plan::Install(t) => t,
    };
    if sys.launched() {
        let first = Version::parse(crate::fleet::launcher::FIRST_RELEASE).expect("valid");
        if target < first {
            let why = format!(
                "pooltime {target} can't be run by the launcher this agent's service uses (from \
                 {first} on)"
            );
            return Some(say(status, UpdateState::Blocked, Some(&target), Some(why)));
        }
        if let Some((bad, why)) = sys.refused(&target, shared.nudged()) {
            // It may have failed on standby while the switch was put off.
            sys.after_refusal(ctx).await;
            let why = did_not_work(&bad, &why, &ctx.current);
            return Some(say(status, UpdateState::Failed, Some(&target), Some(why)));
        }
    }
    if let Some(why) = hold(shared.busy(hurried), since) {
        return Some(say(
            status,
            UpdateState::Deferred,
            Some(&target),
            Some(format!("{why}; it updates once they finish")),
        ));
    }
    // One updater at a time per binary (another agent, `server self-update`, a manual run).
    let lock_dir = bin.parent().unwrap_or(Path::new("/")).to_path_buf();
    let _lock = match sys.lock(&lock_dir) {
        Ok(Some(l)) => l,
        Ok(None) => {
            return Some(say(
                status,
                UpdateState::Deferred,
                Some(&target),
                Some("another update of this pooltime is running".into()),
            ))
        }
        Err(e) => {
            return Some(say(
                status,
                UpdateState::Failed,
                Some(&target),
                Some(format!("taking the update lock: {e:#}")),
            ))
        }
    };
    status.attempt_ms = Some(now_ms);
    tracing::info!(from = %ctx.current, to = %target, "updating pooltime");
    // Each step can take minutes: the report says which one
    // runs, so `pooltime fleet update` shows more than "updating…".
    let step = |what: String| {
        tracing::info!("pooltime update: {what}");
        shared.set_status(say(
            status.clone(),
            UpdateState::Behind,
            Some(&target),
            Some(what),
        ));
    };
    let installed = match &ctx.method {
        Method::Homebrew { brew } => {
            let r = async {
                if !ctx.brew_no_auto_update {
                    step(format!(
                        "running `brew update` (up to {} min)",
                        BREW_UPDATE_TIMEOUT.as_secs() / 60
                    ));
                    sys.brew_update(brew).await?;
                }
                step(format!(
                    "running `brew fetch` (up to {} min)",
                    BREW_FETCH_TIMEOUT.as_secs() / 60
                ));
                // Only to have it early: `brew upgrade` downloads what is missing, and is allowed
                // some things `brew fetch` isn't (a tap Homebrew wasn't told to trust).
                if let Err(e) = sys.brew_fetch(brew).await {
                    tracing::warn!("pooltime update: {e:#}; going on to `brew upgrade`");
                }
                step(format!(
                    "running `brew upgrade` (up to {} min)",
                    BREW_UPGRADE_TIMEOUT.as_secs() / 60
                ));
                sys.brew_upgrade(brew, &ctx.current).await
            }
            .await;
            r
        }
        Method::Script { dir } => {
            step(format!("downloading and installing {target}"));
            sys.install_release(dir, &target).await
        }
        _ => unreachable!("plan installs only Homebrew and standalone binaries"),
    };
    let failed = |status: MachineUpdate, why: String| {
        let s = say(
            status,
            UpdateState::Failed,
            Some(&target),
            Some(why.clone()),
        );
        let s = MachineUpdate {
            result: Some(format!("failed: {why}")),
            ..s
        };
        sys.save(&s);
        Some(s)
    };
    let now = match installed {
        Ok(()) => sys
            .version_of(&bin)
            .await
            .ok_or_else(|| format!("{} does not run after the update", bin.display())),
        Err(e) => Err(format!("{e:#}")),
    };
    let now = match now {
        Ok(v) => v,
        Err(mut why) => {
            let mut newer = None;
            if homebrew {
                match sys.relink(&bin).await {
                    // Installed, only not linked: brew doesn't link what it found unlinked.
                    Ok(Relinked::To(v)) if v > ctx.current => newer = Some(v),
                    Ok(Relinked::To(v)) => {
                        why.push_str(&format!("; pooltime {v} was linked back"));
                    }
                    Ok(Relinked::Fine) => {}
                    // [`keep_command`] sees to it once that is done.
                    Ok(Relinked::Busy) => {
                        why.push_str("; the `pooltime` command is gone while another brew runs");
                    }
                    Err(e) => why.push_str(&format!("; the `pooltime` command is gone: {e:#}")),
                }
            }
            match newer {
                Some(v) => v,
                None => return failed(status, why),
            }
        }
    };
    let arrived = now == target || (now > ctx.current && target > ctx.current);
    if !arrived {
        let why = match &ctx.method {
            Method::Homebrew { .. } if ctx.brew_no_auto_update => format!(
                "Homebrew still offers {now} (HOMEBREW_NO_AUTO_UPDATE is set, so `brew update` \
                 was left out)"
            ),
            Method::Homebrew { .. } => {
                format!("Homebrew offers only {now} yet; it tries again later")
            }
            _ => format!("the update left pooltime at {now}"),
        };
        let s = say(
            status,
            UpdateState::Behind,
            Some(&target),
            Some(why.clone()),
        );
        let s = MachineUpdate {
            result: Some(why),
            ..s
        };
        sys.save(&s);
        return Some(s);
    }
    let mut detail = format!("{} → {now}", ctx.current);
    // With the launcher, the pool follows once the new agent has passed its trial.
    if !sys.launched() {
        step(format!(
            "{now} is installed; moving the pool service onto it (up to {} min)",
            POOL_MOVE_TIMEOUT.as_secs() / 60
        ));
        if let Err(e) = sys.move_pool(&bin).await {
            tracing::warn!("the pool service stays on its version: {e:#}");
            detail.push_str(&format!("; the pool service was not moved: {e:#}"));
        }
    }
    // A turn may have started during the install: the restart waits for it (the next check finds
    // the binary installed already and only restarts).
    let deferred = |status: MachineUpdate, why: String| {
        let s = say(
            status,
            UpdateState::Deferred,
            Some(&now),
            Some(format!(
                "{now} is installed; the agent restarts onto it once {why} finish"
            )),
        );
        sys.save(&s);
        Some(s)
    };
    if let Some(why) = hold(shared.busy(hurried), since) {
        return deferred(status, why);
    }
    if sys.launched() {
        step(format!(
            "{now} is installed; starting it beside {}",
            ctx.current
        ));
        let tried = Tried {
            target: target.to_string(),
            version: now.to_string(),
            nudge: shared.nudged(),
        };
        let unclear = format!("{now} is installed, but can't take over yet");
        let before = status.detail.as_deref().unwrap_or_default();
        let again = status.state == UpdateState::Deferred && before.starts_with(&unclear);
        let why = match sys.stand_by(&bin, &now, tried).await {
            Ok(StandBy::Ready) => None,
            Ok(StandBy::Bad(why)) => {
                let mut why = did_not_work(&now.to_string(), &why, &ctx.current);
                if let Err(e) = sys.put_back(ctx, &now).await {
                    why.push_str(&format!("; the `pooltime` command stays on {now}: {e:#}"));
                }
                return failed(status, why);
            }
            // Once may be the machine shutting down. The others wait for this one, so not for ever.
            Ok(StandBy::Ended(why)) if again => return failed(status, format!("{unclear}: {why}")),
            Ok(StandBy::Ended(why)) => Some(why),
            Ok(StandBy::NoAnswer) => Some("the fleet server doesn't answer".into()),
            Err(e) => return failed(status, format!("starting {now}: {e:#}")),
        };
        if let Some(why) = why {
            let s = say(
                status,
                UpdateState::Deferred,
                Some(&now),
                Some(format!("{unclear}: {why}")),
            );
            sys.save(&s);
            return Some(s);
        }
    }
    if shared.relayed.count() > 0 {
        step(format!(
            "{now} is installed; waiting for running answers to finish (up to {} min)",
            RELAY_DRAIN.as_secs() / 60
        ));
    }
    // Commands and moves that start during that wait put the restart off (and SSH connections,
    // unless hurried); turns don't: their requests are held in the relay, so a restart costs
    // them a retry.
    let busy = || shared.busy_with(false, !hurried);
    let _held = shared
        .drain_relay(|| busy().is_some() && !deferred_enough(*since))
        .await;
    if let Some(why) = hold(busy(), since) {
        return deferred(status, why);
    }
    *since = None;
    let s = MachineUpdate {
        result: Some(format!("updated {detail}")),
        ..say(status, UpdateState::Updated, Some(&now), Some(detail))
    };
    sys.save(&s);
    if now < ctx.current {
        shared.downgrading();
    }
    let ssh = shared.shells.open_count();
    if ssh > 0 {
        tracing::warn!(cut = ssh, "restart: open ssh connections end");
    }
    let e = sys.restart(&bin);
    failed(s, format!("restarting onto {}: {e:#}", bin.display()))
}

/// Whether an update first held at `since` has waited [`MAX_DEFER`].
fn deferred_enough(since: Option<Instant>) -> bool {
    since.is_some_and(|first| first.elapsed() >= MAX_DEFER)
}

/// Why an update should wait now: something is running (`busy`), and it hasn't waited
/// [`MAX_DEFER`] yet (`since`: when it first had to wait). Past that it goes ahead.
fn hold(busy: Option<String>, since: &mut Option<Instant>) -> Option<String> {
    let why = busy?;
    since.get_or_insert_with(Instant::now);
    if !deferred_enough(*since) {
        return Some(why);
    }
    tracing::info!(
        "update deferred for {MAX_DEFER:?}; updating now ({why}): sessions keep running"
    );
    None
}

/// Whether `prev` (saved before the restart) says this binary is what it updated to: then it is
/// reported as current with that update as the last result.
fn after_restart(prev: Option<MachineUpdate>, current: &Version) -> Option<MachineUpdate> {
    let mut s = prev?;
    // Deferred: it was installed, and a restart for another reason brought it.
    if matches!(s.state, UpdateState::Updated | UpdateState::Deferred)
        && s.target.as_deref().and_then(Version::parse).as_ref() == Some(current)
    {
        if s.state == UpdateState::Deferred {
            s.result = Some(format!("updated to {current}"));
            s.detail = None;
        }
        s.state = UpdateState::Current;
        s.target = None;
    }
    Some(s)
}

/// What is said of a version that didn't work here.
fn did_not_work(bad: &str, why: &str, current: &Version) -> String {
    format!("{bad} did not work here: {why}; still on {current}")
}

/// The status of an agent that was started again after the version it updated to didn't work.
fn after_trial(
    prev: Option<MachineUpdate>,
    refused: &BTreeMap<String, String>,
    current: &Version,
) -> Option<MachineUpdate> {
    let mut s = prev?;
    let bad = s.target.clone()?;
    let why = did_not_work(&bad, refused.get(&bad)?, current);
    if s.state != UpdateState::Updated || bad == current.to_string() {
        return None;
    }
    s.state = UpdateState::Failed;
    s.result = Some(format!("failed: {why}"));
    s.detail = Some(why);
    Some(s)
}

/// After a version that didn't work here: the command is put back on the one that runs, so that
/// hooks and agent match.
async fn put_command_back(sys: &RealSys, ctx: &Ctx) {
    let bin = installed_bin(&ctx.method, &ctx.exe);
    let refused = Slots::load(&sys.state_dir).unwrap_or_default().refused;
    if refused.is_empty() {
        return;
    }
    let Some(now) = sys.version_of(&bin).await else {
        return;
    };
    if now == ctx.current || !refused.contains_key(&now.to_string()) {
        return;
    }
    let dir = bin.parent().unwrap_or(Path::new("/"));
    let r = match sys.lock(dir) {
        Ok(Some(_lock)) => sys.put_back(ctx, &now).await,
        Ok(None) => Err(anyhow::anyhow!(
            "another update of this pooltime is running"
        )),
        Err(e) => Err(e),
    };
    match r {
        Ok(()) => tracing::warn!(
            "{} is {} again: {now} did not work here",
            bin.display(),
            ctx.current
        ),
        Err(e) => tracing::warn!("{} stays on {now}: {e:#}", bin.display()),
    }
}

/// Keep a Homebrew install's `pooltime` command there, whether or not this agent updates itself:
/// an upgrade that was killed, or one run by hand that got stuck, leaves none, and nothing else
/// puts it back.
pub async fn keep_command(state_dir: PathBuf) {
    let Ok((exe, method @ Method::Homebrew { .. })) = this_install() else {
        return std::future::pending().await;
    };
    let bin = installed_bin(&method, &exe);
    let dir = bin.parent().unwrap_or(Path::new("/")).to_path_buf();
    let mut said = String::new();
    loop {
        tokio::time::sleep(COMMAND_EVERY).await;
        if bin.exists() {
            said.clear();
            continue;
        }
        // An update under way links its own.
        let Ok(Some(_lock)) = crate::release::try_lock(&dir, &state_dir) else {
            continue;
        };
        let b = bin.clone();
        let now = match tokio::task::spawn_blocking(move || crate::brew::relink_now(&b)).await {
            Ok(Ok(Relinked::To(v))) => format!("pooltime {v} is linked back"),
            Ok(Ok(Relinked::Busy)) => "a brew is at work; looking again in a minute".into(),
            Ok(Ok(Relinked::Fine)) => continue,
            Ok(Err(e)) => format!("{e:#}"),
            Err(e) => e.to_string(),
        };
        if now != said {
            tracing::warn!("{} was gone: {now}", bin.display());
            said = now;
        }
    }
}

/// Check now and then forever.
pub async fn update_loop(
    auto_update: bool,
    shared: Arc<Shared>,
    state_dir: PathBuf,
    claude: crate::fleet::claude::ClaudeCli,
    claude_dir: PathBuf,
) {
    let current = Version::parse(env!("CARGO_PKG_VERSION")).expect("own version");
    let ctx = match this_install() {
        Ok((exe, method)) => Ctx {
            current: current.clone(),
            exe,
            method,
            auto_update,
            brew_no_auto_update: std::env::var_os("HOMEBREW_NO_AUTO_UPDATE")
                .is_some_and(|v| !v.is_empty()),
        },
        Err(e) => {
            shared.set_status(MachineUpdate {
                auto_update,
                state: UpdateState::Blocked,
                detail: Some(format!("{e:#}")),
                ..Default::default()
            });
            return std::future::pending().await;
        }
    };
    let sys = RealSys {
        state_dir: state_dir.clone(),
        launched: shared.launched.clone(),
    };
    let saved = load(&state_dir);
    let arrived = saved.as_ref().is_some_and(|s| {
        matches!(s.state, UpdateState::Updated | UpdateState::Deferred)
            && s.target.as_deref() == Some(&current.to_string())
    });
    let mut status = after_restart(saved.clone(), &current);
    if sys.launched() {
        let refused = Slots::load(&state_dir).unwrap_or_default().refused;
        if let Some(s) = after_trial(saved, &refused, &current) {
            sys.save(&s);
            status = Some(s);
        }
    }
    if let Some(s) = &status {
        shared.set_status(MachineUpdate {
            auto_update,
            ..s.clone()
        });
    }
    if !auto_update {
        shared.set_status(MachineUpdate {
            auto_update,
            state: UpdateState::Off,
            ..status.clone().unwrap_or_default()
        });
    }
    if sys.launched() {
        put_command_back(&sys, &ctx).await;
    }
    if !auto_update {
        return std::future::pending().await;
    }
    tokio::time::sleep(FIRST_CHECK).await;
    // Once the server has answered, the trial is passed: the pool follows. Tried once, since a
    // pool that can't would change its workers each time.
    let updated = status.as_ref().and_then(|s| s.result.clone());
    let mut pool_follows = sys.launched() && arrived;
    let mut since = None;
    let mut claude_tried: Option<Instant> = None;
    let mut claude_said = false;
    loop {
        if pool_follows && shared.fleet().is_some() {
            let r = sys.move_pool(&installed_bin(&ctx.method, &ctx.exe)).await;
            pool_follows = false;
            let note = r
                .err()
                .map(|e| format!("the pool service was not moved: {e:#}"));
            if let Some(why) = &note {
                tracing::warn!("{why}");
            }
            if let (Some(s), Some(done)) = (&mut status, &updated) {
                let done = done.clone();
                s.result = Some(match note {
                    Some(why) => format!("{done}; {why}"),
                    None => done,
                });
                sys.save(s);
            }
        }
        if let Some(s) = check(
            &sys,
            &ctx,
            &shared,
            status.clone(),
            &mut since,
            crate::util::now_ms(),
        )
        .await
        {
            if s.state == UpdateState::Failed {
                tracing::warn!(
                    "pooltime update: {}",
                    s.detail.as_deref().unwrap_or("failed")
                );
            }
            shared.set_status(s.clone());
            status = Some(s);
        }
        nudge_claude(
            &shared,
            &claude,
            &claude_dir,
            &mut claude_tried,
            &mut claude_said,
        )
        .await;
        let wait = match status.as_ref().map(|s| s.state) {
            // Asked to update now: what didn't work yet is tried again soon.
            Some(UpdateState::Deferred | UpdateState::Behind | UpdateState::Failed)
                if shared.hurried() =>
            {
                HURRY_RETRY
            }
            Some(UpdateState::Deferred) => DEFER_RECHECK,
            // No answer yet: look again soon.
            None => FIRST_CHECK,
            _ => CHECK_EVERY,
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = shared.changed.notified() => {}
        }
    }
}

/// `claude update` when this machine's Claude Code is older than the newest in the fleet (at
/// most every [`CLAUDE_UPDATE_EVERY`], never while a turn runs), unless it can't or shouldn't
/// update that way ([`ClaudeHold`]: then it says why once, in the log).
async fn nudge_claude(
    shared: &Shared,
    claude: &crate::fleet::claude::ClaudeCli,
    claude_dir: &Path,
    tried: &mut Option<Instant>,
    said: &mut bool,
) {
    let newest = shared
        .fleet()
        .flatten()
        .and_then(|u| u.claude_code_newest)
        .and_then(|v| Version::parse(&v));
    let mine = shared
        .cc_version
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        .and_then(Version::parse);
    let (Some(newest), Some(mine)) = (newest, mine) else {
        return;
    };
    if mine >= newest || tried.is_some_and(|t| t.elapsed() < CLAUDE_UPDATE_EVERY) {
        return;
    }
    if let Some(hold) = claude_hold(claude_dir, resolve_program(&claude.argv).as_deref()) {
        if !*said {
            tracing::info!(
                "Claude Code {mine} is older than the fleet's newest {newest}; not running `claude \
                 update`: {}",
                hold.why()
            );
            *said = true;
        }
        return;
    }
    if shared.busy_running().is_some() {
        return;
    }
    *tried = Some(Instant::now());
    match claude
        .run_for(&["update"], None, CLAUDE_UPDATE_TIMEOUT)
        .await
    {
        Ok(out) => tracing::info!(
            "claude update ({mine}, fleet newest {newest}): {}",
            out.lines().last().unwrap_or("").trim()
        ),
        Err(e) => tracing::warn!("claude update failed: {e:#}"),
    }
}

/// Why `claude update` should not run here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaudeHold {
    /// `DISABLE_AUTOUPDATER` or `DISABLE_UPDATES` is set: the owner turned updates off.
    Off(&'static str),
    /// `autoUpdatesChannel` is `stable`: it follows that channel on its own schedule.
    Stable,
    /// A Homebrew cask (or formula): `brew upgrade` updates it, `claude update` doesn't.
    Homebrew,
}

impl ClaudeHold {
    pub fn why(&self) -> String {
        match self {
            ClaudeHold::Off(v) => format!("its updates are off ({v} is set)"),
            ClaudeHold::Stable => {
                "it follows the stable channel (autoUpdatesChannel), on that channel's schedule"
                    .into()
            }
            ClaudeHold::Homebrew => {
                "it is installed with Homebrew, which updates it (brew upgrade)".into()
            }
        }
    }
}

/// Whether Claude Code for the profile at `dir`, run as `program` (resolved), should be left to
/// update itself, and why.
pub fn claude_hold(dir: &Path, program: Option<&Path>) -> Option<ClaudeHold> {
    if let Some(v) = claude_updates_off(dir) {
        return Some(ClaudeHold::Off(v));
    }
    let settings: serde_json::Value = std::fs::read(dir.join("settings.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if settings["autoUpdatesChannel"].as_str() == Some("stable") {
        return Some(ClaudeHold::Stable);
    }
    let real = program.and_then(|p| p.canonicalize().ok());
    if real.is_some_and(|p| {
        p.components()
            .any(|c| c.as_os_str() == "Caskroom" || c.as_os_str() == "Cellar")
    }) {
        return Some(ClaudeHold::Homebrew);
    }
    None
}

/// The program of a `claude` command line, as a path: past a leading `env`, looked up on `PATH`
/// when it is a bare name.
pub fn resolve_program(argv: &[String]) -> Option<PathBuf> {
    let prog = super::doctor::program(argv)?;
    if prog.contains('/') {
        return Some(PathBuf::from(prog));
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(prog))
        .find(|f| f.is_file())
}

/// The variable that turns Claude Code's updates off for the profile at `dir`, if one does
/// (`DISABLE_AUTOUPDATER` or `DISABLE_UPDATES`, in this process's environment or the profile's
/// `settings.json` `env`).
pub fn claude_updates_off(dir: &Path) -> Option<&'static str> {
    let settings: serde_json::Value = std::fs::read(dir.join("settings.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    ["DISABLE_UPDATES", "DISABLE_AUTOUPDATER"]
        .into_iter()
        .find(|k| {
            let set = |v: &str| !v.is_empty() && v != "0" && v != "false";
            std::env::var(k).is_ok_and(|v| set(&v))
                || match &settings["env"][*k] {
                    serde_json::Value::String(v) => set(v),
                    serde_json::Value::Bool(b) => *b,
                    serde_json::Value::Number(n) => n.as_u64() != Some(0),
                    _ => false,
                }
        })
}

/// The status saved in `state_dir` (none, or unreadable: `None`).
pub fn load(state_dir: &Path) -> Option<MachineUpdate> {
    serde_json::from_slice(&std::fs::read(state_dir.join(STATE_FILE)).ok()?).ok()
}

struct RealSys {
    state_dir: PathBuf,
    launched: Option<Arc<Launched>>,
}

#[async_trait]
impl UpdateSys for RealSys {
    async fn latest(&self) -> anyhow::Result<Version> {
        let tag = latest_release_tag().await?;
        Version::parse(&tag).ok_or_else(|| anyhow::anyhow!("the latest release has no version tag"))
    }

    async fn brew_update(&self, brew: &Path) -> anyhow::Result<()> {
        crate::brew::run(brew, &["update", "--quiet"], &[], BREW_UPDATE_TIMEOUT).await
    }

    async fn brew_fetch(&self, brew: &Path) -> anyhow::Result<()> {
        crate::brew::run(brew, &["fetch", FORMULA], &[], BREW_FETCH_TIMEOUT).await
    }

    async fn brew_upgrade(&self, brew: &Path, current: &Version) -> anyhow::Result<()> {
        let prefix = crate::brew::prefix_of(brew).context("brew has no prefix")?;
        crate::brew::prune(&prefix, current);
        let undo = crate::brew::Undo::new(&prefix, current);
        let r = crate::brew::run(
            brew,
            &["upgrade", FORMULA],
            crate::brew::KEEP_OLD,
            BREW_UPGRADE_TIMEOUT,
        )
        .await;
        // Failed: dropped, it links this version back at once if the command is gone.
        if r.is_ok() {
            undo.done();
        }
        r
    }

    async fn relink(&self, bin: &Path) -> anyhow::Result<Relinked> {
        let bin = bin.to_path_buf();
        tokio::task::spawn_blocking(move || crate::brew::relink_now(&bin)).await?
    }

    fn lock(&self, dir: &Path) -> anyhow::Result<Option<crate::fsutil::FileLock>> {
        crate::release::try_lock(dir, &self.state_dir)
    }

    async fn install_release(&self, dir: &Path, version: &Version) -> anyhow::Result<()> {
        let fetch = crate::release::HttpFetch::new()?;
        let base = crate::release::release_base();
        let (dir, version) = (dir.to_path_buf(), version.clone());
        let tarball = crate::release::download_verified(
            &fetch,
            &base,
            &crate::release::ReleaseKeys::official(),
            &version,
            crate::release::require_target()?,
        )
        .await?;
        tokio::task::spawn_blocking(move || {
            crate::release::install_tarball(
                &dir,
                &tarball,
                &version,
                &crate::release::probe_version,
            )
        })
        .await??;
        Ok(())
    }

    async fn version_of(&self, bin: &Path) -> Option<Version> {
        let bin = bin.to_path_buf();
        tokio::task::spawn_blocking(move || crate::release::probe_version(&bin))
            .await
            .ok()
            .flatten()
    }

    async fn move_pool(&self, bin: &Path) -> anyhow::Result<()> {
        let out = tokio::process::Command::new(bin)
            .args(["update", "--service-only", "--yes"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(POOL_MOVE_TIMEOUT, out)
            .await
            .map_err(|_| {
                anyhow::anyhow!("moving the pool service took over {POOL_MOVE_TIMEOUT:?}")
            })?
            .context("run pooltime update --service-only")?;
        if !out.status.success() {
            anyhow::bail!(
                "{}",
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .last()
                    .unwrap_or("pooltime update --service-only failed")
            );
        }
        Ok(())
    }

    fn save(&self, status: &MachineUpdate) {
        let write = serde_json::to_vec_pretty(status)
            .map_err(anyhow::Error::from)
            .and_then(|b| {
                Ok(crate::fsutil::atomic_write_relaxed(
                    &self.state_dir.join(STATE_FILE),
                    &b,
                    0o600,
                )?)
            });
        if let Err(e) = write {
            tracing::warn!("could not save the update state: {e:#}");
        }
    }

    fn restart(&self, bin: &Path) -> anyhow::Error {
        // The exec ends the threads that reap the sessions' `claude attach`: hang them up first.
        let hung_up = crate::fleet::attach::host::hang_up_children();
        if hung_up > 0 {
            tracing::info!(hung_up, "attach streams closed for the restart");
        }
        if let Some(l) = &self.launched {
            l.switch();
            tracing::info!("handing over to the new version");
            std::process::exit(0);
        }
        let err = std::process::Command::new(bin)
            .args(std::env::args_os().skip(1))
            .exec();
        anyhow::Error::from(err).context(format!("restart onto {}", bin.display()))
    }

    fn launched(&self) -> bool {
        self.launched.is_some()
    }

    fn refused(&self, target: &Version, nudge: Option<u64>) -> Option<(String, String)> {
        let slots = Slots::load(&self.state_dir)?;
        super::launched::refused(&slots, &Tried::load(&self.state_dir), target, nudge)
    }

    async fn stand_by(
        &self,
        bin: &Path,
        version: &Version,
        tried: Tried,
    ) -> anyhow::Result<StandBy> {
        let l = self.launched.as_ref().context("no launcher")?;
        tried.save(&self.state_dir)?;
        let (dir, bin, v) = (
            self.state_dir.clone(),
            bin.canonicalize()?,
            version.to_string(),
        );
        let slot = v.clone();
        tokio::task::spawn_blocking(move || slots::fill(&dir, &slot, &bin, &bin)).await??;
        Ok(l.try_version(&v, &self.state_dir).await)
    }

    async fn after_refusal(&self, ctx: &Ctx) {
        put_command_back(self, ctx).await;
    }

    async fn put_back(&self, ctx: &Ctx, bad: &Version) -> anyhow::Result<()> {
        if let Some(who) = self.runs_here(&ctx.current) {
            anyhow::bail!("{who} here runs from it");
        }
        let bin = installed_bin(&ctx.method, &ctx.exe);
        let (method, current, bad) = (ctx.method.clone(), ctx.current.clone(), bad.clone());
        tokio::task::spawn_blocking(move || match method {
            Method::Homebrew { .. } => {
                let prefix = crate::brew::prefix_of(&bin).context("no Homebrew prefix")?;
                crate::brew::go_back(&prefix, &current, &bad)
            }
            // The slot this agent runs from.
            Method::Script { .. } => slots::copy_program(&crate::fsutil::current_bin()?, &bin),
            _ => anyhow::bail!("pooltime doesn't update this install"),
        })
        .await?
    }
}

impl RealSys {
    /// What else on this machine starts from the installed command and may be newer than `agent`:
    /// a pool or a fleet server that has changed its database can't go back.
    fn runs_here(&self, agent: &Version) -> Option<&'static str> {
        use crate::fleet::service;
        let paths = crate::config::Paths::under(self.state_dir.parent()?);
        let newer = |v: &str| Version::parse(v).is_some_and(|v| v > *agent);
        if crate::supervisor::proto::read_state(&paths)
            .is_some_and(|s| newer(&s.version) || s.worker_version.as_deref().is_some_and(newer))
        {
            return Some("the pool");
        }
        let job = service::Job::new(service::Role::Server);
        let server = service::status(&job, &paths);
        (!matches!(server, Ok(service::Status::NotInstalled))).then_some("the fleet server")
    }
}

/// The newest release when this binary can and should move to it (views say so in their status
/// line; they never replace themselves, because `pooltime update` also moves the pool service).
pub async fn newer_release() -> anyhow::Result<Option<Version>> {
    let (_, method) = this_install()?;
    let current = Version::parse(env!("CARGO_PKG_VERSION")).context("own version")?;
    let latest = Version::parse(&latest_release_tag().await?);
    let floor = Version::parse(FIRST_FLEET_RELEASE).expect("valid");
    Ok(latest.filter(|l| {
        matches!(method, Method::Homebrew { .. } | Method::Script { .. })
            && *l > current
            && *l >= floor
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::Activity;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn script() -> Method {
        Method::Script { dir: "/x".into() }
    }

    fn brew() -> Method {
        Method::Homebrew {
            brew: "/opt/homebrew/bin/brew".into(),
        }
    }

    #[test]
    fn versions_compare_by_semver_and_never_go_back_unless_pinned() {
        assert_eq!(
            plan(&script(), &v("1.19.0"), &v("1.19.0"), false),
            Plan::Current
        );
        assert_eq!(
            plan(&script(), &v("1.19.0"), &v("1.20.0"), false),
            Plan::Install(v("1.20.0"))
        );
        // Numeric, not lexical: 1.100 is newer than 1.20.
        assert_eq!(
            plan(&script(), &v("1.20.0"), &v("1.100.0"), false),
            Plan::Install(v("1.100.0"))
        );
        // Ahead of the server: stays.
        assert_eq!(
            plan(&script(), &v("1.21.0"), &v("1.20.0"), false),
            Plan::Current
        );
        assert_eq!(
            plan(&brew(), &v("1.21.0"), &v("1.20.0"), false),
            Plan::Current
        );
        // Pinned lower: a standalone binary goes back, Homebrew can't.
        assert_eq!(
            plan(&script(), &v("1.21.0"), &v("1.20.0"), true),
            Plan::Install(v("1.20.0"))
        );
        assert!(matches!(
            plan(&brew(), &v("1.21.0"), &v("1.20.0"), true),
            Plan::Blocked(w) if w.contains("Homebrew")
        ));
        // Never below the first release that follows the fleet's version.
        assert!(matches!(
            plan(&script(), &v("1.21.0"), &v("1.18.0"), true),
            Plan::Blocked(w) if w.contains("first release")
        ));
        // The release before this code follows GitHub's newest: pinning it would loop.
        assert!(matches!(
            plan(&script(), &v("1.21.0"), &v("1.19.0"), true),
            Plan::Blocked(w) if w.contains("first release")
        ));
        assert_eq!(
            plan(&brew(), &v("1.19.0"), &v("1.20.0"), false),
            Plan::Install(v("1.20.0"))
        );
        // A signed-era binary can't go back to a release from before signing: it has no
        // signatures, so it is blocked with the reason instead of failing every hour.
        let signed = v(crate::release::FIRST_SIGNED_RELEASE);
        assert!(matches!(
            plan(&script(), &v("1.30.0"), &v("1.27.0"), true),
            Plan::Blocked(w) if w.contains(&format!("older than {signed}, the first signed release"))
        ));
        assert_eq!(
            plan(&script(), &v("1.30.0"), &signed, true),
            Plan::Install(signed.clone())
        );
        assert_eq!(
            plan(&script(), &v("1.27.0"), &signed, false),
            Plan::Install(signed)
        );
    }

    #[test]
    fn builds_from_source_and_root_owned_binaries_are_blocked() {
        let read_only = Method::ReadOnly {
            dir: "/usr/local/bin".into(),
        };
        assert!(matches!(
            plan(&read_only, &v("1.19.0"), &v("1.20.0"), false),
            Plan::Blocked(w) if w.starts_with("needs root") && w.contains("/usr/local/bin")
        ));
        for m in [Method::Cargo, Method::Dev] {
            assert!(matches!(
                plan(&m, &v("1.19.0"), &v("1.20.0"), false),
                Plan::Blocked(_)
            ));
        }
        // Nothing to do is never blocked.
        assert_eq!(
            plan(&Method::Dev, &v("1.20.0"), &v("1.20.0"), false),
            Plan::Current
        );
    }

    #[test]
    fn the_server_answer_names_the_target() {
        let u = |policy, version: Option<&str>| FleetUpdate {
            policy,
            version: version.map(str::to_owned),
            ..Default::default()
        };
        assert_eq!(target_of(None), Some(Target::Latest));
        assert_eq!(
            target_of(Some(&u(TargetPolicy::Server, Some("1.20.0")))),
            Some(Target::Version {
                version: v("1.20.0"),
                pinned: false
            })
        );
        assert_eq!(
            target_of(Some(&u(TargetPolicy::Pinned, Some("1.20.0")))),
            Some(Target::Version {
                version: v("1.20.0"),
                pinned: true
            })
        );
        assert_eq!(
            target_of(Some(&u(TargetPolicy::Latest, None))),
            Some(Target::Latest)
        );
        assert_eq!(target_of(Some(&u(TargetPolicy::Server, Some("x")))), None);
        assert_eq!(target_of(Some(&u(TargetPolicy::Unknown, None))), None);
    }

    #[test]
    fn turns_are_read_from_activity_else_from_claude_codes_status() {
        let s = |state, status, kind: Option<ActivityKind>| SessionInfo {
            state,
            status,
            activity: kind.map(|kind| Activity {
                kind,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(turn_running(&s(
            SessionState::Working,
            None,
            Some(ActivityKind::Active)
        )));
        assert!(!turn_running(&s(
            SessionState::Working,
            Some(SessionStatus::Busy),
            Some(ActivityKind::Scheduled)
        )));
        assert!(turn_running(&s(
            SessionState::Working,
            Some(SessionStatus::Busy),
            None
        )));
        assert!(!turn_running(&s(
            SessionState::Working,
            Some(SessionStatus::Idle),
            None
        )));
        assert!(!turn_running(&s(SessionState::Done, None, None)));
    }

    struct LockDir(tempfile::TempDir);

    impl Default for LockDir {
        fn default() -> Self {
            LockDir(tempfile::tempdir().unwrap())
        }
    }

    impl LockDir {
        fn path(&self) -> &Path {
            self.0.path()
        }
    }

    fn busy_session() -> SessionInfo {
        SessionInfo {
            state: SessionState::Working,
            status: Some(SessionStatus::Busy),
            ..Default::default()
        }
    }

    /// Records every effect.
    #[derive(Default)]
    struct Fake {
        latest: Option<Version>,
        /// What `version_of` answers.
        installed: Option<Version>,
        fail_install: bool,
        /// What `relink` links back.
        relinks: Option<Version>,
        /// Where its update lock lives.
        lock_dir: LockDir,
        /// A session turn starts while it installs.
        busy_after_install: Option<Arc<Shared>>,
        /// The agent's shared state: each install step records what the report said then.
        watch: Option<Arc<Shared>>,
        reported: Mutex<Vec<String>>,
        calls: Mutex<Vec<String>>,
        saved: Mutex<Vec<MachineUpdate>>,
        /// The launcher runs it.
        launched: bool,
        refused: Option<(String, String)>,
        /// The new version doesn't work on standby.
        fail_stand_by: bool,
        /// Whether it does can't be told.
        no_verdict: Option<StandBy>,
        /// It can't be started at all.
        no_slot: bool,
    }

    impl Fake {
        fn call(&self, c: impl Into<String>) {
            self.calls.lock().unwrap().push(c.into());
            if let Some(d) = self
                .watch
                .as_ref()
                .and_then(|sh| sh.status())
                .and_then(|st| st.detail)
            {
                self.reported.lock().unwrap().push(d);
            }
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl UpdateSys for Fake {
        async fn latest(&self) -> anyhow::Result<Version> {
            self.call("latest");
            self.latest
                .clone()
                .ok_or_else(|| anyhow::anyhow!("offline"))
        }
        async fn brew_update(&self, _: &Path) -> anyhow::Result<()> {
            self.call("brew update");
            Ok(())
        }
        async fn brew_fetch(&self, _: &Path) -> anyhow::Result<()> {
            self.call("brew fetch");
            // `brew upgrade` is tried all the same.
            anyhow::bail!("Refusing to load formula")
        }
        async fn brew_upgrade(&self, _: &Path, _: &Version) -> anyhow::Result<()> {
            self.call("brew upgrade");
            if self.fail_install {
                anyhow::bail!("`brew upgrade x` took over 5 min and was ended");
            }
            Ok(())
        }
        async fn relink(&self, _: &Path) -> anyhow::Result<Relinked> {
            self.call("relink");
            Ok(self.relinks.clone().map_or(Relinked::Busy, Relinked::To))
        }
        async fn install_release(&self, dir: &Path, version: &Version) -> anyhow::Result<()> {
            self.call(format!("install {} {version}", dir.display()));
            if let Some(sh) = &self.busy_after_install {
                sh.listed(&[busy_session()]);
            }
            if self.fail_install {
                anyhow::bail!("checksum mismatch for pooltime-{version}-x.tar.gz; not installing");
            }
            Ok(())
        }
        async fn version_of(&self, bin: &Path) -> Option<Version> {
            self.call(format!("version {}", bin.display()));
            self.installed.clone()
        }
        async fn move_pool(&self, bin: &Path) -> anyhow::Result<()> {
            self.call(format!("move pool {}", bin.display()));
            Ok(())
        }
        fn save(&self, status: &MachineUpdate) {
            self.saved.lock().unwrap().push(status.clone());
        }
        fn lock(&self, _: &Path) -> anyhow::Result<Option<crate::fsutil::FileLock>> {
            self.call("lock");
            crate::release::try_lock(self.lock_dir.path(), self.lock_dir.path())
        }
        fn restart(&self, bin: &Path) -> anyhow::Error {
            self.call(format!("restart {}", bin.display()));
            anyhow::anyhow!("fake restart")
        }
        fn launched(&self) -> bool {
            self.launched
        }
        fn refused(&self, _: &Version, _: Option<u64>) -> Option<(String, String)> {
            self.refused.clone()
        }
        async fn stand_by(&self, _: &Path, v: &Version, tried: Tried) -> anyhow::Result<StandBy> {
            self.call(format!("stand by {v} for {}", tried.target));
            anyhow::ensure!(!self.no_slot, "no space left");
            Ok(match self.fail_stand_by {
                true => StandBy::Bad("it exited".into()),
                false => self.no_verdict.clone().unwrap_or(StandBy::Ready),
            })
        }
        async fn after_refusal(&self, _: &Ctx) {
            self.call("after refusal");
        }
        async fn put_back(&self, ctx: &Ctx, bad: &Version) -> anyhow::Result<()> {
            self.call(format!("put back {} for {bad}", ctx.current));
            Ok(())
        }
    }

    fn ctx(method: Method, current: &str) -> Ctx {
        Ctx {
            current: v(current),
            exe: match &method {
                Method::Homebrew { .. } => {
                    "/opt/homebrew/Cellar/pooltime/1.19.0/bin/pooltime".into()
                }
                _ => "/x/pooltime".into(),
            },
            method,
            auto_update: true,
            brew_no_auto_update: false,
        }
    }

    fn told(version: &str) -> Shared {
        let s = Shared::default();
        s.heard(Some(FleetUpdate {
            policy: TargetPolicy::Server,
            version: Some(version.into()),
            server_version: version.into(),
            ..Default::default()
        }));
        s
    }

    async fn run(sys: &Fake, ctx: &Ctx, shared: &Shared) -> MachineUpdate {
        check(sys, ctx, shared, None, &mut None, 1_000)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_standalone_binary_installs_the_servers_version_then_restarts() {
        let sys = Fake {
            installed: Some(v("1.20.0")),
            ..Default::default()
        };
        let s = run(&sys, &ctx(script(), "1.19.0"), &told("1.20.0")).await;
        assert_eq!(
            sys.calls(),
            [
                "lock",
                "install /x 1.20.0",
                "version /x/pooltime",
                "move pool /x/pooltime",
                "restart /x/pooltime"
            ]
        );
        // The fake restart "failed", so it says so; what it saved first says updated.
        assert_eq!(s.state, UpdateState::Failed);
        let saved = sys.saved.lock().unwrap()[0].clone();
        assert_eq!(saved.state, UpdateState::Updated);
        assert_eq!(saved.detail.as_deref(), Some("1.19.0 → 1.20.0"));
        assert_eq!(saved.attempt_ms, Some(1_000));
        // The restarted agent reports it as current, with the update as its last result.
        let after = after_restart(Some(saved), &v("1.20.0")).unwrap();
        assert_eq!(after.state, UpdateState::Current);
        assert_eq!(after.result.as_deref(), Some("updated 1.19.0 → 1.20.0"));
    }

    #[tokio::test]
    async fn with_the_launcher_the_new_version_stands_by_before_the_old_one_leaves() {
        let sys = Fake {
            installed: Some(v("1.71.0")),
            launched: true,
            ..Default::default()
        };
        run(&sys, &ctx(script(), "1.70.0"), &told("1.71.0")).await;
        // The pool isn't moved yet: the new agent does that once it has passed its trial.
        assert_eq!(
            sys.calls()[3..],
            ["stand by 1.71.0 for 1.71.0", "restart /x/pooltime"]
        );
        let sys = Fake {
            installed: Some(v("1.71.0")),
            launched: true,
            fail_stand_by: true,
            ..Default::default()
        };
        let s = run(&sys, &ctx(script(), "1.70.0"), &told("1.71.0")).await;
        assert_eq!(
            sys.calls()[3..],
            ["stand by 1.71.0 for 1.71.0", "put back 1.70.0 for 1.71.0"]
        );
        assert_eq!(s.state, UpdateState::Failed);
        assert_eq!(
            s.detail.as_deref(),
            Some("1.71.0 did not work here: it exited; still on 1.70.0")
        );
        // A server that is down says nothing about the version: it stays installed, and isn't a
        // failure that would stop the rollout.
        // Nor is one that just ended, the first time; then the other machines have waited enough.
        let last = |s: &Fake| s.calls().last().cloned();
        for (verdict, second) in [
            (StandBy::NoAnswer, UpdateState::Deferred),
            (StandBy::Ended("exit 0".into()), UpdateState::Failed),
        ] {
            let sys = Fake {
                installed: Some(v("1.71.0")),
                launched: true,
                no_verdict: Some(verdict),
                ..Default::default()
            };
            let (c, told) = (ctx(script(), "1.70.0"), told("1.71.0"));
            let s = run(&sys, &c, &told).await;
            assert_eq!(s.state, UpdateState::Deferred);
            let s = check(&sys, &c, &told, Some(s), &mut None, 2_000).await;
            assert_eq!(s.unwrap().state, second);
            let stood = "stand by 1.71.0 for 1.71.0";
            assert_eq!(last(&sys).as_deref(), Some(stood), "nothing put back");
        }
        // It couldn't be started: a failure of this machine, told at once.
        let sys = Fake {
            installed: Some(v("1.71.0")),
            launched: true,
            no_slot: true,
            ..Default::default()
        };
        let s = run(&sys, &ctx(script(), "1.70.0"), &told("1.71.0")).await;
        assert_eq!(s.state, UpdateState::Failed);
    }

    #[tokio::test]
    async fn a_version_that_did_not_work_is_not_installed_again() {
        let sys = Fake {
            launched: true,
            refused: Some(("1.71.0".into(), "it exited".into())),
            ..Default::default()
        };
        let s = run(&sys, &ctx(script(), "1.70.0"), &told("1.71.0")).await;
        assert_eq!(sys.calls(), ["after refusal"]);
        assert_eq!(s.state, UpdateState::Failed);
        assert_eq!(s.attempt_ms, None);
        let said = "1.71.0 did not work here: it exited; still on 1.70.0";
        assert_eq!(s.detail.as_deref(), Some(said));
        // The one before the launcher can't be run by it.
        let pin = Shared::default();
        pin.heard(Some(FleetUpdate {
            policy: TargetPolicy::Pinned,
            version: Some("1.60.0".into()),
            ..Default::default()
        }));
        let s = run(&sys, &ctx(script(), "1.70.0"), &pin).await;
        assert_eq!(s.state, UpdateState::Blocked);
    }

    #[test]
    fn an_agent_that_is_back_after_a_trial_says_what_failed() {
        let saved = MachineUpdate {
            state: UpdateState::Updated,
            target: Some("1.71.0".into()),
            attempt_ms: Some(5),
            result: Some("updated 1.70.0 → 1.71.0".into()),
            ..Default::default()
        };
        let refused: BTreeMap<_, _> = [("1.71.0".to_owned(), "it exited".to_owned())].into();
        let s = after_trial(Some(saved.clone()), &refused, &v("1.70.0")).unwrap();
        assert_eq!(s.state, UpdateState::Failed);
        assert_eq!(s.attempt_ms, Some(5));
        let said = "1.71.0 did not work here: it exited; still on 1.70.0";
        assert_eq!(s.detail.as_deref(), Some(said));
        assert_eq!(s.result, Some(format!("failed: {said}")));
        // One brought by a restart while it waited to switch.
        let waited = MachineUpdate {
            state: UpdateState::Deferred,
            ..saved.clone()
        };
        let now = after_restart(Some(waited), &v("1.71.0")).unwrap();
        assert_eq!(now.state, UpdateState::Current);
        // The new one itself, or one that wasn't refused.
        assert_eq!(
            after_trial(Some(saved.clone()), &refused, &v("1.71.0")),
            None
        );
        assert_eq!(
            after_trial(Some(saved), &BTreeMap::new(), &v("1.70.0")),
            None
        );
    }

    #[tokio::test]
    async fn a_restart_waits_for_turns_but_not_for_ever() {
        let shared = Shared::default();
        let mut since = None;
        assert!(
            shared.quiet(true, &mut since).await.is_err(),
            "no answer yet"
        );
        shared.heard(None);
        shared.listed(&[busy_session()]);
        let why = shared.quiet(true, &mut since).await.err().unwrap();
        assert!(why.contains("1 session turn"), "{why}");
        since = Instant::now().checked_sub(MAX_DEFER);
        assert!(shared.quiet(true, &mut since).await.is_ok());
        shared.listed(&[]);
        assert!(shared.quiet(true, &mut None).await.is_ok());
    }

    #[tokio::test]
    async fn a_failed_homebrew_upgrade_links_the_old_version_back() {
        let sys = Fake {
            fail_install: true,
            relinks: Some(v("1.19.0")),
            ..Default::default()
        };
        let s = run(&sys, &ctx(brew(), "1.19.0"), &told("1.20.0")).await;
        assert_eq!(s.state, UpdateState::Failed);
        assert_eq!(
            s.detail.as_deref(),
            Some("`brew upgrade x` took over 5 min and was ended; pooltime 1.19.0 was linked back")
        );
        assert_eq!(
            sys.calls(),
            [
                "lock",
                "brew update",
                "brew fetch",
                "brew upgrade",
                "relink"
            ]
        );
        // So does one that left a binary that doesn't run.
        let sys = Fake {
            relinks: Some(v("1.19.0")),
            ..Default::default()
        };
        let s = run(&sys, &ctx(brew(), "1.19.0"), &told("1.20.0")).await;
        assert!(s.detail.unwrap().ends_with("was linked back"));
        let s = run(&Fake::default(), &ctx(brew(), "1.19.0"), &told("1.20.0")).await;
        assert!(s.detail.unwrap().ends_with("while another brew runs"));
        // Brew installed the new one and didn't link it: linked, that is the update.
        let sys = Fake {
            relinks: Some(v("1.20.0")),
            ..Default::default()
        };
        run(&sys, &ctx(brew(), "1.19.0"), &told("1.20.0")).await;
        let restarts = |c: &String| c.starts_with("restart ");
        assert!(sys.calls().iter().any(restarts), "{:?}", sys.calls());
    }

    #[tokio::test]
    async fn homebrew_runs_brew_update_then_upgrade_unless_told_not_to() {
        let sys = Fake {
            installed: Some(v("1.21.0")),
            ..Default::default()
        };
        run(&sys, &ctx(brew(), "1.19.0"), &told("1.20.0")).await;
        assert_eq!(
            sys.calls(),
            [
                "lock",
                "brew update",
                "brew fetch",
                "brew upgrade",
                "version /opt/homebrew/bin/pooltime",
                "move pool /opt/homebrew/bin/pooltime",
                "restart /opt/homebrew/bin/pooltime"
            ]
        );

        // HOMEBREW_NO_AUTO_UPDATE: no `brew update`; the tap still has the old version.
        let sys = Fake {
            installed: Some(v("1.19.0")),
            ..Default::default()
        };
        let c = Ctx {
            brew_no_auto_update: true,
            ..ctx(brew(), "1.19.0")
        };
        let s = run(&sys, &c, &told("1.20.0")).await;
        assert_eq!(
            sys.calls(),
            [
                "lock",
                "brew fetch",
                "brew upgrade",
                "version /opt/homebrew/bin/pooltime"
            ]
        );
        assert_eq!(s.state, UpdateState::Behind);
        assert!(s.detail.unwrap().contains("HOMEBREW_NO_AUTO_UPDATE"));
    }

    #[tokio::test]
    async fn the_report_says_which_install_step_runs() {
        let shared = Arc::new(told("1.20.0"));
        let sys = Fake {
            installed: Some(v("1.20.0")),
            watch: Some(shared.clone()),
            ..Default::default()
        };
        run(&sys, &ctx(brew(), "1.19.0"), &shared).await;
        let reported = sys.reported.lock().unwrap().clone();
        assert!(
            reported
                .iter()
                .any(|d| d.starts_with("running `brew update`")),
            "{reported:?}"
        );
        assert!(
            reported
                .iter()
                .any(|d| d.starts_with("running `brew upgrade`")),
            "{reported:?}"
        );
        assert!(
            reported
                .iter()
                .any(|d| d.starts_with("1.20.0 is installed; moving the pool service")),
            "{reported:?}"
        );
        // The interim status names the target and the attempt (what `fleet update` reads).
        let interim = shared.status().unwrap();
        assert_eq!(interim.state, UpdateState::Behind);
        assert_eq!(interim.target.as_deref(), Some("1.20.0"));
        assert_eq!(interim.attempt_ms, Some(1_000));

        // HOMEBREW_NO_AUTO_UPDATE: no `brew update` to report.
        let shared = Arc::new(told("1.20.0"));
        let sys = Fake {
            installed: Some(v("1.20.0")),
            watch: Some(shared.clone()),
            ..Default::default()
        };
        let c = Ctx {
            brew_no_auto_update: true,
            ..ctx(brew(), "1.19.0")
        };
        run(&sys, &c, &shared).await;
        let reported = sys.reported.lock().unwrap().clone();
        assert!(
            !reported.iter().any(|d| d.contains("`brew update`")),
            "{reported:?}"
        );
        assert!(
            reported.iter().any(|d| d.contains("`brew upgrade`")),
            "{reported:?}"
        );

        let shared = Arc::new(told("1.20.0"));
        let sys = Fake {
            installed: Some(v("1.20.0")),
            watch: Some(shared.clone()),
            ..Default::default()
        };
        run(&sys, &ctx(script(), "1.19.0"), &shared).await;
        let reported = sys.reported.lock().unwrap().clone();
        assert!(
            reported.contains(&"downloading and installing 1.20.0".to_owned()),
            "{reported:?}"
        );
    }

    #[tokio::test]
    async fn an_update_waits_while_a_turn_runs_then_goes_ahead() {
        let sys = Fake {
            installed: Some(v("1.20.0")),
            ..Default::default()
        };
        let shared = told("1.20.0");
        shared.listed(&[SessionInfo {
            state: SessionState::Working,
            status: Some(SessionStatus::Busy),
            ..Default::default()
        }]);
        let c = ctx(script(), "1.19.0");
        let mut since = None;
        let s = check(&sys, &c, &shared, None, &mut since, 1).await.unwrap();
        assert_eq!(s.state, UpdateState::Deferred);
        assert_eq!(s.target.as_deref(), Some("1.20.0"));
        assert!(s.detail.unwrap().starts_with("1 session turn running"));
        assert!(sys.calls().is_empty(), "{:?}", sys.calls());
        assert!(since.is_some());

        // A command that changes sessions holds it too.
        shared.listed(&[]);
        let guard = shared.command();
        let s = check(&sys, &c, &shared, None, &mut since, 2).await.unwrap();
        assert_eq!(s.state, UpdateState::Deferred);
        assert!(sys.calls().is_empty());
        drop(guard);

        // Past the longest wait it goes ahead anyway.
        shared.listed(&[SessionInfo {
            state: SessionState::Working,
            status: Some(SessionStatus::Busy),
            ..Default::default()
        }]);
        let mut long_ago = Instant::now().checked_sub(MAX_DEFER + Duration::from_secs(1));
        if long_ago.is_some() {
            check(&sys, &c, &shared, None, &mut long_ago, 3).await;
            assert!(sys.calls().contains(&"restart /x/pooltime".to_owned()));
        }
    }

    #[tokio::test]
    async fn update_waits_while_a_move_runs() {
        let sys = Fake {
            installed: Some(v("1.20.0")),
            ..Default::default()
        };
        let shared = told("1.20.0");
        let c = ctx(script(), "1.19.0");
        let (one, two) = (shared.hold_move(), shared.hold_move());
        let s = check(&sys, &c, &shared, None, &mut None, 1).await.unwrap();
        assert_eq!(s.state, UpdateState::Deferred);
        assert!(s.detail.unwrap().starts_with("a session is moving;"));
        assert!(sys.calls().is_empty(), "{:?}", sys.calls());
        // Hurried too: a move outlasts a restart only from its record, not from the middle of a
        // step.
        *shared.nudge.lock().unwrap() = Some((1, Instant::now()));
        let _turn = shared.command();
        let s = check(&sys, &c, &shared, None, &mut None, 2).await.unwrap();
        assert!(s
            .detail
            .unwrap()
            .starts_with("1 command running and a session is moving;"));
        drop((one, two, _turn));
        check(&sys, &c, &shared, None, &mut None, 3).await;
        assert!(sys.calls().contains(&"restart /x/pooltime".to_owned()));
    }

    #[tokio::test]
    async fn a_nudge_hurries_past_turns_but_not_commands() {
        let sys = Fake {
            installed: Some(v("1.20.0")),
            ..Default::default()
        };
        let shared = told("1.20.0");
        let busy = [SessionInfo {
            state: SessionState::Working,
            status: Some(SessionStatus::Busy),
            ..Default::default()
        }];
        shared.listed(&busy);
        assert!(!shared.hurried());
        // An answer carrying a nudge: hurried, and the loop is woken.
        let nudged = |n| FleetUpdate {
            policy: TargetPolicy::Server,
            version: Some("1.20.0".into()),
            server_version: "1.20.0".into(),
            nudge_ms: Some(n),
            ..Default::default()
        };
        shared.heard(Some(nudged(7)));
        assert!(shared.hurried());
        assert!(
            tokio::time::timeout(Duration::from_millis(50), shared.changed.notified())
                .await
                .is_ok(),
            "a new nudge wakes the update loop"
        );
        // The same nudge again doesn't wake it.
        shared.heard(Some(nudged(7)));
        assert!(
            tokio::time::timeout(Duration::from_millis(50), shared.changed.notified())
                .await
                .is_err()
        );
        // A command still holds it.
        let c = ctx(script(), "1.19.0");
        let guard = shared.command();
        let s = check(&sys, &c, &shared, None, &mut None, 1).await.unwrap();
        assert_eq!(s.state, UpdateState::Deferred);
        assert!(s.detail.unwrap().starts_with("1 command running"));
        drop(guard);
        // A turn doesn't: it installs and restarts.
        check(&sys, &c, &shared, None, &mut None, 2).await;
        assert!(sys.calls().contains(&"restart /x/pooltime".to_owned()));
        // Without a recent nudge the turn holds it again.
        *shared.nudge.lock().unwrap() = Instant::now().checked_sub(HURRY_FOR).map(|at| (7, at));
        assert!(!shared.hurried());
        let sys = Fake {
            installed: Some(v("1.20.0")),
            ..Default::default()
        };
        let s = check(&sys, &c, &shared, None, &mut None, 3).await.unwrap();
        assert_eq!(s.state, UpdateState::Deferred);
    }

    /// An update of a hurried agent, in its own task.
    fn hurried_update(
        shared: &Arc<Shared>,
    ) -> (Arc<Fake>, tokio::task::JoinHandle<Option<MachineUpdate>>) {
        *shared.nudge.lock().unwrap() = Some((1, Instant::now()));
        spawn_update(shared)
    }

    fn spawn_update(
        shared: &Arc<Shared>,
    ) -> (Arc<Fake>, tokio::task::JoinHandle<Option<MachineUpdate>>) {
        let sys = Arc::new(Fake {
            installed: Some(v("1.20.0")),
            ..Default::default()
        });
        let (sys2, shared) = (sys.clone(), shared.clone());
        let task = tokio::spawn(async move {
            let c = ctx(script(), "1.19.0");
            check(&*sys2, &c, &shared, None, &mut None, 1).await
        });
        (sys, task)
    }

    fn restarted(sys: &Fake) -> bool {
        sys.calls().iter().any(|c| c.starts_with("restart"))
    }

    #[tokio::test(start_paused = true)]
    async fn a_hurried_restart_waits_for_relayed_answers_and_takes_no_new_ones() {
        let shared = Arc::new(told("1.20.0"));
        let answer = shared.relayed().enter();
        let (sys, task) = hurried_update(&shared);
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(!restarted(&sys), "it cut a running answer");
        assert!(shared.relayed().closed(), "new requests are held");
        let detail = shared.status().unwrap().detail.unwrap();
        assert!(detail.contains("running answers"), "{detail}");
        drop(answer);
        task.await.unwrap();
        assert!(restarted(&sys));
        // The (fake) restart failed: the relay takes requests again.
        assert!(!shared.relayed().closed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_turn_whose_request_is_held_doesnt_put_an_unhurried_restart_off() {
        let shared = Arc::new(told("1.20.0"));
        // A subagent's answer: no session counts as running a turn.
        let answer = shared.relayed().enter();
        let (sys, task) = spawn_update(&shared);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(shared.relayed().closed() && !restarted(&sys));
        shared.listed(&[busy_session()]);
        drop(answer);
        task.await.unwrap();
        assert!(restarted(&sys));
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_never_ends_holds_the_restart_only_so_long() {
        let shared = Arc::new(told("1.20.0"));
        let _answer = shared.relayed().enter();
        let t0 = tokio::time::Instant::now();
        let (sys, task) = hurried_update(&shared);
        task.await.unwrap();
        assert!(restarted(&sys));
        let took = t0.elapsed();
        assert!(
            took >= RELAY_DRAIN && took < RELAY_DRAIN + Duration::from_secs(5),
            "{took:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_command_that_starts_while_answers_finish_puts_the_restart_off() {
        let shared = Arc::new(told("1.20.0"));
        let answer = shared.relayed().enter();
        let (sys, task) = hurried_update(&shared);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _command = shared.command();
        // At once, though the answer still runs: held requests don't wait for nothing.
        let s = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("put off without waiting for the answer")
            .unwrap()
            .unwrap();
        drop(answer);
        assert_eq!(s.state, UpdateState::Deferred);
        assert!(!restarted(&sys));
        assert!(!shared.relayed().closed(), "held requests go on");
    }

    #[tokio::test(start_paused = true)]
    async fn an_update_waits_for_ssh_connections_in_use_but_not_a_hurried_one() {
        let shared = Arc::new(told("1.20.0"));
        let copy = shared.shells().place(8).unwrap();
        let (sys, task) = spawn_update(&shared);
        let s = task.await.unwrap().unwrap();
        assert_eq!(s.state, UpdateState::Deferred);
        let detail = s.detail.unwrap();
        assert!(detail.contains("1 ssh connection in use"), "{detail}");
        assert!(!restarted(&sys));
        assert!(shared.busy_running().is_none(), "`claude update` may run");

        let (sys, task) = hurried_update(&shared);
        task.await.unwrap();
        assert!(restarted(&sys), "`pooltime fleet update` doesn't wait");

        *shared.nudge.lock().unwrap() = None;
        drop(copy);
        let (sys, task) = spawn_update(&shared);
        task.await.unwrap();
        assert!(restarted(&sys));
    }

    #[tokio::test(start_paused = true)]
    async fn ssh_connections_hold_an_update_only_so_long() {
        let shared = Arc::new(told("1.20.0"));
        let _copy = shared.shells().place(8).unwrap();
        let sys = Fake {
            installed: Some(v("1.20.0")),
            ..Default::default()
        };
        let mut since = Instant::now().checked_sub(MAX_DEFER);
        assert!(since.is_some());
        check(&sys, &ctx(script(), "1.19.0"), &shared, None, &mut since, 1).await;
        assert!(restarted(&sys));
    }

    /// A copy that began while running answers finish puts an unhurried restart off, as a
    /// command does.
    #[tokio::test(start_paused = true)]
    async fn an_ssh_connection_opened_while_answers_finish_puts_the_restart_off() {
        let shared = Arc::new(told("1.20.0"));
        let _answer = shared.relayed().enter();
        let (sys, task) = spawn_update(&shared);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _copy = shared.shells().place(8).unwrap();
        let s = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("put off at once")
            .unwrap()
            .unwrap();
        assert_eq!(s.state, UpdateState::Deferred);
        assert!(!restarted(&sys));
    }

    #[tokio::test]
    async fn a_second_updater_waits_for_the_first() {
        let sys = Fake {
            installed: Some(v("1.20.0")),
            ..Default::default()
        };
        // Another updater (`server self-update`, another process) holds the lock.
        let other = crate::release::try_lock(sys.lock_dir.path(), sys.lock_dir.path())
            .unwrap()
            .unwrap();
        let s = run(&sys, &ctx(script(), "1.19.0"), &told("1.20.0")).await;
        assert_eq!(s.state, UpdateState::Deferred);
        assert!(s.detail.unwrap().contains("another update"));
        assert_eq!(sys.calls(), ["lock"], "nothing installed");
        drop(other);
    }

    #[tokio::test]
    async fn a_turn_that_starts_during_the_install_holds_the_restart() {
        let shared = Arc::new(told("1.20.0"));
        let sys = Fake {
            installed: Some(v("1.20.0")),
            busy_after_install: Some(shared.clone()),
            ..Default::default()
        };
        let c = ctx(script(), "1.19.0");
        let mut since = None;
        let s = check(&sys, &c, &shared, None, &mut since, 1).await.unwrap();
        assert_eq!(s.state, UpdateState::Deferred);
        assert!(
            s.detail.unwrap().contains("1.20.0 is installed"),
            "restart waits"
        );
        assert!(!sys.calls().iter().any(|c| c.starts_with("restart")));
        // The turn ends: the next check restarts.
        shared.listed(&[]);
        let sys = Fake {
            installed: Some(v("1.20.0")),
            ..Default::default()
        };
        check(&sys, &c, &shared, None, &mut since, 2).await;
        assert!(sys.calls().contains(&"restart /x/pooltime".to_owned()));
    }

    #[tokio::test]
    async fn the_downgrade_hook_runs_only_before_restarting_onto_an_older_version() {
        let pinned = |version: &str| {
            let s = Shared::default();
            s.heard(Some(FleetUpdate {
                policy: TargetPolicy::Pinned,
                version: Some(version.into()),
                server_version: "1.21.0".into(),
                ..Default::default()
            }));
            s
        };
        let hooked = |s: &Shared| {
            let ran = Arc::new(AtomicUsize::new(0));
            let r = ran.clone();
            s.on_downgrade(move || {
                r.fetch_add(1, Ordering::SeqCst);
            });
            ran
        };
        // Pinned back from 1.21.0 to 1.20.0: the hook runs, then the restart.
        let shared = pinned("1.20.0");
        let ran = hooked(&shared);
        let sys = Fake {
            installed: Some(v("1.20.0")),
            ..Default::default()
        };
        check(
            &sys,
            &ctx(script(), "1.21.0"),
            &shared,
            None,
            &mut None,
            1_000,
        )
        .await;
        assert!(sys.calls().contains(&"restart /x/pooltime".to_owned()));
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        // Forward: no hook.
        let shared = told("1.21.0");
        let ran = hooked(&shared);
        let sys = Fake {
            installed: Some(v("1.21.0")),
            ..Default::default()
        };
        check(
            &sys,
            &ctx(script(), "1.20.0"),
            &shared,
            None,
            &mut None,
            1_000,
        )
        .await;
        assert!(sys.calls().contains(&"restart /x/pooltime".to_owned()));
        assert_eq!(ran.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn never_downgrades_and_refuses_a_bad_download() {
        // Ahead of the server: nothing runs.
        let sys = Fake::default();
        let s = run(&sys, &ctx(script(), "1.21.0"), &told("1.20.0")).await;
        assert_eq!(s.state, UpdateState::Current);
        assert!(sys.calls().is_empty());

        // A checksum mismatch: failed, nothing restarted.
        let sys = Fake {
            fail_install: true,
            ..Default::default()
        };
        let s = run(&sys, &ctx(script(), "1.19.0"), &told("1.20.0")).await;
        assert_eq!(s.state, UpdateState::Failed);
        assert!(s.detail.unwrap().contains("checksum mismatch"));
        assert_eq!(sys.calls(), ["lock", "install /x 1.20.0"]);

        // Installed, but the binary says it is still the old one: no restart.
        let sys = Fake {
            installed: Some(v("1.19.0")),
            ..Default::default()
        };
        let s = run(&sys, &ctx(script(), "1.19.0"), &told("1.20.0")).await;
        assert_eq!(s.state, UpdateState::Behind);
        assert!(!sys.calls().iter().any(|c| c.starts_with("restart")));
    }

    #[tokio::test]
    async fn off_and_older_servers() {
        let sys = Fake {
            latest: Some(v("1.20.0")),
            installed: Some(v("1.20.0")),
            ..Default::default()
        };
        let off = Ctx {
            auto_update: false,
            ..ctx(script(), "1.19.0")
        };
        let s = run(&sys, &off, &told("1.20.0")).await;
        assert_eq!(s.state, UpdateState::Off);
        assert!(sys.calls().is_empty());

        // No answer yet: nothing.
        let none = Shared::default();
        assert_eq!(
            check(&sys, &ctx(script(), "1.19.0"), &none, None, &mut None, 1).await,
            None
        );

        // An older server names no target: the newest release, as before.
        let older = Shared::default();
        older.heard(None);
        run(&sys, &ctx(script(), "1.19.0"), &older).await;
        assert_eq!(sys.calls()[..3], ["latest", "lock", "install /x 1.20.0"]);
    }

    #[test]
    fn claude_code_updates_off_in_settings() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(claude_updates_off(d.path()), None);
        std::fs::write(
            d.path().join("settings.json"),
            r#"{"env": {"DISABLE_AUTOUPDATER": "1"}}"#,
        )
        .unwrap();
        assert_eq!(claude_updates_off(d.path()), Some("DISABLE_AUTOUPDATER"));
        std::fs::write(
            d.path().join("settings.json"),
            r#"{"env": {"DISABLE_AUTOUPDATER": "0"}}"#,
        )
        .unwrap();
        assert_eq!(claude_updates_off(d.path()), None);
    }

    #[test]
    fn claude_code_on_stable_or_from_homebrew_is_left_alone() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(claude_hold(d.path(), None), None);
        // A native install: `claude update` works.
        let native = d.path().join("share/claude/versions/2.1.400");
        std::fs::create_dir_all(native.parent().unwrap()).unwrap();
        std::fs::write(&native, "").unwrap();
        assert_eq!(claude_hold(d.path(), Some(&native)), None);
        // A cask, through its bin symlink.
        let cask = d.path().join("Caskroom/claude-code/2.1.390/claude");
        std::fs::create_dir_all(cask.parent().unwrap()).unwrap();
        std::fs::write(&cask, "").unwrap();
        std::fs::create_dir_all(d.path().join("bin")).unwrap();
        std::os::unix::fs::symlink(&cask, d.path().join("bin/claude")).unwrap();
        assert_eq!(
            claude_hold(d.path(), Some(&d.path().join("bin/claude"))),
            Some(ClaudeHold::Homebrew)
        );
        std::fs::write(
            d.path().join("settings.json"),
            r#"{"autoUpdatesChannel": "stable"}"#,
        )
        .unwrap();
        assert_eq!(
            claude_hold(d.path(), Some(&native)),
            Some(ClaudeHold::Stable)
        );
        std::fs::write(
            d.path().join("settings.json"),
            r#"{"autoUpdatesChannel": "stable", "env": {"DISABLE_UPDATES": "1"}}"#,
        )
        .unwrap();
        assert_eq!(
            claude_hold(d.path(), Some(&native)),
            Some(ClaudeHold::Off("DISABLE_UPDATES"))
        );
    }

    #[tokio::test]
    async fn claude_update_waits_for_turns_and_holds() {
        // A `claude` that records it ran.
        let d = tempfile::tempdir().unwrap();
        let ran = d.path().join("ran");
        let bin = d.path().join("claude");
        std::fs::write(
            &bin,
            format!("#!/bin/sh\ntouch {}\necho updated\n", ran.display()),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let cli = crate::fleet::claude::ClaudeCli::new(vec![bin.to_string_lossy().into_owned()]);
        let shared = Shared::default();
        shared.heard(Some(FleetUpdate {
            claude_code_newest: Some("2.1.400".into()),
            ..Default::default()
        }));
        shared.set_cc_version(Some("2.1.390".into()));
        let (mut tried, mut said) = (None, false);
        // A turn runs: not now.
        shared.listed(&[busy_session()]);
        nudge_claude(&shared, &cli, d.path(), &mut tried, &mut said).await;
        assert!(!ran.exists());
        // On the stable channel: never, said once.
        shared.listed(&[]);
        std::fs::write(
            d.path().join("settings.json"),
            r#"{"autoUpdatesChannel": "stable"}"#,
        )
        .unwrap();
        nudge_claude(&shared, &cli, d.path(), &mut tried, &mut said).await;
        assert!(!ran.exists());
        assert!(said);
        // Neither: it runs.
        std::fs::remove_file(d.path().join("settings.json")).unwrap();
        nudge_claude(&shared, &cli, d.path(), &mut tried, &mut said).await;
        assert!(ran.exists());
        assert!(tried.is_some());
    }

    #[test]
    fn an_unreadable_answer_keeps_a_pin_and_only_an_older_server_means_latest() {
        let s = Shared::default();
        let pin = FleetUpdate {
            policy: TargetPolicy::Pinned,
            version: Some("1.20.0".into()),
            ..Default::default()
        };
        s.answer(Heard::Target(pin.clone()));
        let woke =
            |s: &Shared| futures_util::FutureExt::now_or_never(s.changed.notified()).is_some();
        assert!(woke(&s));
        // A body that couldn't be read: the pin stays, nothing wakes.
        s.answer(answer_target(b"{not json"));
        assert_eq!(s.fleet(), Some(Some(pin.clone())));
        assert!(!woke(&s));
        assert_eq!(
            target_of(s.fleet().unwrap().as_ref()),
            Some(Target::Version {
                version: v("1.20.0"),
                pinned: true
            })
        );
        // A decoded body without `update` is an older server: the newest release.
        s.answer(answer_target(b"{}"));
        assert_eq!(target_of(s.fleet().unwrap().as_ref()), Some(Target::Latest));
        assert!(woke(&s));
    }

    #[test]
    fn a_report_answer_names_the_target_or_says_nothing() {
        let update = FleetUpdate {
            version: Some("1.20.0".into()),
            server_version: "1.20.0".into(),
            ..Default::default()
        };
        let mut body = serde_json::to_value(ReportAnswer {
            update: Some(update.clone()),
            ..Default::default()
        })
        .unwrap();
        // With what an older server's Assistant puts there, whatever its shape.
        for assistant in [
            serde_json::json!({"needs_you": {"default": 2}, "sessions": {"s1": {"level": "safe"}}}),
            serde_json::json!(3),
        ] {
            body["assistant"] = assistant;
            let body = serde_json::to_vec(&body).unwrap();
            assert_eq!(answer_target(&body), Heard::Target(update.clone()));
        }
        assert_eq!(answer_target(b"{}"), Heard::Older);
        for body in [&b""[..], b"not json", b"[1,2]"] {
            assert_eq!(answer_target(body), Heard::Unreadable, "{body:?}");
        }
    }

    #[test]
    fn a_new_target_wakes_the_loop_and_the_same_one_does_not() {
        let s = told("1.20.0");
        // The first answer wakes it (a permit is stored).
        let woke =
            |s: &Shared| futures_util::FutureExt::now_or_never(s.changed.notified()).is_some();
        assert!(woke(&s));
        s.heard(Some(FleetUpdate {
            policy: TargetPolicy::Server,
            version: Some("1.20.0".into()),
            server_version: "1.20.0".into(),
            claude_code_newest: Some("2.1.1".into()),
            nudge_ms: None,
            waits: None,
        }));
        assert!(!woke(&s));
        s.heard(Some(FleetUpdate {
            policy: TargetPolicy::Server,
            version: Some("1.21.0".into()),
            ..Default::default()
        }));
        assert!(woke(&s));
    }
}
