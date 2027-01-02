//! The two ways to the fleet server: by its name (the URL this machine joined with), and straight
//! to its address inside its own network when the server says where that is and this machine can
//! reach it. One server either way: the direct path is taken only when what answers there proves
//! it holds the server's own certificate, so a wrong or old address, or a stranger at it, costs a
//! moment and never sees a request.
//!
//! The agent, and a view for itself, asks the server where that is every few minutes
//! ([`Http::follow`]), always by the name: were it told over the direct path, whoever once got
//! in between could go on naming himself for good. The answer is kept beside `agent.toml`
//! ([`file_for`]), tied to the server and the token, for the machine's other processes
//! (`pooltime ssh`) and for a start while the name can't be reached. [`Http`] sends requests, and
//! [`crate::fleet::tunnel::client::Dialer`] opens websockets, on the path [`Route::choose`] gives.
//!
//! - Nothing known about the direct path: it is checked first (a TLS handshake, nothing sent).
//! - It can't be connected to: nothing was sent, so the same request goes by the name at once.
//! - It breaks under a request: that request fails as on any connection (it may have arrived, so
//!   it is not sent twice), and the next ones go by the name until a check passes again.
//! - This machine's own address towards the server changes (it moved to another network): all
//!   that was known is checked again before the next request.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use super::proto::{DirectPath, PROTOCOL_VERSION, VERSION_HEADER};
use super::tls::{self, Trust};

/// How often the server is asked, by its name, where it can be reached directly, and how soon
/// again when it couldn't be asked.
const ASK: Duration = Duration::from_secs(300);
const ASK_AGAIN: Duration = Duration::from_secs(30);
const ASK_TIMEOUT: Duration = Duration::from_secs(20);
/// The most addresses tried.
pub const MAX_ADDRS: usize = 8;
/// How long the direct path may take to connect. It is one network away: a longer wait is no
/// answer, and the server's name is there.
const CONNECT: Duration = Duration::from_secs(1);
/// The first wait before the direct path is checked again, and the longest.
const RECHECK: Duration = Duration::from_secs(5);
const RECHECK_MAX: Duration = Duration::from_secs(60);
/// The same for a path that passes its check and then breaks under requests.
const BROKEN: Duration = Duration::from_secs(15);
const BROKEN_MAX: Duration = Duration::from_secs(600);
/// A direct path that held this long is a good one again.
const HELD: Duration = Duration::from_secs(600);
/// A direct connection is pinged this often, and is dead without an answer for as long.
const PING: Duration = Duration::from_secs(5);
/// How long the name may take to resolve when [`Route::outside`] looks at it.
const RESOLVE: Duration = Duration::from_secs(5);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn server_key(url: &str) -> String {
    url.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// Where a machine that keeps its pinned certificate at `cert` (`agent-server.pem`, or a view's
/// `view-server.pem`) keeps the server's direct path: `agent-server.direct.json`. An agent and a
/// view on one machine have a token and a trust each, and so a file each.
pub fn file_for(cert: &Path) -> PathBuf {
    cert.with_extension("direct.json")
}

/// Forget what was heard for `cert`'s machine or view: it joins (again). Never in the way of the
/// join, whose code is spent by now: what is left is tied to the old token.
pub fn forget(cert: &Path) {
    let file = file_for(cert);
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            tracing::warn!("could not remove {}: {e}", file.display());
        }
        _ => {}
    }
}

/// [`file_for`]: what the server at `server` said to the holder of the token `token` is a hash of.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Saved {
    server: String,
    token: String,
    #[serde(flatten)]
    direct: DirectPath,
}

/// What the server said, as used.
#[derive(Clone, Debug, PartialEq)]
struct Known {
    addrs: Vec<SocketAddr>,
    cert: String,
    /// The server wants it used; else it is only looked at ([`Route::outside`]).
    on: bool,
}

impl Known {
    /// `None` when there is nothing to use in it: no address, or no certificate to check.
    fn of(d: &DirectPath) -> Option<Known> {
        let cert = d.cert.trim().to_ascii_lowercase();
        if cert.len() != 64 || !cert.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut addrs: Vec<SocketAddr> = Vec::new();
        for a in d.addrs.iter().filter_map(|a| a.parse::<SocketAddr>().ok()) {
            // Inside a network only: a server the internet reaches is reached by its name.
            let fit = a.port() != 0 && !is_outside(a.ip()) && !is_odd(a.ip());
            if fit && !addrs.contains(&a) {
                addrs.push(a);
            }
        }
        addrs.truncate(MAX_ADDRS);
        (!addrs.is_empty()).then_some(Known {
            addrs,
            cert,
            on: d.on,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Now {
    /// Not checked where this machine is now.
    Unknown,
    Direct(SocketAddr, Instant),
    /// By the name, and when the direct path may be checked again.
    Public(Instant),
}

struct State {
    /// The file as last read ([`stamp`]).
    read: Option<Option<Stamp>>,
    known: Option<Known>,
    now: Now,
    /// This machine's own address towards each of the server's.
    from: Vec<Option<IpAddr>>,
    /// Counts every change of the above: what was found out about an older one says nothing.
    epoch: u64,
    /// Checks and connections in a row that failed.
    misses: u32,
    /// Times in a row the path broke under a request.
    breaks: u32,
    checking: bool,
}

type Stamp = (std::time::SystemTime, u64, u64);

fn stamp(file: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(file).ok()?;
    Some((m.modified().ok()?, m.len(), m.ino()))
}

/// How to reach one server from this machine; shared by all of the process that talk to it.
pub struct Route {
    file: PathBuf,
    server: String,
    host: String,
    port: u16,
    /// The certificate this machine pinned when it joined: no other is ever taken.
    pin: Option<String>,
    /// Whose this is: a hash of the token.
    token: String,
    state: Mutex<State>,
    /// One check at a time.
    checks: tokio::sync::Mutex<()>,
    /// What the server's name last resolved to.
    resolved: Mutex<Vec<IpAddr>>,
}

type Routes = HashMap<(PathBuf, String, Option<String>, String), Arc<Route>>;
static ROUTES: LazyLock<Mutex<Routes>> = LazyLock::new(Default::default);

/// The direct path as chosen for one request.
#[derive(Clone)]
pub struct Via {
    route: Arc<Route>,
    pub at: SocketAddr,
    epoch: u64,
}

impl Via {
    /// Connecting to it failed: nothing was sent.
    pub fn lost(&self) {
        let mut st = lock(&self.route.state);
        if st.epoch == self.epoch {
            tracing::info!(addr = %self.at, "fleet server: not reached directly, using its name");
            st.missed();
        }
    }

    /// The server there refused this machine's token: not the one that answers by the name, or
    /// not any more. Forgotten until that one names it again.
    pub fn refused(&self) {
        tracing::warn!(addr = %self.at, "fleet server: the direct one refused this machine's token, using its name");
        self.route.learn(None);
    }

    /// A request on it ended with `e`. One that only ran out of its own time says nothing of the path, which
    /// is pinged all the while: a slow answer comes no sooner by the name.
    fn ended(&self, e: &reqwest::Error) {
        if !(e.is_timeout() && of_its_own(e)) {
            self.broke(e.is_timeout());
        }
    }

    /// It broke with a request on it. A path that breaks again and again (cut, or standing still
    /// under a large request) is left alone for longer although its check passes.
    pub fn broke(&self, silent: bool) {
        let mut st = lock(&self.route.state);
        if st.epoch != self.epoch {
            return;
        }
        let Now::Direct(_, since) = st.now else {
            return;
        };
        tracing::info!(addr = %self.at, silent, "fleet server: the direct connection broke, using its name");
        if since.elapsed() >= HELD {
            st.breaks = 0;
        }
        st.breaks = st.breaks.saturating_add(1);
        let wait = match st.breaks {
            // The first time it is checked at once: this machine left the network, or the server
            // restarts.
            1 => Duration::ZERO,
            n => doubled(BROKEN, n - 2, BROKEN_MAX),
        };
        st.now = match wait {
            // The next request waits for the check: by the name it may not get anywhere.
            Duration::ZERO => Now::Unknown,
            wait => Now::Public(Instant::now() + wait),
        };
        st.epoch += 1;
    }
}

fn doubled(first: Duration, times: u32, max: Duration) -> Duration {
    first.saturating_mul(1 << times.min(16)).min(max)
}

impl State {
    fn new() -> State {
        State {
            read: None,
            known: None,
            now: Now::Unknown,
            from: Vec::new(),
            epoch: 0,
            misses: 0,
            breaks: 0,
            checking: false,
        }
    }

    fn missed(&mut self) {
        let wait = doubled(RECHECK, self.misses, RECHECK_MAX);
        self.misses = self.misses.saturating_add(1);
        self.now = Now::Public(Instant::now() + wait);
        self.epoch += 1;
    }

    fn know(&mut self, known: Option<Known>) {
        if self.known != known {
            self.known = known;
            self.from.clear();
            self.afresh();
        }
    }

    fn afresh(&mut self) {
        self.now = Now::Unknown;
        self.misses = 0;
        self.epoch += 1;
    }
}

/// This machine's own address on the way to `to`: a look at the routing table, nothing is sent.
pub fn own_address(to: SocketAddr) -> Option<IpAddr> {
    let any: IpAddr = match to {
        SocketAddr::V4(_) => std::net::Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => std::net::Ipv6Addr::UNSPECIFIED.into(),
    };
    let s = UdpSocket::bind((any, 0)).ok()?;
    s.connect(to).ok()?;
    Some(s.local_addr().ok()?.ip())
}

/// An address of a private network at home or at work; not a VPN's shared range (100.64/10),
/// which is reached from anywhere.
pub fn is_lan(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private(),
        // Unique local; Tailscale's own prefix in it is a VPN's.
        IpAddr::V6(v) => {
            let s = v.segments();
            (s[0] & 0xfe00) == 0xfc00 && s[..3] != [0xfd7a, 0x115c, 0xa1e0]
        }
    }
}

/// An address no server is reached at from another machine.
fn is_odd(ip: IpAddr) -> bool {
    let link_local = match ip {
        IpAddr::V4(v) => v.is_link_local() || v.is_broadcast(),
        IpAddr::V6(v) => (v.segments()[0] & 0xffc0) == 0xfe80,
    };
    ip.is_unspecified() || ip.is_multicast() || link_local
}

/// Whether `ip` is one the internet routes, away from this machine's own network.
fn is_outside(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let shared = v.octets()[0] == 100 && (v.octets()[1] & 0xc0) == 64;
            !(v.is_private() || v.is_loopback() || v.is_link_local() || shared)
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return is_outside(v4.into());
            }
            let first = v.segments()[0];
            let local = v.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80;
            // Machines of one network have public IPv6 addresses with the same first half.
            let same_net = own_address(SocketAddr::new(ip, 9)).is_some_and(
                |own| matches!(own, IpAddr::V6(o) if o.segments()[..4] == v.segments()[..4]),
            );
            !(local || same_net)
        }
    }
}

/// Whether a name that gives these addresses leads out of this network: none of them is in one.
fn leads_out(gives: &[IpAddr]) -> bool {
    !gives.is_empty() && gives.iter().all(|ip| is_outside(*ip))
}

/// Sets [`State::checking`] back however the check ends.
struct Checking(Arc<Route>);

impl Drop for Checking {
    fn drop(&mut self) {
        lock(&self.0.state).checking = false;
    }
}

impl Route {
    /// The route to `server` for the machine or view with `token` that trusts it as `trust` says,
    /// with its certificate at `cert`.
    pub fn of(server: &str, trust: Trust, cert: &Path, token: &str) -> anyhow::Result<Arc<Route>> {
        let url = reqwest::Url::parse(server).context("invalid server URL")?;
        let host = url.host_str().context("server URL has no host")?.to_owned();
        let pin = match trust {
            Trust::System => None,
            Trust::Pinned => {
                let pem = std::fs::read_to_string(cert)
                    .with_context(|| format!("read {}", cert.display()))?;
                Some(tls::pem_fingerprint(&pem)?)
            }
        };
        let file = file_for(cert);
        let token = {
            use sha2::Digest;
            hex::encode(sha2::Sha256::digest(token))
        };
        let server = server_key(server);
        let mut all = lock(&ROUTES);
        let key = (file.clone(), server.clone(), pin.clone(), token.clone());
        Ok(all
            .entry(key)
            .or_insert_with(|| {
                Arc::new(Route {
                    file,
                    server,
                    host: host.trim_matches(['[', ']']).to_owned(),
                    port: url.port_or_known_default().unwrap_or(443),
                    pin,
                    token,
                    state: Mutex::new(State::new()),
                    checks: Default::default(),
                    resolved: Default::default(),
                })
            })
            .clone())
    }

    /// What the server said, asked by its name: `None` when it names no direct path (an older
    /// server, or one only its host reaches), and then it is forgotten. A server that can't tell
    /// its addresses right now leaves what is known.
    fn learn(&self, said: Option<&DirectPath>) {
        let mut st = lock(&self.state);
        self.reread(&mut st);
        let Some(said) = said else {
            if stamp(&self.file).is_some() {
                let _ = std::fs::remove_file(&self.file);
            }
            st.read = Some(None);
            st.know(None);
            return;
        };
        let known = Known::of(said).filter(|k| self.takes(k));
        if said.addrs.is_empty() && st.known.as_ref().is_some_and(|k| k.cert == said.cert) {
            return;
        }
        if known == st.known {
            return;
        }
        let saved = Saved {
            server: self.server.clone(),
            token: self.token.clone(),
            direct: said.clone(),
        };
        let wrote = serde_json::to_vec(&saved)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(crate::fsutil::atomic_write(&self.file, &b, 0o600)?));
        if let Err(e) = wrote {
            tracing::debug!("could not save the server's direct path: {e:#}");
        }
        st.read = Some(stamp(&self.file));
        st.know(known);
    }

    /// Only the certificate this machine pinned, when it pinned one.
    fn takes(&self, k: &Known) -> bool {
        self.pin.as_ref().is_none_or(|p| *p == k.cert)
    }

    /// Take the file as it is now (the agent, another process, may have written it).
    fn reread(&self, st: &mut State) {
        let now = stamp(&self.file);
        if st.read == Some(now) {
            return;
        }
        st.read = Some(now);
        let known = crate::fsutil::read_own_file(&self.file)
            .ok()
            .and_then(|t| serde_json::from_str::<Saved>(&t).ok())
            .filter(|s| server_key(&s.server) == self.server && s.token == self.token)
            .and_then(|s| Known::of(&s.direct))
            .filter(|k| self.takes(k));
        st.know(known);
    }

    /// The certificate a direct connection must present.
    fn cert(&self) -> Option<String> {
        lock(&self.state).known.as_ref().map(|k| k.cert.clone())
    }

    /// TLS for the direct path: exactly the certificate the server named, nothing else.
    fn tls(self: &Arc<Self>, alpn: &[&[u8]]) -> anyhow::Result<rustls::ClientConfig> {
        let route = self.clone();
        tls::exact_client(Arc::new(move || route.cert()), alpn)
    }

    /// The direct path when it is to be taken now; `None`: go by the server's name.
    pub async fn choose(self: &Arc<Self>) -> Option<Via> {
        if let Some(said) = self.settled() {
            return said;
        }
        let _turn = self.checks.lock().await;
        // Another request may have found out meanwhile.
        if let Some(said) = self.settled() {
            return said;
        }
        self.check().await;
        self.settled().flatten()
    }

    /// What is known without waiting; `None`: it has to be checked first.
    fn settled(self: &Arc<Self>) -> Option<Option<Via>> {
        let mut st = lock(&self.state);
        self.reread(&mut st);
        let Some(known) = st.known.as_ref().filter(|k| k.on) else {
            return Some(None);
        };
        let from: Vec<Option<IpAddr>> = known.addrs.iter().map(|a| own_address(*a)).collect();
        if from != st.from {
            st.from = from;
            st.breaks = 0;
            st.afresh();
        }
        match st.now {
            Now::Unknown => None,
            Now::Direct(at, _) => Some(Some(Via {
                route: self.clone(),
                at,
                epoch: st.epoch,
            })),
            Now::Public(until) => {
                if !st.checking && Instant::now() >= until {
                    st.checking = true;
                    // Not under the lock: a runtime that is ending drops the task, and with it
                    // `Checking`, right here.
                    drop(st);
                    let checking = Checking(self.clone());
                    tokio::spawn(async move {
                        let _turn = checking.0.checks.lock().await;
                        checking.0.check().await;
                    });
                }
                Some(None)
            }
        }
    }

    /// Check the direct path and note what came of it, unless things changed meanwhile.
    async fn check(self: &Arc<Self>) {
        let (epoch, addrs) = {
            let st = lock(&self.state);
            let addrs = st.known.as_ref().map(|k| k.addrs.clone());
            (st.epoch, addrs.unwrap_or_default())
        };
        let found = self.first_to_answer(addrs).await;
        let mut st = lock(&self.state);
        if st.epoch != epoch {
            return;
        }
        match found {
            Some(at) => {
                tracing::info!(addr = %at, "fleet server: reached directly");
                st.now = Now::Direct(at, Instant::now());
                st.misses = 0;
                st.epoch += 1;
            }
            None => st.missed(),
        }
    }

    /// The first of `addrs` where the server proves itself; nothing is sent to it.
    async fn first_to_answer(self: &Arc<Self>, addrs: Vec<SocketAddr>) -> Option<SocketAddr> {
        use futures_util::stream::{FuturesUnordered, StreamExt};
        let mut tries: FuturesUnordered<_> = addrs
            .into_iter()
            .map(|a| async move { self.connect(a).await.map(|_| a) })
            .collect();
        while let Some(r) = tries.next().await {
            match r {
                Ok(at) => return Some(at),
                Err(e) => tracing::debug!("fleet server, directly: {e:#}"),
            }
        }
        None
    }

    /// A direct connection to `at`, the server's certificate checked.
    pub async fn connect(self: &Arc<Self>, at: SocketAddr) -> anyhow::Result<TlsStream<TcpStream>> {
        let tls = Arc::new(self.tls(&[b"http/1.1"])?);
        let open = async {
            let tcp = TcpStream::connect(at).await.context("connect")?;
            let _ = tcp.set_nodelay(true);
            TlsConnector::from(tls)
                .connect(
                    rustls::pki_types::ServerName::IpAddress(at.ip().into()),
                    tcp,
                )
                .await
                .context("TLS handshake")
        };
        tokio::time::timeout(CONNECT, open)
            .await
            .map_err(|_| anyhow::anyhow!("no answer in {CONNECT:?}"))
            .and_then(|r| r)
            .with_context(|| format!("dialed {at}"))
    }

    /// The address requests go to directly now, if they do (`pooltime agent doctor`).
    pub async fn direct_now(self: &Arc<Self>) -> Option<SocketAddr> {
        self.choose().await.map(|v| v.at)
    }

    /// Whether the server wants the direct path used, as this machine last heard.
    pub fn offered(&self) -> bool {
        let mut st = lock(&self.state);
        self.reread(&mut st);
        st.known.as_ref().is_some_and(|k| k.on)
    }

    /// The server's address in this machine's own network, when its name leads outside all the
    /// same: every connection by the name then goes out and depends on the internet line.
    /// Fails when the name can't be resolved, which says nothing about where it leads.
    pub async fn outside(self: &Arc<Self>) -> anyhow::Result<Option<SocketAddr>> {
        if self.host.parse::<IpAddr>().is_ok() {
            return Ok(None);
        }
        let near: Vec<SocketAddr> = {
            let mut st = lock(&self.state);
            self.reread(&mut st);
            let addrs = st.known.as_ref().map(|k| k.addrs.clone());
            let near = |a: &SocketAddr| is_lan(a.ip()) && own_address(*a).is_some_and(is_lan);
            addrs.unwrap_or_default().into_iter().filter(near).collect()
        };
        let Some(at) = self.first_to_answer(near).await else {
            return Ok(None);
        };
        let gives = tokio::time::timeout(RESOLVE, self.resolve()).await??;
        let gives: Vec<IpAddr> = gives.iter().map(SocketAddr::ip).collect();
        Ok(leads_out(&gives).then_some(at))
    }

    /// Resolve the server's name, noting what it gives.
    pub async fn resolve(&self) -> std::io::Result<Vec<SocketAddr>> {
        let found: Vec<SocketAddr> = tokio::net::lookup_host((self.host.as_str(), self.port))
            .await?
            .collect();
        *lock(&self.resolved) = found.iter().map(SocketAddr::ip).collect();
        Ok(found)
    }

    /// What a connection by the name dialed: the addresses it last gave.
    pub fn dialed(&self) -> String {
        let ips = lock(&self.resolved).clone();
        if ips.is_empty() {
            return format!("{}:{}", self.host, self.port);
        }
        let all: Vec<String> = ips
            .iter()
            .take(4)
            .map(|ip| SocketAddr::new(*ip, self.port).to_string())
            .collect();
        all.join(", ")
    }
}

/// Resolves names for the client that goes by the server's name, noting what that one gives.
struct Names(Arc<Route>);

impl reqwest::dns::Resolve for Names {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let route = self.0.clone();
        Box::pin(async move {
            let found: Vec<SocketAddr> = if name.as_str().eq_ignore_ascii_case(&route.host) {
                route.resolve().await?
            } else {
                tokio::net::lookup_host((name.as_str(), 0)).await?.collect()
            };
            // The port is the URL's.
            let found = found.into_iter().map(|a| SocketAddr::new(a.ip(), 0));
            Ok(Box::new(found) as reqwest::dns::Addrs)
        })
    }
}

/// The HTTP client for one fleet server, on whichever path there is.
#[derive(Clone)]
pub struct Http {
    named: reqwest::Client,
    route: Option<Arc<Route>>,
    /// `None`: requests go by the server's name only.
    direct: Option<reqwest::Client>,
}

impl Http {
    /// For `server`, trusted as `trust` says and called with `token`; `tune` sets the clients'
    /// own limits.
    pub fn new(
        server: &str,
        trust: Trust,
        cert: &Path,
        token: &str,
        tune: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
    ) -> anyhow::Result<Http> {
        let route = Route::of(server, trust, cert, token)?;
        Http::on(route, tls::client_builder_for(trust, cert)?, tune)
    }

    /// [`Http::new`] with the builder of the client that goes by the name (tests trust a CA of
    /// their own).
    #[doc(hidden)]
    pub fn on(
        route: Arc<Route>,
        named: reqwest::ClientBuilder,
        tune: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
    ) -> anyhow::Result<Http> {
        let named = tune(named)
            .dns_resolver(Arc::new(Names(route.clone())))
            .build()
            .context("build client")?;
        // No proxy of the environment, no redirect, no name to resolve: this address, this
        // certificate.
        let direct = tune(reqwest::Client::builder())
            .tls_backend_preconfigured(route.tls(&[b"h2", b"http/1.1"])?)
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT)
            .tcp_nodelay(true)
            .http2_keep_alive_interval(PING)
            .http2_keep_alive_timeout(PING)
            .http2_keep_alive_while_idle(true)
            .build()
            .context("build client")?;
        Ok(Http {
            named,
            route: Some(route),
            direct: Some(direct),
        })
    }

    /// For what stays on the server's name: a machine handing over a sign-in or the Bitwarden
    /// login, and the doctor's look at the name itself.
    pub fn by_name_only(cfg: &super::agent::AgentConfig) -> anyhow::Result<Http> {
        Ok(Http::new(&cfg.server, cfg.trust, &cfg.cert, &cfg.token, |b| b)?.by_name())
    }

    /// `client` alone: a server with one path.
    pub fn plain(client: reqwest::Client) -> Http {
        Http {
            named: client,
            route: None,
            direct: None,
        }
    }

    /// The same client, never on the direct path.
    pub fn by_name(&self) -> Http {
        Http {
            direct: None,
            ..self.clone()
        }
    }

    /// The path requests are sent on, if there is more than the name.
    pub fn route(&self) -> Option<&Arc<Route>> {
        self.route.as_ref()
    }

    pub fn request(&self, method: reqwest::Method, url: impl reqwest::IntoUrl) -> Req {
        Req {
            named: self.named.request(method, url),
            http: self.clone(),
        }
    }

    pub fn get(&self, url: impl reqwest::IntoUrl) -> Req {
        self.request(reqwest::Method::GET, url)
    }

    pub fn post(&self, url: impl reqwest::IntoUrl) -> Req {
        self.request(reqwest::Method::POST, url)
    }

    pub fn put(&self, url: impl reqwest::IntoUrl) -> Req {
        self.request(reqwest::Method::PUT, url)
    }

    /// Ask the server at `server`, by its name, where it can be reached directly, and note the
    /// answer; `false` when it couldn't be asked, and what is known stays.
    pub async fn ask(&self, server: &str, token: &str) -> bool {
        #[derive(Deserialize)]
        struct Said {
            #[serde(default)]
            direct: Option<DirectPath>,
        }
        let Some(route) = &self.route else {
            return true;
        };
        let url = format!("{}/fleet/v1/whoami", server.trim_end_matches('/'));
        let asked = self
            .by_name()
            .get(url)
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(token)
            .timeout(ASK_TIMEOUT)
            .send()
            .await;
        let r = match asked {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!(
                    "fleet server not asked for its address: {}",
                    e.without_url()
                );
                return false;
            }
        };
        match r.status().as_u16() {
            200 => {}
            // Not this server's machine any more.
            401 => {
                route.learn(None);
                return true;
            }
            // Its proxy without it, or trouble: that says nothing about the direct path.
            _ => return false,
        }
        let Some(said) = r
            .bytes()
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<Said>(&b).ok())
        else {
            return false;
        };
        route.learn(said.direct.as_ref());
        true
    }

    /// [`Http::ask`] again and again. Never returns.
    pub async fn follow(&self, server: &str, token: &str) {
        if self.route.is_none() {
            return std::future::pending().await;
        }
        loop {
            let asked = self.ask(server, token).await;
            tokio::time::sleep(if asked { ASK } else { ASK_AGAIN }).await;
        }
    }
}

impl From<reqwest::Client> for Http {
    fn from(client: reqwest::Client) -> Http {
        Http::plain(client)
    }
}

/// A request to the fleet server; the path is chosen when it is sent.
pub struct Req {
    named: reqwest::RequestBuilder,
    http: Http,
}

impl Req {
    fn with(self, f: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder) -> Req {
        Req {
            named: f(self.named),
            http: self.http,
        }
    }

    pub fn header<K, V>(self, k: K, v: V) -> Req
    where
        reqwest::header::HeaderName: TryFrom<K>,
        <reqwest::header::HeaderName as TryFrom<K>>::Error: Into<http::Error>,
        reqwest::header::HeaderValue: TryFrom<V>,
        <reqwest::header::HeaderValue as TryFrom<V>>::Error: Into<http::Error>,
    {
        self.with(|b| b.header(k, v))
    }

    pub fn headers(self, h: reqwest::header::HeaderMap) -> Req {
        self.with(|b| b.headers(h))
    }

    pub fn bearer_auth(self, token: impl std::fmt::Display) -> Req {
        self.with(|b| b.bearer_auth(token))
    }

    pub fn timeout(self, d: Duration) -> Req {
        self.with(|b| b.timeout(d))
    }

    pub fn body(self, body: impl Into<reqwest::Body>) -> Req {
        self.with(|b| b.body(body))
    }

    pub async fn send(self) -> Result<reqwest::Response, Error> {
        let (named, req) = self.named.build_split();
        let req = req.map_err(|e| Error::new(e, None))?;
        if let (Some(client), Some(route)) = (&self.http.direct, &self.http.route) {
            if let Some(answer) = directly(client, route, &req).await {
                return answer;
            }
        }
        let dialed = || self.http.route.as_ref().map(|r| r.dialed());
        named
            .execute(req)
            .await
            .map_err(|e| Error::new(e, dialed()))
    }
}

/// Whether the client ended the request `e` is of by itself: nothing of the connection is among the causes.
fn of_its_own(e: &reqwest::Error) -> bool {
    let causes = std::iter::successors(std::error::Error::source(e), |c| c.source());
    !causes
        .into_iter()
        .any(|c| c.is::<hyper::Error>() || c.is::<h2::Error>() || c.is::<std::io::Error>())
}

/// Whether the fleet server itself refused the token. The pool behind it answers 401 too, to a key
/// or for an account of its own: that request arrived.
fn token_refused(r: &reqwest::Response) -> bool {
    let pools = r
        .headers()
        .contains_key(crate::server::inference::REQUEST_ID_HEADER);
    r.status() == reqwest::StatusCode::UNAUTHORIZED && !pools
}

/// Send `req` on the direct path, if that is the one to take. `None`: it goes by the name, and
/// the server has not taken it (nothing was sent, or its token was refused).
async fn directly(
    client: &reqwest::Client,
    route: &Arc<Route>,
    req: &reqwest::Request,
) -> Option<Result<reqwest::Response, Error>> {
    let via = route.choose().await?;
    // A body that can't be read twice goes by the name: there is no second try with it.
    let mut req = req.try_clone()?;
    req.url_mut().set_ip_host(via.at.ip()).ok()?;
    req.url_mut().set_port(Some(via.at.port())).ok()?;
    match client.execute(req).await {
        Ok(r) if token_refused(&r) => {
            via.refused();
            None
        }
        Ok(mut r) => {
            r.extensions_mut().insert(via);
            Some(Ok(r))
        }
        Err(e) if e.is_connect() => {
            via.lost();
            None
        }
        Err(e) => {
            via.ended(&e);
            Some(Err(Error::new(e, Some(via.at.to_string()))))
        }
    }
}

/// The answer `r` came on, for [`Broke::told`] when its body breaks off.
pub fn came_by(r: &reqwest::Response) -> Broke {
    Broke(r.extensions().get::<Via>().cloned())
}

/// Tells the direct path that an answer on it broke off (nothing to tell by the name).
pub struct Broke(Option<Via>);

impl Broke {
    pub fn told(&self, e: &reqwest::Error) {
        if let Some(v) = &self.0 {
            v.ended(e);
        }
    }
}

/// A request that got no answer, and where it went.
#[derive(Debug)]
pub struct Error {
    inner: reqwest::Error,
    /// The addresses dialed; `None` for a client with one path.
    dialed: Option<String>,
}

impl Error {
    fn new(inner: reqwest::Error, dialed: Option<String>) -> Error {
        Error { inner, dialed }
    }

    /// Nothing was sent.
    pub fn is_connect(&self) -> bool {
        self.inner.is_connect()
    }

    pub fn is_timeout(&self) -> bool {
        self.inner.is_timeout()
    }

    pub fn dialed(&self) -> Option<&str> {
        self.dialed.as_deref()
    }

    /// The error in one line without the URL, with the address dialed.
    pub fn without_url(self) -> String {
        let e = self.inner.without_url();
        match self.dialed {
            Some(d) => format!("{e}, dialed {d}"),
            None => e.to_string(),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.dialed {
            Some(d) => write!(f, "dialed {d}"),
            None => self.inner.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.dialed {
            Some(_) => Some(&self.inner),
            None => self.inner.source(),
        }
    }
}

/// The transport errors in `e`: of a request that got no answer, or of an answer that broke off.
pub fn transport(e: &anyhow::Error) -> impl Iterator<Item = &reqwest::Error> {
    e.chain().filter_map(|c| {
        c.downcast_ref::<reqwest::Error>().or_else(|| {
            // With an address dialed, the error itself is next in the chain.
            c.downcast_ref::<Error>()
                .filter(|e| e.dialed.is_none())
                .map(|e| &e.inner)
        })
    })
}

/// [`in_words`] of a certificate that isn't trusted here.
pub const NOT_TRUSTED: &str = "the fleet server's certificate isn't one that this machine trusts";

/// What `e` of a request or a stream ([`crate::fleet::tunnel::client::Dialer`]) to the fleet
/// server means to whoever made it: what the server said, or in plain words why there is no answer.
pub fn in_words(e: &anyhow::Error) -> String {
    if let Some(r) = crate::fleet::retry::refused(e) {
        if r.is_an_answer() {
            return r.message.clone();
        }
        let status = r.status;
        return format!("the fleet server didn't answer: what stands before it says {status}");
    }
    let text = format!("{e:#}");
    let any = |is: fn(&reqwest::Error) -> bool| transport(e).any(is);
    let dialed = |step: &str| e.chain().any(|c| c.to_string() == step);
    let sent = any(|_| true);
    if (sent || dialed("TLS handshake")) && text.contains("certificate") {
        NOT_TRUSTED.into()
    } else if any(|e| e.is_connect() || e.is_builder())
        || dialed("connect to the fleet server")
        || dialed("connecting to the fleet server timed out")
    {
        "the fleet server can't be reached".into()
    } else if any(reqwest::Error::is_timeout)
        || dialed("TLS handshake timed out")
        || dialed("websocket handshake timed out")
    {
        "the fleet server didn't answer in time".into()
    } else if sent || dialed("TLS handshake") || dialed("websocket handshake") {
        "the connection to the fleet server broke off".into()
    } else {
        text
    }
}

#[cfg(test)]
mod tests;
