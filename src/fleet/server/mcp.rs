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
//! A server with no dynamic registration whose Claude Code plugin ships a public client id
//! (Slack's: `oauth.clientId` and `callbackPort` in its `.mcp.json`) is signed in the way Claude
//! Code signs that plugin in: that client id, no secret, PKCE, and the localhost redirect it is
//! registered with ([`local_redirect_uri`]). The browser then comes back to the machine it runs
//! on, whose agent relays the code (`POST /fleet/v1/mcp-broker/finish`, or
//! `pbpaste | pooltime server mcp finish` with the address the browser ended on copied).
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
    /// The repo the sign-in is bound to ([`valid_repo_key`]), `""` for one every repo uses
    /// (machines write it at user scope; a repo-bound one goes into that repo's local scope).
    pub repo: String,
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
            .field("repo", &self.repo)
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
    repo: String,
    url: String,
    verifier: String,
    redirect_uri: String,
    client: Client,
    expires_ms: u64,
    /// The name's URL when the sign-in started (`None`: not brokered then). The callback
    /// completes only if it is still that, so a sign-in started before an admin pointed the name
    /// elsewhere (or signed it out) can't undo that.
    replaces_url: Option<String>,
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
                 repo TEXT NOT NULL DEFAULT '',
                 PRIMARY KEY (profile, name, repo)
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
                 expires_ms INTEGER NOT NULL,
                 repo TEXT NOT NULL DEFAULT '',
                 replaces_url TEXT
             );
             CREATE TABLE IF NOT EXISTS mcp_adopted (
                 profile TEXT NOT NULL,
                 name TEXT NOT NULL,
                 repo TEXT NOT NULL,
                 token_hash TEXT NOT NULL,
                 client_id TEXT NOT NULL,
                 machine TEXT NOT NULL,
                 at_ms INTEGER NOT NULL,
                 PRIMARY KEY (profile, name, repo)
             );
             CREATE TABLE IF NOT EXISTS mcp_adopters (
                 machine TEXT NOT NULL,
                 profile TEXT NOT NULL,
                 since_ms INTEGER NOT NULL,
                 PRIMARY KEY (machine, profile)
             );
             CREATE TABLE IF NOT EXISTS mcp_adopting (
                 profile TEXT NOT NULL,
                 name TEXT NOT NULL,
                 repo TEXT NOT NULL,
                 had INTEGER NOT NULL,
                 url TEXT,
                 client_id TEXT,
                 client_secret TEXT,
                 auth_method TEXT,
                 token_endpoint TEXT,
                 resource TEXT,
                 scope TEXT,
                 access_token TEXT,
                 refresh_token TEXT,
                 expires_ms INTEGER,
                 status TEXT,
                 error TEXT,
                 updated_ms INTEGER,
                 PRIMARY KEY (profile, name, repo)
             );",
        )?;
        migrate(&conn)?;
        Ok(McpStore {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Machine `old` is `new` now: what it handed over, and may.
    pub fn rename_machine(&self, old: &str, new: &str) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        super::rename::rename_rows(&tx, old, new)?;
        tx.commit()?;
        Ok(())
    }

    fn put_pending(&self, state: &str, p: &Pending, now_ms: u64) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM mcp_logins WHERE expires_ms < ?1",
            params![now_ms as i64],
        )?;
        conn.execute(
            "INSERT INTO mcp_logins (state_hash, profile, name, url, verifier, redirect_uri,
                 client_id, client_secret, auth_method, token_endpoint, resource, scope, expires_ms,
                 repo, replaces_url)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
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
                p.repo,
                p.replaces_url,
            ],
        )?;
        Ok(())
    }

    /// The sign-in `state` names, taken out (one-shot): `None` for a state never issued, already
    /// used or expired.
    fn take_pending(&self, state: &str, now_ms: u64) -> anyhow::Result<Option<Pending>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let hash = crate::fleet::sync::sha256_hex(state.as_bytes());
        let p = tx
            .query_row(
                "SELECT profile, name, url, verifier, redirect_uri, client_id, client_secret,
                        auth_method, token_endpoint, resource, scope, expires_ms, repo,
                        replaces_url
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
                        repo: r.get(12)?,
                        replaces_url: r.get(13)?,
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
        save_on(&self.conn(), g)
    }

    /// Note an adoption about to replace the sign-in `pending` names (the row there now, or
    /// that there was none, kept aside), then write `pending` (marked [`BEING_ADOPTED`]): what
    /// was there is put back ([`McpStore::restore_adopting`]) if the adoption fails or never
    /// finishes (a restart in between). One transaction.
    fn begin_adopting(&self, pending: &Grant) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let k = params![pending.profile, pending.name, pending.repo];
        tx.execute(
            "DELETE FROM mcp_adopting WHERE profile = ?1 AND name = ?2 AND repo = ?3",
            k,
        )?;
        let kept = tx.execute(
            &format!(
                "INSERT INTO mcp_adopting (profile, name, repo, had, {ADOPTING_COLUMNS})
                 SELECT profile, name, repo, 1, {ADOPTING_COLUMNS} FROM mcp_grants
                 WHERE profile = ?1 AND name = ?2 AND repo = ?3"
            ),
            k,
        )?;
        if kept == 0 {
            tx.execute(
                "INSERT INTO mcp_adopting (profile, name, repo, had) VALUES (?1, ?2, ?3, 0)",
                k,
            )?;
        }
        save_on(&tx, pending)?;
        tx.commit()?;
        Ok(())
    }

    /// The adoption [`McpStore::begin_adopting`] began is proved: store its tokens (`g`), note
    /// that they came from `machine`'s refresh token (only its hash is kept, so the same
    /// hand-over sent again, its answer lost, is known as done) and forget what was kept aside.
    /// One transaction: a server holding the new tokens without the note would tell the machine
    /// to go on with its used-up copy, and a provider that catches the reuse revokes both.
    /// `false`, and nothing stored, when the name was signed out meanwhile.
    fn finish_adopting(&self, g: &Grant, token_hash: &str, machine: &str) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let k = params![g.profile, g.name, g.repo];
        let there = tx
            .query_row(
                "SELECT 1 FROM mcp_grants WHERE profile = ?1 AND name = ?2 AND repo = ?3",
                k,
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !there {
            return Ok(false);
        }
        save_on(&tx, g)?;
        tx.execute(
            "INSERT OR REPLACE INTO mcp_adopted (profile, name, repo, token_hash, client_id,
                 machine, at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                g.profile,
                g.name,
                g.repo,
                token_hash,
                g.client.client_id,
                machine,
                crate::util::now_ms() as i64
            ],
        )?;
        tx.execute(
            "DELETE FROM mcp_adopting WHERE profile = ?1 AND name = ?2 AND repo = ?3",
            k,
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Put back what an adoption of `k` replaced, while its row is still the one marked
    /// [`BEING_ADOPTED`] (a sign-out or a sign-in since stays as it is): the previous row, or
    /// none. Whether anything was put back. With nothing kept aside it only reads, so it needs no
    /// turn to write.
    fn restore_adopting(&self, k: &Key) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let kept = conn
            .query_row(
                "SELECT 1 FROM mcp_adopting WHERE profile = ?1 AND name = ?2 AND repo = ?3",
                params![k.0, k.1, k.2],
                |_| Ok(()),
            )
            .optional()?;
        if kept.is_none() {
            return Ok(false);
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let kp = params![k.0, k.1, k.2];
        let had: Option<bool> = tx
            .query_row(
                "SELECT had FROM mcp_adopting WHERE profile = ?1 AND name = ?2 AND repo = ?3",
                kp,
                |r| r.get(0),
            )
            .optional()?;
        let pending = tx
            .query_row(
                "SELECT 1 FROM mcp_grants WHERE profile = ?1 AND name = ?2 AND repo = ?3
                   AND status = ?4 AND error = ?5",
                params![k.0, k.1, k.2, Status::NeedsLogin.as_str(), BEING_ADOPTED],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let mut put_back = false;
        if pending {
            match had {
                Some(true) => {
                    tx.execute(
                        &format!(
                            "INSERT OR REPLACE INTO mcp_grants (profile, name, repo, {ADOPTING_COLUMNS})
                             SELECT profile, name, repo, {ADOPTING_COLUMNS} FROM mcp_adopting
                             WHERE profile = ?1 AND name = ?2 AND repo = ?3"
                        ),
                        kp,
                    )?;
                    put_back = true;
                }
                Some(false) => {
                    tx.execute(
                        "DELETE FROM mcp_grants WHERE profile = ?1 AND name = ?2 AND repo = ?3",
                        kp,
                    )?;
                    put_back = true;
                }
                None => {}
            }
        }
        tx.execute(
            "DELETE FROM mcp_adopting WHERE profile = ?1 AND name = ?2 AND repo = ?3",
            kp,
        )?;
        tx.commit()?;
        Ok(put_back)
    }

    /// The adoptions a stopped server left unfinished.
    fn unfinished_adoptions(&self) -> anyhow::Result<Vec<Key>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT profile, name, repo FROM mcp_adopting")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

/// A grant's columns but its key, as `mcp_adopting` keeps them aside.
const ADOPTING_COLUMNS: &str = "url, client_id, client_secret, auth_method, token_endpoint, \
     resource, scope, access_token, refresh_token, expires_ms, status, error, updated_ms";

/// The error of a row written for an adoption whose refresh hasn't been stored yet.
const BEING_ADOPTED: &str = "being adopted";

fn save_on(conn: &Connection, g: &Grant) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO mcp_grants (profile, name, url, client_id, client_secret, auth_method,
                 token_endpoint, resource, scope, access_token, refresh_token, expires_ms, status,
                 error, updated_ms, repo)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT (profile, name, repo) DO UPDATE SET url = excluded.url,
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
            g.repo,
        ],
    )?;
    Ok(())
}

impl McpStore {
    /// Write refreshed tokens over an existing grant only (a sign-out meanwhile stays one).
    /// Whether there was a grant to write over.
    pub fn update_tokens(&self, g: &Grant) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "UPDATE mcp_grants SET access_token = ?3, refresh_token = ?4, expires_ms = ?5,
                 status = ?6, error = ?7, updated_ms = ?8
             WHERE profile = ?1 AND name = ?2 AND client_id = ?9 AND repo = ?10",
            params![
                g.profile,
                g.name,
                g.access_token,
                g.refresh_token,
                g.expires_ms as i64,
                g.status.as_str(),
                g.error,
                g.updated_ms as i64,
                g.client.client_id,
                g.repo,
            ],
        )? > 0)
    }

    /// The sign-in every repo uses (`repo` `""`).
    pub fn grant(&self, profile: &str, name: &str) -> anyhow::Result<Option<Grant>> {
        self.grant_at(profile, name, "")
    }

    /// The sign-in of `profile`/`name` bound to `repo` (`""`: every repo's).
    pub fn grant_at(&self, profile: &str, name: &str, repo: &str) -> anyhow::Result<Option<Grant>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT profile, name, url, client_id, client_secret, auth_method, token_endpoint,
                        resource, scope, access_token, refresh_token, expires_ms, status, error,
                        updated_ms, repo
                 FROM mcp_grants WHERE profile = ?1 AND name = ?2 AND repo = ?3",
                params![profile, name, repo],
                |r| {
                    Ok(Grant {
                        profile: r.get(0)?,
                        name: r.get(1)?,
                        repo: r.get(15)?,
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

    /// Every brokered server (of `profile`, or all), without tokens; repo-bound ones only with
    /// `repos` (an older agent would take them for every repo's).
    pub fn list(&self, profile: Option<&str>, repos: bool) -> anyhow::Result<Vec<McpBrokered>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT g.profile, g.name, g.url, g.status, g.expires_ms, g.updated_ms, g.error, g.repo,
                    a.machine
             FROM mcp_grants g LEFT JOIN mcp_adopted a
               ON a.profile = g.profile AND a.name = g.name AND a.repo = g.repo
                  AND a.client_id = g.client_id
             WHERE (?1 IS NULL OR g.profile = ?1) AND (?2 OR g.repo = '')
             ORDER BY g.profile, g.name, g.repo",
        )?;
        let rows = stmt
            .query_map(params![profile, repos], |r| {
                let repo: String = r.get(7)?;
                Ok(McpBrokered {
                    profile: r.get(0)?,
                    name: r.get(1)?,
                    url: r.get(2)?,
                    status: r.get(3)?,
                    expires_ms: r.get::<_, i64>(4)? as u64,
                    updated_ms: r.get::<_, i64>(5)? as u64,
                    error: r.get(6)?,
                    repo: (!repo.is_empty()).then_some(repo),
                    adopted_from: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Forget the sign-in every repo uses (and any pending one). Whether there was one.
    pub fn remove(&self, profile: &str, name: &str) -> anyhow::Result<bool> {
        self.remove_at(profile, name, "")
    }

    /// Forget `profile`/`name`'s sign-in bound to `repo` (and any pending one). One
    /// transaction: a stop halfway leaves it signed in, with what is known of it.
    pub fn remove_at(&self, profile: &str, name: &str, repo: &str) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM mcp_logins WHERE profile = ?1 AND name = ?2 AND repo = ?3",
            params![profile, name, repo],
        )?;
        tx.execute(
            "DELETE FROM mcp_adopted WHERE profile = ?1 AND name = ?2 AND repo = ?3",
            params![profile, name, repo],
        )?;
        tx.execute(
            "DELETE FROM mcp_adopting WHERE profile = ?1 AND name = ?2 AND repo = ?3",
            params![profile, name, repo],
        )?;
        let gone = tx.execute(
            "DELETE FROM mcp_grants WHERE profile = ?1 AND name = ?2 AND repo = ?3",
            params![profile, name, repo],
        )? > 0;
        tx.commit()?;
        Ok(gone)
    }

    /// Let `machine` hand new names' sign-ins of `profile` to the broker
    /// (`pooltime server mcp allow-adopt`), or (`on` false) no longer; `profile` `None` with `on`
    /// false: for no profile (a revoked machine).
    pub fn allow_adopter(
        &self,
        machine: &str,
        profile: Option<&str>,
        on: bool,
    ) -> anyhow::Result<()> {
        let conn = self.conn();
        match (on, profile) {
            (true, Some(p)) => {
                conn.execute(
                    "INSERT OR IGNORE INTO mcp_adopters (machine, profile, since_ms) VALUES (?1, ?2, ?3)",
                    params![machine, p, crate::util::now_ms() as i64],
                )?;
            }
            (true, None) => anyhow::bail!("allowing adoption needs a profile"),
            (false, p) => {
                conn.execute(
                    "DELETE FROM mcp_adopters WHERE machine = ?1 AND (?2 IS NULL OR profile = ?2)",
                    params![machine, p],
                )?;
            }
        }
        Ok(())
    }

    /// Whether `machine` may hand the broker a name of `profile` it doesn't broker yet.
    pub fn may_adopt(&self, machine: &str, profile: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM mcp_adopters WHERE machine = ?1 AND profile = ?2",
                params![machine, profile],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The machines that may, with the profile: `(machine, profile)`.
    pub fn adopters(&self) -> anyhow::Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT machine, profile FROM mcp_adopters ORDER BY machine, profile")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The hash of the refresh token the grant `k` names was adopted from, while the grant is
    /// still that adoption's (same client).
    fn adopted_hash(&self, k: &Key) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT a.token_hash FROM mcp_adopted a JOIN mcp_grants g
                   ON a.profile = g.profile AND a.name = g.name AND a.repo = g.repo
                      AND a.client_id = g.client_id
                 WHERE a.profile = ?1 AND a.name = ?2 AND a.repo = ?3",
                params![k.0, k.1, k.2],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn mark(&self, k: &Key, status: Status, error: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE mcp_grants SET status = ?4, error = ?5
             WHERE profile = ?1 AND name = ?2 AND repo = ?3",
            params![k.0, k.1, k.2, status.as_str(), error],
        )?;
        Ok(())
    }
}

/// Bring a `mcp.db` from before repo-bound sign-ins up to date: `repo` on both tables, and in
/// the grants' key. One transaction, checked again inside it (the CLI and the server may open
/// the file at once).
fn migrate(conn: &Connection) -> anyhow::Result<()> {
    let has = |table: &str, column: &str| -> anyhow::Result<bool> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let names = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(names.iter().any(|n| n == column))
    };
    let current = || -> anyhow::Result<bool> {
        Ok(has("mcp_grants", "repo")?
            && has("mcp_logins", "repo")?
            && has("mcp_logins", "replaces_url")?)
    };
    if current()? {
        return Ok(());
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let run = || -> anyhow::Result<()> {
        if !has("mcp_logins", "repo")? {
            conn.execute_batch("ALTER TABLE mcp_logins ADD COLUMN repo TEXT NOT NULL DEFAULT ''")?;
        }
        // Pending sign-ins from before have none, so they complete only for a name that isn't
        // brokered (else: sign in again).
        if !has("mcp_logins", "replaces_url")? {
            conn.execute_batch("ALTER TABLE mcp_logins ADD COLUMN replaces_url TEXT")?;
        }
        if !has("mcp_grants", "repo")? {
            conn.execute_batch(
                "CREATE TABLE mcp_grants_new (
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
                     repo TEXT NOT NULL DEFAULT '',
                     PRIMARY KEY (profile, name, repo)
                 );
                 INSERT INTO mcp_grants_new (profile, name, url, client_id, client_secret,
                     auth_method, token_endpoint, resource, scope, access_token, refresh_token,
                     expires_ms, status, error, updated_ms, repo)
                 SELECT profile, name, url, client_id, client_secret, auth_method,
                     token_endpoint, resource, scope, access_token, refresh_token, expires_ms,
                     status, error, updated_ms, '' FROM mcp_grants;
                 DROP TABLE mcp_grants;
                 ALTER TABLE mcp_grants_new RENAME TO mcp_grants;",
            )?;
            // A restart's overlap: the old process, still running, saves with its own key and
            // now fails until it exits (its sign-ins and refreshes in that window are lost).
            tracing::warn!(
                "mcp.db upgraded for per-repo sign-ins: a pooltime from before that is still running (a restart's overlap) can't save MCP sign-ins or refreshed tokens into it until it exits; sign in again if one fails meanwhile"
            );
        }
        Ok(())
    };
    match run() {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// A repo a sign-in is bound to, as config sync names it on every machine
/// ([`crate::fleet::agent::sync::repo_key`]): `git__<host>__<owner>__<repo>` or `path__<rel>`,
/// letters, digits, `-`, `.`, `_` and `%XX` escapes only.
pub fn valid_repo_key(key: &str) -> bool {
    let body = key
        .strip_prefix("git__")
        .or_else(|| key.strip_prefix("path__"));
    body.is_some_and(|b| !b.is_empty())
        && key.len() <= 200
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '%'))
}

/// The repo key for what an owner types after `--repo`: a key as it is
/// (`git__github.com__acme__app`), or a git remote (`github.com/acme/app`,
/// `git@github.com:acme/app.git`, `https://github.com/acme/app`) as config sync keys it.
pub fn repo_key_arg(s: &str) -> anyhow::Result<String> {
    let s = s.trim();
    if valid_repo_key(s) {
        return Ok(s.to_owned());
    }
    let remote = if s.contains("://") || s.contains('@') {
        s.to_owned()
    } else {
        format!("https://{s}")
    };
    let id = crate::fleet::agent::sync::normalize_remote(&remote).ok_or_else(|| {
        anyhow!("{s:?} is not a repo: give its git remote (github.com/OWNER/REPO) or its config sync key (git__github.com__owner__repo)")
    })?;
    let part = |p: &str| {
        let mut out = String::new();
        for b in p.bytes() {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'.' {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    };
    let key = format!(
        "git__{}",
        id.split('/').map(part).collect::<Vec<_>>().join("__")
    );
    anyhow::ensure!(valid_repo_key(&key), "{s:?}: the repo key is too long");
    Ok(key)
}

/// `repo` as one URL path segment (`%` written `%25`: the router decodes it once).
pub fn repo_segment(repo: &str) -> String {
    repo.replace('%', "%25")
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

/// An upstream URL the broker talks to: https, or http on loopback (a local server, tests); no
/// user info, no fragment, no `*` (deny patterns in Claude Code treat it as a wildcard).
pub fn check_url(url: &str) -> anyhow::Result<reqwest::Url> {
    let u = reqwest::Url::parse(url).map_err(|e| anyhow!("not a URL ({e})"))?;
    if u.host_str().is_none() {
        bail!("the URL has no host");
    }
    match u.scheme() {
        "https" => {}
        "http" if is_loopback_url(&u) => {}
        _ => bail!("the URL must be https:// (or http:// on this machine)"),
    }
    if !u.username().is_empty() || u.password().is_some() {
        bail!("the URL must not carry a user name or password");
    }
    if u.fragment().is_some() || url.contains('*') {
        bail!("the URL must not carry a fragment or a '*'");
    }
    Ok(u)
}

/// Whether `u` names this machine (`localhost` or a loopback address).
pub fn is_loopback_url(u: &reqwest::Url) -> bool {
    let host = u.host_str().unwrap_or("");
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// `url` in the one spelling machines compare and deny: scheme and host lower-case, no default
/// port, no query or fragment, no trailing slash. `None` for a URL [`check_url`] refuses.
pub fn normalize_url(url: &str) -> Option<String> {
    let mut u = check_url(url).ok()?;
    u.set_query(None);
    u.set_fragment(None);
    // `Url` already lower-cases the scheme and host and drops a default port.
    Some(u.as_str().trim_end_matches('/').to_owned())
}

/// Whether `a` and `b` name the same MCP server: the whole URL (query included) compared,
/// scheme and host case, a default port and a trailing slash on the path aside.
pub fn same_url(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        let mut u = check_url(s).ok()?;
        let path = u.path().trim_end_matches('/').to_owned();
        u.set_path(&path);
        Some(u.to_string())
    };
    norm(a).is_some() && norm(a) == norm(b)
}

/// Whether the broker may connect to `ip`: never a private, link-local, shared (CGNAT),
/// unspecified, multicast or broadcast address; a loopback one only when `loopback`.
pub fn allowed_ip(ip: std::net::IpAddr, loopback: bool) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_loopback() {
                return loopback;
            }
            !(v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || o[0] == 0
                || o[0] >= 240
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || (o[0] == 198 && (18..20).contains(&o[1])))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return allowed_ip(IpAddr::V4(v4), loopback);
            }
            if v6.is_loopback() {
                return loopback;
            }
            let segs = v6.segments();
            let seg = segs[0];
            !(v6.is_unspecified()
                || v6.is_multicast()
                || (seg & 0xfe00) == 0xfc00
                || (seg & 0xffc0) == 0xfe80
                || (seg & 0xffc0) == 0xfec0
                // 6to4 and NAT64 embed an IPv4 address that may be a private one.
                || seg == 0x2002
                || segs[..6] == [0x64, 0xff9b, 0, 0, 0, 0]
                || segs[..3] == [0x64, 0xff9b, 1])
        }
    }
}

/// Resolves names to the addresses [`allowed_ip`] lets through only, so a host name can't
/// point the broker at the server's own network (checked at connect time, not just once).
struct Guarded {
    loopback: bool,
}

impl reqwest::dns::Resolve for Guarded {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let loopback = self.loopback;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| allowed_ip(a.ip(), loopback))
                .collect();
            if addrs.is_empty() {
                return Err("refused: the name resolves only to local or private addresses".into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// An HTTP client for upstreams with its address policy. No redirects (a token must not follow
/// one), no total timeout (an SSE stream lasts), a connect timeout.
#[derive(Clone)]
pub struct Net {
    client: reqwest::Client,
    loopback: bool,
}

impl Net {
    fn new(loopback: bool) -> anyhow::Result<Net> {
        Ok(Net {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                // A proxy from the environment would resolve names itself, past the resolver.
                .no_proxy()
                .connect_timeout(Duration::from_secs(10))
                .pool_idle_timeout(Duration::from_secs(90))
                .dns_resolver(Arc::new(Guarded { loopback }))
                .build()
                .context("build the MCP broker's HTTP client")?,
            loopback,
        })
    }

    /// The client for `url`, after [`check_url`] and the address policy for a literal IP (names
    /// are checked by the resolver).
    pub fn to(&self, url: &str) -> anyhow::Result<(&reqwest::Client, reqwest::Url)> {
        let u = check_url(url)?;
        let host = u.host_str().unwrap_or("");
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let ok = match bare.parse::<std::net::IpAddr>() {
            Ok(ip) => allowed_ip(ip, self.loopback),
            Err(_) => self.loopback || !host.eq_ignore_ascii_case("localhost"),
        };
        anyhow::ensure!(
            ok,
            "{host}: the broker only reaches public servers (and this machine only for a server on it)"
        );
        Ok((&self.client, u))
    }

    /// Fail early, with a clear reason, when `u`'s host resolves to no address the policy allows.
    async fn preflight(&self, u: &reqwest::Url) -> anyhow::Result<()> {
        let host = u.host_str().unwrap_or("").to_owned();
        let bare = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        if bare.parse::<std::net::IpAddr>().is_ok() {
            return Ok(());
        }
        let port = u.port_or_known_default().unwrap_or(443);
        let addrs: Vec<_> = tokio::net::lookup_host((bare.as_str(), port))
            .await
            .map_err(|_| anyhow!("{host}: the name doesn't resolve"))?
            .collect();
        anyhow::ensure!(
            addrs.iter().any(|a| allowed_ip(a.ip(), self.loopback)),
            "{host} resolves only to local or private addresses: the broker only reaches public servers"
        );
        Ok(())
    }
}

/// One server's refresh lock.
type RefreshLock = Arc<tokio::sync::Mutex<()>>;
/// A sign-in's key: profile, name and repo (`""`: every repo's).
pub type Key = (String, String, String);

fn key(profile: &str, name: &str, repo: &str) -> Key {
    (profile.to_owned(), name.to_owned(), repo.to_owned())
}

/// The broker as the running server holds it: the store, one lock per server for refreshes and
/// sign-ins (plus a file lock across processes: a seamless restart briefly runs two), the HTTP
/// clients for the upstreams, and how long each server's refreshes back off after a failure.
#[derive(Clone)]
pub struct Broker {
    pub store: McpStore,
    locks: Arc<Mutex<HashMap<Key, RefreshLock>>>,
    backoff: Arc<Mutex<HashMap<Key, (std::time::Instant, Duration)>>>,
    public: Net,
    local: Net,
    lock_dir: PathBuf,
    /// Tests only: machines may adopt a server on loopback (the fake upstreams are there).
    #[cfg(test)]
    pub(crate) loopback_for_machines: Arc<std::sync::atomic::AtomicBool>,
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

/// After a refresh failed for a reason that may pass, the next try waits this long, doubling
/// up to [`BACKOFF_MAX`], so queued requests fail fast instead of each waiting on a dead server.
const BACKOFF_START: Duration = Duration::from_secs(5);
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// A rotated refresh token is the only copy: its save is tried this many times.
const SAVE_TRIES: u32 = 5;

/// Both locks of one server, held together.
pub struct Held {
    _task: tokio::sync::OwnedMutexGuard<()>,
    _file: crate::fsutil::FileLock,
}

fn usable(g: &Grant, refused: Option<&str>, now: u64) -> bool {
    g.status != Status::NeedsLogin && refused != Some(g.access_token.as_str()) && fresh(g, now)
}

impl Broker {
    /// [`McpStore::rename_machine`].
    pub fn rename_machine(&self, old: &str, new: &str) -> anyhow::Result<()> {
        self.store.rename_machine(old, new)
    }

    pub fn open(fleet_dir: &Path) -> anyhow::Result<Broker> {
        let b = Broker {
            store: McpStore::open(fleet_dir)?,
            locks: Arc::default(),
            backoff: Arc::default(),
            public: Net::new(false)?,
            local: Net::new(true)?,
            lock_dir: fleet_dir.join(LOCKS_DIR),
            #[cfg(test)]
            loopback_for_machines: Arc::default(),
        };
        b.finish_adoptions();
        Ok(b)
    }

    /// Put back what adoptions a stopped server left unfinished had replaced (an adoption's row
    /// holds the machine's refresh token, unproved, until its refresh is stored). One that
    /// another process (a seamless restart's) holds the lock of is its own: left to it.
    fn finish_adoptions(&self) {
        let keys = match self.store.unfinished_adoptions() {
            Ok(k) => k,
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "mcp broker: unfinished adoptions couldn't be read");
                return;
            }
        };
        for k in keys {
            let held = crate::fsutil::create_private_dir(&self.lock_dir)
                .and_then(|_| crate::fsutil::FileLock::try_acquire(&self.lock_path(&k)));
            let Ok(Some(_held)) = held else {
                continue;
            };
            if let Err(e) = undo_unfinished(&self.store, &k) {
                tracing::error!(profile = %k.0, server = %k.1, error = %format!("{e:#}"), "mcp broker: an unfinished adoption couldn't be undone");
            }
        }
    }

    /// The file lock of the sign-in `k` names.
    fn lock_path(&self, k: &Key) -> PathBuf {
        let (profile, name, repo) = k;
        // The same file as before repo-bound sign-ins for one every repo uses, so a seamless
        // restart's old and new processes share it.
        let id = if repo.is_empty() {
            format!("{profile}\n{name}")
        } else {
            format!("{profile}\n{name}\n{repo}")
        };
        self.lock_dir.join(format!(
            "{}.lock",
            crate::fleet::sync::sha256_hex(id.as_bytes())
        ))
    }

    /// Whether a machine (not an admin) may adopt a server on loopback or a private address:
    /// never, but in tests.
    pub fn machines_reach_private(&self) -> bool {
        #[cfg(test)]
        {
            self.loopback_for_machines
                .load(std::sync::atomic::Ordering::SeqCst)
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    /// The client for everything a server at `mcp_url` needs: loopback is allowed only when the
    /// MCP server itself is on this machine.
    pub fn net_for(&self, mcp_url: &str) -> &Net {
        match reqwest::Url::parse(mcp_url) {
            Ok(u) if is_loopback_url(&u) => &self.local,
            _ => &self.public,
        }
    }

    /// Take `profile`/`name`'s lock in this process, then its file lock.
    pub async fn hold(&self, profile: &str, name: &str) -> anyhow::Result<Held> {
        self.hold_at(&key(profile, name, "")).await
    }

    /// Take the lock of the sign-in `k` names in this process, then its file lock.
    pub async fn hold_at(&self, k: &Key) -> anyhow::Result<Held> {
        let lock = self
            .locks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(k.clone())
            .or_default()
            .clone();
        let task = lock.lock_owned().await;
        let path = self.lock_path(k);
        let dir = self.lock_dir.clone();
        let file = tokio::task::spawn_blocking(move || {
            crate::fsutil::create_private_dir(&dir)?;
            crate::fsutil::FileLock::acquire(&path)
        })
        .await??;
        Ok(Held {
            _task: task,
            _file: file,
        })
    }

    async fn read(&self, k: &Key) -> Result<Grant, TokenError> {
        let (store, k) = (self.store.clone(), k.clone());
        match tokio::task::spawn_blocking(move || store.grant_at(&k.0, &k.1, &k.2)).await {
            Ok(Ok(Some(g))) => Ok(g),
            Ok(Ok(None)) => Err(TokenError::Unknown),
            Ok(Err(e)) => Err(TokenError::Failed(format!("{e:#}"))),
            Err(e) => Err(TokenError::Failed(e.to_string())),
        }
    }

    /// When refreshes of this server may be tried again, if they are backing off.
    fn backing_off(&self, k: &Key) -> Option<std::time::Instant> {
        let b = self.backoff.lock().unwrap_or_else(|p| p.into_inner());
        b.get(k)
            .map(|(until, _)| *until)
            .filter(|u| *u > std::time::Instant::now())
    }

    fn set_backoff(&self, k: &Key, failed: bool) {
        let mut b = self.backoff.lock().unwrap_or_else(|p| p.into_inner());
        let k = k.clone();
        if failed {
            let wait = b
                .get(&k)
                .map_or(BACKOFF_START, |(_, w)| (*w * 2).min(BACKOFF_MAX));
            b.insert(k, (std::time::Instant::now() + wait, wait));
        } else {
            b.remove(&k);
        }
    }

    /// The access token for `profile`/`name`, refreshed first when it expires soon or when
    /// `refused` (the token the upstream just turned down) is still the current one. Concurrent
    /// callers share one refresh. The refresh runs in a task of its own that finishes (and
    /// stores the rotated refresh token) even if the caller goes away.
    pub async fn access_token(
        &self,
        profile: &str,
        name: &str,
        refused: Option<&str>,
    ) -> Result<String, TokenError> {
        self.access_token_at(&key(profile, name, ""), refused).await
    }

    /// [`Broker::access_token`] for the sign-in `k` names (a repo-bound one too).
    pub async fn access_token_at(
        &self,
        k: &Key,
        refused: Option<&str>,
    ) -> Result<String, TokenError> {
        let g = self.read(k).await?;
        let now = crate::util::now_ms();
        if usable(&g, refused, now) {
            return Ok(g.access_token);
        }
        if g.status == Status::NeedsLogin {
            return Err(TokenError::NeedsLogin);
        }
        if let Some(until) = self.backing_off(k) {
            // Still valid (only due early) and not refused: use it while the server is down.
            if refused != Some(g.access_token.as_str()) && (g.expires_ms == 0 || g.expires_ms > now)
            {
                return Ok(g.access_token);
            }
            let secs = until
                .saturating_duration_since(std::time::Instant::now())
                .as_secs()
                + 1;
            return Err(TokenError::Failed(format!(
                "its authorization server failed lately; trying again in {secs} s"
            )));
        }
        let this = self.clone();
        let (k, r) = (k.clone(), refused.map(str::to_owned));
        tokio::spawn(async move { this.refresh_locked(&k, r.as_deref()).await })
            .await
            .unwrap_or_else(|e| Err(TokenError::Failed(e.to_string())))
    }

    async fn refresh_locked(&self, k: &Key, refused: Option<&str>) -> Result<String, TokenError> {
        let _held = self
            .hold_at(k)
            .await
            .map_err(|e| TokenError::Failed(format!("refresh lock: {e}")))?;
        // Someone else may have refreshed, or signed in again, while this waited.
        let g = self.read(k).await?;
        if usable(&g, refused, crate::util::now_ms()) {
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
        match token_request(self.net_for(&g.url), &g.client, form).await {
            Ok(t) => {
                self.set_backoff(&grant_key(&g), false);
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
                self.store_refreshed(&next).await;
                tracing::info!(profile = %g.profile, server = %g.name, "mcp broker: token refreshed");
                Ok(t.access_token)
            }
            Err(OAuthError::Refused(code)) => {
                tracing::warn!(profile = %g.profile, server = %g.name, error = %code, "mcp broker: refresh refused; sign in again");
                self.mark(&g, Status::NeedsLogin, &code).await;
                Err(TokenError::NeedsLogin)
            }
            Err(OAuthError::Other(why)) | Err(OAuthError::Unanswered(why)) => {
                tracing::warn!(profile = %g.profile, server = %g.name, error = %why, "mcp broker: refresh failed");
                self.set_backoff(&grant_key(&g), true);
                self.mark(&g, Status::Error, &why).await;
                Err(TokenError::Failed(why))
            }
        }
    }

    /// Store refreshed tokens (the rotated refresh token is now the only valid one): retried,
    /// and only over the grant that was refreshed, so a sign-out meanwhile isn't undone.
    async fn store_refreshed(&self, next: &Grant) {
        for attempt in 1..=SAVE_TRIES {
            let (store, g) = (self.store.clone(), next.clone());
            match tokio::task::spawn_blocking(move || store.update_tokens(&g)).await {
                Ok(Ok(true)) => return,
                Ok(Ok(false)) => {
                    tracing::info!(profile = %next.profile, server = %next.name, "mcp broker: signed out during a refresh; its tokens are dropped");
                    return;
                }
                Ok(Err(e)) if attempt == SAVE_TRIES => {
                    tracing::error!(profile = %next.profile, server = %next.name, error = %format!("{e:#}"), "mcp broker: a rotated refresh token could not be stored; the next refresh will fail and the server needs a new sign-in");
                }
                Err(_) if attempt == SAVE_TRIES => {
                    tracing::error!(profile = %next.profile, server = %next.name, "mcp broker: a rotated refresh token could not be stored; the next refresh will fail and the server needs a new sign-in");
                }
                _ => tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await,
            }
        }
    }

    async fn mark(&self, g: &Grant, status: Status, why: &str) {
        let (store, k, w) = (self.store.clone(), grant_key(g), why.to_owned());
        let _ = tokio::task::spawn_blocking(move || store.mark(&k, status, &w)).await;
    }
}

/// The key of `g`.
pub fn grant_key(g: &Grant) -> Key {
    key(&g.profile, &g.name, &g.repo)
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

/// The callback URL under the server's public `base` (`https://fleet.example.com`).
pub fn redirect_uri(base: &str) -> String {
    format!("{}{CALLBACK_PATH}", base.trim_end_matches('/'))
}

/// The path of a localhost callback ([`local_redirect_uri`]).
pub const LOCAL_CALLBACK_PATH: &str = "/callback";

/// The redirect of a sign-in with a localhost callback on `port`: exactly what Claude Code
/// sends for a server configured with `callbackPort` (`http://localhost:PORT/callback`; its
/// docs: servers match a registered redirect exactly, `127.0.0.1` is not the same).
pub fn local_redirect_uri(port: u16) -> String {
    format!("http://localhost:{port}{LOCAL_CALLBACK_PATH}")
}

/// What the browser came back with, from the address it ended on.
#[derive(Clone, PartialEq, Eq)]
pub struct CallbackParams {
    pub state: String,
    pub code: Option<String>,
    pub error: Option<String>,
}

impl std::fmt::Debug for CallbackParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackParams")
            .field("code", &self.code.as_ref().map(|_| "…"))
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// The `state`, `code` and `error` of the address a browser ended on after a sign-in
/// (`http://localhost:3118/callback?code=…&state=…`, or just its query): for finishing a
/// sign-in whose localhost callback nothing listened on (`pooltime server mcp finish`).
pub fn parse_callback(pasted: &str) -> anyhow::Result<CallbackParams> {
    let t = pasted.trim();
    let u = reqwest::Url::parse(t)
        .or_else(|_| {
            reqwest::Url::parse(&format!("http://localhost/?{}", t.trim_start_matches('?')))
        })
        .map_err(|_| anyhow!("not the address the browser ended on"))?;
    let mut p = CallbackParams {
        state: String::new(),
        code: None,
        error: None,
    };
    for (k, v) in u.query_pairs() {
        match k.as_ref() {
            "state" => p.state = v.into_owned(),
            "code" => p.code = Some(v.into_owned()).filter(|c| !c.is_empty()),
            "error" => p.error = Some(v.into_owned()).filter(|e| !e.is_empty()),
            _ => {}
        }
    }
    anyhow::ensure!(
        !p.state.is_empty(),
        "that address carries no sign-in state: paste the whole address the browser ended on \
         (http://localhost:PORT/callback?code=…&state=…)"
    );
    anyhow::ensure!(
        p.code.is_some() || p.error.is_some(),
        "that address carries no code: paste the whole address the browser ended on"
    );
    Ok(p)
}

/// Whether `u` is on loopback or a private address: only the owner (an admin) makes the broker
/// reach those.
pub fn private_target(u: &reqwest::Url) -> bool {
    let private_ip = u
        .host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']'))
        .and_then(|h| h.parse::<std::net::IpAddr>().ok())
        .is_some_and(|ip| !allowed_ip(ip, false));
    is_loopback_url(u) || private_ip
}

/// What discovery found: where to send the browser and get tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovered {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub resource: String,
    pub scope: Option<String>,
    /// The authorization server found.
    pub issuer: String,
}

/// Start a sign-in to `req.url` as `profile`/`name`: discover, register (unless a client id is
/// given), and store the pending sign-in. The link to open. `replaces_url` is the name's URL
/// when the caller decided the sign-in may start (`None`: not brokered then), read before
/// anything slow: the callback completes only while it is still that, so a name pointed
/// elsewhere meanwhile is never pointed back.
pub async fn start_login(
    b: &Broker,
    profile: &str,
    name: &str,
    req: &McpLoginRequest,
    redirect_uri: &str,
    replaces_url: Option<String>,
) -> anyhow::Result<(String, u64)> {
    anyhow::ensure!(
        valid_name(name),
        "a server name is letters, digits, '-', '_' and '.' (at most 64)"
    );
    anyhow::ensure!(
        crate::fleet::sync::valid_profile(profile),
        "{profile}: not a profile id"
    );
    let repo = req.repo.clone().unwrap_or_default();
    anyhow::ensure!(
        repo.is_empty() || valid_repo_key(&repo),
        "{repo:?} is not a repo key (git__host__owner__repo, as `pooltime server mcp login --repo` makes it)"
    );
    check_url(&req.url)?;
    check_url(redirect_uri).context("the callback URL")?;
    if let Some(port) = req.callback_port {
        anyhow::ensure!(port != 0, "--callback-port must be a port number (1-65535)");
        anyhow::ensure!(
            redirect_uri == local_redirect_uri(port),
            "a sign-in with a localhost callback comes back to {}",
            local_redirect_uri(port)
        );
    }
    let net = b.net_for(&req.url);
    let found = discover(net, &req.url, req.scope.clone()).await?;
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
                "the server offers no dynamic client registration: pass the client id its Claude \
                 Code plugin uses (`oauth.clientId` in the plugin's .mcp.json) with --client-id and \
                 --callback-port (its `callbackPort`; `pooltime agent mcp login NAME` on the machine \
                 with the plugin finds both), or register an OAuth app with it (redirect URL as \
                 printed by `pooltime server mcp callback-url`) and pass --client-id",
            )?;
            register(net, reg, redirect_uri, &found).await?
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
        repo,
        url: req.url.clone(),
        verifier: pkce.verifier,
        redirect_uri: redirect_uri.to_owned(),
        client,
        expires_ms,
        replaces_url,
    };
    let s = b.store.clone();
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
        /// The repo it is bound to, `""` for every repo.
        repo: String,
    },
    /// A state never issued, already used or expired.
    UnknownState,
    /// The authorization server said no, or the code exchange failed (an error code only).
    Failed(String),
}

/// Finish the sign-in `state` names with `code`: exchange it and store the tokens, under the
/// server's lock (a refresh in flight can't then write the old sign-in's tokens over these).
pub async fn finish_login(
    b: &Broker,
    state: &str,
    code: Option<&str>,
    error: Option<&str>,
) -> Callback {
    let (s, st) = (b.store.clone(), state.to_owned());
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
    let t = match token_request(b.net_for(&pending.url), &pending.client, form).await {
        Ok(t) => t,
        Err(OAuthError::Refused(c))
        | Err(OAuthError::Other(c))
        | Err(OAuthError::Unanswered(c)) => {
            tracing::warn!(profile = %pending.profile, server = %pending.name, error = %c, "mcp broker: code exchange failed");
            return Callback::Failed(format!("the token exchange failed ({c})"));
        }
    };
    let replaces_url = pending.replaces_url.clone();
    let now = crate::util::now_ms();
    let g = Grant {
        profile: pending.profile.clone(),
        name: pending.name.clone(),
        repo: pending.repo.clone(),
        url: pending.url,
        client: pending.client,
        access_token: t.access_token,
        refresh_token: t.refresh_token,
        expires_ms: t.expires_in.map_or(0, |s| now + s * 1000),
        status: Status::Ok,
        error: None,
        updated_ms: now,
    };
    let _held = match b.hold_at(&grant_key(&g)).await {
        Ok(h) => h,
        Err(e) => return Callback::Failed(format!("{e:#}")),
    };
    // Under the lock: the name must still point where it did when this sign-in started.
    let (s, k) = (b.store.clone(), grant_key(&g));
    match tokio::task::spawn_blocking(move || s.grant_at(&k.0, &k.1, &k.2)).await {
        Ok(Ok(cur)) if cur.as_ref().map(|x| &x.url) == replaces_url.as_ref() => {}
        Ok(Ok(_)) => {
            tracing::warn!(profile = %g.profile, server = %g.name, "mcp broker: a sign-in finished after the server was changed or signed out on the fleet server; not saved");
            return Callback::Failed(format!(
                "{} was changed on the fleet server since this sign-in started: start it again",
                g.name
            ));
        }
        Ok(Err(e)) => return Callback::Failed(format!("{e:#}")),
        Err(e) => return Callback::Failed(e.to_string()),
    }
    b.set_backoff(&grant_key(&g), false);
    let s = b.store.clone();
    match tokio::task::spawn_blocking(move || s.save(&g)).await {
        Ok(Ok(())) => {
            tracing::info!(profile = %pending.profile, server = %pending.name, "mcp broker: signed in");
            Callback::SignedIn {
                profile: pending.profile,
                name: pending.name,
                repo: pending.repo,
            }
        }
        Ok(Err(e)) => Callback::Failed(format!("{e:#}")),
        Err(e) => Callback::Failed(e.to_string()),
    }
}

/// The work profile: its sign-ins belong to another account, so no machine hands them over
/// (the agent never reads them; the server refuses a machine's adopt for it).
pub const WORK_PROFILE: &str = "claude-work";

/// How long an adopt waits for the name's lock (a refresh or a sign-in holds it).
const ADOPT_LOCK_WAIT: Duration = Duration::from_secs(30);
/// How long finding the token endpoint may take in an adopt.
const ADOPT_DISCOVER_WAIT: Duration = Duration::from_secs(40);
/// The longest an adopt takes: the lock, discovery, two token requests and the save's retries
/// (each waiting out SQLite's busy timeout). The machine waits longer than this for the answer
/// ([`crate::fleet::agent::adopt`]); the route runs the adopt as its own task, so a machine that
/// goes away never stops it halfway either.
pub const ADOPT_WORST_CASE: Duration = Duration::from_secs(
    ADOPT_LOCK_WAIT.as_secs()
        + ADOPT_DISCOVER_WAIT.as_secs()
        + 2 * OAUTH_TIMEOUT.as_secs()
        + 2 * 5
        + SAVE_TRIES as u64 * 7,
);

/// Put back what an adoption of `k` that never finished replaced: its server stopped, or its
/// tokens couldn't be stored. Only under `k`'s lock, so never one still running.
fn undo_unfinished(s: &McpStore, k: &Key) -> anyhow::Result<()> {
    if s.restore_adopting(k)? {
        tracing::warn!(profile = %k.0, server = %k.1, repo = %k.2, "mcp broker: an adoption that never finished was undone");
    }
    Ok(())
}

/// Work on the store, run off the async runtime.
type StoreJob = Box<dyn FnOnce(&McpStore) -> anyhow::Result<bool> + Send>;

/// Whether the broker took the sign-in whose refresh token hashes to `hash` for
/// `profile`/`name` (bound to `repo`), as [`adopt`] answers `adopted-before`. Waits for an adopt
/// of the name still running (it holds the name's lock), so a lost answer's adopt is settled
/// first, and puts back what one that never finished replaced (the note of an earlier hand-over
/// counts only beside its own sign-in). Hands nothing over.
pub async fn adopted_before(
    b: &Broker,
    profile: &str,
    name: &str,
    repo: &str,
    hash: &str,
) -> Result<bool, AdoptError> {
    if !valid_name(name) || !crate::fleet::sync::valid_profile(profile) {
        return Err(AdoptError::Invalid("not a profile and server name".into()));
    }
    if !repo.is_empty() && !valid_repo_key(repo) {
        return Err(AdoptError::Invalid(
            "not a repo key (git__host__owner__repo)".into(),
        ));
    }
    let k = key(profile, name, repo);
    let _held = tokio::time::timeout(ADOPT_LOCK_WAIT + ADOPT_WORST_CASE, b.hold_at(&k))
        .await
        .map_err(|_| AdoptError::Failed(format!("{name} is busy on the fleet server: try again")))?
        .map_err(|e| AdoptError::Failed(format!("{e:#}")))?;
    let s = b.store.clone();
    let got = tokio::task::spawn_blocking(move || {
        undo_unfinished(&s, &k)?;
        s.adopted_hash(&k)
    })
    .await
    .map_err(|e| AdoptError::Failed(e.to_string()))?
    .map_err(|e| AdoptError::Failed(format!("{e:#}")))?;
    Ok(got.as_deref() == Some(hash))
}

/// What an adopt did.
#[derive(Debug, PartialEq, Eq)]
pub enum Adopted {
    /// The broker took the sign-in and refreshed it once.
    Taken,
    /// It took this very sign-in before (a hand-over whose answer was lost): the machine's copy
    /// is used up, and the broker holds its successor.
    TakenBefore,
    /// It already holds a working sign-in for the name at that URL (this very one, from a
    /// hand-over whose answer was lost, or another machine's): nothing changed.
    Already,
}

/// Why an adopt was turned down; nothing was stored.
#[derive(Debug)]
pub enum AdoptError {
    /// Not this caller's to do (a new name from a machine not allowed to add one, another URL).
    Forbidden(String),
    /// Something wrong with the request or the server's metadata.
    Invalid(String),
    /// The authorization server refused the refresh token (an OAuth error code only).
    Refused(String),
    /// Anything that may pass (the network, a 5xx, the store); the machine's sign-in was not
    /// used.
    Failed(String),
    /// The refresh may have used the machine's sign-in up but the broker has no working copy
    /// (no answer after it was sent, or the save failed): sign in again if it stops working.
    Lost(String),
}

impl std::fmt::Display for AdoptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdoptError::Forbidden(s)
            | AdoptError::Invalid(s)
            | AdoptError::Failed(s)
            | AdoptError::Lost(s) => f.write_str(s),
            AdoptError::Refused(code) => write!(
                f,
                "the authorization server refused the sign-in ({code}); it stays on the machine"
            ),
        }
    }
}

/// Who is adopting, and what they may do: admins may add a name or point one at another URL;
/// a machine the owner allowed (`pooltime server mcp allow-adopt`) may add a name; any machine
/// may hand over a sign-in for a name already brokered at the same URL that doesn't work.
pub struct Adopter {
    pub name: String,
    pub may_add: bool,
    pub may_repoint: bool,
    /// May have the broker reach loopback or a private address (an admin).
    pub may_reach_private: bool,
}

/// Take a sign-in Claude Code made on a machine (`req`) as `profile`/`name`: discover the
/// server's token endpoint (the authorization server must be the one the client belongs to),
/// refresh once to prove it, and store it as `pooltime server mcp login` would. Refresh tokens
/// rotate, so after this the machine's copy is dead: the machine stops using it only once this
/// answered, and a hand-over sent again is answered [`Adopted::Already`] from the token's hash.
/// Under the name's lock, so a refresh or a sign-in can't interleave.
pub async fn adopt(
    b: &Broker,
    profile: &str,
    name: &str,
    req: &crate::fleet::proto::McpAdoptRequest,
    who: &Adopter,
) -> Result<Adopted, AdoptError> {
    let invalid = |s: String| AdoptError::Invalid(s);
    if !valid_name(name) {
        return Err(invalid(
            "a server name is letters, digits, '-', '_' and '.' (at most 64)".into(),
        ));
    }
    if !crate::fleet::sync::valid_profile(profile) {
        return Err(invalid(format!("{profile}: not a profile id")));
    }
    let repo = req.repo.clone().unwrap_or_default();
    if !repo.is_empty() && !valid_repo_key(&repo) {
        return Err(invalid(
            "not a repo key (git__host__owner__repo)".to_owned(),
        ));
    }
    if req.refresh_token.is_empty() || req.client_id.is_empty() {
        return Err(invalid(
            "a sign-in is adopted with its client id and refresh token".into(),
        ));
    }
    let u = check_url(&req.url).map_err(|e| invalid(format!("{e:#}")))?;
    // Only the owner may make the broker reach its own machine or a private address.
    if !who.may_reach_private && private_target(&u) {
        return Err(AdoptError::Forbidden(format!(
            "{name}: a server on the fleet server's own machine or a private address is added \
             by an admin only"
        )));
    }
    let k = key(profile, name, &repo);
    let failed = |e: anyhow::Error| AdoptError::Failed(format!("{e:#}"));
    // Waiting for the lock and finding the token endpoint touch nothing: they are bounded, so
    // the whole adopt answers well within the machine's wait ([`ADOPT_WORST_CASE`]).
    let _held = tokio::time::timeout(ADOPT_LOCK_WAIT, b.hold_at(&k))
        .await
        .map_err(|_| {
            AdoptError::Failed(format!(
                "{name} is busy on the fleet server (a refresh or a sign-in): try again"
            ))
        })?
        .map_err(failed)?;
    let hash = crate::fleet::sync::sha256_hex(req.refresh_token.as_bytes());
    let (s, kk) = (b.store.clone(), k.clone());
    let (existing, adopted) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        // First, or this adoption would keep an unfinished one's row aside instead of what that
        // one replaced.
        undo_unfinished(&s, &kk)?;
        Ok((s.grant_at(&kk.0, &kk.1, &kk.2)?, s.adopted_hash(&kk)?))
    })
    .await
    .map_err(|e| AdoptError::Failed(e.to_string()))?
    .map_err(failed)?;
    let at = if repo.is_empty() {
        String::new()
    } else {
        format!(" (repo {repo})")
    };
    match &existing {
        Some(g) if !same_url(&g.url, &req.url) => {
            if !who.may_repoint {
                return Err(AdoptError::Forbidden(format!(
                    "{name}{at} is brokered at another URL: only an admin (or pooltime server mcp \
                     login on the server) may change it"
                )));
            }
        }
        Some(g) => {
            // This very hand-over again (its answer was lost): done, and the machine's copy used.
            if adopted.as_deref() == Some(hash.as_str()) {
                return Ok(Adopted::TakenBefore);
            }
            // A sign-in the broker holds that works: keep it.
            if g.status == Status::Ok {
                return Ok(Adopted::Already);
            }
            // One failing for a reason that may pass (not a refused sign-in) is replaced only
            // by a machine allowed to add names.
            if g.status != Status::NeedsLogin && !who.may_add {
                return Err(AdoptError::Forbidden(format!(
                    "{name}{at} is brokered and its sign-in wasn't refused (its last refresh \
                     failed for a reason that may pass): only a machine allowed to adopt \
                     (pooltime server mcp allow-adopt) or an admin may replace it"
                )));
            }
        }
        None if !who.may_add => {
            return Err(AdoptError::Forbidden(format!(
                "{name}{at} isn't brokered yet, and this machine may not add names: on the fleet \
                 server, name it where you sign in (pooltime server secret allow-adopt {0}), \
                 allow it for this profile (pooltime server mcp allow-adopt {0}), or add the name \
                 there (pooltime server mcp login {name} --url URL)",
                who.name
            )));
        }
        None => {}
    }
    let net = b.net_for(&req.url);
    let found = tokio::time::timeout(
        ADOPT_DISCOVER_WAIT,
        discover(net, &req.url, req.scope.clone()),
    )
    .await
    .map_err(|_| {
        AdoptError::Failed(format!(
            "{name}: finding its authorization server took too long; it stays on the machine"
        ))
    })?
    .map_err(|e| invalid(format!("{e:#}")))?;
    let Some(issuer) = req.issuer.as_deref().filter(|i| !i.is_empty()) else {
        return Err(invalid(format!(
            "{name}: the sign-in doesn't say which authorization server it was made with; sign it \
             in on the fleet server instead (pooltime server mcp login)"
        )));
    };
    if !same_issuer(issuer, &found.issuer) {
        return Err(invalid(format!(
            "{name}: the broker finds another authorization server than the one this sign-in was \
             made with; sign it in on the fleet server instead (pooltime server mcp login)"
        )));
    }
    let mut client = Client {
        client_id: req.client_id.clone(),
        client_secret: req.client_secret.clone().filter(|s| !s.is_empty()),
        auth_method: "none".into(),
        token_endpoint: found.token_endpoint.clone(),
        resource: found.resource.clone(),
        scope: req.scope.clone().filter(|s| !s.is_empty()).or(found.scope),
    };
    if client.client_secret.is_some() {
        client.auth_method = "client_secret_post".into();
    }
    let form = |c: &Client| {
        let mut f = vec![
            ("grant_type", "refresh_token".to_owned()),
            ("refresh_token", req.refresh_token.clone()),
            ("resource", c.resource.clone()),
        ];
        if let Some(s) = &c.scope {
            f.push(("scope", s.clone()));
        }
        f
    };
    // The sign-in goes into the store before the refresh (marked unusable until it is proved),
    // so after the refresh only an update of this row is left to do. Nothing has been used yet
    // if this fails.
    let now = crate::util::now_ms();
    let mut g = Grant {
        profile: profile.to_owned(),
        name: name.to_owned(),
        repo,
        url: req.url.clone(),
        client: client.clone(),
        access_token: String::new(),
        refresh_token: Some(req.refresh_token.clone()),
        expires_ms: 0,
        status: Status::NeedsLogin,
        error: Some(BEING_ADOPTED.into()),
        updated_ms: now,
    };
    let blocking = |f: StoreJob| {
        let s = b.store.clone();
        async move {
            tokio::task::spawn_blocking(move || f(&s))
                .await
                .map_err(|e| anyhow!("{e}"))
                .and_then(|r| r)
        }
    };
    // What was there is kept aside with it: put back if this fails, or at the server's next
    // start if it stops before the end.
    let pre = g.clone();
    blocking(Box::new(move |s| s.begin_adopting(&pre).map(|_| true)))
        .await
        .map_err(failed)?;
    // Put back what was there (a refused or unused hand-over leaves no trace).
    let restore = || {
        let kk = k.clone();
        blocking(Box::new(move |s| s.restore_adopting(&kk)))
    };
    let mut answer = token_request(net, &client, form(&client)).await;
    // A confidential client registered for HTTP Basic: the refused attempt used no token.
    if client.client_secret.is_some()
        && matches!(&answer, Err(OAuthError::Refused(c)) if c == "invalid_client")
    {
        client.auth_method = "client_secret_basic".into();
        answer = token_request(net, &client, form(&client)).await;
    }
    let t = match answer {
        Ok(t) => t,
        Err(e) => {
            if let Err(re) = restore().await {
                tracing::error!(profile = %profile, server = %name, error = %format!("{re:#}"), "mcp broker: a failed adoption's row could not be put back");
            }
            return Err(match e {
                OAuthError::Refused(code) => {
                    tracing::warn!(profile = %profile, server = %name, error = %code, "mcp broker: an adopted sign-in was refused");
                    AdoptError::Refused(code)
                }
                OAuthError::Other(why) => {
                    tracing::warn!(profile = %profile, server = %name, error = %why, "mcp broker: an adopted sign-in could not be refreshed");
                    AdoptError::Failed(format!(
                        "refreshing it failed ({why}); it stays on the machine"
                    ))
                }
                OAuthError::Unanswered(why) => {
                    tracing::warn!(profile = %profile, server = %name, error = %why, "mcp broker: no answer to an adopted sign-in's refresh");
                    AdoptError::Lost(format!(
                        "the authorization server gave no answer to the refresh ({why}): the \
                         sign-in may have been used up; it stays on the machine, and if it stops \
                         working there, sign it in again"
                    ))
                }
            });
        }
    };
    let now = crate::util::now_ms();
    g.client = client;
    g.access_token = t.access_token;
    // A server that doesn't rotate keeps the one handed over valid.
    g.refresh_token = t.refresh_token.or_else(|| Some(req.refresh_token.clone()));
    g.expires_ms = t.expires_in.map_or(0, |s| now + s * 1000);
    g.status = Status::Ok;
    g.error = None;
    g.updated_ms = now;
    b.set_backoff(&k, false);
    // The refreshed tokens are now the only valid ones: their update is retried.
    let mut last = String::new();
    for attempt in 1..=SAVE_TRIES {
        let (gg, h, by) = (g.clone(), hash.clone(), who.name.clone());
        // The row's client may have changed to Basic: write it whole (it is this adoption's
        // row, under the lock).
        let r = blocking(Box::new(move |s| s.finish_adopting(&gg, &h, &by))).await;
        match r {
            Ok(true) => {
                tracing::info!(by = %who.name, profile = %profile, server = %name, repo = %k.2, "mcp broker: adopted a machine's sign-in");
                return Ok(Adopted::Taken);
            }
            Ok(false) => {
                tracing::warn!(profile = %profile, server = %name, "mcp broker: signed out during an adoption; its tokens are dropped");
                return Err(AdoptError::Lost(format!(
                    "{name} was signed out on the fleet server during the move: the sign-in was \
                     used up, sign it in again"
                )));
            }
            Err(e) => last = format!("{e:#}"),
        }
        tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
    }
    tracing::error!(profile = %profile, server = %name, "mcp broker: an adopted sign-in was refreshed but could not be stored; sign it in again");
    Err(AdoptError::Lost(format!(
        "the sign-in was refreshed but could not be stored ({last}): it was used up, sign it in \
         again"
    )))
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

async fn get_json(net: &Net, url: &str) -> anyhow::Result<Option<Value>> {
    let (http, u) = net.to(url)?;
    let r = http
        .get(u)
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

/// A transport error as a coarse class: never the URL (it may carry a query) or the system's
/// text (it may name internal addresses).
fn transport(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_connect() {
        "could not connect".into()
    } else {
        "the connection failed".into()
    }
}

/// Whether the resource metadata's `resource` covers the MCP server at `url` (RFC 9728 §3.3):
/// the same URL, a path prefix of it, or its origin.
fn resource_covers(resource: &str, url: &str) -> bool {
    let (Some(r), Some(u)) = (normalize_url(resource), normalize_url(url)) else {
        return false;
    };
    u == r || u.starts_with(&format!("{r}/"))
}

/// Two URLs naming the same issuer (RFC 8414 §3.3), a trailing slash aside.
fn same_issuer(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(x), Ok(y)) => x.as_str().trim_end_matches('/') == y.as_str().trim_end_matches('/'),
        _ => false,
    }
}

/// Find the authorization server of the MCP server at `url`.
pub async fn discover(net: &Net, url: &str, scope: Option<String>) -> anyhow::Result<Discovered> {
    let (http, u) = net.to(url)?;
    net.preflight(&u).await?;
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
    // 2. The resource metadata: from the header (on the MCP server's own origin only), else the
    //    well-known places.
    let mut candidates = Vec::new();
    if let Some(p) = prm_url {
        let same = reqwest::Url::parse(&p).is_ok_and(|x| x.origin() == u.origin());
        anyhow::ensure!(
            same,
            "{url}: its resource metadata is on another origin; refusing to sign in"
        );
        candidates.push(p);
    }
    candidates.push(well_known(&u, "oauth-protected-resource", true));
    candidates.push(well_known(&u, "oauth-protected-resource", false));
    candidates.dedup();
    let mut prm = None;
    for c in &candidates {
        if let Ok(Some(v)) = get_json(net, c).await {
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
    let resource = match prm
        .as_ref()
        .and_then(|p| p.get("resource"))
        .and_then(Value::as_str)
    {
        Some(r) => {
            anyhow::ensure!(
                resource_covers(r, url),
                "{url}: its resource metadata names a different resource ({r}); refusing to sign in"
            );
            r.to_owned()
        }
        None => url.to_owned(),
    };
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
        if let Ok(Some(v)) = get_json(net, m).await {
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
    if meta.is_some() {
        let got = field("issuer").unwrap_or_default();
        anyhow::ensure!(
            same_issuer(&got, as_url.as_str()),
            "{url}: its authorization server's metadata names another issuer; refusing to sign in"
        );
    }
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
        net.to(e)?;
    }
    Ok(Discovered {
        authorization_endpoint,
        token_endpoint,
        registration_endpoint,
        resource,
        scope,
        issuer: as_url.to_string(),
    })
}

/// Dynamic client registration (RFC 7591): a public client with this server's redirect.
async fn register(
    net: &Net,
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
    let (http, endpoint) = net.to(endpoint)?;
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
    /// Anything that may pass: no connection, a 5xx, a malformed error answer.
    Other(String),
    /// The request went out but no usable answer came back (a timeout, a dropped connection, a
    /// success without a token): the grant may have been used up.
    Unanswered(String),
}

/// One `application/x-www-form-urlencoded` value.
pub(crate) fn form_value(s: &str) -> String {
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
    net: &Net,
    client: &Client,
    mut form: Vec<(&'static str, String)>,
) -> Result<TokenAnswer, OAuthError> {
    use base64::Engine;
    let (http, endpoint) = net
        .to(&client.token_endpoint)
        .map_err(|e| OAuthError::Other(format!("{e:#}")))?;
    let mut req = http
        .post(endpoint)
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
    let r = req.body(form_encode(&form)).send().await.map_err(|e| {
        // Not connected: nothing reached the server. Anything else may have.
        if e.is_connect() {
            OAuthError::Other(transport(&e))
        } else {
            OAuthError::Unanswered(transport(&e))
        }
    })?;
    let status = r.status();
    let body = read_capped(r)
        .await
        .map_err(|e| OAuthError::Unanswered(format!("{e:#}")))?;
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
    // Slack's token endpoint answers every error with a 200 `{"ok": false, "error": …}`: any of
    // them is a refusal (the grant, the client or the code is no good), but a rate limit and
    // Slack's own trouble, which pass.
    if v.get("ok") == Some(&Value::Bool(false)) && v.get("access_token").is_none() {
        let code = short(v.get("error").and_then(Value::as_str).unwrap_or(""));
        return Err(
            if matches!(
                code.as_str(),
                "ratelimited"
                    | "internal_error"
                    | "fatal_error"
                    | "service_unavailable"
                    | "request_timeout"
                    | "team_added_to_org"
                    | "org_login_required"
                    | "accesslimited"
                    | ""
            ) {
                OAuthError::Other(format!("error {code}"))
            } else {
                OAuthError::Refused(code)
            },
        );
    }
    let access_token = v
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| OAuthError::Unanswered("no access_token in the answer".into()))?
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
