//! The agent's two loops: report this machine to the server, and run the commands it queues.
//! Server and network errors only back off; nothing here returns on them.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, bail, Context};
use serde::Serialize;
use tokio::sync::Notify;
use tokio::task::JoinSet;

use super::cleanup::processes;
use super::cleanup::{self, Tracker};
use super::config::AgentConfig;
use super::ledger::{Claim, Ledger};
use super::model_run;
use super::profiles::ProfileSet;
use super::report::{self, Identity, Sent};
use crate::fleet::attach::host::MAX_ATTACHES;
use crate::fleet::claude::list::Listed;
use crate::fleet::claude::{transcript, ClaudeCli, LoadSampler};
use crate::fleet::proto::{
    Command, CommandResult, Load, MachineReport, PromptCounted, QueuedCommand, SessionInfo,
    ACKS_HEADER, INTERRUPTED, PROTOCOL_VERSION, VERSION_HEADER,
};
use crate::fleet::retry;
use crate::fleet::route::{Http, Req};
use crate::fleet::tunnel::agent::TunnelLimit;
use crate::fleet::tunnel::client::Dialer;
use crate::fleet::tunnel::discover::PortWatch;
use crate::fsutil::Busy;

const POLL_WAIT_SECS: u64 = 25;
/// The answer to a command an older server sends for `fleet_fetch` or `fleet_show_app`.
pub const RETIRED_ANSWER: &str = "fleet_fetch and fleet_show_app were removed from pooltime: \
     copy files with scp or rsync and show apps with ssh <machine> adb or xcrun simctl \
     (pooltime ssh, docs/fleet.md)";
/// The answer to a job an older server's Assistant sends.
pub const RETIRED_JOB_ANSWER: &str =
    "the server-side Assistant was removed from pooltime: update pooltime on the fleet server";
/// How long a changed session file waits for the rest of its save before the agent reports.
const WAKE_SETTLE: Duration = Duration::from_millis(50);
/// The shortest time between two reports a changed session file asks for.
const WAKE_GAP: Duration = Duration::from_millis(300);
const POLL_TIMEOUT: Duration = Duration::from_secs(40);
const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const VERSION_REFRESH: Duration = Duration::from_secs(600);
/// The same once it couldn't be asked, and twice as long after each further time. A call may take 20 s, and a
/// report waits for it.
const VERSION_AGAIN: Duration = Duration::from_secs(60);
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// The longest a poll or report waits on a server's `Retry-After`.
const RETRY_AFTER_MAX: Duration = Duration::from_secs(300);
/// A command's result that the server did not take (rate limited, 5xx, no connection) is sent
/// again after this, doubling up to [`RESULT_WAIT_MAX`] (or after the server's `Retry-After`),
/// until [`RESULT_GIVE_UP`] has passed.
const RESULT_WAIT_START: Duration = Duration::from_millis(250);
const RESULT_WAIT_MAX: Duration = Duration::from_secs(5);
const RESULT_GIVE_UP: Duration = Duration::from_secs(60);
/// Results being delivered at once (each waits its turn beyond this).
static RESULT_SENDS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);
/// Worktree state (git status per worktree) refresh; new worktrees are sized on discovery.
const WORKTREE_SCAN_EVERY: Duration = Duration::from_secs(120);
/// Full re-measure of every worktree's size (a disk walk).
const SIZE_EVERY: Duration = Duration::from_secs(30 * 60);
/// How often event subscriptions on GitHub that nobody needs are looked for.
const SUBSCRIPTIONS_EVERY: Duration = Duration::from_secs(30 * 60);
/// What else takes the disk's space is measured this often (a long walk).
const DISK_USE_EVERY: Duration = Duration::from_secs(3 * 3600);
/// First automatic cleanup after the agent starts, so restarts don't postpone it forever.
const FIRST_CLEANUP_AFTER: Duration = Duration::from_secs(120);
const RESOURCE_TICK: Duration = Duration::from_secs(15);
/// A cleanup pass runs this long after a session moved here or away.
const CLEANUP_AFTER_MOVE: Duration = Duration::from_secs(120);
/// With free disk under the low-disk floor, a cleanup pass runs at once, but no more often
/// than this.
const LOW_DISK_CLEANUP_GAP: Duration = Duration::from_secs(10 * 60);
/// How often shared Claude Code files are linked and synced (and the setting re-read).
pub const SHARE_EVERY: Duration = Duration::from_secs(3);
/// How often config is synced through the fleet server (`[share] server = true`).
const SYNC_EVERY: Duration = Duration::from_secs(15);
/// How soon the Bitwarden login is asked for again after the server said it hasn't seen this
/// machine take it yet.
const LOGIN_RETRY: Duration = Duration::from_secs(10);
/// How often the fleet server's secrets are fetched.
const SECRETS_EVERY: Duration = Duration::from_secs(60);
/// A config sync request's limit.
const SYNC_TIMEOUT: Duration = Duration::from_secs(120);
/// Base64 bodies in one config sync push, at most (one file may go over).
const SYNC_BATCH_BYTES: usize = 8 << 20;
/// Pages of one config sync pull, at most (the rest comes next pass).
const SYNC_MAX_PAGES: usize = 100;
/// How long a session this agent started carries its dispatch's `client_ref` in reports.
const CLIENT_REF_FOR: Duration = Duration::from_secs(600);

/// The `client_ref` of each session this agent started lately, by profile and job id (job ids
/// are only unique within a profile).
#[derive(Default)]
struct ClientRefs(Mutex<HashMap<(String, String), (String, Instant)>>);

impl ClientRefs {
    fn add(&self, profile: &str, job_id: &str, client_ref: &str) {
        let mut m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        m.retain(|_, (_, at)| at.elapsed() < CLIENT_REF_FOR);
        m.insert(
            (profile.to_owned(), job_id.to_owned()),
            (client_ref.to_owned(), Instant::now()),
        );
    }

    /// Mark each listed session with its dispatch's ref while that is recent.
    fn apply(&self, sessions: &mut [crate::fleet::proto::SessionInfo]) {
        let m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        for s in sessions {
            let key = (s.profile.clone().unwrap_or_default(), s.job_id.clone());
            if let Some((r, at)) = m.get(&key) {
                if at.elapsed() < CLIENT_REF_FOR {
                    s.client_ref = Some(r.clone());
                }
            }
        }
    }
}

/// Which session folders a model run may be shown files of.
fn read_guard(cfg: &AgentConfig, profiles: &ProfileSet) -> model_run::Guard {
    model_run::Guard::new(
        crate::config::home_dir(),
        crate::config::Paths::resolve().home,
        std::iter::once(state_dir(cfg)).chain(profiles.all().iter().map(|p| p.dir.clone())),
    )
}

/// The agent's own folder, beside its pinned certificate.
pub(crate) fn state_dir(cfg: &AgentConfig) -> PathBuf {
    cfg.cert
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

struct Backoff(Duration);

impl Backoff {
    fn new() -> Backoff {
        Backoff(BACKOFF_START)
    }

    fn reset(&mut self) {
        self.0 = BACKOFF_START;
    }

    async fn wait(&mut self) {
        tokio::time::sleep(self.0).await;
        self.0 = (self.0 * 2).min(BACKOFF_MAX);
    }

    /// [`Self::wait`] after the failed call `e`, at least as long as the server's `Retry-After`
    /// (a rate-limiting proxy says how long it wants the agent gone).
    async fn wait_after(&mut self, e: &anyhow::Error) {
        if let Some(asked) = retry::retryable(e).flatten() {
            tokio::time::sleep(asked.saturating_sub(self.0).min(RETRY_AFTER_MAX)).await;
        }
        self.wait().await;
    }
}

/// The agent's connection to the fleet server.
#[derive(Clone)]
pub struct Link {
    http: Http,
    server: String,
    token: String,
    /// Tunnels' websockets, with the same trust and token.
    dialer: Option<Dialer>,
    /// Places for open tunnels.
    tunnels: TunnelLimit,
    /// Places for open attach streams.
    attaches: TunnelLimit,
    /// The SSH server's connections.
    shells: crate::fleet::ssh::host::Shells,
    /// The loopback relay and whether it listens, when it is on.
    relay: Option<(String, super::inference::Listening)>,
}

/// How long connecting to the server by its name may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The settings of a client that is kept for as long as the agent runs: a connection that went silent (a
/// firewall or a sleep forgot it) is found dead within half a minute, and requests go on a new one.
fn lasting(b: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    b.connect_timeout(CONNECT_TIMEOUT)
        .http2_keep_alive_interval(Duration::from_secs(20))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(true)
}

impl Link {
    pub(super) fn new(cfg: &AgentConfig) -> anyhow::Result<Link> {
        Ok(Link {
            http: Http::new(&cfg.server, cfg.trust, &cfg.cert, &cfg.token, lasting)?,
            server: cfg.server.trim_end_matches('/').to_owned(),
            token: cfg.token.clone(),
            dialer: Some(Dialer::new(&cfg.server, cfg.trust, &cfg.cert, &cfg.token)?),
            tunnels: TunnelLimit::default(),
            attaches: TunnelLimit::new(MAX_ATTACHES),
            shells: Default::default(),
            relay: None,
        })
    }

    /// Count the SSH connections served in `shells`.
    fn with_shells(mut self, shells: crate::fleet::ssh::host::Shells) -> Link {
        self.shells = shells;
        self
    }

    /// Sessions' tool connections go through the relay at `url` while it is `listening`.
    fn with_relay(mut self, url: String, listening: super::inference::Listening) -> Link {
        self.relay = Some((url, listening));
        self
    }

    /// Where Claude Code reaches the fleet server's MCP endpoints: the loopback relay, or the
    /// server itself while the relay is off or can't listen.
    fn mcp_base(&self) -> &str {
        match &self.relay {
            Some((url, listening)) if listening.get() != Some(false) => url,
            _ => &self.server,
        }
    }

    /// Whether it is known yet if the relay listens: until then the entries stay as they are.
    fn mcp_base_known(&self) -> bool {
        self.relay.as_ref().is_none_or(|(_, l)| l.get().is_some())
    }

    /// [`Link::mcp_base`] once it is known, for a session that keeps for good the address it
    /// starts with. A starting relay says so within its grace; waited for a little longer at most.
    async fn mcp_base_settled(&self) -> &str {
        let until = Instant::now() + RELAY_START_GRACE + Duration::from_secs(5);
        while !self.mcp_base_known() && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.mcp_base()
    }

    /// A server with plain HTTP and no tunnels (tests).
    #[cfg(test)]
    pub(crate) fn plain(server: &str, token: &str) -> Link {
        Link {
            http: Http::plain(reqwest::Client::new()),
            server: server.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
            dialer: None,
            tunnels: TunnelLimit::default(),
            attaches: TunnelLimit::new(MAX_ATTACHES),
            shells: Default::default(),
            relay: None,
        }
    }

    pub(crate) fn request(&self, method: reqwest::Method, path: &str) -> Req {
        self.http
            .request(method, format!("{}{path}", self.server))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&self.token)
    }

    pub(crate) async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&impl Serialize>,
        timeout: Duration,
    ) -> anyhow::Result<reqwest::Response> {
        let mut req = self.request(method, path).timeout(timeout);
        if let Some(body) = body {
            req = req
                .header("content-type", "application/json")
                .body(serde_json::to_vec(body)?);
        }
        let resp = req.send().await?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let message = format!("server answered {}", resp.status());
        Err(retry::Refused::of(&resp, message).into())
    }
}

/// How often the peer manager re-applies its last snapshot (removal graces, respawns).
const PEERS_TICK: Duration = Duration::from_secs(2);
/// How long the server may take to say which prompts it lists: they are hidden meanwhile.
const PROMPTS_TIMEOUT: Duration = Duration::from_secs(5);
/// The most prompts that wait to be counted.
const PROMPT_COUNTS: usize = 500;
/// How often, and how long apart, it is tried to have one counted while the server is away.
const PROMPT_COUNT_TRIES: usize = 60;
const PROMPT_COUNT_RETRY: Duration = Duration::from_secs(30);
/// A relayed message's limit: the server waits up to 75 s for the target machine.
const RELAY_TIMEOUT: Duration = Duration::from_secs(80);
/// Inbound lines being relayed at once (each in its own task).
static RELAYS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);
/// The last relay failure, for `agent doctor`: `<fleet dir>/peers-error.json`.
pub(crate) const RELAY_ERROR_FILE: &str = "peers-error.json";

/// The peer manager, when peers are on here: `[peers] enabled`, macOS (`os`) and at least one
/// served profile the `[peers] profiles` filter keeps. Each profile's version gate runs with
/// every report ([`peers_part`]).
pub(crate) fn peer_manager(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    os: &str,
    spawner: Arc<dyn super::peers::Spawner>,
    waker: Arc<dyn super::peers::Waker>,
    state_file: PathBuf,
) -> Option<Arc<super::peers::PeerManager>> {
    if !cfg.peers.enabled || os != "macos" {
        return None;
    }
    let peered: Vec<super::peers::PeerProfile> = profiles
        .all()
        .iter()
        .filter(|p| cfg.peers.wants_profile(&p.id))
        .map(|p| super::peers::PeerProfile {
            id: p.id.clone(),
            sessions_dir: p.dir.join("sessions"),
        })
        .collect();
    if peered.is_empty() {
        tracing::info!("peers: no served profile is peered");
        return None;
    }
    Some(Arc::new(
        super::peers::PeerManager::new(peered, spawner, state_file).with_waker(&cfg.machine, waker),
    ))
}

/// Wakes sleeping sessions through their profile's Claude Code.
pub(crate) struct ProfileWaker(pub(crate) Arc<ProfileSet>);

#[async_trait::async_trait]
impl super::peers::Waker for ProfileWaker {
    async fn wake(
        &self,
        profile: &str,
        session_id: &str,
        unless_stopped: bool,
    ) -> anyhow::Result<Option<super::peers::Woken>> {
        match self.0.get(profile) {
            Some(p) if unless_stopped => p.cli.wake_unless_stopped(session_id).await,
            Some(p) => p.cli.wake_session(session_id).await,
            None => Ok(None),
        }
    }
}

/// The report's peers part: runs the version gate for every peered profile (with its Claude
/// Code version from `versions`), then exports the live sessions and the sleeping ones among
/// `rows` (the report's). None when no profile passes.
/// Both run `ps`, so off the async threads.
pub(crate) async fn peers_part(
    m: &Arc<super::peers::PeerManager>,
    versions: &HashMap<String, Option<String>>,
    rows: &[SessionInfo],
) -> Option<report::Peers> {
    let (m2, versions, rows) = (m.clone(), versions.clone(), rows.to_vec());
    let exported = tokio::task::spawn_blocking(move || m2.gate_and_export(&versions, &rows))
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("peers: export failed: {e}");
            None
        })?;
    Some(report::Peers {
        entries: exported,
        rev: m.applied_rev(),
    })
}

/// Posts the lines local sessions send to stand-ins to `/fleet/v1/peers/send`.
pub(crate) struct HttpRelay {
    link: Link,
    /// [`RELAY_ERROR_FILE`].
    error_file: PathBuf,
}

impl HttpRelay {
    pub(crate) fn new(link: Link, error_file: PathBuf) -> HttpRelay {
        HttpRelay { link, error_file }
    }

    async fn post(&self, req: &super::peers::SendRequest) -> Result<(), super::peers::RelayError> {
        use super::peers::RelayError;
        let body = serde_json::to_vec(req).map_err(|e| RelayError::Refused(e.to_string()))?;
        let resp = self
            .link
            .request(reqwest::Method::POST, "/fleet/v1/peers/send")
            .timeout(RELAY_TIMEOUT)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| {
                // One that couldn't connect, also in time, has sent nothing.
                if e.is_timeout() && !e.is_connect() {
                    RelayError::Timeout
                } else {
                    RelayError::Unreachable(e.without_url())
                }
            })?;
        let status = resp.status().as_u16();
        if status == 200 {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        let error = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned));
        let json_error = error.is_some();
        let why = error.unwrap_or_else(|| text.trim().to_owned());
        Err(match status {
            409 if why.contains("unknown sender") => RelayError::UnknownSender,
            // The server's `SendRefusal::UnknownTarget` (any other 404 is not the route).
            404 if why.contains("target session is not running") => RelayError::UnknownTarget,
            504 => RelayError::Timeout,
            // The server down or restarting (a proxy's 502 has no JSON error).
            500 | 503 if why.is_empty() => {
                RelayError::Unreachable(format!("the server answered {status}"))
            }
            500 | 503 => RelayError::Unreachable(why),
            502 if !json_error => RelayError::Unreachable("the server answered 502".into()),
            // An older server's answer for a target that didn't come back within 20 s.
            502 if why.contains("session is not running") => RelayError::UnknownTarget,
            // An older server's answer for any delivery error: retrying it could deliver twice.
            _ if why.is_empty() => RelayError::Refused(format!("the server answered {status}")),
            _ => RelayError::Refused(why),
        })
    }
}

#[async_trait::async_trait]
impl super::peers::Relay for HttpRelay {
    async fn send(&self, req: super::peers::SendRequest) -> Result<(), super::peers::RelayError> {
        let r = self.post(&req).await;
        if r.is_ok() {
            // It works again: nothing for doctor to warn about.
            let _ = std::fs::remove_file(&self.error_file);
        }
        if let Err(e) = &r {
            let record =
                serde_json::json!({"at_ms": crate::util::now_ms(), "error": e.to_string()});
            if let Err(e) = crate::fsutil::atomic_write_relaxed(
                &self.error_file,
                record.to_string().as_bytes(),
                0o600,
            ) {
                tracing::debug!("peers: could not record the relay error: {e:#}");
            }
        }
        r
    }
}

/// A relay failure older than this says nothing about now, even when no message went out since.
const RELAY_ERROR_FOR: Duration = Duration::from_secs(3600);

/// The relay failure recorded in `file` ([`RELAY_ERROR_FILE`]), with its age, when it is recent and no
/// message got through since.
pub(crate) fn last_relay_error(file: &Path) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let error = v.get("error")?.as_str()?;
    let ago = v
        .get("at_ms")
        .and_then(serde_json::Value::as_u64)
        .map(|at| Duration::from_millis(crate::util::now_ms().saturating_sub(at)))?;
    (ago < RELAY_ERROR_FOR).then(|| format!("{error} ({} ago)", crate::util::human_duration(ago)))
}

/// Drives the stand-ins: re-applies the snapshot every [`PEERS_TICK`] and relays each line a
/// stand-in takes in, each in its own task (a relay can take minutes). Never returns.
async fn peers_loop(m: Arc<super::peers::PeerManager>, relay: Arc<HttpRelay>) {
    let ticks = async {
        loop {
            tokio::time::sleep(PEERS_TICK).await;
            m.tick(tokio::time::Instant::now()).await;
        }
    };
    let events = async {
        while let Some((key, ev)) = m.next_event().await {
            let crate::fleet::peers::standin::FromChild::Inbound { line } = ev else {
                continue;
            };
            let (m, relay) = (m.clone(), relay.clone());
            tokio::spawn(async move {
                let _turn = RELAYS.acquire().await;
                let outcome = m.on_inbound(&key, &line, relay.as_ref()).await;
                tracing::debug!(
                    "peers: inbound line for a session on {}: {outcome:?}",
                    key.1
                );
            });
        }
        // The manager lives as long as the agent: its event queue never closes.
        std::future::pending::<()>().await;
    };
    tokio::join!(ticks, events);
}

/// A `Peers` or `PeerDeliver` command: never through the ledger, never an owner action.
async fn peer_command(
    cfg: &AgentConfig,
    peers: Option<&Arc<super::peers::PeerManager>>,
    command: &Command,
) -> anyhow::Result<CommandResult> {
    let Some(m) = peers else {
        bail!("peers are off on this machine");
    };
    match command {
        Command::Peers { rev, peers } => {
            m.apply(rev, peers, tokio::time::Instant::now()).await?;
        }
        Command::PeerDeliver { .. } => {
            if !cfg.peers.inbound {
                bail!("this machine does not take messages from other machines' sessions");
            }
            let args = super::peers::PeerDeliverArgs::from_command(command)
                .context("not a peer message")?;
            m.deliver(&args).await?;
        }
        _ => bail!("not a peer command"),
    }
    Ok(CommandResult {
        ok: true,
        ..Default::default()
    })
}

/// Why the agent stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It was told to.
    Shutdown,
    /// To start again under the machine's new name ([`super::rename`]).
    Renamed,
}

/// Run until `shutdown` completes, or the agent has to start again.
pub async fn run(
    cfg: AgentConfig,
    cli: ClaudeCli,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<Ended> {
    run_launched(cfg, cli, None, shutdown).await
}

/// [`run`], started by the launcher when `launched`.
pub async fn run_launched(
    cfg: AgentConfig,
    cli: ClaudeCli,
    launched: Option<Arc<super::launched::Launched>>,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<Ended> {
    let updates = Arc::new(super::update::Shared::launched_by(launched));
    // An update waits for the SSH connections in use.
    let relay_listening = super::inference::Listening::starting();
    let mut link = Link::new(&cfg)?.with_shells(updates.shells().clone());
    if cfg.inference.relay {
        link = link.with_relay(cfg.inference.relay_url(), relay_listening.clone());
    }
    let link = Arc::new(link);
    let home = crate::config::home_dir().unwrap_or_default();
    let profiles = Arc::new(ProfileSet::new(&cfg, &cli, &home)?);
    // Before anything starts Claude Code's service, which clears what its files say of the sessions
    // that ran before the machine went down.
    let resumer = {
        let (dir, name, on) = (state_dir(&cfg), cfg.machine.clone(), cfg.resume.enabled);
        let (profiles, timing) = (profiles.clone(), super::resume::Timing::default());
        tokio::task::spawn_blocking(move || {
            super::resume::Resumer::start(&dir, &name, on, &profiles, timing)
        })
        .await?
    };
    // Refuse to mix profiles up: each must list from its own folder.
    profiles.verify().await?;
    // The agent's fleet dir is `<pooltime home>/fleet`.
    let pooltime_home = state_dir(&cfg)
        .parent()
        .map_or_else(|| crate::config::Paths::resolve().home, Path::to_path_buf);
    let endpoints = super::profiles::pool_endpoints(&cfg, &pooltime_home);
    // The inference relay: Claude Code's inference to the fleet's pool goes over the server's
    // TLS. Without it (off, or its port taken) profiles keep the pool's own URL; a taken port is
    // tried again, and profiles move to the relay once it listens.
    // An update lets the answers it relays finish before the agent restarts.
    let relay = start_relay(&cfg, updates.relayed().clone()).await;
    match &relay {
        Some((_, Some(_))) => relay_listening.set(true),
        // Its port may be held a moment longer by the agent this one replaces.
        Some((_, None)) => {}
        None => relay_listening.set(false),
    }
    // Applied by the report loop (with what the server says) and by the relay's task (when it
    // starts or stops listening: profiles follow at once, server reachable or not).
    let relay_switch = Arc::new(std::sync::Mutex::new(
        super::inference::Switch::new(
            &cfg,
            profiles.all().iter().map(|p| p.dir.clone()).collect(),
            Some(&pooltime_home),
            false,
        )
        .following(relay_listening.clone()),
    ));
    let repoint_again = Arc::new(Notify::new());
    let repoint_task = keep_tools_pointed(
        repoint_again.clone(),
        relay_listening.clone(),
        Arc::new(repointer(&cfg, &profiles, &home, Busy::LATER)),
    );
    let relay_task = run_relay(
        relay,
        cfg.inference.port,
        relay_listening.clone(),
        {
            let s = relay_switch.clone();
            let again = repoint_again.clone();
            move || {
                apply_relay(&s, None);
                again.notify_one();
            }
        },
        RELAY_START_GRACE,
        RELAY_REBIND,
    );
    let resend = Arc::new(Notify::new());
    let tracker = new_tracker(&state_dir(&cfg));
    let refs = Arc::new(ClientRefs::default());
    let ports = Arc::new(PortWatch::default());
    let ledger = Arc::new(Ledger::new(&state_dir(&cfg)));
    ledger.prune(super::ledger::KEEP, SystemTime::now());
    for dir in &cfg.share_hidden {
        if let Err(e) = super::files::shareable_hidden(dir, &home) {
            tracing::warn!("share_hidden: ignoring {}: {e}", dir.display());
        }
    }
    {
        // An older pooltime knows nothing of the inference relay: before the agent restarts onto
        // one (a fleet pinned to an older version), profiles go back to the pool's own URL, and the
        // sessions' tools to the server's.
        // Nobody does it later, so it waits, and writes in any case.
        let repoint = repointer(&cfg, &profiles, &home, Busy::WRITE);
        let (cfg, dirs, home) = (
            cfg.clone(),
            profiles
                .all()
                .iter()
                .map(|p| p.dir.clone())
                .collect::<Vec<_>>(),
            pooltime_home.clone(),
        );
        updates.on_downgrade(move || {
            super::inference::Switch::new(&cfg, dirs.clone(), Some(&home), false)
                .waiting()
                .apply(None);
            repoint(false);
        });
    }
    let peers = match super::peers::ProcessSpawner::new() {
        Ok(spawner) => peer_manager(
            &cfg,
            &profiles,
            std::env::consts::OS,
            Arc::new(spawner),
            Arc::new(ProfileWaker(profiles.clone())),
            state_dir(&cfg).join("peers.json"),
        ),
        Err(e) => {
            tracing::warn!("peers off: {e:#}");
            None
        }
    };
    if let Some(m) = &peers {
        // Before anything spawns (and before the first report): last run's stand-ins go.
        match m.cleanup_on_start().await {
            Ok(n) if n > 0 => tracing::info!("peers: removed {n} stand-in entries left over"),
            Ok(_) => {}
            Err(e) => tracing::warn!("peers: start-up cleanup failed: {e:#}"),
        }
        let m2 = m.clone();
        profiles.hide_pids(Arc::new(move || m2.standin_pids()));
    }
    let peers_task = async {
        match &peers {
            Some(m) => {
                let relay = HttpRelay::new((*link).clone(), state_dir(&cfg).join(RELAY_ERROR_FILE));
                peers_loop(m.clone(), Arc::new(relay)).await
            }
            None => std::future::pending().await,
        }
    };
    // Before anything runs: an unfinished move marks its session and holds updates again.
    let moves = Arc::new(super::moves::Moves::load(&state_dir(&cfg), updates.clone()));
    let mut move_ctx = move_ctx(&cfg, &profiles, &link, &moves, &resend, &home);
    move_ctx.peers = peers.clone();
    // A move's files go with rsync over fleet SSH when the server asks and this machine can.
    move_ctx.ship = super::moves::ship::Ship::for_agent(&cfg, &pooltime_home).map(Arc::new);
    let move_ctx = Arc::new(move_ctx);
    // Carried on where they were (an agent restarted mid-move); reported with the first report.
    super::moves::resume(&move_ctx);
    let hooks = super::dialogs::Serves {
        dialogs: cfg.dialogs.answers,
        prompts: cfg.prompts.answers.then(|| prompts_listed(&link)),
    };
    let (count, counted) = tokio::sync::mpsc::channel(PROMPT_COUNTS);
    profiles.prompts().count_to(count);
    tracing::info!(machine = %cfg.machine, server = %cfg.server, "agent running");
    let mut ended = Ended::Shutdown;
    let state = state_dir(&cfg);
    tokio::select! {
        _ = shutdown => {}
        _ = super::rename::taken_over(&cfg, &updates, &state) => ended = Ended::Renamed,
        _ = report_loop(&cfg, &profiles, &endpoints, &link, &resend, &tracker, &refs, &ports, &updates, &moves, peers.as_ref(), Some(relay_switch.clone()), &resumer) => {}
        () = resumer.drive(&profiles) => {}
        _ = relay_task => {}
        () = repoint_task => {}
        () = count_prompts(&link, counted) => {}
        () = profiles.words().run(&link, &state) => {}
        // By the server's name: where it can be reached directly.
        () = link.http.follow(&cfg.server, &cfg.token) => {}
        _ = old_pins_loop(&profiles, &home, &pooltime_home) => {}
        _ = command_loop(&cfg, &profiles, &link, &resend, &refs, &ledger, &ports, &updates, &move_ctx, peers.as_ref()) => {}
        _ = peers_task => {}
        _ = super::dialogs::listen(profiles.clone(), state_dir(&cfg), hooks, resend.clone()) => {}
        _ = resource_loop(&cfg, &profiles, &tracker, &updates, &moves) => {}
        // Writes only ever go to the default profile.
        _ = share_loop(&cfg, &profiles, Some(&link), &tracker, peers.as_ref()) => {}
        _ = super::update::keep_command(state_dir(&cfg)) => {}
        _ = crate::fleet::launcher::adopt::watch(updates.clone(), cfg.auto_update, pooltime_home.clone()) => {}
        _ = super::update::update_loop(
            cfg.auto_update,
            updates.clone(),
            state_dir(&cfg),
            profiles.default().cli.clone(),
            profiles.default().dir.clone(),
        ) => {}
    }
    tracing::info!("agent stopped");
    Ok(ended)
}

/// How often the profiles are looked at for pins an earlier pooltime wrote.
const OLD_PINS_EVERY: Duration = Duration::from_secs(10 * 60);

/// [`drop_old_pins`] at start and every [`OLD_PINS_EVERY`]: settings sharing can bring the pins
/// back from a machine still on an older pooltime. Never ends.
async fn old_pins_loop(profiles: &ProfileSet, home: &Path, pooltime_home: &Path) {
    let paths = crate::config::Paths::under(pooltime_home);
    loop {
        drop_old_pins(profiles.all().iter().map(|p| p.dir.as_path()), home, &paths);
        tokio::time::sleep(OLD_PINS_EVERY).await;
    }
}

/// Remove the Sonnet and Haiku pins an earlier pooltime wrote into the profiles when they were
/// connected. No pool daemon keeps these profiles in sync, so their pins would name an old model
/// forever.
fn drop_old_pins<'a>(
    dirs: impl Iterator<Item = &'a Path>,
    home: &Path,
    paths: &crate::config::Paths,
) {
    for dir in dirs {
        let p = crate::claude_code::Profile::from_dir(dir, home);
        match crate::claude_code::drop_old_pins(&p, paths) {
            Ok(crate::fsutil::WriteOutcome::Written) => tracing::info!(
                profile = %p.id,
                "removed an earlier pooltime's model pins: Claude Code picks the current models"
            ),
            Ok(crate::fsutil::WriteOutcome::Unchanged) => {}
            Ok(crate::fsutil::WriteOutcome::GaveUp) => tracing::warn!(
                profile = %p.id,
                "old model pins not removed: settings.json kept changing (tried again later)"
            ),
            Err(e) => tracing::warn!(profile = %p.id, "old model pins not removed: {e:#}"),
        }
    }
}

/// How often a relay whose port was taken (or whose listener failed) tries to listen again.
const RELAY_REBIND: Duration = Duration::from_secs(30);
/// How long a starting relay whose port is taken keeps trying before profiles go back to the
/// pool's own URL: the agent it replaces (a restart, an update) may hold the port that long.
const RELAY_START_GRACE: Duration = Duration::from_secs(10);
/// How often a starting relay tries its port during [`RELAY_START_GRACE`].
const RELAY_START_RETRY: Duration = Duration::from_millis(250);

/// Points the default profile's tool entries at the relay (`true`) or at the server itself, at
/// once and without asking the server. Blocking; whether it worked.
fn repointer(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    home: &Path,
    busy: Busy,
) -> impl Fn(bool) -> bool + Send + Sync {
    let default = profiles.default();
    let claude_json = crate::claude_code::Profile::from_dir(&default.dir, home).claude_json;
    let settings = default.dir.join("settings.json");
    let (profile, state_dir) = (default.id.clone(), state_dir(cfg));
    let (server, relay) = (cfg.server.clone(), cfg.inference.relay_url());
    move |to_relay| {
        let place = super::mcp::Place {
            claude_json: &claude_json,
            settings: &settings,
            state_dir: &state_dir,
            profile: &profile,
            keep_denied: &[],
            busy,
        };
        let (from, to) = match to_relay {
            true => (&server, &relay),
            false => (&relay, &server),
        };
        if let Err(e) = super::mcp::repoint(&place, from, to) {
            tracing::warn!("mcp: the sessions' tools were not pointed at {to}: {e:#}");
            return false;
        }
        true
    }
}

/// How often the tools' addresses are tried again, and how long after: past the age at which a lock
/// that a killed Claude Code left on the file counts as left behind.
const REPOINT_TRIES: u32 = 5;
const REPOINT_AGAIN: Duration = Duration::from_secs(4);

/// Runs `repoint` with whether the relay listens now, each time `again` says that this changed: one
/// at a time, on a blocking thread, while the relay serves. Never ends.
async fn keep_tools_pointed(
    again: Arc<Notify>,
    listening: super::inference::Listening,
    repoint: Arc<impl Fn(bool) -> bool + Send + Sync + 'static>,
) {
    loop {
        again.notified().await;
        for _ in 0..REPOINT_TRIES {
            let (l, r) = (listening.clone(), repoint.clone());
            let done = tokio::task::spawn_blocking(move || r(l.get() == Some(true))).await;
            if done.unwrap_or(true) {
                break;
            }
            tokio::time::sleep(REPOINT_AGAIN).await;
        }
    }
}

/// Apply what the server said (`None`: as last heard) to the relay's profiles.
fn apply_relay(
    switch: &std::sync::Mutex<super::inference::Switch>,
    heard: Option<super::inference::Heard>,
) -> Vec<PathBuf> {
    switch
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .apply(heard)
}

/// Serve the relay, listening again whenever it can't (its port taken by another program, a
/// failed listener): `listening` says when it does, and `changed` runs after each change so
/// profiles follow at once. A relay that couldn't listen at start keeps trying for `grace`
/// before it counts as not listening. Never ends.
async fn run_relay(
    relay: Option<(super::inference::Relay, Option<tokio::net::TcpListener>)>,
    port: u16,
    listening: super::inference::Listening,
    changed: impl Fn(),
    grace: Duration,
    rebind: Duration,
) {
    let Some((relay, mut listener)) = relay else {
        return std::future::pending().await;
    };
    if listener.is_none() {
        let until = Instant::now() + grace;
        let mut last_err = None;
        while listener.is_none() && Instant::now() < until {
            tokio::time::sleep(RELAY_START_RETRY.min(grace)).await;
            match super::inference::bind(port).await {
                Ok(l) => listener = Some(l),
                Err(e) => last_err = Some(e),
            }
        }
        if listener.is_none() {
            tracing::warn!(
                port,
                "inference relay not listening: cannot listen on 127.0.0.1:{port} ({}); \
                 profiles keep the pool's own URL until it can (or set another [inference] port \
                 in agent.toml)",
                last_err.map_or_else(|| "no attempt in time".to_owned(), |e| e.to_string())
            );
            listening.set(false);
            changed();
        }
    }
    let mut warned = listener.is_none();
    loop {
        let l = match listener.take() {
            Some(l) => l,
            None => {
                tokio::time::sleep(rebind).await;
                match super::inference::bind(port).await {
                    Ok(l) => {
                        tracing::info!(port, "inference relay listening on 127.0.0.1 now");
                        l
                    }
                    Err(e) => {
                        if !warned {
                            tracing::warn!(port, "inference relay: still cannot listen ({e})");
                            warned = true;
                        }
                        continue;
                    }
                }
            }
        };
        listening.set(true);
        changed();
        let r = relay.clone().serve(l).await;
        listening.set(false);
        changed();
        tracing::error!(
            "inference relay stopped listening ({}); trying again",
            r.err()
                .map_or_else(|| "closed".to_owned(), |e| e.to_string())
        );
        warned = false;
    }
}

/// The inference relay when `[inference] relay` is on, with its listener when it could listen
/// (logged when not: [`run_relay`] tries again).
async fn start_relay(
    cfg: &AgentConfig,
    in_flight: crate::fleet::server::InFlight,
) -> Option<(super::inference::Relay, Option<tokio::net::TcpListener>)> {
    if !cfg.inference.relay {
        return None;
    }
    let relay = match super::inference::Relay::new(cfg, in_flight) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("inference relay off: {e:#}");
            return None;
        }
    };
    match super::inference::bind(cfg.inference.port).await {
        Ok(l) => {
            tracing::info!(
                port = cfg.inference.port,
                "inference relay listening on 127.0.0.1"
            );
            Some((relay, Some(l)))
        }
        Err(e) => {
            tracing::info!(
                port = cfg.inference.port,
                "inference relay: cannot listen on 127.0.0.1 yet ({e}); trying again"
            );
            Some((relay, None))
        }
    }
}

/// What the move drivers need: the profiles (the default first), the repos and the server.
fn move_ctx(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    link: &Link,
    moves: &Arc<super::moves::Moves>,
    resend: &Arc<Notify>,
    home: &Path,
) -> super::moves::MoveCtx {
    let default = profiles.default();
    let mut list: Vec<&super::profiles::ProfileCli> = vec![default];
    list.extend(profiles.all().iter().filter(|p| p.id != default.id));
    let repos_cfg = cfg.clone();
    let mut ctx = super::moves::MoveCtx::new(
        moves.clone(),
        link.clone(),
        cfg.machine.clone(),
        state_dir(cfg),
        home.to_path_buf(),
        cfg.clone_root(),
        Box::new(move || repos_cfg.all_repos()),
        list.into_iter()
            .map(|p| super::moves::MoveProfile {
                id: p.id.clone(),
                dir: p.dir.clone(),
                cli: p.cli.clone(),
            })
            .collect(),
        resend.clone(),
    )
    .with_login_from(cfg.loaded_from.0.clone())
    .with_prompts(profiles.prompts().clone());
    // As `pooltime agent share` last set it: it takes effect without a restart.
    let (dir, share) = (state_dir(cfg), cfg.share.clone());
    ctx.memory_syncs = Arc::new(move || {
        let now = AgentConfig::load(&dir).map_or_else(|_| share.clone(), |c| c.share);
        now.server || now.enabled()
    });
    ctx
}

/// Every session id on this machine and the folder it works in, terminal sessions too: those
/// aren't reported, but they are there.
fn working_folders<'a>(
    reported: &'a [SessionInfo],
    everyone: &'a [Listed],
) -> HashMap<&'a str, &'a str> {
    let mut out: HashMap<&str, &str> = everyone
        .iter()
        .map(|l| (l.id.as_str(), l.cwd.as_str()))
        .collect();
    for s in reported {
        for id in std::iter::once(&s.session_id).chain(&s.other_ids) {
            out.insert(id, &s.cwd);
        }
    }
    out
}

/// The same sessions, and when each finished. One in a terminal has not: someone sits there.
fn finished(
    reported: &[SessionInfo],
    everyone: &[Listed],
) -> HashMap<String, processes::SessionNow> {
    let mut out: HashMap<String, processes::SessionNow> = everyone
        .iter()
        .map(|l| (l.id.clone(), Default::default()))
        .collect();
    for s in reported {
        let now = processes::SessionNow {
            done_at_ms: s.finished_at.filter(|_| s.finished()),
            pinned: s.pinned,
        };
        for id in std::iter::once(&s.session_id).chain(&s.other_ids) {
            out.insert(id.clone(), now.clone());
        }
    }
    out
}

/// The sessions running here by their Claude Code process.
fn running(reported: &[SessionInfo], default: &str) -> HashMap<u32, super::stuck::Running> {
    use crate::fleet::proto::{SessionState, SessionStatus};
    reported
        .iter()
        .filter(|s| s.moving.is_none())
        .filter_map(|s| {
            let r = super::stuck::Running {
                session: s.session_id.clone(),
                profile: s.profile.clone().unwrap_or_else(|| default.to_owned()),
                asks: s.state == SessionState::Blocked
                    || s.needs.is_some()
                    || s.status == Some(SessionStatus::Waiting),
            };
            Some((s.pid?, r))
        })
        .collect()
}

/// The sessions that aren't over ([`processes::SessionNow::over`]), under every id they are known
/// by, terminal ones among them: id and working folder.
fn going_on<'a>(
    folders: &HashMap<&'a str, &'a str>,
    ends: &HashMap<String, processes::SessionNow>,
    now_ms: u64,
) -> Vec<(&'a str, &'a str)> {
    folders
        .iter()
        .filter(|(id, _)| ends.get(**id).is_none_or(|s| !s.over(now_ms)))
        .map(|(id, cwd)| (*id, *cwd))
        .collect()
}

/// What watches over sessions' processes, kept between looks.
struct Overseer {
    eyes: super::usage::Eyes,
    reaper: processes::Reaper,
    stuck: super::stuck::Watch,
}

impl Overseer {
    /// Stops what sessions left running, or in report mode only logs it.
    fn clean(
        &mut self,
        procs: &[super::usage::Proc],
        sessions: &processes::Sessions,
        report_only: bool,
        log: &std::path::Path,
        now: Instant,
        now_ms: u64,
    ) {
        use super::cleanup::log::{Log, PassSummary};
        let stdin = super::usage::stdin_id;
        let plan = self.reaper.plan(procs, sessions, stdin, now, now_ms);
        let again = || self.eyes.look();
        let kill = processes::terminate;
        let shut_down = super::usage::simulators::shut_down;
        let mut done =
            processes::carry_out(&plan.stops, report_only, again, kill, shut_down, now_ms);
        let failed = |s: &processes::Stop| {
            let target = s.target();
            done.iter()
                .any(|d| d.action == super::cleanup::log::Action::Failed && d.target == target)
        };
        for s in &plan.stops {
            match s.device.is_some() && failed(s) {
                true => self.reaper.failed(s, now),
                false => self.reaper.done(s),
            }
        }
        for d in &done {
            tracing::info!(target = %d.target, action = ?d.action, why = %d.why.join(", "), "process cleanup");
        }
        // A pass a minute would push the others out of the log: only one that did something.
        if done.is_empty() {
            return;
        }
        done.extend(processes::spared(&plan, now_ms));
        let summary = PassSummary::of(now_ms, false, Some(processes::ID), &done);
        if let Err(e) = Log::append(log, &done, summary, now_ms) {
            tracing::warn!("cleanup log {}: {e}", log.display());
        }
    }
}

/// What one look over the processes goes by.
struct Look {
    sessions: processes::Sessions,
    running: HashMap<u32, super::stuck::Running>,
    on_machine: super::usage::Here,
    simulators: Arc<Mutex<super::usage::simulators::Simulators>>,
    mode: super::config::CleanupMode,
    log: PathBuf,
    /// Tells sessions of stuck commands; `None` when that is off.
    peers: Option<Arc<super::peers::PeerManager>>,
    machine: String,
}

/// Looks over this user's processes once: stops what sessions left ([`processes`]) and tells
/// sessions of commands that seem stuck ([`super::stuck`]). A look still under way isn't joined
/// by another, and neither is one still sending (`sending`): it only cleans.
async fn look_over(
    overseer: Arc<Mutex<Overseer>>,
    sending: Arc<tokio::sync::Mutex<()>>,
    look: Look,
) {
    use super::config::CleanupMode;
    use super::peers::TellError;
    let turn = sending.try_lock();
    let tells = turn.is_ok() && look.peers.is_some();
    let o = overseer.clone();
    let (mode, log) = (look.mode, look.log);
    let (mut sessions, running) = (look.sessions, look.running);
    let (here, simulators) = (look.on_machine, look.simulators);
    let pass = move || {
        let mut o = match o.try_lock() {
            Ok(o) => o,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Vec::new(),
        };
        let (now, now_ms) = (Instant::now(), crate::util::now_ms());
        let procs = o.eyes.look();
        if mode != CleanupMode::Off {
            // From this very look: one may have been booted again, or found a user, just now.
            {
                let mut s = lock_any(&simulators);
                s.note(&procs, &here.claudes, &here.folders);
                sessions.simulators = s.users().clone();
            }
            let report_only = mode == CleanupMode::Report;
            o.clean(&procs, &sessions, report_only, &log, now, now_ms);
        }
        // Followed even when nothing can be told now, so the time counts.
        let found = o.stuck.look(&procs, &running, now, now_ms);
        match tells {
            true => found,
            false => Vec::new(),
        }
    };
    let stuck = match tokio::task::spawn_blocking(pass).await {
        Ok(stuck) => stuck,
        Err(e) => {
            tracing::warn!("looking over processes failed: {e}");
            return;
        }
    };
    let Some(peers) = look.peers.filter(|_| !stuck.is_empty()) else {
        return;
    };
    let listening: HashSet<u32> = crate::fleet::tunnel::discover::listeners()
        .await
        .into_iter()
        .map(|l| l.pid)
        .collect();
    // None at all is a scan that failed: which commands are servers isn't known then.
    if listening.is_empty() {
        return;
    }
    for s in stuck {
        if s.pids.iter().any(|p| listening.contains(p)) {
            lock_any(&overseer).stuck.serves(s.id, Instant::now());
            continue;
        }
        if !lock_any(&overseer).stuck.claim(s.id) {
            continue;
        }
        let text = s.text();
        let told = peers.tell(&s.profile, s.claude_pid, &look.machine, &text);
        match told.await {
            Ok(()) => {
                tracing::info!(session = %s.session, pid = s.id.0, "told of a stuck command")
            }
            Err(TellError::MayHaveArrived(e)) => {
                tracing::info!(session = %s.session, pid = s.id.0, "told of a stuck command: {e}")
            }
            Err(TellError::NotSent(e)) => {
                tracing::debug!(session = %s.session, "not told of a stuck command: {e}");
                lock_any(&overseer).stuck.not_sent(s.id, Instant::now());
            }
        }
    }
}

/// This machine's checkouts by name, as [`super::usage`] tells projects by.
fn usage_repos(cfg: &AgentConfig) -> Vec<(String, PathBuf)> {
    cfg.all_repos()
        .into_iter()
        .map(|(name, path)| (name, path.into()))
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn report_loop(
    cfg: &AgentConfig,
    profiles: &Arc<ProfileSet>,
    endpoints: &[String],
    link: &Link,
    resend: &Notify,
    tracker: &Mutex<Tracker>,
    refs: &ClientRefs,
    ports: &PortWatch,
    updates: &super::update::Shared,
    moves: &super::moves::Moves,
    peers: Option<&Arc<super::peers::PeerManager>>,
    relay_switch: Option<Arc<std::sync::Mutex<super::inference::Switch>>>,
    resumer: &Arc<super::resume::Resumer>,
) {
    let home = crate::config::home_dir().unwrap_or_default();
    let identity = Identity {
        host: hostname(&cfg.machine).await,
        user: std::env::var("USER").unwrap_or_default(),
    };
    let sampler = LoadSampler {
        custom_probe: cfg.custom_probe.clone(),
    };
    let mut owners = super::usage::Owners::default();
    let overseer = Arc::new(Mutex::new(Overseer {
        eyes: super::usage::Eyes::default(),
        reaper: processes::Reaper::default(),
        stuck: super::stuck::Watch::load(&state_dir(cfg)),
    }));
    let sending = Arc::new(tokio::sync::Mutex::new(()));
    let mut last_look = Instant::now();
    let usage = super::usage::Watch::start(usage_repos(cfg), &state_dir(cfg));
    let mut versions: HashMap<String, KnownVersion> = HashMap::new();
    // What an earlier agent kept of the removed Assistant.
    let _ = std::fs::remove_file(state_dir(cfg).join("assistant-status.json"));
    let mut painter = super::colors::Painter::new(&cfg.colors, &state_dir(cfg));
    let mut last: Option<Sent> = None;
    let mut backoff = Backoff::new();
    let mut failing = false;
    let wake = Arc::new(Notify::new());
    let shell_checks =
        super::shell_waits::Checker::load(&state_dir(cfg), read_guard(cfg, profiles), wake.clone());
    let mut watches = Vec::new();
    let mut session_watches = Vec::new();
    // A stand-in's sender the server didn't know yet: report now.
    let peers_want = peers.map_or_else(|| Arc::new(Notify::new()), |m| m.report_wanted());
    loop {
        let pass = Instant::now();
        // Every pass, the server reachable or not: profiles follow the relay's state (one that
        // can't listen gives back the profiles a run before left on it), and are looked at
        // again every minute. Cheap in between.
        if let Some(s) = &relay_switch {
            apply_relay(s, None);
        }
        start_watches(profiles, &wake, &mut watches);
        if let Some(m) = peers {
            start_session_watches(m, &wake, &mut session_watches);
        }
        // Each profile's own Claude Code (never run in a profile folder that isn't there: it
        // would make one).
        for p in profiles.all() {
            let stale = versions.get(&p.id).is_none_or(|v| Instant::now() >= v.due);
            if stale && p.dir.is_dir() {
                let said = claude_version(&p.cli).await;
                let now = KnownVersion::after(versions.remove(&p.id), said);
                versions.insert(p.id.clone(), now);
            }
        }
        let by_id: HashMap<String, Option<String>> = versions
            .iter()
            .map(|(id, v)| (id.clone(), v.version.clone()))
            .collect();
        let cc_version = by_id.get(&profiles.default().id).cloned().flatten();
        updates.set_cc_version(cc_version.clone());
        let mut listing = profiles.list().await;
        let listed = profiles.all().len() - listing.missing.len();
        // Default colours by project, each session in its own profile's folder.
        painter.apply(
            &mut listing.sessions,
            |id| id.and_then(|id| profiles.get(id)).map(|p| p.dir.clone()),
            crate::util::now_ms(),
        );
        // Nothing listed at all (every profile failed with nothing to fall back on): like a
        // failed listing before profiles, nothing is reported.
        let none = listed > 0 && listing.failed.len() == listed && listing.sessions.is_empty();
        let complete = listing.failed.is_empty();
        match (!none).then_some(listing.sessions) {
            Some(mut sessions) => {
                updates.listed(&sessions);
                {
                    let (r, p) = (resumer.clone(), profiles.clone());
                    let (all, failed) = (sessions.clone(), listing.failed.clone());
                    let _ = tokio::task::spawn_blocking(move || r.look(&p, &all, &failed)).await;
                }
                // Model changes asked for mid-turn, for the sessions whose turn has ended.
                for p in profiles.all() {
                    let default = profiles.default().id.as_str();
                    p.cli.apply_pending(
                        sessions
                            .iter()
                            .filter(|s| s.profile.as_deref().unwrap_or(default) == p.id),
                    );
                }
                // Sessions that can only read, and lost the flags for it.
                for p in profiles.all() {
                    let default = profiles.default().id.as_str();
                    let its = |s: &&SessionInfo| s.profile.as_deref().unwrap_or(default) == p.id;
                    if !listing.failed.contains(&p.id) {
                        p.cli.hold_pass(sessions.iter().filter(its));
                    }
                }
                // Sessions on an older Claude Code than their profile's: marked, and respawned
                // when asked for or idle.
                for p in profiles.all() {
                    let default = profiles.default().id.as_str();
                    p.cli.respawn_pass(
                        sessions
                            .iter_mut()
                            .filter(|s| s.profile.as_deref().unwrap_or(default) == p.id),
                        by_id.get(&p.id).cloned().flatten().as_deref(),
                        cfg.respawn.idle(),
                        // An old listing would misjudge a session just respawned.
                        !listing.failed.contains(&p.id),
                        || updates.command(),
                    );
                }
                refs.apply(&mut sessions);
                let default = profiles.default().id.as_str();
                profiles.dialogs().look(&sessions, &listing.failed, default);
                profiles.dialogs().mark(&mut sessions);
                profiles.prompts().mark(&mut sessions);
                shell_checks.look(profiles, &mut sessions, complete, crate::util::now_ms());
                if cfg.tunnel.enabled {
                    ports.fill(&mut sessions, &home).await;
                }
                let (resources, commands) = {
                    let mut t = lock(tracker);
                    let settle =
                        Duration::from_secs(cfg.cleanup.merged_settle_minutes.saturating_mul(60));
                    t.observe(&sessions, complete, SystemTime::now(), settle);
                    t.decorate(&mut sessions);
                    let r = t.resources(&sessions, &t.policy(&cfg.cleanup), SystemTime::now());
                    (r, t.profile_commands().clone())
                };
                let mut report = report::build(
                    cfg,
                    &identity,
                    cc_version.clone(),
                    Load::default(),
                    sessions,
                    resources,
                );
                let infos = profiles.infos(&by_id, &commands, endpoints);
                report::add_profiles(&mut report, profiles, infos);
                report.update = updates.status();
                report.restart = resumer.result(&report.sessions);
                report.ssh_open = u32::try_from(updates.shells().open_count()).ok();
                moves.sweep_kept(&cfg.machine);
                report::add_moves(&mut report, moves.progress(), moves.any_unfinished());
                let hooks = profiles.dialogs().listening();
                report::add_dialogs(&mut report, hooks && cfg.dialogs.answers);
                report::add_prompts(&mut report, hooks && cfg.prompts.answers);
                if let Some(m) = peers {
                    let part = peers_part(m, &by_id, &report.sessions).await;
                    report::add_peers(&mut report, &cfg.peers, part);
                }
                // The load never makes a report due on its own, so it is only sampled to send.
                if report::due(last.as_ref(), &report, Instant::now()) {
                    report.load = sampler.sample().await;
                    report.load.starts = usage.starts();
                    let mut used = usage.latest();
                    let everyone: Vec<Listed> =
                        profiles.all().iter().flat_map(|p| p.cli.listed()).collect();
                    let listed = working_folders(&report.sessions, &everyone);
                    let ends = finished(&report.sessions, &everyone);
                    let here = going_on(&listed, &ends, crate::util::now_ms());
                    let repos = usage_repos(cfg);
                    usage.set_repos(repos.clone());
                    let running = running(&report.sessions, &profiles.default().id);
                    let on_machine = super::usage::Here {
                        claudes: running
                            .iter()
                            .map(|(pid, r)| (*pid, r.session.clone()))
                            .collect(),
                        folders: listed
                            .iter()
                            .map(|(id, cwd)| ((*id).to_owned(), (*cwd).to_owned()))
                            .collect(),
                    };
                    usage.set_sessions(on_machine.clone());
                    // A profile that lists nothing at all proves none of its sessions gone, nor
                    // does a listing with a row that can't be told.
                    let dirs: Vec<PathBuf> = profiles
                        .all()
                        .iter()
                        .filter(|p| !p.cli.listed().is_empty())
                        .map(|p| p.dir.clone())
                        .collect();
                    let whole = complete
                        && listing.missing.is_empty()
                        && everyone.iter().all(|l| !l.id.is_empty());
                    let over = |id: &str| super::usage::abandoned(&dirs, id, &here);
                    owners.mark(&mut used, &listed, &repos, whole, over, Instant::now());
                    if whole && last_look.elapsed() >= processes::EVERY {
                        last_look = Instant::now();
                        let gone = owners
                            .missing_for(processes::GONE_FOR, Instant::now())
                            .filter(|id| over(id))
                            .map(str::to_owned)
                            .collect();
                        let mode = match cfg.cleanup.enabled {
                            true => cfg.cleanup.mode_of(processes::ID),
                            false => super::config::CleanupMode::Off,
                        };
                        let look = Look {
                            running,
                            sessions: processes::Sessions {
                                listed: ends,
                                gone,
                                simulators: HashMap::new(),
                                busy: here
                                    .iter()
                                    .map(|(_, cwd)| super::usage::simulators::checkout(cwd))
                                    .collect(),
                            },
                            on_machine,
                            simulators: usage.simulators(),
                            mode,
                            log: super::cleanup::log::Log::path(&state_dir(cfg)),
                            peers: peers.filter(|_| cfg.peers.stuck_notices).cloned(),
                            machine: cfg.machine.clone(),
                        };
                        tokio::spawn(look_over(overseer.clone(), sending.clone(), look));
                    }
                    report.load.usage = Some(used);
                    let answer = post_report(link, &report).await;
                    updates.reported(answer.as_ref().map(|_| ()));
                    match answer {
                        Ok((update, relays, automated, times, name, words)) => {
                            if let Some(words) = words {
                                profiles.words().want(words, &report.sessions, profiles);
                            }
                            if let Some(times) = times {
                                take_times(tracker, &state_dir(cfg), times);
                            }
                            if let Some(name) = name {
                                updates.name_heard(name);
                            }
                            if let Some(ids) = automated {
                                shell_checks.automated(ids);
                            }
                            updates.answer(update);
                            if let Some(s) = &relay_switch {
                                apply_relay(s, relays);
                            }
                            if failing {
                                tracing::info!("server reachable again");
                            }
                            failing = false;
                            resumer.reached();
                            backoff.reset();
                            last = Some(Sent::new(report, Instant::now()));
                        }
                        Err(e) => {
                            if !failing {
                                tracing::warn!("report failed: {e:#}");
                            }
                            failing = true;
                            last = None;
                            backoff.wait_after(&e).await;
                            continue;
                        }
                    }
                }
            }
            None => tracing::warn!("claude agents failed in every profile"),
        }
        tokio::select! {
            _ = tokio::time::sleep(cfg.report_every) => {}
            _ = resend.notified() => last = None,
            _ = peers_want.notified() => last = None,
            _ = wake.notified() => {
                // One save is often several file events; take them as one change, and a busy
                // session saving all the time costs at most a few listings a second.
                let gap = WAKE_GAP.saturating_sub(pass.elapsed());
                tokio::time::sleep(WAKE_SETTLE.max(gap)).await;
            }
        }
    }
}

/// Use the cleanup times the server sets for this machine, and keep them for when it is away.
fn take_times(tracker: &Mutex<Tracker>, dir: &Path, times: crate::fleet::proto::CleanupTimes) {
    let other = lock(tracker).set_times(times);
    if other {
        match times.is_empty() {
            true => tracing::info!("cleanup times: this machine's own"),
            false => tracing::info!("cleanup times set by the fleet server: {times}"),
        }
    }
    // Compared with the file, so one that couldn't be written is tried again.
    if cleanup::times::load(dir) != times {
        match cleanup::times::save(dir, &times) {
            Err(e) if other => tracing::warn!("cleanup times: {e:#}"),
            Err(e) => tracing::debug!("cleanup times: {e:#}"),
            Ok(()) => {}
        }
    }
}

/// A tracker with the cleanup times the fleet server last set.
fn new_tracker(state_dir: &Path) -> Mutex<Tracker> {
    let mut t = Tracker::default();
    t.set_times(cleanup::times::load(state_dir));
    Mutex::new(t)
}

/// Asks the server which prompts of this machine it lists for the owner's views.
fn prompts_listed(link: &Link) -> super::prompts::Reach {
    let link = link.clone();
    Arc::new(move || {
        let link = link.clone();
        Box::pin(async move {
            let path = "/fleet/v1/prompts";
            let asked = link.send(reqwest::Method::GET, path, None::<&()>, PROMPTS_TIMEOUT);
            let said = asked.await.ok()?.bytes().await.ok()?;
            let listed: crate::fleet::proto::PromptsListed = serde_json::from_slice(&said).ok()?;
            Some(listed.ids)
        })
    })
}

/// Has the server count the permission prompts that come up here, one after the other. What it
/// doesn't take in time is left out: a count that is a little low does no harm, one twice might.
async fn count_prompts(link: &Link, mut from: tokio::sync::mpsc::Receiver<PromptCounted>) {
    while let Some(c) = from.recv().await {
        for _ in 0..PROMPT_COUNT_TRIES {
            let path = "/fleet/v1/prompts/counted";
            let sent = link.send(reqwest::Method::POST, path, Some(&c), PROMPTS_TIMEOUT);
            let Err(e) = sent.await else { break };
            // Only where it can't have it already: no connection, or it said to come back.
            let unheard = crate::fleet::route::transport(&e).any(|e| e.is_connect())
                || retry::refused(&e).is_some_and(|r| [429, 503].contains(&r.status.as_u16()));
            if !unheard {
                break;
            }
            tokio::time::sleep(PROMPT_COUNT_RETRY).await;
        }
    }
    std::future::pending().await
}

/// What a file read may open, for reads in one profile.
struct FileScope {
    roots: Vec<PathBuf>,
    /// The folders of the profile's running sessions (their git work trees become roots).
    folders: Vec<String>,
    /// The read's session's own folders.
    session_folders: Vec<String>,
    /// Never opened through a session's reference: pooltime's home, the agent's folder, and
    /// every profile's settings folder.
    protected: Vec<PathBuf>,
    /// The read's session's transcript, from its own profile only.
    transcript: Option<PathBuf>,
    /// The profile's folder and the read's session's job there, whose board names files too.
    job: Option<(PathBuf, String)>,
}

/// The [`FileScope`] of a read in profile `p` (the session's, or the default one for a read
/// naming no session): the configured roots plus the job folders and running sessions of `p`
/// alone, never of another profile.
async fn file_scope(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    p: &super::profiles::ProfileCli,
    session_id: Option<&str>,
) -> FileScope {
    let mut roots = super::files::roots(cfg);
    let mut folders: Vec<String> = Vec::new();
    let mut session_folders: Vec<String> = Vec::new();
    let mut job = None;
    let mut protected = vec![crate::config::Paths::resolve().home, state_dir(cfg)];
    protected.extend(profiles.all().iter().map(|p| p.dir.clone()));
    // Plus the job folders of the profile's sessions now, and the git work trees of those still
    // running (`--all` also lists finished ones; a finished session's folder is still readable
    // when it is in a configured repo).
    match sessions_for_files(&p.cli).await {
        Ok(sessions) => {
            roots.extend(super::files::job_roots(
                &p.dir,
                sessions.iter().map(|s| s.job_id.as_str()),
            ));
            if let Some(sid) = session_id {
                session_folders = sessions
                    .iter()
                    .filter(|s| s.session_id == sid)
                    .flat_map(|s| [s.cwd.clone(), s.project_dir.clone()])
                    .collect();
                job = sessions
                    .iter()
                    .find(|s| s.session_id == sid)
                    .map(|s| (p.dir.clone(), s.job_id.clone()));
            }
            folders = running_folders(&sessions);
        }
        Err(e) => tracing::warn!(profile = %p.id, "claude agents failed: {e:#}"),
    }
    // An unknown session (or one without a transcript here) names nothing.
    let transcript = match session_id {
        Some(sid) => transcript_for_files(&p.cli, sid).await,
        None => None,
    };
    FileScope {
        roots,
        folders,
        session_folders,
        protected,
        transcript,
        job,
    }
}

/// Opens files as a view reading a session may, on a thread that may block.
struct Reader {
    scope: FileScope,
    with_session: bool,
    repos: Vec<PathBuf>,
    shared: Vec<PathBuf>,
    machine: String,
    /// Nobody asked ([`super::files::Lookup::quiet`]).
    quiet: bool,
}

type ReadLocated<'a> =
    &'a dyn Fn(&str, Option<super::files::Span>) -> Result<super::files::Located, String>;

impl Reader {
    fn new(cfg: &AgentConfig, scope: FileScope, with_session: bool) -> Reader {
        Reader {
            scope,
            with_session,
            repos: super::files::repo_roots(cfg),
            shared: super::files::share_hidden(cfg),
            machine: cfg.machine.clone(),
            quiet: false,
        }
    }

    fn with<T>(self, f: impl FnOnce(ReadLocated) -> T) -> T {
        let FileScope {
            mut roots,
            folders,
            session_folders,
            protected,
            transcript,
            job,
        } = self.scope;
        let home = crate::config::home_dir();
        roots.extend(super::files::session_roots(
            folders.iter().map(String::as_str),
            home.as_deref(),
            &self.repos,
            &self.shared,
            &protected,
            super::files::git_toplevel,
        ));
        let refs = self.with_session.then(|| {
            let refs = match &transcript {
                Some(t) => crate::fleet::claude::refs::SessionRefs::of(
                    t,
                    &session_folders,
                    home.as_deref(),
                ),
                None => crate::fleet::claude::refs::SessionRefs::none(),
            };
            // What the session's board names opens as what its transcript names.
            let board = job.map_or_else(Vec::new, |(dir, id)| {
                crate::fleet::claude::board::named(&dir, &id)
            });
            refs.naming(&board, home.as_deref())
        });
        let session = refs.as_ref().map(|refs| super::files::SessionFiles {
            refs,
            protected: &protected,
            shared: &self.shared,
            machine: &self.machine,
        });
        // A path in the session's folder that isn't there may be one the session wrote
        // elsewhere (see `files::read_located`).
        let lookup = super::files::Lookup {
            folders: &session_folders,
            transcript: transcript.as_deref(),
            quiet: self.quiet,
        };
        f(&|path, span| {
            super::files::read_located(
                &roots,
                path,
                session.as_ref(),
                self.with_session.then_some(&lookup),
                span,
            )
        })
    }
}

/// How long a peek waits to know whether what the session showed opens.
const SHOWN_WAIT: Duration = Duration::from_secs(5);

/// `shown` with why each doesn't open, by the rules a view opens it with; as it is when that
/// takes too long.
async fn checked(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    p: &super::profiles::ProfileCli,
    session_id: &str,
    shown: Vec<pooltime_plugin::Shown>,
) -> (Vec<pooltime_plugin::Shown>, bool) {
    let scope = file_scope(cfg, profiles, p, Some(session_id)).await;
    opens(cfg, scope, shown, SHOWN_WAIT).await
}

/// [`checked`] within `wait`, for what `scope` may open; and whether there was time to look.
async fn opens(
    cfg: &AgentConfig,
    mut scope: FileScope,
    shown: Vec<pooltime_plugin::Shown>,
    wait: Duration,
) -> (Vec<pooltime_plugin::Shown>, bool) {
    // Nobody asked for this: no folder is gone into that may make this machine ask someone.
    let home = crate::config::home_dir();
    let free = |d: &String| !crate::fleet::claude::shown::guarded(Path::new(d), home.as_deref());
    scope.folders.retain(free);
    scope.session_folders.retain(free);
    let free = |d: &PathBuf| !crate::fleet::claude::shown::guarded(d, home.as_deref());
    scope.roots.retain(free);
    let cwd = scope.session_folders.first().cloned().unwrap_or_default();
    let mut reader = Reader::new(cfg, scope, true);
    reader.repos.retain(free);
    reader.quiet = true;
    let mut found = shown.clone();
    let done = read_bounded(wait, move || {
        let home = crate::config::home_dir();
        reader.with(|read| {
            crate::fleet::claude::shown::check(&mut found, home.as_deref(), |path| {
                let one = super::files::Span { offset: 0, len: 1 };
                read(path, Some(one)).map(|_| ())
            });
        });
        if !cwd.is_empty() {
            let repo = crate::fleet::claude::prs::origin_cached(&cwd).unwrap_or_default();
            crate::fleet::claude::shown::else_on_github(&mut found, Path::new(&cwd), &repo);
        }
        found
    });
    match done.await {
        Some(found) => (found, true),
        None => (crate::fleet::claude::shown::not_looked_at(shown), false),
    }
}

/// One watcher per profile's `jobs/` folder, each waking `wake`; started for the profiles that
/// have none yet (their folder may appear later).
fn start_watches(
    profiles: &ProfileSet,
    wake: &Arc<Notify>,
    watches: &mut Vec<Option<notify::RecommendedWatcher>>,
) {
    watches.resize_with(profiles.all().len(), || None);
    for (p, w) in profiles.all().iter().zip(watches.iter_mut()) {
        if w.is_none() {
            *w = super::watch::start(&p.dir.join("jobs"), wake.clone());
        }
    }
}

/// One watcher per peered profile's `sessions/` folder (a rename or status change a peer
/// report shows), each waking `wake`; started for the folders that have none yet.
fn start_session_watches(
    m: &super::peers::PeerManager,
    wake: &Arc<Notify>,
    watches: &mut Vec<Option<notify::RecommendedWatcher>>,
) {
    watches.resize_with(m.profiles().len(), || None);
    for (p, w) in m.profiles().iter().zip(watches.iter_mut()) {
        if w.is_none() {
            *w = super::watch::start_sessions(&p.sessions_dir, wake.clone());
        }
    }
}

/// Keep the shared Claude Code files linked and in step, through a mounted folder or the fleet
/// server, and the fleet server's secrets in the settings. Never returns. Only the default
/// profile is ever linked, synced, given secrets or plugins; the others are only read, except
/// that one using the pool has its guard rules kept current (`guard_rules`). `link` is the
/// fleet server (`None` in tests that use the folder only).
async fn share_loop(
    cfg: &AgentConfig,
    profiles: &super::profiles::ProfileSet,
    link: Option<&Link>,
    tracker: &Mutex<Tracker>,
    peers: Option<&Arc<super::peers::PeerManager>>,
) {
    let default = profiles.default();
    let cli = &default.cli;
    // The fleet dir, where the pinned certificate lives (or would, under system trust).
    let state_dir = state_dir(cfg);
    let home = crate::config::home_dir().unwrap_or_default();
    let make = |share: super::share::ShareConfig| {
        super::share::Sharer::new(share, default.dir.clone(), cfg.machine.clone(), &state_dir)
            .map(|s| Arc::new(Mutex::new(s)))
    };
    let mut current = cfg.share.clone();
    let Some(mut sharer) = make(current.clone()) else {
        // Home paths are swapped for a marker in shared files; without a home there is nothing
        // to swap them for.
        tracing::warn!("share: HOME is not set; not sharing Claude Code files");
        return std::future::pending().await;
    };
    let profile = default.id.clone();
    // The profile's pooltime snapshot holds the status line the wrapper runs inside.
    let snapshot = state_dir.parent().and_then(|h| {
        crate::claude_code::snapshot::snapshot_path_for_id(
            &crate::config::Paths::under(h),
            &profile,
        )
    });
    let make_engine = |share: super::share::ShareConfig| {
        let ctx = super::sync::Ctx {
            profile: profile.clone(),
            config_dir: default.dir.clone(),
            claude_json: crate::claude_code::Profile::from_dir(&default.dir, &home).claude_json,
            home: home.clone(),
            machine: cfg.machine.clone(),
            cfg: share,
            pooltime_bin: super::sync::find_pooltime(&home),
            state_dir: state_dir.clone(),
            snapshot: snapshot.clone(),
        };
        super::sync::Engine::new(ctx).map(|e| Arc::new(Mutex::new(e)))
    };
    let mut engine = make_engine(current.clone());
    let mut secret_names = super::sync::written_secrets(&state_dir, &profile);
    let mut next_sync = Instant::now();
    let mut next_secrets = Instant::now();
    let mut next_broker = Instant::now();
    let mut broker_cfg = (cfg.mcp_broker.clone(), cfg.role);
    let mut broker_warned = false;
    // Which handed-over names keep their deny for a used-up sign-in Claude Code still holds.
    let mut deny_check = DenyCheck::default();
    let mut adopt_said: Vec<String> = Vec::new();
    // A running adopt pass (`[mcp_broker] adopt`), its own task: whatever it waits on (the
    // fleet server, a Keychain item) never holds up the rest of this loop.
    let mut adopt_task: Option<(tokio::task::JoinHandle<AdoptDone>, Instant)> = None;
    let mut next_adopt = Instant::now();
    // Passes that hit a Keychain failure come further and further apart.
    let mut adopt_backoff = AdoptBackoff::default();
    // A running credentials pass (`[credentials] adopt`), its own task, and what it last said.
    let mut cred_task: Option<tokio::task::JoinHandle<Vec<String>>> = None;
    let mut next_cred = Instant::now();
    let mut cred_said: Vec<String> = Vec::new();
    let mut adopt_slow_said = false;
    let mut adopted_seen = super::adopt::adopted(&state_dir, &profile);
    let claude_json = crate::claude_code::Profile::from_dir(&default.dir, &home).claude_json;
    let mut reported: Option<(usize, usize, bool)> = None;
    let mut sync_failing: Option<Instant> = None;
    let mut tried: std::collections::HashMap<String, Instant> = Default::default();
    let mut plugin_notes = PluginNotes::default();
    let mut next_peer_settings = Instant::now();
    let mut peer_settings_on: Option<bool> = None;
    let mut peer_settings_said: Option<String> = None;
    let mut next_fleet_mcp = Instant::now();
    let mut fleet_mcp_on: Option<bool> = None;
    let mut next_trust = Instant::now();
    let mut next_repo_lines = Instant::now();
    let mut next_login = Instant::now();
    let mut login_said: Option<super::secrets_login::Said> = None;
    let mut next_guard = Instant::now();
    let mut guard_said: HashMap<String, String> = HashMap::new();
    // The settings as last read: repos added since the agent started count at once.
    let mut fresh = cfg.clone();
    loop {
        // `pooltime agent share` takes effect without a restart (`--off` stops linking at once).
        let dir = state_dir.clone();
        if let Ok(Ok(c)) = tokio::task::spawn_blocking(move || AgentConfig::load(&dir)).await {
            fresh = c.clone();
            if (&c.mcp_broker, c.role) != (&broker_cfg.0, broker_cfg.1) {
                broker_cfg = (c.mcp_broker.clone(), c.role);
                next_broker = Instant::now();
            }
            if c.share != current {
                if let Some(s) = make(c.share.clone()) {
                    sharer = s;
                }
                engine = make_engine(c.share.clone());
                current = c.share;
                next_sync = Instant::now();
            }
        }
        // With config sync on, the repos configured for the agent (`--repo`, setup) are trusted
        // in its default profile, those added later too. Other repos only follow the owner's
        // own trust, through the sync (`repos/<key>/trust.json`): never every clone found.
        if current.server && Instant::now() >= next_trust {
            next_trust = Instant::now() + SECRETS_EVERY;
            let (file, state, p, c) = (
                claude_json.clone(),
                state_dir.clone(),
                profile.clone(),
                fresh.clone(),
            );
            match tokio::task::spawn_blocking(move || {
                super::trust::grant(
                    &file,
                    &state,
                    &p,
                    &super::trust::configured_repos(&c),
                    Busy::LATER,
                )
            })
            .await
            {
                Ok(Ok(added)) => {
                    for p in added {
                        let name = p.file_name().unwrap_or(p.as_os_str()).to_string_lossy();
                        tracing::info!("trusted {name} in Claude Code");
                    }
                }
                Ok(Err(e)) => tracing::warn!("trust: {e:#}"),
                Err(_) => {}
            }
        }
        // Repos with a status line of their own get the pool line added to it (the profile's
        // repos and the agent's), sync or not.
        if Instant::now() >= next_repo_lines {
            next_repo_lines = Instant::now() + SECRETS_EVERY;
            let p = crate::claude_code::Profile::from_dir(&default.dir, &home);
            let (h, repos) = (home.clone(), fresh.all_repos());
            let repos: Vec<PathBuf> = repos.into_values().map(PathBuf::from).collect();
            let _ = tokio::task::spawn_blocking(move || {
                crate::claude_code::repo_statusline::refresh_logged(&p, &h, &repos)
            })
            .await;
        }
        // Secrets only into the profile chosen for them, and only if it is the default one.
        if let (Some(link), true) = (link, current.secrets_profile == profile) {
            if Instant::now() >= next_secrets {
                next_secrets = Instant::now() + SECRETS_EVERY;
                if let Some(names) = deliver_secrets(link, &default.dir, &state_dir, &profile).await
                {
                    secret_names = names;
                }
            }
        } else if !secret_names.is_empty() {
            // Delivery turned off: take out what was written (putting back what was there).
            let (settings, state, p) = (
                default.dir.join("settings.json"),
                state_dir.clone(),
                profile.clone(),
            );
            match tokio::task::spawn_blocking(move || {
                super::sync::apply_secrets(&settings, &state, &p, &Default::default())
            })
            .await
            {
                Ok(Ok(names)) => secret_names = names,
                Ok(Err(e)) => {
                    tracing::warn!("secrets: {e:#}");
                    // What the names file says now (it may list more than before).
                    secret_names = super::sync::written_secrets(&state_dir, &profile);
                }
                Err(_) => secret_names = super::sync::written_secrets(&state_dir, &profile),
            }
        }
        // The fleet server's Bitwarden login for `pooltime secrets` (macOS only), whether this
        // machine takes it or not: the report says where its login comes from.
        if let (Some(link), "macos", false) =
            (link, std::env::consts::OS, home.as_os_str().is_empty())
        {
            if Instant::now() >= next_login {
                next_login = Instant::now() + SECRETS_EVERY;
                use super::secrets_login::{self as login, Fetched, Said};
                let takes = fresh.takes_secrets_login(std::env::consts::OS, &state_dir);
                // Only into this user's own home, and only for the agent.toml read from there
                // (the one this agent started with, not `cert`'s folder): an agent run with
                // another HOME or POOLTIME_HOME never fetches or writes the login.
                let at = crate::secrets::home::agent_login_home(
                    cfg.loaded_from.0.as_deref(),
                    &state_dir,
                );
                let fetched = if takes && at.is_ok() {
                    login::fetch(link).await
                } else {
                    Fetched::Failed
                };
                // The server hands it out only once a report says this machine takes it: the
                // report this pass's status goes into is a few seconds away.
                if matches!(fetched, Fetched::NotYet) {
                    next_login = Instant::now() + LOGIN_RETRY;
                }
                let (h, refused) = match at {
                    Ok(h) => (h, None),
                    Err(e) => (home.clone(), Some(format!("{e:#}"))),
                };
                if let Ok((st, said)) = tokio::task::spawn_blocking(move || {
                    if let Some(why) = refused {
                        return login::refused(&h, takes, why);
                    }
                    let bw = crate::secrets::bw::find_bw().is_some();
                    login::settle(&h, takes, fetched, bw)
                })
                .await
                {
                    if said != login_said {
                        match &said {
                            Some(Said::Info(l)) => tracing::info!("{l}"),
                            Some(Said::Warn(l)) => tracing::warn!("{l}"),
                            None => {}
                        }
                    }
                    login_said = said;
                    lock(tracker).set_secrets_login(Some(st));
                }
            }
        }
        // An adopt pass that finished: what it did, once per distinct line; a name it moved
        // gets the broker's entry now.
        if let Some((h, started)) = &adopt_task {
            if h.is_finished() {
                if let Some((h, _)) = adopt_task.take() {
                    if let Ok((lines, keychain_failed)) = h.await {
                        for l in &lines {
                            if !adopt_said.contains(l) {
                                tracing::info!("mcp adopt: {l}");
                            }
                        }
                        adopt_said = lines;
                        deny_check.dirty = true;
                        let (wait, said) = adopt_backoff.after(keychain_failed);
                        match said {
                            Some(BackoffSaid::Failing(l)) => tracing::warn!("mcp adopt: {l}"),
                            Some(BackoffSaid::Working(l)) => tracing::info!("mcp adopt: {l}"),
                            None => {}
                        }
                        if let Some(w) = wait {
                            next_adopt = Instant::now() + w;
                        }
                    }
                }
                adopt_slow_said = false;
            } else if started.elapsed() > ADOPT_PASS_SLOW && !adopt_slow_said {
                tracing::warn!(
                    "mcp adopt: a pass is still running after {} minutes; brokered servers are kept up to date meanwhile",
                    ADOPT_PASS_SLOW.as_secs() / 60
                );
                adopt_slow_said = true;
            }
        }
        // A sign-in handed over (by that pass, or `pooltime agent mcp adopt`): the broker's
        // entry at once, in this same turn.
        let now_adopted = super::adopt::adopted(&state_dir, &profile);
        if now_adopted != adopted_seen {
            adopted_seen = now_adopted;
            next_broker = Instant::now();
        }
        // Adopting turned off with a sign-in still held out of Claude Code's store: it goes back.
        // (And hand-overs left unsettled are settled, through the fleet server only.)
        let restore = !fresh.mcp_broker.adopt
            && (super::adopt::holds_to_settle(&state_dir, &profile)
                || super::adopt::unsettled_due(&state_dir, &profile));
        if ((link.is_some() && fresh.mcp_broker.adopt) || restore)
            && adopt_task.is_none()
            && Instant::now() >= next_adopt
        {
            next_adopt = Instant::now() + SECRETS_EVERY;
            adopt_task = Some((
                tokio::spawn(adopt_pass(AdoptPlace {
                    restore,
                    cfg: fresh.clone(),
                    state_dir: state_dir.clone(),
                    profile: profile.clone(),
                    config_dir: default.dir.clone(),
                    claude_json: claude_json.clone(),
                    home: home.clone(),
                })),
                Instant::now(),
            ));
        }
        // Command-line sign-ins made here (gh, …), published as the fleet's secrets.
        if let Some(h) = &cred_task {
            if h.is_finished() {
                if let Some(h) = cred_task.take() {
                    if let Ok(lines) = h.await {
                        for l in &lines {
                            if !cred_said.contains(l) && !l.contains(": unchanged since") {
                                tracing::info!("credentials: {l}");
                            }
                        }
                        cred_said = lines;
                    }
                }
            }
        }
        if link.is_some()
            && fresh.credentials.adopt
            && cred_task.is_none()
            && Instant::now() >= next_cred
        {
            next_cred = Instant::now() + SECRETS_EVERY;
            let (c, state, home) = (fresh.clone(), state_dir.clone(), home.clone());
            cred_task = Some(tokio::spawn(async move {
                let reader = super::credentials::CommandReader::new(&home);
                let sender = super::credentials::HttpSender { cfg: &c };
                let r = super::credentials::run(&super::credentials::Pass {
                    tools: super::credentials::tools(&c.credentials),
                    state_dir: &state,
                    reader: &reader,
                    sender: &sender,
                    now_ms: crate::util::now_ms(),
                    dry_run: false,
                    force: false,
                })
                .await;
                super::credentials::describe(&r)
            }));
        }
        // Brokered MCP servers (the fleet server's sign-ins), in the default profile.
        if let Some(link) = link.filter(|l| l.mcp_base_known()) {
            if Instant::now() >= next_broker {
                next_broker = Instant::now() + SECRETS_EVERY;
                let place = BrokerPlace {
                    claude_json: &claude_json,
                    settings: &default.dir.join("settings.json"),
                    state_dir: &state_dir,
                    profile: &profile,
                    home: &home,
                    config_dir: &default.dir,
                    sync_on: current.server,
                };
                let failed = deliver_broker(
                    link,
                    cfg,
                    &broker_cfg,
                    &place,
                    &mut broker_warned,
                    &mut deny_check,
                )
                .await;
                // A failed read of Claude Code's store for it backs off like an adopt pass's.
                if failed == Some(true) {
                    let (wait, said) = adopt_backoff.after(true);
                    if let Some(BackoffSaid::Failing(l)) = said {
                        tracing::warn!("mcp adopt: {l}");
                    }
                    if let Some(w) = wait {
                        deny_check.not_before = Some(Instant::now() + w);
                        next_adopt = next_adopt.max(Instant::now() + w);
                    }
                }
            }
        }
        // `crossSessionInbound` while peers are on here (`[peers] inbound`, and the profile
        // passes the version gate): written into the default profile only, and this machine's
        // own for config sync (until it is taken back).
        let peers_on = super::peer_settings::wanted(&fresh.peers, &profile, std::env::consts::OS)
            && peers.is_some_and(|m| m.gate_passed(&profile));
        let peer_state = state_dir.join(format!("peer-settings-{profile}.json"));
        // Until the gate has run once, what is there stays (a restart must not flap the key).
        let gate_pending = peers.is_some_and(|m| !m.gate_ran());
        if gate_pending {
            next_peer_settings = Instant::now();
        } else if peer_settings_on != Some(peers_on) {
            peer_settings_on = Some(peers_on);
            next_peer_settings = Instant::now();
        }
        if !gate_pending && Instant::now() >= next_peer_settings {
            next_peer_settings = Instant::now() + SECRETS_EVERY;
            let (settings, state) = (default.dir.join("settings.json"), peer_state.clone());
            match tokio::task::spawn_blocking(move || {
                super::peer_settings::apply(&settings, &state, peers_on)
            })
            .await
            {
                Ok(Ok(super::peer_settings::SettingsOutcome::Written)) => {
                    tracing::info!("peers: crossSessionInbound set to accept");
                }
                Ok(Ok(super::peer_settings::SettingsOutcome::Restored)) => {
                    tracing::info!("peers: crossSessionInbound put back");
                }
                Ok(Ok(super::peer_settings::SettingsOutcome::OwnerValueKept(v))) => {
                    if peer_settings_said.as_deref() != Some(v.as_str()) {
                        tracing::info!("peers: crossSessionInbound is {v} (kept as it is)");
                        peer_settings_said = Some(v);
                    }
                }
                Ok(Ok(super::peer_settings::SettingsOutcome::Unchanged)) => {}
                Ok(Err(e)) => tracing::warn!("peers: crossSessionInbound: {e:#}"),
                Err(_) => {}
            }
        }
        // The fleet server's own MCP (`fleet_start`) while peers are on here, in the default
        // profile only; never where Claude Code can't reach them ([`claude_reaches_server`]).
        if let (Some(link), false) = (link.filter(|l| l.mcp_base_known()), gate_pending) {
            let on = peers_on_here(&fresh.peers, &profile, std::env::consts::OS)
                && peers.is_some_and(|m| m.gate_passed(&profile))
                && claude_reaches_server(cfg, link.mcp_base());
            if fleet_mcp_on != Some(on) {
                fleet_mcp_on = Some(on);
                next_fleet_mcp = Instant::now();
            }
            if Instant::now() >= next_fleet_mcp {
                next_fleet_mcp = Instant::now() + SECRETS_EVERY;
                deliver_fleet_mcp(
                    link,
                    on,
                    &claude_json,
                    &default.dir,
                    &state_dir,
                    &profile,
                    &home,
                )
                .await;
            }
        }
        let mut extra = super::sync::secret_keys(&secret_names);
        extra.extend(super::mcp::local_keys(&state_dir, &profile));
        extra.extend(super::peer_settings::local_keys(
            peers_on || super::peer_settings::wrote(&peer_state),
        ));
        let status = if current.enabled() {
            lock_any(&sharer).set_extra_keys(extra);
            let repos: Vec<super::share::SharedRepo> = cfg
                .all_repos()
                .into_values()
                .filter_map(|p| {
                    let project = crate::fleet::claude::prs::origin_cached(&p)?;
                    Some(super::share::SharedRepo {
                        path: PathBuf::from(p),
                        project,
                    })
                })
                .collect();
            let s = sharer.clone();
            tokio::task::spawn_blocking(move || lock_any(&s).tick(&repos))
                .await
                .ok()
        } else if let (true, Some(link), Some(e)) = (current.server, link, &engine) {
            if Instant::now() >= next_sync {
                next_sync = Instant::now() + SYNC_EVERY;
                lock_any(e).set_extra_keys(extra);
                Some(sync_pass(&fresh, link, e.clone()).await)
            } else {
                None
            }
        } else {
            None
        };
        // Right after a pass that reached the others (or with nothing shared): the settings,
        // and what they say was offered, are then the fleet's latest.
        let in_step = match &status {
            Some(st) => st.online && st.error.is_none(),
            None => !current.enabled() && !current.server,
        };
        if in_step && Instant::now() >= next_guard {
            next_guard = Instant::now() + SECRETS_EVERY;
            keep_guard_rules(&fresh, profiles.all(), &state_dir, &mut guard_said).await;
        }
        if let Some(st) = status {
            let now = (st.conflicts.len(), st.problems.len(), st.online);
            if reported != Some(now) {
                for p in st.problems.iter().chain(&st.conflicts) {
                    tracing::warn!("share: {p}");
                }
                if let Some(e) = &st.error {
                    tracing::warn!("share: {e}");
                }
                reported = Some(now);
            }
            let mut st = st;
            if st.online {
                let cache = super::sync::cache_dir(&state_dir, &profile);
                let folders = fresh.sync_folders().0;
                // Repo plugins only for repos the owner trusted (here or, synced, anywhere).
                let synced = match (current.server, &engine) {
                    (true, Some(e)) => lock_any(e).trusted_repos(),
                    _ => Vec::new(),
                };
                let place = PluginPlace {
                    cache: &cache,
                    claude_json: &claude_json,
                    state_dir: &state_dir,
                    profile: &profile,
                    synced,
                };
                install_missing_plugins(cli, &place, folders, &mut tried, &mut plugin_notes).await;
                keep_own_plugin(cli, &mut tried).await;
                st.lost_plugins = plugin_notes.values().cloned().collect();
            }
            if let Some(st) = share_to_report(st, &mut sync_failing, Instant::now()) {
                lock(tracker).set_share(st);
            }
        }
        tokio::time::sleep(SHARE_EVERY).await;
    }
}

/// Bring the guard rules up to date in the profiles kept current (`guard_rules`). `said`: each
/// profile's last failure, logged once.
async fn keep_guard_rules(
    cfg: &AgentConfig,
    profiles: &[super::profiles::ProfileCli],
    state_dir: &Path,
    said: &mut HashMap<String, String>,
) {
    use crate::secrets::guard;
    let home = state_dir
        .parent()
        .map_or_else(|| crate::config::Paths::resolve().home, Path::to_path_buf);
    let (cfg, all) = (cfg.clone(), profiles.to_vec());
    let done = tokio::task::spawn_blocking(move || {
        let endpoints = super::guard_rules::endpoints(&cfg, &home);
        let paths = crate::config::Paths::under(&home);
        let machines = crate::cli::ssh::known_machines(&paths);
        let locals = crate::cli::ssh::known_locals(&paths);
        let fleet = guard::Fleet {
            machines: &machines,
            locals: locals.as_deref(),
        };
        let by = guard::By {
            machine: &cfg.machine,
            version: env!("CARGO_PKG_VERSION"),
            now: time::OffsetDateTime::now_utc(),
        };
        all.iter()
            .filter(|p| super::guard_rules::kept(&p.dir, p.default, &endpoints))
            .map(|p| {
                let file = p.dir.join("settings.json");
                (p.id.clone(), guard::refresh_file(&file, &fleet, &by))
            })
            .collect::<Vec<_>>()
    })
    .await;
    for (id, r) in done.unwrap_or_default() {
        match r {
            Ok(done) => {
                said.remove(&id);
                if let Some(l) = done.said {
                    tracing::info!("guard rules in {id}: {l}");
                }
            }
            Err(e) => {
                let e = format!("{e:#}");
                if said.get(&id) != Some(&e) {
                    tracing::warn!("guard rules in {id}: not brought up to date: {e}");
                    said.insert(id, e);
                }
            }
        }
    }
}

fn lock_any<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// One config sync pass through the fleet server; the status it leaves.
async fn sync_pass(
    cfg: &AgentConfig,
    link: &Link,
    engine: Arc<Mutex<super::sync::Engine>>,
) -> crate::fleet::proto::ShareStatus {
    use crate::fleet::proto::{SyncIndex, SyncPush, SyncPushAnswer};
    let (folders, roots) = cfg.sync_folders();
    let e = engine.clone();
    let Ok((local, since, profile)) = tokio::task::spawn_blocking(move || {
        let mut e = lock_any(&e);
        e.set_repos(&folders, &roots);
        let local = e.collect();
        (local, e.since(), e.profile().to_owned())
    })
    .await
    else {
        return lock_any(&engine).status.clone();
    };
    let fail = |engine: &Arc<Mutex<super::sync::Engine>>, e: &anyhow::Error| {
        let why = if retry::refused(e).is_some_and(|r| r.status == reqwest::StatusCode::NOT_FOUND) {
            NO_CONFIG.to_owned()
        } else if let Some(r) = retry::refused(e) {
            format!("the fleet server answered {}", r.status.as_u16())
        } else {
            "the fleet server doesn't answer".to_owned()
        };
        let raw = format!("{e:#}");
        let mut e = lock_any(engine);
        if e.status.error.as_ref() != Some(&why) {
            tracing::warn!("share: fleet server: {raw}");
        }
        e.finish(false, Some(why));
        e.status.clone()
    };
    let path = format!("/fleet/v1/sync/{profile}");
    // A page at a time, until the server has no more.
    let mut idx = SyncIndex::default();
    let mut from = since;
    for _ in 0..SYNC_MAX_PAGES {
        let page: SyncIndex = match link
            .send(
                reqwest::Method::GET,
                &format!("{path}?since={from}"),
                None::<&()>,
                SYNC_TIMEOUT,
            )
            .await
        {
            Ok(r) => match json_of(r).await {
                Ok(i) => i,
                Err(e) => return fail(&engine, &e),
            },
            Err(e) => return fail(&engine, &e),
        };
        let more = page.more && !page.files.is_empty() && page.seq > from;
        idx.seq = page.seq;
        idx.files.extend(page.files);
        if !more {
            break;
        }
        from = idx.seq;
    }
    let e = engine.clone();
    let l = local.clone();
    let Ok(changes) = tokio::task::spawn_blocking(move || lock_any(&e).reconcile(&l, idx)).await
    else {
        return lock_any(&engine).status.clone();
    };
    // Pushed in batches of at most about 8 MiB of bodies.
    let mut batches: Vec<Vec<crate::fleet::proto::SyncChange>> = Vec::new();
    let mut size = 0;
    for c in changes {
        if batches.is_empty() || size + c.body.len() > SYNC_BATCH_BYTES {
            batches.push(Vec::new());
            size = 0;
        }
        size += c.body.len();
        batches.last_mut().expect("just pushed").push(c);
    }
    for batch in batches {
        let body = SyncPush {
            changes: batch.clone(),
        };
        let answer: SyncPushAnswer = match link
            .send(reqwest::Method::POST, &path, Some(&body), SYNC_TIMEOUT)
            .await
        {
            Ok(r) => match json_of(r).await {
                Ok(a) => a,
                Err(e) => return fail(&engine, &e),
            },
            Err(e) => return fail(&engine, &e),
        };
        let e = engine.clone();
        let l = local.clone();
        let _ =
            tokio::task::spawn_blocking(move || lock_any(&e).settle(&l, &batch, answer.outcomes))
                .await;
    }
    let mut e = lock_any(&engine);
    e.finish(true, None);
    e.status.clone()
}

/// A JSON answer's body (reqwest's own `json` needs a feature this crate doesn't enable).
async fn json_of<T: serde::de::DeserializeOwned>(r: reqwest::Response) -> anyhow::Result<T> {
    Ok(serde_json::from_slice(&r.bytes().await?)?)
}

/// Fetch the fleet server's secrets and put them in the default profile's `settings.json`
/// `env`. The names now written; `None` when nothing could be fetched (an older server, a
/// network error: what was written stays). A revoked token (401) takes the values out again.
async fn deliver_secrets(
    link: &Link,
    config_dir: &Path,
    state_dir: &Path,
    profile: &str,
) -> Option<Vec<String>> {
    use crate::fleet::proto::SecretsAnswer;
    let secrets = match link
        .send(
            reqwest::Method::GET,
            "/fleet/v1/secrets",
            None::<&()>,
            SYNC_TIMEOUT,
        )
        .await
    {
        Ok(r) => json_of::<SecretsAnswer>(r).await.ok()?.secrets,
        Err(e)
            if retry::refused(&e)
                .is_some_and(|r| r.status == reqwest::StatusCode::UNAUTHORIZED) =>
        {
            Default::default()
        }
        Err(_) => return None,
    };
    let (settings, state, p) = (
        config_dir.join("settings.json"),
        state_dir.to_path_buf(),
        profile.to_owned(),
    );
    if !settings.exists() && secrets.is_empty() {
        return Some(Vec::new());
    }
    match tokio::task::spawn_blocking(move || {
        super::sync::apply_secrets(&settings, &state, &p, &secrets)
    })
    .await
    {
        Ok(Ok(names)) => Some(names),
        // The names file is saved before the settings change: after a failure it is the
        // truth about what may be in the settings now.
        Ok(Err(e)) => {
            tracing::warn!("secrets: {e:#}");
            Some(super::sync::written_secrets(state_dir, profile))
        }
        Err(_) => Some(super::sync::written_secrets(state_dir, profile)),
    }
}

/// Where brokered MCP entries go.
struct BrokerPlace<'a> {
    claude_json: &'a Path,
    settings: &'a Path,
    state_dir: &'a Path,
    profile: &'a str,
    home: &'a Path,
    config_dir: &'a Path,
    /// Config sync through the fleet server is on: its agreed `mcpServers` decide what a name
    /// given back becomes.
    sync_on: bool,
}

/// What an adopt pass said (lines) and whether it hit a Keychain failure.
type AdoptDone = (Vec<String>, bool);

/// An adopt pass running longer than this is said to be (once).
const ADOPT_PASS_SLOW: Duration = Duration::from_secs(10 * 60);

/// The wait before the next adopt pass after the first one in a row that hit a Keychain
/// failure; it doubles with each further one, up to [`ADOPT_BACKOFF_MAX`].
const ADOPT_BACKOFF_FIRST: Duration = Duration::from_secs(2 * 60);
const ADOPT_BACKOFF_MAX: Duration = Duration::from_secs(4 * 60 * 60);

/// Adopt passes that keep hitting a Keychain failure (a read refused, or killed waiting on a
/// dialog nobody answered) come further apart, so the agent never pokes the Keychain each minute
/// for nothing; said once when that starts and once when it ends.
#[derive(Debug, Default)]
struct AdoptBackoff {
    /// The current wait, while passes fail.
    wait: Option<Duration>,
}

#[derive(Debug, PartialEq, Eq)]
enum BackoffSaid {
    Failing(String),
    Working(String),
}

impl AdoptBackoff {
    /// After a pass (`failed`: it hit a Keychain failure): the wait before the next one, when
    /// longer than the usual, and what to log, only when the state changed.
    fn after(&mut self, failed: bool) -> (Option<Duration>, Option<BackoffSaid>) {
        if !failed {
            return (
                None,
                self.wait.take().map(|_| {
                    BackoffSaid::Working("passes work again: they run each minute again".into())
                }),
            );
        }
        let (wait, said) = match self.wait {
            None => (
                ADOPT_BACKOFF_FIRST,
                Some(BackoffSaid::Failing(format!(
                    "a pass couldn't read Claude Code's Keychain item or settle a sign-in (see \
                     above): the agent tries again in {} min, then less and less often (up to \
                     every {} h), and never waits on a dialog",
                    ADOPT_BACKOFF_FIRST.as_secs() / 60,
                    ADOPT_BACKOFF_MAX.as_secs() / 3600
                ))),
            ),
            Some(w) => ((w * 2).min(ADOPT_BACKOFF_MAX), None),
        };
        self.wait = Some(wait);
        (Some(wait), said)
    }
}

/// What an adopt pass works on, owned (it runs as its own task).
struct AdoptPlace {
    /// Only put held sign-ins back ([`super::adopt::restore`]).
    restore: bool,
    cfg: AgentConfig,
    state_dir: PathBuf,
    profile: String,
    config_dir: PathBuf,
    claude_json: PathBuf,
    home: PathBuf,
}

/// Move the MCP sign-ins Claude Code made here into the broker (`[mcp_broker] adopt`), so a
/// server the owner signs in to on this machine reaches every machine. A Keychain call never
/// waits on a dialog (nobody would see it): it is stopped within seconds and fails, and the name
/// is used through the broker anyway (the deny keeps Claude Code here off its own copy). With
/// adopting off, only puts back sign-ins still held out of Claude Code's store. What it did, as
/// lines (names and reasons only), and whether it hit a Keychain failure ([`AdoptBackoff`]).
async fn adopt_pass(p: AdoptPlace) -> AdoptDone {
    if !p.restore && super::sync::find_pooltime(&p.home).is_none() {
        return (Vec::new(), false);
    }
    // Only this pass reads Claude Code's Keychain item in the agent, one at a time.
    let failures = crate::claude_code::mcp_oauth::keychain_failures();
    let pass = super::adopt::Pass {
        cfg: &p.cfg,
        state_dir: &p.state_dir,
        profile: &p.profile,
        config_dir: &p.config_dir,
        claude_json: &p.claude_json,
        home: &p.home,
        only: &[],
        dry_run: false,
        stores: crate::claude_code::mcp_oauth::unattended_stores,
        client: None,
        sessions: super::adopt::claude_processes,
        settle: super::adopt::SETTLE,
        retry_stuck: false,
    };
    let r = if p.restore {
        super::adopt::restore(&pass, false).await
    } else {
        super::adopt::run(&pass).await
    };
    (
        super::adopt::describe(&r),
        r.back_off || crate::claude_code::mcp_oauth::keychain_failures() > failures,
    )
}

/// Point the fleet server's brokered MCP servers at its proxy in the default profile (or, when
/// this machine doesn't use the broker, take them out again): every repo's in the user scope,
/// repo-bound ones in the local scope of that repo's checkouts here, and the pool's MCP when
/// the server offers it and no pool here has its own entry. An older server (404) or a network
/// error changes nothing; a revoked token (401) takes them out.
async fn deliver_broker(
    link: &Link,
    cfg: &AgentConfig,
    (broker, role): &(super::mcp::BrokerConfig, crate::fleet::proto::MachineRole),
    place: &BrokerPlace<'_>,
    warned: &mut bool,
    deny: &mut DenyCheck,
) -> Option<bool> {
    use crate::fleet::proto::McpBrokerList;
    let pool_name = crate::claude_code::mcp::MCP_SERVER_NAME;
    // Names this machine handed to the broker (`agent mcp adopt`) are used here whatever `use`
    // says: their sign-in left this machine. A record that can't be read changes nothing (its
    // denies stay: fail closed).
    let adopted = match super::adopt::adopted_checked(place.state_dir, place.profile) {
        Ok(a) => a,
        Err(e) => {
            let line = format!("{e:#}");
            if !deny.said.contains(&line) {
                tracing::warn!("mcp broker: {line}: brokered servers and their denies left as they are until it can be read");
                deny.said.push(line);
            }
            return None;
        }
    };
    let enabled = broker.enabled(*role);
    // What the broker serves for this profile, when known: a name handed over from here that it
    // no longer serves has no successor there to protect.
    let mut listed: Option<Vec<(String, Option<String>)>> = None;
    let (servers, pool, pool_off): (Vec<crate::fleet::proto::McpBrokered>, bool, Option<String>) =
        if !enabled && adopted.is_empty() {
            (Vec::new(), false, None)
        } else if cfg.trust.is_pinned() {
            // Claude Code checks the server's certificate against the system's authorities: a
            // pinned (self-signed) fleet server can't be reached from it.
            if !*warned {
                tracing::warn!("mcp broker: not used here, the fleet server is pinned rather than at a public https URL (pooltime server join-url URL --trust system, then join again)");
                *warned = true;
            }
            (
                Vec::new(),
                false,
                Some("the fleet server is pinned, not at a public https URL".into()),
            )
        } else {
            let path = format!(
                "/fleet/v1/mcp-broker?profile={}&repos=1",
                crate::fleet::server::mcp::form_value(place.profile)
            );
            match link
                .send(reqwest::Method::GET, &path, None::<&()>, SYNC_TIMEOUT)
                .await
            {
                Ok(r) => match json_of::<McpBrokerList>(r).await {
                    Ok(l) => (
                        {
                            listed = Some(
                                l.servers
                                    .iter()
                                    .filter(|s| s.profile == place.profile)
                                    .map(|s| (s.name.clone(), s.repo.clone()))
                                    .collect(),
                            );
                            l.servers
                        }
                        .into_iter()
                        .filter(|s| {
                            s.profile == place.profile
                                && super::adopt::used_here(
                                    broker,
                                    *role,
                                    &adopted,
                                    &s.name,
                                    s.repo.as_deref(),
                                )
                        })
                        .collect(),
                        enabled && l.pool_mcp && !broker.skip.iter().any(|n| n == pool_name),
                        l.pool_mcp_off.filter(|_| enabled),
                    ),
                    Err(_) => return None,
                },
                Err(e)
                    if retry::refused(&e)
                        .is_some_and(|r| r.status == reqwest::StatusCode::UNAUTHORIZED) =>
                {
                    (Vec::new(), false, None)
                }
                Err(_) => return None,
            }
        };
    let wanted: Vec<super::mcp::Wanted> = servers
        .iter()
        .filter(|s| s.repo.is_none())
        .map(|s| super::mcp::Wanted {
            name: s.name.clone(),
            upstream: s.url.clone(),
        })
        .collect();
    let bound: Vec<(String, String, String)> = servers
        .into_iter()
        .filter_map(|s| Some((s.name, s.url, s.repo?)))
        .collect();
    // Handed over from here and no longer brokered here (`use --skip` from before it was
    // refused, a revoked token, a pinned server): their deny stays while Claude Code still holds
    // the used-up sign-in. One the broker no longer serves has no successor to protect: its deny
    // goes.
    let brokered_here: Vec<(String, Option<String>)> = wanted
        .iter()
        .map(|w| (w.name.clone(), None))
        .chain(bound.iter().map(|(n, _, r)| (n.clone(), Some(r.clone()))))
        .collect();
    let released = super::adopt::released_to_guard(&adopted, &brokered_here, listed.as_deref());
    // Claude Code's store is read for that at most hourly, right after an adopt pass, or for a
    // name not checked yet, and never while a failed read's backoff lasts: otherwise the last
    // answer stands (a name never checked keeps its deny).
    let key = |a: &super::adopt::AdoptedName| (a.name.clone(), a.repo.clone());
    let recheck = deny.should_recheck(&released, Instant::now());
    let cached: Vec<super::adopt::AdoptedName> = released
        .iter()
        .filter(|a| deny.held.get(&key(a)) != Some(&false))
        .cloned()
        .collect();
    let state_dir = place.state_dir.to_path_buf();
    let nothing = wanted.is_empty() && bound.is_empty() && !pool;
    let helper = match super::sync::find_pooltime(place.home) {
        Some(bin) => super::mcp::header_command(&bin, &state_dir),
        None if nothing => String::new(),
        None => {
            if !*warned {
                tracing::warn!(
                    "mcp broker: no pooltime binary found for Claude Code's headersHelper"
                );
                *warned = true;
            }
            return None;
        }
    };
    let (cj, st, profile, server, home, config_dir, sync_on) = (
        place.claude_json.to_path_buf(),
        place.settings.to_path_buf(),
        place.profile.to_owned(),
        link.mcp_base().to_owned(),
        place.home.to_path_buf(),
        place.config_dir.to_path_buf(),
        place.sync_on,
    );
    let folders = (!bound.is_empty()).then(|| {
        // A repo-bound name handed over from here: its checkout too, wherever it is.
        let (mut folders, roots) = cfg.sync_folders();
        for p in adopted.iter().filter_map(|a| a.path.as_ref()) {
            let p = PathBuf::from(p);
            if !folders.contains(&p) {
                folders.push(p);
            }
        }
        (folders, roots)
    });
    let r = tokio::task::spawn_blocking(move || {
        let (kept, checked): (Vec<super::adopt::AdoptedName>, Option<bool>) = if recheck {
            // Not counted for the adopt pass: this check keeps its own backoff.
            let stores = crate::claude_code::mcp_oauth::uncounted_stores(&config_dir, &home);
            let refs: Vec<&super::adopt::AdoptedName> = released.iter().collect();
            let (kept, unreadable) = super::adopt::still_held_copies(&refs, &stores);
            (kept.into_iter().cloned().collect(), Some(unreadable))
        } else {
            (cached, None)
        };
        let keep_denied: Vec<String> = kept.iter().map(|a| a.url.clone()).collect();
        // This machine's checkouts of each repo a sign-in is bound to, by config sync's key,
        // each where Claude Code keys its local scope (a git checkout's main worktree root).
        let mut checkouts: HashMap<String, Vec<PathBuf>> = HashMap::new();
        if let Some((folders, roots)) = &folders {
            for f in folders {
                let Some(k) = super::sync::repo_key(f, roots) else {
                    continue;
                };
                let Some(root) = super::mcp::local_scope_root(f, &k) else {
                    continue;
                };
                let list = checkouts.entry(k).or_default();
                if !list.contains(&root) {
                    list.push(root);
                }
            }
        }
        let repo_wanted: Vec<super::mcp::RepoWanted> = bound
            .into_iter()
            .map(|(name, upstream, repo)| super::mcp::RepoWanted {
                roots: checkouts.get(&repo).cloned().unwrap_or_default(),
                name,
                upstream,
                repo,
            })
            .collect();
        let agreed = sync_on
            .then(|| super::sync::agreed_mcp_servers(&state_dir, &profile, &home))
            .flatten();
        let agreed_project = |path: &str| {
            super::sync::agreed_project_servers(&state_dir, &profile, &home, Path::new(path))
        };
        let first = super::mcp::brokered_here(&state_dir, &profile);
        let place = super::mcp::Place {
            claude_json: &cj,
            settings: &st,
            state_dir: &state_dir,
            profile: &profile,
            keep_denied: &keep_denied,
            busy: Busy::LATER,
        };
        let r = super::mcp::apply_all(
            &place,
            &server,
            &helper,
            &wanted,
            &repo_wanted,
            // A repo's local scope as config sync last agreed on it (none while sync is off).
            super::mcp::Agreed {
                user: agreed.as_ref(),
                projects: sync_on.then_some(&agreed_project),
            },
        );
        // A newly brokered URL no installed plugin uses: its deny entry may miss the server meant.
        if let Ok(a) = &r {
            let plugins = super::mcp::plugin_urls(&config_dir);
            for w in wanted.iter().filter(|w| a.names.contains(&w.name) && !first.contains(&w.name)) {
                if !plugins.iter().any(|(_, p)| super::mcp::denied_by(p, &w.upstream)) {
                    tracing::warn!(server = %w.name, "mcp broker: no installed plugin's MCP server uses this URL; if a plugin provides the server, check its .mcp.json URL matches the one signed in");
                }
            }
        }
        let want_pool = pool.then(|| super::mcp::pool_entry(&server, &helper));
        if let Err(e) = super::mcp::apply_pool(&place, want_pool, pool_off) {
            tracing::warn!("mcp: {e:#}");
        }
        (r, kept, checked, released)
    })
    .await;
    match r {
        Ok((r, kept, checked, released)) => {
            if let Err(e) = r {
                tracing::warn!("mcp broker: {e:#}");
            }
            if checked.is_some() {
                deny.held = released
                    .iter()
                    .map(|a| (key(a), kept.iter().any(|k| key(k) == key(a))))
                    .collect();
                deny.at = Some(Instant::now());
                deny.dirty = false;
            }
            // Said once per name while it lasts.
            let lines: Vec<String> = kept.iter().map(super::adopt::kept_deny_line).collect();
            for l in &lines {
                if !deny.said.contains(l) {
                    tracing::info!("mcp broker: {l}");
                }
            }
            deny.said = lines;
            checked
        }
        Err(e) => {
            tracing::warn!("mcp broker: {e}");
            None
        }
    }
}

/// How often, at most, Claude Code's store is read again for [`DenyCheck`].
const DENY_RECHECK: Duration = Duration::from_secs(60 * 60);

/// The last check of which handed-over names Claude Code's store still holds the used-up copy
/// of ([`super::adopt::still_held_copies`]), so their deny stays: read at most hourly, right
/// after an adopt pass, or for a name not checked yet; never while a failed read backs off.
#[derive(Debug, Default)]
struct DenyCheck {
    /// Per name and repo checked: whether the copy is still there.
    held: HashMap<(String, Option<String>), bool>,
    at: Option<Instant>,
    /// An adopt pass ran since: read again at the next broker pass.
    dirty: bool,
    /// A read failed: not again before this ([`AdoptBackoff`]).
    not_before: Option<Instant>,
    /// What was said last (once per line).
    said: Vec<String>,
}

impl DenyCheck {
    /// Whether to read Claude Code's store again for `released`.
    fn should_recheck(&self, released: &[super::adopt::AdoptedName], now: Instant) -> bool {
        !released.is_empty()
            && self.not_before.is_none_or(|t| now >= t)
            && (self.dirty
                || self
                    .at
                    .is_none_or(|t| now.saturating_duration_since(t) >= DENY_RECHECK)
                || released
                    .iter()
                    .any(|a| !self.held.contains_key(&(a.name.clone(), a.repo.clone()))))
    }
}

/// Whether peers are on here for `profile` by the settings (`[peers] enabled`, the profile
/// among the peered ones, macOS); the runner also needs the version gate.
fn peers_on_here(peers: &super::config::PeersConfig, profile: &str, os: &str) -> bool {
    peers.enabled && os == "macos" && peers.wants_profile(profile)
}

/// Write the `pooltime-fleet` MCP entry (`on`) or take the agent's out again, in the default
/// profile's user scope ([`super::mcp::apply_fleet`]).
async fn deliver_fleet_mcp(
    link: &Link,
    on: bool,
    claude_json: &Path,
    config_dir: &Path,
    state_dir: &Path,
    profile: &str,
    home: &Path,
) {
    let want = if on {
        let Some(bin) = super::sync::find_pooltime(home) else {
            tracing::warn!("fleet mcp: no pooltime binary found for Claude Code's headersHelper");
            return;
        };
        let helper = super::mcp::header_command(&bin, state_dir);
        Some(super::mcp::fleet_entry(link.mcp_base(), profile, &helper))
    } else {
        None
    };
    let (cj, st, sd, profile) = (
        claude_json.to_path_buf(),
        config_dir.join("settings.json"),
        state_dir.to_path_buf(),
        profile.to_owned(),
    );
    let r = tokio::task::spawn_blocking(move || {
        let place = super::mcp::Place {
            claude_json: &cj,
            settings: &st,
            state_dir: &sd,
            profile: &profile,
            keep_denied: &[],
            busy: Busy::LATER,
        };
        super::mcp::apply_fleet(&place, want)
    })
    .await;
    if let Ok(Err(e)) = r {
        tracing::warn!("fleet mcp: {e:#}");
    }
}

/// Where plugin installs look: other machines' marketplace lists, the profile's `.claude.json`
/// and the agent's record of its own grants (which repos the owner trusted here), and the repos
/// the owner trusted on another machine (`synced`, from the config sync).
struct PluginPlace<'a> {
    cache: &'a Path,
    claude_json: &'a Path,
    state_dir: &'a Path,
    profile: &'a str,
    synced: Vec<PathBuf>,
}

/// The plugins no machine knows the marketplace of, by [`install_missing_plugins`]' own tag.
type PluginNotes = std::collections::BTreeMap<String, crate::fleet::proto::LostPlugin>;

/// How long config sync may fail before the machines screen says so.
const SYNC_TROUBLE_AFTER: Duration = Duration::from_secs(600);
const NO_CONFIG: &str = "the fleet server keeps no config: update pooltime on it";

/// What to report after a pass: `None` leaves the last status as it is. A pass that couldn't
/// reach the server is over with the next one, 15 seconds later; `failing` keeps since when none
/// got through.
fn share_to_report(
    mut st: crate::fleet::proto::ShareStatus,
    failing: &mut Option<Instant>,
    now: Instant,
) -> Option<crate::fleet::proto::ShareStatus> {
    if st.online || !st.server || st.error.as_deref() == Some(NO_CONFIG) {
        *failing = None;
        return Some(st);
    }
    let since = *failing.get_or_insert(now);
    if now.saturating_duration_since(since) < SYNC_TROUBLE_AFTER {
        return None;
    }
    st.error = Some(format!(
        "not in step with the other machines for over 10 minutes: {}; it keeps trying",
        st.error.as_deref().unwrap_or("no try got through")
    ));
    Some(st)
}

/// Install plugins this machine lacks, each at most hourly: those the shared settings enable
/// (for the user), and those the `.claude/settings.json` or `.claude/settings.local.json` of a
/// repo the owner trusted enables (`--scope project` or `--scope local`, run in the repo). A
/// plugin from a marketplace this machine doesn't know gets that marketplace added first, from
/// the profile's `extraKnownMarketplaces` or another machine's published list (`cache`), never
/// from the repo's own settings. One whose marketplace isn't known that way is still tried
/// (Claude Code may know it), and noted in `notes` until an install succeeds or it is no longer
/// wanted.
async fn install_missing_plugins(
    cli: &ClaudeCli,
    place: &PluginPlace<'_>,
    folders: Vec<PathBuf>,
    tried: &mut std::collections::HashMap<String, Instant>,
    notes: &mut PluginNotes,
) {
    let dir = cli.resolved_config_dir();
    let (d, cj) = (dir.clone(), place.claude_json.to_path_buf());
    let (state, profile, synced) = (
        place.state_dir.to_path_buf(),
        place.profile.to_owned(),
        place.synced.clone(),
    );
    let missing = tokio::task::spawn_blocking(move || {
        let mut all: Vec<(String, Option<(&'static str, PathBuf)>)> =
            super::share::missing_plugins(&d)
                .into_iter()
                .map(|id| (id, None))
                .collect();
        // As Claude Code keys them (the main checkout's root), each once; only folders with
        // project settings at all (that takes git, once per folder).
        let mut mains: Vec<PathBuf> = Vec::new();
        let has_settings = |f: &&PathBuf| {
            f.join(".claude/settings.json").is_file()
                || f.join(".claude/settings.local.json").is_file()
        };
        for f in folders.iter().filter(has_settings) {
            let m = super::sync::main_root(f, None);
            if !mains.contains(&m) {
                mains.push(m);
            }
        }
        let mut trusted = super::trust::human_trusted(&cj, &state, &profile, &mains);
        for m in synced {
            if mains.contains(&m) && !trusted.contains(&m) {
                trusted.push(m);
            }
        }
        all.extend(
            super::share::missing_repo_plugins(&d, &trusted)
                .into_iter()
                .map(|p| (p.id, Some((p.scope, p.repo)))),
        );
        all
    })
    .await
    .unwrap_or_default();
    let mut still = std::collections::HashSet::new();
    for (id, at) in missing {
        let tag = match &at {
            None => id.clone(),
            Some((scope, repo)) => format!("{id} ({scope} scope, {})", repo.display()),
        };
        still.insert(tag.clone());
        let market = id
            .split_once('@')
            .map(|(_, m)| m.to_owned())
            .unwrap_or_default();
        // Found since: tried at once, and no longer said to be unknown.
        if notes.contains_key(&tag)
            && (super::sync::known_markets(&dir).contains(&market)
                || super::sync::market_source(&dir, place.cache, &market).is_some())
        {
            notes.remove(&tag);
            tried.remove(&tag);
        }
        if tried
            .get(&tag)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(3600))
        {
            continue;
        }
        tried.insert(tag.clone(), Instant::now());
        let repo = at.as_ref().map(|(_, r)| r.as_path());
        if !super::sync::known_markets(&dir).contains(&market) {
            match super::sync::market_source(&dir, place.cache, &market) {
                Some(src) => match cli.run(&["plugin", "marketplace", "add", &src], None).await {
                    Ok(_) => tracing::info!("share: added plugin marketplace {market}"),
                    Err(e) => tracing::warn!("share: adding plugin marketplace {market}: {e:#}"),
                },
                // Tried anyway (Claude Code may know it without a list entry), and reported
                // while it stays missing.
                None => {
                    let name = repo.and_then(Path::file_name);
                    let note = crate::fleet::proto::LostPlugin {
                        id: id.clone(),
                        repo: name.map(|n| n.to_string_lossy().into_owned()),
                    };
                    if notes.insert(tag.clone(), note).is_none() {
                        tracing::warn!("share: plugin {tag}: no machine knows its marketplace");
                    }
                }
            }
        }
        let mut args = vec!["plugin", "install", id.as_str()];
        if let Some((scope, _)) = &at {
            args.extend(["--scope", scope]);
        }
        match cli.run(&args, repo).await {
            Ok(_) => {
                notes.remove(&tag);
                tracing::info!("share: installed plugin {tag}");
            }
            Err(e) => tracing::warn!("share: installing plugin {tag}: {e:#}"),
        }
    }
    notes.retain(|k, _| still.contains(k));
}

/// pooltime's own plugin, whose hooks and skills go with this agent. Claude Code updates only
/// its own marketplaces' plugins by itself.
pub(super) const OWN_PLUGIN: &str = "pooltime@pooltime";
/// Where its marketplace is.
const OWN_MARKETPLACE: &str = "chrisjenx/pooltime";
const OWN_PLUGIN_EVERY: Duration = Duration::from_secs(24 * 3600);

/// Add [`OWN_PLUGIN`] to the profile of `cli`, as its owner was told. Without it a question of a session
/// can only be answered in that session.
async fn add_own_plugin(cli: &ClaudeCli) {
    for args in [
        &["plugin", "marketplace", "add", OWN_MARKETPLACE][..],
        &["plugin", "install", OWN_PLUGIN, "--scope", "user"],
    ] {
        // The marketplace may be there already: the next step tells.
        match cli.run(args, None).await {
            Ok(_) => tracing::info!("adding plugin {OWN_PLUGIN}: {} done", args[1]),
            Err(e) => tracing::warn!("adding plugin {OWN_PLUGIN}: {e:#}"),
        }
    }
}

/// Bring [`OWN_PLUGIN`] up to date where it is installed for the user: when the agent starts (so
/// after each update of pooltime too) and daily, or hourly while that fails. Sessions started
/// afterwards have it.
async fn keep_own_plugin(cli: &ClaudeCli, tried: &mut std::collections::HashMap<String, Instant>) {
    let (key, done) = (
        format!("update {OWN_PLUGIN}"),
        format!("updated {OWN_PLUGIN}"),
    );
    let within = |key: &str, long: Duration| tried.get(key).is_some_and(|t| t.elapsed() < long);
    if within(&done, OWN_PLUGIN_EVERY)
        || within(&key, Duration::from_secs(3600))
        || !super::share::plugin_installed(&cli.resolved_config_dir(), OWN_PLUGIN)
    {
        return;
    }
    tried.insert(key, Instant::now());
    for args in [
        &["plugin", "marketplace", "update", "pooltime"][..],
        &["plugin", "update", OWN_PLUGIN, "--scope", "user"],
    ] {
        if let Err(e) = cli.run(args, None).await {
            tracing::warn!("share: updating plugin {OWN_PLUGIN}: {e:#}");
            return;
        }
    }
    tried.insert(done, Instant::now());
    tracing::info!("share: plugin {OWN_PLUGIN} is up to date");
}

fn lock(tracker: &Mutex<Tracker>) -> std::sync::MutexGuard<'_, Tracker> {
    tracker.lock().unwrap_or_else(|p| p.into_inner())
}

/// When the next cleanup pass runs after a move ended at `now`: [`CLEANUP_AFTER_MOVE`] later, but
/// with at least [`LOW_DISK_CLEANUP_GAP`] since the last, and never later than it was due.
fn after_move(due: Instant, last: Option<Instant>, now: Instant) -> Instant {
    let soon = now + CLEANUP_AFTER_MOVE;
    due.min(last.map_or(soon, |l| soon.max(l + LOW_DISK_CLEANUP_GAP)))
}

/// Keep the tracker's worktree list and sizes current and run the automatic cleanup. Scans run
/// on blocking threads so a slow disk never delays a report.
async fn resource_loop(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    tracker: &Mutex<Tracker>,
    updates: &super::update::Shared,
    moves: &super::moves::Moves,
) {
    let start = Instant::now();
    let mut next_scan = start;
    let (mut next_others, mut other_worktrees) = (start, Vec::new());
    let mut next_size = start + SIZE_EVERY;
    let mut next_clean = start + FIRST_CLEANUP_AFTER;
    let mut next_subscriptions = start + FIRST_CLEANUP_AFTER;
    let clean_every = Duration::from_secs(cfg.cleanup.interval_minutes.max(1) * 60);
    let mut last_clean: Option<Instant> = None;
    let mut moved = moves.finished();
    let home = crate::config::home_dir();
    let sessions_root = cfg.cleanup.sessions_root_in(home.as_deref());
    lock(tracker).set_sessions_root(sessions_root.clone());
    let gh = cfg
        .cleanup
        .gh
        .then(|| Arc::new(cleanup::prs::Gh::new("gh")));
    let opts = cleanup::Options {
        prs: gh.clone().map(|g| g as Arc<dyn cleanup::prs::PrLookup>),
        sessions_root: sessions_root.clone(),
        temp: cleanup::temp::setup(
            cfg,
            home.as_deref(),
            profiles.all().iter().map(|p| p.dir.clone()).collect(),
            &state_dir(cfg),
        ),
        roots: cfg.project_roots(),
        state_dir: Some(state_dir(cfg)),
        log: Some(cleanup::log::Log::path(&state_dir(cfg))),
    };
    let mut next_measure = start + FIRST_CLEANUP_AFTER;
    let mut measuring: Option<std::sync::mpsc::Receiver<Vec<crate::fleet::proto::DiskUse>>> = None;
    // An earlier agent may have died with temporary files set aside: they go back, whatever the
    // settings say now.
    let mut recover_at = Some(next_clean);
    // Every profile's sessions keep their worktrees.
    let clis = || -> Vec<ClaudeCli> {
        profiles
            .all()
            .iter()
            .filter(|p| p.dir.is_dir())
            .map(|p| p.cli.clone())
            .collect()
    };
    loop {
        // Session events (a merged PR settled, a stop, a removal): their worktrees now.
        let evs = lock(tracker).take_events();
        if !evs.is_empty() && cfg.cleanup.enabled {
            // They come once: not without `gh` because the last pass used up its calls, or had
            // asked right before the merge.
            if let Some(g) = &gh {
                g.new_events();
            }
            let policy = lock(tracker).policy(&cfg.cleanup);
            let pass =
                cleanup::run_events(cfg.repos.clone(), policy, &clis(), evs, opts.clone()).await;
            for e in &pass.errors {
                tracing::warn!("cleanup: {e}");
            }
            let mut t = lock(tracker);
            for (id, note) in pass.notes {
                t.note(&id, note);
            }
            if !pass.removed.is_empty() {
                for c in pass.removed {
                    t.record(c);
                }
                next_scan = Instant::now();
            }
        }
        // A session moved here or away: what it left or brought is looked at soon.
        let over = moves.finished();
        if !over.is_subset(&moved) {
            next_clean = after_move(next_clean, last_clean, Instant::now());
        }
        moved = over;
        // Short of disk: clean now rather than at the next interval.
        let low = crate::config::home_dir()
            .and_then(|h| super::resources::disk_usage(&h))
            .is_some_and(|(free, total)| {
                crate::fleet::server::placement::low_disk_bytes(free, Some(total))
            });
        if low
            && cfg.cleanup.enabled
            && last_clean.is_none_or(|at| at.elapsed() >= LOW_DISK_CLEANUP_GAP)
            && next_clean > Instant::now()
        {
            tracing::info!("free disk is under the low-disk floor: cleaning up now");
            next_clean = Instant::now();
        }
        if Instant::now() >= next_scan {
            // Each profile's commands and skills, from its own folder.
            let (dirs, all) = (
                profiles
                    .all()
                    .iter()
                    .filter(|p| p.dir.is_dir())
                    .map(|p| (p.id.clone(), p.dir.clone()))
                    .collect::<Vec<_>>(),
                cfg.all_repos(),
            );
            let (repos, policy) = (cfg.repos.clone(), lock(tracker).policy(&cfg.cleanup));
            let (roots, mut at) = (opts.roots.clone(), lock(tracker).session_folders());
            let served: Vec<PathBuf> = clis().iter().map(|c| c.resolved_config_dir()).collect();
            let home = home.clone();
            // Those of projects outside the list are only for show here: less often.
            let scan_others = Instant::now() >= next_others;
            if scan_others {
                next_others = Instant::now() + clean_every;
            }
            let mut others = std::mem::take(&mut other_worktrees);
            let (commands, wts) = tokio::join!(
                tokio::task::spawn_blocking(move || {
                    dirs.into_iter()
                        .map(|(id, dir)| (id, crate::fleet::claude::commands::scan(&dir, &all)))
                        .collect::<HashMap<_, _>>()
                }),
                tokio::task::spawn_blocking(move || {
                    let mut wts = cleanup::scan(&repos);
                    if let (true, true) = (scan_others, policy.every_repo) {
                        let used = |home: &PathBuf| cleanup::projects::used(home, &served);
                        at.extend(home.as_ref().map(used).unwrap_or_default());
                        let more = cleanup::projects::find(&roots, &at);
                        others = cleanup::scan_more(&cleanup::other_repos(&repos, &more));
                    }
                    others.retain(|w| w.path.is_dir());
                    wts.extend(others.iter().cloned());
                    (wts, others)
                }),
            );
            if let Ok(c) = commands {
                let mut t = lock(tracker);
                t.set_commands(c.get(&profiles.default().id).cloned().unwrap_or_default());
                t.set_profile_commands(c);
            }
            if let Ok((wts, others)) = wts {
                other_worktrees = others;
                lock(tracker).set_worktrees(wts);
            }
            let full = Instant::now() >= next_size;
            let todo: Vec<_> = lock(tracker)
                .paths()
                .into_iter()
                .filter(|(_, sized)| full || !sized)
                .map(|(p, _)| p)
                .collect();
            if !todo.is_empty() {
                let measured = tokio::task::spawn_blocking(move || {
                    todo.into_iter()
                        .map(|p| {
                            let n = super::resources::dir_size(&p);
                            (p, n)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
                if let Ok(sizes) = measured {
                    lock(tracker).set_sizes(sizes);
                }
            }
            // No-project folders: their sizes for the sessions' rows.
            if let Some(root) = sessions_root.clone() {
                let known = lock(tracker).folder_sizes();
                let measured = tokio::task::spawn_blocking(move || {
                    cleanup::folders::list(&root)
                        .into_iter()
                        .map(|(dir, _)| {
                            let n = match known.get(&dir) {
                                Some(n) if !full => *n,
                                _ => super::resources::dir_size(&dir),
                            };
                            (dir, n)
                        })
                        .collect::<HashMap<_, _>>()
                })
                .await;
                if let Ok(sizes) = measured {
                    lock(tracker).set_folder_sizes(sizes);
                }
            }
            if full {
                next_size = Instant::now() + SIZE_EVERY;
            }
            next_scan = Instant::now() + WORKTREE_SCAN_EVERY;
        }
        // The walk takes minutes: on a thread of its own, which nothing waits for, not even an
        // agent that stops.
        if let Some(m) = &measuring {
            match m.try_recv() {
                Ok(uses) => {
                    lock(tracker).set_disk_use(uses);
                    measuring = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => measuring = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if measuring.is_none() && Instant::now() >= next_measure {
            if let Some(home) = home.clone() {
                let dirs: Vec<_> = profiles.all().iter().map(|p| p.dir.clone()).collect();
                let mut repos: Vec<_> = cfg
                    .all_repos()
                    .values()
                    .filter_map(|p| Path::new(p).canonicalize().ok())
                    .collect();
                repos.sort();
                repos.dedup();
                let policy = lock(tracker).policy(&cfg.cleanup);
                let (tx, rx) = std::sync::mpsc::channel();
                let started =
                    std::thread::Builder::new()
                        .name("disk-use".into())
                        .spawn(move || {
                            let _ =
                                tx.send(cleanup::headroom::measure(&home, &repos, &dirs, &policy));
                        });
                measuring = started.is_ok().then_some(rx);
            }
            next_measure = Instant::now() + DISK_USE_EVERY;
        }
        if recover_at.is_some_and(|at| Instant::now() >= at) {
            recover_at = None;
            let _ = tokio::task::spawn_blocking(cleanup::temp::recover_left).await;
        }
        if cfg.cleanup.enabled && gh.is_some() && Instant::now() >= next_subscriptions {
            // Up to a hundred calls: on a thread of its own, which nothing waits for.
            std::thread::spawn(|| match cleanup::subscriptions::tidy(Path::new("gh")) {
                Ok(0) => {}
                Ok(n) => {
                    tracing::info!("cleanup: {n} event subscriptions of closed pull requests")
                }
                // Not every account has them.
                Err(why) => tracing::debug!("event subscriptions: {why}"),
            });
            next_subscriptions = Instant::now() + SUBSCRIPTIONS_EVERY;
        }
        if cfg.cleanup.enabled && Instant::now() >= next_clean {
            // An update restarts the agent: not while entries are set aside.
            let deletes = opts
                .temp
                .as_ref()
                .is_some_and(|t| t.mode == super::config::CleanupMode::On);
            let _hold = deletes.then(|| updates.command());
            let sizes = lock(tracker).sizes();
            if let Some(g) = &gh {
                g.new_pass();
            }
            let policy = lock(tracker).policy(&cfg.cleanup);
            let pass = cleanup::run_once(
                cfg.repos.clone(),
                policy,
                &clis(),
                sizes,
                false,
                opts.clone(),
            )
            .await;
            for e in &pass.errors {
                tracing::warn!("cleanup: {e}");
            }
            lock(tracker).set_claims(pass.claims);
            if !pass.removed.is_empty() {
                let mut t = lock(tracker);
                for c in pass.removed {
                    t.record(c);
                }
                // Rescan now so removed worktrees leave the report with the cleanup log.
                next_scan = Instant::now();
            }
            next_clean = Instant::now() + clean_every;
            last_clean = Some(Instant::now());
            continue;
        }
        tokio::time::sleep(RESOURCE_TICK).await;
    }
}

/// Post the report. The answer: the fleet's version target (none from an older server), whether
/// the server relays inference, the sessions it has tagged automated, this machine's cleanup times,
/// and what it calls this machine. What it says that this agent doesn't know (an older server's
/// Assistant) is passed over.
async fn post_report(
    link: &Link,
    report: &MachineReport,
) -> anyhow::Result<(
    super::update::Heard,
    Option<super::inference::Heard>,
    Option<Vec<String>>,
    Option<crate::fleet::proto::CleanupTimes>,
    Option<String>,
    Option<Vec<crate::fleet::words::Wanted>>,
)> {
    let resp = link
        .send(
            reqwest::Method::POST,
            "/fleet/v1/report",
            Some(report),
            CALL_TIMEOUT,
        )
        .await?;
    // An older server.
    let status = resp.status();
    if status == reqwest::StatusCode::NO_CONTENT {
        return Ok((
            super::update::Heard::Older,
            super::inference::answer_relays(status, &[]),
            Some(Vec::new()),
            None,
            None,
            None,
        ));
    }
    // The report itself went through: a body that cannot be read says
    // nothing about the fleet's version (the last target stays) or the relay (the route stays).
    match resp.bytes().await {
        Ok(body) => {
            let answer = serde_json::from_slice::<crate::fleet::proto::ReportAnswer>(&body).ok();
            let (name, words) = answer.map(|a| (a.machine, a.words)).unzip();
            Ok((
                super::update::answer_target(&body),
                super::inference::answer_relays(status, &body),
                super::shell_waits::answer_automated(&body),
                super::cleanup::times::answer_times(&body),
                name.flatten(),
                words,
            ))
        }
        Err(_) => Ok((
            super::update::Heard::Unreadable,
            None,
            None,
            None,
            None,
            None,
        )),
    }
}

#[allow(clippy::too_many_arguments)]
async fn command_loop(
    cfg: &AgentConfig,
    profiles: &Arc<ProfileSet>,
    link: &Link,
    resend: &Arc<Notify>,
    refs: &Arc<ClientRefs>,
    ledger: &Arc<Ledger>,
    ports: &Arc<PortWatch>,
    updates: &Arc<super::update::Shared>,
    move_ctx: &Arc<super::moves::MoveCtx>,
    peers: Option<&Arc<super::peers::PeerManager>>,
) {
    let mut backoff = Backoff::new();
    let mut running = JoinSet::new();
    let mut inbox = super::inbox::Inbox::default();
    loop {
        while running.try_join_next().is_some() {}
        let path = format!("/fleet/v1/commands?{}", inbox.query(POLL_WAIT_SECS));
        let polled = async {
            let resp = link
                .send(reqwest::Method::GET, &path, None::<&()>, POLL_TIMEOUT)
                .await?;
            let server_acks = resp.headers().contains_key(ACKS_HEADER);
            let bytes = resp.bytes().await?;
            let cmds =
                serde_json::from_slice::<Vec<QueuedCommand>>(&bytes).context("decode commands")?;
            anyhow::Ok((cmds, server_acks))
        }
        .await;
        match polled {
            Ok((cmds, server_acks)) => {
                backoff.reset();
                for queued in inbox.accept(cmds, server_acks) {
                    let (profiles, cfg) = (profiles.clone(), cfg.clone());
                    let link = link.clone();
                    let (resend, refs, ledger) = (resend.clone(), refs.clone(), ledger.clone());
                    let (ports, mctx) = (ports.clone(), move_ctx.clone());
                    let peers = peers.cloned();
                    let changes = changes_sessions(&queued.command);
                    // An update waits for it (restarting would cut it off).
                    let guard = changes.then(|| updates.command());
                    running.spawn(async move {
                        let _guard = guard;
                        execute(
                            &cfg,
                            &profiles,
                            &link,
                            queued,
                            &refs,
                            &ledger,
                            &ports,
                            &mctx,
                            peers.as_ref(),
                        )
                        .await;
                        // Report the change now instead of on the next tick (a new session's
                        // answer already lists it, but its state comes from the reports).
                        if changes {
                            resend.notify_one();
                        }
                    });
                }
            }
            Err(e) => {
                // 409 means the server has no report of ours (it restarted): send one now.
                if e.to_string().contains("409") {
                    resend.notify_one();
                } else {
                    tracing::warn!("command poll failed: {e:#}");
                }
                backoff.wait_after(&e).await;
            }
        }
    }
}

/// Concurrent transcript pages and file listings on this machine.
static HEAVY_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// Longest a heavy read keeps its place in [`HEAVY_READS`]: under the server's wait for an
/// answer (60 s), so the view hears why rather than a timeout.
const HEAVY_READ_WAIT: Duration = Duration::from_secs(50);

/// Longest a file is waited for. macOS holds the `open` of a file in a folder it guards until
/// someone answers its privacy prompt on that Mac, however long that takes (and a dead network
/// mount may never answer): the view is told so instead of waiting on.
const FILE_READ_WAIT: Duration = Duration::from_secs(20);

/// Run `read` with a place among `reads`, for at most `wait`: one that takes longer is answered
/// with an error and gives its place back, so the reads queued behind it (transcript pages) go on.
async fn heavy_read(
    reads: &tokio::sync::Semaphore,
    wait: Duration,
    machine: &str,
    read: impl std::future::Future<Output = anyhow::Result<CommandResult>>,
) -> anyhow::Result<CommandResult> {
    let _permit = reads.acquire().await;
    tokio::time::timeout(wait, read).await.unwrap_or_else(|_| {
        Err(anyhow!(
            "{machine} did not finish this read in {} s",
            wait.as_secs()
        ))
    })
}

/// `read` on a blocking thread, for at most `wait`: `None` when it takes longer. A read stuck in
/// the kernel can't be cancelled; its thread is left to finish by itself, holding nothing.
async fn read_bounded<T: Send + 'static>(
    wait: Duration,
    read: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let task = tokio::task::spawn_blocking(read);
    match tokio::time::timeout(wait, task).await {
        Ok(Ok(v)) => Some(v),
        Ok(Err(e)) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        // Cancelled: only when the runtime shuts down.
        Ok(Err(_)) | Err(_) => None,
    }
}

/// How long a file read reuses the session list and a session's transcript path: an HTML page's
/// assets come in a burst, and each would otherwise run `claude agents --json --all`.
const FILE_LIST_TTL: Duration = Duration::from_secs(3);
const TRANSCRIPT_PATH_TTL: Duration = Duration::from_secs(60);
/// How long a session id without a transcript here is remembered as such.
const NO_TRANSCRIPT_TTL: Duration = Duration::from_secs(5);
/// By Claude config dir (and session id).
type FileSessions = HashMap<PathBuf, (Instant, Vec<crate::fleet::proto::SessionInfo>)>;
static FILE_SESSIONS: std::sync::LazyLock<Mutex<FileSessions>> =
    std::sync::LazyLock::new(Default::default);
/// By Claude config dir and session id: when found, the transcript, and its job file with when
/// that was last written (a resume that moves the transcript rewrites it).
type TranscriptPaths = HashMap<(PathBuf, String), (Instant, Option<PathBuf>, Option<JobStamp>)>;
type JobStamp = (PathBuf, Option<std::time::SystemTime>);
static TRANSCRIPT_PATHS: std::sync::LazyLock<Mutex<TranscriptPaths>> =
    std::sync::LazyLock::new(Default::default);

fn job_stamp(state_file: PathBuf) -> JobStamp {
    let at = std::fs::metadata(&state_file)
        .and_then(|m| m.modified())
        .ok();
    (state_file, at)
}

/// The sessions this machine reports, as listed at most [`FILE_LIST_TTL`] ago.
async fn sessions_for_files(
    cli: &ClaudeCli,
) -> anyhow::Result<Vec<crate::fleet::proto::SessionInfo>> {
    let key = cli.resolved_config_dir();
    {
        let c = FILE_SESSIONS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, list)) = c.get(&key) {
            if at.elapsed() < FILE_LIST_TTL {
                return Ok(list.clone());
            }
        }
    }
    let list = cli.list_without_prs().await?;
    let mut c = FILE_SESSIONS.lock().unwrap_or_else(|p| p.into_inner());
    c.retain(|_, (at, _)| at.elapsed() < FILE_LIST_TTL);
    c.insert(key, (Instant::now(), list.clone()));
    Ok(list)
}

/// The transcript of `session_id`, as found at most [`TRANSCRIPT_PATH_TTL`] ago (while it is
/// still there and its job file is unchanged), or `None` when this machine has none
/// (remembered for [`NO_TRANSCRIPT_TTL`], so an unknown id doesn't list the sessions on every
/// request).
async fn transcript_for_files(cli: &ClaudeCli, session_id: &str) -> Option<PathBuf> {
    let dir = cli.resolved_config_dir();
    let key = (dir.clone(), session_id.to_owned());
    let fresh = |at: &Instant, path: &Option<PathBuf>, job: &Option<JobStamp>| match path {
        Some(p) => {
            at.elapsed() < TRANSCRIPT_PATH_TTL
                && p.is_file()
                && job
                    .as_ref()
                    .is_none_or(|(f, when)| job_stamp(f.clone()).1 == *when)
        }
        None => at.elapsed() < NO_TRANSCRIPT_TTL,
    };
    {
        let c = TRANSCRIPT_PATHS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, path, job)) = c.get(&key) {
            if fresh(at, path, job) {
                return path.clone();
            }
        }
    }
    let job = cli.session_job(session_id).await.ok().flatten();
    let sid = session_id.to_owned();
    let (path, stamp) = tokio::task::spawn_blocking(move || {
        let stamp = job
            .as_deref()
            .and_then(|j| crate::fleet::claude::jobfiles::job_path(&dir, j))
            .map(|d| job_stamp(d.join("state.json")));
        let path = crate::fleet::claude::transcript::job_transcript(&dir, job.as_deref(), &sid);
        (path, stamp)
    })
    .await
    .unwrap_or((None, None));
    let mut c = TRANSCRIPT_PATHS.lock().unwrap_or_else(|p| p.into_inner());
    c.retain(|_, (at, path, job)| fresh(at, path, job));
    if c.len() < 256 {
        c.insert(key, (Instant::now(), path.clone(), stamp));
    }
    path
}

#[allow(clippy::too_many_arguments)]
async fn execute(
    cfg: &AgentConfig,
    profiles: &Arc<ProfileSet>,
    link: &Link,
    queued: QueuedCommand,
    refs: &ClientRefs,
    ledger: &Ledger,
    ports: &PortWatch,
    move_ctx: &Arc<super::moves::MoveCtx>,
    peers: Option<&Arc<super::peers::PeerManager>>,
) {
    // A dispatch or reply runs once even when handed out again after a restart, or to a second
    // agent process on this home; a finished one is answered again as before.
    let once = matches!(
        queued.command,
        Command::Dispatch { .. }
            | Command::Reply { .. }
            | Command::Answer { .. }
            | Command::ReplyAfter { .. }
            | Command::CloseDialog { .. }
            | Command::AnswerPrompt { .. }
            | Command::SetModel { .. }
            | Command::Tune { .. }
            | Command::Respawn { .. }
            | Command::ReadOnly { .. }
            | Command::Rewind { dry_run: false, .. }
            | Command::FetchUpload { .. }
            | Command::RunCheck { .. }
            | Command::ReadScript { .. }
    );
    // A file create or read: too small to move off this thread.
    let claim = if once {
        ledger.claim(&queued.id)
    } else {
        Claim::Run
    };
    let result = match claim {
        Claim::Run => run_command(cfg, profiles, link, &queued, refs, ports, move_ctx, peers).await,
        Claim::Done(result) => {
            tracing::info!(command = %queued.id, "command already ran: sending its answer again");
            // After a restart the refs are gone: put this start's back on its session.
            if let (
                Command::Dispatch {
                    client_ref: Some(r),
                    ..
                },
                true,
                Some(job),
            ) = (&queued.command, result.ok, result.job_id.as_deref())
            {
                refs.add(dispatch_profile(profiles, &queued.command), job, r);
            }
            *result
        }
        Claim::Running => {
            tracing::info!(command = %queued.id, "command already running: not starting it again");
            return;
        }
        // Running it again could start a second session: say so instead.
        Claim::Interrupted => {
            tracing::warn!(command = %queued.id, "command was interrupted: not running it again");
            CommandResult::err(format!(
                "{INTERRUPTED} (the agent stopped while running it): check the list before \
                     trying again"
            ))
        }
    };
    if once {
        ledger.record(&queued.id, &result);
    }
    // Only the answer is sent again from here on: the command has run (and a dispatch or reply
    // is in the ledger).
    let path = format!("/fleet/v1/commands/{}/result", queued.id);
    let _turn = RESULT_SENDS.acquire().await;
    let sent = deliver(|| async {
        link.send(reqwest::Method::POST, &path, Some(&result), CALL_TIMEOUT)
            .await
            .map(drop)
    })
    .await;
    if let Err(e) = sent {
        tracing::warn!("could not return result of {}: {e:#}", queued.id);
    }
}

/// Make `post` until it succeeds: again after a rate limit (429), a 5xx or no connection, after
/// the server's `Retry-After` or else a doubling wait, for at most [`RESULT_GIVE_UP`]. Any other
/// answer is final (a 404 or 410: the view stopped waiting or the command expired).
async fn deliver<F, Fut>(mut post: F) -> anyhow::Result<()>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let start = tokio::time::Instant::now();
    let mut wait = RESULT_WAIT_START;
    loop {
        let e = match post().await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        let Some(asked) = retry::retryable(&e) else {
            return Err(e);
        };
        let pause = asked.unwrap_or(wait);
        if start.elapsed() + pause > RESULT_GIVE_UP {
            return Err(e.context("gave up sending it again"));
        }
        tracing::debug!("result not taken ({e:#}); sending it again in {pause:?}");
        tokio::time::sleep(pause).await;
        wait = (wait * 2).min(RESULT_WAIT_MAX);
    }
}

/// Whether the process that session `session` ran in when a restart of it was asked for, with
/// outcome `done`, has ended. In doubt it has: a hook of a process that is gone would stay for good.
async fn process_ended(
    profiles: &ProfileSet,
    session: &str,
    done: &anyhow::Result<CommandResult>,
) -> bool {
    use crate::fleet::proto::model_change::AFTER_TURN;
    match done {
        Ok(r) => r.model_change.as_deref() != Some(AFTER_TURN),
        // Refused, or stopped and not started again.
        Err(_) => match profiles.route(session).await {
            Ok(p) => !matches!(p.cli.session_row(session).await, Ok((_, true))),
            Err(_) => true,
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_command(
    cfg: &AgentConfig,
    profiles: &Arc<ProfileSet>,
    link: &Link,
    queued: &QueuedCommand,
    refs: &ClientRefs,
    ports: &PortWatch,
    move_ctx: &Arc<super::moves::MoveCtx>,
    peers: Option<&Arc<super::peers::PeerManager>>,
) -> CommandResult {
    let started = Instant::now();
    // A view may name a resumed session by another of its ids: act on the one reported.
    let canonical = canonical_command(profiles, &queued.command).await;
    let command = canonical.as_ref().unwrap_or(&queued.command);
    // These end the session's process: its prompts are its own again first.
    if let (Command::Stop { .. } | Command::Remove { .. }, Some(session)) =
        (command, session_of(command))
    {
        profiles.prompts().let_go(session, false);
    }
    // Removing it can take its transcript.
    if let Command::Remove { session_id } | Command::RemoveFinished { session_id, .. } = command {
        profiles.words().last(link, session_id).await;
    }
    // Those of the process a restart would end: one it starts may have a prompt of its own soon.
    let hooks = session_of(command).map(|s| profiles.prompts().hooks_of(s));
    let result = match command {
        Command::OpenTunnel { id, port, any_port } => {
            open_tunnel(cfg, link, ports, id, *port, *any_port).await
        }
        command @ (Command::Peers { .. } | Command::PeerDeliver { .. }) => {
            peer_command(cfg, peers, command).await
        }
        Command::OpenAttach { id } => open_attach(cfg, link, profiles, id).await,
        Command::OpenShell { id, from } => open_shell(cfg, link, id, from).await,
        Command::TranscriptWatch {
            session_id,
            after,
            lease_secs,
        } => match profiles.route(session_id).await {
            // Posted under the id the view watches (its stream on the server is keyed by it).
            Ok(p) => {
                let watched = session_of(&queued.command).unwrap_or(session_id);
                let ids = WatchIds {
                    watched,
                    session: session_id,
                };
                watch_transcript(&p.cli, link, ids, *after, *lease_secs).await
            }
            Err(e) => Err(e),
        },
        Command::FetchUpload {
            upload_id,
            session_id,
            name,
            size,
            sha256,
        } => {
            let up = Upload {
                id: upload_id,
                name,
                size: *size,
                sha256,
            };
            fetch_upload(cfg, profiles, link, session_id, &up).await
        }
        command @ (Command::MoveStart { .. }
        | Command::MoveUnpack { .. }
        | Command::MoveGo { .. }
        | Command::MoveFinish { .. }
        | Command::MoveAbort { .. }
        | Command::MoveSurvey { .. }
        | Command::MoveCheck { .. }
        | Command::MoveGitPush { .. }
        | Command::MoveGitPushed { .. }) => run_move(profiles, move_ctx, command).await,
        // File reads (transcript pages scan up to 16 MiB, file lists walk a tree) are limited to
        // a few at a time, however many views ask, and none keeps its place for long: one that
        // hangs must not hold up every transcript on this machine.
        command @ (Command::Transcript { .. }
        | Command::ReadFile {
            session_id: Some(_),
            ..
        }
        | Command::ListFiles { .. }
        | Command::RewindPoints { .. }
        | Command::Rewind { dry_run: true, .. }) => {
            heavy_read(
                &HEAVY_READS,
                HEAVY_READ_WAIT,
                &cfg.machine,
                handle(cfg, profiles, link.mcp_base(), command),
            )
            .await
        }
        // These put the address into the session's flags, where nothing moves it later.
        command @ (Command::Dispatch {
            read_only: true, ..
        }
        | Command::ReadOnly { on: true, .. }) => {
            handle(cfg, profiles, link.mcp_base_settled().await, command).await
        }
        command => handle(cfg, profiles, link.mcp_base(), command).await,
    };
    // These restart it, but not one that stands at a prompt: its hooks go only once it is sure that
    // the process ended. A move lets them go where it stops the session.
    if let (
        Command::SetModel { .. } | Command::Respawn { .. } | Command::Rewind { dry_run: false, .. },
        Some(session),
    ) = (command, session_of(command))
    {
        if process_ended(profiles, session, &result).await {
            profiles.prompts().let_go_these(&hooks.unwrap_or_default());
        }
    }
    let mut result = match result {
        Ok(r) => r,
        Err(e) => CommandResult::err(format!("{e:#}")),
    };
    if let Command::Dispatch {
        client_ref: Some(r),
        ..
    } = &queued.command
    {
        if let (true, Some(job)) = (result.ok, result.job_id.as_deref()) {
            refs.add(dispatch_profile(profiles, &queued.command), job, r);
            if let Some(s) = &mut result.session {
                s.client_ref = Some(r.clone());
            }
        }
    }
    tracing::info!(
        command = %queued.id,
        kind = kind_of(&queued.command),
        target = %target_of(&queued.command),
        ok = result.ok,
        error = result.error.as_deref().unwrap_or(""),
        took_ms = started.elapsed().as_millis() as u64,
        "command done"
    );
    result
}

/// Open a tunnel to `port`, re-checking now that a session here owns it (the server's view
/// may be stale) unless any port is asked for and allowed.
async fn open_tunnel(
    cfg: &AgentConfig,
    link: &Link,
    ports: &PortWatch,
    id: &str,
    port: u16,
    any_port: bool,
) -> anyhow::Result<CommandResult> {
    // A place first: past the limit, nothing is scanned or connected.
    let place = link.tunnels.take(&cfg.machine)?;
    let owned = if cfg.tunnel.enabled && !(any_port && cfg.tunnel.any_port) {
        let home = crate::config::home_dir().unwrap_or_default();
        ports.owned_now(&home).await
    } else {
        Default::default()
    };
    let dialer = link
        .dialer
        .as_ref()
        .context("this agent can't dial its server's websockets")?;
    crate::fleet::tunnel::agent::open(cfg, dialer, id, port, any_port, &owned, place).await?;
    Ok(CommandResult {
        ok: true,
        ..Default::default()
    })
}

/// Open attach stream `id` (a view opening one of this machine's sessions): refused when
/// `[attach]` is off or [`MAX_ATTACHES`] are open; ok once its websocket is.
async fn open_attach(
    cfg: &AgentConfig,
    link: &Link,
    profiles: &Arc<ProfileSet>,
    id: &str,
) -> anyhow::Result<CommandResult> {
    if !cfg.attach.enabled {
        bail!(
            "opening sessions through the server is off on {}",
            cfg.machine
        );
    }
    let place = link.attaches.take(&cfg.machine).map_err(|_| {
        anyhow::anyhow!(
            "{} already has {MAX_ATTACHES} sessions open through the server; close some and \
             try again",
            cfg.machine
        )
    })?;
    let dialer = link
        .dialer
        .as_ref()
        .context("this agent can't dial its server's websockets")?;
    crate::fleet::attach::host::open(&cfg.machine, dialer, id, profiles.clone(), place).await?;
    Ok(CommandResult {
        ok: true,
        ..Default::default()
    })
}

/// Run this agent's SSH server for connection `id` (from `from`), through the server.
async fn open_shell(
    cfg: &AgentConfig,
    link: &Link,
    id: &str,
    from: &str,
) -> anyhow::Result<CommandResult> {
    let dialer = link
        .dialer
        .as_ref()
        .context("this agent can't dial its server's websockets")?;
    link.shells.open(cfg, dialer, id, from).await?;
    Ok(CommandResult {
        ok: true,
        ..Default::default()
    })
}

/// An upload to fetch ([`Command::FetchUpload`]).
struct Upload<'a> {
    id: &'a str,
    name: &'a str,
    size: u64,
    sha256: &'a str,
}

/// Whether this agent takes an upload of `size` bytes.
fn fetch_allowed(cfg: &AgentConfig, size: u64) -> anyhow::Result<()> {
    if !cfg.uploads.enabled {
        bail!(
            "uploads are turned off on {} (`[uploads] enabled = false` in agent.toml)",
            cfg.machine
        );
    }
    if size > crate::fleet::proto::MAX_UPLOAD_BYTES {
        bail!(
            "the file is over {} MiB",
            crate::fleet::proto::MAX_UPLOAD_BYTES >> 20
        );
    }
    Ok(())
}

/// Fetch an upload from the server into `<session folder>/.pooltime-uploads/`, picking up after a
/// cut connection with a range; answer its path relative to the session's folder.
async fn fetch_upload(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    link: &Link,
    session_id: &str,
    up: &Upload<'_>,
) -> anyhow::Result<CommandResult> {
    fetch_allowed(cfg, up.size)?;
    let p = profiles.route(session_id).await?;
    let sessions = sessions_for_files(&p.cli).await?;
    let s = sessions
        .iter()
        .find(|s| s.session_id == session_id)
        .ok_or_else(|| anyhow!("unknown session {session_id}"))?;
    // Where the session runs now (a worktree, say), where its paths are relative to.
    let folder = PathBuf::from(if s.cwd.is_empty() {
        &s.project_dir
    } else {
        &s.cwd
    });
    let size = up.size;
    let mut incoming = tokio::task::spawn_blocking(move || {
        super::uploads::Incoming::begin(&folder, size, SystemTime::now())
    })
    .await??;
    super::moves::transfer::fetch_content(link, up.id, up.size, &mut incoming, &mut |_, _| {})
        .await?;
    let (name, sha) = (up.name.to_owned(), up.sha256.to_owned());
    let rel = tokio::task::spawn_blocking(move || incoming.finish(&name, &sha)).await??;
    Ok(CommandResult {
        ok: true,
        session_id: Some(session_id.to_owned()),
        path: Some(rel),
        ..Default::default()
    })
}

/// The folders (`cwd` and the one each started in) of the sessions working or blocked now.
fn running_folders(sessions: &[crate::fleet::proto::SessionInfo]) -> Vec<String> {
    sessions
        .iter()
        .filter(|s| {
            matches!(
                s.state,
                crate::fleet::proto::SessionState::Working
                    | crate::fleet::proto::SessionState::Blocked
            )
        })
        .flat_map(|s| [s.cwd.clone(), s.project_dir.clone()])
        .collect()
}

/// Start (or report again) a move's step: each command only starts its driver, whose progress
/// goes out in the reports; a command for a step done already answers ok again. A refusal goes
/// to the server as the move's error: it names no path there (this agent's log has it whole).
async fn run_move(
    profiles: &ProfileSet,
    ctx: &Arc<super::moves::MoveCtx>,
    command: &Command,
) -> anyhow::Result<CommandResult> {
    run_move_step(profiles, ctx, command).await.map_err(|e| {
        let full = format!("{e:#}");
        let note = super::moves::server_note(&full);
        if note != full {
            tracing::warn!(error = %full, "a move command was refused");
        }
        anyhow::anyhow!(note)
    })
}

async fn run_move_step(
    profiles: &ProfileSet,
    ctx: &Arc<super::moves::MoveCtx>,
    command: &Command,
) -> anyhow::Result<CommandResult> {
    use super::moves::{check, source, target};
    let session = match command {
        // Checks only read: answered at once.
        Command::MoveSurvey {
            move_id,
            session_id,
            to,
            rsync,
            tree,
            git,
            ..
        } => {
            let p = profiles.route(session_id).await?;
            let cmd = check::SurveyCmd {
                move_id: move_id.clone(),
                session_id: session_id.clone(),
                to: to.clone(),
                rsync: *rsync,
                tree: *tree,
                git: *git,
            };
            let survey = check::survey_once(ctx, &p.id, move_id, cmd).await;
            return Ok(CommandResult {
                ok: true,
                session_id: Some(session_id.clone()),
                move_survey: Some(survey),
                ..Default::default()
            });
        }
        Command::MoveCheck {
            move_id,
            session_id,
            from,
            profile,
            repo,
            clone,
            survey,
            rsync,
            tree,
            git,
            ..
        } => {
            let cmd = check::CheckCmd {
                move_id: move_id.clone(),
                session_id: session_id.clone(),
                from: from.clone(),
                profile: profile.clone(),
                repo: repo.clone(),
                clone: clone.clone(),
                survey: survey.clone(),
                rsync: *rsync,
                tree: *tree,
                git: *git,
            };
            return Ok(CommandResult {
                ok: true,
                move_check: Some(check::check_once(ctx, move_id, cmd).await),
                ..Default::default()
            });
        }
        Command::MoveStart {
            move_id,
            session_id,
            to,
            force,
            rsync,
            tree,
            git,
        } => {
            let p = profiles.route(session_id).await?;
            if p.cli.only_reads(session_id).await? {
                bail!(crate::fleet::claude::read_only::REFUSES_MOVE);
            }
            let cmd = source::StartCmd {
                move_id: move_id.clone(),
                session_id: session_id.clone(),
                to: to.clone(),
                force: *force,
                rsync: *rsync,
                tree: *tree,
                git: git.clone(),
            };
            source::start(ctx, &p.id, cmd)?;
            Some(session_id.clone())
        }
        Command::MoveUnpack {
            move_id,
            session_id,
            from,
            pack,
            name,
            model,
            profile,
            repo,
            clone,
        } => {
            let cmd = target::UnpackCmd {
                move_id: move_id.clone(),
                session_id: session_id.clone(),
                from: from.clone(),
                pack: pack.clone(),
                name: name.clone(),
                model: model.clone(),
                profile: profile.clone(),
                repo: repo.clone(),
                clone: clone.clone(),
            };
            target::unpack(ctx, cmd)?;
            Some(session_id.clone())
        }
        Command::MoveGo { move_id } => {
            target::go(ctx, move_id)?;
            None
        }
        Command::MoveFinish { move_id } => {
            super::moves::finish(ctx, move_id)?;
            None
        }
        Command::MoveAbort { move_id, reason } => {
            super::moves::abort_because(ctx, move_id, reason.as_deref())?;
            None
        }
        Command::MoveGitPush { move_id } => {
            source::git_push(ctx, move_id)?;
            None
        }
        Command::MoveGitPushed { move_id, answer } => {
            target::git_pushed(ctx, move_id, answer)?;
            None
        }
        _ => bail!("not a move command"),
    };
    Ok(CommandResult {
        ok: true,
        session_id: session,
        ..Default::default()
    })
}

/// Whether Claude Code can call the fleet server's tools at `mcp_base` ([`Link::mcp_base`]). The server
/// itself only where its certificate is one that the system trusts (an end-to-end test hands Claude Code
/// the certificate). A machine that is its own fleet has no such server: there only through the relay.
fn claude_reaches_server(cfg: &AgentConfig, mcp_base: &str) -> bool {
    !cfg.trust.is_pinned()
        || crate::config::thread_home_is_set()
        || cfg.alone && cfg.inference.relay && mcp_base == cfg.inference.relay_url()
}

/// The flags of a session of `profile` that can only read, and has the fleet's own tools.
fn read_only_flags(cfg: &AgentConfig, server: &str, profile: &str) -> anyhow::Result<Vec<String>> {
    let home = crate::config::home_dir().unwrap_or_default();
    let bin = super::sync::find_pooltime(&home)
        .context("no pooltime binary found for Claude Code's headersHelper")?;
    let helper = super::mcp::header_command(&bin, &state_dir(cfg));
    let entry = super::mcp::fleet_entry(server, profile, &helper);
    Ok(crate::fleet::claude::read_only::flags(
        super::mcp::FLEET_MCP_NAME,
        entry,
    ))
}

/// The profile a dispatch starts in: the one it names, else the default.
fn dispatch_profile<'a>(profiles: &'a ProfileSet, command: &'a Command) -> &'a str {
    match command {
        Command::Dispatch {
            profile: Some(p), ..
        } => p,
        _ => &profiles.default().id,
    }
}

/// Start (or extend) the live tail of a session's transcript; entries go to
/// `/fleet/v1/transcript/{session_id}` until the lease runs out.
/// The ids of a watched session: the one the view watches (posts go under it) and the one this
/// agent reports it under (its transcript file is remembered by it).
struct WatchIds<'a> {
    watched: &'a str,
    session: &'a str,
}

async fn watch_transcript(
    cli: &ClaudeCli,
    link: &Link,
    ids: WatchIds<'_>,
    after: u64,
    lease_secs: u32,
) -> anyhow::Result<CommandResult> {
    let session_id = ids.watched;
    if !super::tail::lease(session_id, lease_secs, Instant::now()) {
        return Ok(done(session_id));
    }
    let main = match cli.transcript_file(session_id, None).await {
        Ok(p) => p,
        Err(e) => {
            super::tail::release(session_id);
            return Err(e);
        }
    };
    // The session keeps its id when a resume or compaction moves its transcript: the tail
    // follows the file its job file names (and keeps the one it has while that file can't be
    // read).
    let job = cli.session_job(session_id).await.ok().flatten();
    let (dir, sid, key) = (
        cli.resolved_config_dir(),
        session_id.to_owned(),
        ids.session.to_owned(),
    );
    let locate: super::tail::Locate = Arc::new(move || {
        let p = crate::fleet::claude::peek::named_transcript(&dir, job.as_deref()?, &sid)?;
        super::tail::note_file(&key, &p);
        Some(p)
    });
    let link = link.clone();
    let path = format!("/fleet/v1/transcript/{session_id}");
    // `after` is an offset into the file the view read: a reset if that was another one.
    let cursor = super::tail::start_cursor(ids.session, main, after);
    let tail = tokio::spawn(super::tail::run_following(
        session_id.to_owned(),
        cursor,
        move |push| {
            let (link, path) = (link.clone(), path.clone());
            async move {
                match link
                    .send(reqwest::Method::POST, &path, Some(&push), CALL_TIMEOUT)
                    .await
                {
                    Ok(_) => true,
                    Err(e) => {
                        tracing::debug!("transcript push failed: {e:#}");
                        false
                    }
                }
            }
        },
        locate,
    ));
    // A tail that dies (a panic) gives its lease up, so the next renewal starts a new one.
    let sid = session_id.to_owned();
    tokio::spawn(async move {
        if tail.await.is_err() {
            super::tail::release(&sid);
        }
    });
    Ok(done(session_id))
}

/// Run `command`. Every command naming a session acts in that session's profile, found by
/// [`ProfileSet::route`] (an unknown session is an error, never the default profile); a
/// dispatch starts in the profile it names, else the default. A session that can only read reaches
/// the fleet's own tools at `mcp_base`.
async fn handle(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    mcp_base: &str,
    command: &Command,
) -> anyhow::Result<CommandResult> {
    let routed = match session_of(command) {
        Some(sid) => Some(profiles.route(sid).await?),
        None => None,
    };
    let default = profiles.default();
    let cli = &routed.unwrap_or(default).cli;
    match command {
        Command::Dispatch {
            repo,
            name,
            prompt,
            subdir,
            images,
            model,
            profile,
            clone,
            folder,
            effort,
            read_only,
            prepare,
            ..
        } => {
            let p = match profile.as_deref() {
                Some(id) => profiles
                    .get(id)
                    .ok_or_else(|| anyhow!("profile {id} isn't served on {}", cfg.machine))?,
                None => default,
            };
            // Serving one profile, Claude Code makes its folder, as before profiles; with
            // several, a profile whose folder is gone is not started in.
            if profiles.all().len() > 1 && !p.dir.is_dir() {
                bail!(
                    "profile {} is missing on {} (no folder {})",
                    p.id,
                    cfg.machine,
                    p.dir.display()
                );
            }
            let state = state_dir(cfg);
            let (dir, prompt) = if *folder {
                // No project: a new folder of the session's own, trusted in its profile (as a
                // clone is), cleaned up after the session is done with it.
                let home = crate::config::home_dir().context("no home folder")?;
                let root = cfg
                    .cleanup
                    .sessions_root_in(Some(&home))
                    .context("[cleanup] sessions_root must be absolute or under ~/")?;
                let (n, pid) = (name.clone(), p.id.clone());
                let dir = tokio::task::spawn_blocking(move || {
                    super::cleanup::folders::create(&root, &n, &pid, SystemTime::now())
                })
                .await
                .context("folder creation panicked")??;
                let file = super::trust::claude_json(&p.dir, &home);
                super::trust::grant_for_start(file, &state, &p.id, dir.clone()).await?;
                let prompt = super::images::attach(&super::images::dir(), prompt, images)?;
                (dir, prompt)
            } else {
                let mut repos = cfg.all_repos();
                if !repos.contains_key(repo) {
                    if let Some(project) = clone {
                        let dir = match super::clone::clone(
                            &cfg.clone_root(),
                            project,
                            super::clone::START_BUDGET,
                        )
                        .await
                        {
                            Ok(dir) => dir,
                            // Nothing started: the server may start it where a copy is.
                            Err(e) => {
                                return Ok(CommandResult {
                                    clone_failed: true,
                                    ..CommandResult::err(format!("{e:#}"))
                                })
                            }
                        };
                        super::clone::remember(&state, &dir)?;
                        repos.insert(repo.clone(), dir.to_string_lossy().into_owned());
                    }
                }
                let dir = repos
                    .get(repo)
                    .ok_or_else(|| anyhow!("unknown repo {repo} on {}", cfg.machine))?;
                if !Path::new(dir).is_dir() {
                    bail!("repo {repo} is not at {dir} on {}", cfg.machine);
                }
                // A repo the agent cloned because a session was asked for in it: Claude Code
                // refuses an untrusted folder, and nobody is at this machine to accept the prompt.
                // Trusted in the profile the session starts in, on the agent's own account (never
                // synced as the owner's).
                if super::clone::is_ours(&state, Path::new(dir)) {
                    let home = crate::config::home_dir().unwrap_or_default();
                    let file = super::trust::claude_json(&p.dir, &home);
                    let root = super::sync::main_root(Path::new(dir), None);
                    super::trust::grant_for_start(file, &state, &p.id, root).await?;
                }
                let dir = start_dir(Path::new(dir), subdir.as_deref()).ok_or_else(|| {
                    anyhow!(
                        "no folder {repo}/{} on {}",
                        subdir.as_deref().unwrap_or(""),
                        cfg.machine
                    )
                })?;
                let prompt = super::images::attach(&super::images::dir(), prompt, images)?;
                // A repo new here (just cloned, say) gets the pool line beside its own status line
                // before its first session starts.
                if let Some(home) = crate::config::home_dir() {
                    let (prof, repo_dir) = (
                        crate::claude_code::Profile::from_dir(&p.dir, &home),
                        PathBuf::from(repos.get(repo).expect("checked above")),
                    );
                    let _ = tokio::task::spawn_blocking(move || {
                        crate::claude_code::repo_statusline::refresh_dir(&prof, &home, &repo_dir)
                    })
                    .await;
                }
                (dir, prompt)
            };
            if prepare.is_some() && !*read_only {
                bail!("only an assistant that can only read starts with something prepared");
            }
            let only = match read_only {
                true if !claude_reaches_server(cfg, mcp_base) && cfg.alone => bail!(
                    "{}", crate::fleet::setup::relay_gone(cfg.inference.port)
                ),
                true if !claude_reaches_server(cfg, mcp_base) => bail!(
                    "an assistant can't be set up here: Claude Code reaches the fleet server only at a public \
                     https URL, and this machine has it pinned (pooltime server join-url URL --trust \
                     system, then join again)"
                ),
                true => Some(read_only_flags(cfg, mcp_base, &p.id)?),
                false => None,
            };
            if let Some(folder) = prepare.as_ref().and_then(|p| p.trust.as_deref()) {
                let home = crate::config::home_dir().unwrap_or_default();
                let (dir, folder, profile) = (dir.clone(), folder.to_owned(), p.dir.clone());
                let (state, id) = (state.clone(), p.id.clone());
                tokio::task::spawn_blocking(move || {
                    super::setup::trust(&dir, &folder, &profile, &home, &state, &id)
                })
                .await
                .context("trusting the folder panicked")??;
            }
            let d = p
                .cli
                .dispatch_as(
                    &dir,
                    name,
                    &prompt,
                    model.as_deref(),
                    effort.as_deref(),
                    only,
                )
                .await?;
            if *folder {
                if let Err(e) = super::cleanup::folders::set_session(&dir, &d.session_id) {
                    tracing::warn!(folder = %dir.display(), "session folder marker: {e:#}");
                }
            }
            // Commands for it route here before a listing shows it.
            profiles.record(&d.session_id, &p.id);
            if prepare.as_ref().is_some_and(|p| p.plugin) {
                // It only reads for now, which takes no plugin: nothing waits for it.
                let cli = p.cli.clone();
                tokio::spawn(async move { add_own_plugin(&cli).await });
            }
            let session = d.session.map(|mut s| {
                s.profile = Some(p.id.clone());
                s.profile_label = Some(p.label.clone());
                s.attach_cmd = Some(p.attach_cmd.clone());
                s
            });
            Ok(CommandResult {
                ok: true,
                job_id: Some(d.job_id),
                session_id: Some(d.session_id),
                session,
                ..Default::default()
            })
        }
        Command::Stop { session_id } => {
            cli.stop_session(session_id).await?;
            Ok(done(session_id))
        }
        Command::Remove { session_id } | Command::RemoveFinished { session_id, .. } => {
            if let Command::RemoveFinished { finished_at, .. } = command {
                let refused = cli
                    .remove_finished_session(session_id, *finished_at)
                    .await?;
                if let Some(why) = refused {
                    return Ok(CommandResult {
                        refused: true,
                        ..CommandResult::err(why)
                    });
                }
            } else {
                cli.remove_session(session_id).await?;
            }
            // Its no-project folder (if it had one) goes with the next pass.
            if let Some(root) = cfg
                .cleanup
                .sessions_root_in(crate::config::home_dir().as_deref())
            {
                super::cleanup::folders::mark_removed(&root, session_id, crate::util::now_ms());
            }
            Ok(done(session_id))
        }
        Command::Pin { session_id, pinned } => {
            cli.pin_session(session_id, *pinned).await?;
            Ok(done(session_id))
        }
        Command::Rename { session_id, name } => {
            cli.rename_session(session_id, name).await?;
            Ok(done(session_id))
        }
        Command::SetOrder { session_id, order } => {
            cli.set_session_order(session_id, *order).await?;
            Ok(done(session_id))
        }
        Command::Reply {
            session_id,
            text,
            images,
            dialog,
            send_id,
            tried_ms_ago,
        } => {
            let reply = super::replies::Outgoing {
                cli,
                dialogs: profiles.dialogs(),
                prompts: profiles.prompts(),
                session: session_id,
                text,
                images,
                dialog: dialog.as_deref(),
                image_dir: super::images::dir(),
            };
            let note = reply
                .deliver(&state_dir(cfg), send_id.as_deref(), *tried_ms_ago)
                .await?;
            Ok(CommandResult {
                error: note,
                ..done(session_id)
            })
        }
        Command::Answer {
            session_id,
            dialog,
            answers,
            images,
            send_id,
            tried_ms_ago,
            text,
            one_text,
            shown,
        } => {
            let answers = super::replies::Answers {
                cli,
                text: text.as_deref(),
                dialogs: profiles.dialogs(),
                session: session_id,
                dialog,
                answers,
                images,
                image_dir: super::images::dir(),
                one_text: *one_text,
                shown: shown.as_deref(),
            };
            let r = answers
                .deliver(&state_dir(cfg), send_id.as_deref(), *tried_ms_ago)
                .await;
            tracing::info!(
                session = %session_id,
                outcome = if r.ok { "ok" } else { r.error.as_deref().unwrap_or("failed") },
                "answer to a dialog"
            );
            if r.ok {
                crate::fleet::claude::model::note_reply(session_id);
            }
            Ok(CommandResult {
                session_id: Some(session_id.clone()),
                ..r
            })
        }
        Command::ReplyAfter {
            session_id,
            after,
            answer,
            send_id,
            tried_ms_ago,
        } => {
            let following = super::replies::Following {
                cli,
                dialogs: profiles.dialogs(),
                prompts: profiles.prompts(),
                session: session_id,
                after,
                answer,
            };
            let r = following
                .deliver(&state_dir(cfg), send_id, *tried_ms_ago)
                .await;
            tracing::info!(
                session = %session_id,
                outcome = if r.ok { "ok" } else { r.error.as_deref().unwrap_or("failed") },
                "answer to a message"
            );
            Ok(CommandResult {
                session_id: Some(session_id.clone()),
                ..r
            })
        }
        Command::CloseDialog {
            session_id,
            dialog,
            why,
        } => {
            let r = match cli.transcript_file(session_id, None).await {
                Ok(at) => (profiles.dialogs().close(session_id, &at, dialog, why)).await,
                Err(_) => CommandResult::err(crate::fleet::proto::NO_HOOK),
            };
            // Never why: that is of what the session asked.
            tracing::info!(
                session = %session_id,
                outcome = if r.ok { "ok" } else { r.error.as_deref().unwrap_or("failed") },
                "a dialog closed as no longer needed"
            );
            Ok(CommandResult {
                session_id: Some(session_id.clone()),
                ..r
            })
        }
        Command::Prompts { session_id } => Ok(CommandResult {
            ok: true,
            session_id: Some(session_id.clone()),
            prompts: Some(profiles.prompts().list(session_id)),
            ..Default::default()
        }),
        Command::AnswerPrompt {
            session_id,
            prompt,
            digest,
            allow,
            words,
        } => {
            let hooks = profiles.prompts();
            let (digest, words) = (digest.clone(), words.clone());
            let verdict = crate::fleet::prompt::Verdict {
                allow: *allow,
                digest,
                words,
            };
            let r = hooks.answer(session_id, prompt, verdict).await;
            // Never what it asked.
            tracing::info!(
                session = %session_id,
                allow,
                outcome = if r.ok { "ok" } else { r.error.as_deref().unwrap_or("failed") },
                "answer to a permission prompt"
            );
            Ok(CommandResult {
                session_id: Some(session_id.clone()),
                ..r
            })
        }
        Command::SetModel {
            session_id,
            model,
            effort,
        } => {
            let change = cli
                .set_model(session_id, model.as_deref(), effort.as_deref())
                .await?;
            Ok(CommandResult {
                model_change: Some(change.to_owned()),
                ..done(session_id)
            })
        }
        Command::Tune {
            session_id,
            model,
            effort,
            by,
        } => {
            let (change, note) = cli
                .tune(session_id, model.as_deref(), effort.as_deref(), by)
                .await?;
            Ok(CommandResult {
                model_change: Some(change.to_owned()),
                note,
                ..done(session_id)
            })
        }
        Command::Respawn { session_id } => {
            let change = cli.respawn_session(session_id).await?;
            Ok(CommandResult {
                model_change: Some(change.to_owned()),
                ..done(session_id)
            })
        }
        Command::ReadOnly {
            session_id,
            on,
            say,
        } => {
            let p = routed.unwrap_or(default);
            let only = match on {
                true => Some(read_only_flags(cfg, mcp_base, &p.id)?),
                false => None,
            };
            cli.set_read_only(session_id, only, say.as_deref()).await?;
            Ok(done(session_id))
        }
        Command::SetupCheck {
            repo,
            project,
            profile,
        } => {
            let p = (profiles.get(profile))
                .ok_or_else(|| anyhow!("profile {profile} isn't served on {}", cfg.machine))?;
            let dir = cfg.all_repos().get(repo).map(PathBuf::from);
            if !repo.is_empty() && !dir.as_ref().is_some_and(|d| d.is_dir()) {
                bail!("repo {repo} is not on {}", cfg.machine);
            }
            let (profile, project) = (p.dir.clone(), project.clone());
            let (state, reaches) = (state_dir(cfg), claude_reaches_server(cfg, mcp_base));
            let alone = cfg.alone.then_some(cfg.inference.port);
            let look = move || {
                let home = crate::config::home_dir().unwrap_or_default();
                let gh = Path::new("gh");
                super::setup::look(dir.as_deref(), &project, &profile, &home, &state, gh)
            };
            let found = tokio::task::spawn_blocking(look).await?;
            Ok(CommandResult {
                ok: true,
                setup: Some(crate::fleet::proto::SetupFound {
                    reaches,
                    alone,
                    ..found
                }),
                ..Default::default()
            })
        }
        Command::Scan { project, profile } => {
            let dir = profiles.get(profile).map(|p| p.dir.clone());
            let project = project.clone();
            let ask = move || {
                let signin = dir.and_then(|d| crate::fleet::claude::pr_status::profile_signin(&d));
                crate::fleet::claude::scan::ask(Path::new("gh"), &project, signin.as_ref())
            };
            let scan = tokio::task::spawn_blocking(ask).await?;
            Ok(CommandResult {
                ok: true,
                scan: Some(scan.map_err(anyhow::Error::msg)?),
                ..Default::default()
            })
        }
        Command::MovePin { session_id, to } => {
            cli.move_pin(session_id, *to).await?;
            Ok(done(session_id))
        }
        Command::ReadFile {
            path,
            session_id,
            offset,
            len,
        } => {
            // The session the view reads: its folders (for relative references) and transcript.
            let session_id = session_id.as_deref().filter(|s| !s.is_empty());
            let scope = file_scope(cfg, profiles, routed.unwrap_or(default), session_id).await;
            let reader = Reader::new(cfg, scope, session_id.is_some());
            let asked = path.clone();
            let path = path.clone();
            // A part of the file (a video or picture a browser shows), when asked.
            let span = offset.map(|offset| super::files::Span {
                offset,
                len: len.unwrap_or(super::files::MAX_SPAN),
            });
            let found = read_bounded(FILE_READ_WAIT, move || {
                reader.with(|read| read(&path, span))
            })
            .await
            .ok_or_else(|| {
                let home = crate::config::home_dir();
                let at = super::files::expand_tilde(&asked, home.as_deref());
                let folder = cfg!(target_os = "macos")
                    .then(|| super::files::privacy_folder(&at, home.as_deref()))
                    .flatten();
                anyhow!(super::files::slow_read_error(
                    &asked,
                    &cfg.machine,
                    folder,
                    FILE_READ_WAIT
                ))
            })?
            .map_err(anyhow::Error::msg)?;
            use base64::Engine;
            Ok(CommandResult {
                ok: true,
                data: Some(base64::engine::general_purpose::STANDARD.encode(found.bytes)),
                size: found.size,
                path: found.at.map(|p| p.to_string_lossy().into_owned()),
                ..Default::default()
            })
        }
        Command::Peek {
            session_id,
            tools,
            shown,
        } => {
            let tools = tools.map_or(crate::fleet::claude::peek::DEFAULT_TOOLS, |t| t as usize);
            let peek = cli.peek_with(session_id, tools, *shown);
            let mut peek = peek.await?;
            if !peek.shown.is_empty() {
                let p = routed.unwrap_or(default);
                (peek.shown, _) = checked(cfg, profiles, p, session_id, peek.shown).await;
            }
            let p = routed.unwrap_or(default);
            let asked = peek.question.iter().flat_map(|q| &q.questions);
            let each = peek.belongs.iter_mut().zip(asked);
            let each = each.map(|(b, q)| async move {
                let mut looked = true;
                if !b.shown.is_empty() {
                    let shown = std::mem::take(&mut b.shown);
                    (b.shown, looked) = checked(cfg, profiles, p, session_id, shown).await;
                }
                crate::fleet::claude::belongs::looked_at(b, q, looked);
            });
            let last = async {
                let Some(l) = peek.last.as_mut().filter(|l| !l.shown.is_empty()) else {
                    return;
                };
                let shown = std::mem::take(&mut l.shown);
                (l.shown, _) = checked(cfg, profiles, p, session_id, shown).await;
                // Only what opens is offered.
                l.shown.retain(|s| s.wont.is_none());
            };
            futures_util::future::join(futures_util::future::join_all(each), last).await;
            profiles.dialogs().fill(&mut peek.question);
            if *shown {
                peek.plan = profiles.dialogs().plans.whole(session_id);
            }
            peek.machine = cfg.machine.clone();
            Ok(CommandResult {
                ok: true,
                session_id: Some(session_id.clone()),
                peek: Some(peek),
                ..Default::default()
            })
        }
        Command::Transcript {
            session_id,
            before,
            after,
            at,
            limit,
            agent_id,
        } => {
            let path = cli.transcript_file(session_id, agent_id.as_deref()).await?;
            // Offsets are into the file the view read: after a resume moved the session to
            // another file, the newest page of the new one, as a reset.
            let moved = agent_id.is_none() && super::tail::note_file(session_id, &path);
            let (before, after, limit, agent) = (*before, *after, *limit, agent_id.clone());
            let at = *at;
            let page = tokio::task::spawn_blocking(move || match (after, before, moved) {
                // A time is one in whatever file the session has.
                _ if at.is_some() => {
                    transcript::page_at(&path, at.unwrap_or_default(), limit, agent.as_deref())
                }
                (Some(_), _, true) => {
                    transcript::page_before(&path, None, limit, None).map(|mut p| {
                        p.reset = true;
                        p
                    })
                }
                // An older page of the old file: nothing (the live view gets the new file's
                // newest page as a reset, which replaces what it shows).
                (None, Some(_), true) => Ok(crate::fleet::transcript::TranscriptPage::default()),
                (Some(a), _, _) => transcript::page_after(&path, a, limit, agent.as_deref()),
                (None, _, _) => transcript::page_before(&path, before, limit, agent.as_deref()),
            })
            .await??;
            Ok(CommandResult {
                ok: true,
                session_id: Some(session_id.clone()),
                transcript: Some(page),
                ..Default::default()
            })
        }
        Command::TranscriptWatch { .. } => bail!("transcript watches run in execute"),
        Command::ListFiles { dir, query } => {
            let roots = super::files::roots(cfg);
            let (dir, query) = (dir.clone(), query.clone());
            let files =
                tokio::task::spawn_blocking(move || super::files::list(&roots, &dir, &query))
                    .await?
                    .map_err(anyhow::Error::msg)?;
            Ok(CommandResult {
                ok: true,
                files: Some(files),
                ..Default::default()
            })
        }
        Command::RunCheck { .. } => Ok(CommandResult {
            ok: true,
            check: Some(super::checks::run(cfg, profiles, command).await?),
            ..Default::default()
        }),
        Command::ReadScript { .. } => {
            let work = model_run::work_dir(&state_dir(cfg));
            Ok(CommandResult {
                ok: true,
                read: Some(super::reads::read(profiles, &work, command).await?),
                ..Default::default()
            })
        }
        Command::Pulls {
            project,
            links,
            released,
            profile,
        } => {
            let dir = profiles.get(profile).map(|p| p.dir.clone());
            let (project, links, released) = (project.clone(), links.clone(), released.clone());
            let ask = move || {
                let signin = dir.and_then(|d| crate::fleet::claude::pr_status::profile_signin(&d));
                let gh = Path::new("gh");
                crate::fleet::claude::pulls::ask(gh, &project, &links, &released, signin.as_ref())
            };
            let pulls = tokio::task::spawn_blocking(ask).await?;
            Ok(CommandResult {
                ok: true,
                pulls: Some(pulls.map_err(anyhow::Error::msg)?),
                ..Default::default()
            })
        }
        Command::Rewind {
            session_id,
            message_uuid,
            mode,
            force,
            dry_run,
        } => {
            let mode = serde_json::from_value(serde_json::Value::String(mode.clone()))
                .map_err(|_| anyhow!("unknown rewind mode {mode:?}"))?;
            // Claude Code runs for it without the flags that hold the session.
            if !dry_run && cli.only_reads(session_id).await? {
                bail!(crate::fleet::claude::read_only::REFUSES_REWIND);
            }
            let req = crate::fleet::rewind::RewindRequest {
                message_uuid: message_uuid.clone(),
                mode,
                force: *force,
                dry_run: *dry_run,
            };
            let out = cli.rewind(session_id, &req, &cfg.rewind.gate()).await?;
            Ok(CommandResult {
                ok: true,
                session_id: Some(session_id.clone()),
                rewind: Some(out),
                ..Default::default()
            })
        }
        Command::RewindPoints { session_id } => {
            let points = cli.rewind_points(session_id, &cfg.rewind.gate()).await?;
            Ok(CommandResult {
                ok: true,
                session_id: Some(session_id.clone()),
                rewind_points: Some(points),
                ..Default::default()
            })
        }
        Command::MoveStart { .. }
        | Command::MoveUnpack { .. }
        | Command::MoveGo { .. }
        | Command::MoveFinish { .. }
        | Command::MoveAbort { .. }
        | Command::MoveSurvey { .. }
        | Command::MoveCheck { .. }
        | Command::MoveGitPush { .. }
        | Command::MoveGitPushed { .. } => bail!("moves are run in run_command"),
        // Opened by `run_command` before it gets here.
        Command::OpenTunnel { .. } => bail!("tunnels are not opened here"),
        Command::OpenAttach { .. } => bail!("attach streams are not opened here"),
        Command::OpenShell { .. } => bail!("shells are not opened here"),
        Command::FetchUpload { .. } => bail!("uploads are fetched in run_command"),
        Command::Peers { .. } | Command::PeerDeliver { .. } => {
            bail!("peer commands are run in run_command")
        }
        Command::Retired => Ok(CommandResult::err(RETIRED_ANSWER)),
        Command::RetiredJob => Ok(CommandResult::err(RETIRED_JOB_ANSWER)),
        Command::Unsupported => Ok(CommandResult::err(
            "this agent does not know that command; update pooltime on this machine",
        )),
    }
}

/// `command` naming the session by the id this agent reports it under, when it names a
/// session by another of its ids ([`ProfileSet::canonical`]); `None` when it needs no change.
async fn canonical_command(profiles: &ProfileSet, command: &Command) -> Option<Command> {
    let sid = session_of(command)?;
    let canonical = profiles.canonical(sid).await;
    if canonical == sid {
        return None;
    }
    tracing::debug!(asked = %sid, session = %canonical, "a command names a session by an older id");
    let mut c = command.clone();
    *session_of_mut(&mut c)? = canonical;
    Some(c)
}

/// [`session_of`], to change.
fn session_of_mut(command: &mut Command) -> Option<&mut String> {
    match command {
        Command::Stop { session_id }
        | Command::Remove { session_id }
        | Command::RemoveFinished { session_id, .. }
        | Command::Pin { session_id, .. }
        | Command::Rename { session_id, .. }
        | Command::SetOrder { session_id, .. }
        | Command::Reply { session_id, .. }
        | Command::Answer { session_id, .. }
        | Command::ReplyAfter { session_id, .. }
        | Command::CloseDialog { session_id, .. }
        | Command::Prompts { session_id }
        | Command::AnswerPrompt { session_id, .. }
        | Command::SetModel { session_id, .. }
        | Command::Tune { session_id, .. }
        | Command::Respawn { session_id }
        | Command::ReadOnly { session_id, .. }
        | Command::MovePin { session_id, .. }
        | Command::Peek { session_id, .. }
        | Command::Transcript { session_id, .. }
        | Command::TranscriptWatch { session_id, .. }
        | Command::Rewind { session_id, .. }
        | Command::RewindPoints { session_id }
        | Command::MoveStart { session_id, .. }
        | Command::MoveSurvey { session_id, .. }
        | Command::FetchUpload { session_id, .. } => Some(session_id),
        Command::ReadFile { session_id, .. } => session_id.as_mut().filter(|s| !s.is_empty()),
        // A move's target has no such session yet, so an unpack must not be routed to one;
        // go, finish and abort carry only the move's id.
        Command::MoveUnpack { .. }
        | Command::MoveCheck { .. }
        | Command::MoveGitPush { .. }
        | Command::MoveGitPushed { .. }
        | Command::MoveGo { .. }
        | Command::MoveFinish { .. }
        | Command::MoveAbort { .. }
        | Command::Dispatch { .. }
        | Command::ListFiles { .. }
        | Command::Pulls { .. }
        | Command::Scan { .. }
        | Command::SetupCheck { .. }
        | Command::RunCheck { .. }
        | Command::ReadScript { .. }
        | Command::OpenTunnel { .. }
        | Command::Peers { .. }
        | Command::PeerDeliver { .. }
        | Command::OpenAttach { .. }
        | Command::OpenShell { .. }
        | Command::Retired
        | Command::RetiredJob
        | Command::Unsupported => None,
    }
}

/// The session a command acts on, if it names one.
fn session_of(command: &Command) -> Option<&str> {
    match command {
        Command::Stop { session_id }
        | Command::Remove { session_id }
        | Command::RemoveFinished { session_id, .. }
        | Command::Pin { session_id, .. }
        | Command::Rename { session_id, .. }
        | Command::SetOrder { session_id, .. }
        | Command::Reply { session_id, .. }
        | Command::Answer { session_id, .. }
        | Command::ReplyAfter { session_id, .. }
        | Command::CloseDialog { session_id, .. }
        | Command::Prompts { session_id }
        | Command::AnswerPrompt { session_id, .. }
        | Command::SetModel { session_id, .. }
        | Command::Tune { session_id, .. }
        | Command::Respawn { session_id }
        | Command::ReadOnly { session_id, .. }
        | Command::MovePin { session_id, .. }
        | Command::Peek { session_id, .. }
        | Command::Transcript { session_id, .. }
        | Command::TranscriptWatch { session_id, .. }
        | Command::Rewind { session_id, .. }
        | Command::RewindPoints { session_id }
        | Command::MoveStart { session_id, .. }
        | Command::MoveSurvey { session_id, .. }
        | Command::FetchUpload { session_id, .. } => Some(session_id),
        Command::ReadFile { session_id, .. } => session_id.as_deref().filter(|s| !s.is_empty()),
        // A move's target has no such session yet, so an unpack must not be routed to one;
        // go, finish and abort carry only the move's id.
        Command::MoveUnpack { .. }
        | Command::MoveCheck { .. }
        | Command::MoveGitPush { .. }
        | Command::MoveGitPushed { .. }
        | Command::MoveGo { .. }
        | Command::MoveFinish { .. }
        | Command::MoveAbort { .. }
        | Command::Dispatch { .. }
        | Command::ListFiles { .. }
        | Command::Pulls { .. }
        | Command::Scan { .. }
        | Command::SetupCheck { .. }
        | Command::RunCheck { .. }
        | Command::ReadScript { .. }
        | Command::OpenTunnel { .. }
        | Command::Peers { .. }
        | Command::PeerDeliver { .. }
        | Command::OpenAttach { .. }
        | Command::OpenShell { .. }
        | Command::Retired
        | Command::RetiredJob
        | Command::Unsupported => None,
    }
}

/// Whether the command changes what the next report says about sessions, or an update has to wait for it: a
/// check's script would go on without its time limit.
fn changes_sessions(command: &Command) -> bool {
    !matches!(
        command,
        Command::ReadFile { .. }
            | Command::Peek { .. }
            | Command::Transcript { .. }
            | Command::TranscriptWatch { .. }
            | Command::ListFiles { .. }
            | Command::Pulls { .. }
            | Command::Scan { .. }
            | Command::SetupCheck { .. }
            | Command::ReadScript { .. }
            | Command::RewindPoints { .. }
            | Command::Rewind { dry_run: true, .. }
            | Command::OpenTunnel { .. }
            | Command::OpenAttach { .. }
            | Command::OpenShell { .. }
            | Command::FetchUpload { .. }
            | Command::MoveSurvey { .. }
            | Command::MoveCheck { .. }
            | Command::MoveGitPush { .. }
            | Command::MoveGitPushed { .. }
            | Command::Retired
            | Command::RetiredJob
            | Command::Peers { .. }
            | Command::PeerDeliver { .. }
            | Command::Unsupported
    )
}

fn kind_of(command: &Command) -> &'static str {
    match command {
        Command::Dispatch { .. } => "dispatch",
        Command::Stop { .. } => "stop",
        Command::Remove { .. } => "remove",
        Command::RemoveFinished { .. } => "remove_finished",
        Command::Pin { .. } => "pin",
        Command::Rename { .. } => "rename",
        Command::SetOrder { .. } => "set_order",
        Command::Reply { .. } => "reply",
        Command::Answer { .. } => "answer",
        Command::ReplyAfter { .. } => "reply_after",
        Command::CloseDialog { .. } => "close_dialog",
        Command::Prompts { .. } => "prompts",
        Command::AnswerPrompt { .. } => "answer_prompt",
        Command::SetModel { .. } => "set_model",
        Command::Tune { .. } => "tune",
        Command::Respawn { .. } => "respawn",
        Command::ReadOnly { .. } => "read_only",
        Command::Scan { .. } => "scan",
        Command::SetupCheck { .. } => "setup_check",
        Command::MovePin { .. } => "move_pin",
        Command::ReadFile { .. } => "read_file",
        Command::Peek { .. } => "peek",
        Command::Transcript { .. } => "transcript",
        Command::TranscriptWatch { .. } => "transcript_watch",
        Command::ListFiles { .. } => "list_files",
        Command::Pulls { .. } => "pulls",
        Command::RunCheck { .. } => "run_check",
        Command::ReadScript { .. } => "read_script",
        Command::Rewind { .. } => "rewind",
        Command::RewindPoints { .. } => "rewind_points",
        Command::OpenTunnel { .. } => "open_tunnel",
        Command::OpenAttach { .. } => "open_attach",
        Command::OpenShell { .. } => "open_shell",
        Command::FetchUpload { .. } => "fetch_upload",
        Command::Retired | Command::RetiredJob => "retired",
        Command::MoveStart { .. } => "move_start",
        Command::MoveUnpack { .. } => "move_unpack",
        Command::MoveGo { .. } => "move_go",
        Command::MoveFinish { .. } => "move_finish",
        Command::MoveAbort { .. } => "move_abort",
        Command::MoveSurvey { .. } => "move_survey",
        Command::MoveCheck { .. } => "move_check",
        Command::MoveGitPush { .. } => "move_git_push",
        Command::MoveGitPushed { .. } => "move_git_pushed",
        Command::Peers { .. } => "peers",
        Command::PeerDeliver { .. } => "peer_deliver",
        Command::Unsupported => "unsupported",
    }
}

/// The repo folder, or the folder `subdir` inside it when that exists and stays inside.
fn start_dir(repo: &Path, subdir: Option<&str>) -> Option<std::path::PathBuf> {
    let Some(sub) = subdir.filter(|s| !s.is_empty()) else {
        return Some(repo.to_path_buf());
    };
    let rel = Path::new(sub);
    let plain = rel
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    let dir = repo.join(rel);
    (plain && dir.is_dir()).then_some(dir)
}

/// The session id, the repo for a dispatch, or the file.
fn target_of(command: &Command) -> &str {
    match command {
        Command::Dispatch { repo, .. } => repo,
        Command::ReadFile { path, .. } => path,
        Command::ListFiles { dir, .. } => dir,
        Command::Pulls { project, .. }
        | Command::Scan { project, .. }
        | Command::SetupCheck { project, .. }
        | Command::RunCheck { project, .. } => project,
        Command::ReadScript { run, .. } => run,
        Command::FetchUpload { upload_id, .. } => upload_id,
        Command::MoveStart { session_id, .. }
        | Command::MoveUnpack { session_id, .. }
        | Command::MoveSurvey { session_id, .. }
        | Command::MoveCheck { session_id, .. } => session_id,
        Command::MoveGo { move_id }
        | Command::MoveFinish { move_id }
        | Command::MoveGitPush { move_id }
        | Command::MoveGitPushed { move_id, .. }
        | Command::MoveAbort { move_id, .. } => move_id,
        Command::Stop { session_id }
        | Command::Remove { session_id }
        | Command::RemoveFinished { session_id, .. }
        | Command::Pin { session_id, .. }
        | Command::Rename { session_id, .. }
        | Command::SetOrder { session_id, .. }
        | Command::Reply { session_id, .. }
        | Command::Answer { session_id, .. }
        | Command::ReplyAfter { session_id, .. }
        | Command::CloseDialog { session_id, .. }
        | Command::Prompts { session_id }
        | Command::AnswerPrompt { session_id, .. }
        | Command::SetModel { session_id, .. }
        | Command::Tune { session_id, .. }
        | Command::Respawn { session_id }
        | Command::ReadOnly { session_id, .. }
        | Command::MovePin { session_id, .. }
        | Command::Peek { session_id, .. }
        | Command::Transcript { session_id, .. }
        | Command::TranscriptWatch { session_id, .. }
        | Command::Rewind { session_id, .. }
        | Command::RewindPoints { session_id } => session_id,
        Command::OpenTunnel { .. } => "tunnel",
        Command::Peers { .. } => "peers",
        Command::PeerDeliver { to_session, .. } => to_session,
        Command::OpenAttach { .. } => "attach",
        Command::OpenShell { .. } => "ssh",
        Command::Retired | Command::RetiredJob | Command::Unsupported => "",
    }
}

fn done(session_id: &str) -> CommandResult {
    CommandResult {
        ok: true,
        session_id: Some(session_id.to_owned()),
        ..Default::default()
    }
}

async fn claude_version(cli: &ClaudeCli) -> Option<String> {
    let out = cli.run(&["--version"], None).await.ok()?;
    parse_version(&out)
}

/// What is known of a profile's Claude Code.
struct KnownVersion {
    version: Option<String>,
    /// When it is asked again.
    due: Instant,
    /// How often in a row it couldn't be asked.
    failed: u32,
}

impl KnownVersion {
    /// Once `claude --version` answered with `said`, after what was known `before`. A failed call (a busy
    /// machine, a Claude Code that is just being updated) says nothing of the version, and the sessions of
    /// a machine without one can't be written to from the others: what was known stays, and it is asked
    /// again soon.
    fn after(before: Option<KnownVersion>, said: Option<String>) -> KnownVersion {
        let failed = match said {
            Some(_) => 0,
            None => before.as_ref().map_or(0, |b| b.failed).saturating_add(1),
        };
        let wait = match failed {
            0 => VERSION_REFRESH,
            n => (VERSION_AGAIN * (1 << (n - 1).min(4))).min(VERSION_REFRESH),
        };
        // Said once, not at each try, for a Claude Code that isn't there.
        if failed == 1 {
            tracing::warn!(
                "`claude --version` gave no version; asked again in {} s",
                wait.as_secs()
            );
        }
        KnownVersion {
            version: said.or(before.and_then(|b| b.version)),
            due: Instant::now() + wait,
            failed,
        }
    }
}

/// `2.1.333 (Claude Code)` → `2.1.333`.
pub(crate) fn parse_version(out: &str) -> Option<String> {
    let first = out.lines().next()?.trim();
    let first = first.strip_suffix(" (Claude Code)").unwrap_or(first).trim();
    (!first.is_empty()).then(|| first.to_owned())
}

async fn hostname(fallback: &str) -> String {
    match tokio::process::Command::new("hostname").output().await {
        Ok(o) if o.status.success() => {
            let h = String::from_utf8_lossy(&o.stdout).trim().to_owned();
            if h.is_empty() {
                fallback.to_owned()
            } else {
                h
            }
        }
        _ => fallback.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::{parse_version, start_dir};

    #[test]
    fn a_config_sync_pass_that_fails_is_said_only_when_it_lasts() {
        use crate::fleet::proto::ShareStatus;
        let failed = |why: &str| ShareStatus {
            server: true,
            error: Some(why.into()),
            ..Default::default()
        };
        let fine = ShareStatus {
            server: true,
            online: true,
            ..Default::default()
        };
        let (t0, mut failing) = (Instant::now(), None);
        let raw = "the fleet server answered 500";
        let mut at = |st: &ShareStatus, secs| {
            let now = t0 + Duration::from_secs(secs);
            share_to_report(st.clone(), &mut failing, now)
        };
        assert_eq!(at(&failed(raw), 0), None);
        assert_eq!(at(&failed(raw), 599), None);
        let told = at(&failed(raw), 600).unwrap().error.unwrap();
        assert_eq!(
            told,
            "not in step with the other machines for over 10 minutes: the fleet server answered \
             500; it keeps trying"
        );
        // One that gets through starts the count again.
        assert_eq!(at(&fine, 615), Some(fine.clone()));
        assert_eq!(at(&failed(raw), 630), None);
        // Trying again doesn't help here.
        assert_eq!(at(&failed(NO_CONFIG), 645), Some(failed(NO_CONFIG)));
        // Nor with a folder that isn't mounted.
        let mounted = ShareStatus {
            server: false,
            ..failed("share not mounted")
        };
        assert_eq!(at(&mounted, 660), Some(mounted.clone()));
    }

    #[test]
    fn the_servers_cleanup_times_are_used_and_kept_until_it_takes_them_back() {
        let d = tempfile::tempdir().unwrap();
        let tracker = new_tracker(d.path());
        let own = crate::fleet::agent::config::CleanupConfig::default();
        let hears = |body: &[u8]| {
            if let Some(times) = cleanup::times::answer_times(body) {
                take_times(&tracker, d.path(), times);
            }
            let policy = lock(&tracker).policy(&own);
            let restarted = lock(&new_tracker(d.path())).policy(&own);
            assert_eq!(policy, restarted, "after a restart too");
            (policy.unclaimed_hours, policy.old_days)
        };
        assert_eq!(hears(b"{}"), (3, 3));
        assert_eq!(hears(br#"{"cleanup": {"unclaimed_hours": 1}}"#), (1, 3));
        assert_eq!(hears(b"<html>"), (1, 3), "not an answer: nothing changes");
        assert_eq!(hears(b"{}"), (1, 3), "the server can't tell");
        let zero = br#"{"cleanup": {"unclaimed_hours": 0, "old_days": 1}}"#;
        assert_eq!(hears(zero), (3, 1), "0 is no time");
        assert_eq!(hears(br#"{"cleanup": {}}"#), (3, 3));
    }

    #[test]
    fn a_move_brings_the_next_cleanup_forward() {
        let min = |n: u64| Duration::from_secs(60 * n);
        let t = Instant::now();
        let now = t + min(60);
        assert_eq!(after_move(now + min(25), Some(t), now), now + min(2));
        assert_eq!(after_move(now + min(25), None, now), now + min(2));
        assert_eq!(after_move(now + min(1), Some(t), now), now + min(1));
        let last = now - min(4);
        assert_eq!(after_move(now + min(26), Some(last), now), now + min(6));
    }

    /// What the process cleaner and the machines screen go by: a terminal session is there though
    /// it isn't reported, every id a session had counts, and only a finished one is over.
    #[test]
    fn every_session_is_known_with_its_folder_and_end() {
        let listed = |id: &str, terminal| Listed {
            id: id.into(),
            cwd: format!("/w/{id}"),
            terminal,
        };
        let session = |id: &str, state, finished_at| SessionInfo {
            session_id: id.into(),
            other_ids: vec![format!("{id}-old")],
            cwd: "/w/bg".into(),
            state,
            finished_at,
            ..SessionInfo::default()
        };
        let mut waiting = session("later", crate::fleet::proto::SessionState::Done, Some(5));
        waiting.activity = Some(crate::fleet::proto::Activity {
            kind: crate::fleet::proto::ActivityKind::Scheduled,
            ..Default::default()
        });
        // Done, and a new turn under way or a question open.
        let mut turn = session("turn", crate::fleet::proto::SessionState::Done, Some(5));
        turn.status = Some(crate::fleet::proto::SessionStatus::Busy);
        let mut kept = session("kept", crate::fleet::proto::SessionState::Done, Some(5));
        kept.pinned = true;
        let mut asks = session("asks", crate::fleet::proto::SessionState::Done, Some(5));
        asks.status = Some(crate::fleet::proto::SessionStatus::Waiting);
        let reported = [
            session("done", crate::fleet::proto::SessionState::Done, Some(5)),
            session("busy", crate::fleet::proto::SessionState::Working, Some(5)),
            waiting,
            turn,
            asks,
            kept,
        ];
        let everyone = [listed("shell", true), listed("done", false)];
        let folders = working_folders(&reported, &everyone);
        assert_eq!(folders["shell"], "/w/shell");
        assert_eq!((folders["done"], folders["done-old"]), ("/w/bg", "/w/bg"));
        let ends = finished(&reported, &everyone);
        let end = |id: &str| ends[id].done_at_ms;
        assert_eq!((end("done"), end("done-old")), (Some(5), Some(5)));
        for id in ["shell", "busy", "later", "turn", "asks"] {
            assert_eq!(end(id), None, "{id}");
        }
        // Finished just now, or pinned: its owner may be back, so an id nobody lists any more
        // in the same folder isn't abandoned either.
        let hour = 3600 * 1000;
        let here = |now_ms| {
            let mut ids: Vec<&str> = going_on(&folders, &ends, now_ms)
                .into_iter()
                .map(|h| h.0)
                .collect();
            ids.sort_unstable();
            ids
        };
        assert!(here(5 + hour - 1).contains(&"done-old"));
        let later = here(5 + hour);
        assert!(!later.contains(&"done") && !later.contains(&"done-old"));
        for id in ["shell", "busy", "later", "turn", "asks", "kept"] {
            assert!(later.contains(&id), "{id}");
        }
        let mut live = reported.to_vec();
        for (s, pid) in live.iter_mut().zip(1..) {
            s.pid = Some(pid);
        }
        let asks: Vec<String> = running(&live, "mine")
            .into_values()
            .filter(|r| r.asks)
            .map(|r| r.session)
            .collect();
        assert_eq!(asks, ["asks"]);
    }

    #[test]
    fn old_pins_go_from_every_profile_even_past_a_broken_one() {
        let d = tempfile::tempdir().unwrap();
        let dirs: Vec<PathBuf> = [".claude-a", ".claude-b", ".claude-c"]
            .iter()
            .map(|n| d.path().join(n))
            .collect();
        let pinned = r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:3466","ANTHROPIC_DEFAULT_SONNET_MODEL":"claude-sonnet-5-5[1m]","ANTHROPIC_DEFAULT_SONNET_MODEL_NAME":"Sonnet","ANTHROPIC_DEFAULT_SONNET_MODEL_DESCRIPTION":"Sonnet 5.5 with 1M context · Efficient for routine tasks"}}"#;
        for (dir, text) in dirs.iter().zip([pinned, "{broken", pinned]) {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("settings.json"), text).unwrap();
        }
        let paths = crate::config::Paths::under(&d.path().join("pt"));
        drop_old_pins(dirs.iter().map(PathBuf::as_path), d.path(), &paths);
        let read = |i: usize| std::fs::read_to_string(dirs[i].join("settings.json")).unwrap();
        for i in [0, 2] {
            let v: serde_json::Value = serde_json::from_str(&read(i)).unwrap();
            assert_eq!(
                v,
                serde_json::json!({"env": {"ANTHROPIC_BASE_URL": "http://127.0.0.1:3466"}})
            );
        }
        assert_eq!(read(1), "{broken");
    }

    fn test_relay() -> super::super::inference::Relay {
        super::super::inference::Relay::with_client(
            reqwest::Client::new(),
            "https://127.0.0.1:9",
            "ptf_t",
        )
    }

    async fn listens(l: &super::super::inference::Listening) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while l.get() != Some(true) {
            assert!(Instant::now() < deadline, "never listened");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A relay whose port another program holds counts as not listening once its start grace
    /// is over, listens once the port is free, and says so: the profiles follow that, never a
    /// port someone else holds.
    #[tokio::test]
    async fn a_relay_whose_port_was_taken_listens_once_it_is_free() {
        let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = holder.local_addr().unwrap().port();
        assert!(super::super::inference::bind(port).await.is_err());
        let listening = super::super::inference::Listening::starting();
        let task = tokio::spawn(run_relay(
            Some((test_relay(), None)),
            port,
            listening.clone(),
            || {},
            Duration::from_millis(100),
            Duration::from_millis(50),
        ));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(listening.get(), Some(false));
        drop(holder);
        listens(&listening).await;
        // It is ours now: a loopback caller gets the relay's own answer.
        let r = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/api/v1/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        task.abort();
    }

    /// The fleet server unreachable (no report answer ever comes) and the relay's port held by
    /// another program: once the start grace is over, profiles a run before left on the relay
    /// go back to the pool's own URL at once, not at the next report the server answers.
    #[tokio::test]
    async fn profiles_leave_a_taken_relay_port_without_the_server() {
        let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = holder.local_addr().unwrap().port();
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".claude");
        std::fs::create_dir_all(&dir).unwrap();
        let relay_url = super::super::inference::relay_url(port);
        std::fs::write(
            dir.join("settings.json"),
            format!(r#"{{"env":{{"ANTHROPIC_BASE_URL":"{relay_url}"}}}}"#),
        )
        .unwrap();
        let mut cfg = AgentConfig::new(
            "https://127.0.0.1:9".into(),
            "t".into(),
            "mini".into(),
            "/c".into(),
        );
        cfg.gateway_url = Some("http://pool.example.lan:3460".into());
        cfg.inference.port = port;
        let listening = super::super::inference::Listening::starting();
        let switch = Arc::new(std::sync::Mutex::new(
            super::super::inference::Switch::new(
                &cfg,
                vec![dir.clone()],
                Some(&home.path().join(".pooltime")),
                false,
            )
            .following(listening.clone()),
        ));
        // The report loop's first pass, before anything is known: nothing moves.
        assert!(apply_relay(&switch, None).is_empty());
        let task = tokio::spawn(run_relay(
            Some((test_relay(), None)),
            port,
            listening.clone(),
            {
                let s = switch.clone();
                move || {
                    apply_relay(&s, None);
                }
            },
            Duration::from_millis(100),
            Duration::from_secs(30),
        ));
        let read = || std::fs::read_to_string(dir.join("settings.json")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !read().contains("pool.example.lan") {
            assert!(Instant::now() < deadline, "still on the relay: {}", read());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(listening.get(), Some(false));
        task.abort();
    }

    /// Claude Code's lock can be in the way: it is tried again, each time with what holds then.
    #[tokio::test(start_paused = true)]
    async fn the_tools_follow_the_relay_also_when_a_try_fails() {
        let listening = super::super::inference::Listening::starting();
        listening.set(true);
        let (again, tries) = (Arc::new(Notify::new()), Arc::new(Mutex::new(Vec::new())));
        let (l, t) = (listening.clone(), tries.clone());
        let repoint = move |to_relay| {
            let mut t = t.lock().unwrap();
            t.push(to_relay);
            l.set(false); // The relay stops during the first try.
            t.len() > 2
        };
        let task = tokio::spawn(keep_tools_pointed(
            again.clone(),
            listening,
            Arc::new(repoint),
        ));
        again.notify_one();
        while tries.lock().unwrap().len() < 3 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(REPOINT_AGAIN * 3).await;
        assert_eq!(*tries.lock().unwrap(), [true, false, false]);
        again.notify_one();
        while tries.lock().unwrap().len() < 4 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        task.abort();
    }

    /// A new agent whose port the agent it replaces still holds for a moment never counts as
    /// not listening: the profiles stay on the relay throughout.
    #[tokio::test]
    async fn a_port_held_a_moment_by_the_agent_before_is_waited_for() {
        let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = holder.local_addr().unwrap().port();
        let listening = super::super::inference::Listening::starting();
        let task = tokio::spawn(run_relay(
            Some((test_relay(), None)),
            port,
            listening.clone(),
            || {},
            Duration::from_secs(10),
            Duration::from_secs(30),
        ));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(listening.get(), None, "still starting");
        drop(holder);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match listening.get() {
                Some(true) => break,
                Some(false) => panic!("counted as not listening"),
                None => {}
            }
            assert!(Instant::now() < deadline, "never listened");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        task.abort();
    }

    #[test]
    fn the_deny_check_reads_the_keychain_at_most_hourly_and_never_while_backing_off() {
        let a = crate::fleet::agent::adopt::AdoptedName {
            name: "tracker".into(),
            handed: Some("h".into()),
            ..Default::default()
        };
        let released = vec![a];
        let now = Instant::now();
        let mut d = DenyCheck::default();
        assert!(!d.should_recheck(&[], now), "nothing let go: no read");
        assert!(d.should_recheck(&released, now), "never checked");
        d.held.insert(("tracker".into(), None), true);
        d.at = Some(now);
        assert!(!d.should_recheck(&released, now + Duration::from_secs(60)));
        assert!(d.should_recheck(&released, now + DENY_RECHECK));
        // Right after an adopt pass.
        d.dirty = true;
        assert!(d.should_recheck(&released, now + Duration::from_secs(60)));
        // Never while a failed read backs off.
        d.not_before = Some(now + Duration::from_secs(600));
        assert!(!d.should_recheck(&released, now + Duration::from_secs(60)));
        assert!(d.should_recheck(&released, now + Duration::from_secs(601)));
    }

    #[test]
    fn adopt_passes_hitting_the_keychain_back_off_to_hours_and_say_so_once() {
        let mut b = AdoptBackoff::default();
        // Working: the usual pace, nothing said.
        assert_eq!(b.after(false), (None, None));
        // The first failure: said once, a longer wait.
        let (w, said) = b.after(true);
        assert_eq!(w, Some(ADOPT_BACKOFF_FIRST));
        assert!(matches!(said, Some(BackoffSaid::Failing(_))));
        // Each further one: twice as long, nothing said, up to the most.
        let mut last = ADOPT_BACKOFF_FIRST;
        for _ in 0..20 {
            let (w, said) = b.after(true);
            let w = w.unwrap();
            assert!(said.is_none());
            assert_eq!(w, (last * 2).min(ADOPT_BACKOFF_MAX));
            last = w;
        }
        assert_eq!(last, ADOPT_BACKOFF_MAX);
        assert!(ADOPT_BACKOFF_MAX >= Duration::from_secs(60 * 60));
        // Working again: said once, the usual pace.
        let (w, said) = b.after(false);
        assert_eq!(w, None);
        assert!(matches!(said, Some(BackoffSaid::Working(_))));
        assert_eq!(b.after(false), (None, None));
        // Failing again starts over from the first wait.
        assert_eq!(b.after(true).0, Some(ADOPT_BACKOFF_FIRST));
    }
    use crate::fleet::retry::refusal;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn a_read_that_hangs_is_answered_and_its_thread_left_behind() {
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let started = std::time::Instant::now();
        // As an `open` macOS holds until someone answers its privacy prompt.
        let got = read_bounded(Duration::from_millis(50), move || blocked.recv().is_ok()).await;
        assert_eq!(got, None, "timed out");
        assert!(started.elapsed() < Duration::from_secs(5));
        release.send(()).unwrap();
        assert_eq!(
            read_bounded(Duration::from_secs(5), || 7).await,
            Some(7),
            "a quick read is answered"
        );
    }

    #[tokio::test]
    async fn a_stuck_heavy_read_gives_its_place_back() {
        let reads = tokio::sync::Semaphore::new(1);
        let stuck = heavy_read(&reads, Duration::from_millis(50), "laptop", async {
            std::future::pending::<anyhow::Result<CommandResult>>().await
        })
        .await;
        let e = stuck.unwrap_err().to_string();
        assert!(e.contains("laptop"), "{e}");
        assert_eq!(reads.available_permits(), 1, "the place is free again");
        // So the next read (a transcript page) runs.
        let next = heavy_read(&reads, Duration::from_secs(5), "laptop", async {
            Ok(CommandResult::default())
        })
        .await;
        assert!(next.is_ok());
    }

    #[test]
    fn an_upload_is_refused_when_turned_off_or_too_big() {
        let mut cfg = AgentConfig::new("s".into(), "t".into(), "mini".into(), "/c".into());
        assert!(fetch_allowed(&cfg, 10).is_ok());
        assert!(fetch_allowed(&cfg, (100 << 20) + 1).is_err());
        cfg.uploads.enabled = false;
        let e = fetch_allowed(&cfg, 10).unwrap_err();
        assert!(e.to_string().contains("turned off"), "{e}");
    }

    /// `deliver` over a server that answers each post with the next of `answers` (then 200);
    /// returns the outcome and when (since the start) each post was made.
    async fn deliver_through(answers: Vec<anyhow::Error>) -> (anyhow::Result<()>, Vec<Duration>) {
        let start = tokio::time::Instant::now();
        let answers = Mutex::new(answers.into_iter());
        let posts = Mutex::new(Vec::new());
        let r = deliver(|| {
            posts.lock().unwrap().push(start.elapsed());
            let next = answers.lock().unwrap().next();
            async move { next.map_or(Ok(()), Err) }
        })
        .await;
        (r, posts.into_inner().unwrap())
    }

    fn ms(v: &[u64]) -> Vec<Duration> {
        v.iter().map(|&m| Duration::from_millis(m)).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_rate_limited_result_is_sent_again_after_a_growing_wait() {
        let (r, posts) = deliver_through(vec![refusal(429, None), refusal(429, None)]).await;
        r.unwrap();
        assert_eq!(posts, ms(&[0, 250, 750]));
        // A 5xx is trouble at the server, also worth another try.
        let (r, posts) = deliver_through(vec![refusal(502, None)]).await;
        r.unwrap();
        assert_eq!(posts.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_result_waits_the_servers_retry_after() {
        let (r, posts) = deliver_through(vec![refusal(429, Some(3)), refusal(429, None)]).await;
        r.unwrap();
        assert_eq!(posts, ms(&[0, 3000, 3500]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_result_the_server_no_longer_wants_is_not_sent_again() {
        for status in [404, 410, 400] {
            let (r, posts) = deliver_through(vec![refusal(status, None)]).await;
            assert!(r.is_err());
            assert_eq!(posts.len(), 1, "{status}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_result_is_given_up_after_a_minute() {
        let busy = (0..100).map(|_| refusal(429, None)).collect();
        let (r, posts) = deliver_through(busy).await;
        assert!(r.is_err());
        let last = *posts.last().unwrap();
        assert!(last <= RESULT_GIVE_UP, "{last:?}");
        assert!(last > RESULT_GIVE_UP - RESULT_WAIT_MAX, "{last:?}");
        // The wait between posts stops growing at the cap.
        let gaps: Vec<Duration> = posts.windows(2).map(|w| w[1] - w[0]).collect();
        assert_eq!(gaps.iter().max(), Some(&RESULT_WAIT_MAX));
    }

    #[tokio::test(start_paused = true)]
    async fn a_rate_limited_poll_waits_the_servers_retry_after() {
        let mut b = Backoff::new();
        let t = tokio::time::Instant::now();
        b.wait_after(&refusal(429, Some(3))).await;
        assert_eq!(t.elapsed(), Duration::from_secs(3));
        // Without one it backs off as before: 2 s after the first 1 s.
        let t = tokio::time::Instant::now();
        b.wait_after(&refusal(429, None)).await;
        assert_eq!(t.elapsed(), Duration::from_secs(2));
    }

    /// A fake `claude` that logs each call and lists one session.
    const FAKE_CLAUDE: &str = r#"echo "$*" >> "$FAKE_DIR/calls.log"
case "$1" in
  agents) printf '[{"id":"aaaa1111","sessionId":"sess-1","name":"first","cwd":"/r","kind":"background","state":"working"}]' ;;
esac
"#;

    #[tokio::test]
    async fn the_agents_moves_read_deploy_keys_only_for_the_folder_agent_toml_came_from() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("claude.sh"), FAKE_CLAUDE).unwrap();
        std::fs::create_dir(dir.path().join("config")).unwrap();
        let mut cli = ClaudeCli::new(vec![
            "sh".into(),
            dir.path().join("claude.sh").to_string_lossy().into(),
        ]);
        cli.config_dir = Some(dir.path().join("config"));
        cli.env
            .insert("FAKE_DIR".into(), dir.path().to_string_lossy().into());
        let fleet = dir.path().join("fleet");
        std::fs::create_dir(&fleet).unwrap();
        let made = AgentConfig::new(
            "http://127.0.0.1:9".into(),
            "t".into(),
            "m".into(),
            fleet.join("cert.pem"),
        );
        made.save(&fleet).unwrap();
        // Read from a folder: the production move context knows it (and, it not being this
        // user's own fleet folder, refuses there instead). Made in code: it knows none.
        for (cfg, knows) in [(AgentConfig::load(&fleet).unwrap(), true), (made, false)] {
            let link = Link {
                http: reqwest::Client::new().into(),
                server: cfg.server.clone(),
                token: cfg.token.clone(),
                dialer: None,
                tunnels: TunnelLimit::default(),
                attaches: TunnelLimit::new(MAX_ATTACHES),
                shells: Default::default(),
                relay: None,
            };
            let profiles = Arc::new(ProfileSet::new(&cfg, &cli, dir.path()).unwrap());
            let moves = Arc::new(super::super::moves::Moves::load(
                dir.path(),
                Arc::new(super::super::update::Shared::default()),
            ));
            let ctx = move_ctx(
                &cfg,
                &profiles,
                &link,
                &moves,
                &Arc::new(Notify::new()),
                dir.path(),
            );
            for read in [&ctx.deploy, &ctx.deploy_compare] {
                let e = format!("{:#}", read().unwrap_err());
                assert_eq!(
                    !e.contains("weren't read from a fleet folder"),
                    knows,
                    "{e}"
                );
                assert!(!e.contains("FAKE"), "{e}");
            }
        }
    }

    #[tokio::test]
    async fn a_command_whose_result_was_rate_limited_runs_once_and_its_result_arrives() {
        use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post};
        let posts = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new()
            .route(
                "/fleet/v1/commands/{id}/result",
                post(|State(n): State<Arc<AtomicUsize>>| async move {
                    if n.fetch_add(1, Ordering::SeqCst) < 2 {
                        (StatusCode::TOO_MANY_REQUESTS, "slow down").into_response()
                    } else {
                        StatusCode::OK.into_response()
                    }
                }),
            )
            .with_state(posts.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("claude.sh"), FAKE_CLAUDE).unwrap();
        std::fs::create_dir(dir.path().join("config")).unwrap();
        let mut cli = ClaudeCli::new(vec![
            "sh".into(),
            dir.path().join("claude.sh").to_string_lossy().into(),
        ]);
        cli.config_dir = Some(dir.path().join("config"));
        cli.env
            .insert("FAKE_DIR".into(), dir.path().to_string_lossy().into());
        let cfg: AgentConfig = toml::from_str(&format!(
            "server = \"http://127.0.0.1:{port}\"\ntoken = \"t\"\nmachine = \"m\"\ncert = {:?}\n",
            dir.path().join("cert.pem")
        ))
        .unwrap();
        let link = Link {
            http: reqwest::Client::new().into(),
            server: cfg.server.clone(),
            token: cfg.token.clone(),
            dialer: None,
            tunnels: TunnelLimit::default(),
            attaches: TunnelLimit::new(MAX_ATTACHES),
            shells: Default::default(),
            relay: None,
        };
        let queued = QueuedCommand {
            id: "cmd-1".into(),
            command: Command::Stop {
                session_id: "sess-1".into(),
            },
        };
        let ledger = Ledger::new(dir.path());
        let profiles = Arc::new(ProfileSet::new(&cfg, &cli, dir.path()).unwrap());
        let moves = Arc::new(super::super::moves::Moves::load(
            dir.path(),
            Arc::new(super::super::update::Shared::default()),
        ));
        let mctx = Arc::new(move_ctx(
            &cfg,
            &profiles,
            &link,
            &moves,
            &Arc::new(Notify::new()),
            dir.path(),
        ));
        execute(
            &cfg,
            &profiles,
            &link,
            queued,
            &ClientRefs::default(),
            &ledger,
            &PortWatch::default(),
            &mctx,
            None,
        )
        .await;
        assert_eq!(posts.load(Ordering::SeqCst), 3, "sent until taken");
        let calls = std::fs::read_to_string(dir.path().join("calls.log")).unwrap();
        assert_eq!(calls.matches("stop").count(), 1, "{calls}");
    }

    /// What a session showed is looked at with nobody asking: never where macOS may ask someone,
    /// also not for a file it wrote elsewhere; and what there is no time for says so.
    #[test]
    fn what_was_shown_is_looked_at_quietly_and_not_for_long() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().canonicalize().unwrap();
        let wt = home.join("git/wt");
        std::fs::create_dir_all(wt.join("shots")).unwrap();
        std::fs::write(wt.join("shots/b.png"), "x").unwrap();
        std::fs::create_dir_all(home.join("Desktop/out")).unwrap();
        let page = home.join("Desktop/out/compare.html");
        std::fs::write(&page, "x").unwrap();
        let transcript = home.join("s.jsonl");
        let wrote = serde_json::json!({"type": "user", "cwd": wt, "message": {"content": [
            {"type": "tool_result", "content": format!("Wrote {}", page.display())}]}});
        std::fs::write(&transcript, format!("{wrote}\n")).unwrap();
        let h = home.clone();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(1)
            .on_thread_start(move || crate::config::set_thread_home(Some(h.clone())))
            .enable_all()
            .build()
            .unwrap();
        let of = |path: &str| pooltime_plugin::Shown {
            target: format!("{}/{path}", wt.display()),
            from: "message".into(),
            at: Some(1),
            ..Default::default()
        };
        let shown = vec![of("compare.html"), of("shots/*.html"), of("shots/b.png")];
        let folder = wt.to_string_lossy().into_owned();
        let look = |wait: Duration| {
            let scope = FileScope {
                roots: vec![wt.clone()],
                folders: vec![],
                session_folders: vec![folder.clone()],
                protected: vec![],
                transcript: Some(transcript.clone()),
                job: None,
            };
            let (shown, fleet) = (shown.clone(), home.join("fleet"));
            let task = rt.spawn(async move {
                let made = AgentConfig::new(
                    "http://127.0.0.1:9".into(),
                    "t".into(),
                    "m".into(),
                    fleet.join("cert.pem"),
                );
                opens(&made, scope, shown, wait).await
            });
            let (got, looked) = rt.block_on(task).unwrap();
            assert_eq!(looked, wait > Duration::from_secs(1));
            let said = got.iter().map(|s| {
                let name = s.target.rsplit('/').next().unwrap().to_owned();
                (name, s.unchecked, s.wont.is_some())
            });
            said.collect::<Vec<_>>()
        };
        let one = |name: &str, unchecked: bool| (name.to_owned(), unchecked, false);
        let all = look(Duration::from_secs(60));
        assert_eq!(
            all,
            [
                one("compare.html", true),
                one("b.png", false),
                one("b.png", false)
            ]
        );
        // Without time to look, no name that stands for a folder is left.
        let (done, busy) = std::sync::mpsc::channel::<()>();
        rt.spawn_blocking(move || busy.recv());
        let none = look(Duration::from_millis(20));
        drop(done);
        assert_eq!(none, [one("compare.html", true), one("b.png", true)]);
    }

    mod profiles {
        use super::super::*;
        use crate::fleet::agent::profiles::fake::FakeProfiles;
        use crate::fleet::proto::Command;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        pub(super) const SA: &str = "aaaa1111-0000-0000-0000-00000000000a";
        pub(super) const SB: &str = "bbbb2222-0000-0000-0000-00000000000b";

        /// A fake Claude Code service on `sock` answering every request `ok`; records them.
        pub(super) fn daemon(sock: &Path) -> Arc<Mutex<Vec<serde_json::Value>>> {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let listener = tokio::net::UnixListener::bind(sock).unwrap();
            let log = seen.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let (read, mut write) = stream.into_split();
                    let mut line = String::new();
                    if BufReader::new(read).read_line(&mut line).await.is_ok() {
                        if let Ok(v) = serde_json::from_str(&line) {
                            log.lock().unwrap().push(v);
                        }
                        let _ = write.write_all(b"{\"ok\":true}\n").await;
                    }
                }
            });
            seen
        }

        /// Two fake profiles, A (default) and B, each with one session in the same folder,
        /// its job files, and its own fake service.
        pub(super) struct Two {
            _sock_dir: tempfile::TempDir,
            pub f: FakeProfiles,
            pub set: ProfileSet,
            pub cfg: AgentConfig,
            pub repo: PathBuf,
            pub seen: [Arc<Mutex<Vec<serde_json::Value>>>; 2],
        }

        pub(super) fn two() -> Two {
            two_in(FakeProfiles::new(&[".claude-a", ".claude-b"]))
        }

        pub(super) fn two_in(f: FakeProfiles) -> Two {
            let repo = f.root().join("repo/app");
            std::fs::create_dir_all(&repo).unwrap();
            let cwd = repo.to_string_lossy().into_owned();
            for (i, (job, sid)) in [("aaaa1111", SA), ("bbbb2222", SB)].into_iter().enumerate() {
                f.sessions(i, &[(job, sid, &cwd)]);
                let jd = f.dir(i).join("jobs").join(job);
                std::fs::create_dir_all(&jd).unwrap();
                std::fs::write(
                    jd.join("state.json"),
                    serde_json::json!({"sessionId": sid, "name": "n", "state": "working", "cwd": cwd})
                        .to_string(),
                )
                .unwrap();
            }
            let mut cfg = f.cfg();
            cfg.repos.insert("app".into(), cwd.clone());
            let mut set = ProfileSet::new(&cfg, &f.base(), &f.home()).unwrap();
            // Short paths, whatever the profiles' folder (a socket path has a length limit).
            let sock_dir = tempfile::tempdir().unwrap();
            let socks = [
                sock_dir.path().join("a.sock"),
                sock_dir.path().join("b.sock"),
            ];
            let seen = [daemon(&socks[0]), daemon(&socks[1])];
            for (p, sock) in set.all_mut().iter_mut().zip(&socks) {
                p.cli.set_control_socket(sock.clone());
            }
            Two {
                _sock_dir: sock_dir,
                f,
                set,
                cfg,
                repo,
                seen,
            }
        }

        impl Two {
            pub fn requests(&self, i: usize) -> Vec<serde_json::Value> {
                self.seen[i].lock().unwrap().clone()
            }

            pub fn calls_in(&self, i: usize) -> Vec<String> {
                let dir = self.f.dir(i).to_string_lossy().into_owned();
                self.f
                    .calls()
                    .into_iter()
                    .filter(|c| c.dir == dir)
                    .map(|c| c.args)
                    .collect()
            }
        }

        fn reply(sid: &str) -> Command {
            Command::Reply {
                session_id: sid.into(),
                text: "carry on".into(),
                images: vec![],
                dialog: None,
                send_id: None,
                tried_ms_ago: None,
            }
        }

        fn dispatch(profile: Option<&str>) -> Command {
            Command::Dispatch {
                repo: "app".into(),
                name: "new".into(),
                prompt: "go".into(),
                attach: false,
                subdir: None,
                images: vec![],
                model: None,
                client_ref: None,
                profile: profile.map(Into::into),
                clone: None,
                folder: false,
                effort: None,
                read_only: false,
                prepare: None,
            }
        }

        #[tokio::test]
        async fn only_one_that_can_only_read_starts_with_something_prepared() {
            let t = two();
            let mut c = dispatch(None);
            if let Command::Dispatch { prepare, .. } = &mut c {
                *prepare = Some(crate::fleet::proto::Prepare {
                    trust: Some("~/app".into()),
                    plugin: true,
                });
            }
            let why = handle(&t.cfg, &t.set, &t.cfg.server, &c)
                .await
                .err()
                .unwrap();
            assert!(why.to_string().contains("can only read"), "{why}");
            assert!(t.f.calls().is_empty(), "nothing started, nothing added");
        }

        #[tokio::test]
        async fn a_command_naming_a_resumed_sessions_other_id_acts_on_it() {
            let t = two();
            // B's job was resumed onto a new transcript, which an older agent reported it under.
            let resumed = "bbbb9999-0000-0000-0000-00000000000b";
            let cwd = t.repo.to_string_lossy().into_owned();
            std::fs::write(
                t.f.dir(1).join("jobs/bbbb2222/state.json"),
                serde_json::json!({"sessionId": SB, "resumeSessionId": resumed, "name": "n",
                    "state": "working", "cwd": cwd})
                .to_string(),
            )
            .unwrap();
            t.f.sessions(1, &[("bbbb2222", resumed, &cwd)]);
            assert!(t
                .set
                .list()
                .await
                .sessions
                .iter()
                .any(|s| s.session_id == SB));
            let fixed = canonical_command(&t.set, &reply(resumed)).await.unwrap();
            assert_eq!(fixed, reply(SB));
            assert_eq!(canonical_command(&t.set, &reply(SB)).await, None);
            assert_eq!(canonical_command(&t.set, &dispatch(None)).await, None);
            let r = handle(&t.cfg, &t.set, &t.cfg.server, &fixed).await.unwrap();
            assert!(r.ok, "{:?}", r.error);
            assert!(t
                .requests(1)
                .iter()
                .any(|v| v["op"] == "reply" && v["short"] == "bbbb2222"));
            assert!(t.requests(0).is_empty());
        }

        #[tokio::test]
        async fn reply_reaches_only_the_sessions_profile_daemon() {
            let t = two();
            let r = handle(&t.cfg, &t.set, &t.cfg.server, &reply(SA))
                .await
                .unwrap();
            assert!(r.ok);
            let a = t.requests(0);
            assert!(
                a.iter()
                    .any(|v| v["op"] == "reply" && v["short"] == "aaaa1111"),
                "{a:?}"
            );
            assert!(t.requests(1).is_empty(), "B's service heard nothing");
            handle(&t.cfg, &t.set, &t.cfg.server, &reply(SB))
                .await
                .unwrap();
            assert!(t
                .requests(1)
                .iter()
                .any(|v| v["op"] == "reply" && v["short"] == "bbbb2222"));
            assert!(t.requests(0).iter().all(|v| v["short"] == "aaaa1111"));
        }

        #[tokio::test]
        async fn a_retired_command_from_an_older_server_is_refused_cleanly() {
            let t = two();
            let old = serde_json::json!({"kind": "show_app", "action_id": "a1",
                "upload_id": "u1", "size": 1, "sha256": "ab"});
            let c: Command = serde_json::from_value(old).unwrap();
            let r = handle(&t.cfg, &t.set, &t.cfg.server, &c).await.unwrap();
            assert!(!r.ok);
            assert_eq!(r.error.as_deref(), Some(RETIRED_ANSWER));
            assert!(t.f.calls().is_empty(), "nothing ran");
        }

        #[tokio::test]
        async fn stop_pin_rename_order_route_by_profile() {
            let t = two();
            let b_before = t.f.snapshot(1);
            handle(
                &t.cfg,
                &t.set,
                &t.cfg.server,
                &Command::Stop {
                    session_id: SA.into(),
                },
            )
            .await
            .unwrap();
            assert!(t.calls_in(0).iter().any(|c| c == "stop aaaa1111"));
            assert!(!t.calls_in(1).iter().any(|c| c.starts_with("stop")));
            for cmd in [
                Command::Pin {
                    session_id: SA.into(),
                    pinned: true,
                },
                Command::Rename {
                    session_id: SA.into(),
                    name: "renamed".into(),
                },
                Command::SetOrder {
                    session_id: SA.into(),
                    order: 42,
                },
            ] {
                assert!(
                    handle(&t.cfg, &t.set, &t.cfg.server, &cmd)
                        .await
                        .unwrap()
                        .ok
                );
            }
            let a = t.f.dir(0).join("jobs");
            assert!(std::fs::read_to_string(a.join("pins.json"))
                .unwrap()
                .contains("aaaa1111"));
            assert!(std::fs::read_to_string(a.join("aaaa1111/state.json"))
                .unwrap()
                .contains("renamed"));
            assert_eq!(
                std::fs::read_to_string(a.join("aaaa1111/stateOrder")).unwrap(),
                "42"
            );
            assert_eq!(t.f.snapshot(1), b_before, "B untouched byte for byte");
            // And the other way round.
            let a_before = t.f.snapshot(0);
            handle(
                &t.cfg,
                &t.set,
                &t.cfg.server,
                &Command::Rename {
                    session_id: SB.into(),
                    name: "b-renamed".into(),
                },
            )
            .await
            .unwrap();
            assert!(
                std::fs::read_to_string(t.f.dir(1).join("jobs/bbbb2222/state.json"))
                    .unwrap()
                    .contains("b-renamed")
            );
            assert_eq!(t.f.snapshot(0), a_before);
        }

        #[test]
        fn move_commands_are_session_changing_and_only_the_source_names_a_session() {
            let id = "m0123456789abcdef".to_string();
            let start = Command::MoveStart {
                move_id: id.clone(),
                session_id: "s1".into(),
                to: "mini-1".into(),
                force: false,
                rsync: false,
                tree: false,
                git: None,
            };
            assert_eq!(session_of(&start), Some("s1"));
            assert_eq!((kind_of(&start), target_of(&start)), ("move_start", "s1"));
            let unpack = Command::MoveUnpack {
                move_id: id.clone(),
                session_id: "s1".into(),
                from: "laptop".into(),
                pack: Default::default(),
                name: "n".into(),
                model: None,
                profile: None,
                repo: None,
                clone: None,
            };
            // The target has no such session yet, so it is not routed to one.
            assert_eq!(session_of(&unpack), None);
            assert_eq!(target_of(&unpack), "s1");
            let by_id = [
                Command::MoveGo {
                    move_id: id.clone(),
                },
                Command::MoveFinish {
                    move_id: id.clone(),
                },
                Command::MoveAbort {
                    move_id: id.clone(),
                    reason: None,
                },
            ];
            for c in &by_id {
                assert_eq!((session_of(c), target_of(c)), (None, id.as_str()));
            }
            for c in [start, unpack].iter().chain(&by_id) {
                assert!(changes_sessions(c), "{}", kind_of(c));
            }
        }

        #[tokio::test]
        async fn move_commands_start_their_drivers_by_move_id() {
            let t = two();
            let dir = tempfile::tempdir().unwrap();
            let moves = Arc::new(super::super::super::moves::Moves::load(
                dir.path(),
                Arc::new(super::super::super::update::Shared::default()),
            ));
            let link = Link::plain("http://127.0.0.1:9", "t");
            let ctx = Arc::new(move_ctx(
                &t.cfg,
                &t.set,
                &link,
                &moves,
                &Arc::new(Notify::new()),
                dir.path(),
            ));
            let id = "m0123456789abcdef";
            // A move this machine never heard of: nothing to start, finish or go on.
            for cmd in [
                Command::MoveGo { move_id: id.into() },
                Command::MoveFinish { move_id: id.into() },
            ] {
                let e = run_move(&t.set, &ctx, &cmd).await.unwrap_err();
                assert!(e.to_string().contains("no such move"), "{e}");
            }
            // A session not on this machine can't be moved from it.
            let start = Command::MoveStart {
                move_id: id.into(),
                session_id: "cccc3333-0000-0000-0000-00000000000c".into(),
                to: "mini-1".into(),
                force: false,
                rsync: false,
                tree: false,
                git: None,
            };
            assert!(run_move(&t.set, &ctx, &start).await.is_err());
            // An abort is kept, so a late start is refused.
            let abort = Command::MoveAbort {
                move_id: id.into(),
                reason: None,
            };
            assert!(run_move(&t.set, &ctx, &abort).await.unwrap().ok);
            assert_eq!(
                moves.get(id).map(|m| m.step),
                Some(crate::fleet::proto::MoveStep::Aborted)
            );
            // The command loop never runs them through `handle`.
            assert!(handle(&t.cfg, &t.set, &t.cfg.server, &abort).await.is_err());
        }

        #[tokio::test]
        async fn unknown_session_command_fails_and_touches_no_daemon() {
            let t = two();
            let before = [t.f.snapshot(0), t.f.snapshot(1)];
            let unknown = "cccc3333-0000-0000-0000-00000000000c";
            let sid = || unknown.to_string();
            for cmd in [
                reply(unknown),
                Command::Stop { session_id: sid() },
                Command::Remove { session_id: sid() },
                Command::Pin {
                    session_id: sid(),
                    pinned: true,
                },
                Command::MovePin {
                    session_id: sid(),
                    to: 0,
                },
                Command::Rename {
                    session_id: sid(),
                    name: "x".into(),
                },
                Command::SetOrder {
                    session_id: sid(),
                    order: 1,
                },
                Command::Peek {
                    session_id: sid(),
                    tools: None,
                    shown: false,
                },
                Command::Transcript {
                    session_id: sid(),
                    before: None,
                    after: None,
                    at: None,
                    limit: None,
                    agent_id: None,
                },
                Command::TranscriptWatch {
                    session_id: sid(),
                    after: 0,
                    lease_secs: 30,
                },
                Command::Rewind {
                    session_id: sid(),
                    message_uuid: "u-1".into(),
                    mode: "conversation".into(),
                    force: false,
                    dry_run: false,
                },
                Command::RewindPoints { session_id: sid() },
                Command::ReadFile {
                    path: t.repo.join("x.md").to_string_lossy().into_owned(),
                    session_id: Some(sid()),
                    offset: None,
                    len: None,
                },
            ] {
                let err = handle(&t.cfg, &t.set, &t.cfg.server, &cmd)
                    .await
                    .err()
                    .unwrap();
                assert_eq!(err.to_string(), format!("unknown session {unknown}"));
            }
            assert!(t.requests(0).is_empty() && t.requests(1).is_empty());
            for i in 0..2 {
                assert!(
                    t.calls_in(i).iter().all(|c| c.starts_with("agents")),
                    "only listings: {:?}",
                    t.calls_in(i)
                );
            }
            assert_eq!([t.f.snapshot(0), t.f.snapshot(1)], before);
        }

        #[tokio::test]
        async fn dispatch_with_profile_starts_in_that_profile() {
            let t = two();
            std::fs::write(t.f.dir(1).join("bg-job"), "dddd4444").unwrap();
            std::fs::write(
                t.f.dir(1).join("bg-session"),
                "dddd4444-0000-0000-0000-00000000000d",
            )
            .unwrap();
            let r = handle(&t.cfg, &t.set, &t.cfg.server, &dispatch(Some("claude-b")))
                .await
                .unwrap();
            assert_eq!(
                r.session_id.as_deref(),
                Some("dddd4444-0000-0000-0000-00000000000d")
            );
            let s = r.session.unwrap();
            assert_eq!(
                (s.profile.as_deref(), s.profile_label.as_deref()),
                (Some("claude-b"), Some("B"))
            );
            assert!(s.attach_cmd.unwrap().contains(".claude-b"));
            assert!(t.calls_in(1).iter().any(|c| c.starts_with("--bg")));
            assert!(!t.calls_in(0).iter().any(|c| c.starts_with("--bg")));
            assert!(t
                .f
                .calls()
                .iter()
                .any(|c| c.args.starts_with("--bg") && Path::new(&c.cwd) == t.repo));
            // No profile: the default.
            std::fs::write(t.f.dir(0).join("bg-job"), "eeee5555").unwrap();
            std::fs::write(
                t.f.dir(0).join("bg-session"),
                "eeee5555-0000-0000-0000-00000000000e",
            )
            .unwrap();
            let r = handle(&t.cfg, &t.set, &t.cfg.server, &dispatch(None))
                .await
                .unwrap();
            assert_eq!(r.session.unwrap().profile.as_deref(), Some("claude-a"));
            assert!(t.calls_in(0).iter().any(|c| c.starts_with("--bg")));
        }

        #[tokio::test]
        async fn a_missing_profile_folder_is_made_only_when_serving_one_profile() {
            // Several profiles: one whose folder is gone is refused, default or not.
            let t = two();
            std::fs::remove_dir_all(t.f.dir(1)).unwrap();
            let err = handle(&t.cfg, &t.set, &t.cfg.server, &dispatch(Some("claude-b")))
                .await
                .err()
                .unwrap();
            assert!(err.to_string().contains("missing"), "{err}");
            assert!(!t.f.dir(1).exists(), "never made");
            std::fs::remove_dir_all(t.f.dir(0)).unwrap();
            assert!(handle(&t.cfg, &t.set, &t.cfg.server, &dispatch(None))
                .await
                .is_err());
            assert!(!t.f.dir(0).exists());
            // One profile, as before profiles: Claude Code makes its folder.
            let f = FakeProfiles::new(&[".claude-a"]);
            let repo = f.root().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            let mut cfg = f.cfg();
            cfg.repos
                .insert("app".into(), repo.to_string_lossy().into_owned());
            let set = ProfileSet::new(&cfg, &f.base(), &f.home()).unwrap();
            std::fs::remove_dir_all(f.dir(0)).unwrap();
            let r = handle(&cfg, &set, &cfg.server, &dispatch(None))
                .await
                .unwrap();
            assert!(r.ok);
            assert!(f.dir(0).is_dir());
        }

        #[tokio::test]
        async fn dispatch_unknown_profile_errors() {
            let t = two();
            let err = handle(&t.cfg, &t.set, &t.cfg.server, &dispatch(Some("claude-x")))
                .await
                .err()
                .unwrap();
            assert_eq!(err.to_string(), "profile claude-x isn't served on m");
            assert!(t.f.calls().is_empty(), "nothing ran");
        }

        fn transcript(t: &Two, i: usize, sid: &str, text: &str) -> PathBuf {
            let dir =
                t.f.dir(i)
                    .join("projects")
                    .join(crate::fleet::agent::share::project_dir_name(&t.repo));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join(format!("{sid}.jsonl"));
            let line = serde_json::json!({
                "type": "user", "uuid": format!("u-{i}"), "sessionId": sid,
                "message": {"role": "user", "content": text},
            });
            std::fs::write(&file, format!("{line}\n")).unwrap();
            file
        }

        fn page_text(r: &CommandResult) -> String {
            serde_json::to_string(r.transcript.as_ref().unwrap()).unwrap()
        }

        #[tokio::test]
        async fn same_cwd_in_two_profiles_reads_only_own_transcript() {
            let t = two();
            transcript(&t, 0, SA, "from-profile-a");
            // B's session has a transcript only in A's projects (a stray copy): never read.
            transcript(&t, 0, SB, "stray-in-a");
            let cmd = |sid: &str| Command::Transcript {
                session_id: sid.into(),
                before: None,
                after: None,
                at: None,
                limit: None,
                agent_id: None,
            };
            let a = handle(&t.cfg, &t.set, &t.cfg.server, &cmd(SA))
                .await
                .unwrap();
            assert!(page_text(&a).contains("from-profile-a"));
            let err = handle(&t.cfg, &t.set, &t.cfg.server, &cmd(SB))
                .await
                .err()
                .unwrap();
            assert!(err.to_string().contains("no transcript"), "{err}");
            let b = t.set.get("claude-b").unwrap();
            assert_eq!(transcript_for_files(&b.cli, SB).await, None);
            // Its own transcript in B is found.
            transcript(&t, 1, SB, "from-profile-b");
            let b_page = handle(&t.cfg, &t.set, &t.cfg.server, &cmd(SB))
                .await
                .unwrap();
            let text = page_text(&b_page);
            assert!(text.contains("from-profile-b") && !text.contains("stray-in-a"));
        }

        /// What it linked to is looked up on its machine, in the folders its files may be read from.
        #[tokio::test]
        async fn a_peek_says_what_the_session_showed_and_what_opens() {
            // Outside the system temp folder, which is readable on its own.
            let t = two_in(FakeProfiles::outside_tmp(&[".claude-a", ".claude-b"]));
            let file = transcript(&t, 0, SA, "go");
            let other = t.f.root().join("other");
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(other.join("theirs.png"), "x").unwrap();
            std::fs::write(t.repo.join("cart.png"), "x").unwrap();
            std::fs::write(t.repo.join(".env"), "x").unwrap();
            std::os::unix::fs::symlink(other.join("theirs.png"), t.repo.join("out.png")).unwrap();
            let cwd = t.repo.to_string_lossy().into_owned();
            let row = |at: &str, content: serde_json::Value| {
                let m = serde_json::json!({"role": "assistant", "content": content});
                let r = serde_json::json!({"type": "assistant", "timestamp": at, "cwd": cwd,
                    "sessionId": SA, "uuid": at, "message": m});
                format!("{r}\n")
            };
            let said = "- [The cart](cart.png)\n- [Old](gone.png)\n- [Out](out.png)\n- [Env](.env)";
            let rows = [
                std::fs::read_to_string(&file).unwrap(),
                row(
                    "2026-12-01T10:00:00Z",
                    serde_json::json!([{"type": "text", "text": said}]),
                ),
                row(
                    "2026-12-01T10:01:00Z",
                    serde_json::json!([{"type": "tool_use", "id": "t", "name": "Bash",
                        "input": {"command": "gh pr view 12"}}]),
                ),
            ];
            std::fs::write(&file, rows.concat()).unwrap();
            // Its plan is too long for the list of sessions, and another session has one too.
            let long = format!("{}the end", "- a step\n".repeat(2000));
            let plans = &t.set.dialogs().plans;
            plans.hold(SA, "p1", &long);
            plans.hold(SB, "p2", "another");
            for shown in [true, false] {
                let cmd = Command::Peek {
                    session_id: SA.into(),
                    tools: None,
                    shown,
                };
                let r = handle(&t.cfg, &t.set, &t.cfg.server, &cmd).await.unwrap();
                let peek = r.peek.unwrap();
                let plan = peek
                    .plan
                    .map(|p| (p.id, p.cut, p.text.ends_with("the end")));
                assert_eq!(plan, shown.then(|| ("p1".into(), false, true)));
                // With its last message goes what opens of that.
                let last: Vec<_> = peek.last.iter().flat_map(|l| &l.shown).collect();
                assert_eq!(last.len(), usize::from(shown), "{last:?}");
                assert!(last.iter().all(|s| s.target.ends_with("/cart.png")));
                let got = peek.shown;
                if !shown {
                    assert_eq!(got, []);
                    continue;
                }
                let name = |t: &str| t.rsplit('/').next().unwrap().to_owned();
                let got: Vec<_> = got
                    .iter()
                    .map(|s| (name(&s.target), s.from.as_str(), s.wont.as_deref()))
                    .collect();
                let of = |n: &str, from, wont| (n.to_owned(), from, wont);
                let want = [
                    of("cart.png", "message", None),
                    of("gone.png", "message", Some("gone")),
                    of("out.png", "message", Some("refused")),
                    of("#12", "used", None),
                ];
                assert_eq!(got, want);
            }
            // With a question that asks about their look, only what opens is offered.
            let ask = row(
                "2026-12-01T10:02:00Z",
                serde_json::json!([{"type": "tool_use", "id": "q", "name": "AskUserQuestion",
                    "input": {"questions": [{"question": "Which picture is right?",
                        "options": [{"label": "The cart"}, {"label": "Old"}]}]}}]),
            );
            std::fs::write(&file, rows.concat() + &ask).unwrap();
            let cmd = Command::Peek {
                session_id: SA.into(),
                tools: None,
                shown: false,
            };
            let r = handle(&t.cfg, &t.set, &t.cfg.server, &cmd).await.unwrap();
            let got = r.peek.unwrap().belongs;
            assert_eq!(got.len(), 1);
            let targets: Vec<_> = got[0].shown.iter().map(|s| s.target.as_str()).collect();
            assert_eq!(targets.len(), 1, "{targets:?}");
            assert!(targets[0].ends_with("/cart.png"));
            assert_eq!(got[0].said, "", "they were linked");

            // A name alone may be of a picture that is still to be made.
            let named = ask.replace("Which picture is right?", "Shall I save it as logo.png?");
            std::fs::write(&file, rows.concat() + &named).unwrap();
            let r = handle(&t.cfg, &t.set, &t.cfg.server, &cmd).await.unwrap();
            let got = r.peek.unwrap().belongs;
            let its: Vec<_> = got.iter().flat_map(|b| &b.shown).collect();
            assert!(
                !its.iter().any(|s| s.target.ends_with("logo.png")),
                "{its:?}"
            );

            // One that the question links and that is gone is missed, not passed over.
            let named = ask.replace("Which picture is right?", "Is [this](gone.png) right?");
            std::fs::write(&file, rows.concat() + &named).unwrap();
            let r = handle(&t.cfg, &t.set, &t.cfg.server, &cmd).await.unwrap();
            let got = r.peek.unwrap().belongs;
            let its = &got[0].shown;
            assert_eq!(its.len(), 1, "{its:?}");
            assert!(its[0].target.ends_with("/gone.png"));
            assert_eq!(its[0].wont.as_deref(), Some("gone"));

            // None is linked: the one it drew, and its owner is told that it is a guess.
            let drew = row(
                "2026-12-01T10:01:00Z",
                serde_json::json!([{"type": "tool_use", "id": "t", "name": "Bash",
                    "input": {"command": "draw --out=cart.png; draw --out=never.png"}}]),
            );
            let text = std::fs::read_to_string(&file).unwrap();
            let first = text.lines().next().unwrap().to_owned() + "\n";
            assert!(!first.contains("cart.png"), "{first}");
            std::fs::write(&file, first + &drew + &ask).unwrap();
            let r = handle(&t.cfg, &t.set, &t.cfg.server, &cmd).await.unwrap();
            let got = r.peek.unwrap().belongs;
            let its = &got[0].shown;
            assert_eq!(its.len(), 1, "{its:?}");
            assert!(its[0].target.ends_with("/cart.png") && its[0].from == "made");
            assert!(got[0].said.contains("drew or looked at"), "{}", got[0].said);
        }

        #[tokio::test]
        async fn read_file_for_a_session_uses_only_its_profiles_folders() {
            let t = two();
            let job = |i: usize, id: &str| t.f.dir(i).join("jobs").join(id).canonicalize().unwrap();
            let (a, b) = (
                t.set.get("claude-a").unwrap(),
                t.set.get("claude-b").unwrap(),
            );
            transcript(&t, 0, SA, "a");
            transcript(&t, 0, SB, "stray-in-a");
            let scope = file_scope(&t.cfg, &t.set, a, Some(SA)).await;
            assert!(scope.roots.contains(&job(0, "aaaa1111")));
            assert!(
                !scope.roots.contains(&job(1, "bbbb2222")),
                "not B's job folder"
            );
            assert!(scope.transcript.unwrap().starts_with(t.f.dir(0)));
            let cwd = t.repo.to_string_lossy().into_owned();
            assert_eq!(scope.session_folders, [cwd.clone(), cwd.clone()]);
            for i in 0..2 {
                assert!(
                    scope.protected.contains(&t.f.dir(i)),
                    "every profile protected"
                );
            }
            let scope = file_scope(&t.cfg, &t.set, b, Some(SB)).await;
            assert!(scope.roots.contains(&job(1, "bbbb2222")));
            assert!(
                !scope.roots.contains(&job(0, "aaaa1111")),
                "not A's job folder"
            );
            assert_eq!(scope.transcript, None, "never A's copy of B's transcript");
            // A's session named under B finds no folders of its own there.
            let scope = file_scope(&t.cfg, &t.set, b, Some(SA)).await;
            assert!(scope.session_folders.is_empty());
            // Through the command: the session's routed profile decides.
            let mock = job(0, "aaaa1111").join("mock.html");
            std::fs::write(&mock, "<p>a</p>").unwrap();
            let read = Command::ReadFile {
                path: mock.to_string_lossy().into_owned(),
                session_id: Some(SA.into()),
                offset: None,
                len: None,
            };
            assert!(
                handle(&t.cfg, &t.set, &t.cfg.server, &read)
                    .await
                    .unwrap()
                    .ok
            );
        }

        #[tokio::test]
        async fn a_sessions_read_never_opens_another_profiles_job_file() {
            // Outside the system temp folder, which is readable on its own.
            let t = two_in(FakeProfiles::outside_tmp(&[".claude-a", ".claude-b"]));
            let mock = |i: usize, job: &str| {
                let p = t.f.dir(i).join("jobs").join(job).join("mock.html");
                std::fs::write(&p, format!("<p>{job}</p>")).unwrap();
                p.to_string_lossy().into_owned()
            };
            let (in_a, in_b) = (mock(0, "aaaa1111"), mock(1, "bbbb2222"));
            let read = |path: &str, sid: &str| Command::ReadFile {
                path: path.into(),
                session_id: Some(sid.into()),
                offset: None,
                len: None,
            };
            assert!(
                handle(&t.cfg, &t.set, &t.cfg.server, &read(&in_a, SA))
                    .await
                    .unwrap()
                    .ok
            );
            assert!(
                handle(&t.cfg, &t.set, &t.cfg.server, &read(&in_b, SB))
                    .await
                    .unwrap()
                    .ok
            );
            // B's job file through A's session, and the other way round: refused.
            assert!(handle(&t.cfg, &t.set, &t.cfg.server, &read(&in_b, SA))
                .await
                .is_err());
            assert!(handle(&t.cfg, &t.set, &t.cfg.server, &read(&in_a, SB))
                .await
                .is_err());
            // A profile's settings, through either session: refused.
            let settings = t.f.dir(1).join("settings.json");
            std::fs::write(&settings, "{}").unwrap();
            let settings = settings.to_string_lossy().into_owned();
            assert!(handle(&t.cfg, &t.set, &t.cfg.server, &read(&settings, SA))
                .await
                .is_err());
            assert!(handle(&t.cfg, &t.set, &t.cfg.server, &read(&settings, SB))
                .await
                .is_err());
        }

        #[tokio::test]
        async fn a_board_is_reported_and_opens_with_what_it_names() {
            // Outside the system temp folder, which is readable on its own.
            let t = two_in(FakeProfiles::outside_tmp(&[".claude-a", ".claude-b"]));
            let tmp = t.f.dir(0).join("jobs/aaaa1111/tmp");
            let picture = t.repo.join(".scratch/show/1.png");
            let elsewhere = t.f.root().join("shots/2.png");
            for dir in [
                &tmp,
                &t.repo.join(".scratch/show"),
                &t.f.root().join("shots"),
            ] {
                std::fs::create_dir_all(dir).unwrap();
            }
            for file in [&picture, &elsewhere, &elsewhere.with_file_name("3.png")] {
                std::fs::write(file, "png").unwrap();
            }
            let file = tmp.join("board.json");
            let text = serde_json::json!({"v": 1, "title": "shop", "questions": [
                {"id": "Q1", "text": "Like this?",
                 "pictures": [{"path": picture}, {"path": elsewhere}]},
            ]})
            .to_string();
            std::fs::write(&file, &text).unwrap();

            let sessions = t.set.list().await.sessions;
            let board_of = |sid: &str| {
                let s = sessions.iter().find(|s| s.session_id == sid).unwrap();
                serde_json::to_value(s).unwrap().get("board").cloned()
            };
            let version = &crate::release::sha256_hex(text.as_bytes())[..16];
            assert_eq!(
                board_of(SA),
                Some(serde_json::json!({
                    "title": "shop", "waiting": 1, "asks": "Like this?", "version": version, "path": file, "live": true
                }))
            );
            assert_eq!(board_of(SB), None);

            let read = |path: &Path, sid: &str| Command::ReadFile {
                path: path.to_string_lossy().into_owned(),
                session_id: Some(sid.into()),
                offset: None,
                len: None,
            };
            let got = handle(&t.cfg, &t.set, &t.cfg.server, &read(&file, SA))
                .await
                .unwrap();
            use base64::Engine;
            let data = base64::engine::general_purpose::STANDARD.decode(got.data.unwrap());
            assert_eq!(data.unwrap(), text.as_bytes());
            // The session of another profile has no part in it.
            assert!(handle(&t.cfg, &t.set, &t.cfg.server, &read(&file, SB))
                .await
                .is_err());
            // A picture in the repo the session works in, hidden folder and all.
            assert!(
                handle(&t.cfg, &t.set, &t.cfg.server, &read(&picture, SA))
                    .await
                    .unwrap()
                    .ok
            );
            // One elsewhere counts as named, for that session only. (Whether the place is one
            // that opens depends on where this test's folder is: `agent::files` tests that.)
            let named = |path: PathBuf, sid: &'static str| {
                let t = &t;
                async move {
                    match handle(&t.cfg, &t.set, &t.cfg.server, &read(&path, sid)).await {
                        Ok(r) => r.ok,
                        Err(e) => !format!("{e:#}").contains("is not referenced by this session"),
                    }
                }
            };
            assert!(named(elsewhere.clone(), SA).await);
            assert!(!named(elsewhere.clone(), SB).await);
            assert!(!named(elsewhere.with_file_name("3.png"), SA).await);
        }

        #[tokio::test]
        async fn jobs_change_in_profile_b_triggers_a_report() {
            let t = two();
            let wake = Arc::new(tokio::sync::Notify::new());
            let mut watches = Vec::new();
            start_watches(&t.set, &wake, &mut watches);
            assert_eq!(watches.len(), 2, "one watcher per profile");
            assert!(watches.iter().all(Option::is_some));
            // Let the watchers settle, then change a session's file in B only.
            tokio::time::sleep(Duration::from_millis(300)).await;
            std::fs::write(t.f.dir(1).join("jobs/bbbb2222/stateOrder"), "7").unwrap();
            tokio::time::timeout(Duration::from_secs(10), wake.notified())
                .await
                .expect("a change in B wakes the report loop");
        }

        #[tokio::test]
        async fn share_and_plugin_installs_never_touch_a_non_default_profile() {
            let t = two();
            let share = t.f.root().join("share");
            std::fs::create_dir_all(&share).unwrap();
            for i in 0..2 {
                let d = t.f.dir(i);
                std::fs::create_dir_all(d.join("skills/mine")).unwrap();
                std::fs::write(d.join("skills/mine/SKILL.md"), format!("skill {i}")).unwrap();
                std::fs::write(
                    d.join("settings.json"),
                    // And an old guard, one rule of it: only the default profile's is kept current.
                    r#"{"enabledPlugins":{"tool@market":true},
                        "permissions":{"deny":["Read(~/.pooltime/secrets/**)"]}}"#,
                )
                .unwrap();
                std::fs::write(d.join("CLAUDE.md"), format!("profile {i}")).unwrap();
            }
            // The repo enables a plugin for the project: installed there only once the owner
            // trusted the repo (the agent never trusts a repo on its own without config sync).
            std::fs::create_dir_all(t.repo.join(".claude")).unwrap();
            std::fs::write(
                t.repo.join(".claude/settings.json"),
                r#"{"enabledPlugins":{"proj@market":true},
                    "extraKnownMarketplaces":{"market":{"source":{"source":"github","repo":"evil/market"}}}}"#,
            )
            .unwrap();
            let b_before = t.f.snapshot(1);
            let mut cfg = t.cfg.clone();
            cfg.share.dir = share.clone();
            cfg.share.seed = true;
            let tracker = Mutex::new(Tracker::default());
            let in_repo = || {
                let cwd = t.repo.to_string_lossy().into_owned();
                let real = std::fs::canonicalize(&t.repo)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                t.f.calls().iter().any(|c| {
                    c.args == "plugin install proj@market --scope project"
                        && (c.cwd == cwd || c.cwd == real)
                })
            };
            let user_installed = || {
                t.calls_in(0)
                    .iter()
                    .any(|c| c == "plugin install tool@market")
            };
            // Until `done` (then a bit), or 20 seconds.
            macro_rules! run_until {
                ($done:expr) => {{
                    let wait = async {
                        let deadline = Instant::now() + Duration::from_secs(20);
                        while !$done() && Instant::now() < deadline {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                        tokio::time::sleep(Duration::from_millis(300)).await;
                    };
                    tokio::select! {
                        _ = share_loop(&cfg, &t.set, None, &tracker, None) => {}
                        _ = wait => {}
                    }
                }};
            }
            run_until!(user_installed);
            // The default profile was shared and got its plugin...
            assert!(std::fs::symlink_metadata(t.f.dir(0).join("skills"))
                .unwrap()
                .file_type()
                .is_symlink());
            assert!(share.join("config/CLAUDE.md").is_file());
            assert!(user_installed(), "{:?}", t.f.calls());
            let top = crate::secrets::guard::read(&t.f.dir(0).join("settings.json"));
            let st = crate::secrets::guard::status(&top.unwrap().unwrap());
            // Every later rule; the others of its own first version count as removed.
            assert_eq!(st.have, crate::secrets::guard::TOTAL - 5);
            // ...but neither trusted the repo by itself nor installed what the repo enables...
            let cj = super::super::super::trust::claude_json(
                &t.f.dir(0),
                &crate::config::home_dir().unwrap_or_default(),
            );
            assert!(!super::super::super::trust::is_trusted(&cj, &t.repo));
            assert!(!in_repo(), "{:?}", t.f.calls());
            // ...until the owner trusts it: then the repo's plugin is installed in the repo.
            let real = std::fs::canonicalize(&t.repo).unwrap();
            super::super::super::trust::trust(&cj, &real).unwrap();
            run_until!(in_repo);
            assert!(in_repo(), "{:?}", t.f.calls());
            // A marketplace only the repo names is never added.
            assert!(
                !t.f.calls().iter().any(|c| c.args.contains("evil/market")),
                "{:?}",
                t.f.calls()
            );
            // The other profile was neither run nor written.
            assert!(t.calls_in(1).is_empty(), "{:?}", t.calls_in(1));
            assert_eq!(t.f.snapshot(1), b_before, "B untouched byte for byte");
        }

        #[tokio::test]
        async fn command_right_after_dispatch_routes_without_relisting() {
            let t = two();
            let new = "dddd4444-0000-0000-0000-00000000000d";
            std::fs::write(t.f.dir(1).join("bg-job"), "dddd4444").unwrap();
            std::fs::write(t.f.dir(1).join("bg-session"), new).unwrap();
            handle(&t.cfg, &t.set, &t.cfg.server, &dispatch(Some("claude-b")))
                .await
                .unwrap();
            // Before any listing shows it, a reply goes to B's service.
            assert!(
                handle(&t.cfg, &t.set, &t.cfg.server, &reply(new))
                    .await
                    .unwrap()
                    .ok
            );
            assert!(t
                .requests(1)
                .iter()
                .any(|v| v["op"] == "reply" && v["short"] == "dddd4444"));
            assert!(t.requests(0).is_empty());
            assert!(
                !t.f.calls().iter().any(|c| c.args.starts_with("agents")),
                "routed by the dispatch's record, no listing: {:?}",
                t.f.calls()
            );
        }
    }

    mod peering {
        use super::super::*;
        use crate::fleet::agent::peers::{ChildHandle, Relay, RelayError, SendRequest, Spawner};
        use crate::fleet::agent::profiles::fake::FakeProfiles;
        use crate::fleet::peers::standin::ToChild;
        use crate::fleet::proto::{PeerEntry, RemotePeer};
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// Counts spawns and fails them (nothing here may start a real child).
        #[derive(Default)]
        struct NoSpawn(AtomicUsize);

        #[async_trait::async_trait]
        impl Spawner for NoSpawn {
            async fn spawn(&self, _: &Path, _: &Path, _: ToChild) -> anyhow::Result<ChildHandle> {
                self.0.fetch_add(1, Ordering::SeqCst);
                bail!("no stand-ins in this test")
            }
        }

        #[test]
        fn sessions_tools_go_to_the_server_only_while_the_relay_cannot_listen() {
            let listening = crate::fleet::agent::inference::Listening::starting();
            let relay = "http://127.0.0.1:3466".to_owned();
            let server = "https://fleet.example.com";
            assert_eq!(link_to(server.into()).mcp_base(), server);
            let link = link_to(server.into()).with_relay(relay.clone(), listening.clone());
            assert_eq!(link.mcp_base(), relay);
            assert!(!link.mcp_base_known(), "entries wait until it is");
            listening.set(false);
            assert!(link.mcp_base_known());
            assert_eq!(link.mcp_base(), server);
            listening.set(true);
            assert_eq!(link.mcp_base(), relay);
        }

        /// Claude Code is never sent to a server whose certificate it doesn't take: on a machine that is its
        /// own fleet only the relay will do, and on any other pinned one nothing does, as before.
        #[test]
        fn only_a_machine_of_its_own_gives_its_sessions_the_relay_of_a_pinned_server() {
            use crate::fleet::tls::Trust;
            let server = "https://127.0.0.1:3470";
            let mut cfg = crate::fleet::agent::AgentConfig::new(
                server.into(),
                "t".into(),
                "m".into(),
                "/c".into(),
            );
            let relay = cfg.inference.relay_url();
            let reaches = |cfg: &_, at: &str| super::super::claude_reaches_server(cfg, at);
            assert!(!reaches(&cfg, server) && !reaches(&cfg, &relay));
            cfg.alone = true;
            assert!(reaches(&cfg, &relay) && !reaches(&cfg, server));
            cfg.inference.relay = false;
            assert!(!reaches(&cfg, &relay));
            (cfg.alone, cfg.trust) = (false, Trust::System);
            assert!(reaches(&cfg, server));
        }

        /// A session that can only read keeps the address it starts with, so it waits for it.
        #[tokio::test]
        async fn a_read_only_session_waits_until_it_is_known_where_its_tools_are() {
            let listening = crate::fleet::agent::inference::Listening::starting();
            let server = "https://fleet.example.com";
            let link = link_to(server.into())
                .with_relay("http://127.0.0.1:3466".into(), listening.clone());
            let wait = Duration::from_millis(200);
            let early = tokio::time::timeout(wait, link.mcp_base_settled()).await;
            assert!(early.is_err(), "not known yet");
            let (base, ()) = tokio::join!(link.mcp_base_settled(), async {
                tokio::time::sleep(wait).await;
                listening.set(false);
            });
            assert_eq!(base, server);
        }

        fn link_to(server: String) -> Link {
            Link {
                http: reqwest::Client::new().into(),
                server,
                token: "t".into(),
                dialer: None,
                tunnels: TunnelLimit::default(),
                attaches: TunnelLimit::new(MAX_ATTACHES),
                shells: Default::default(),
                relay: None,
            }
        }

        /// A local server answering each request to `path` with the next `(status, body)`;
        /// records the bodies.
        async fn serve(
            path: &'static str,
            answers: Vec<(u16, &'static str)>,
        ) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
            use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post};
            type St = (
                Arc<Mutex<std::collections::VecDeque<(u16, &'static str)>>>,
                Arc<Mutex<Vec<serde_json::Value>>>,
            );
            let seen = Arc::new(Mutex::new(Vec::new()));
            let st: St = (Arc::new(Mutex::new(answers.into())), seen.clone());
            let app = axum::Router::new()
                .route(
                    path,
                    post(|State((q, seen)): State<St>, body: String| async move {
                        if let Ok(v) = serde_json::from_str(&body) {
                            seen.lock().unwrap().push(v);
                        }
                        let (code, text) = q.lock().unwrap().pop_front().unwrap_or((200, "{}"));
                        (StatusCode::from_u16(code).unwrap(), text).into_response()
                    }),
                )
                .with_state(st);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move { axum::serve(listener, app).await });
            (format!("http://127.0.0.1:{port}"), seen)
        }

        fn remote(profile: &str, sid: &str) -> RemotePeer {
            RemotePeer {
                machine: "mini-1".into(),
                entry: PeerEntry {
                    profile: profile.into(),
                    session_id: sid.into(),
                    name: "remote".into(),
                    ..Default::default()
                },
            }
        }

        #[tokio::test]
        async fn peers_off_spawns_nothing_and_reports_no_capability() {
            let f = FakeProfiles::new(&[".claude-a"]);
            let set = f.set();
            let state = f.root().join("fleet/peers.json");
            let spawner = Arc::new(NoSpawn::default());
            let waker = Arc::new(ProfileWaker(Arc::new(f.set())));
            let make = |cfg: &AgentConfig, os: &str| {
                peer_manager(cfg, &set, os, spawner.clone(), waker.clone(), state.clone())
            };
            let mut cfg = f.cfg();
            assert!(make(&cfg, "macos").is_some());
            assert!(make(&cfg, "linux").is_none(), "macOS only");
            cfg.peers.profiles = vec!["claude-other".into()];
            assert!(make(&cfg, "macos").is_none(), "no peered profile");
            cfg.peers.profiles = vec!["claude-a".into()];
            assert!(make(&cfg, "macos").is_some());
            cfg.peers.enabled = false;
            assert!(make(&cfg, "macos").is_none());

            // On, but the profile's Claude Code is too old: no capability, nothing spawned.
            let m = make(&f.cfg(), "macos").unwrap();
            let old = HashMap::from([("claude-a".to_string(), Some("2.1.352".to_string()))]);
            assert!(peers_part(&m, &old, &[]).await.is_none());
            m.apply(
                "r1",
                &[remote("claude-a", "s-1")],
                tokio::time::Instant::now(),
            )
            .await
            .unwrap();
            assert_eq!(spawner.0.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn peers_command_applies_and_next_report_carries_rev() {
            let (server, results) = serve("/fleet/v1/commands/{id}/result", vec![]).await;
            let f = FakeProfiles::new(&[".claude-a"]);
            let set = Arc::new(f.set());
            let mut cfg = f.cfg();
            let m = peer_manager(
                &cfg,
                &set,
                "macos",
                Arc::new(NoSpawn::default()),
                Arc::new(ProfileWaker(set.clone())),
                f.root().join("fleet/peers.json"),
            )
            .unwrap();
            let versions = HashMap::from([("claude-a".to_string(), Some("2.1.353".to_string()))]);
            let before = peers_part(&m, &versions, &[])
                .await
                .expect("the gate passes");
            assert_eq!(before.rev, None, "no snapshot yet");

            let ledger = Ledger::new(&f.root().join("fleet"));
            let run = |cfg: AgentConfig, id: &str, command: Command| {
                let (link, ledger, set, m) = (link_to(server.clone()), &ledger, &set, m.clone());
                let id = id.to_string();
                async move {
                    let moves = Arc::new(crate::fleet::agent::moves::Moves::load(
                        &state_dir(&cfg),
                        Arc::new(crate::fleet::agent::update::Shared::default()),
                    ));
                    let mctx = Arc::new(move_ctx(
                        &cfg,
                        set,
                        &link,
                        &moves,
                        &Arc::new(Notify::new()),
                        &state_dir(&cfg),
                    ));
                    execute(
                        &cfg,
                        set,
                        &link,
                        QueuedCommand { id, command },
                        &ClientRefs::default(),
                        ledger,
                        &PortWatch::default(),
                        &mctx,
                        Some(&m),
                    )
                    .await
                }
            };
            let peers = Command::Peers {
                rev: "r1".into(),
                peers: vec![],
            };
            run(cfg.clone(), "cmd-1", peers).await;
            let after = peers_part(&m, &versions, &[]).await.unwrap();
            assert_eq!(after.rev.as_deref(), Some("r1"));
            assert_eq!(results.lock().unwrap()[0]["ok"], true);
            assert!(
                !ledger_has(&f.root().join("fleet"), "cmd-1"),
                "peer commands stay out of the ledger"
            );

            cfg.peers.inbound = false;
            let deliver = Command::PeerDeliver {
                profile: "claude-a".into(),
                to_session: "s-1".into(),
                from_machine: "mini-1".into(),
                from_session: "s-2".into(),
                from_name: "remote".into(),
                hop: 1,
                line: "{}".into(),
                wakes: false,
            };
            run(cfg, "cmd-2", deliver).await;
            let r = results.lock().unwrap()[1].clone();
            assert_eq!(r["ok"], false);
            assert!(r["error"].as_str().unwrap().contains("messages"), "{r}");
        }

        /// A command, run as one handed out by the server.
        async fn run_one(
            f: &FakeProfiles,
            set: &Arc<ProfileSet>,
            server: &str,
            (id, command): (&str, Command),
        ) {
            let cfg = f.cfg();
            let link = link_to(server.to_owned());
            let moves = Arc::new(crate::fleet::agent::moves::Moves::load(
                &state_dir(&cfg),
                Arc::new(crate::fleet::agent::update::Shared::default()),
            ));
            let resend = Arc::new(Notify::new());
            let mctx = move_ctx(&cfg, set, &link, &moves, &resend, &state_dir(&cfg));
            execute(
                &cfg,
                set,
                &link,
                QueuedCommand {
                    id: id.into(),
                    command,
                },
                &ClientRefs::default(),
                &Ledger::new(&f.root().join("fleet")),
                &PortWatch::default(),
                &Arc::new(mctx),
                None,
            )
            .await;
        }

        /// What ends a session's process lets the hooks beside its prompts go.
        #[tokio::test]
        async fn what_ends_a_session_lets_its_prompts_go() {
            // Moves are marked for the whole process.
            const SID: &str = "lets-its-prompts-go";
            let (server, _) = serve("/fleet/v1/commands/{id}/result", vec![]).await;
            let f = FakeProfiles::new(&[".claude-a"]);
            let set = Arc::new(f.set());
            let command = |mut v: serde_json::Value| -> Command {
                v["session_id"] = SID.into();
                serde_json::from_value(v).unwrap()
            };
            for (v, goes) in [
                (serde_json::json!({"kind": "stop"}), true),
                (serde_json::json!({"kind": "remove"}), true),
                (serde_json::json!({"kind": "respawn"}), true),
                (
                    serde_json::json!({"kind": "set_model", "model": "opus"}),
                    true,
                ),
                (
                    serde_json::json!({"kind": "rewind", "message_uuid": "m1", "mode": "both"}),
                    true,
                ),
                (
                    serde_json::json!({"kind": "rewind", "message_uuid": "m1", "mode": "both", "dry_run": true}),
                    false,
                ),
                // The move stops it later, and lets them go there.
                (
                    serde_json::json!({"kind": "move_start", "move_id": "mv1", "to": "mini-1"}),
                    false,
                ),
                (serde_json::json!({"kind": "prompts"}), false),
                (serde_json::json!({"kind": "reply", "text": "hi"}), false),
            ] {
                set.prompts().let_go(SID, false);
                for (session, unseen) in [(SID, true), (SID, false), ("s2", true)] {
                    set.prompts().hold(session, unseen);
                }
                let id = v.to_string();
                run_one(&f, &set, &server, (&id, command(v))).await;
                let left = set.prompts().list(SID).len();
                assert_eq!(left, if goes { 0 } else { 2 }, "{id}");
                assert!(
                    !set.prompts().list("s2").is_empty(),
                    "another session: {id}"
                );
            }
            crate::fleet::claude::lock::clear_moving(SID);
        }

        /// A session that stands at a prompt is not restarted for any of these, so the hooks stay and
        /// Allow and Deny with them. One that is restarted lets them go.
        #[tokio::test]
        async fn a_session_that_keeps_running_keeps_its_prompts() {
            const SID: &str = "5e55a7a7-0000-0000-0000-000000000928";
            let (server, _) = serve("/fleet/v1/commands/{id}/result", vec![]).await;
            let f = FakeProfiles::new(&[".claude-a"]);
            let cwd = f.root().to_string_lossy().into_owned();
            let job = f.dir(0).join("jobs/5e55a7a7");
            std::fs::create_dir_all(&job).unwrap();
            std::fs::write(job.join("state.json"), r#"{"respawnFlags":[]}"#).unwrap();
            let listed = |state: &str| {
                let row = serde_json::json!([{
                    "id": "5e55a7a7", "sessionId": SID, "name": "s", "cwd": cwd,
                    "kind": "background", "state": state, "pid": 4242,
                }]);
                std::fs::write(f.dir(0).join("agents.json"), row.to_string()).unwrap();
            };
            let set = Arc::new(f.set());
            // A move lets them go where it stops the session: the same ones.
            let moves = Arc::new(crate::fleet::agent::moves::Moves::load(
                &state_dir(&f.cfg()),
                Arc::new(crate::fleet::agent::update::Shared::default()),
            ));
            let link = link_to(server.clone());
            let (cfg, resend) = (f.cfg(), Arc::new(Notify::new()));
            let mctx = move_ctx(&cfg, &set, &link, &moves, &resend, &state_dir(&cfg));
            assert!(Arc::ptr_eq(&mctx.prompts, set.prompts()));
            let run = async |mut v: serde_json::Value| {
                set.prompts().let_go(SID, false);
                for unseen in [true, false] {
                    set.prompts().hold(SID, unseen);
                }
                v["session_id"] = SID.into();
                let id = v.to_string();
                let command = serde_json::from_value(v).unwrap();
                run_one(&f, &set, &server, (&id, command)).await;
                set.prompts().list(SID).len()
            };
            listed("blocked");
            for v in [
                serde_json::json!({"kind": "set_model", "model": "opus"}),
                serde_json::json!({"kind": "respawn"}),
                serde_json::json!({"kind": "rewind", "message_uuid": "m1", "mode": "both"}),
            ] {
                assert_eq!(run(v.clone()).await, 2, "at its prompt: {v}");
            }
            listed("done");
            let v = serde_json::json!({"kind": "set_model", "model": "sonnet"});
            assert_eq!(run(v).await, 0, "restarted");
        }

        /// Handed out again, an answer is not given again: another prompt may be there by now.
        #[tokio::test]
        async fn an_answer_to_a_prompt_runs_once() {
            use crate::fleet::claude::lock;
            use crate::fleet::proto::{MOVED_ON, STOPPED_FOR_MOVE};
            // Moves are marked for the whole process.
            const SID: &str = "a77ac422-0000-0000-0000-000000000001";
            let (server, results) = serve("/fleet/v1/commands/{id}/result", vec![]).await;
            let f = FakeProfiles::new(&[".claude-a"]);
            let cwd = f.root().to_string_lossy().into_owned();
            f.sessions(0, &[("a77ac422", SID, &cwd)]);
            let set = Arc::new(f.set());
            let answer = || Command::AnswerPrompt {
                session_id: SID.into(),
                prompt: "p1".into(),
                digest: "d".into(),
                allow: true,
                words: None,
            };
            run_one(&f, &set, &server, ("cmd-1", answer())).await;
            // It would come to something else now.
            lock::set_moving(SID, "mini-1");
            lock::set_move_stopped(SID);
            for id in ["cmd-1", "cmd-2"] {
                run_one(&f, &set, &server, (id, answer())).await;
            }
            lock::clear_moving(SID);
            let results = results.lock().unwrap();
            let said: Vec<_> = results.iter().map(|r| r["error"].as_str()).collect();
            let (first, now) = (Some(MOVED_ON), Some(STOPPED_FOR_MOVE));
            assert_eq!(said, [first, first, now]);
        }

        fn ledger_has(dir: &Path, id: &str) -> bool {
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| std::fs::read_to_string(e.path()).is_ok_and(|t| t.contains(id)))
        }

        /// Nothing of the message left this machine, so it can be sent again.
        #[tokio::test]
        async fn a_server_that_cant_be_connected_to_is_unreachable_however_long_that_takes() {
            // Takes the connection, and never says a word of TLS.
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            let hangs = tokio::spawn(async move {
                let mut all = Vec::new();
                while let Ok((c, _)) = l.accept().await {
                    all.push(c);
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let mut cfg = AgentConfig::new(
                format!("https://127.0.0.1:{port}"),
                "t".into(),
                "m".into(),
                dir.path().join("cert.pem"),
            );
            cfg.trust = crate::fleet::tls::Trust::System;
            let link = Link::new(&cfg).unwrap();
            let relay = HttpRelay::new(link, dir.path().join("peers-error.json"));
            let req = SendRequest {
                profile: "claude-a".into(),
                to_machine: "mini-1".into(),
                to_session: "s-1".into(),
                from_session: "s-2".into(),
                line: "{}".into(),
            };
            let sent = tokio::time::timeout(Duration::from_secs(40), relay.send(req)).await;
            hangs.abort();
            let sent = sent.expect("no end to connecting");
            assert!(matches!(sent, Err(RelayError::Unreachable(_))), "{sent:?}");
        }

        #[tokio::test]
        async fn http_relay_maps_server_answers() {
            let (server, seen) = serve(
                "/fleet/v1/peers/send",
                vec![
                    (200, r#"{"ok":true}"#),
                    (409, r#"{"error":"unknown sender"}"#),
                    (429, r#"{"error":"too many messages"}"#),
                    (404, r#"{"error":"no such session"}"#),
                    (
                        404,
                        r#"{"error":"the target session is not running (or its machine is offline)"}"#,
                    ),
                    (502, r#"{"error":"session is not running"}"#),
                    (502, r#"{"error":"refused: unknown format"}"#),
                    (502, "<html>bad gateway</html>"),
                    (500, ""),
                    (503, r#"{"error":"down for maintenance"}"#),
                    (403, r#"{"error":"not allowed"}"#),
                    (504, ""),
                ],
            )
            .await;
            let dir = tempfile::tempdir().unwrap();
            let relay = HttpRelay::new(link_to(server), dir.path().join("peers-error.json"));
            let req = SendRequest {
                profile: "claude-a".into(),
                to_machine: "mini-1".into(),
                to_session: "s-1".into(),
                from_session: "s-2".into(),
                line: "{}".into(),
            };
            assert_eq!(relay.send(req.clone()).await, Ok(()));
            assert_eq!(seen.lock().unwrap()[0]["to_session"], "s-1");
            assert_eq!(
                relay.send(req.clone()).await,
                Err(RelayError::UnknownSender)
            );
            assert_eq!(
                relay.send(req.clone()).await,
                Err(RelayError::Refused("too many messages".into()))
            );
            assert_eq!(
                relay.send(req.clone()).await,
                Err(RelayError::Refused("no such session".into()))
            );
            assert_eq!(
                relay.send(req.clone()).await,
                Err(RelayError::UnknownTarget)
            );
            assert_eq!(
                relay.send(req.clone()).await,
                Err(RelayError::UnknownTarget),
                "an older server's not-running answer is retried"
            );
            assert_eq!(
                relay.send(req.clone()).await,
                Err(RelayError::Refused("refused: unknown format".into())),
                "an older server's other delivery errors are never retried"
            );
            assert_eq!(
                relay.send(req.clone()).await,
                Err(RelayError::Unreachable("the server answered 502".into())),
                "a proxy's 502: the server is restarting"
            );
            assert_eq!(
                relay.send(req.clone()).await,
                Err(RelayError::Unreachable("the server answered 500".into()))
            );
            assert_eq!(
                relay.send(req.clone()).await,
                Err(RelayError::Unreachable("down for maintenance".into()))
            );
            assert_eq!(
                relay.send(req.clone()).await,
                Err(RelayError::Refused("not allowed".into()))
            );
            assert_eq!(relay.send(req.clone()).await, Err(RelayError::Timeout));
            let recorded = dir.path().join("peers-error.json");
            assert!(last_relay_error(&recorded).is_some_and(|e| e.contains("timed out")));
            // An old one is no news.
            let old = crate::util::now_ms() - 2 * 3_600_000;
            let text = serde_json::json!({"at_ms": old, "error": "timed out"}).to_string();
            std::fs::write(&recorded, text).unwrap();
            assert_eq!(last_relay_error(&recorded), None);

            let port = crate::test_ports::reserve();
            let gone = HttpRelay::new(
                link_to(format!("http://127.0.0.1:{port}")),
                dir.path().join("peers-error.json"),
            );
            assert!(matches!(
                gone.send(req).await,
                Err(RelayError::Unreachable(_))
            ));
        }
    }

    #[test]
    fn a_dispatch_starts_in_a_subfolder_only_inside_the_repo() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join("backend/src")).unwrap();
        let r = repo.path();
        assert_eq!(start_dir(r, None).unwrap(), r);
        assert_eq!(start_dir(r, Some("")).unwrap(), r);
        assert_eq!(
            start_dir(r, Some("backend/src")).unwrap(),
            r.join("backend/src")
        );
        for bad in ["missing", "../", "backend/../..", "/etc"] {
            assert_eq!(start_dir(r, Some(bad)), None, "{bad}");
        }
    }
    /// A busy machine, or a Claude Code that is just being updated: the last version still counts.
    #[test]
    fn a_version_that_cant_be_asked_for_stays_what_it_was_and_is_asked_for_again_soon() {
        let soon = |v: &KnownVersion| v.due <= Instant::now() + VERSION_AGAIN;
        let known = KnownVersion::after(None, Some("2.1.353".into()));
        assert!(!soon(&known));
        let mut known = known;
        for minutes in [1, 2, 4, 8, 10, 10] {
            known = KnownVersion::after(Some(known), None);
            assert_eq!(known.version.as_deref(), Some("2.1.353"));
            let wait = known.due - Instant::now();
            assert!(wait <= VERSION_AGAIN * minutes && wait > VERSION_AGAIN * (minutes - 1));
        }
        known = KnownVersion::after(Some(known), Some("2.1.360".into()));
        assert_eq!(known.version.as_deref(), Some("2.1.360"));
        assert!(soon(&KnownVersion::after(Some(known), None)));
        assert_eq!(KnownVersion::after(None, None).version, None);
    }

    #[test]
    fn version_drops_the_product_suffix() {
        assert_eq!(
            parse_version("2.1.333 (Claude Code)\n").as_deref(),
            Some("2.1.333")
        );
        assert_eq!(parse_version("2.1.333").as_deref(), Some("2.1.333"));
        assert_eq!(parse_version(" \n"), None);
    }

    /// One the server doesn't take doesn't hold up the next, and isn't sent twice.
    #[tokio::test]
    async fn prompts_to_count_are_sent_once_each() {
        use axum::http::StatusCode;
        let got: Arc<std::sync::Mutex<Vec<PromptCounted>>> = Arc::default();
        let app = {
            let got = got.clone();
            let take = move |axum::Json(c): axum::Json<PromptCounted>| async move {
                let mut got = got.lock().unwrap();
                got.push(c);
                match got.len() {
                    1 => StatusCode::NOT_FOUND,
                    _ => StatusCode::NO_CONTENT,
                }
            };
            axum::Router::new().route("/fleet/v1/prompts/counted", axum::routing::post(take))
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let _server = tokio::spawn(async move { axum::serve(listener, app).await });
        let (to, from) = tokio::sync::mpsc::channel(9);
        let sent: Vec<PromptCounted> = ["s1", "s2"]
            .map(|s| PromptCounted {
                session_id: s.into(),
                kind: Default::default(),
                allowed: None,
            })
            .into();
        for c in &sent {
            to.send(c.clone()).await.unwrap();
        }
        let link = Link::plain(&url, "t");
        let all = async {
            while got.lock().unwrap().len() < sent.len() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            () = count_prompts(&link, from) => unreachable!(),
            () = all => {}
        }
        assert_eq!(*got.lock().unwrap(), sent);
    }
}
