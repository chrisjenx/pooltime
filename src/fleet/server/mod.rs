//! The fleet server: JSON over HTTPS under `/fleet/v1`, an in-memory registry of what the agents
//! report, and the TLS accept loop.

pub mod app;
pub mod auth;
pub mod automated;
pub mod covers;
mod db;
pub mod direct;
pub mod lists;
pub mod local_pool;
pub mod machines;
pub mod mcp;
pub mod moves;
pub mod needs_you;
pub mod notices;
pub mod old_assistant;
pub mod peers;
pub mod pin_order;
pub mod placement;
pub mod prompt_counts;
pub mod push;
pub mod registry;
pub mod remote_update;
pub mod removals;
pub mod rename;
pub mod rollout;
pub mod routes;
pub mod ssh;
pub mod sync;
pub mod told_news;
pub mod transcripts;
pub mod tunnel;
pub mod update;
pub mod uploads;
pub mod weights;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Context;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

use self::auth::{FleetAuth, Role};
use self::registry::{EnqueueError, Registry};
use crate::config::FleetCfg;
use crate::fleet::proto::{Command, CommandResult, Snapshot};
use crate::fleet::tls;

pub use routes::router;

#[derive(Clone, Debug)]
pub struct Settings {
    /// A machine unheard of for this long is offline.
    pub stale_after: Duration,
    /// How long a dispatch, stop or remove waits for the agent's result. A reply's own limit on
    /// the agent (`fleet::claude::actions::REPLY_DEADLINE`) is kept under the default.
    pub command_wait: Duration,
    /// The pool's inference URL as machines reach it: when set, a joining machine also gets its
    /// own proxy key (the daemon's `[fleet] inference_url`).
    pub inference_url: Option<String>,
    /// Where machines in this server's own network reach it directly; `None` says nothing.
    pub direct: Option<direct::Direct>,
    /// An idle `/events` stream sends an SSE comment this often, so clients that time out
    /// silent reads (the phone app, after a network switch) see the connection is alive.
    pub sse_keepalive: Duration,
    /// `[fleet.push]`: remote push notifications.
    pub push: crate::config::PushCfg,
    /// Uploads from views to sessions' machines; `None` takes none.
    pub uploads: Option<uploads::UploadSettings>,
    /// `[fleet.weights]` as the server started.
    pub weights: placement::Weights,
    /// `[fleet] start_on` as the server started.
    pub start_on: crate::fleet::proto::StartOn,
    /// `[fleet.machines]` as the server started; `None`: it can't be read.
    pub machines: Option<weights::Machines>,
    /// `fleet.db`, where what projects cost is sampled for weight suggestions. `None`: none.
    pub fleet_db: Option<PathBuf>,
    /// The pool's paths, whose `config.toml` holds `[fleet.weights]` (re-read when it changes,
    /// written by an Apply). `None`: the weights above, fixed.
    pub config: Option<crate::config::Paths>,
    /// Where the machine join codes an admin asks for (`POST /fleet/v1/machines/join-code`) tell
    /// the machine to connect, and the certificate they pin. `None`: only codes whose request
    /// names a URL can be made.
    pub join: Option<JoinTarget>,
    /// The fleet dir holding `sync.db` (config bundles and secrets for agents). `None`: no config
    /// sync (the routes answer 404, as on an older server).
    pub sync_dir: Option<PathBuf>,
    /// The fleet dir holding `mcp.db` (the MCP sign-in broker). `None`: no broker (its routes
    /// answer 404).
    pub mcp_dir: Option<PathBuf>,
    /// Profiles no machine may adopt MCP sign-ins into (`[fleet] mcp_adopt_refuse`), besides
    /// the work profile, always refused.
    pub adopt_refused_profiles: Vec<String>,
    /// `[fleet.lists]`: whose text assistants' lists keep, and how long. `None`: it can't be read, so
    /// no list is opened.
    pub lists: Option<crate::config::ListsCfg>,
    /// The fleet dir holding the update policy and the machines' versions ([`update`]).
    /// `None`: the default policy, versions kept in memory only.
    pub update_dir: Option<PathBuf>,
    /// How long after its start the server gives the first machine its turn to update.
    pub first_turn_after: Duration,
    /// How this server updates its own host for `pooltime fleet update`. `None`: it can't
    /// (`POST /fleet/v1/update` answers `blocked`).
    pub update_starter: Option<remote_update::StarterRef>,
    /// Where the phone app of this server's release comes from ([`app`]). `None`: phones are offered
    /// no update.
    pub app: Option<app::AppSource>,
    /// The fleet dir holding `moves.json` (sessions being moved between machines). `None`: kept
    /// in memory only.
    pub moves_dir: Option<PathBuf>,
    /// How often moves are ticked and their commands sent again (tests make it faster).
    pub move_timing: moves::MoveTiming,
    /// The fleet dir holding `sessions.json`, the machines' last known sessions, so machines
    /// still offline after a restart are listed with them ([`registry::Known`]). `None`: kept
    /// in memory only.
    pub known_dir: Option<PathBuf>,
    /// A standalone server's pool, on its own host or over https: machines' inference is
    /// forwarded there ([`local_pool`]). A server inside a pool uses that pool instead.
    pub local_pool: Option<Arc<local_pool::LocalPool>>,
    /// The pooltime home whose client keys ([`crate::client_keys`]) may use the inference relay.
    /// `None`: none may.
    pub keys_home: Option<PathBuf>,
    /// Names machines reach this host by (advertised names, the bind address), for the pool
    /// URLs a machine's profiles may use ([`local_pool::relay_names`]).
    pub relay_hosts: Vec<String>,
    /// The pool's network URL as machines were given it, when not `inference_url` (a
    /// standalone server reads `[fleet] inference_url` from `config.toml` for this only).
    pub relay_url_hint: Option<String>,
    /// Machines' inference being relayed now (answers included), so stopping waits for it.
    pub relays_in_flight: InFlight,
    /// Port tunnels, attach streams and SSH connections being paired or open.
    pub pairings: tunnel::Pairings,
}

/// The default server URL and trust a join code made by the server itself carries, the same
/// `pooltime server add-machine` puts in one: the saved join URL ([`SavedJoin`]), else the first
/// advertised host, pinned to this server's certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinTarget {
    pub url: String,
    /// Codes trust the system's certificate authorities (a server behind a proxy with a public
    /// certificate); else they pin `fingerprint`.
    pub system: bool,
    pub fingerprint: String,
    /// curl's `--pinnedpubkey` for this server's own key ([`tls::spki_pin`]), for setup
    /// one-liners under pinned trust.
    pub spki: String,
    /// The fleet dir whose saved join URL ([`SavedJoin`]) overrides `url` and `system` as it is
    /// now, so `pooltime server join-url` applies without a restart.
    pub saved_in: Option<std::path::PathBuf>,
}

impl JoinTarget {
    /// The target under `fleet_dir` for a server with `material`, advertising `advertise` on
    /// `port` (as `Hosted` and `add-machine` see them).
    pub fn under(
        fleet_dir: &Path,
        advertise: &[String],
        port: Option<u16>,
        material: &tls::TlsMaterial,
    ) -> JoinTarget {
        JoinTarget {
            url: default_join_url(fleet_dir, advertise, port),
            system: false,
            fingerprint: material.fingerprint.clone(),
            spki: tls::spki_pin(material).unwrap_or_default(),
            saved_in: Some(fleet_dir.to_path_buf()),
        }
    }

    /// The URL and whether codes trust the system's authorities, the saved join URL first.
    pub fn current(&self) -> (String, bool) {
        match self.saved_in.as_deref().and_then(SavedJoin::load) {
            Some(saved) => (saved.url, saved.trust == SavedTrust::System),
            None => (self.url.clone(), self.system),
        }
    }
}

/// The join URL and trust an operator saved (`pooltime server join-url`), for when the
/// advertised host isn't how machines reach the server (a reverse proxy with a public URL).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedJoin {
    pub url: String,
    pub trust: SavedTrust,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedTrust {
    Pinned,
    System,
}

const JOIN_FILE: &str = "join.json";

impl SavedJoin {
    pub fn load(fleet_dir: &Path) -> Option<SavedJoin> {
        let bytes = std::fs::read(fleet_dir.join(JOIN_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save(&self, fleet_dir: &Path) -> anyhow::Result<()> {
        tls::create_private_dir(fleet_dir)?;
        crate::fsutil::atomic_write(
            &fleet_dir.join(JOIN_FILE),
            &serde_json::to_vec_pretty(self)?,
            0o600,
        )?;
        Ok(())
    }

    pub fn clear(fleet_dir: &Path) -> anyhow::Result<bool> {
        match std::fs::remove_file(fleet_dir.join(JOIN_FILE)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

/// The machines' last known sessions under [`Settings::known_dir`].
const KNOWN_FILE: &str = "sessions.json";

/// How often the machines' last known sessions are looked at, and saved when a machine's
/// sessions, profiles or capabilities changed or it went offline or came back.
const KNOWN_SAVE: Duration = Duration::from_secs(10);

/// Saved again at least this often while anything is kept, so "offline since" after a restart
/// is off by at most this much.
const KNOWN_REFRESH: Duration = Duration::from_secs(10 * 60);

/// What the last save of `sessions.json` held ([`registry::Registry::known_key`]) and when.
#[derive(Debug, Default)]
struct KnownSaved {
    key: Option<u64>,
    at: Option<Instant>,
}

/// `sessions.json` under `dir`; none when missing or unreadable (logged).
fn load_known(dir: &Path) -> Option<registry::Known> {
    let bytes = std::fs::read(dir.join(KNOWN_FILE)).ok()?;
    serde_json::from_slice(&bytes)
        .map_err(|e| tracing::warn!(error = %e, "ignoring sessions.json"))
        .ok()
}

/// Default [`Settings::sse_keepalive`].
pub const SSE_KEEPALIVE: Duration = Duration::from_secs(15);

impl Default for Settings {
    fn default() -> Self {
        Settings {
            stale_after: Duration::from_secs(15),
            command_wait: Duration::from_secs(60),
            inference_url: None,
            direct: None,
            sse_keepalive: SSE_KEEPALIVE,
            push: Default::default(),
            uploads: None,
            weights: placement::Weights::new(),
            start_on: Default::default(),
            machines: Some(Default::default()),
            fleet_db: None,
            config: None,
            join: None,
            sync_dir: None,
            mcp_dir: None,
            adopt_refused_profiles: Vec::new(),
            lists: Some(Default::default()),
            update_dir: None,
            first_turn_after: rollout::FIRST_AFTER,
            update_starter: None,
            app: None,
            moves_dir: None,
            move_timing: moves::MoveTiming::default(),
            known_dir: None,
            local_pool: None,
            keys_home: None,
            relay_hosts: Vec::new(),
            relay_url_hint: None,
            relays_in_flight: InFlight::default(),
            pairings: tunnel::Pairings::default(),
        }
    }
}

/// Requests in flight, counted until their answer's body ends or is dropped; and whether new
/// ones are still taken.
#[derive(Clone, Debug, Default)]
pub struct InFlight {
    count: Arc<std::sync::atomic::AtomicUsize>,
    closed: Arc<std::sync::atomic::AtomicBool>,
}

impl InFlight {
    /// One more request, until the guard is dropped.
    pub fn enter(&self) -> InFlightGuard {
        self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        InFlightGuard(self.count.clone())
    }

    pub fn count(&self) -> usize {
        self.count.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Take no new request from now on (the pool this server runs in is stopping): those in
    /// flight finish.
    pub fn close(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Take new requests again (a stop that didn't happen).
    pub fn reopen(&self) {
        self.closed
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Wait until none is in flight.
    pub async fn idle(&self) {
        while self.count() > 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// One request of an [`InFlight`].
#[derive(Debug)]
pub struct InFlightGuard(Arc<std::sync::atomic::AtomicUsize>);

impl InFlightGuard {
    /// `body`, holding this guard until it ends or is dropped.
    pub fn hold(self, body: axum::body::Body) -> axum::body::Body {
        axum::body::Body::new(HeldBody {
            inner: body,
            _guard: self,
        })
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A body owning an [`InFlightGuard`]; frames, size hints and trailers pass through.
struct HeldBody {
    inner: axum::body::Body,
    _guard: InFlightGuard,
}

impl http_body::Body for HeldBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::pin::Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

pub struct FleetState {
    pub auth: FleetAuth,
    pub settings: Settings,
    /// The pool this server runs in (admins' pool calls).
    pub pool: Arc<std::sync::OnceLock<Pool>>,
    registry: Mutex<Registry>,
    /// Removals of sessions that can't be reached. Locked before the registry.
    removals: Mutex<removals::RemovalStore>,
    changed: watch::Sender<u64>,
    /// Live transcript batches for the views streaming a session.
    pub transcripts: transcripts::Hubs,
    /// Push notifications ([`FleetState::start_push`]).
    pub push: push::Push,
    /// Whether the owner is at a view ([`push::presence`]): pushes wait while they are.
    pub presence: push::presence::Presence,
    /// Files views upload for sessions' machines; `None` when this server takes none.
    pub uploads: Option<uploads::Uploads>,
    /// [`FleetState::snapshot_json`] with what the registry's lacks.
    whole_json: Mutex<Option<WholeJson>>,
    /// `[fleet.weights]`, re-read when `config.toml` changes.
    weights_file: Mutex<weights::WeightsFile>,
    /// What projects cost, for weight suggestions; `None` without a `fleet.db`.
    pub weight_store: Option<weights::WeightStore>,
    /// The tags of automated sessions; `None` without a `fleet.db` (kept in memory only).
    automated: Option<automated::AutomatedStore>,
    /// The flags of sessions that need the owner; `None` without a `fleet.db` (kept in memory
    /// only). Its lock is held over every change of one.
    needs_you: Mutex<Option<needs_you::NeedsYouStore>>,
    /// `None` without a `fleet.db`: nothing is counted.
    prompt_counts: Option<prompt_counts::PromptCountStore>,
    /// The order of pinned sessions; `None` without a `fleet.db` (kept in memory only). Its lock
    /// is held over every change of the order.
    pins: Mutex<Option<pin_order::PinOrderStore>>,
    /// The sessions the owner untagged ([`FleetState::tag_by_owner`]).
    owned: Mutex<std::collections::HashSet<String>>,
    /// When each machine was last sampled for it.
    sampled: Mutex<std::collections::HashMap<String, Instant>>,
    /// Machine join codes each admin made lately ([`JOIN_CODE_LIMIT`]).
    join_codes: Mutex<std::collections::HashMap<String, Vec<Instant>>>,
    /// Config bundles and secrets for agents; `None` when off or `sync.db` can't be opened.
    pub sync: Option<sync::SyncStore>,
    /// The assistants' lists; `None` without a `fleet.db`.
    pub lists: Option<Arc<lists::ListStore>>,
    /// The lists that are on, as last read.
    asking: lists::asking::Known,
    /// The MCP sign-in broker; `None` when off or `mcp.db` can't be opened.
    pub mcp: Option<mcp::Broker>,
    /// The update policy, re-read when its file changes.
    update_policy: Mutex<update::PolicyFile>,
    /// Each machine's versions and last update, as reported.
    versions: Mutex<update::VersionBook>,
    /// Peer messages each machine sent lately ([`peers::RateLimit`]).
    peer_sends: Mutex<peers::RateLimit>,
    /// A test holds the limiter's clock still, so no token refills however slow the machine is.
    #[cfg(test)]
    peer_clock: Mutex<Option<Instant>>,
    /// Each machine's `fleet_start` calls lately ([`peers::Starts`]).
    fleet_starts: Mutex<peers::Starts>,
    /// `pooltime fleet update`: the host's update and the nudge.
    pub remote_update: Arc<remote_update::RemoteUpdate>,
    /// The phone app of this server's release.
    pub app: Arc<app::AppFiles>,
    /// Which machine may go to the fleet's version now.
    rollout: Mutex<rollout::Rollout>,
    /// When this server process started.
    started: Instant,
    /// Sessions being moved between machines ([`moves`]).
    moves: Mutex<moves::MoveStore>,
}

/// How many machine join codes one admin may make per [`JOIN_CODE_WINDOW`] through the API.
/// Onboarding makes one per machine (and one again after a failed join); more means something
/// is looping, or a token is being misused.
pub const JOIN_CODE_LIMIT: usize = 10;
pub const JOIN_CODE_WINDOW: Duration = Duration::from_secs(10 * 60);

/// A snapshot's JSON with `owner_active` and the failed update: the registry's JSON it was made
/// from, those two, and the result.
type WholeJson = (
    Arc<str>,
    bool,
    Option<crate::fleet::proto::UpdateProblem>,
    Arc<str>,
);

/// Why [`FleetState::call`] got no answer.
#[derive(Debug, PartialEq, Eq)]
pub enum CallError {
    /// The machine is offline or its agent lacks the command.
    Enqueue(EnqueueError),
    /// No answer within the wait (the command is cancelled).
    Timeout,
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Enqueue(e) => e.fmt(f),
            CallError::Timeout => f.write_str("the machine did not answer in time"),
        }
    }
}

/// Drops a pending command (and its queued copy) unless disarmed by a delivered result.
struct CancelOnDrop<'a> {
    state: &'a FleetState,
    id: Option<String>,
}

impl CancelOnDrop<'_> {
    fn disarm(mut self) {
        self.id = None;
    }
}

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.state.registry().cancel(&id);
        }
    }
}

impl FleetState {
    pub fn new(auth: FleetAuth, settings: Settings) -> Arc<FleetState> {
        Self::in_pool(auth, settings, Arc::default())
    }

    fn in_pool(
        auth: FleetAuth,
        settings: Settings,
        pool: Arc<std::sync::OnceLock<Pool>>,
    ) -> Arc<FleetState> {
        let uploads = settings
            .uploads
            .clone()
            .and_then(|cfg| match uploads::Uploads::new(cfg) {
                Ok(u) => Some(u),
                Err(e) => {
                    tracing::warn!(error = %e, "fleet uploads are off: their folder can't be set up");
                    None
                }
            });
        let mut registry = Registry::new(settings.stale_after);
        registry.set_weights(settings.weights.clone());
        registry.set_start_on(settings.start_on);
        let weight_store = settings.fleet_db.as_deref().and_then(|db| {
            weights::WeightStore::open(db)
                .map_err(|e| {
                    tracing::warn!(error = %format!("{e:#}"), "fleet weight suggestions are off: fleet.db");
                })
                .ok()
        });
        let mut owned = std::collections::HashSet::new();
        let automated = settings.fleet_db.as_deref().and_then(|db| {
            automated::AutomatedStore::open(db)
                .and_then(|store| {
                    for (id, tag) in store.all()? {
                        registry.set_automated(&id, Some(tag));
                    }
                    owned.extend(store.owned()?);
                    Ok(store)
                })
                .map_err(|e| {
                    tracing::warn!(error = %format!("{e:#}"), "automated tags won't outlast a restart: fleet.db");
                })
                .ok()
        });
        let needs_you = settings.fleet_db.as_deref().and_then(|db| {
            needs_you::NeedsYouStore::open(db)
                .and_then(|store| {
                    for (id, flag) in store.all()? {
                        registry.set_needs_you(&id, Some(flag));
                    }
                    for (id, shell) in store.dismissed()? {
                        registry.dismiss_shell(&id, &shell);
                    }
                    for (id, flag) in store.told()? {
                        registry.tell_flags(&id, &[flag]);
                    }
                    registry.set_news(store.news()?);
                    Ok(store)
                })
                .map_err(|e| {
                    tracing::warn!(error = %format!("{e:#}"), "needs-you flags won't outlast a restart: fleet.db");
                })
                .ok()
        });
        let prompt_counts = settings.fleet_db.as_deref().and_then(|db| {
            prompt_counts::PromptCountStore::open(db)
                .map_err(|e| {
                    tracing::warn!(error = %format!("{e:#}"), "permission prompts are not counted: fleet.db");
                })
                .ok()
        });
        let pins = settings.fleet_db.as_deref().and_then(|db| {
            pin_order::PinOrderStore::open(db)
                .and_then(|store| {
                    registry.set_pin_order(store.load()?);
                    Ok(store)
                })
                .map_err(|e| {
                    tracing::warn!(error = %format!("{e:#}"), "the order of pins won't outlast a restart: fleet.db");
                })
                .ok()
        });
        let weights_file = weights::WeightsFile::new(
            settings.config.as_ref().map(|p| p.config.clone()),
            settings.weights.clone(),
        )
        .starting_on(settings.start_on)
        .with_machines(settings.machines.clone());
        if uploads.is_some() {
            registry.advertise(crate::fleet::proto::server_capability::UPLOADS);
        }
        let sync = settings.sync_dir.as_deref().and_then(|dir| {
            sync::SyncStore::open(dir)
                .map_err(|e| {
                    tracing::warn!(error = %format!("{e:#}"), "fleet config sync is off: sync.db");
                })
                .ok()
        });
        if sync.is_some() {
            registry.advertise(crate::fleet::proto::server_capability::CONFIG_SYNC);
        }
        let mcp = settings.mcp_dir.as_deref().and_then(|dir| {
            mcp::Broker::open(dir)
                .map_err(|e| {
                    tracing::warn!(error = %format!("{e:#}"), "fleet MCP broker is off: mcp.db");
                })
                .ok()
        });
        if mcp.is_some() {
            registry.advertise(crate::fleet::proto::server_capability::MCP_BROKER);
        }
        let lists_in = settings.fleet_db.as_deref().zip(settings.lists.clone());
        let lists = lists_in.and_then(|(db, cfg)| {
            lists::ListStore::open(db, cfg)
                .map_err(|e| {
                    tracing::warn!(error = %format!("{e:#}"), "assistants' lists are off: fleet.db");
                })
                .ok()
                .map(Arc::new)
        });
        if lists.is_some() {
            registry.advertise(crate::fleet::proto::server_capability::LISTS);
            registry.advertise(crate::fleet::proto::server_capability::LIST_STATES);
            registry.advertise(crate::fleet::proto::server_capability::ASSISTANT_CHECK);
        }
        let update_policy = update::PolicyFile::new(settings.update_dir.clone());
        let versions = update::VersionBook::open(settings.update_dir.as_deref());
        let rollout = rollout::Rollout::open(settings.update_dir.as_deref());
        let remote_update = Arc::new(remote_update::RemoteUpdate::new(
            settings.update_dir.clone(),
            settings.update_starter.as_ref().map(|s| s.0.clone()),
            crate::version::Version::parse(env!("CARGO_PKG_VERSION")).expect("own version"),
        ));
        let app = Arc::new(app::AppFiles::new(settings.app.clone()));
        if let Some(known) = settings.known_dir.as_deref().and_then(load_known) {
            registry.restore(known, Instant::now());
        }
        let moves = moves::MoveStore::open(settings.moves_dir.as_deref());
        registry.set_moves(moves.overlay(std::time::SystemTime::now()));
        let removals = removals::RemovalStore::open(settings.moves_dir.as_deref());
        registry.set_removed(removals.ids());
        registry.advertise(crate::fleet::proto::server_capability::MOVE);
        registry.advertise(crate::fleet::proto::server_capability::MOVE_CHECK);
        registry.advertise(crate::fleet::proto::server_capability::PROMPT_ANSWERS);
        let push = push::Push::from_cfg(&settings.push).keep_in(settings.fleet_db.as_deref());
        if push.tells_of_waits() {
            registry.advertise(crate::fleet::proto::server_capability::APP_PRESENCE);
        }
        let state = Arc::new(FleetState {
            rollout: Mutex::new(rollout),
            started: Instant::now(),
            remote_update,
            app,
            moves: Mutex::new(moves),
            update_policy: Mutex::new(update_policy),
            versions: Mutex::new(versions),
            auth,
            pool,
            uploads,
            push,
            presence: Default::default(),
            registry: Mutex::new(registry),
            removals: Mutex::new(removals),
            whole_json: Mutex::new(None),
            join_codes: Mutex::default(),
            settings,
            changed: watch::channel(0).0,
            transcripts: Default::default(),
            weights_file: Mutex::new(weights_file),
            weight_store,
            automated,
            needs_you: Mutex::new(needs_you),
            prompt_counts,
            pins: Mutex::new(pins),
            owned: Mutex::new(owned),
            sampled: Default::default(),
            sync,
            lists,
            asking: Default::default(),
            mcp,
            peer_sends: Mutex::default(),
            #[cfg(test)]
            peer_clock: Mutex::new(None),
            fleet_starts: Mutex::default(),
        });
        state.finish_renames();
        state
    }

    /// The time the peer-send limiter reads: `now`, but in a test that holds the clock, that one.
    fn peer_clock(&self, now: Instant) -> Instant {
        #[cfg(test)]
        if let Some(held) = *self.peer_clock.lock().unwrap_or_else(|e| e.into_inner()) {
            return held;
        }
        now
    }

    /// Sample what `machine`'s working sessions cost now (at most once per
    /// [`weights::SAMPLE_EVERY`]), off the async threads.
    pub fn sample_weights(&self, machine: &str) {
        let Some(store) = self.weight_store.clone() else {
            return;
        };
        let now = Instant::now();
        {
            let mut sampled = self.sampled.lock().unwrap_or_else(|e| e.into_inner());
            if sampled
                .get(machine)
                .is_some_and(|at| now.saturating_duration_since(*at) < weights::SAMPLE_EVERY)
            {
                return;
            }
            sampled.insert(machine.to_owned(), now);
        }
        self.refresh_weights();
        let (samples, w) = {
            let reg = self.registry();
            let w = reg.weights().clone();
            let samples = reg
                .report_of(machine)
                .map(|r| weights::samples(&w, r, &|s| reg.is_light(s)))
                .unwrap_or_default();
            (samples, w)
        };
        if samples.is_empty() {
            return;
        }
        let machine = machine.to_owned();
        let at = crate::util::now_ms();
        // Not awaited: the report's answer never waits on the database.
        drop(tokio::task::spawn_blocking(move || {
            if let Err(e) = store.record(&machine, &samples, &w, at) {
                tracing::warn!(error = %format!("{e:#}"), "fleet weights: could not record samples");
            }
        }));
    }

    /// Every project's weight, observed cost and suggestion.
    pub fn weight_rows(&self) -> anyhow::Result<Vec<weights::WeightRow>> {
        self.refresh_weights();
        let w = self.registry().weights().clone();
        match &self.weight_store {
            Some(s) => s.rows(&w),
            None => Ok(w
                .iter()
                .map(|(p, v)| weights::WeightRow {
                    project: p.clone(),
                    weight: *v,
                    class: crate::config::ProjectWeight(*v).label(),
                    configured: true,
                    ..Default::default()
                })
                .collect()),
        }
    }

    /// Set (or with `None`, clear) `project`'s weight in `config.toml` and use it at once.
    pub fn set_weight(
        &self,
        project: &str,
        weight: Option<crate::config::ProjectWeight>,
    ) -> anyhow::Result<()> {
        let paths = self
            .settings
            .config
            .as_ref()
            .context("this fleet server has no config.toml to write")?;
        weights::write(paths, project, weight)?;
        self.reread_config();
        Ok(())
    }

    /// Set `[fleet] start_on` in `config.toml` and use it at once.
    pub fn set_start_on(&self, on: crate::fleet::proto::StartOn) -> anyhow::Result<()> {
        let paths = self
            .settings
            .config
            .as_ref()
            .context("this fleet server has no config.toml to write")?;
        weights::write_start_on(paths, on)?;
        self.reread_config();
        self.bump();
        Ok(())
    }

    /// [`FleetState::refresh_weights`] of a file just written, whatever its modification time.
    fn reread_config(&self) {
        self.weights_file
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .forget();
        self.refresh_weights();
    }

    /// Bring the registry's project weights and `start_on` up to date with `config.toml`.
    pub fn refresh_weights(&self) {
        let mut f = self.weights_file.lock().unwrap_or_else(|e| e.into_inner());
        let (w, changed) = f.current();
        if changed {
            tracing::info!(
                projects = w.len(),
                "fleet weights, start_on and machines reloaded"
            );
            let w = w.clone();
            let mut reg = self.registry();
            reg.set_weights(w);
            reg.set_start_on(f.start_on());
        }
    }

    /// The cleanup times `config.toml` sets for `machine`, as it is now; `None` when that can't be
    /// told.
    pub fn cleanup_times(&self, machine: &str) -> Option<crate::fleet::proto::CleanupTimes> {
        // Before the file: a rename that ends in between has moved them there.
        let renames = self.auth.unfinished_renames().ok()?;
        self.refresh_weights();
        let f = self.weights_file.lock().unwrap_or_else(|e| e.into_inner());
        let all = f.machines()?;
        // They still stand under the name it had.
        let under_old = |(old, new): &(String, String)| new == machine && all.contains_key(old);
        if renames.iter().any(under_old) {
            return None;
        }
        Some(
            all.get(machine)
                .map(|m| m.cleanup.valid())
                .unwrap_or_default(),
        )
    }

    /// Start sending push notifications for session changes, when `[fleet.push]` is on and its
    /// service account loaded. Needs a tokio runtime.
    pub fn start_push(self: &Arc<Self>) {
        self.start_presence_watch();
        self.start_rollout_watch();
        push::spawn(self);
    }

    /// Whether the owner is at a view now ([`push::presence::Presence::active`]).
    pub fn owner_active(&self) -> bool {
        self.presence
            .active(Instant::now(), self.settings.push.idle_after)
    }

    /// A view reported presence: wake the snapshot's subscribers (and the push loop) when that
    /// makes the owner active, or no longer.
    pub fn presence_report(&self, principal: &str, r: push::presence::Report) {
        let now = Instant::now();
        self.presence
            .report(principal, &r, now, self.settings.push.idle_after);
        self.check_presence(now);
    }

    fn check_presence(&self, now: Instant) {
        let (_, flipped) = self.presence.flipped(now, self.settings.push.idle_after);
        if flipped {
            self.bump();
        }
    }

    /// The owner goes idle without any report (the cool-off ran out): notice it now and then.
    fn start_presence_watch(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(PRESENCE_TICK).await;
                let Some(state) = weak.upgrade() else { return };
                state.check_presence(Instant::now());
            }
        });
    }

    /// Delete expired uploads and move packs now and then (each upload call sweeps too), so a
    /// pack nobody asks for again still goes its 2 hours after upload. Needs a tokio runtime.
    pub fn start_upload_sweeps(self: &Arc<Self>) {
        if self.uploads.is_none() {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(UPLOAD_SWEEP).await;
                let Some(state) = weak.upgrade() else { return };
                if let Some(u) = &state.uploads {
                    u.sweep(Instant::now());
                }
            }
        });
    }

    /// Drop machines whose machine token was revoked (`pooltime server revoke` writes the
    /// database from another process) from the snapshot. Returns whether any went.
    pub fn forget_revoked(self: &Arc<Self>) -> bool {
        // An old copy kept on a machine that left: nothing there to remove any more.
        self.forget_kept_on_gone();
        let (gone, live) = {
            let mut registry = self.registry();
            // Read with the registry held: a rename changes both at once.
            match self.auth.active_names(Role::Machine) {
                Ok(live) => (registry.retain_machines(|name| live.contains(name)), live),
                Err(e) => {
                    tracing::warn!("listing live machine tokens failed: {e:#}");
                    return false;
                }
            }
        };
        // Also one that this server hasn't heard of since it started.
        let let_go = self.rollout().keep_only(&live);
        if gone || let_go {
            self.bump();
        }
        gone
    }

    /// Close port tunnels, attach streams and SSH connections whose machine or asker lost its
    /// token (`pooltime server revoke`), on both sides. How many.
    pub fn close_revoked_pairings(&self) -> usize {
        self.settings.pairings.close_revoked(&self.auth)
    }

    /// Check for revoked machines now and then. Needs a tokio runtime. What is joined may outlast
    /// this state ([`tunnel::Pairings`]): its tokens are checked until the last one ends.
    pub fn start_revoked_sweeps(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let (pairings, auth) = (self.settings.pairings.clone(), self.auth.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(REVOKED_SWEEP).await;
                match weak.upgrade() {
                    Some(state) => {
                        state.forget_revoked();
                    }
                    None if pairings.lock().is_empty() => return,
                    None => {}
                }
                pairings.close_revoked(&auth);
            }
        });
    }

    /// Save the machines' last known sessions now and then, when they changed ([`KNOWN_SAVE`]).
    /// Needs a tokio runtime.
    pub fn start_known_saves(self: &Arc<Self>) {
        let Some(dir) = self.settings.known_dir.clone() else {
            return;
        };
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut saved = KnownSaved::default();
            loop {
                tokio::time::sleep(KNOWN_SAVE).await;
                let Some(state) = weak.upgrade() else { return };
                let now = Instant::now();
                let Some((key, bytes)) = state.known_due(&saved, now) else {
                    continue;
                };
                drop(state);
                // The file can be made again from the next reports, so no fsync; off the
                // runtime's threads.
                let path = dir.join(KNOWN_FILE);
                let wrote = crate::background::blocking(move || {
                    crate::fsutil::atomic_write_relaxed(&path, &bytes, 0o600)
                })
                .await;
                match wrote {
                    Ok(Ok(())) => {
                        saved = KnownSaved {
                            key: Some(key),
                            at: Some(now),
                        }
                    }
                    Ok(Err(e)) => tracing::warn!(error = %e, "can't save the machines' sessions"),
                    Err(e) => tracing::warn!(error = %e, "saving the machines' sessions failed"),
                }
            }
        });
    }

    /// What to write to `sessions.json` now, with its key: `None` while nothing worth saving
    /// changed since `saved` and it is less than [`KNOWN_REFRESH`] old.
    fn known_due(&self, saved: &KnownSaved, now: Instant) -> Option<(u64, Vec<u8>)> {
        let reg = self.registry();
        let key = reg.known_key(now);
        let fresh = saved
            .at
            .is_some_and(|t| now.saturating_duration_since(t) < KNOWN_REFRESH);
        if saved.key == Some(key) && fresh {
            return None;
        }
        let known = reg.known(now);
        drop(reg);
        serde_json::to_vec(&known).ok().map(|b| (key, b))
    }

    /// Re-push peer snapshots when a machine goes offline (reports push them otherwise). Needs a
    /// tokio runtime.
    pub fn start_peer_sweeps(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let every = (self.settings.stale_after / 3).clamp(Duration::from_secs(1), PEER_SWEEP);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(state) = weak.upgrade() else { return };
                state.registry().sweep_peers(Instant::now());
            }
        });
    }

    /// Count a machine join code `admin` makes at `now`: `Err(wait)` when it is over
    /// [`JOIN_CODE_LIMIT`] in the last [`JOIN_CODE_WINDOW`] (then nothing is counted).
    pub(crate) fn take_join_code(&self, admin: &str, now: Instant) -> Result<(), Duration> {
        let mut all = self.join_codes.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|_, times| {
            times.retain(|t| now.saturating_duration_since(*t) < JOIN_CODE_WINDOW);
            !times.is_empty()
        });
        let times = all.entry(admin.to_owned()).or_default();
        if times.len() >= JOIN_CODE_LIMIT {
            let oldest = times.iter().min().copied().unwrap_or(now);
            return Err(JOIN_CODE_WINDOW.saturating_sub(now.saturating_duration_since(oldest)));
        }
        times.push(now);
        Ok(())
    }

    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn removals(&self) -> MutexGuard<'_, removals::RemovalStore> {
        self.removals.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tunnels(&self) -> MutexGuard<'_, tunnel::Tunnels> {
        self.settings.pairings.lock()
    }

    /// Port tunnels being paired or open.
    pub fn tunnel_count(&self) -> usize {
        self.tunnels().len()
    }

    /// Tunnels and attach streams whose machine has joined (spliced).
    pub fn open_tunnel_count(&self) -> usize {
        self.tunnels().open_count()
    }

    fn bump(&self) {
        self.changed.send_modify(|v| *v += 1);
    }

    /// Change the fleet's order of pinned sessions to what `f` makes of it and of the sessions
    /// as their machines report them, and show it to every view.
    fn change_pin_order<T>(
        &self,
        f: impl FnOnce(&[String], &[crate::fleet::proto::FleetSession]) -> Option<(Vec<String>, T)>,
    ) -> anyhow::Result<Option<T>> {
        let store = self.pins.lock().unwrap_or_else(|e| e.into_inner());
        let made = {
            let reg = self.registry();
            f(reg.pin_order(), &reg.reported_sessions(Instant::now()))
        };
        let Some((order, out)) = made else {
            return Ok(None);
        };
        if let Some(store) = store.as_ref() {
            store.save(&order)?;
        }
        self.registry().set_pin_order(order);
        self.bump();
        Ok(Some(out))
    }

    /// Give the pins that have no place in the fleet's order yet the last ones.
    pub fn settle_pins(&self) -> anyhow::Result<()> {
        self.change_pin_order(|order, rows| Some((pin_order::settle(order, rows)?, ())))
            .map(drop)
    }

    /// Move the pinned session `session_id` to place `to` of the fleet's order. `None` when it
    /// is not pinned; else the place in its own machine's pin list that goes with it, when that
    /// changes too.
    pub fn move_pin(&self, session_id: &str, to: u32) -> anyhow::Result<Option<Option<u32>>> {
        self.change_pin_order(|order, rows| {
            pin_order::move_to(order, rows, session_id, to as usize)
                .map(|m| (m.order, m.on_machine))
        })
    }

    /// `session_id` was pinned or unpinned: pinned next, it goes last, as in Claude Code.
    pub fn forget_pin_place(&self, session_id: &str) -> anyhow::Result<()> {
        self.change_pin_order(|order, _| {
            let mut order = order.to_vec();
            let i = order.iter().position(|id| id == session_id)?;
            order.remove(i);
            Some((order, ()))
        })
        .map(drop)
    }

    /// Tag `session_id` automated, or (`None`) untag it, and show it to every view.
    pub fn tag(
        &self,
        session_id: &str,
        tag: Option<crate::fleet::proto::Automated>,
    ) -> anyhow::Result<()> {
        self.update_tag(session_id, |_, _| tag).map(drop)
    }

    /// Change `session_id`'s tag to what `f` makes of it, with no other change in between; `f`
    /// also hears whether the owner made the session theirs ([`FleetState::tag_by_owner`]). The
    /// tag it has now.
    pub fn update_tag(
        &self,
        session_id: &str,
        f: impl FnOnce(
            Option<crate::fleet::proto::Automated>,
            bool,
        ) -> Option<crate::fleet::proto::Automated>,
    ) -> anyhow::Result<Option<crate::fleet::proto::Automated>> {
        let owned = self.owned();
        self.update_tag_locked(&owned, session_id, f)
    }

    /// The owner tags `session_id` automated (keeping its hold), or untags it: then it stays
    /// theirs, whatever a session says, until they tag it again.
    pub fn tag_by_owner(&self, session_id: &str, on: bool) -> anyhow::Result<()> {
        let mut owned = self.owned();
        if let Some(store) = &self.automated {
            store.set_owned(session_id, !on)?;
        }
        if on {
            owned.remove(session_id);
        } else {
            owned.insert(session_id.to_owned());
        }
        self.update_tag_locked(&owned, session_id, |tag, _| {
            on.then(|| tag.unwrap_or_default())
        })
        .map(drop)
    }

    /// Whether the owner took the tag off `session_id` themselves.
    pub(super) fn is_owned(&self, session_id: &str) -> bool {
        self.owned().contains(session_id)
    }

    /// The sessions the owner untagged. Its lock is held over every change of a tag.
    fn owned(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
        self.owned.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update_tag_locked(
        &self,
        owned: &std::collections::HashSet<String>,
        session_id: &str,
        f: impl FnOnce(
            Option<crate::fleet::proto::Automated>,
            bool,
        ) -> Option<crate::fleet::proto::Automated>,
    ) -> anyhow::Result<Option<crate::fleet::proto::Automated>> {
        let old = self.registry().automated(session_id).cloned();
        let new = f(old.clone(), owned.contains(session_id));
        if new == old {
            return Ok(new);
        }
        if let Some(store) = &self.automated {
            match &new {
                Some(t) => store.put(session_id, t)?,
                None => store.delete(session_id)?,
            }
        }
        self.registry().set_automated(session_id, new.clone());
        self.bump();
        Ok(new)
    }

    /// Queue `command` for `machine` and wait up to `wait` for the agent's answer. The command is
    /// cancelled on timeout and also when this future is dropped (a caller that disconnected).
    /// Every command but a read wakes the `/events` streams.
    pub async fn call(
        &self,
        machine: &str,
        command: Command,
        wait: Duration,
    ) -> Result<CommandResult, CallError> {
        self.call_with(machine, command, wait, true).await
    }

    /// [`FleetState::call`] that never wakes the `/events` streams: for a peek, which changes nothing
    /// a view shows.
    pub(crate) async fn call_quietly(
        &self,
        machine: &str,
        command: Command,
        wait: Duration,
    ) -> Result<CommandResult, CallError> {
        self.call_with(machine, command, wait, false).await
    }

    async fn call_with(
        &self,
        machine: &str,
        command: Command,
        wait: Duration,
        wakes: bool,
    ) -> Result<CommandResult, CallError> {
        // Reads (transcript pages, the 20 s transcript lease renewals, files and file lists) and
        // peer traffic change nothing a view shows, so they do not wake every `/events` stream.
        let reads = matches!(
            command,
            Command::Transcript { .. }
                | Command::TranscriptWatch { .. }
                | Command::ListFiles { .. }
                | Command::ReadFile { .. }
                | Command::RewindPoints { .. }
                | Command::Prompts { .. }
                | Command::Pulls { .. }
                | Command::RunCheck { .. }
                | Command::ReadScript { .. }
                | Command::Rewind { dry_run: true, .. }
                | Command::Peers { .. }
                | Command::PeerDeliver { .. }
        );
        let (id, rx) = self
            .registry()
            .enqueue(machine, command, Instant::now())
            .map_err(CallError::Enqueue)?;
        self.await_result(id, rx, wait, wakes && !reads).await
    }

    /// Wait up to `wait` for the answer to the queued command `id` (cancelling it on timeout or
    /// when dropped), first waking the `/events` streams when `wakes`.
    pub async fn await_result(
        &self,
        id: String,
        rx: tokio::sync::oneshot::Receiver<CommandResult>,
        wait: Duration,
        wakes: bool,
    ) -> Result<CommandResult, CallError> {
        if wakes {
            self.bump();
        }
        let guard = CancelOnDrop {
            state: self,
            id: Some(id),
        };
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(result)) => {
                guard.disarm();
                Ok(result)
            }
            _ => {
                drop(guard);
                Err(CallError::Timeout)
            }
        }
    }

    /// Take `machine`'s answer to the queued command `id`; false when nobody waits for it. A new
    /// session in it is listed at once (or a stopped one's early row goes): that wakes the views.
    /// A removed session's needs-you flag goes, before whoever asked hears of it.
    pub fn complete(&self, machine: &str, id: &str, result: CommandResult) -> bool {
        let removed = self.registry().removing(machine, id);
        if let Some(session_id) = removed.filter(|_| result.ok) {
            if let Err(e) = self.forget_flag(&session_id) {
                tracing::warn!("a removed session's needs-you flag: {e:#}");
            }
        }
        let (done, changed) = {
            let mut reg = self.registry();
            let before = reg.version();
            let done = reg.complete(machine, id, result, Instant::now());
            (done, reg.version() != before)
        };
        if done && changed {
            self.bump();
        }
        done
    }

    /// The Claude Code profile ids `machine` last reported serving.
    /// Whether `machine`'s last report says it takes the fleet's Bitwarden login (a Mac, not
    /// light, not opted out). False before its first report, and from older agents.
    pub fn takes_secrets_login(&self, machine: &str) -> bool {
        self.registry()
            .report_of(machine)
            .and_then(|r| r.resources.secrets_login.as_ref().map(|l| l.takes))
            .unwrap_or(false)
    }

    pub fn reported_profiles(&self, machine: &str) -> Vec<String> {
        self.registry()
            .report_of(machine)
            .map(|r| r.profiles.iter().map(|p| p.id.clone()).collect())
            .unwrap_or_default()
    }

    /// What agents are told about versions ([`update::fleet_update`]).
    pub fn fleet_update(&self) -> crate::fleet::proto::FleetUpdate {
        let policy = self
            .update_policy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current();
        let machines = self.registry().machine_infos(Instant::now());
        let mut u = update::fleet_update(&policy, env!("CARGO_PKG_VERSION"), &machines);
        u.nudge_ms = self.remote_update.nudge_ms(crate::util::now_ms());
        u
    }

    /// Move the rollout on, and what it says of `machine` (none: only move it on), with the version
    /// it goes by. Under `latest`, before GitHub has answered, everyone waits.
    fn roll(
        &self,
        machine: Option<&str>,
    ) -> Option<(
        crate::fleet::proto::MachineInfo,
        rollout::Told,
        Option<crate::version::Version>,
    )> {
        let policy = self.update_policy();
        let own = || crate::version::Version::parse(env!("CARGO_PKG_VERSION"));
        let goal = match &policy {
            update::Policy::Server => own(),
            update::Policy::Pinned(v) => Some(v.clone()),
            update::Policy::Latest => self.remote_update.latest_known(),
        }
        .map(|version| rollout::Goal {
            version,
            pinned: matches!(policy, update::Policy::Pinned(_)),
        });
        let now = Instant::now();
        let (machines, turns) = {
            let r = self.registry();
            (r.machine_infos(now), r.running_turns(now))
        };
        let me = machine
            .and_then(|n| machines.iter().find(|m| m.name == n))
            .cloned();
        let Some(goal) = goal else {
            // A server that can't ask GitHub can't take turns: each finds the release itself.
            if !self.remote_update.finds_releases() {
                return me.map(|m| (m, rollout::Told::Go { hurry: None }, None));
            }
            let why = "the server doesn't know the newest release yet";
            return me.map(|m| (m, rollout::Told::Wait(why.into()), None));
        };
        let now_ms = crate::util::now_ms();
        let mut r = self.rollout();
        let before = r.problem(&machines);
        r.step(
            &goal,
            &machines,
            &turns,
            self.remote_update.nudge_ms(now_ms),
            self.started.elapsed() >= self.settings.first_turn_after,
            now_ms,
        );
        if r.problem(&machines) != before {
            self.bump();
        }
        me.map(|m| {
            let told = r.told(&goal, &m);
            (m, told, Some(goal.version.clone()))
        })
    }

    /// [`FleetState::fleet_update`] for one machine: while others have the turn, it is told the
    /// version it runs, and why it waits.
    pub fn fleet_update_for(&self, machine: &str) -> crate::fleet::proto::FleetUpdate {
        let mut u = self.fleet_update();
        match self.roll(Some(machine)) {
            Some((_, rollout::Told::Go { hurry }, goal)) => {
                u.nudge_ms = u.nudge_ms.or(hurry);
                // `latest`: named, or each would find it by itself, in nobody's turn.
                if let (crate::fleet::proto::TargetPolicy::Latest, Some(v)) = (u.policy, goal) {
                    u.policy = crate::fleet::proto::TargetPolicy::Server;
                    u.version = Some(v.to_string());
                }
            }
            // One that doesn't say what it runs can't be told to stay there.
            Some((m, _, _)) if m.pooltime_version.is_none() => {}
            Some((m, rollout::Told::Wait(why), _)) => {
                u.policy = crate::fleet::proto::TargetPolicy::Server;
                u.version = m.pooltime_version;
                u.nudge_ms = None;
                u.waits = Some(why);
            }
            None => {}
        }
        u
    }

    /// Whose turn it is to update.
    pub fn rollout_status(&self) -> crate::fleet::proto::RolloutStatus {
        self.roll(None);
        self.rollout().status()
    }

    fn rollout(&self) -> MutexGuard<'_, rollout::Rollout> {
        self.rollout.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The update that failed, while it holds the others back.
    pub fn update_problem(&self) -> Option<crate::fleet::proto::UpdateProblem> {
        // The common case, without a list of every machine.
        self.rollout().status().stopped?;
        let machines = self.registry().machine_infos(Instant::now());
        self.rollout().problem(&machines)
    }

    /// Move the rollout on now and then, also when no machine reports (the only one that did went
    /// away in its update), and tell the owner's phone of a failure.
    fn start_rollout_watch(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut again: Option<Instant> = None;
            loop {
                tokio::time::sleep(ROLLOUT_TICK).await;
                let Some(state) = weak.upgrade() else { return };
                state.roll(None);
                // Machines get the time to report to a server that just started.
                if state.started.elapsed() < state.settings.first_turn_after
                    || again.is_some_and(|t| Instant::now() < t)
                {
                    continue;
                }
                let told = |p: &_| state.rollout().was_told(p);
                let Some(p) = state.update_problem().filter(|p| !told(p)) else {
                    continue;
                };
                // Held while the owner is at a view: asked again on the next tick.
                match push::update_failed(&state, &p).await {
                    Some(true) => state.rollout().set_told(&p),
                    Some(false) => again = Some(Instant::now() + UPDATE_PUSH_AGAIN),
                    None => {}
                }
            }
        });
    }

    /// Whether machines' inference is relayed, and the URLs machines may know the pool by:
    /// always for a server inside a pool; for a standalone one once its pool has answered
    /// `/health`, and from then on while it runs (the pool restarting, or down for a while, is a
    /// 502 through the relay, no worse than going direct: machines' profiles don't move back
    /// and forth with it).
    pub fn inference_relay(&self) -> (bool, Vec<String>) {
        let port = match (self.pool.get(), &self.settings.local_pool) {
            (Some(p), _) => p.host.rsplit(':').next().and_then(|p| p.parse().ok()),
            (None, Some(l)) if l.answered() => l.port(),
            _ => None,
        };
        let Some(port) = port else {
            return (false, Vec::new());
        };
        let hint = self
            .settings
            .inference_url
            .as_deref()
            .or(self.settings.relay_url_hint.as_deref());
        (
            true,
            local_pool::relay_names(&self.settings.relay_hosts, port, hint),
        )
    }

    /// The update policy now.
    pub fn update_policy(&self) -> update::Policy {
        self.update_policy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current()
    }

    /// Keep `machine`'s versions from its report ([`update::VersionBook`]).
    pub fn record_versions(&self, machine: &str, report: &crate::fleet::proto::MachineReport) {
        self.versions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(machine, report, crate::util::now_ms());
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut snap = self.registry().snapshot(Instant::now());
        snap.owner_active = self.owner_active();
        snap.update_problem = self.rollout().problem(&snap.machines);
        snap
    }

    /// [`FleetState::snapshot`] as JSON, serialized once per change for all subscribers.
    pub fn snapshot_json(&self) -> Arc<str> {
        let base = self.registry().snapshot_json(Instant::now());
        let active = self.owner_active();
        let problem = self.update_problem();
        if !active && problem.is_none() {
            return base;
        }
        let mut cached = self.whole_json.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((from, was_active, was, json)) = &*cached {
            if Arc::ptr_eq(from, &base) && *was_active == active && *was == problem {
                return json.clone();
            }
        }
        let mut snap = self.snapshot();
        snap.owner_active = active;
        snap.update_problem.clone_from(&problem);
        let json: Arc<str> = serde_json::to_string(&snap).unwrap_or_default().into();
        *cached = Some((base, active, problem, json.clone()));
        json
    }
}

/// The daemon's management API as the fleet server calls it.
pub struct Pool {
    pub router: axum::Router,
    pub mgmt_key: String,
    /// The `Host` its guard expects.
    pub host: String,
    /// The pool's MCP token (`run/mcp.key`), for machines' calls to its MCP
    /// ([`crate::fleet::proto::POOL_MCP_PATH`]); `None`: not offered to machines
    /// (`[fleet] pool_mcp = false`).
    pub mcp_key: Option<String>,
    /// `[fleet] pool_mcp = "full"`: `set_weight` too, not only the read-only tools.
    pub mcp_full: bool,
}

/// How often a server moves the rollout on by itself.
const ROLLOUT_TICK: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(5)
};
/// A failed update's alert that reached no phone is tried again after this.
const UPDATE_PUSH_AGAIN: Duration = Duration::from_secs(5 * 60);

const PORT_FILE: &str = "port";
/// How often a running server looks for machines revoked by `pooltime server revoke`.
const REVOKED_SWEEP: Duration = Duration::from_secs(15);
/// How often a server that handed off looks whether its connections have ended.
const LINGER_POLL: Duration = Duration::from_millis(500);
/// How often a running server checks whether the owner's cool-off at the views ran out.
const PRESENCE_TICK: Duration = Duration::from_secs(1);
/// How often a running server deletes expired uploads and move packs.
const UPLOAD_SWEEP: Duration = Duration::from_secs(60);

/// The longest gap between two checks for a peers-capable machine gone offline.
const PEER_SWEEP: Duration = Duration::from_secs(5);

/// The fleet server's port when none was ever recorded.
pub const DEFAULT_PORT: u16 = 3470;

/// `https://host:port`, bracketing a bare IPv6 address.
pub fn join_url(host: &str, port: u16) -> String {
    if host.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("https://[{host}]:{port}")
    } else {
        format!("https://{host}:{port}")
    }
}

/// The persisted `--advertise` list under `fleet_dir`, in the order given on the command line.
pub fn advertised_hosts(fleet_dir: &Path) -> Vec<String> {
    std::fs::read(fleet_dir.join("tls").join("advertise.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// The URL a join code carries by default: the first advertised host (`advertise`, else the
/// persisted list, else `127.0.0.1`) on `port` (else the last port, else [`DEFAULT_PORT`]).
pub fn default_join_url(fleet_dir: &Path, advertise: &[String], port: Option<u16>) -> String {
    let host = advertise
        .first()
        .cloned()
        .or_else(|| advertised_hosts(fleet_dir).into_iter().next());
    let port = port
        .filter(|p| *p != 0)
        .or_else(|| Hosted::last_port(fleet_dir))
        .unwrap_or(DEFAULT_PORT);
    join_url(host.as_deref().unwrap_or("127.0.0.1"), port)
}

/// A system-trust URL must be https with a host name: public certificate authorities don't
/// certify bare IPs in practice, and host name verification is the whole check.
pub fn check_system_url(url: &str) -> anyhow::Result<()> {
    let u = reqwest::Url::parse(url).map_err(|e| anyhow::anyhow!("invalid URL {url:?}: {e}"))?;
    if u.scheme() != "https" {
        anyhow::bail!("system trust needs an https:// URL");
    }
    if u.host_str().is_none() {
        anyhow::bail!("the URL has no host");
    }
    if u.domain().is_none() {
        anyhow::bail!(
            "system trust needs a host name in the URL, not an IP address (use the default pinned trust for an IP)"
        );
    }
    Ok(())
}

/// A fleet server ready to run: its tokens and keys, certificate and address.
#[derive(Clone)]
pub struct Hosted {
    pub auth: FleetAuth,
    pub addr: SocketAddr,
    pub fingerprint: String,
    tls: Arc<rustls::ServerConfig>,
    settings: Settings,
    pool: Arc<std::sync::OnceLock<Pool>>,
    /// Set to true by [`Hosted::linger`]: requests still being served end.
    ended: Arc<watch::Sender<bool>>,
    /// Set to true by [`Hosted::hand_over`].
    waits: Waits,
    /// Set to true by [`Hosted::hand_over`], after `waits`.
    follows: Follows,
    /// Set to true by [`Hosted::leave`].
    leaving: Arc<watch::Sender<bool>>,
    /// Done once [`Hosted::hand_over`] has.
    handed_over: Arc<tokio::sync::OnceCell<()>>,
}

/// On every request, for those that only wait for news: each holds a receiver, which turns true
/// when they are to answer with what there is.
#[derive(Clone)]
pub(super) struct Waits(Arc<watch::Sender<bool>>);

impl Waits {
    pub(super) fn wait(&self) -> watch::Receiver<bool> {
        self.0.subscribe()
    }
}

/// On every request, for the streams a client follows for as long as it likes (the list, a
/// conversation).
#[derive(Clone)]
pub(super) struct Follows(Arc<watch::Sender<bool>>);

impl Follows {
    /// Resolves when the stream of a request with `follows` is to end, so that its client opens
    /// it again on a newer generation: each at its own time within [`HAND_OVER_SPREAD`], so they
    /// don't all arrive there at once. Call it while handling the request, and hold it for as long
    /// as the stream lasts.
    pub(super) fn ending(
        follows: Option<axum::Extension<Follows>>,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let ended = follows.map(|axum::Extension(f)| f.0.subscribe());
        async move {
            if let Some(mut ended) = ended {
                let told = ended.wait_for(|e| *e).await.is_ok();
                if told {
                    let spread = HAND_OVER_SPREAD.as_millis() as u64;
                    tokio::time::sleep(Duration::from_millis(rand::random_range(0..spread))).await;
                    return;
                }
            }
            std::future::pending().await
        }
    }
}

/// How long after the agents' polls were answered the followed streams end: time for each machine
/// to report to the newer server. A client that got there sooner would be told its machines are
/// offline, or that a session it has open is unknown.
const HAND_OVER_SETTLE: Duration = Duration::from_secs(5);

/// The time over which the followed streams then end.
const HAND_OVER_SPREAD: Duration = Duration::from_secs(2);

/// How long a process that is exiting still waits for the newer generation's fleet server.
const LEAVE_WAIT: Duration = Duration::from_secs(5);

impl Hosted {
    /// Open `fleet.db` and the certificate under `fleet_dir` (made on first use).
    pub fn open(fleet_dir: &Path, cfg: &FleetCfg) -> anyhow::Result<Hosted> {
        let advertise = (!cfg.advertise.is_empty()).then_some(cfg.advertise.as_slice());
        let material = tls::load_or_create(&fleet_dir.join("tls"), advertise)?;
        if cfg.port != 0 && Self::last_port(fleet_dir) != Some(cfg.port) {
            crate::fsutil::atomic_write(
                &fleet_dir.join(PORT_FILE),
                cfg.port.to_string().as_bytes(),
                0o600,
            )?;
        }
        Ok(Hosted {
            auth: FleetAuth::open(&fleet_dir.join("fleet.db"))?,
            addr: SocketAddr::new(cfg.bind, cfg.port),
            fingerprint: material.fingerprint.clone(),
            tls: tls::server_config(&material)?,
            settings: Settings {
                inference_url: cfg.inference_url.clone(),
                direct: (cfg.port != 0).then(|| direct::Direct::new(cfg, &material.fingerprint)),
                push: cfg.push.clone(),
                adopt_refused_profiles: cfg.mcp_adopt_refuse.clone(),
                lists: Some(cfg.lists.clone()),
                uploads: Some(uploads::UploadSettings::under(uploads::dir_under(
                    fleet_dir,
                ))),
                weights: crate::config::weight_map(&cfg.weights),
                start_on: cfg.start_on,
                machines: Some(cfg.machines.clone()),
                fleet_db: Some(fleet_dir.join("fleet.db")),
                sync_dir: Some(fleet_dir.to_path_buf()),
                mcp_dir: Some(fleet_dir.to_path_buf()),
                update_dir: Some(fleet_dir.to_path_buf()),
                update_starter: fleet_dir
                    .parent()
                    .and_then(|home| {
                        remote_update::RealStarter::capture(&crate::config::Paths::under(home))
                    })
                    .map(remote_update::StarterRef),
                app: match app::AppSource::official(fleet_dir.join("app")) {
                    Ok(a) => Some(a),
                    Err(e) => {
                        tracing::warn!("no app updates for phones: {e:#}");
                        None
                    }
                },
                moves_dir: Some(fleet_dir.to_path_buf()),
                known_dir: Some(fleet_dir.to_path_buf()),
                keys_home: fleet_dir.parent().map(Path::to_path_buf),
                relay_hosts: cfg
                    .advertise
                    .iter()
                    .cloned()
                    .chain(Some(cfg.bind.to_string()))
                    .collect(),
                join: Some(JoinTarget::under(
                    fleet_dir,
                    &cfg.advertise,
                    Some(cfg.port),
                    &material,
                )),
                ..Settings::default()
            },
            pool: Arc::default(),
            ended: Arc::new(watch::channel(false).0),
            waits: Waits(Arc::new(watch::channel(false).0)),
            follows: Follows(Arc::new(watch::channel(false).0)),
            leaving: Arc::new(watch::channel(false).0),
            handed_over: Arc::default(),
        })
    }

    /// Read `[fleet.weights]` again from `paths`' `config.toml` whenever it changes, and write
    /// Applies there.
    pub fn with_config(mut self, paths: &crate::config::Paths) -> Hosted {
        self.settings.config = Some(paths.clone());
        self
    }

    /// The config file couldn't be read: until it can, machines keep the settings they last heard, and
    /// assistants' lists stay shut, since whose text must not be kept isn't known.
    pub fn with_machines_unknown(mut self) -> Hosted {
        self.settings.machines = None;
        self.settings.lists = None;
        self
    }

    /// A standalone server: relay machines' inference to `pool` (on this host, or https), and
    /// tell machines the pool's network URL is `url_hint` too (`[fleet] inference_url`).
    pub fn with_local_pool(
        mut self,
        pool: local_pool::LocalPool,
        url_hint: Option<String>,
    ) -> Hosted {
        self.settings.local_pool = Some(Arc::new(pool));
        self.settings.relay_url_hint = url_hint;
        self
    }

    /// The base URL a client key ([`crate::client_keys`]) is used with from anywhere: the
    /// inference relay on the server's public URL. `None` unless that URL's certificate is one
    /// every system trusts (`pooltime server join-url URL --trust system`): a client outside the
    /// fleet has nothing to pin.
    pub fn client_base_url(&self) -> Option<String> {
        let (url, system) = self.settings.join.as_ref()?.current();
        system.then(|| {
            format!(
                "{}{}",
                url.trim_end_matches('/'),
                crate::fleet::proto::INFERENCE_PATH
            )
        })
    }

    /// Machines' inference relayed now: stopping waits for it ([`InFlight::idle`]).
    pub fn relays_in_flight(&self) -> InFlight {
        self.settings.relays_in_flight.clone()
    }

    /// Port tunnels, attach streams and SSH connections being paired or open.
    pub fn pairings(&self) -> &tunnel::Pairings {
        &self.settings.pairings
    }

    /// After [`Hosted::run`]'s task was dropped for a newer generation: send what this one still
    /// holds to that. It hears from no machine any more, while its process may stay for minutes
    /// (requests of the pool still being answered). Only once the newer generation listens, or
    /// the clients would find nobody: then the agents' waiting command polls are answered, and
    /// [`HAND_OVER_SETTLE`] later the list and conversation streams end. Runs once; whoever
    /// calls meanwhile waits for it.
    pub async fn hand_over(&self) {
        self.handed_over.get_or_init(|| self.send_on()).await;
    }

    /// [`Hosted::hand_over`], by a process about to exit (which would cut those polls: a proxy in
    /// front makes that a 500): it waits [`LEAVE_WAIT`] at most for the newer generation.
    pub async fn leave(&self) {
        self.leaving.send_replace(true);
        self.hand_over().await;
    }

    async fn send_on(&self) {
        let (waits, follows) = (&self.waits.0, &self.follows.0);
        if waits.receiver_count() == 0 && follows.receiver_count() == 0 {
            return;
        }
        let mut at = self.addr;
        if at.ip().is_unspecified() {
            at.set_ip(match at {
                SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
            });
        }
        let mut leaving = self.leaving.subscribe();
        tokio::select! {
            () = async {
                while tokio::net::TcpStream::connect(at).await.is_err() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            } => {}
            () = async {
                let _ = leaving.wait_for(|l| *l).await;
                tokio::time::sleep(LEAVE_WAIT).await;
            } => {}
        }
        waits.send_replace(true);
        dropped(waits, Duration::from_secs(1)).await;
        if follows.receiver_count() > 0 {
            tokio::time::sleep(HAND_OVER_SETTLE).await;
            follows.send_replace(true);
            dropped(follows, HAND_OVER_SPREAD + Duration::from_secs(1)).await;
        }
        // The answers are made; let them leave.
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    /// After [`Hosted::run`]'s task was dropped for a newer generation: end the requests still
    /// open here (event streams, polls: their clients open them again on that generation) and
    /// with them this server's state and its background loops, but carry the SSH connections
    /// and port tunnels already joined until the last one ends, or for `max`. A revoked token
    /// still closes its own ([`FleetState::start_revoked_sweeps`]). How many are cut at `max`.
    pub async fn linger(&self, max: Duration) -> usize {
        self.ended.send_replace(true);
        let until = tokio::time::Instant::now() + max;
        loop {
            let open = self.pairings().carried();
            if open == 0 || tokio::time::Instant::now() >= until {
                return open;
            }
            tokio::time::sleep(LINGER_POLL).await;
        }
    }

    /// The port the server under `fleet_dir` was last opened on, for join codes' default URL.
    pub fn last_port(fleet_dir: &Path) -> Option<u16> {
        std::fs::read_to_string(fleet_dir.join(PORT_FILE))
            .ok()?
            .trim()
            .parse()
            .ok()
            .filter(|p| *p != 0)
    }

    /// The pool this server runs in: admins' pool calls go to `router` with `mgmt_key`, as if
    /// sent to the pool's own `port` on loopback.
    /// `mcp_key`: the pool's MCP token, when machines may use its MCP; `mcp_full`: all its
    /// tools machines may have (`set_weight` too), not only the read-only ones.
    pub fn set_pool(
        &self,
        router: axum::Router,
        mgmt_key: String,
        port: u16,
        mcp_key: Option<String>,
        mcp_full: bool,
    ) {
        let _ = self.pool.set(Pool {
            router,
            mgmt_key,
            host: format!("127.0.0.1:{port}"),
            mcp_key,
            mcp_full,
        });
    }

    /// Serve on `listener` until the task is dropped.
    pub async fn serve_on(self, listener: TcpListener) -> std::io::Result<()> {
        let state = FleetState::in_pool(self.auth, self.settings, self.pool);
        state.start_push();
        if let Some(db) = state.settings.fleet_db.clone() {
            tokio::task::spawn_blocking(move || old_assistant::clear(&db));
        }
        automated::spawn(&state);
        notices::spawn(&state);
        lists::spawn(&state);
        state.start_upload_sweeps();
        state.start_revoked_sweeps();
        state.start_move_ticks();
        state.start_peer_sweeps();
        state.start_known_saves();
        if let Some(p) = &state.settings.local_pool {
            tokio::spawn(p.clone().watch());
        }
        let router = router(state)
            .layer(axum::Extension(self.waits))
            .layer(axum::Extension(self.follows));
        serve_until_ended(listener, self.tls, router, self.ended.subscribe()).await
    }

    /// Bind, retrying while the port is taken (the generation before this one may still hold
    /// it), then serve until the task is dropped.
    pub async fn run(self) {
        let mut warned = false;
        let listener = loop {
            match TcpListener::bind(self.addr).await {
                Ok(l) => break l,
                Err(e) => {
                    if !warned {
                        tracing::warn!(addr = %self.addr, error = %e, "fleet server cannot bind yet; retrying");
                        warned = true;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        tracing::info!(addr = %self.addr, "fleet server listening");
        if let Err(e) = self.serve_on(listener).await {
            tracing::warn!(error = %e, "fleet server stopped");
        }
    }
}

/// Wait, at most `max`, until nobody holds a receiver of `news` any more.
async fn dropped(news: &watch::Sender<bool>, max: Duration) {
    let _ = tokio::time::timeout(max, async {
        while news.receiver_count() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

/// Set on every accepted socket: terminal keystrokes and their echo are tiny frames that Nagle's
/// algorithm would hold back.
fn accept_tuned(tcp: &tokio::net::TcpStream) {
    let _ = tcp.set_nodelay(true);
}

/// Serve `router` over TLS on `listener` until the task is dropped.
pub async fn serve(
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
    router: axum::Router,
) -> std::io::Result<()> {
    let (_never, ended) = watch::channel(false);
    serve_until_ended(listener, tls, router, ended).await
}

/// [`serve`]; once the task is dropped, the requests still open are cut when `ended` turns true.
async fn serve_until_ended(
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
    router: axum::Router,
    ended: watch::Receiver<bool>,
) -> std::io::Result<()> {
    let acceptor = TlsAcceptor::from(tls);
    // Dropped with this loop (the pool's daemon hands off to a newer generation, or stops):
    // every open connection then finishes what it is serving and takes no new request, so a
    // machine's next inference call opens a connection to the server that serves now rather
    // than reaching this one's pool on an old HTTP/2 connection.
    let (_open, closing) = watch::channel(());
    loop {
        // Transient errors (ECONNABORTED, EMFILE) must not end the loop and take the server down.
        let tcp = match listener.accept().await {
            Ok((tcp, _)) => {
                accept_tuned(&tcp);
                tcp
            }
            Err(e) => {
                tracing::warn!(error = %e, "fleet server accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let service = TowerToHyperService::new(router.clone());
        let mut closing = closing.clone();
        let mut ended = ended.clone();
        tokio::spawn(async move {
            let Ok(Ok(stream)) =
                tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await
            else {
                return;
            };
            // With upgrades: port tunnels are websockets (an upgraded connection has left
            // hyper, so closing never cuts one).
            let builder = Builder::new(TokioExecutor::new());
            let conn = builder.serve_connection_with_upgrades(TokioIo::new(stream), service);
            let mut conn = std::pin::pin!(conn);
            tokio::select! {
                _ = conn.as_mut() => return,
                // Only ever an error: the sender is never used, only dropped.
                _ = closing.changed() => conn.as_mut().graceful_shutdown(),
            }
            tokio::select! {
                _ = conn => {}
                () = async {
                    if ended.wait_for(|e| *e).await.is_err() {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_that_starts_again_still_sets_a_machines_cleanup_times() {
        let d = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths::under(d.path());
        machines::write_cleanup(&paths, "mini", &[("old_days".into(), Some(1))]).unwrap();
        let open = || {
            let cfg = crate::config::Config::load_file(&paths).unwrap().fleet;
            Hosted::open(&paths.fleet_dir(), &cfg)
                .unwrap()
                .with_config(&paths)
        };
        let says = |h: &Hosted| {
            let state = FleetState::new(h.auth.clone(), h.settings.clone());
            state.cleanup_times("mini").map(|t| t.to_string())
        };
        assert_eq!(says(&open()).as_deref(), Some("old_days=1"));
        // Started with a file it couldn't read: it says nothing, not that there are none.
        assert_eq!(says(&open().with_machines_unknown()), None);
        assert!(open().settings.lists.is_some());
        assert!(open().with_machines_unknown().settings.lists.is_none());
    }

    #[tokio::test]
    async fn accept_tuned_sets_nodelay() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (client, accepted) = tokio::join!(
            tokio::net::TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        let _client = client.unwrap();
        let (tcp, _) = accepted.unwrap();
        assert!(!tcp.nodelay().unwrap());
        accept_tuned(&tcp);
        assert!(tcp.nodelay().unwrap());
    }

    /// A pool generation that handed off: its open requests end, and with them its state and
    /// every loop that acts for the fleet, while it waits for what it carries.
    #[tokio::test]
    async fn a_lingering_server_ends_its_requests_and_keeps_no_state() {
        use futures_util::StreamExt;
        let dir = tempfile::tempdir().unwrap();
        let hosted = Hosted::open(
            dir.path(),
            &FleetCfg {
                bind: "127.0.0.1".parse().unwrap(),
                port: 0,
                ..Default::default()
            },
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let serving = tokio::spawn(hosted.clone().serve_on(listener));
        let pem = std::fs::read_to_string(dir.path().join("tls/cert.pem")).unwrap();
        let token = hosted.auth.issue_internal("v:test", Role::View).unwrap();
        let mut events = tls::pinned_client(&pem)
            .unwrap()
            .get(format!("https://{addr}/fleet/v1/events"))
            .header(
                crate::fleet::proto::VERSION_HEADER,
                crate::fleet::proto::PROTOCOL_VERSION.to_string(),
            )
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes_stream();
        events.next().await.unwrap().unwrap();
        let pairings = hosted.pairings().clone();
        // A real tunnel, joined through the server: what the generation carries.
        let machine = hosted.auth.issue_internal("m:test", Role::Machine).unwrap();
        let report = crate::fleet::proto::MachineReport {
            machine: "m:test".into(),
            capabilities: vec!["tunnel".into()],
            ..Default::default()
        };
        tls::pinned_client(&pem)
            .unwrap()
            .post(format!("https://{addr}/fleet/v1/report"))
            .header(
                crate::fleet::proto::VERSION_HEADER,
                crate::fleet::proto::PROTOCOL_VERSION.to_string(),
            )
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&report).unwrap())
            .bearer_auth(&machine)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let port = tunnel::Kind::Port {
            port: 5173,
            any_port: false,
        };
        let id = pairings
            .lock()
            .grant("v:test", "m:test", port, Instant::now())
            .unwrap();
        let dial = |token: &str, half: &str| {
            let cert = dir.path().join("tls/cert.pem");
            let url = format!("https://{addr}");
            let dialer =
                crate::fleet::tunnel::client::Dialer::new(&url, tls::Trust::Pinned, &cert, token)
                    .unwrap();
            let path = format!("/fleet/v1/tunnels/{id}/{half}");
            async move { dialer.dial(&path).await.unwrap() }
        };
        let mut view = dial(&token, "view").await;
        let mut agent = dial(&machine, "agent").await;
        let join = |kind| {
            let mut t = pairings.lock();
            let id = t.grant("v", "m", kind, Instant::now()).unwrap();
            t.claim_view(&id, "v", Instant::now()).unwrap();
            t.claim_agent(&id, "m").unwrap();
            id
        };
        join(tunnel::Kind::Attach);
        assert_eq!(pairings.carried(), 1, "an attach stream is not waited for");

        // Handed off: the task is dropped, and the event stream stays open...
        serving.abort();
        let _ = serving.await;
        let open = tokio::time::timeout(Duration::from_millis(500), async {
            while let Some(Ok(_)) = events.next().await {}
        });
        assert!(open.await.is_err(), "a request being served is not cut yet");
        // ...until the generation lingers. (The state holds a copy of `pool`.)
        let pool = hosted.pool.clone();
        assert_eq!(Arc::strong_count(&pool), 3);
        let lingering = tokio::spawn(async move { hosted.linger(Duration::from_secs(60)).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(Ok(_)) = events.next().await {}
        })
        .await
        .expect("the event stream ends, so its view opens it on the next generation");
        tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::strong_count(&pool) > 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("nothing keeps the old generation's state");
        assert!(!lingering.is_finished());
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;
        view.send(Message::Binary(b"still".to_vec().into()))
            .await
            .unwrap();
        let got = tokio::time::timeout(Duration::from_secs(5), agent.next());
        let got = got.await.unwrap().unwrap().unwrap();
        assert_eq!(got.into_data().as_ref(), b"still");
        drop((view, agent));
        assert_eq!(lingering.await.unwrap(), 0);
    }

    /// A conversation's stream ends for a session that moved and for a server that hands over,
    /// also when both happen at once, and each time cleanly, so that its view opens it again.
    #[tokio::test]
    async fn a_conversation_stream_ends_for_a_moved_session_and_for_a_newer_server() {
        use futures_util::StreamExt;
        let dir = tempfile::tempdir().unwrap();
        let cfg = FleetCfg {
            bind: "127.0.0.1".parse().unwrap(),
            port: 0,
            ..Default::default()
        };
        let mut hosted = Hosted::open(dir.path(), &cfg).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        hosted.addr = addr;
        let serving = tokio::spawn(hosted.clone().serve_on(listener));
        let pem = std::fs::read_to_string(dir.path().join("tls/cert.pem")).unwrap();
        let client = tls::pinned_client(&pem).unwrap();
        let token = |name: &str, role| hosted.auth.issue_internal(name, role).unwrap();
        let (one, two) = (token("m:one", Role::Machine), token("m:two", Role::Machine));
        let view = token("v:phone", Role::View);
        let req = |method: reqwest::Method, path: String, token: &str| {
            client
                .request(method, format!("https://{addr}/fleet/v1/{path}"))
                .header(
                    crate::fleet::proto::VERSION_HEADER,
                    crate::fleet::proto::PROTOCOL_VERSION.to_string(),
                )
                .bearer_auth(token)
        };
        // Both machines' sessions, as their next reports list them.
        let report = async |token: &str, sessions: &[&str]| {
            let name = if token == one { "m:one" } else { "m:two" };
            let report = crate::fleet::proto::MachineReport {
                machine: name.into(),
                capabilities: vec!["transcript".into()],
                sessions: (sessions.iter())
                    .map(|id| crate::fleet::proto::SessionInfo {
                        session_id: (*id).into(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            req(reqwest::Method::POST, "report".into(), token)
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&report).unwrap())
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        };
        report(&one, &["moves", "stays", "both"]).await;
        report(&two, &[]).await;
        // Both agents: every command is answered with an empty page.
        let agents = async {
            loop {
                for token in [&one, &two] {
                    let cmds: Vec<serde_json::Value> =
                        req(reqwest::Method::GET, "commands?wait=0".into(), token)
                            .send()
                            .await
                            .unwrap()
                            .json()
                            .await
                            .unwrap();
                    for c in cmds {
                        let id = c["id"].as_str().unwrap();
                        req(
                            reqwest::Method::POST,
                            format!("commands/{id}/result"),
                            token,
                        )
                        .header("content-type", "application/json")
                        .body(r#"{"ok":true,"transcript":{"entries":[],"after":100}}"#)
                        .send()
                        .await
                        .unwrap();
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        // The stream's answer, once its history came.
        let open = async |session: &str| {
            let path = format!("sessions/{session}/transcript");
            let r = req(reqwest::Method::GET, path, &view).send().await.unwrap();
            assert_eq!(r.status(), 200, "{session}");
            let mut body = r.bytes_stream().boxed();
            assert!(!body.next().await.unwrap().unwrap().is_empty());
            body
        };
        // Whether the body ends cleanly in time (a cut one is an error).
        type Body = futures_util::stream::BoxStream<'static, reqwest::Result<bytes::Bytes>>;
        let ends = async |mut body: Body| {
            tokio::time::timeout(Duration::from_secs(30), async {
                while let Some(chunk) = body.next().await {
                    chunk.expect("cut, not ended");
                }
            })
            .await
            .expect("the stream goes on");
        };
        let opened = async {
            let (moves, mut stays, mut both) =
                (open("moves").await, open("stays").await, open("both").await);
            // A move alone ends its session's stream and no other.
            report(&two, &["moves"]).await;
            report(&one, &["stays", "both"]).await;
            ends(moves).await;
            for other in [&mut stays, &mut both] {
                let more = tokio::time::timeout(Duration::from_millis(100), other.next()).await;
                assert!(more.is_err(), "{more:?}");
            }
            // Opened again, on the new machine.
            (open("moves").await, stays, both)
        };
        let (moved, stays, both) = tokio::select! {
            streams = opened => streams,
            () = agents => unreachable!("the agents never end"),
        };

        // A session moves just as the server hands over: both endings are due for its stream,
        // and the hand-over's for the others. (What `hand_over` sends, without its pause first,
        // which the move would always win.)
        hosted.follows.0.send_replace(true);
        report(&two, &["moves", "both"]).await;
        report(&one, &["stays"]).await;
        tokio::join!(ends(moved), ends(stays), ends(both));
        serving.abort();
    }

    /// A pool generation that handed off and exits once drained: its exit would cut the command
    /// polls that wait, which a proxy in front answers with an error.
    #[tokio::test]
    async fn a_server_that_hands_over_ends_the_command_polls_that_wait() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = FleetCfg {
            bind: "127.0.0.1".parse().unwrap(),
            port: 0,
            ..Default::default()
        };
        let mut hosted = Hosted::open(dir.path(), &cfg).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        hosted.addr = addr;
        let serving = tokio::spawn(hosted.clone().serve_on(listener));
        let pem = std::fs::read_to_string(dir.path().join("tls/cert.pem")).unwrap();
        let token = hosted.auth.issue_internal("m:test", Role::Machine).unwrap();
        let client = tls::pinned_client(&pem).unwrap();
        let ask = |req: reqwest::RequestBuilder| {
            req.header(
                crate::fleet::proto::VERSION_HEADER,
                crate::fleet::proto::PROTOCOL_VERSION.to_string(),
            )
            .bearer_auth(&token)
            .send()
        };
        let report = crate::fleet::proto::MachineReport {
            machine: "m:test".into(),
            ..Default::default()
        };
        ask(client
            .post(format!("https://{addr}/fleet/v1/report"))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&report).unwrap()))
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
        let commands = format!("https://{addr}/fleet/v1/commands?wait=60&ack=");
        let mut poll = std::pin::pin!(ask(client.get(commands)));
        tokio::select! {
            _ = poll.as_mut() => panic!("a poll waits for a command"),
            () = async {
                while hosted.waits.0.receiver_count() == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => {}
        }

        // Handed off, and nobody listens yet: the poll waits on.
        serving.abort();
        let _ = serving.await;
        let ending = {
            let hosted = hosted.clone();
            tokio::spawn(async move { hosted.hand_over().await })
        };
        let early = tokio::time::timeout(Duration::from_millis(500), poll.as_mut()).await;
        assert!(early.is_err(), "its next poll would be refused");
        // The next generation takes the port.
        let _next = TcpListener::bind(addr).await.unwrap();
        let answer = tokio::time::timeout(Duration::from_secs(30), poll)
            .await
            .expect("the poll ends with the handover, not with its own time")
            .unwrap();
        ending.await.unwrap();
        assert_eq!(answer.status(), 200);
        assert!(answer
            .headers()
            .contains_key(crate::fleet::proto::ACKS_HEADER));
        assert_eq!(answer.text().await.unwrap(), "[]");
    }

    fn machine(state: &FleetState, caps: &[&str]) {
        state.registry().report(
            "m1",
            crate::fleet::proto::MachineReport {
                machine: "m1".into(),
                capabilities: caps.iter().map(|c| c.to_string()).collect(),
                ..Default::default()
            },
            Instant::now(),
        );
    }

    /// A move of `s1` from `from` to `to`, done, its old copy kept on `from`.
    fn kept_move(id: &str, from: &str, to: &str) -> moves::MoveRecord {
        let now = std::time::SystemTime::now();
        let mut r = moves::MoveRecord::new(
            id.into(),
            "s1".into(),
            from.into(),
            to.into(),
            false,
            "fix the bug".into(),
            None,
            None,
            None,
            now,
        );
        r.committed_at = Some(now);
        r.state = crate::fleet::proto::MoveStep::Done;
        (r.source_done, r.target_done) = (true, true);
        r.kept = true;
        r
    }

    #[tokio::test]
    async fn a_kept_copy_no_longer_reported_or_on_a_machine_gone_is_let_go() {
        use crate::fleet::proto::{MoveProgress, MoveSide, MoveStep};
        let d = tempfile::tempdir().unwrap();
        let state = state_in(d.path());
        state
            .moves()
            .put(kept_move("m1111111111111111", "m1", "mini-1"))
            .unwrap();
        state
            .moves()
            .put(kept_move("m2222222222222222", "m2", "mini-1"))
            .unwrap();
        let kept = |id: &str| state.moves().get(id).unwrap().kept;
        // Still listed: still kept.
        let listed = MoveProgress {
            move_id: "m1111111111111111".into(),
            session_id: "s1".into(),
            side: MoveSide::Source,
            step: MoveStep::Done,
            detail: None,
            error: None,
            pack: None,
            skipped: Vec::new(),
            started_job: false,
            kept: true,
            git_ask: false,
            git_pushed: None,
        };
        state.feed_moves("m1", vec![listed]);
        assert!(kept("m1111111111111111"));
        // Another machine's report says nothing of it.
        state.feed_moves("m2", Vec::new());
        assert!(kept("m1111111111111111"));
        // m2's report no longer lists its own: its agent forgot it, so nothing is left there.
        assert!(!kept("m2222222222222222"));
        // m1 reports none (its state was wiped): let go of too.
        state.feed_moves("m1", Vec::new());
        assert!(!kept("m1111111111111111"));
        // A machine that left the fleet keeps nothing either.
        state
            .moves()
            .put(kept_move("m3333333333333333", "m3", "mini-1"))
            .unwrap();
        state.forget_revoked();
        assert!(!kept("m3333333333333333"));
        assert_eq!(state.moves().refuse_new("s1", "m3"), None);
    }

    #[test]
    fn a_revoked_machine_leaves_the_snapshot() {
        let d = tempfile::tempdir().unwrap();
        let state = state_in(d.path());
        let code = state
            .auth
            .create_join_code(
                Role::Machine,
                "m1",
                auth::JOIN_TTL,
                "https://127.0.0.1:1",
                auth::CodeTrust::Pinned(&"ab".repeat(32)),
            )
            .unwrap();
        let code = auth::JoinCode::decode(&code).unwrap().code;
        state.auth.redeem(&code).unwrap();
        machine(&state, &[]);
        assert!(!state.forget_revoked());
        assert_eq!(state.snapshot().machines.len(), 1);
        let turn = || state.rollout().status().turn;
        let goal = rollout::Goal {
            version: crate::version::Version::parse("999.0.0").unwrap(),
            pinned: false,
        };
        let m1 = crate::fleet::proto::MachineInfo {
            name: "m1".into(),
            online: true,
            pooltime_version: Some("1.0.0".into()),
            update: Some(crate::fleet::proto::MachineUpdate {
                auto_update: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        state
            .rollout()
            .step(&goal, &[m1], &Default::default(), None, true, 1_000);
        let had_turn = turn().is_some();
        state.auth.revoke("m1").unwrap();
        assert!(state.forget_revoked());
        assert!(had_turn && turn().is_none());
        assert!(state.snapshot().machines.is_empty());
        assert!(!state.snapshot_json().contains("\"m1\""));
    }

    #[test]
    fn machines_offline_across_a_restart_are_listed_with_their_sessions() {
        let d = tempfile::tempdir().unwrap();
        let settings = Settings {
            known_dir: Some(d.path().to_path_buf()),
            ..Settings::default()
        };
        let first = FleetState::new(
            FleetAuth::open(&d.path().join("fleet.db")).unwrap(),
            settings.clone(),
        );
        let mut report = crate::fleet::proto::MachineReport::default();
        report.sessions.push(crate::fleet::proto::SessionInfo {
            session_id: "s1".into(),
            name: "worker".into(),
            ..Default::default()
        });
        let t0 = Instant::now();
        first.registry().report("m1", report.clone(), t0);
        let (key, bytes) = first
            .known_due(&KnownSaved::default(), t0)
            .expect("first save");
        crate::fsutil::atomic_write_relaxed(&d.path().join(KNOWN_FILE), &bytes, 0o600).unwrap();
        let saved = KnownSaved {
            key: Some(key),
            at: Some(t0),
        };
        // A report that changes only the numbers: not written again until the refresh.
        report.load.load1 = Some(3.0);
        let t1 = t0 + Duration::from_secs(1);
        first.registry().report("m1", report, t1);
        assert!(first.known_due(&saved, t1).is_none());
        assert!(first.known_due(&saved, t0 + KNOWN_REFRESH).is_some());
        drop(first);
        let second = FleetState::new(
            FleetAuth::open(&d.path().join("fleet.db")).unwrap(),
            settings,
        );
        let snap = second.snapshot();
        assert!(snap.sessions.is_empty());
        assert_eq!(snap.machines.len(), 1);
        assert!(!snap.machines[0].online);
        assert_eq!(snap.offline_sessions.len(), 1);
        assert_eq!(snap.offline_sessions[0].machine, "m1");
        assert_eq!(snap.offline_sessions[0].info.name, "worker");
        assert!(snap.offline_sessions[0].offline_since.is_some());
    }

    #[test]
    fn a_tag_is_listed_and_survives_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let open = || {
            let db = d.path().join("fleet.db");
            let state = FleetState::new(
                FleetAuth::open(&db).unwrap(),
                Settings {
                    fleet_db: Some(db),
                    ..Settings::default()
                },
            );
            let mut report = crate::fleet::proto::MachineReport::default();
            report.sessions.push(crate::fleet::proto::SessionInfo {
                session_id: "s1".into(),
                ..Default::default()
            });
            state.registry().report("m1", report, Instant::now());
            state
        };
        let tagged = |s: &FleetState| s.snapshot().sessions[0].info.automated.is_some();
        let first = open();
        assert!(!tagged(&first));
        first.tag("s1", Some(Default::default())).unwrap();
        assert!(tagged(&first));
        drop(first);
        let second = open();
        assert!(tagged(&second));
        second.tag("s1", None).unwrap();
        assert!(!tagged(&second));
        drop(second);
        assert!(!tagged(&open()));
    }

    #[test]
    fn the_order_of_pins_outlasts_a_restart_and_a_pin_made_anew_goes_last() {
        let d = tempfile::tempdir().unwrap();
        let open = || {
            let db = d.path().join("fleet.db");
            FleetState::new(
                FleetAuth::open(&db).unwrap(),
                Settings {
                    fleet_db: Some(db),
                    ..Settings::default()
                },
            )
        };
        let report = |s: &FleetState, machine: &str, pins: &[&str]| {
            let mut r = crate::fleet::proto::MachineReport::default();
            for (i, id) in pins.iter().enumerate() {
                r.sessions.push(crate::fleet::proto::SessionInfo {
                    session_id: id.to_string(),
                    pinned: true,
                    pin_order: Some(i as u32),
                    ..Default::default()
                });
            }
            s.registry().report(machine, r, Instant::now());
            s.settle_pins().unwrap();
        };
        let listed = |s: &FleetState| {
            let mut rows = s.snapshot().sessions;
            rows.sort_by_key(|s| s.info.pin_order);
            rows.into_iter()
                .map(|s| s.info.session_id)
                .collect::<Vec<_>>()
        };
        let first = open();
        report(&first, "a", &["a1", "a2"]);
        report(&first, "b", &["b1"]);
        assert_eq!(listed(&first), ["a1", "a2", "b1"], "b1 came last");
        assert_eq!(first.move_pin("b1", 0).unwrap(), Some(None));
        assert_eq!(first.move_pin("a2", 1).unwrap(), Some(Some(0)));
        assert_eq!(first.move_pin("x", 0).unwrap(), None);
        assert_eq!(listed(&first), ["b1", "a2", "a1"]);
        drop(first);
        let second = open();
        // a2 is on b now, last in its list: it keeps its place.
        report(&second, "a", &["a1"]);
        report(&second, "b", &["b1", "a2"]);
        assert_eq!(listed(&second), ["b1", "a2", "a1"]);
        second.forget_pin_place("b1").unwrap();
        second.settle_pins().unwrap();
        assert_eq!(listed(&second), ["a2", "a1", "b1"]);
    }

    fn state_in(d: &Path) -> Arc<FleetState> {
        FleetState::new(
            FleetAuth::open(&d.join("fleet.db")).unwrap(),
            Settings {
                stale_after: Duration::from_secs(3600),
                ..Settings::default()
            },
        )
    }

    /// Answer `m1`'s next command with `ok`, once it is queued.
    async fn answer_next(state: &FleetState) -> Command {
        loop {
            let next = state.registry().take_commands("m1").pop();
            if let Some(q) = next {
                let ok = CommandResult {
                    ok: true,
                    ..CommandResult::default()
                };
                state.registry().complete("m1", &q.id, ok, Instant::now());
                return q.command;
            }
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn call_wakes_views_except_for_reads() {
        use crate::fleet::proto::capability;
        let d = tempfile::tempdir().unwrap();
        let state = state_in(d.path());
        machine(&state, &[capability::PEEK, capability::LIST_FILES]);
        let changed = state.changed.subscribe();
        let read = Command::ListFiles {
            dir: "~".into(),
            query: String::new(),
        };
        let (r, _) = tokio::join!(
            state.call("m1", read, Duration::from_secs(5)),
            answer_next(&state)
        );
        assert!(r.unwrap().ok);
        assert!(!changed.has_changed().unwrap(), "a read wakes no view");
        let peek = Command::Peek {
            session_id: "s1".into(),
            tools: None,
            shown: false,
        };
        let (r, _) = tokio::join!(
            state.call("m1", peek, Duration::from_secs(5)),
            answer_next(&state)
        );
        assert!(r.unwrap().ok);
        assert!(
            changed.has_changed().unwrap(),
            "a peek wakes views as before"
        );
    }

    #[tokio::test]
    async fn peer_commands_wake_no_view() {
        use crate::fleet::proto::capability;
        let d = tempfile::tempdir().unwrap();
        let state = state_in(d.path());
        machine(&state, &[capability::PEERS]);
        let changed = state.changed.subscribe();
        let peers = Command::Peers {
            rev: "r1".into(),
            peers: Vec::new(),
        };
        let deliver = Command::PeerDeliver {
            profile: "default".into(),
            to_session: "s1".into(),
            from_machine: "laptop".into(),
            from_session: "s2".into(),
            from_name: "api".into(),
            hop: 1,
            line: "hi".into(),
            wakes: false,
        };
        for cmd in [peers, deliver] {
            let (r, _) = tokio::join!(
                state.call("m1", cmd, Duration::from_secs(5)),
                answer_next(&state)
            );
            assert!(r.unwrap().ok);
            assert!(
                !changed.has_changed().unwrap(),
                "peer traffic wakes no view"
            );
        }
    }

    #[tokio::test]
    async fn a_quiet_call_wakes_no_view() {
        let d = tempfile::tempdir().unwrap();
        let state = state_in(d.path());
        machine(&state, &[crate::fleet::proto::capability::PEEK]);
        let changed = state.changed.subscribe();
        let peek = Command::Peek {
            session_id: "s1".into(),
            tools: None,
            shown: false,
        };
        let (r, _) = tokio::join!(
            state.call_quietly("m1", peek, Duration::from_secs(5)),
            answer_next(&state)
        );
        assert!(r.unwrap().ok);
        assert!(!changed.has_changed().unwrap());
    }

    #[tokio::test]
    async fn call_times_out_and_cancels_unsupported_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let state = state_in(d.path());
        machine(&state, &[crate::fleet::proto::capability::PEEK]);
        let peek = || Command::Peek {
            session_id: "s1".into(),
            tools: None,
            shown: false,
        };
        let r = state.call("m1", peek(), Duration::from_millis(20)).await;
        assert_eq!(r, Err(CallError::Timeout));
        assert!(state.registry().take_commands("m1").is_empty(), "cancelled");
        let reply = Command::Reply {
            session_id: "s1".into(),
            text: "x".into(),
            images: vec![],
            dialog: None,
            send_id: None,
            tried_ms_ago: None,
        };
        let r = state.call("m1", reply, Duration::from_millis(20)).await;
        assert!(matches!(
            r,
            Err(CallError::Enqueue(EnqueueError::Unsupported(_)))
        ));
        let r = state
            .call("nobody", peek(), Duration::from_millis(20))
            .await;
        assert!(matches!(
            r,
            Err(CallError::Enqueue(EnqueueError::Offline(_)))
        ));
    }

    /// Starting on what 1.82.0 left, with its config: the removed Assistant's tables go, and the
    /// owner's files in its folder and everything else in the database stay.
    #[tokio::test]
    async fn a_server_that_starts_on_what_1_82_0_left_drops_only_the_old_assistants_tables() {
        use old_assistant::tests::{of_1_82_0, tables};
        let d = tempfile::tempdir().unwrap();
        let conn = of_1_82_0(&d.path().join("fleet.db"));
        let theirs = [
            ("assistant/rules/default.md", "## Never ask\n- my rule\n"),
            ("assistant/rules/claude-work.md", "## Always ask\n- money\n"),
            ("assistant/decisions.md", "10 an old line\n"),
        ];
        std::fs::create_dir_all(d.path().join("assistant/rules")).unwrap();
        for (path, text) in theirs {
            std::fs::write(d.path().join(path), text).unwrap();
        }
        let before = tables(&conn);
        let kept: Vec<&String> = before
            .iter()
            .filter(|t| !t.starts_with("assistant_"))
            .collect();
        assert!(kept.len() < before.len());

        let cfg: crate::config::Config = toml::from_str(
            "[fleet]\nport = 0\n[fleet.push]\nevents = [\"held\"]\n\
             [fleet.assistant]\nenabled = true\ndefault_level = \"safe\"\nretention = \"1d\"\n",
        )
        .unwrap();
        let hosted = Hosted::open(d.path(), &cfg.fleet).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let serving = tokio::spawn(hosted.serve_on(listener));
        let old = || tables(&conn).iter().any(|t| t.starts_with("assistant_"));
        for _ in 0..1000 {
            if !old() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        serving.abort();
        assert!(!old(), "{:?}", tables(&conn));
        let left = tables(&conn);
        assert!(kept.iter().all(|t| left.contains(t)), "{left:?}");
        for table in ["tokens", "push_tokens", "proxy_keys", "pin_order"] {
            let sql = format!("SELECT count(*) FROM {table}");
            let n: i64 = conn.query_row(&sql, [], |r| r.get(0)).unwrap();
            assert_eq!(n, 1, "{table}");
        }
        for (path, text) in theirs {
            assert_eq!(std::fs::read_to_string(d.path().join(path)).unwrap(), text);
        }
    }

    #[test]
    fn open_remembers_the_port_for_join_codes() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(Hosted::last_port(d.path()), None);
        let cfg = FleetCfg {
            port: 4000,
            ..FleetCfg::default()
        };
        Hosted::open(d.path(), &cfg).unwrap();
        assert_eq!(Hosted::last_port(d.path()), Some(4000));
        Hosted::open(d.path(), &FleetCfg { port: 0, ..cfg }).unwrap();
        assert_eq!(Hosted::last_port(d.path()), Some(4000));
    }
}
