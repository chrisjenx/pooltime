//! The pool a standalone fleet server (`pooltime server run`) relays machines' inference to:
//! a `pooltime serve` on the same host, reached over loopback (or one of this host's own
//! addresses), or any pool over https. Never plain HTTP across the network.
//!
//! The pool is checked at `/health` every [`HEALTH_EVERY`]. Machines are told the server relays
//! ([`crate::fleet::proto::ReportAnswer::inference_relay`]) once it has answered as a pooltime,
//! and from then on: a pool restarting or down for a while doesn't move every machine's
//! profiles off the relay and back. A pool found on this host (no `--pool`) is looked for again
//! while it doesn't answer, so one set up, moved to another port or rebound after the server
//! started is followed without a restart.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{bail, Context};

/// How often the pool's `/health` is checked.
pub const HEALTH_EVERY: Duration = Duration::from_secs(15);
/// Failed checks in a row before a pool found on this host is looked for again, and a warning
/// logged (about a minute).
const FAILS_TO_REFIND: u32 = 4;
/// How long a connection to the pool may take to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Where the pool is: `scheme://host:port` (no trailing slash), and its port.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    url: String,
    port: u16,
}

/// Finds the pool on this host again ([`find`] over its pooltime home).
type Finder = Box<dyn Fn() -> Option<String> + Send + Sync>;

/// A pool on this host (or over https) the server forwards inference to.
pub struct LocalPool {
    target: RwLock<Option<Target>>,
    http: reqwest::Client,
    /// The pool has answered `/health` as a pooltime since the server started.
    answered: AtomicBool,
    fails: AtomicU32,
    /// `None`: the pool was given (`--pool`), never looked for.
    finder: Option<Finder>,
}

impl std::fmt::Debug for LocalPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPool")
            .field("url", &self.url())
            .field("answered", &self.answered())
            .finish()
    }
}

/// `url` as a pool target, refused unless it is https, or http to loopback or one of this
/// host's own addresses.
fn target(url: &str) -> anyhow::Result<Target> {
    let u = reqwest::Url::parse(url).with_context(|| format!("invalid pool URL {url:?}"))?;
    let port = u
        .port_or_known_default()
        .context("the pool URL has no port")?;
    match u.scheme() {
        "https" => {}
        "http" => {
            let host = u.host_str().unwrap_or_default();
            if !on_this_host(host) {
                bail!(
                    "{url} is plain HTTP to another host: the fleet server relays only to a \
                     pool on its own host, or over https"
                );
            }
        }
        s => bail!("unsupported pool URL scheme {s:?}"),
    }
    Ok(Target {
        url: format!("{}://{}", u.scheme(), u.authority()),
        port,
    })
}

impl LocalPool {
    /// The pool at `url`, refused unless it is https, or http to loopback or one of this host's
    /// own addresses. Never looked for elsewhere.
    pub fn new(url: &str) -> anyhow::Result<LocalPool> {
        let t = target(url)?;
        Ok(LocalPool::build(Some(t), None))
    }

    /// The pool `finder` names (none yet is fine), looked for again while it doesn't answer.
    pub fn found_by(finder: impl Fn() -> Option<String> + Send + Sync + 'static) -> LocalPool {
        let first = finder().and_then(|u| match target(&u) {
            Ok(t) => Some(t),
            Err(e) => {
                tracing::warn!("inference relay: {e:#}");
                None
            }
        });
        LocalPool::build(first, Some(Box::new(finder)))
    }

    /// The pool this host runs, per the `config.toml` under `paths` ([`find`]).
    pub fn on_this_host(paths: &crate::config::Paths) -> LocalPool {
        let paths = paths.clone();
        LocalPool::found_by(move || find(&paths))
    }

    fn build(target: Option<Target>, finder: Option<Finder>) -> LocalPool {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .tcp_nodelay(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("a plain reqwest client builds");
        LocalPool {
            target: RwLock::new(target),
            http,
            answered: AtomicBool::new(false),
            fails: AtomicU32::new(0),
            finder,
        }
    }

    fn current(&self) -> Option<Target> {
        self.target
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The pool's URL (`scheme://host:port`), `None` while none was found.
    pub fn url(&self) -> Option<String> {
        self.current().map(|t| t.url)
    }

    /// The pool's port, for the names machines reach it by ([`relay_names`]).
    pub fn port(&self) -> Option<u16> {
        self.current().map(|t| t.port)
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// The pool has answered `/health` as a pooltime since the server started.
    pub fn answered(&self) -> bool {
        self.answered.load(Ordering::Relaxed)
    }

    /// Check `/health` now; whether it answers as a pooltime (draining counts: a new
    /// generation takes over in a moment). After [`FAILS_TO_REFIND`] failures in a row (or
    /// while none is known) a pool found on this host is looked for again.
    pub async fn check(&self) -> bool {
        let Some(t) = self.current().or_else(|| self.refind(None)) else {
            return false;
        };
        let ok = self.health(&t.url).await;
        if ok {
            self.fails.store(0, Ordering::Relaxed);
            if !self.answered.swap(true, Ordering::Relaxed) {
                tracing::info!(pool = %t.url, "inference relay: the pool answers; machines relay to it");
            }
            return true;
        }
        let fails = self.fails.fetch_add(1, Ordering::Relaxed) + 1;
        if fails == FAILS_TO_REFIND {
            tracing::warn!(
                pool = %t.url,
                "inference relay: the pool does not answer /health; machines' inference gets \
                 a 502 until it does"
            );
        }
        if fails >= FAILS_TO_REFIND {
            if let Some(moved) = self.refind(Some(&t)) {
                if self.health(&moved.url).await {
                    self.fails.store(0, Ordering::Relaxed);
                    self.answered.store(true, Ordering::Relaxed);
                    return true;
                }
            }
        }
        false
    }

    /// Look for the pool again (only one found on this host): the new target when it differs
    /// from `old`.
    fn refind(&self, old: Option<&Target>) -> Option<Target> {
        let found = (self.finder.as_ref()?)()?;
        let t = target(&found).ok()?;
        if old == Some(&t) {
            return None;
        }
        tracing::info!(pool = %t.url, "inference relay: relaying to the pool found at a new address");
        *self.target.write().unwrap_or_else(|e| e.into_inner()) = Some(t.clone());
        Some(t)
    }

    async fn health(&self, url: &str) -> bool {
        use crate::claude_code::remote::{classify_health, HealthState};
        match self
            .http
            .get(format!("{url}/health"))
            .timeout(CONNECT_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => {
                let status = r.status().as_u16();
                let body = r.bytes().await.unwrap_or_default();
                matches!(
                    classify_health(status, &body).state,
                    HealthState::Ok | HealthState::Draining
                )
            }
            Err(_) => false,
        }
    }

    /// Check `/health` every [`HEALTH_EVERY`] until the task is dropped.
    pub async fn watch(self: Arc<Self>) {
        loop {
            self.check().await;
            tokio::time::sleep(HEALTH_EVERY).await;
        }
    }
}

/// Whether `host` (a URL host) is `localhost` or a loopback address.
pub fn on_loopback(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost") || h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Whether `host` (a URL host: name, IPv4 or `[IPv6]`) is this machine: `localhost`, a loopback
/// address, or an address one of its interfaces has (a socket can be bound to it).
pub fn on_this_host(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    if h.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match h.parse::<IpAddr>() {
        Ok(ip) if ip.is_loopback() => true,
        Ok(ip) if ip.is_unspecified() => false,
        Ok(ip) => std::net::UdpSocket::bind((ip, 0)).is_ok(),
        Err(_) => false,
    }
}

/// The pool this host runs, per its `config.toml` (`paths`), as the fleet server reaches it:
/// `http://127.0.0.1:<port>` for a loopback or all-interfaces bind, else its own address. Else
/// `[fleet] inference_url` when that is on this host or https. `None`: nothing usable.
pub fn find(paths: &crate::config::Paths) -> Option<String> {
    let cfg = crate::config::Config::load(paths)
        .or_else(|_| crate::config::Config::load_file(paths))
        .ok()?;
    let local = if cfg.host.is_loopback() || cfg.host.is_unspecified() {
        format!("http://127.0.0.1:{}", cfg.port)
    } else {
        format!("http://{}", std::net::SocketAddr::new(cfg.host, cfg.port))
    };
    if paths.config.exists() || paths.run.exists() {
        return Some(local);
    }
    cfg.fleet.inference_url.filter(|u| target(u).is_ok())
}

/// The URLs machines may know this server's pool by: each name in `hosts` (advertised names,
/// the bind address) with the pool's `port`, and `inference_url`. Loopback and wildcard names
/// are left out: on another machine they name that machine.
pub fn relay_names(hosts: &[String], port: u16, inference_url: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for h in hosts {
        let h = h.trim();
        let bare = h.trim_start_matches('[').trim_end_matches(']');
        if h.is_empty() || bare.eq_ignore_ascii_case("localhost") {
            continue;
        }
        let url = match bare.parse::<IpAddr>() {
            Ok(ip) if ip.is_loopback() || ip.is_unspecified() => continue,
            Ok(IpAddr::V6(ip)) => format!("http://[{ip}]:{port}"),
            Ok(IpAddr::V4(ip)) => format!("http://{ip}:{port}"),
            Err(_) => format!("http://{}:{port}", bare.to_ascii_lowercase()),
        };
        if !out.contains(&url) {
            out.push(url);
        }
    }
    if let Some(u) = inference_url {
        let u = u.trim().trim_end_matches('/').to_owned();
        if !u.is_empty() && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_host_or_https() {
        assert!(LocalPool::new("http://127.0.0.1:3460").is_ok());
        assert!(LocalPool::new("http://localhost:3460").is_ok());
        assert!(LocalPool::new("http://[::1]:3460").is_ok());
        assert!(LocalPool::new("https://pool.example.com").is_ok());
        assert!(LocalPool::new("http://pool.example.com:3460").is_err());
        assert!(LocalPool::new("http://192.0.2.10:3460").is_err());
        assert!(LocalPool::new("http://0.0.0.0:3460").is_err());
        assert!(LocalPool::new("ftp://127.0.0.1").is_err());
        let p = LocalPool::new("http://127.0.0.1:3460/").unwrap();
        assert_eq!(
            (p.url().as_deref(), p.port()),
            (Some("http://127.0.0.1:3460"), Some(3460))
        );
        assert_eq!(
            LocalPool::new("https://pool.example.com/x")
                .unwrap()
                .url()
                .as_deref(),
            Some("https://pool.example.com")
        );
        // One found on this host is held to the same rule.
        let found = LocalPool::found_by(|| Some("http://192.0.2.10:3460".into()));
        assert_eq!(found.url(), None);
    }

    #[test]
    fn names_leave_out_loopback_and_wildcards() {
        let hosts = [
            "fleet.example.lan".to_string(),
            "192.0.2.5".into(),
            "127.0.0.1".into(),
            "localhost".into(),
            "0.0.0.0".into(),
            "2001:db8::1".into(),
            "FLEET.example.lan".into(),
        ];
        assert_eq!(
            relay_names(&hosts, 3460, Some("http://pool.example.lan:3460/")),
            [
                "http://fleet.example.lan:3460",
                "http://192.0.2.5:3460",
                "http://[2001:db8::1]:3460",
                "http://pool.example.lan:3460",
            ]
        );
    }

    #[test]
    fn the_pool_on_this_host_is_found_from_its_config() {
        let d = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths::under(d.path());
        // No pool set up here, and no inference_url: nothing.
        assert_eq!(find(&paths), None);
        std::fs::create_dir_all(&paths.home).unwrap();
        std::fs::write(&paths.config, "port = 3999\n").unwrap();
        assert_eq!(find(&paths).as_deref(), Some("http://127.0.0.1:3999"));
        std::fs::write(
            &paths.config,
            "host = \"0.0.0.0\"\nport = 3460\nproxy_key = \"k\"\n",
        )
        .unwrap();
        assert_eq!(find(&paths).as_deref(), Some("http://127.0.0.1:3460"));
    }

    /// A stand-in pool answering `/health` as a pooltime (`pooltime`: else as something else)
    /// on `listener`, until the sender is used or dropped.
    fn health_server(
        listener: tokio::net::TcpListener,
        pooltime: bool,
    ) -> (
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        use axum::routing::get;
        let app = axum::Router::new().route(
            "/health",
            get(move || async move {
                if pooltime {
                    axum::Json(serde_json::json!({"service": "pooltime", "status": "ok"}))
                        .into_response()
                } else {
                    "ok".into_response()
                }
            }),
        );
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
        });
        (stop, task)
    }
    use axum::response::IntoResponse;

    async fn closed_url() -> String {
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        url
    }

    #[tokio::test]
    async fn once_a_pooltime_answered_the_relay_stays_announced() {
        assert!(!LocalPool::new(&closed_url().await).unwrap().check().await);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pool = LocalPool::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        assert!(!pool.answered());
        let (stop, task) = health_server(listener, true);
        assert!(pool.check().await);
        assert!(pool.answered());
        let _ = stop.send(());
        let _ = task.await;
        // Gone for a long while: still announced (a 502 through the relay, no worse than going
        // direct), never moving machines' profiles back and forth.
        for _ in 0..FAILS_TO_REFIND * 2 {
            assert!(!pool.check().await);
            assert!(pool.answered());
        }
        // Something else answering is not a pool.
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_url = format!("http://{}", other.local_addr().unwrap());
        let (_stop, task) = health_server(other, false);
        let p = LocalPool::new(&other_url).unwrap();
        assert!(!p.check().await);
        assert!(!p.answered());
        task.abort();
    }

    /// A pool found on this host that stops answering is looked for again: one moved to
    /// another port (or set up after the server started) is followed without a restart. A
    /// pool given with `--pool` is not.
    #[tokio::test]
    async fn a_pool_found_on_this_host_is_followed_when_it_moves() {
        let names = Arc::new(std::sync::Mutex::new(None::<String>));
        let finder = {
            let names = names.clone();
            move || names.lock().unwrap().clone()
        };
        // Nothing yet.
        let pool = LocalPool::found_by(finder);
        assert_eq!(pool.url(), None);
        assert!(!pool.check().await);
        // Set up after the server started: found at the next check.
        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_url = format!("http://{}", first.local_addr().unwrap());
        let (stop, task) = health_server(first, true);
        *names.lock().unwrap() = Some(first_url.clone());
        assert!(pool.check().await);
        assert_eq!(pool.url(), Some(first_url.clone()));
        let _ = stop.send(());
        let _ = task.await;
        // Moved: followed once the old address has failed a few checks.
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second_url = format!("http://{}", second.local_addr().unwrap());
        let (_stop, task) = health_server(second, true);
        *names.lock().unwrap() = Some(second_url.clone());
        for _ in 1..FAILS_TO_REFIND {
            assert!(!pool.check().await);
            assert_eq!(pool.url(), Some(first_url.clone()));
        }
        assert!(pool.check().await);
        assert_eq!(pool.url(), Some(second_url.clone()));
        assert_eq!(
            pool.port(),
            second_url.rsplit(':').next().unwrap().parse().ok()
        );
        // Never somewhere plain HTTP across the network.
        *names.lock().unwrap() = Some("http://192.0.2.10:3460".into());
        task.abort();
        for _ in 0..FAILS_TO_REFIND * 2 {
            pool.check().await;
        }
        assert_eq!(pool.url(), Some(second_url));
    }
}
