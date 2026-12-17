//! The fleet server: JSON over HTTPS under `/fleet/v1`, an in-memory registry of what the agents
//! report, and the TLS accept loop.

pub mod auth;
pub mod placement;
pub mod push;
pub mod registry;
pub mod routes;
pub mod transcripts;
pub mod tunnel;
pub mod uploads;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

use self::auth::FleetAuth;
use self::registry::Registry;
use crate::config::FleetCfg;
use crate::fleet::proto::Snapshot;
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
    /// An idle `/events` stream sends an SSE comment this often, so clients that time out
    /// silent reads (the phone app, after a network switch) see the connection is alive.
    pub sse_keepalive: Duration,
    /// `[fleet.push]`: remote push notifications.
    pub push: crate::config::PushCfg,
    /// Uploads from views to sessions' machines; `None` takes none.
    pub uploads: Option<uploads::UploadSettings>,
}

/// Default [`Settings::sse_keepalive`].
pub const SSE_KEEPALIVE: Duration = Duration::from_secs(15);

impl Default for Settings {
    fn default() -> Self {
        Settings {
            stale_after: Duration::from_secs(15),
            command_wait: Duration::from_secs(60),
            inference_url: None,
            sse_keepalive: SSE_KEEPALIVE,
            push: Default::default(),
            uploads: None,
        }
    }
}

pub struct FleetState {
    pub auth: FleetAuth,
    pub settings: Settings,
    /// The pool this server runs in (admins' pool calls).
    pub pool: Arc<std::sync::OnceLock<Pool>>,
    registry: Mutex<Registry>,
    changed: watch::Sender<u64>,
    /// Live transcript batches for the views streaming a session.
    pub transcripts: transcripts::Hubs,
    /// Push notifications ([`FleetState::start_push`]).
    pub push: push::Push,
    /// Port tunnels being paired or open.
    tunnels: Mutex<tunnel::Tunnels>,
    /// Files views upload for sessions' machines; `None` when this server takes none.
    pub uploads: Option<uploads::Uploads>,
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
        if uploads.is_some() {
            registry.advertise(crate::fleet::proto::server_capability::UPLOADS);
        }
        Arc::new(FleetState {
            auth,
            pool,
            uploads,
            push: push::Push::from_cfg(&settings.push),
            registry: Mutex::new(registry),
            settings,
            changed: watch::channel(0).0,
            transcripts: Default::default(),
            tunnels: Default::default(),
        })
    }

    /// Start sending push notifications for session changes, when `[fleet.push]` is on and its
    /// service account loaded. Needs a tokio runtime.
    pub fn start_push(self: &Arc<Self>) {
        push::spawn(self);
    }

    /// Delete expired uploads now and then (each upload call sweeps too). Needs a tokio runtime.
    pub fn start_upload_sweeps(self: &Arc<Self>) {
        if self.uploads.is_none() {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(300)).await;
                let Some(state) = weak.upgrade() else { return };
                if let Some(u) = &state.uploads {
                    u.sweep(Instant::now());
                }
            }
        });
    }

    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tunnels(&self) -> MutexGuard<'_, tunnel::Tunnels> {
        self.tunnels.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Port tunnels being paired or open.
    pub fn tunnel_count(&self) -> usize {
        self.tunnels().len()
    }

    fn bump(&self) {
        self.changed.send_modify(|v| *v += 1);
    }

    pub fn snapshot(&self) -> Snapshot {
        self.registry().snapshot(Instant::now())
    }

    /// [`FleetState::snapshot`] as JSON, serialized once per change for all subscribers.
    pub fn snapshot_json(&self) -> Arc<str> {
        self.registry().snapshot_json(Instant::now())
    }
}

/// The daemon's management API as the fleet server calls it.
pub struct Pool {
    pub router: axum::Router,
    pub mgmt_key: String,
    /// The `Host` its guard expects.
    pub host: String,
}

const PORT_FILE: &str = "port";

/// A fleet server ready to run: its tokens and keys, certificate and address.
#[derive(Clone)]
pub struct Hosted {
    pub auth: FleetAuth,
    pub addr: SocketAddr,
    pub fingerprint: String,
    tls: Arc<rustls::ServerConfig>,
    settings: Settings,
    pool: Arc<std::sync::OnceLock<Pool>>,
}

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
                push: cfg.push.clone(),
                uploads: Some(uploads::UploadSettings::under(uploads::dir_under(
                    fleet_dir,
                ))),
                ..Settings::default()
            },
            pool: Arc::default(),
        })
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
    pub fn set_pool(&self, router: axum::Router, mgmt_key: String, port: u16) {
        let _ = self.pool.set(Pool {
            router,
            mgmt_key,
            host: format!("127.0.0.1:{port}"),
        });
    }

    /// Serve on `listener` until the task is dropped.
    pub async fn serve_on(self, listener: TcpListener) -> std::io::Result<()> {
        let state = FleetState::in_pool(self.auth, self.settings, self.pool);
        state.start_push();
        state.start_upload_sweeps();
        serve(listener, self.tls, router(state)).await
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

/// Serve `router` over TLS on `listener` until the task is dropped.
pub async fn serve(
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
    router: axum::Router,
) -> std::io::Result<()> {
    let acceptor = TlsAcceptor::from(tls);
    loop {
        // Transient errors (ECONNABORTED, EMFILE) must not end the loop and take the server down.
        let tcp = match listener.accept().await {
            Ok((tcp, _)) => tcp,
            Err(e) => {
                tracing::warn!(error = %e, "fleet server accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let service = TowerToHyperService::new(router.clone());
        tokio::spawn(async move {
            let Ok(Ok(stream)) =
                tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await
            else {
                return;
            };
            // With upgrades: port tunnels are websockets.
            let _ = Builder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(TokioIo::new(stream), service)
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
