//! What every thin-client command shares: finding the running daemon, calling the management
//! API with the management key, prompts, and opening a browser.
//!
//! The daemon is found where `pooltime serve` would bind (config file, then `POOLTIME_PORT` /
//! `POOLTIME_HOST`), and only counts when its `/health` says it is a pooltime. Mutations send the
//! key from `run/mgmt.key` as `Authorization: Bearer`; it is never printed or logged here.
//!
//! Management commands ([`require`], [`find_managed`]) also reach a pool on another machine:
//! when no pool here takes this machine's key and `pooltime pool use-remote` set one up
//! (`remote-pool.toml`, [`crate::remote_admin`]), they call that pool with its remote admin
//! key. A command that changes something calls [`Client::check_manage`] before it asks anything,
//! and every refusal says how to fix it ([`manage_hint`]).
//!
//! A sign-in ([`find_for_signin`]) also reaches the pool in the fleet server, when this machine's
//! Claude Code uses that pool and there is an admin view of the server here. `pooltime keys`
//! ([`find_for_keys`]) does with the admin view alone, unless Claude Code uses another pool here.

use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use serde_json::Value;

use crate::config::{Config, Paths};
use crate::fleet::agent::config::AgentConfig;
use crate::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
use crate::fleet::route::Http;
use crate::fleet::view::client::ViewConfig;
use crate::server::health::{probe, probe_addr, Probe};
use crate::server::mgmt::mgmt_key_path;

/// Set to `1` to never launch a browser (CI, tests); the URL is printed instead.
pub const NO_BROWSER_ENV: &str = "POOLTIME_NO_BROWSER";

/// Said whenever a command needs the daemon and none answers.
pub const START_HINT: &str =
    "pooltime is not running: start it with `pooltime serve` (or start the background service)";

/// The running daemon's address and management API.
pub struct Client {
    pub addr: SocketAddr,
    /// The local home (for the management key); none for a pool reached through the fleet.
    paths: Option<Paths>,
    http: Http,
    /// A pool not reached at `addr`: through its fleet server (the admin token is sent instead
    /// of the management key), or on another machine (`pooltime pool use-remote`, its remote
    /// admin key). Boxed: [`Located`] carries a `Client`.
    via: Option<Box<Via>>,
}

/// What this machine's own key did at the pool answering here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyCheck {
    Works,
    Refused,
    /// No usable answer (timeout, connection error, 5xx).
    Failed,
}

/// Where a pool not at [`Client::addr`] is.
struct Via {
    /// The URL requests go under.
    base: String,
    /// The bearer token sent with every request.
    token: String,
    /// Through the fleet server (else a remote pool).
    fleet: bool,
}

/// The daemon answering on the configured address, `None` when nothing listens there. Anything
/// else on the port (bro, another server, a hung listener) is an error: never guess.
pub async fn find(paths: &Paths) -> anyhow::Result<Option<Client>> {
    match locate(paths).await? {
        Located::Daemon(c) => Ok(Some(c)),
        Located::Absent {
            probe: Probe::Free, ..
        } => Ok(None),
        Located::Absent { addr, probe } => bail!(
            "{addr} does not answer as a pooltime ({probe:?}); is another server using the port?"
        ),
    }
}

/// What answers on the configured address.
pub enum Located {
    Daemon(Client),
    /// No pooltime there; `probe` says what was found instead.
    Absent {
        addr: SocketAddr,
        probe: Probe,
    },
}

/// Probe the configured address (for callers that can work without a daemon).
pub async fn locate(paths: &Paths) -> anyhow::Result<Located> {
    let cfg = Config::load(paths)?;
    let addr = probe_addr(cfg.host, cfg.port);
    Ok(match probe(addr).await {
        Probe::Pooltime => Located::Daemon(Client::new(addr, paths.clone())?),
        probe => Located::Absent { addr, probe },
    })
}

/// The pool management commands act on: this machine's, or (when none here takes this machine's
/// key) the remote pool set up with `pooltime pool use-remote`. `None` when there is neither.
pub async fn find_managed(paths: &Paths) -> anyhow::Result<Option<Client>> {
    // A broken `remote-pool.toml` must not stop managing a pool running here.
    let remote = crate::remote_admin::load_client(paths).unwrap_or_else(|e| {
        eprintln!("warning: {e:#}; ignoring the remote pool");
        None
    });
    let located = locate(paths).await?;
    let Some(cfg) = remote else {
        return match located {
            Located::Daemon(c) => Ok(Some(c)),
            Located::Absent {
                probe: Probe::Free, ..
            } => Ok(None),
            Located::Absent { addr, probe } => bail!(
                "{addr} does not answer as a pooltime ({probe:?}); is another server using the \
                 port?"
            ),
        };
    };
    if let Located::Daemon(local) = located {
        // A pool here that takes this machine's key wins; one that refuses it is a relay or
        // tunnel to the remote pool (or a pool of another POOLTIME_HOME).
        let mut check = local.local_key_check().await;
        if check == KeyCheck::Failed {
            tokio::time::sleep(Duration::from_millis(300)).await;
            check = local.local_key_check().await;
        }
        match check {
            KeyCheck::Works => return Ok(Some(local)),
            KeyCheck::Refused => {}
            // Never switch pools silently on a hiccup.
            KeyCheck::Failed => eprintln!(
                "note: the pool at {} did not answer the key check; using the pool at {}",
                local.label(),
                cfg.url
            ),
        }
    }
    Ok(Some(Client::remote(&cfg.url, cfg.key)?))
}

/// [`find_managed`], with "no pool" as an error that says how to start one or reach the remote
/// one.
pub async fn require(paths: &Paths) -> anyhow::Result<Client> {
    find_managed(paths)
        .await?
        .ok_or_else(|| anyhow!(not_running_hint(paths)))
}

/// What a command does at the fleet server's pool, when this machine's Claude Code or its view
/// leads there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ThereFor {
    SignIn,
    Keys,
}

/// The pool an account is signed in to: [`find_managed`]'s, unless this machine can't manage that
/// one (or there is none) and its Claude Code uses the pool in the fleet server, which an admin
/// view here can sign accounts in to. `None` when there is no pool at all; a pool here that
/// refuses this machine's key is an error that says what to do.
pub async fn find_for_signin(paths: &Paths) -> anyhow::Result<Option<Client>> {
    find_here_or_in_fleet(paths, ThereFor::SignIn).await
}

/// The pool whose client keys `pooltime keys` manages: [`find_managed`]'s, unless this machine
/// can't manage that one (or there is none) and an admin view here manages the fleet server's.
pub async fn find_for_keys(paths: &Paths) -> anyhow::Result<Client> {
    find_here_or_in_fleet(paths, ThereFor::Keys)
        .await?
        .ok_or_else(|| anyhow!(not_running_hint(paths)))
}

async fn find_here_or_in_fleet(paths: &Paths, to: ThereFor) -> anyhow::Result<Option<Client>> {
    let found = find_managed(paths).await?;
    if let Some(c) = &found {
        // A remote pool was set up by hand: never another one in its place. Nor on a hiccup.
        if c.is_remote() || c.local_key_check().await != KeyCheck::Refused {
            return Ok(found);
        }
    }
    if let Some((server, c)) = fleet_pool(paths, to).await {
        match to {
            ThereFor::SignIn => eprintln!(
                "note: Claude Code here uses the pool in the fleet server at {server}: signing in \
                 there, as `pooltime view login` does"
            ),
            ThereFor::Keys => {
                eprintln!("note: these are the keys of the pool in the fleet server at {server}")
            }
        }
        return Ok(Some(c));
    }
    if let Some(c) = &found {
        c.check_manage().await?;
    }
    Ok(found)
}

/// Whether the pool at `url` is reached on this machine: on loopback, or where `own_pool` (which may
/// be bound to one of its network addresses) is.
fn on_this_machine(url: &str, own_pool: &str) -> bool {
    url.trim_end_matches('/') == own_pool.trim_end_matches('/')
        || reqwest::Url::parse(url).is_ok_and(|u| is_loopback(&u))
}

/// The pool in the fleet server and that server's URL, when the view may manage it (it is an
/// admin's, and the server runs inside the pool). Says why when only that fails.
///
/// To sign in, it must be certain that this machine's profiles use that pool: every one connected
/// to a pool, here or elsewhere, points at the agent's relay now, and the agent and the view are on
/// the same server. For the keys the view is enough, unless a profile uses a pool on this machine
/// (one that is down now, say) or the relay to another fleet server, whose keys may be the ones
/// meant.
async fn fleet_pool(paths: &Paths, to: ThereFor) -> Option<(String, Client)> {
    let dir = paths.fleet_dir();
    let view = ViewConfig::load(&dir).ok()?;
    let agent = AgentConfig::load(&dir).ok();
    let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
    let relay = agent.as_ref().map(|a| a.inference.relay_url());
    let on_relay = |u: &str| relay.as_deref().is_some_and(|r| same(u, r));
    // Where each profile points now: a record, or an entry in `config.toml`, can be left over
    // from before the profile moved to or from a pool here.
    let cfg = Config::load(paths).ok()?;
    let own_pool = crate::claude_code::pool_base_url(&cfg);
    let own = cfg.profiles;
    let recorded = crate::claude_code::remote::records(paths);
    let urls: Vec<Option<String>> = (own.iter().map(|p| &p.settings_dir))
        .chain(recorded.iter().map(|r| &r.settings_dir))
        .map(|dir| crate::claude_code::remote::pool_url(dir))
        .collect();
    let same_server = agent.is_some_and(|a| same(&a.server, &view.server));
    match to {
        ThereFor::SignIn => {
            let all = urls.iter().all(|u| u.as_deref().is_some_and(on_relay));
            if recorded.is_empty() || !all || !same_server {
                return None;
            }
        }
        ThereFor::Keys => {
            // The relay to another fleet server is another pool too.
            let here = |u: &&String| !(same_server && on_relay(u)) && on_this_machine(u, &own_pool);
            if let Some(u) = urls.iter().flatten().find(here) {
                eprintln!(
                    "note: not using the pool in the fleet server at {}: Claude Code here uses \
                     another one, at {u}",
                    view.server
                );
                return None;
            }
        }
    }
    let c = super::view::pool_client(&view).ok()?;
    let status = tokio::time::timeout(Duration::from_secs(10), c.get("/api/v1/status"))
        .await
        .unwrap_or_else(|_| Err(anyhow!("no answer within 10 s")));
    match status {
        Ok(_) => Some((view.server, c)),
        Err(e) => {
            eprintln!(
                "note: can't {} through the fleet server at {}: {e:#}",
                match to {
                    ThereFor::SignIn => "sign in",
                    ThereFor::Keys => "manage client keys",
                },
                view.server
            );
            None
        }
    }
}

/// What to say when no pool can be managed from here: start one, or, when this machine's Claude
/// Code profiles use a pool on another machine, how to manage that one.
pub fn not_running_hint(paths: &Paths) -> String {
    match remote_pool_in_use(paths) {
        Some(url) => format!(
            "no pool runs on this machine; your Claude Code profiles use {}. {}",
            pool_words(&url),
            setup_remote_hint(paths, &url)
        ),
        None => START_HINT.to_string(),
    }
}

/// The remote pool this machine's profiles point at (`connect --remote`), if any.
pub fn remote_pool_in_use(paths: &Paths) -> Option<String> {
    crate::claude_code::remote::records(paths)
        .into_iter()
        .map(|r| r.base_url)
        .next()
}

/// Whether `url` is on this machine's loopback: for a pool elsewhere, a relay or tunnel to it.
pub fn is_loopback(url: &reqwest::Url) -> bool {
    let h = url.host_str().unwrap_or("");
    let h = h.trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost")
        || h.parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Stands for the pool's machine in a command, when its name is not known here.
const POOL_HOST: &str = "<pool-host>";

/// The host of the pool at `url`, to reach it by SSH; `None` when `url` doesn't say (it is a
/// relay or tunnel on this machine).
fn pool_host(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    (!is_loopback(&u))
        .then(|| u.host_str().map(str::to_string))
        .flatten()
}

/// The pool on another machine that profiles here use at `url`, in words.
pub fn pool_words(url: &str) -> String {
    match pool_host(url) {
        Some(_) => format!("the pool at {url}"),
        None => format!("a pool on another machine (through {url} here)"),
    }
}

/// The command that hands this machine the remote admin key of the pool at `url` (fetched over
/// SSH, never shown on screen). A loopback `url` never stands for the pool's machine: this
/// machine's relay to it takes no management calls.
pub fn use_remote_cmd(url: &str) -> String {
    match pool_host(url) {
        Some(host) => format!("pooltime pool use-remote {url} --ssh {host}"),
        None => format!("pooltime pool use-remote http://{POOL_HOST}:3460 --ssh {POOL_HOST}"),
    }
}

/// How to set up managing the pool at `url` from this machine.
pub fn setup_remote_hint(paths: &Paths, url: &str) -> String {
    format!(
        "{}To manage it from here, run `pooltime remote-admin enable` on that machine, then here: \
         `{}` (see docs/remote-access.md)",
        view_login_hint(paths),
        use_remote_cmd(url)
    )
}

/// How to sign accounts in when the pool runs in the fleet server this machine has a view of
/// (a sentence and a space); empty without a view.
fn view_login_hint(paths: &Paths) -> String {
    match ViewConfig::load(&paths.fleet_dir()) {
        Ok(v) => format!(
            "If that pool runs in your fleet server, `pooltime view login NAME` signs an account \
             in (a new name makes a Claude account). It needs an admin view: if this one isn't \
             yet, run `pooltime server promote {}` on the server. ",
            v.name
        ),
        Err(_) => String::new(),
    }
}

/// What to say when the pool refused this machine's credential (see [`Client::check_manage`]).
pub fn manage_hint(c: &Client, paths: Option<&Paths>) -> String {
    if let Some(url) = c.remote_url() {
        return format!(
            "the pool at {url} refused this machine's remote admin key: it was rotated or \
             disabled there, or this machine's address is not in its allow list. Run `pooltime \
             remote-admin status` on that machine, then set the key up here again: `pooltime pool \
             use-remote {url} --ssh {}`",
            pool_host(url).as_deref().unwrap_or(POOL_HOST)
        );
    }
    if c.is_fleet() {
        return "the fleet server refused this view's admin token".to_string();
    }
    if let Some((paths, url)) = paths.and_then(|p| Some((p, remote_pool_in_use(p)?))) {
        return format!(
            "the pool answering at {} does not take this machine's management key: it is not \
             this machine's pool, but maybe a relay or tunnel to another. Your Claude Code \
             profiles use {}. {}",
            c.addr,
            pool_words(&url),
            setup_remote_hint(paths, &url)
        );
    }
    format!(
        "the pool at {} refused this machine's management key ({}): is it running with this \
         POOLTIME_HOME? {}If it runs on another machine, set up remote management: run `pooltime \
         remote-admin enable` there, then here `pooltime pool use-remote URL --ssh HOST`",
        c.addr,
        paths
            .map(|p| mgmt_key_path(p).display().to_string())
            .unwrap_or_else(|| "run/mgmt.key".into()),
        paths.map(view_login_hint).unwrap_or_default()
    )
}

impl Client {
    fn http() -> anyhow::Result<Http> {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(120))
            .build()
            .map(Http::plain)
            .context("building the HTTP client")
    }

    fn new(addr: SocketAddr, paths: Paths) -> anyhow::Result<Client> {
        Ok(Client {
            addr,
            paths: Some(paths),
            http: Self::http()?,
            via: None,
        })
    }

    /// The pool at `url` (its root URL), managed with its remote admin `key`.
    pub fn remote(url: &str, key: String) -> anyhow::Result<Client> {
        Ok(Client {
            addr: SocketAddr::from(([0, 0, 0, 0], 0)),
            paths: None,
            http: Self::http()?,
            via: Some(Box::new(Via {
                base: url.trim_end_matches('/').to_string(),
                token: key,
                fleet: false,
            })),
        })
    }

    /// Whether this is a pool on another machine (`pooltime pool use-remote`).
    pub fn is_remote(&self) -> bool {
        self.remote_url().is_some()
    }

    /// Whether the pool is reached somewhere else than on this machine: a remote pool, or the
    /// fleet server's.
    pub fn is_elsewhere(&self) -> bool {
        self.via.is_some()
    }

    /// The remote pool's URL, for a pool on another machine.
    fn remote_url(&self) -> Option<&str> {
        self.via
            .as_deref()
            .filter(|v| !v.fleet)
            .map(|v| v.base.as_str())
    }

    fn is_fleet(&self) -> bool {
        self.via.as_deref().is_some_and(|v| v.fleet)
    }

    /// Whether this machine's management key (`run/mgmt.key`) manages the pool answering here.
    /// A pool too old to say (no `GET /api/v1/session`) counts as yes.
    async fn local_key_check(&self) -> KeyCheck {
        let Ok(key) = self.mgmt_key() else {
            return KeyCheck::Refused;
        };
        let resp = self
            .http
            .get(format!("{}/api/v1/session", self.base()))
            .bearer_auth(key)
            .timeout(Duration::from_secs(5))
            .send()
            .await;
        match resp.map(|r| r.status()) {
            Ok(reqwest::StatusCode::UNAUTHORIZED) => KeyCheck::Refused,
            Ok(s) if s.is_server_error() => KeyCheck::Failed,
            Ok(_) => KeyCheck::Works,
            Err(_) => KeyCheck::Failed,
        }
    }

    /// The pool this client acts on, for questions: "this machine's pool (127.0.0.1:3460)" or
    /// "the pool at http://pool-host:3460".
    pub fn target(&self) -> String {
        if self.is_elsewhere() {
            format!("the pool at {}", self.label())
        } else {
            format!("this machine's pool ({})", self.label())
        }
    }

    /// Fail, saying how to fix it, unless this client may manage the pool. Commands that change
    /// something call it before they ask any question. A pool too old to answer
    /// `GET /api/v1/session` passes (the change itself then says whether the key works).
    pub async fn check_manage(&self) -> anyhow::Result<()> {
        if self.is_fleet() {
            return Ok(());
        }
        let Ok(cred) = self.credential() else {
            bail!("{}", manage_hint(self, self.paths.as_ref()));
        };
        let resp = self
            .http
            .get(format!("{}/api/v1/session", self.base()))
            .bearer_auth(cred)
            .timeout(Duration::from_secs(10))
            .send()
            .await;
        let resp = match resp {
            Ok(r) => r,
            Err(e) => return Err(self.unanswered(e).await),
        };
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED
            || resp.status() == reqwest::StatusCode::FORBIDDEN
        {
            bail!("{}", manage_hint(self, self.paths.as_ref()));
        }
        Ok(())
    }

    /// The management API of the pool whose daemon runs the fleet server at `server`, over
    /// `http` (pinned to its certificate), authorized by an admin `token`.
    pub fn via_fleet(server: &str, http: impl Into<Http>, token: String) -> Client {
        Client {
            addr: SocketAddr::from(([0, 0, 0, 0], 0)),
            paths: None,
            http: http.into(),
            via: Some(Box::new(Via {
                base: format!("{}/fleet/v1/pool", server.trim_end_matches('/')),
                token,
                fleet: true,
            })),
        }
    }

    /// `http://<addr>`, the remote pool's URL, or the fleet server's pool URL.
    pub fn base(&self) -> String {
        match self.via.as_deref() {
            Some(v) => v.base.clone(),
            None => format!("http://{}", self.addr),
        }
    }

    /// Where the pool is, as shown to the user.
    pub fn label(&self) -> String {
        match self.via.as_deref() {
            Some(v) => v.base.clone(),
            None => self.addr.to_string(),
        }
    }

    /// What requests authenticate with: the management key, the remote admin key, or the fleet
    /// admin token.
    fn credential(&self) -> anyhow::Result<String> {
        match self.via.as_deref() {
            Some(v) => Ok(v.token.clone()),
            None => self.mgmt_key(),
        }
    }

    /// The management key the daemon wrote at start (`run/mgmt.key`).
    pub fn mgmt_key(&self) -> anyhow::Result<String> {
        let paths = self
            .paths
            .as_ref()
            .context("a pool on another machine has no local management key")?;
        let path = mgmt_key_path(paths);
        let key = std::fs::read_to_string(&path).with_context(|| {
            format!(
                "reading the management key at {} (is the daemon using this POOLTIME_HOME?)",
                path.display()
            )
        })?;
        Ok(key.trim().to_string())
    }

    pub async fn get(&self, path: &str) -> anyhow::Result<Value> {
        self.send(reqwest::Method::GET, path, None, false).await
    }

    /// An authenticated `POST` with a JSON body.
    pub async fn post(&self, path: &str, body: Value) -> anyhow::Result<Value> {
        self.send(reqwest::Method::POST, path, Some(body), true)
            .await
    }

    /// An authenticated `DELETE`.
    pub async fn delete(&self, path: &str) -> anyhow::Result<Value> {
        self.send(reqwest::Method::DELETE, path, None, true).await
    }

    /// An authenticated `GET`; `None` on 404.
    pub async fn get_authed_opt(&self, path: &str) -> anyhow::Result<Option<Value>> {
        let resp = self
            .http
            .get(format!("{}{path}", self.base()))
            .bearer_auth(self.credential()?)
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .send()
            .await;
        let resp = match resp {
            Ok(r) => r,
            Err(e) => return Err(self.unanswered(e).await),
        };
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .context("reading the pooltime response")?;
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status.is_success() {
            return Ok(Some(v));
        }
        self.refused(status)?;
        match error_text(&v) {
            Some(m) => bail!("{m}"),
            None => bail!("pooltime answered HTTP {status}"),
        }
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        auth: bool,
    ) -> anyhow::Result<Value> {
        let mut req = self.http.request(method, format!("{}{path}", self.base()));
        // A remote pool's Host guard lets only the remote admin key through, reads included.
        let auth = auth || self.via.is_some();
        if auth {
            req = req.bearer_auth(self.credential()?);
        }
        if self.is_fleet() {
            req = req.header(VERSION_HEADER, PROTOCOL_VERSION.to_string());
        }
        if let Some(b) = body {
            req = req
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(b.to_string());
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => return Err(self.unanswered(e).await),
        };
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .context("reading the pooltime response")?;
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(v);
        }
        if auth {
            self.refused(status)?;
        }
        match error_text(&v) {
            Some(m) => bail!("{m}"),
            None => bail!("pooltime answered HTTP {status}"),
        }
    }
}

impl Client {
    /// What a request that got no answer says. A remote pool whose name doesn't resolve here
    /// names the setting and the cause. Its key is never sent to another address instead, not
    /// even the fleet agent's direct one to the same machine: that path's certificate check is
    /// the fleet server's, which takes no remote admin key, and the pool's own port (plain HTTP)
    /// has nothing to check.
    async fn unanswered(&self, e: crate::fleet::route::Error) -> anyhow::Error {
        let unknown = match self.remote_url() {
            Some(url) if e.is_connect() => unresolved(url).await,
            _ => None,
        };
        let err = anyhow::Error::new(e).context(format!("calling pooltime at {}", self.base()));
        match unknown {
            Some(said) => err.context(said),
            None => err,
        }
    }

    /// A 401 on a call that sent this machine's credential: say how to fix it (never the raw
    /// "management key required").
    fn refused(&self, status: reqwest::StatusCode) -> anyhow::Result<()> {
        if status == reqwest::StatusCode::UNAUTHORIZED && !self.is_fleet() {
            bail!("{}", manage_hint(self, self.paths.as_ref()));
        }
        Ok(())
    }
}

/// What to say when the host of the remote pool's `url` is a name that doesn't resolve now.
async fn unresolved(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let host = u.host_str()?.trim_matches(['[', ']']);
    let port = u.port_or_known_default()?;
    let found = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, port)),
    );
    // No answer in time says nothing about the name.
    found.await.ok()?.err()?;
    // A certificate names a host, so an https pool can't be set by an address instead. An address
    // that another machine gets later would be sent the key.
    let instead = match u.scheme() {
        "http" => format!(
            ", or run `pooltime pool use-remote http://<address>:{port} --ssh <address>` with its \
             tailnet address or one that stays the same"
        ),
        _ => String::new(),
    };
    Some(format!(
        "the name {host} can't be resolved on this computer. It is the pool's address in the \
         remote pool setting (`url` in {}), and the DNS in use now doesn't know it (a VPN's may \
         answer first). Have that DNS know the name{instead}",
        crate::remote_admin::CLIENT_FILE,
    ))
}

/// What a refusal says: the pool's `{"error": {"message": …}}` or the fleet server's
/// `{"error": …}`.
fn error_text(v: &Value) -> Option<&str> {
    let e = &v["error"];
    e["message"].as_str().or_else(|| e.as_str())
}

/// Percent-encode one path segment (account ids are `[a-z0-9_-]`, but never trust input).
pub fn seg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// One line from stdin (trimmed), `None` at end of input. Runs off the async threads.
pub async fn read_line() -> anyhow::Result<Option<String>> {
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        let n = std::io::stdin().lock().read_line(&mut line)?;
        Ok::<_, std::io::Error>((n > 0).then(|| line.trim().to_string()))
    })
    .await
    .context("reading stdin")?
    .context("reading stdin")
}

/// Ask `question [y/N]`; only `y`/`yes` agrees (end of input is "no").
pub async fn confirm(question: &str) -> anyhow::Result<bool> {
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let answer = read_line().await?;
    if answer.is_none() {
        println!();
    }
    Ok(matches!(
        answer.as_deref().map(str::to_ascii_lowercase).as_deref(),
        Some("y" | "yes")
    ))
}

/// No local browser to use: an SSH session, or Linux with neither X11 nor Wayland.
pub fn headless() -> bool {
    headless_with(|k| std::env::var_os(k).filter(|v| !v.is_empty()).is_some())
}

fn headless_with(set: impl Fn(&str) -> bool) -> bool {
    set("SSH_TTY") || (cfg!(target_os = "linux") && !set("DISPLAY") && !set("WAYLAND_DISPLAY"))
}

/// Whether [`open_browser`] may open one here.
pub fn may_open_browser() -> bool {
    !std::env::var_os(NO_BROWSER_ENV).is_some_and(|v| !v.is_empty() && v != "0") && !headless()
}

/// Open `url` with `open` (macOS) / `xdg-open` (Linux). Returns whether a browser was launched;
/// never when `POOLTIME_NO_BROWSER` is set or the session is [`headless`].
pub fn open_browser(url: &str) -> bool {
    if !may_open_browser() {
        return false;
    }
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pool_here_is_known_by_loopback_or_its_own_address() {
        let own = "http://192.0.2.7:3460";
        for url in [
            "http://127.0.0.1:3460",
            "http://localhost:9",
            "http://192.0.2.7:3460/",
        ] {
            assert!(on_this_machine(url, own), "{url}");
        }
        for url in [
            "http://192.0.2.8:3460",
            "https://gateway.example.com",
            "junk",
        ] {
            assert!(!on_this_machine(url, own), "{url}");
        }
    }

    #[tokio::test]
    async fn only_an_unknown_name_is_blamed_and_only_http_is_offered_an_address() {
        let said = unresolved("http://pool-name.invalid:3460").await.unwrap();
        assert!(said.contains("use-remote http://<address>:3460"), "{said}");
        let said = unresolved("https://pool-name.invalid").await.unwrap();
        assert!(!said.contains("use-remote"), "{said}");
        for url in ["http://127.0.0.1:1", "http://[::1]:1"] {
            assert_eq!(unresolved(url).await, None, "{url}");
        }
    }

    #[test]
    fn headless_rule() {
        let env = |vars: &'static [&'static str]| move |k: &str| vars.contains(&k);
        assert!(headless_with(env(&["SSH_TTY", "DISPLAY"])));
        assert!(!headless_with(env(&["DISPLAY"])));
        assert!(!headless_with(env(&["WAYLAND_DISPLAY"])));
        // Linux without a display server is headless; macOS always has a browser.
        assert_eq!(headless_with(env(&[])), cfg!(target_os = "linux"));
    }

    #[test]
    fn a_loopback_url_never_names_the_pools_machine() {
        assert_eq!(
            use_remote_cmd("http://mini-1:3460"),
            "pooltime pool use-remote http://mini-1:3460 --ssh mini-1"
        );
        assert_eq!(
            pool_words("http://mini-1:3460"),
            "the pool at http://mini-1:3460"
        );
        for url in [
            "http://127.0.0.1:3466",
            "http://localhost:3466",
            "http://[::1]:3466",
        ] {
            assert_eq!(
                use_remote_cmd(url),
                "pooltime pool use-remote http://<pool-host>:3460 --ssh <pool-host>"
            );
            assert!(pool_words(url).starts_with("a pool on another machine"));
            // A remote pool managed through a tunnel keeps its URL; its machine is not this one.
            let hint = manage_hint(&Client::remote(url, "k".into()).unwrap(), None);
            assert!(
                hint.contains(&format!("use-remote {url} --ssh <pool-host>`")),
                "{hint}"
            );
        }
    }

    #[test]
    fn seg_encodes() {
        assert_eq!(seg("work-1_a"), "work-1_a");
        assert_eq!(seg("a/b c"), "a%2Fb%20c");
    }
}
