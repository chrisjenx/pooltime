//! The pool a standalone fleet server (`pooltime server run`) relays machines' inference to:
//! a `pooltime serve` on the same host, reached over loopback (or one of this host's own
//! addresses), or any pool over https. Never plain HTTP across the network.
//!
//! The pool is checked at `/health` every [`HEALTH_EVERY`]; machines are told the server relays
//! ([`crate::fleet::proto::ReportAnswer::inference_relay`]) only while it answers as a pooltime.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context};

/// How often the pool's `/health` is checked.
pub const HEALTH_EVERY: Duration = Duration::from_secs(15);
/// Failed checks in a row before a pool that answered counts as gone (about a minute): a
/// restart doesn't move every machine's profiles off the relay and back.
const FAILS_TO_DROP: u32 = 4;
/// How long a connection to the pool may take to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// A pool on this host (or over https) the server forwards inference to.
pub struct LocalPool {
    /// `scheme://host:port`, no trailing slash.
    url: String,
    /// The pool's port, for the names machines reach it by ([`relay_names`]).
    port: u16,
    http: reqwest::Client,
    ready: AtomicBool,
    fails: std::sync::atomic::AtomicU32,
}

impl std::fmt::Debug for LocalPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPool")
            .field("url", &self.url)
            .field("ready", &self.ready())
            .finish()
    }
}

impl LocalPool {
    /// The pool at `url`, refused unless it is https, or http to loopback or one of this host's
    /// own addresses.
    pub fn new(url: &str) -> anyhow::Result<LocalPool> {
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
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .tcp_nodelay(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("build the pool client")?;
        let mut url = u.as_str().trim_end_matches('/').to_owned();
        if u.path() != "/" {
            url = format!("{}://{}", u.scheme(), u.authority());
        }
        Ok(LocalPool {
            url,
            port,
            http,
            ready: AtomicBool::new(false),
            fails: Default::default(),
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// The pool answered its last health check as a pooltime.
    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }

    /// Check `/health` now; whether it answers as a pooltime (draining counts: a new
    /// generation takes over in a moment). A pool that answered stays ready until
    /// [`FAILS_TO_DROP`] checks in a row fail.
    pub async fn check(&self) -> bool {
        use crate::claude_code::remote::{classify_health, HealthState};
        let resp = self
            .http
            .get(format!("{}/health", self.url))
            .timeout(CONNECT_TIMEOUT)
            .send()
            .await;
        let ok = match resp {
            Ok(r) => {
                let status = r.status().as_u16();
                let body = r.bytes().await.unwrap_or_default();
                matches!(
                    classify_health(status, &body).state,
                    HealthState::Ok | HealthState::Draining
                )
            }
            Err(_) => false,
        };
        let fails = if ok {
            self.fails.store(0, Ordering::Relaxed);
            0
        } else {
            self.fails.fetch_add(1, Ordering::Relaxed) + 1
        };
        let ready = ok || (self.ready() && fails < FAILS_TO_DROP);
        if self.ready.swap(ready, Ordering::Relaxed) != ready {
            if ready {
                tracing::info!(pool = %self.url, "inference relay: the pool answers; machines relay to it");
            } else {
                tracing::warn!(pool = %self.url, "inference relay: the pool does not answer /health");
            }
        }
        ok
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
    cfg.fleet
        .inference_url
        .filter(|u| LocalPool::new(u).is_ok())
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
        assert_eq!((p.url(), p.port()), ("http://127.0.0.1:3460", 3460));
        assert_eq!(
            LocalPool::new("https://pool.example.com/x").unwrap().url(),
            "https://pool.example.com"
        );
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

    #[tokio::test]
    async fn ready_only_while_a_pooltime_answers_health() {
        use axum::routing::get;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let pool = LocalPool::new(&url).unwrap();
        // Nothing listens yet... (the listener is bound but serves nothing: no answer in time
        // would be slow, so check a closed port instead).
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        assert!(!LocalPool::new(&closed_url).unwrap().check().await);
        let app = axum::Router::new().route(
            "/health",
            get(|| async {
                axum::Json(serde_json::json!({"service": "pooltime", "status": "ok"}))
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
        assert!(pool.check().await);
        assert!(pool.ready());
        let _ = stop.send(());
        let _ = task.await;
        // Gone: still ready for a few checks, then not.
        for _ in 1..FAILS_TO_DROP {
            assert!(!pool.check().await);
            assert!(pool.ready());
        }
        assert!(!pool.check().await);
        assert!(!pool.ready());
        // Something else answering is not a pool.
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_url = format!("http://{}", other.local_addr().unwrap());
        let app = axum::Router::new().route("/health", get(|| async { "ok" }));
        let task = tokio::spawn(async move { axum::serve(other, app).await });
        assert!(!LocalPool::new(&other_url).unwrap().check().await);
        task.abort();
    }
}
