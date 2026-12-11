//! The local HTTP server: shared state, routing, auth, health and graceful drain.
//!
//! Layout: [`router`] builds the route table and middleware, [`auth`] guards inference and
//! management traffic, [`mgmt`] is the `/api/v1/*` management API, [`dashboard`] serves the
//! embedded web UI at `/`, [`models_route`] serves `/v1/models`, [`health`] serves `/health` and
//! the startup preflight, [`shutdown`] owns signal handling and the drain sequence, [`handoff`]
//! is a supervised worker's side of a restart, [`daemon`] boots it all for `pooltime serve`.

pub mod analytics_api;
pub mod auth;
pub mod classifier;
pub mod count_tokens;
pub mod daemon;
pub mod dashboard;
pub mod fallback;
pub mod handoff;
pub mod health;
pub mod inference;
pub mod journal_api;
pub mod mgmt;
pub mod models_route;
pub mod router;
pub mod routing_preview;
pub mod shutdown;
pub mod unlock;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use crate::accounts::{Registry, StateBook};
use crate::config::{Config, Paths};
use crate::logging::DebugMode;
use crate::models::ModelTable;
use crate::providers::{Provider, ProviderId};
use crate::routing::reserve::Reservations;
use crate::routing::sessions::Sessions;
use crate::routing::Tuning;
use crate::store::Store;
use crate::upstream::Upstream;

pub use daemon::run_daemon;
pub use router::router;
pub use shutdown::{
    serve, serve_listener, serve_until, serve_until_signal, Outcome, ServeOpts, StopKind,
};

/// Everything a request handler can reach. Built once at startup (tests build it from fakes).
pub struct AppState {
    pub cfg: Config,
    pub paths: Paths,
    pub registry: Arc<Registry>,
    pub state: Arc<StateBook>,
    pub sessions: Arc<Sessions>,
    pub reservations: Reservations,
    pub models: RwLock<ModelTable>,
    pub providers: HashMap<ProviderId, Arc<dyn Provider>>,
    pub store: Arc<Store>,
    /// Secret for dashboard/management mutations (never the proxy key).
    pub mgmt_key: String,
    /// Bearer token for `/mcp` only (`run/mcp.key`); empty = `/mcp` refuses everything.
    pub mcp_key: String,
    pub runtime: Runtime,
    /// Shared upstream HTTP client handed to every attempt.
    pub upstream: Arc<Upstream>,
    /// Time-boxed header logging (`/api/v1/debug`); the same switch as `upstream.debug()`.
    pub debug: DebugMode,
    /// Classifier marker-drift warning throttle.
    pub drift: classifier::DriftWarner,
    /// Round-robin cursor for exact score ties (shared by every pick, like bro's).
    pub cursor: AtomicUsize,
    /// Live routing knobs (seeded from `cfg.routing`, edited by `POST /api/v1/tuning`).
    tuning: RwLock<Tuning>,
    /// The proxy key inference requests must present (seeded from `cfg.proxy_key`; `connect`
    /// sets it when it generates one, so it applies without a restart). `None` = open.
    proxy_key: RwLock<Option<String>>,
    /// Serializes `connect`'s config.toml read-modify-write (key generation, profile records)
    /// so concurrent connects agree on one key and keep each other's entries.
    pub(crate) config_write: tokio::sync::Mutex<()>,
    /// In-flight and finished sign-in flows, addressable by id (management API).
    pub signins: mgmt::SignIns,
    /// The live one-time dashboard unlock code (`pooltime unlock`).
    pub unlock: unlock::UnlockCodes,
    /// Dev/test hook: when set, `GET /api/v1/status` serves this document instead of the live
    /// state (`POOLTIME_FIXTURE_STATE`, see [`daemon`]). `None` in normal operation.
    pub fixture_state: Option<serde_json::Value>,
    /// The routing preview's model-usage cache (picker list; short TTL).
    pub(crate) model_usage: routing_preview::ModelUsageCache,
    /// Each client session's project (usage attribution), found once per session.
    pub projects: crate::analytics::attribution::ProjectCache,
    /// The runway forecast cache ([`crate::analytics::runway::current`]).
    pub(crate) runway: crate::analytics::runway::Cache,
    /// The fleet server this daemon runs (`[fleet] enabled`); its machines' proxy keys are
    /// accepted for inference.
    pub fleet: Option<crate::fleet::server::Hosted>,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: Config,
        paths: Paths,
        registry: Arc<Registry>,
        state: Arc<StateBook>,
        sessions: Arc<Sessions>,
        reservations: Reservations,
        models: ModelTable,
        providers: HashMap<ProviderId, Arc<dyn Provider>>,
        store: Arc<Store>,
        mgmt_key: String,
    ) -> AppState {
        let tuning = RwLock::new(Tuning::from(&cfg.routing));
        let proxy_key = RwLock::new(cfg.proxy_key.clone().filter(|k| !k.is_empty()));
        let debug = DebugMode::default();
        AppState {
            cfg,
            paths,
            registry,
            state,
            sessions,
            reservations,
            models: RwLock::new(models),
            providers,
            store,
            mgmt_key,
            mcp_key: String::new(),
            runtime: Runtime::default(),
            upstream: Arc::new(Upstream::new().with_debug(debug.clone())),
            debug,
            drift: classifier::DriftWarner::default(),
            cursor: AtomicUsize::new(0),
            tuning,
            proxy_key,
            config_write: tokio::sync::Mutex::new(()),
            signins: mgmt::SignIns::default(),
            unlock: Default::default(),
            fixture_state: None,
            model_usage: Default::default(),
            projects: Default::default(),
            runway: Default::default(),
            fleet: None,
        }
    }

    /// The routing knobs in effect now.
    pub fn tuning(&self) -> Tuning {
        *self.tuning.read().unwrap_or_else(|e| e.into_inner())
    }

    /// The proxy key in effect now (`None`: inference is open). Never empty.
    pub fn proxy_key(&self) -> Option<String> {
        self.proxy_key
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Enforce `key` on inference from the next request on. An empty key is ignored.
    pub fn set_proxy_key(&self, key: &str) {
        if !key.is_empty() {
            *self.proxy_key.write().unwrap_or_else(|e| e.into_inner()) = Some(key.to_string());
        }
    }

    /// Serve `fixture` from `/api/v1/status` instead of the live state (dev/test only).
    pub fn with_fixture_state(mut self, fixture: Option<serde_json::Value>) -> AppState {
        self.fixture_state = fixture;
        self
    }

    /// Run `fleet` with the background tasks and accept its machines' proxy keys.
    pub fn with_fleet(mut self, fleet: Option<crate::fleet::server::Hosted>) -> AppState {
        self.fleet = fleet;
        self
    }

    /// Accept `key` as the MCP token on `/mcp` ([`crate::mcp`]).
    pub fn with_mcp_key(mut self, key: String) -> AppState {
        self.mcp_key = key;
        self
    }

    /// Use this upstream client (the daemon shares one with the providers).
    pub fn with_upstream(mut self, upstream: Arc<Upstream>) -> AppState {
        self.debug = upstream.debug().clone();
        self.upstream = upstream;
        self
    }
}

/// Process-lifecycle flags shared with the middleware: the drain switch and the in-flight count.
#[derive(Debug, Default)]
pub struct Runtime {
    draining: AtomicBool,
    pending: AtomicUsize,
}

impl Runtime {
    pub fn draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    pub fn begin_drain(&self) {
        self.draining.store(true, Ordering::SeqCst);
    }

    /// Requests currently being served (response bodies included), `/health` excluded.
    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }
}

/// One in-flight request. Released by `Drop`, so a cancelled handler and a finished (or
/// abandoned) response body both give the slot back.
pub(crate) struct PendingGuard(Arc<AppState>);

impl PendingGuard {
    pub(crate) fn new(app: Arc<AppState>) -> PendingGuard {
        app.runtime.pending.fetch_add(1, Ordering::SeqCst);
        PendingGuard(app)
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.runtime.pending.fetch_sub(1, Ordering::SeqCst);
    }
}
