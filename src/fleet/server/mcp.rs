//! The MCP sign-in broker: the fleet server is its own OAuth client of remote MCP servers (Slack,
//! Linear, Home Assistant…), signs in to each once, keeps the only copy of each refresh token in
//! `mcp.db` (0600, beside `fleet.db`), refreshes it under a lock, and proxies every machine's
//! MCP traffic to the upstream with its own access token (`routes::mcp`).
//!
//! Why one holder: refresh tokens rotate, so two machines holding a copy of one would revoke
//! each other. Each machine's own direct sign-in (the laptop's) is a separate client
//! registration and never interferes.
//!
//! The sign-in follows the MCP authorization spec: protected-resource metadata (from the 401's
//! `WWW-Authenticate`, else the well-known URLs), then the authorization server's metadata,
//! dynamic client registration where offered (else a client id the owner registered), PKCE
//! S256 and the `resource` parameter. The redirect goes to this server's public URL
//! ([`CALLBACK_PATH`]); the callback takes only a `state` it issued, once, within
//! [`LOGIN_TTL_MS`].
//!
//! Tokens, client secrets, codes and states never reach a log, an answer or CLI output: logs
//! carry the profile, the server's name and an OAuth error code at most.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use crate::fleet::proto::{McpBrokered, McpLoginRequest};
use crate::signin::pkce::{random_token, Pkce};

pub const DB_FILE: &str = "mcp.db";
const LOCKS_DIR: &str = "mcp-locks";
/// How long a sign-in link works (long enough to open it on a phone).
pub const LOGIN_TTL_MS: u64 = 10 * 60 * 1000;
/// An access token is refreshed this long before it expires.
const REFRESH_EARLY_MS: u64 = 60_000;
/// Where the authorization server sends the browser back (no protocol header: a browser).
pub const CALLBACK_PATH: &str = "/fleet/v1/mcp-callback";
/// The proxy: `/fleet/v1/mcp/{profile}/{name}`.
pub const PROXY_PREFIX: &str = "/fleet/v1/mcp/";
/// Discovery, registration and token requests (never the proxied traffic).
const OAUTH_TIMEOUT: Duration = Duration::from_secs(30);
/// Metadata and token answers are small; anything bigger is refused unread.
const META_LIMIT: usize = 1 << 20;
const CLIENT_NAME: &str = "pooltime fleet MCP broker";

/// A brokered server's sign-in, tokens included. Never logged (see `Debug`) or served.
#[derive(Clone, PartialEq, Eq)]
pub struct Grant {
    pub profile: String,
    pub name: String,
    pub url: String,
    pub client: Client,
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// 0: unknown (used until the upstream refuses it).
    pub expires_ms: u64,
    pub status: Status,
    pub error: Option<String>,
    pub updated_ms: u64,
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grant")
            .field("profile", &self.profile)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("expires_ms", &self.expires_ms)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    /// The authorization server refused the refresh token: sign in again.
    NeedsLogin,
    /// The last refresh failed for a reason that may pass (network, 5xx).
    Error,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::NeedsLogin => "needs_login",
            Status::Error => "error",
        }
    }

    fn parse(s: &str) -> Status {
        match s {
            "needs_login" => Status::NeedsLogin,
            "error" => Status::Error,
            _ => Status::Ok,
        }
    }
}

/// How the broker is known to an authorization server, and where it gets tokens.
#[derive(Clone, PartialEq, Eq)]
pub struct Client {
    pub client_id: String,
    pub client_secret: Option<String>,
    /// `none`, `client_secret_post` or `client_secret_basic`.
    pub auth_method: String,
    pub token_endpoint: String,
    /// RFC 8707 `resource`: the protected resource's identifier.
    pub resource: String,
    pub scope: Option<String>,
}

/// A sign-in waiting for its callback.
#[derive(Clone)]
struct Pending {
    profile: String,
    name: String,
    url: String,
    verifier: String,
    redirect_uri: String,
    client: Client,
    expires_ms: u64,
}

/// `mcp.db`. Cheap to clone; another process (`pooltime server mcp`) may use it at once.
#[derive(Clone)]
pub struct McpStore {
    conn: Arc<Mutex<Connection>>,
}

impl McpStore {
    /// Open (or make) `mcp.db` in `fleet_dir`, 0600.
    pub fn open(fleet_dir: &Path) -> anyhow::Result<McpStore> {
        use std::os::unix::fs::OpenOptionsExt;
        crate::fsutil::create_private_dir(fleet_dir)
            .with_context(|| format!("create {}", fleet_dir.display()))?;
        let db = fleet_dir.join(DB_FILE);
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&db)
            .with_context(|| format!("create {}", db.display()))?;
        crate::fsutil::ensure_mode(&db, 0o600)?;
        let conn = Connection::open(&db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS mcp_grants (
                 profile TEXT NOT NULL,
                 name TEXT NOT NULL,
                 url TEXT NOT NULL,
                 client_id TEXT NOT NULL,
                 client_secret TEXT,
                 auth_method TEXT NOT NULL,
                 token_endpoint TEXT NOT NULL,
                 resource TEXT NOT NULL,
                 scope TEXT,
                 access_token TEXT NOT NULL,
                 refresh_token TEXT,
                 expires_ms INTEGER NOT NULL,
                 status TEXT NOT NULL,
                 error TEXT,
                 updated_ms INTEGER NOT NULL,
                 PRIMARY KEY (profile, name)
             );
             CREATE TABLE IF NOT EXISTS mcp_logins (
                 state_hash TEXT PRIMARY KEY,
                 profile TEXT NOT NULL,
                 name TEXT NOT NULL,
                 url TEXT NOT NULL,
                 verifier TEXT NOT NULL,
                 redirect_uri TEXT NOT NULL,
                 client_id TEXT NOT NULL,
                 client_secret TEXT,
                 auth_method TEXT NOT NULL,
                 token_endpoint TEXT NOT NULL,
                 resource TEXT NOT NULL,
                 scope TEXT,
                 expires_ms INTEGER NOT NULL
             );",
        )?;
        Ok(McpStore {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn put_pending(&self, state: &str, p: &Pending, now_ms: u64) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM mcp_logins WHERE expires_ms < ?1",
            params![now_ms as i64],
        )?;
        conn.execute(
            "INSERT INTO mcp_logins (state_hash, profile, name, url, verifier, redirect_uri,
                 client_id, client_secret, auth_method, token_endpoint, resource, scope, expires_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                crate::fleet::sync::sha256_hex(state.as_bytes()),
                p.profile,
                p.name,
                p.url,
                p.verifier,
                p.redirect_uri,
                p.client.client_id,
                p.client.client_secret,
                p.client.auth_method,
                p.client.token_endpoint,
                p.client.resource,
                p.client.scope,
                p.expires_ms as i64,
            ],
        )?;
        Ok(())
    }

    /// The sign-in `state` names, taken out (one-shot): `None` for a state never issued, already
    /// used or expired.
    fn take_pending(&self, state: &str, now_ms: u64) -> anyhow::Result<Option<Pending>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let hash = crate::fleet::sync::sha256_hex(state.as_bytes());
        let p = tx
            .query_row(
                "SELECT profile, name, url, verifier, redirect_uri, client_id, client_secret,
                        auth_method, token_endpoint, resource, scope, expires_ms
                 FROM mcp_logins WHERE state_hash = ?1",
                params![hash],
                |r| {
                    Ok(Pending {
                        profile: r.get(0)?,
                        name: r.get(1)?,
                        url: r.get(2)?,
                        verifier: r.get(3)?,
                        redirect_uri: r.get(4)?,
                        client: Client {
                            client_id: r.get(5)?,
                            client_secret: r.get(6)?,
                            auth_method: r.get(7)?,
                            token_endpoint: r.get(8)?,
                            resource: r.get(9)?,
                            scope: r.get(10)?,
                        },
                        expires_ms: r.get::<_, i64>(11)? as u64,
                    })
                },
            )
            .optional()?;
        tx.execute(
            "DELETE FROM mcp_logins WHERE state_hash = ?1 OR expires_ms < ?2",
            params![hash, now_ms as i64],
        )?;
        tx.commit()?;
        Ok(p.filter(|p| p.expires_ms >= now_ms))
    }

    pub fn save(&self, g: &Grant) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO mcp_grants (profile, name, url, client_id, client_secret, auth_method,
                 token_endpoint, resource, scope, access_token, refresh_token, expires_ms, status,
                 error, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT (profile, name) DO UPDATE SET url = excluded.url,
                 client_id = excluded.client_id, client_secret = excluded.client_secret,
                 auth_method = excluded.auth_method, token_endpoint = excluded.token_endpoint,
                 resource = excluded.resource, scope = excluded.scope,
                 access_token = excluded.access_token, refresh_token = excluded.refresh_token,
                 expires_ms = excluded.expires_ms, status = excluded.status,
                 error = excluded.error, updated_ms = excluded.updated_ms",
            params![
                g.profile,
                g.name,
                g.url,
                g.client.client_id,
                g.client.client_secret,
                g.client.auth_method,
                g.client.token_endpoint,
                g.client.resource,
                g.client.scope,
                g.access_token,
                g.refresh_token,
                g.expires_ms as i64,
                g.status.as_str(),
                g.error,
                g.updated_ms as i64,
            ],
        )?;
        Ok(())
    }

    pub fn grant(&self, profile: &str, name: &str) -> anyhow::Result<Option<Grant>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT profile, name, url, client_id, client_secret, auth_method, token_endpoint,
                        resource, scope, access_token, refresh_token, expires_ms, status, error,
                        updated_ms
                 FROM mcp_grants WHERE profile = ?1 AND name = ?2",
                params![profile, name],
                |r| {
                    Ok(Grant {
                        profile: r.get(0)?,
                        name: r.get(1)?,
                        url: r.get(2)?,
                        client: Client {
                            client_id: r.get(3)?,
                            client_secret: r.get(4)?,
                            auth_method: r.get(5)?,
                            token_endpoint: r.get(6)?,
                            resource: r.get(7)?,
                            scope: r.get(8)?,
                        },
                        access_token: r.get(9)?,
                        refresh_token: r.get(10)?,
                        expires_ms: r.get::<_, i64>(11)? as u64,
                        status: Status::parse(&r.get::<_, String>(12)?),
                        error: r.get(13)?,
                        updated_ms: r.get::<_, i64>(14)? as u64,
                    })
                },
            )
            .optional()?)
    }

    /// Every brokered server (of `profile`, or all), without tokens.
    pub fn list(&self, profile: Option<&str>) -> anyhow::Result<Vec<McpBrokered>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT profile, name, url, status, expires_ms, updated_ms, error FROM mcp_grants
             WHERE ?1 IS NULL OR profile = ?1 ORDER BY profile, name",
        )?;
        let rows = stmt
            .query_map(params![profile], |r| {
                Ok(McpBrokered {
                    profile: r.get(0)?,
                    name: r.get(1)?,
                    url: r.get(2)?,
                    status: r.get(3)?,
                    expires_ms: r.get::<_, i64>(4)? as u64,
                    updated_ms: r.get::<_, i64>(5)? as u64,
                    error: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Forget a server's sign-in (and any pending one). Whether there was one.
    pub fn remove(&self, profile: &str, name: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM mcp_logins WHERE profile = ?1 AND name = ?2",
            params![profile, name],
        )?;
        Ok(conn.execute(
            "DELETE FROM mcp_grants WHERE profile = ?1 AND name = ?2",
            params![profile, name],
        )? > 0)
    }

    fn mark(&self, profile: &str, name: &str, status: Status, error: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE mcp_grants SET status = ?3, error = ?4 WHERE profile = ?1 AND name = ?2",
            params![profile, name, status.as_str(), error],
        )?;
        Ok(())
    }
}

/// A server name: what Claude Code shows and the proxy path carries.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        && !name.starts_with('.')
}

/// An upstream URL the broker talks to: https, or http on loopback (a local server, tests).
pub fn check_url(url: &str) -> anyhow::Result<reqwest::Url> {
    let u = reqwest::Url::parse(url).map_err(|e| anyhow!("not a URL ({e})"))?;
    let Some(host) = u.host_str() else {
        bail!("the URL has no host");
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let loopback = host.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    match u.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => bail!("the URL must be https:// (or http:// on this machine)"),
    }
    if !u.username().is_empty() || u.password().is_some() {
        bail!("the URL must not carry a user name or password");
    }
    Ok(u)
}

/// One server's refresh lock.
type RefreshLock = Arc<tokio::sync::Mutex<()>>;

/// The broker as the running server holds it: the store, one lock per server for refreshes
/// (plus a file lock across processes: a seamless restart briefly runs two), and an HTTP client
/// for the upstreams.
#[derive(Clone)]
pub struct Broker {
    pub store: McpStore,
    locks: Arc<Mutex<HashMap<(String, String), RefreshLock>>>,
    pub http: reqwest::Client,
    lock_dir: PathBuf,
}

/// Why no access token could be had.
#[derive(Debug)]
pub enum TokenError {
    /// No sign-in for this name.
    Unknown,
    /// The sign-in was refused: someone must sign in again.
    NeedsLogin,
    /// A refresh failed for a reason that may pass.
    Failed(String),
}

impl Broker {
    pub fn open(fleet_dir: &Path) -> anyhow::Result<Broker> {
        Ok(Broker {
            store: McpStore::open(fleet_dir)?,
            locks: Arc::default(),
            http: http_client()?,
            lock_dir: fleet_dir.join(LOCKS_DIR),
        })
    }

    fn lock_of(&self, profile: &str, name: &str) -> RefreshLock {
        self.locks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry((profile.to_owned(), name.to_owned()))
            .or_default()
            .clone()
    }

    async fn read(&self, profile: &str, name: &str) -> Result<Grant, TokenError> {
        let (store, p, n) = (self.store.clone(), profile.to_owned(), name.to_owned());
        match tokio::task::spawn_blocking(move || store.grant(&p, &n)).await {
            Ok(Ok(Some(g))) => Ok(g),
            Ok(Ok(None)) => Err(TokenError::Unknown),
            Ok(Err(e)) => Err(TokenError::Failed(format!("{e:#}"))),
            Err(e) => Err(TokenError::Failed(e.to_string())),
        }
    }

    /// The access token for `profile`/`name`, refreshed first when it expires within a minute
    /// or when `refused` (the token the upstream just turned down) is still the current one.
    /// Concurrent callers share one refresh: the second finds the new token after the lock.
    pub async fn access_token(
        &self,
        profile: &str,
        name: &str,
        refused: Option<&str>,
    ) -> Result<String, TokenError> {
        let usable = |g: &Grant| {
            g.status != Status::NeedsLogin
                && refused != Some(g.access_token.as_str())
                && fresh(g, crate::util::now_ms())
        };
        let g = self.read(profile, name).await?;
        if usable(&g) {
            return Ok(g.access_token);
        }
        if g.status == Status::NeedsLogin {
            return Err(TokenError::NeedsLogin);
        }
        let lock = self.lock_of(profile, name);
        let _held = lock.lock().await;
        // Across processes too; the file lock is taken off the async threads.
        let path = self.lock_dir.join(format!(
            "{}.lock",
            crate::fleet::sync::sha256_hex(format!("{profile}\n{name}").as_bytes())
        ));
        let dir = self.lock_dir.clone();
        let _file = tokio::task::spawn_blocking(move || {
            crate::fsutil::create_private_dir(&dir)?;
            crate::fsutil::FileLock::acquire(&path)
        })
        .await
        .map_err(|e| TokenError::Failed(e.to_string()))?
        .map_err(|e| TokenError::Failed(format!("refresh lock: {e}")))?;
        // Someone else may have refreshed while this waited.
        let g = self.read(profile, name).await?;
        if usable(&g) {
            return Ok(g.access_token);
        }
        if g.status == Status::NeedsLogin {
            return Err(TokenError::NeedsLogin);
        }
        self.refresh(g).await
    }

    async fn refresh(&self, g: Grant) -> Result<String, TokenError> {
        let Some(refresh) = g.refresh_token.clone() else {
            self.mark(&g, Status::NeedsLogin, "no refresh token").await;
            return Err(TokenError::NeedsLogin);
        };
        let mut form = vec![
            ("grant_type", "refresh_token".to_owned()),
            ("refresh_token", refresh),
            ("resource", g.client.resource.clone()),
        ];
        if let Some(s) = &g.client.scope {
            form.push(("scope", s.clone()));
        }
        match token_request(&self.http, &g.client, form).await {
            Ok(t) => {
                let now = crate::util::now_ms();
                let mut next = g.clone();
                next.access_token = t.access_token.clone();
                // A server that rotates sends a new one; one that doesn't keeps the old valid.
                if t.refresh_token.is_some() {
                    next.refresh_token = t.refresh_token;
                }
                next.expires_ms = t.expires_in.map_or(0, |s| now + s * 1000);
                next.status = Status::Ok;
                next.error = None;
                next.updated_ms = now;
                let store = self.store.clone();
                let saved = next.clone();
                match tokio::task::spawn_blocking(move || store.save(&saved)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        tracing::warn!(profile = %g.profile, server = %g.name, error = %format!("{e:#}"), "mcp broker: could not store a refreshed token")
                    }
                    Err(_) => {}
                }
                tracing::info!(profile = %g.profile, server = %g.name, "mcp broker: token refreshed");
                Ok(t.access_token)
            }
            Err(OAuthError::Refused(code)) => {
                tracing::warn!(profile = %g.profile, server = %g.name, error = %code, "mcp broker: refresh refused; sign in again");
                self.mark(&g, Status::NeedsLogin, &code).await;
                Err(TokenError::NeedsLogin)
            }
            Err(OAuthError::Other(why)) => {
                tracing::warn!(profile = %g.profile, server = %g.name, error = %why, "mcp broker: refresh failed");
                self.mark(&g, Status::Error, &why).await;
                Err(TokenError::Failed(why))
            }
        }
    }

    async fn mark(&self, g: &Grant, status: Status, why: &str) {
        let (store, p, n, w) = (
            self.store.clone(),
            g.profile.clone(),
            g.name.clone(),
            why.to_owned(),
        );
        let _ = tokio::task::spawn_blocking(move || store.mark(&p, &n, status, &w)).await;
    }
}

/// Whether `g`'s access token is good for a while yet at `now`: unknown expiry counts as good
/// (until the upstream refuses it); otherwise it must outlive the next minute, or half its
/// lifetime when that is shorter (so a short-lived token isn't refreshed on every request).
fn fresh(g: &Grant, now: u64) -> bool {
    if g.expires_ms == 0 {
        return true;
    }
    let early = REFRESH_EARLY_MS.min(g.expires_ms.saturating_sub(g.updated_ms) / 2);
    g.expires_ms > now.saturating_add(early)
}

/// The client for upstreams: no redirects (a token must not follow one), no total timeout (an
/// SSE stream lasts), a connect timeout.
fn http_client() -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
        .context("build the MCP broker's HTTP client")
}

/// The callback URL under the server's public `base` (`https://fleet.example.com`).
pub fn redirect_uri(base: &str) -> String {
    format!("{}{CALLBACK_PATH}", base.trim_end_matches('/'))
}

/// What discovery found: where to send the browser and get tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovered {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub resource: String,
    pub scope: Option<String>,
}

/// Start a sign-in to `req.url` as `profile`/`name`: discover, register (unless a client id is
/// given), and store the pending sign-in. The link to open.
pub async fn start_login(
    store: &McpStore,
    http: &reqwest::Client,
    profile: &str,
    name: &str,
    req: &McpLoginRequest,
    redirect_uri: &str,
) -> anyhow::Result<(String, u64)> {
    anyhow::ensure!(
        valid_name(name),
        "a server name is letters, digits, '-', '_' and '.' (at most 64)"
    );
    anyhow::ensure!(
        crate::fleet::sync::valid_profile(profile),
        "{profile}: not a profile id"
    );
    check_url(&req.url)?;
    check_url(redirect_uri).context("the callback URL")?;
    let found = discover(http, &req.url, req.scope.clone()).await?;
    let client = match &req.client_id {
        Some(id) => Client {
            client_id: id.clone(),
            client_secret: req.client_secret.clone(),
            auth_method: if req.client_secret.is_some() {
                "client_secret_post".into()
            } else {
                "none".into()
            },
            token_endpoint: found.token_endpoint.clone(),
            resource: found.resource.clone(),
            scope: found.scope.clone(),
        },
        None => {
            let reg = found.registration_endpoint.as_deref().context(
                "the server offers no dynamic client registration: register an OAuth app with it \
                 (redirect URL as printed by `pooltime server mcp callback-url`) and pass --client-id",
            )?;
            register(http, reg, redirect_uri, &found).await?
        }
    };
    let pkce = Pkce::generate();
    let state = random_token();
    let expires_ms = crate::util::now_ms() + LOGIN_TTL_MS;
    let mut link = check_url(&found.authorization_endpoint).context("authorization endpoint")?;
    {
        let mut q = link.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", &client.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", &state)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("resource", &client.resource);
        if let Some(s) = &client.scope {
            q.append_pair("scope", s);
        }
    }
    let pending = Pending {
        profile: profile.to_owned(),
        name: name.to_owned(),
        url: req.url.clone(),
        verifier: pkce.verifier,
        redirect_uri: redirect_uri.to_owned(),
        client,
        expires_ms,
    };
    let s = store.clone();
    tokio::task::spawn_blocking(move || s.put_pending(&state, &pending, crate::util::now_ms()))
        .await??;
    Ok((link.to_string(), expires_ms))
}

/// The outcome of a callback, for the page the browser shows.
#[derive(Debug, PartialEq, Eq)]
pub enum Callback {
    SignedIn {
        profile: String,
        name: String,
    },
    /// A state never issued, already used or expired.
    UnknownState,
    /// The authorization server said no, or the code exchange failed (an error code only).
    Failed(String),
}

/// Finish the sign-in `state` names with `code`: exchange it and store the tokens.
pub async fn finish_login(
    store: &McpStore,
    http: &reqwest::Client,
    state: &str,
    code: Option<&str>,
    error: Option<&str>,
) -> Callback {
    let (s, st) = (store.clone(), state.to_owned());
    let pending =
        match tokio::task::spawn_blocking(move || s.take_pending(&st, crate::util::now_ms())).await
        {
            Ok(Ok(Some(p))) => p,
            Ok(Ok(None)) => return Callback::UnknownState,
            Ok(Err(e)) => return Callback::Failed(format!("{e:#}")),
            Err(e) => return Callback::Failed(e.to_string()),
        };
    if let Some(e) = error {
        return Callback::Failed(format!("authorization was not granted ({})", short(e)));
    }
    let Some(code) = code.filter(|c| !c.is_empty()) else {
        return Callback::Failed("the callback carried no code".into());
    };
    let form = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code.to_owned()),
        ("redirect_uri", pending.redirect_uri.clone()),
        ("code_verifier", pending.verifier.clone()),
        ("resource", pending.client.resource.clone()),
    ];
    let t = match token_request(http, &pending.client, form).await {
        Ok(t) => t,
        Err(OAuthError::Refused(c)) | Err(OAuthError::Other(c)) => {
            tracing::warn!(profile = %pending.profile, server = %pending.name, error = %c, "mcp broker: code exchange failed");
            return Callback::Failed(format!("the token exchange failed ({c})"));
        }
    };
    let now = crate::util::now_ms();
    let g = Grant {
        profile: pending.profile.clone(),
        name: pending.name.clone(),
        url: pending.url,
        client: pending.client,
        access_token: t.access_token,
        refresh_token: t.refresh_token,
        expires_ms: t.expires_in.map_or(0, |s| now + s * 1000),
        status: Status::Ok,
        error: None,
        updated_ms: now,
    };
    let s = store.clone();
    match tokio::task::spawn_blocking(move || s.save(&g)).await {
        Ok(Ok(())) => {
            tracing::info!(profile = %pending.profile, server = %pending.name, "mcp broker: signed in");
            Callback::SignedIn {
                profile: pending.profile,
                name: pending.name,
            }
        }
        Ok(Err(e)) => Callback::Failed(format!("{e:#}")),
        Err(e) => Callback::Failed(e.to_string()),
    }
}

/// An error string from a remote, cut short and kept to printable ASCII (it is shown in a page).
fn short(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(80)
        .collect()
}

// --- Discovery --------------------------------------------------------------------------------

/// The protected-resource metadata's URL and the scope from a 401's `WWW-Authenticate`.
fn parse_www_authenticate(h: &str) -> (Option<String>, Option<String>) {
    let param = |key: &str| {
        let lower = h.to_ascii_lowercase();
        let at = lower.find(&format!("{key}="))? + key.len() + 1;
        let rest = &h[at..];
        if let Some(q) = rest.strip_prefix('"') {
            q.split('"').next().map(str::to_owned)
        } else {
            rest.split([',', ' ']).next().map(str::to_owned)
        }
    };
    (param("resource_metadata"), param("scope"))
}

/// `origin/.well-known/<what><path>` (the path dropped when it is `/`).
fn well_known(u: &reqwest::Url, what: &str, with_path: bool) -> String {
    let path = u.path().trim_end_matches('/');
    let origin = u.origin().ascii_serialization();
    if with_path && !path.is_empty() {
        format!("{origin}/.well-known/{what}{path}")
    } else {
        format!("{origin}/.well-known/{what}")
    }
}

async fn get_json(http: &reqwest::Client, url: &str) -> anyhow::Result<Option<Value>> {
    check_url(url)?;
    let r = http
        .get(url)
        .header("accept", "application/json")
        .timeout(OAUTH_TIMEOUT)
        .send()
        .await
        .map_err(|e| anyhow!("{}", transport(&e)))?;
    if !r.status().is_success() {
        return Ok(None);
    }
    let body = read_capped(r).await?;
    Ok(serde_json::from_slice(&body).ok())
}

async fn read_capped(r: reqwest::Response) -> anyhow::Result<Vec<u8>> {
    use futures_util::StreamExt;
    let mut out = Vec::new();
    let mut s = r.bytes_stream();
    while let Some(chunk) = s.next().await {
        let chunk = chunk.map_err(|e| anyhow!("{}", transport(&e)))?;
        if out.len() + chunk.len() > META_LIMIT {
            bail!("the answer is too big");
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// A transport error without the URL (it may carry a query).
fn transport(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_connect() {
        "could not connect".into()
    } else {
        "the connection failed".into()
    }
}

/// Find the authorization server of the MCP server at `url`.
pub async fn discover(
    http: &reqwest::Client,
    url: &str,
    scope: Option<String>,
) -> anyhow::Result<Discovered> {
    let u = check_url(url)?;
    // 1. An unauthenticated request: a 401 names the resource metadata.
    let probe = http
        .post(u.clone())
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(
            r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"pooltime","version":"0"}}}"#,
        )
        .timeout(OAUTH_TIMEOUT)
        .send()
        .await
        .map_err(|e| anyhow!("{url}: {}", transport(&e)))?;
    let (mut prm_url, mut www_scope) = (None, None);
    if probe.status() == reqwest::StatusCode::UNAUTHORIZED {
        if let Some(h) = probe
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
        {
            (prm_url, www_scope) = parse_www_authenticate(h);
        }
    }
    drop(probe);
    // 2. The resource metadata: from the header, else the well-known places.
    let mut candidates = Vec::new();
    if let Some(p) = prm_url {
        candidates.push(p);
    }
    candidates.push(well_known(&u, "oauth-protected-resource", true));
    candidates.push(well_known(&u, "oauth-protected-resource", false));
    candidates.dedup();
    let mut prm = None;
    for c in &candidates {
        if let Ok(Some(v)) = get_json(http, c).await {
            prm = Some(v);
            break;
        }
    }
    let issuer = prm
        .as_ref()
        .and_then(|p| p.get("authorization_servers"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(str::to_owned);
    let resource = prm
        .as_ref()
        .and_then(|p| p.get("resource"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| url.to_owned());
    let prm_scope = prm
        .as_ref()
        .and_then(|p| p.get("scopes_supported"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|s| !s.is_empty());
    let scope = scope.or(www_scope).or(prm_scope);
    // 3. The authorization server's metadata (no resource metadata: the MCP server's origin, as
    //    the first MCP authorization spec had it).
    let as_url = match &issuer {
        Some(i) => check_url(i).context("the authorization server's URL")?,
        None => {
            let mut o = u.clone();
            o.set_path("/");
            o.set_query(None);
            o
        }
    };
    let mut meta_urls = vec![
        well_known(&as_url, "oauth-authorization-server", true),
        well_known(&as_url, "openid-configuration", true),
    ];
    if !as_url.path().trim_end_matches('/').is_empty() {
        meta_urls.push(format!(
            "{}/.well-known/openid-configuration",
            as_url.as_str().trim_end_matches('/')
        ));
    }
    let mut meta = None;
    for m in &meta_urls {
        if let Ok(Some(v)) = get_json(http, m).await {
            meta = Some(v);
            break;
        }
    }
    let field = |k: &str| {
        meta.as_ref()
            .and_then(|m| m.get(k))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let origin = as_url.origin().ascii_serialization();
    let (authorization_endpoint, token_endpoint, registration_endpoint) = if meta.is_some() {
        (
            field("authorization_endpoint").context("no authorization_endpoint")?,
            field("token_endpoint").context("no token_endpoint")?,
            field("registration_endpoint"),
        )
    } else if issuer.is_none() {
        // The first spec's defaults, for servers that publish no metadata at all.
        (
            format!("{origin}/authorize"),
            format!("{origin}/token"),
            Some(format!("{origin}/register")),
        )
    } else {
        bail!("{url}: its authorization server publishes no metadata");
    };
    if let Some(methods) = meta
        .as_ref()
        .and_then(|m| m.get("code_challenge_methods_supported"))
        .and_then(Value::as_array)
    {
        anyhow::ensure!(
            methods.iter().any(|m| m == "S256"),
            "{url}: its authorization server doesn't support PKCE S256"
        );
    }
    for e in [&authorization_endpoint, &token_endpoint]
        .into_iter()
        .chain(registration_endpoint.as_ref())
    {
        check_url(e)?;
    }
    Ok(Discovered {
        authorization_endpoint,
        token_endpoint,
        registration_endpoint,
        resource,
        scope,
    })
}

/// Dynamic client registration (RFC 7591): a public client with this server's redirect.
async fn register(
    http: &reqwest::Client,
    endpoint: &str,
    redirect_uri: &str,
    found: &Discovered,
) -> anyhow::Result<Client> {
    let mut body = serde_json::json!({
        "client_name": CLIENT_NAME,
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    if let Some(s) = &found.scope {
        body["scope"] = Value::String(s.clone());
    }
    let r = http
        .post(endpoint)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .body(serde_json::to_vec(&body)?)
        .timeout(OAUTH_TIMEOUT)
        .send()
        .await
        .map_err(|e| anyhow!("client registration: {}", transport(&e)))?;
    let status = r.status();
    let v: Value = serde_json::from_slice(&read_capped(r).await?).unwrap_or(Value::Null);
    if !status.is_success() {
        let code = v.get("error").and_then(Value::as_str).unwrap_or("");
        bail!(
            "client registration refused (HTTP {status} {})",
            short(code)
        );
    }
    let client_id = v
        .get("client_id")
        .and_then(Value::as_str)
        .context("client registration: no client_id")?
        .to_owned();
    let client_secret = v
        .get("client_secret")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let auth_method = v
        .get("token_endpoint_auth_method")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if client_secret.is_some() {
                "client_secret_basic".into()
            } else {
                "none".into()
            }
        });
    Ok(Client {
        client_id,
        client_secret,
        auth_method,
        token_endpoint: found.token_endpoint.clone(),
        resource: found.resource.clone(),
        scope: found.scope.clone(),
    })
}

// --- Tokens -----------------------------------------------------------------------------------

struct TokenAnswer {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

enum OAuthError {
    /// The grant was refused (`invalid_grant` and its kin): the sign-in is gone.
    Refused(String),
    /// Anything that may pass: the network, a 5xx, a malformed answer.
    Other(String),
}

/// One `application/x-www-form-urlencoded` value.
fn form_value(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                o.push(b as char)
            }
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

/// `application/x-www-form-urlencoded`.
fn form_encode(pairs: &[(&str, String)]) -> String {
    let enc = form_value;
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

async fn token_request(
    http: &reqwest::Client,
    client: &Client,
    mut form: Vec<(&'static str, String)>,
) -> Result<TokenAnswer, OAuthError> {
    use base64::Engine;
    let mut req = http
        .post(&client.token_endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .timeout(OAUTH_TIMEOUT);
    match (&client.client_secret, client.auth_method.as_str()) {
        (Some(secret), "client_secret_basic") => {
            // RFC 6749 §2.3.1: both form-encoded first.
            let pair = format!("{}:{}", form_value(&client.client_id), form_value(secret));
            req = req.header(
                "authorization",
                format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(pair)
                ),
            );
        }
        (Some(secret), _) => {
            form.push(("client_id", client.client_id.clone()));
            form.push(("client_secret", secret.clone()));
        }
        (None, _) => form.push(("client_id", client.client_id.clone())),
    }
    let r = req
        .body(form_encode(&form))
        .send()
        .await
        .map_err(|e| OAuthError::Other(transport(&e)))?;
    let status = r.status();
    let body = read_capped(r)
        .await
        .map_err(|e| OAuthError::Other(format!("{e:#}")))?;
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !status.is_success() {
        let code = short(v.get("error").and_then(Value::as_str).unwrap_or(""));
        return Err(
            if status.is_client_error()
                && matches!(
                    code.as_str(),
                    "invalid_grant" | "invalid_client" | "unauthorized_client"
                )
            {
                OAuthError::Refused(code)
            } else {
                OAuthError::Other(format!("HTTP {} {code}", status.as_u16()))
            },
        );
    }
    let access_token = v
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| OAuthError::Other("no access_token in the answer".into()))?
        .to_owned();
    Ok(TokenAnswer {
        access_token,
        refresh_token: v
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(str::to_owned),
        expires_in: v.get("expires_in").and_then(|x| {
            x.as_u64()
                .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
        }),
    })
}

#[cfg(test)]
mod tests;
