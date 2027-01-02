//! Fleet enrollment and tokens in `fleet.db`: single-use join codes exchanged for bearer tokens,
//! both stored only as SHA-256 hashes, and each machine's inference proxy key (hashed too).

use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use base64::Engine;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::push::PushPrefs;
use super::rename::RenameError;

use crate::util::{now_secs, random_hex};

/// A join code that pins the server's certificate by its fingerprint.
pub const JOIN_PREFIX: &str = "ptj1.";
/// A join code that names its trust mode (`trust`); today only `system`: verify the server with
/// the system trust store and its host name, for a server behind a proxy with a public
/// certificate. Its own prefix, so a client that predates it refuses the code instead of
/// joining some other way.
pub const JOIN_PREFIX_V2: &str = "ptj2.";
pub const JOIN_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Machine,
    View,
    Admin,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Machine => "machine",
            Role::View => "view",
            Role::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> anyhow::Result<Role> {
        match s {
            "machine" => Ok(Role::Machine),
            "view" => Ok(Role::View),
            "admin" => Ok(Role::Admin),
            other => Err(anyhow!("unknown role {other:?}")),
        }
    }

    /// Whether a holder of `self` may do what `needed` requires (admin includes view).
    pub fn allows(self, needed: Role) -> bool {
        self == needed || (self == Role::Admin && needed == Role::View)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal {
    pub role: Role,
    pub name: String,
}

impl Principal {
    /// One of this process's own tokens ([`FleetAuth::issue_internal`]), not a joined machine
    /// or view.
    pub fn is_internal(&self) -> bool {
        self.name.contains(':')
    }
}

/// What a join code string carries: where the server is, how to trust it, and the one-time
/// secret. Pinned codes (`ptj1.`) carry the certificate's fingerprint and no `trust`; system-trust
/// codes (`ptj2.`) carry `trust: "system"` and no fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinCode {
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<String>,
}

/// How a join code says to trust the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeTrust<'a> {
    /// Exactly the certificate with this SHA-256 fingerprint.
    Pinned(&'a str),
    /// The system trust store, with host name verification.
    System,
}

pub const TRUST_SYSTEM: &str = "system";

impl JoinCode {
    pub fn pinned(url: &str, fingerprint: &str, code: &str) -> JoinCode {
        JoinCode {
            url: url.to_string(),
            fingerprint: fingerprint.to_string(),
            code: code.to_string(),
            trust: None,
        }
    }

    pub fn system(url: &str, code: &str) -> JoinCode {
        JoinCode {
            url: url.to_string(),
            fingerprint: String::new(),
            code: code.to_string(),
            trust: Some(TRUST_SYSTEM.to_string()),
        }
    }

    /// The trust this code asks for. Only meaningful on a code from [`JoinCode::decode`] or one
    /// of the constructors.
    pub fn trust_mode(&self) -> CodeTrust<'_> {
        match self.trust.as_deref() {
            Some(TRUST_SYSTEM) => CodeTrust::System,
            _ => CodeTrust::Pinned(&self.fingerprint),
        }
    }

    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).unwrap_or_default();
        let prefix = match self.trust_mode() {
            CodeTrust::Pinned(_) => JOIN_PREFIX,
            CodeTrust::System => JOIN_PREFIX_V2,
        };
        format!(
            "{prefix}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
        )
    }

    /// Parse a code. A `ptj1.` code always pins: it must carry a fingerprint, and any `trust`
    /// in it is refused rather than obeyed, so a pinned code can never turn into a weaker one.
    /// A `ptj2.` code must name a trust mode this version knows.
    pub fn decode(s: &str) -> anyhow::Result<JoinCode> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        let (v2, body) = if let Some(b) = s.strip_prefix(JOIN_PREFIX) {
            (false, b)
        } else if let Some(b) = s.strip_prefix(JOIN_PREFIX_V2) {
            (true, b)
        } else if s.starts_with("ptj") {
            bail!("this join code is from a newer pooltime; upgrade pooltime to use it")
        } else {
            bail!("not a pooltime join code (expected `{JOIN_PREFIX}...` or `{JOIN_PREFIX_V2}...`)")
        };
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(body)
            .context("join code is not valid base64")?;
        let jc: JoinCode =
            serde_json::from_slice(&bytes).context("join code content is malformed")?;
        if !v2 {
            if jc.trust.is_some() {
                bail!("join code content is malformed (a `{JOIN_PREFIX}` code always pins its certificate)");
            }
            if jc.fingerprint.trim().is_empty() {
                bail!("join code has no certificate fingerprint");
            }
            return Ok(jc);
        }
        if !jc.url.starts_with("https://") {
            bail!("join code has no https server URL");
        }
        match jc.trust.as_deref() {
            Some(TRUST_SYSTEM) if jc.fingerprint.is_empty() => Ok(jc),
            Some(TRUST_SYSTEM) => {
                bail!("join code content is malformed (system trust with a fingerprint)")
            }
            Some(other) => bail!(
                "this join code asks for trust mode {other:?}, which this pooltime does not know; upgrade pooltime"
            ),
            None => bail!("join code content is malformed (no trust mode)"),
        }
    }
}

/// A view keeps at most this many push tokens (its newest).
pub const PUSH_TOKENS_PER_VIEW: i64 = 10;

/// The platform of a device registered for pushes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Android,
    Ios,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Android => "android",
            Platform::Ios => "ios",
        }
    }

    pub fn parse(s: &str) -> Option<Platform> {
        match s {
            "android" => Some(Platform::Android),
            "ios" => Some(Platform::Ios),
            _ => None,
        }
    }
}

/// A device's push registration. `Debug` leaves the token out: it must never reach a log.
#[derive(Clone, PartialEq, Eq)]
pub struct PushToken {
    pub token: String,
    /// The view it belongs to.
    pub name: String,
    pub platform: Platform,
    /// The device's notification settings; `None` from an app that sent none (legacy).
    pub prefs: Option<PushPrefs>,
}

impl std::fmt::Debug for PushToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushToken")
            .field("token", &"<redacted>")
            .field("name", &self.name)
            .field("platform", &self.platform)
            .field("prefs", &self.prefs)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenRow {
    pub name: String,
    pub role: Role,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingCode {
    pub name: String,
    pub role: Role,
    pub expires_at: i64,
}

/// A join code's row: role, name, expiry, use, URL, trust and setup options.
type CodeRow = (
    String,
    String,
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// An unused machine join code, as the setup script carries it ([`FleetAuth::pending_setup`]).
#[derive(Clone, PartialEq, Eq)]
pub struct PendingSetup {
    pub name: String,
    /// The server URL in the code.
    pub url: String,
    /// The code trusts the system's certificate authorities (else it pins the certificate).
    pub system: bool,
    /// The whole code (`ptj1.`/`ptj2.`): a secret.
    pub join_code: String,
    /// The setup options it was made with (JSON).
    pub setup: Option<String>,
}

impl std::fmt::Debug for PendingSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingSetup")
            .field("name", &self.name)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// Cheap to clone: every clone shares the one connection.
#[derive(Clone)]
pub struct FleetAuth {
    conn: Arc<Mutex<Connection>>,
}

fn hash(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// Whether `name` may name a machine or view: 1-64 letters, digits, `-`, `_` or `.`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Index of the hash equal to `needle`, comparing every candidate without an early exit.
fn find_hash(candidates: &[String], needle: &str) -> Option<usize> {
    let mut found = None;
    for (i, c) in candidates.iter().enumerate() {
        if bool::from(c.as_bytes().ct_eq(needle.as_bytes())) {
            found = Some(i);
        }
    }
    found
}

/// Whether `name` may join with `role`.
fn check_name(role: Role, name: &str) -> anyhow::Result<()> {
    if !valid_name(name) {
        bail!("name must be 1-64 characters of letters, digits, `-`, `_` or `.`");
    }
    // `NAME.pooltime` is how `pooltime ssh` reaches machine NAME: a machine of that name
    // would read as another's alias.
    if role == Role::Machine && crate::fleet::ssh::alias_like(name) {
        bail!("a machine name can't end in .pooltime (pooltime ssh uses NAME.pooltime)");
    }
    Ok(())
}

impl FleetAuth {
    pub fn open(path: &Path) -> anyhow::Result<FleetAuth> {
        if let Some(dir) = path.parent() {
            super::super::tls::create_private_dir(dir)?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("create {}", path.display()))?;
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS join_codes (
                 code_hash TEXT PRIMARY KEY,
                 role TEXT NOT NULL,
                 name TEXT NOT NULL,
                 expires_at INTEGER NOT NULL,
                 used_at INTEGER
             );
             CREATE TABLE IF NOT EXISTS tokens (
                 token_hash TEXT PRIMARY KEY,
                 role TEXT NOT NULL,
                 name TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 revoked_at INTEGER
             );
             CREATE TABLE IF NOT EXISTS proxy_keys (
                 key_hash TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 revoked_at INTEGER
             );
             CREATE TABLE IF NOT EXISTS push_tokens (
                 token TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 role TEXT NOT NULL,
                 platform TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             );",
        )?;
        // Notification settings (JSON) came later; NULL = a device that sent none.
        let has_prefs = conn
            .prepare("SELECT 1 FROM pragma_table_info('push_tokens') WHERE name = 'prefs'")?
            .exists([])?;
        if !has_prefs {
            conn.execute_batch("ALTER TABLE push_tokens ADD COLUMN prefs TEXT")?;
        }
        // Machine setup scripts came later: a code's server URL, trust (the certificate's
        // fingerprint, or `system`) and setup options (JSON). NULL: a code made without them.
        for col in ["url", "trust", "setup"] {
            let has = conn
                .prepare("SELECT 1 FROM pragma_table_info('join_codes') WHERE name = ?1")?
                .exists([col])?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE join_codes ADD COLUMN {col} TEXT"))?;
            }
        }
        // The hosts machines and views reached the server by when they joined (their `Host`),
        // so `add-machine` can say when a code points somewhere else.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS join_hosts (
                 host TEXT PRIMARY KEY,
                 last_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS machine_renames (
                 old TEXT NOT NULL,
                 new TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 done INTEGER NOT NULL,
                 PRIMARY KEY (old, new)
             );",
        )?;
        Ok(FleetAuth {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A join code for `name` with `role`, valid for `ttl`, as the string to hand over.
    pub fn create_join_code(
        &self,
        role: Role,
        name: &str,
        ttl: Duration,
        url: &str,
        trust: CodeTrust<'_>,
    ) -> anyhow::Result<String> {
        self.create_join_code_with(role, name, ttl, url, trust, None)
    }

    /// [`FleetAuth::create_join_code`], keeping `setup` (a machine's setup options, JSON) with
    /// it for the setup script ([`FleetAuth::pending_setup`]).
    pub fn create_join_code_with(
        &self,
        role: Role,
        name: &str,
        ttl: Duration,
        url: &str,
        trust: CodeTrust<'_>,
        setup: Option<&str>,
    ) -> anyhow::Result<String> {
        check_name(role, name)?;
        let code = random_hex(16);
        let trust_col = match trust {
            CodeTrust::Pinned(fp) => fp.to_string(),
            CodeTrust::System => TRUST_SYSTEM.to_string(),
        };
        self.conn().execute(
            "INSERT INTO join_codes (code_hash, role, name, expires_at, url, trust, setup)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                hash(&code),
                role.as_str(),
                name,
                now_secs() + ttl.as_secs() as i64,
                url,
                trust_col,
                setup
            ],
        )?;
        Ok(match trust {
            CodeTrust::Pinned(fp) => JoinCode::pinned(url, fp, &code),
            CodeTrust::System => JoinCode::system(url, &code),
        }
        .encode())
    }

    /// Exchange the secret of a join code for a token. Single use; an expired or used code is
    /// refused. An earlier token of the same name is revoked, so re-joining replaces a machine.
    pub fn redeem(&self, code: &str) -> anyhow::Result<(String, Principal)> {
        self.redeem_at(code, now_secs())
    }

    fn redeem_at(&self, code: &str, now: i64) -> anyhow::Result<(String, Principal)> {
        let refuse = || anyhow!("invalid, used or expired join code");
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rows: Vec<(String, String, String, i64, Option<i64>)> = {
            let mut st =
                tx.prepare("SELECT code_hash, role, name, expires_at, used_at FROM join_codes")?;
            let rows = st
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<Result<_, _>>()?;
            rows
        };
        let hashes: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
        let i = find_hash(&hashes, &hash(code)).ok_or_else(refuse)?;
        let (code_hash, role, name, expires_at, used_at) = &rows[i];
        if used_at.is_some() || now >= *expires_at {
            return Err(refuse());
        }
        let role = Role::parse(role)?;
        let token = format!("ptf_{}", random_hex(32));
        tx.execute(
            "UPDATE join_codes SET used_at = ?1 WHERE code_hash = ?2",
            params![now, code_hash],
        )?;
        // Same name under another role is a different principal (a view and a machine both "mini").
        tx.execute(
            "UPDATE tokens SET revoked_at = ?1 WHERE name = ?2 AND role = ?3 AND revoked_at IS NULL",
            params![now, name, role.as_str()],
        )?;
        // A replaced view's phones stop getting pushes until the new one registers.
        tx.execute(
            "DELETE FROM push_tokens WHERE name = ?1 AND role = ?2",
            params![name, role.as_str()],
        )?;
        tx.execute(
            "INSERT INTO tokens (token_hash, role, name, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![hash(&token), role.as_str(), name, now],
        )?;
        tx.commit()?;
        Ok((
            token,
            Principal {
                role,
                name: name.clone(),
            },
        ))
    }

    /// The machine join code whose secret is `secret`, rebuilt whole, with the name and setup
    /// options it was made with: only while it is unused and unexpired, and only for a code made
    /// with its URL kept (any machine code this version makes). Looking it up never uses it.
    pub fn pending_setup(&self, secret: &str) -> Option<PendingSetup> {
        self.pending_setup_at(secret, now_secs())
    }

    fn pending_setup_at(&self, secret: &str, now: i64) -> Option<PendingSetup> {
        use rusqlite::OptionalExtension;
        // By hash: the lookup's timing says nothing about the secret.
        let row: CodeRow = self
            .conn()
            .query_row(
                "SELECT role, name, expires_at, used_at, url, trust, setup FROM join_codes
                     WHERE code_hash = ?1",
                [hash(secret)],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()
            .ok()
            .flatten()?;
        let (role, name, expires_at, used_at, url, trust, setup) = row;
        if role != Role::Machine.as_str() || used_at.is_some() || now >= expires_at {
            return None;
        }
        let (url, trust) = (url?, trust?);
        let code = if trust == TRUST_SYSTEM {
            JoinCode::system(&url, secret)
        } else {
            JoinCode::pinned(&url, &trust, secret)
        };
        Some(PendingSetup {
            name,
            url,
            system: trust == TRUST_SYSTEM,
            join_code: code.encode(),
            setup,
        })
    }

    /// Drop the unused machine join code whose secret is `secret`, the secret being the only
    /// authority (as for its setup script): a setup script that finds its machine already
    /// joined says its code isn't needed. Whether one was dropped; a used code, a view's or an
    /// unknown one is left alone.
    pub fn cancel_setup(&self, secret: &str) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "DELETE FROM join_codes WHERE code_hash = ?1 AND role = ?2 AND used_at IS NULL",
            params![hash(secret), Role::Machine.as_str()],
        )?;
        Ok(n > 0)
    }

    /// Remember that a client joined through `host` (its `Host` header).
    pub fn record_join_host(&self, host: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO join_hosts (host, last_at) VALUES (?1, ?2)
             ON CONFLICT(host) DO UPDATE SET last_at = excluded.last_at",
            params![host, now_secs()],
        )?;
        Ok(())
    }

    /// The hosts clients joined through, most recent first.
    pub fn join_hosts(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut st = conn.prepare("SELECT host FROM join_hosts ORDER BY last_at DESC, host")?;
        let rows = st
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }

    /// A token for a principal of this process (the daemon's plugin host), issued without a join
    /// code under `name`, which must contain a `:` so no joined machine or view (whose names
    /// can't) ever shares it. Earlier rows of `name` are deleted, not just revoked, so restarts
    /// leave nothing behind.
    pub fn issue_internal(&self, name: &str, role: Role) -> anyhow::Result<String> {
        if !name.contains(':') || name.len() > 64 {
            bail!("an internal token name needs a `:` and at most 64 characters");
        }
        let token = format!("ptf_{}", random_hex(32));
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM tokens WHERE name = ?1", [name])?;
        tx.execute("DELETE FROM join_codes WHERE name = ?1", [name])?;
        tx.execute(
            "INSERT INTO tokens (token_hash, role, name, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![hash(&token), role.as_str(), name, now_secs()],
        )?;
        tx.commit()?;
        Ok(token)
    }

    /// Delete the internal `token` of `name` ([`FleetAuth::issue_internal`]); a newer token
    /// of the same name (another process's) stays.
    pub fn forget_internal(&self, name: &str, token: &str) -> anyhow::Result<()> {
        if !name.contains(':') {
            bail!("only internal names can be forgotten");
        }
        self.conn().execute(
            "DELETE FROM tokens WHERE name = ?1 AND token_hash = ?2",
            params![name, hash(token)],
        )?;
        Ok(())
    }

    /// The principal behind a bearer token; none when unknown or revoked.
    pub fn verify(&self, bearer: &str) -> Option<Principal> {
        let conn = self.conn();
        let mut st = conn
            .prepare("SELECT token_hash, role, name FROM tokens WHERE revoked_at IS NULL")
            .ok()?;
        let rows: Vec<(String, String, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .ok()?
            .filter_map(Result::ok)
            .collect();
        let hashes: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
        let (_, role, name) = rows.into_iter().nth(find_hash(&hashes, &hash(bearer))?)?;
        Some(Principal {
            role: Role::parse(&role).ok()?,
            name,
        })
    }

    /// A new inference proxy key for machine `name`, replacing any earlier one.
    pub fn issue_proxy_key(&self, name: &str) -> anyhow::Result<String> {
        let key = format!("ptk_{}", random_hex(32));
        let now = now_secs();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE proxy_keys SET revoked_at = ?1 WHERE name = ?2 AND revoked_at IS NULL",
            params![now, name],
        )?;
        tx.execute(
            "INSERT INTO proxy_keys (key_hash, name, created_at) VALUES (?1, ?2, ?3)",
            params![hash(&key), name, now],
        )?;
        tx.commit()?;
        Ok(key)
    }

    /// The machine a live proxy key belongs to. Looked up by its SHA-256, so the lookup's timing
    /// says nothing about the key.
    pub fn proxy_key_owner(&self, key: &str) -> Option<String> {
        use rusqlite::OptionalExtension;
        self.conn()
            .query_row(
                "SELECT name FROM proxy_keys WHERE key_hash = ?1 AND revoked_at IS NULL",
                [hash(key)],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Revoke every token and proxy key and drop every unused join code of `name`; returns
    /// whether any token was revoked.
    pub fn revoke(&self, name: &str) -> anyhow::Result<bool> {
        Ok(!self.revoke_roles(name, None)?.0.is_empty())
    }

    /// Revoke `name`'s active tokens and drop its unused join codes, only those of `role` when
    /// given (a machine's proxy key goes with its machine token). Returns the roles whose token
    /// was revoked, sorted, and how many unused join codes went.
    pub fn revoke_roles(
        &self,
        name: &str,
        role: Option<Role>,
    ) -> anyhow::Result<(Vec<Role>, usize)> {
        // At once: a code redeemed in between would leave a token that still works.
        let mut conn = self.conn();
        let conn = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let role = role.map(Role::as_str);
        let mut roles = conn
            .prepare(
                "SELECT DISTINCT role FROM tokens
                 WHERE name = ?1 AND revoked_at IS NULL AND (?2 IS NULL OR role = ?2)",
            )?
            .query_map(params![name, role], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .map(|r| Role::parse(r))
            .collect::<anyhow::Result<Vec<_>>>()?;
        roles.sort_by_key(|r| r.as_str());
        conn.execute(
            "UPDATE tokens SET revoked_at = ?1
             WHERE name = ?2 AND revoked_at IS NULL AND (?3 IS NULL OR role = ?3)",
            params![now_secs(), name, role],
        )?;
        if role.is_none_or(|r| r == Role::Machine.as_str()) {
            conn.execute(
                "UPDATE proxy_keys SET revoked_at = ?1 WHERE name = ?2 AND revoked_at IS NULL",
                params![now_secs(), name],
            )?;
        }
        let codes = conn.execute(
            "DELETE FROM join_codes WHERE name = ?1 AND used_at IS NULL AND (?2 IS NULL OR role = ?2)",
            params![name, role],
        )?;
        conn.execute(
            "DELETE FROM push_tokens WHERE name = ?1 AND (?2 IS NULL OR role = ?2)",
            params![name, role],
        )?;
        conn.commit()?;
        Ok((roles, codes))
    }

    /// Nothing that joined works any more: every token and pool key is revoked, and unused join codes and
    /// push registrations go.
    pub fn revoke_all(&self) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for table in ["tokens", "proxy_keys"] {
            tx.execute(
                &format!("UPDATE {table} SET revoked_at = ?1 WHERE revoked_at IS NULL"),
                [now_secs()],
            )?;
        }
        tx.execute("DELETE FROM join_codes WHERE used_at IS NULL", [])?;
        tx.execute("DELETE FROM push_tokens", [])?;
        Ok(tx.commit()?)
    }

    /// Call machine `old` `new`: its token and pool key stay and mean the new name from now on,
    /// and so does all `fleet.db` holds of it.
    pub fn rename_machine(&self, old: &str, new: &str) -> Result<(), RenameError> {
        check_name(Role::Machine, new).map_err(|e| RenameError::Bad(e.to_string()))?;
        if old == new {
            return Err(RenameError::Bad(format!("it is called {new} already")));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let joined = |name: &str| {
            tx.prepare(
                "SELECT 1 FROM tokens WHERE name = ?1 AND role = 'machine' AND revoked_at IS NULL",
            )?
            .exists([name])
        };
        if !joined(old)? {
            return Err(RenameError::Unknown(old.into()));
        }
        if joined(new)? {
            return Err(RenameError::Taken(new.into()));
        }
        for sql in [
            "UPDATE tokens SET name = ?2
             WHERE name = ?1 AND role = 'machine' AND revoked_at IS NULL",
            "UPDATE proxy_keys SET name = ?2 WHERE name = ?1 AND revoked_at IS NULL",
            "UPDATE OR REPLACE machine_renames SET new = ?2 WHERE new = ?1",
        ] {
            tx.execute(sql, params![old, new])?;
        }
        // Used now, it would make a second machine of the old name.
        tx.execute(
            "DELETE FROM join_codes WHERE name = ?1 AND role = 'machine' AND used_at IS NULL",
            [old],
        )?;
        super::rename::rename_rows(&tx, old, new)?;
        tx.execute("DELETE FROM machine_renames WHERE old = new", [])?;
        tx.execute(
            "INSERT OR REPLACE INTO machine_renames (old, new, at, done) VALUES (?1, ?2, ?3, 0)",
            params![old, new, now_secs()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Whether the machine now called `name` was once `former`.
    pub fn was_named(&self, name: &str, former: &str) -> bool {
        self.conn()
            .prepare("SELECT 1 FROM machine_renames WHERE old = ?1 AND new = ?2")
            .and_then(|mut st| st.exists([former, name]))
            .unwrap_or(false)
    }

    /// Former names of live machines that no machine has joined under since. What a process keeps
    /// open since before the rename still goes by them.
    pub fn former_names(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT DISTINCT r.old FROM machine_renames r
             WHERE EXISTS (SELECT 1 FROM tokens t WHERE t.name = r.new AND t.role = 'machine'
                           AND t.revoked_at IS NULL)
               AND NOT EXISTS (SELECT 1 FROM tokens t WHERE t.name = r.old AND t.role = 'machine'
                               AND (t.created_at >= r.at OR t.revoked_at >= r.at))",
        )?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Renames not everything followed yet, oldest first.
    pub fn unfinished_renames(&self) -> anyhow::Result<Vec<(String, String)>> {
        let conn = self.conn();
        let mut st =
            conn.prepare("SELECT old, new FROM machine_renames WHERE done = 0 ORDER BY at")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn rename_finished(&self, old: &str, new: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE machine_renames SET done = 1 WHERE old = ?1 AND new = ?2",
            [old, new],
        )?;
        Ok(())
    }

    /// Make `name`'s active view token an admin token, so the view it belongs to may also manage
    /// the fleet (mint machine join codes). The token itself is unchanged: the view keeps working
    /// without re-joining. An error when `name` already holds an active admin token or has no
    /// active view token.
    pub fn promote(&self, name: &str) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let count = |role: Role| -> rusqlite::Result<i64> {
            tx.query_row(
                "SELECT COUNT(*) FROM tokens WHERE name = ?1 AND role = ?2 AND revoked_at IS NULL",
                params![name, role.as_str()],
                |r| r.get(0),
            )
        };
        if count(Role::Admin)? > 0 {
            bail!("{name} is already an admin");
        }
        if count(Role::View)? == 0 {
            bail!("no active view token named {name} (join it first with `pooltime server add-view {name}`)");
        }
        tx.execute(
            "UPDATE tokens SET role = ?1 WHERE name = ?2 AND role = ?3 AND revoked_at IS NULL",
            params![Role::Admin.as_str(), name, Role::View.as_str()],
        )?;
        // Its phones' push tokens follow it: they are keyed by name and role.
        tx.execute(
            "UPDATE push_tokens SET role = ?1 WHERE name = ?2 AND role = ?3",
            params![Role::Admin.as_str(), name, Role::View.as_str()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Store the push `token` of a view's device (`p`) with its notification settings (`None`:
    /// an app that sent none), moving it from any other view, and keep only that view's
    /// [`PUSH_TOKENS_PER_VIEW`] newest.
    pub fn push_register(
        &self,
        p: &Principal,
        token: &str,
        platform: Platform,
        prefs: Option<&PushPrefs>,
    ) -> anyhow::Result<()> {
        let prefs = prefs.map(serde_json::to_string).transpose()?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // REPLACE deletes and re-inserts, so the rowid orders tokens by their last registration.
        tx.execute(
            "INSERT OR REPLACE INTO push_tokens (token, name, role, platform, created_at, prefs)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                token,
                p.name,
                p.role.as_str(),
                platform.as_str(),
                now_secs(),
                prefs
            ],
        )?;
        tx.execute(
            "DELETE FROM push_tokens WHERE name = ?1 AND role = ?2 AND rowid NOT IN
             (SELECT rowid FROM push_tokens WHERE name = ?1 AND role = ?2
              ORDER BY rowid DESC LIMIT ?3)",
            params![p.name, p.role.as_str(), PUSH_TOKENS_PER_VIEW],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Replace the notification settings of `p`'s device `token`; false when it has no such device.
    pub fn push_set_prefs(
        &self,
        p: &Principal,
        token: &str,
        prefs: &PushPrefs,
    ) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "UPDATE push_tokens SET prefs = ?4 WHERE token = ?1 AND name = ?2 AND role = ?3",
            params![
                token,
                p.name,
                p.role.as_str(),
                serde_json::to_string(prefs)?
            ],
        )?;
        Ok(n > 0)
    }

    /// Forget the push `token` of `p`'s device; nothing when it is not theirs.
    pub fn push_unregister(&self, p: &Principal, token: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM push_tokens WHERE token = ?1 AND name = ?2 AND role = ?3",
            params![token, p.name, p.role.as_str()],
        )?;
        Ok(())
    }

    /// Forget a push token whatever view it belongs to (FCM says it is no longer valid).
    pub fn push_drop(&self, token: &str) -> anyhow::Result<()> {
        self.conn()
            .execute("DELETE FROM push_tokens WHERE token = ?1", [token])?;
        Ok(())
    }

    /// How many devices `p` has registered for pushes.
    pub fn push_count(&self, p: &Principal) -> anyhow::Result<usize> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM push_tokens WHERE name = ?1 AND role = ?2",
            params![p.name, p.role.as_str()],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// How many devices every view has registered for pushes together: the devices a push
    /// reaches. A count only, never the tokens.
    pub fn push_count_all(&self) -> anyhow::Result<usize> {
        let n: i64 = self
            .conn()
            .query_row("SELECT COUNT(*) FROM push_tokens", [], |r| r.get(0))?;
        Ok(n as usize)
    }

    /// Every registered push token, or only those of the views called `name`, oldest first.
    pub fn push_tokens(&self, name: Option<&str>) -> anyhow::Result<Vec<PushToken>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT token, name, platform, prefs FROM push_tokens
             WHERE ?1 IS NULL OR name = ?1 ORDER BY rowid",
        )?;
        let rows = st
            .query_map([name], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(token, name, platform, prefs)| PushToken {
                token,
                name,
                platform: Platform::parse(&platform).unwrap_or(Platform::Android),
                // Unreadable settings (never written so) fall back to the defaults, not legacy.
                prefs: prefs.map(|p| serde_json::from_str(&p).unwrap_or_default()),
            })
            .collect())
    }

    /// Names holding a live token of `role`.
    pub fn active_names(&self, role: Role) -> anyhow::Result<std::collections::HashSet<String>> {
        let conn = self.conn();
        let mut st = conn
            .prepare("SELECT DISTINCT name FROM tokens WHERE role = ?1 AND revoked_at IS NULL")?;
        let names = st
            .query_map(params![role.as_str()], |r| r.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
        Ok(names)
    }

    pub fn list(&self) -> anyhow::Result<Vec<TokenRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT name, role, created_at, revoked_at FROM tokens ORDER BY created_at, name",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get(2)?,
                    r.get(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(name, role, created_at, revoked_at)| {
                Ok(TokenRow {
                    name,
                    role: Role::parse(&role)?,
                    created_at,
                    revoked_at,
                })
            })
            .collect()
    }

    /// Join codes handed out and not yet used or expired.
    pub fn pending_codes(&self) -> anyhow::Result<Vec<PendingCode>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT name, role, expires_at FROM join_codes
             WHERE used_at IS NULL AND expires_at > ?1 ORDER BY expires_at",
        )?;
        let rows = st
            .query_map([now_secs()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(name, role, expires_at)| {
                Ok(PendingCode {
                    name,
                    role: Role::parse(&role)?,
                    expires_at,
                })
            })
            .collect()
    }

    #[cfg(test)]
    fn token_exists(&self, token: &str) -> bool {
        use rusqlite::OptionalExtension;
        self.conn()
            .query_row(
                "SELECT 1 FROM tokens WHERE token_hash = ?1",
                [hash(token)],
                |_| Ok(()),
            )
            .optional()
            .unwrap()
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_that_joined_works_once_all_is_revoked() {
        let d = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&d.path().join("fleet.db")).unwrap();
        let code = |role, name: &str| {
            let trust = CodeTrust::Pinned("ab");
            let code = auth.create_join_code(role, name, JOIN_TTL, "https://127.0.0.1:1", trust);
            JoinCode::decode(&code.unwrap()).unwrap().code
        };
        let tokens = [(Role::Machine, "mini-1"), (Role::View, "phone")]
            .map(|(role, name)| auth.redeem(&code(role, name)).unwrap().0);
        let key = auth.issue_proxy_key("mini-1").unwrap();
        let unused = code(Role::Admin, "later");
        auth.revoke_all().unwrap();
        assert!(tokens.iter().all(|t| auth.verify(t).is_none()));
        assert!(auth.proxy_key_owner(&key).is_none());
        assert!(auth.redeem(&unused).is_err());
    }

    #[test]
    fn internal_tokens_never_collide_and_leave_no_rows() {
        let d = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&d.path().join("fleet.db")).unwrap();
        assert!(auth.issue_internal("plugins", Role::View).is_err());
        let a = auth.issue_internal("plugins:daemon", Role::View).unwrap();
        let b = auth.issue_internal("plugins:daemon", Role::View).unwrap();
        assert!(auth.verify(&a).is_none(), "the earlier token is gone");
        assert_eq!(auth.verify(&b).unwrap().name, "plugins:daemon");
        let rows = auth.list().unwrap();
        assert_eq!(
            rows.iter().filter(|r| r.name == "plugins:daemon").count(),
            1
        );
        // A view the owner called `plugins` is untouched.
        assert!(!valid_name("plugins:daemon"));
        auth.forget_internal("plugins:daemon", &a).unwrap();
        assert!(auth.verify(&b).is_some(), "only its own token is forgotten");
        auth.forget_internal("plugins:daemon", &b).unwrap();
        assert!(auth.verify(&b).is_none());
        assert!(auth
            .list()
            .unwrap()
            .iter()
            .all(|r| r.name != "plugins:daemon"));
        assert!(auth.forget_internal("laptop", &b).is_err());
    }

    fn auth() -> (tempfile::TempDir, FleetAuth) {
        let d = tempfile::tempdir().unwrap();
        let a = FleetAuth::open(&d.path().join("fleet").join("fleet.db")).unwrap();
        (d, a)
    }

    fn code_of(s: &str) -> String {
        JoinCode::decode(s).unwrap().code
    }

    fn make(a: &FleetAuth, role: Role, name: &str) -> String {
        let s = a
            .create_join_code(
                role,
                name,
                JOIN_TTL,
                "https://127.0.0.1:3470",
                CodeTrust::Pinned("ab"),
            )
            .unwrap();
        code_of(&s)
    }

    #[test]
    fn a_machine_named_like_an_ssh_alias_is_refused() {
        let (_d, a) = auth();
        let made = |role, name| {
            a.create_join_code(
                role,
                name,
                JOIN_TTL,
                "https://127.0.0.1:3470",
                CodeTrust::Pinned("ab"),
            )
        };
        assert!(made(Role::Machine, "mini.pooltime").is_err());
        assert!(made(Role::Machine, "Mini.POOLTIME").is_err());
        assert!(made(Role::Machine, "mini.lan").is_ok());
        assert!(made(Role::View, "phone.pooltime").is_ok());
    }

    #[test]
    fn join_code_round_trips_and_rejects_garbage() {
        let jc = JoinCode::pinned("https://h:3470", "ff", "c0de");
        let s = jc.encode();
        assert!(s.starts_with("ptj1."));
        assert_eq!(JoinCode::decode(&s).unwrap(), jc);
        assert_eq!(jc.trust_mode(), CodeTrust::Pinned("ff"));
        // Line breaks from copying are ignored.
        let wrapped: String = s
            .as_bytes()
            .chunks(20)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(JoinCode::decode(&format!(" {wrapped} ")).unwrap(), jc);
        assert!(JoinCode::decode("abc").is_err());
        assert!(JoinCode::decode("ptj1.!!!").is_err());
        assert!(JoinCode::decode("ptj1.e30").is_err());
    }

    fn raw(prefix: &str, json: &str) -> String {
        format!(
            "{prefix}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
        )
    }

    #[test]
    fn pinned_codes_keep_the_old_wire_format() {
        // What every earlier pooltime and the phone app read: no `trust` key, `ptj1.` prefix.
        let s = JoinCode::pinned("https://h:3470", "ff", "c0de").encode();
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(s.strip_prefix("ptj1.").unwrap())
            .unwrap();
        assert_eq!(
            String::from_utf8(body).unwrap(),
            r#"{"url":"https://h:3470","fingerprint":"ff","code":"c0de"}"#
        );
    }

    #[test]
    fn system_trust_codes_round_trip_under_their_own_prefix() {
        let jc = JoinCode::system("https://fleet.example.com", "c0de");
        let s = jc.encode();
        assert!(s.starts_with("ptj2."), "{s}");
        let back = JoinCode::decode(&s).unwrap();
        assert_eq!(back, jc);
        assert_eq!(back.trust_mode(), CodeTrust::System);
        assert!(back.fingerprint.is_empty());
    }

    #[test]
    fn a_pinned_code_never_decodes_as_a_weaker_one() {
        // A ptj1 code with `trust: system` (hand-made) is refused, not obeyed.
        let s = raw(
            "ptj1.",
            r#"{"url":"https://h","fingerprint":"ff","code":"c","trust":"system"}"#,
        );
        assert!(JoinCode::decode(&s).is_err());
        // And a ptj1 code must carry its fingerprint.
        let s = raw("ptj1.", r#"{"url":"https://h","code":"c"}"#);
        let e = JoinCode::decode(&s).unwrap_err().to_string();
        assert!(e.contains("fingerprint"), "{e}");
    }

    #[test]
    fn v2_codes_refuse_unknown_or_ambiguous_trust() {
        let unknown = raw("ptj2.", r#"{"url":"https://h","code":"c","trust":"dane"}"#);
        let e = JoinCode::decode(&unknown).unwrap_err().to_string();
        assert!(e.contains("upgrade pooltime"), "{e}");
        let both = raw(
            "ptj2.",
            r#"{"url":"https://h","fingerprint":"ff","code":"c","trust":"system"}"#,
        );
        assert!(JoinCode::decode(&both).is_err());
        let none = raw("ptj2.", r#"{"url":"https://h","code":"c"}"#);
        assert!(JoinCode::decode(&none).is_err());
        let http = raw("ptj2.", r#"{"url":"http://h","code":"c","trust":"system"}"#);
        assert!(JoinCode::decode(&http).is_err());
        let future = raw("ptj3.", r#"{}"#);
        let e = JoinCode::decode(&future).unwrap_err().to_string();
        assert!(e.contains("newer pooltime"), "{e}");
    }

    #[test]
    fn redeem_gives_a_token_that_verifies_with_its_role() {
        let (_d, a) = auth();
        let (token, p) = a.redeem(&make(&a, Role::Admin, "alex")).unwrap();
        assert_eq!(p.role, Role::Admin);
        assert_eq!(a.verify(&token), Some(p));
        assert_eq!(a.verify("nope"), None);
        assert!(a.token_exists(&token));
    }

    #[test]
    fn a_code_is_single_use() {
        let (_d, a) = auth();
        let code = make(&a, Role::Machine, "mini");
        a.redeem(&code).unwrap();
        assert!(a.redeem(&code).is_err());
    }

    #[test]
    fn an_expired_code_is_refused() {
        let (_d, a) = auth();
        let code = make(&a, Role::Machine, "mini");
        assert!(a.redeem_at(&code, now_secs() + 601).is_err());
        assert!(a.redeem_at(&code, now_secs()).is_ok());
    }

    #[test]
    fn unknown_code_and_bad_name_are_refused() {
        let (_d, a) = auth();
        assert!(a.redeem("0123").is_err());
        assert!(a
            .create_join_code(Role::View, "a b", JOIN_TTL, "u", CodeTrust::Pinned("f"))
            .is_err());
    }

    #[test]
    fn roles_view_includes_nothing_but_admin_includes_view() {
        assert!(Role::Admin.allows(Role::View));
        assert!(!Role::Admin.allows(Role::Machine));
        assert!(!Role::View.allows(Role::Machine));
        assert!(!Role::Machine.allows(Role::View));
        assert!(!Role::View.allows(Role::Admin));
    }

    #[test]
    fn a_pending_setup_is_found_until_its_code_is_used_or_expires() {
        let (_d, a) = auth();
        let code = a
            .create_join_code_with(
                Role::Machine,
                "mini",
                JOIN_TTL,
                "https://fleet.example.lan:3470",
                CodeTrust::Pinned("f00d"),
                Some(r#"{"gui":true}"#),
            )
            .unwrap();
        let secret = code_of(&code);
        let p = a.pending_setup(&secret).unwrap();
        assert_eq!(p.name, "mini");
        assert_eq!(p.join_code, code, "the same code, rebuilt");
        assert_eq!(p.setup.as_deref(), Some(r#"{"gui":true}"#));
        assert!(!p.system);
        assert!(!format!("{p:?}").contains(&secret));
        // Looking it up doesn't use it.
        assert!(a.pending_setup(&secret).is_some());
        let now = now_secs();
        assert!(a.pending_setup_at(&secret, now + 601).is_none(), "expired");
        assert!(a.pending_setup("0123").is_none());
        a.redeem(&secret).unwrap();
        assert!(a.pending_setup(&secret).is_none(), "used");
        // A view's code, or one made without a URL kept (an older server), has no script.
        let view = make(&a, Role::View, "laptop");
        assert!(a.pending_setup(&view).is_none());
        a.conn()
            .execute("UPDATE join_codes SET url = NULL", [])
            .unwrap();
        let older = a
            .create_join_code(
                Role::Machine,
                "m2",
                JOIN_TTL,
                "https://fleet.example.com",
                CodeTrust::System,
            )
            .unwrap();
        let older_secret = code_of(&older);
        a.conn()
            .execute("UPDATE join_codes SET url = NULL", [])
            .unwrap();
        assert!(a.pending_setup(&older_secret).is_none());
        // A system-trust code comes back as one.
        let sys = a
            .create_join_code(
                Role::Machine,
                "m3",
                JOIN_TTL,
                "https://fleet.example.com",
                CodeTrust::System,
            )
            .unwrap();
        let p = a.pending_setup(&code_of(&sys)).unwrap();
        assert!(p.system);
        assert_eq!(p.join_code, sys);
    }

    #[test]
    fn join_hosts_are_remembered_newest_first() {
        let (_d, a) = auth();
        assert!(a.join_hosts().unwrap().is_empty());
        a.record_join_host("fleet.example.com").unwrap();
        a.record_join_host("10.0.0.5:3470").unwrap();
        a.record_join_host("fleet.example.com").unwrap();
        let hosts = a.join_hosts().unwrap();
        assert_eq!(hosts.len(), 2);
        assert!(hosts.contains(&"10.0.0.5:3470".to_string()));
    }

    #[test]
    fn promote_turns_a_view_token_into_an_admin_token_in_place() {
        let (_d, a) = auth();
        assert!(a.promote("laptop").is_err(), "no view yet");
        let (token, _) = a.redeem(&make(&a, Role::View, "laptop")).unwrap();
        a.push_register(
            &principal(Role::View, "laptop"),
            "push-1",
            Platform::Ios,
            None,
        )
        .unwrap();
        a.promote("laptop").unwrap();
        assert_eq!(a.verify(&token).map(|p| p.role), Some(Role::Admin));
        assert_eq!(a.push_count(&principal(Role::Admin, "laptop")).unwrap(), 1);
        let err = a.promote("laptop").unwrap_err().to_string();
        assert!(err.contains("already an admin"), "{err}");
        // Revoking takes the promoted token away like any other.
        assert!(a.revoke("laptop").unwrap());
        assert_eq!(a.verify(&token), None);
        assert!(a.promote("laptop").is_err());
    }

    #[test]
    fn revoked_tokens_and_unused_codes_are_refused() {
        let (_d, a) = auth();
        let (token, _) = a.redeem(&make(&a, Role::View, "laptop")).unwrap();
        let pending = make(&a, Role::View, "laptop");
        assert!(a.revoke("laptop").unwrap());
        assert_eq!(a.verify(&token), None);
        assert!(a.redeem(&pending).is_err());
        assert!(!a.revoke("laptop").unwrap());
        let rows = a.list().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].revoked_at.is_some());
    }

    #[test]
    fn rejoining_a_name_replaces_the_old_token() {
        let (_d, a) = auth();
        let (old, _) = a.redeem(&make(&a, Role::Machine, "mini")).unwrap();
        let (new, _) = a.redeem(&make(&a, Role::Machine, "mini")).unwrap();
        assert_eq!(a.verify(&old), None);
        assert!(a.verify(&new).is_some());
    }

    #[test]
    fn rejoining_a_name_under_another_role_keeps_the_old_token() {
        let (_d, a) = auth();
        let (machine, _) = a.redeem(&make(&a, Role::Machine, "mini")).unwrap();
        let (view, _) = a.redeem(&make(&a, Role::View, "mini")).unwrap();
        assert_eq!(a.verify(&machine).map(|p| p.role), Some(Role::Machine));
        assert_eq!(a.verify(&view).map(|p| p.role), Some(Role::View));
    }

    #[test]
    fn revoke_with_a_role_leaves_the_other_roles_of_the_name() {
        let (_d, a) = auth();
        let (machine, _) = a.redeem(&make(&a, Role::Machine, "mini")).unwrap();
        let key = a.issue_proxy_key("mini").unwrap();
        let (view, _) = a.redeem(&make(&a, Role::View, "mini")).unwrap();
        let pending_view = make(&a, Role::View, "mini");
        assert_eq!(
            a.revoke_roles("mini", Some(Role::Machine)).unwrap(),
            (vec![Role::Machine], 0)
        );
        assert_eq!(a.verify(&machine), None);
        assert_eq!(a.proxy_key_owner(&key), None);
        assert!(a.verify(&view).is_some());
        assert!(a
            .revoke_roles("mini", Some(Role::Admin))
            .unwrap()
            .0
            .is_empty());
        assert!(a.verify(&view).is_some());
        assert!(a.redeem(&pending_view).is_ok());
        let (_, _) = a.redeem(&make(&a, Role::Admin, "mini")).unwrap();
        assert_eq!(
            a.revoke_roles("mini", None).unwrap(),
            (vec![Role::Admin, Role::View], 0)
        );
        let unused = make(&a, Role::View, "mini");
        assert_eq!(a.revoke_roles("mini", None).unwrap(), (vec![], 1));
        assert!(a.redeem(&unused).is_err());
    }

    #[test]
    fn a_proxy_key_names_its_machine_until_replaced_or_revoked() {
        let (_d, a) = auth();
        let old = a.issue_proxy_key("mini").unwrap();
        assert_eq!(a.proxy_key_owner(&old).as_deref(), Some("mini"));
        let new = a.issue_proxy_key("mini").unwrap();
        assert_eq!(a.proxy_key_owner(&old), None);
        assert_eq!(a.proxy_key_owner(&new).as_deref(), Some("mini"));
        a.revoke("mini").unwrap();
        assert_eq!(a.proxy_key_owner(&new), None);
        assert_eq!(a.proxy_key_owner("nope"), None);
    }

    fn principal(role: Role, name: &str) -> Principal {
        Principal {
            role,
            name: name.into(),
        }
    }

    #[test]
    fn push_tokens_upsert_cap_and_move_between_views() {
        let (_d, a) = auth();
        let phone = principal(Role::View, "phone");
        let tab = principal(Role::Admin, "tab");
        for i in 0..12 {
            a.push_register(&phone, &format!("tok-{i}"), Platform::Android, None)
                .unwrap();
        }
        assert_eq!(a.push_count(&phone).unwrap(), 10);
        let toks: Vec<String> = a
            .push_tokens(Some("phone"))
            .unwrap()
            .into_iter()
            .map(|t| t.token)
            .collect();
        assert_eq!(
            toks.first().map(String::as_str),
            Some("tok-2"),
            "oldest dropped"
        );
        // Re-registering refreshes it, so the next overflow drops another.
        a.push_register(&phone, "tok-2", Platform::Ios, None)
            .unwrap();
        a.push_register(&phone, "tok-new", Platform::Android, None)
            .unwrap();
        let toks = a.push_tokens(Some("phone")).unwrap();
        assert!(toks
            .iter()
            .any(|t| t.token == "tok-2" && t.platform == Platform::Ios));
        assert!(!toks.iter().any(|t| t.token == "tok-3"));
        // The same device under another view moves.
        a.push_register(&tab, "tok-2", Platform::Ios, None).unwrap();
        assert_eq!(a.push_count(&phone).unwrap(), 9);
        assert_eq!(a.push_count(&tab).unwrap(), 1);
        assert_eq!(a.push_count_all().unwrap(), 10, "every view's devices");
        // Unregister only touches one's own; dropping touches anyone's.
        a.push_unregister(&phone, "tok-2").unwrap();
        assert_eq!(a.push_count(&tab).unwrap(), 1);
        a.push_drop("tok-2").unwrap();
        assert_eq!(a.push_count(&tab).unwrap(), 0);
        assert!(!format!("{:?}", toks[0]).contains("tok-"));
    }

    #[test]
    fn register_without_prefs_is_legacy() {
        let (_d, a) = auth();
        let phone = principal(Role::View, "phone");
        a.push_register(&phone, "t1", Platform::Android, None)
            .unwrap();
        assert_eq!(a.push_tokens(None).unwrap()[0].prefs, None);
        // Re-registering without prefs (the old app again) forgets any it had.
        let prefs = PushPrefs::default();
        a.push_register(&phone, "t1", Platform::Android, Some(&prefs))
            .unwrap();
        a.push_register(&phone, "t1", Platform::Android, None)
            .unwrap();
        assert_eq!(a.push_tokens(None).unwrap()[0].prefs, None);
    }

    #[test]
    fn register_with_prefs_stores_them() {
        let (_d, a) = auth();
        let phone = principal(Role::View, "phone");
        let prefs = PushPrefs {
            finished: false,
            reminder_minutes: 30,
            ..PushPrefs::default()
        };
        a.push_register(&phone, "t1", Platform::Ios, Some(&prefs))
            .unwrap();
        a.push_register(&phone, "t2", Platform::Android, None)
            .unwrap();
        let toks = a.push_tokens(None).unwrap();
        assert_eq!(toks[0].prefs, Some(prefs));
        assert_eq!(toks[1].prefs, None);
        // Updating needs the device to be this view's.
        let quiet = PushPrefs {
            reminders: false,
            ..prefs
        };
        let other = principal(Role::View, "tablet");
        assert!(!a.push_set_prefs(&other, "t1", &quiet).unwrap());
        assert!(!a.push_set_prefs(&phone, "nope", &quiet).unwrap());
        assert!(a.push_set_prefs(&phone, "t1", &quiet).unwrap());
        assert_eq!(a.push_tokens(None).unwrap()[0].prefs, Some(quiet));
    }

    #[test]
    fn an_old_push_table_gains_the_prefs_column() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("fleet.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE push_tokens (token TEXT PRIMARY KEY, name TEXT NOT NULL,
                 role TEXT NOT NULL, platform TEXT NOT NULL, created_at INTEGER NOT NULL);
                 INSERT INTO push_tokens VALUES ('old', 'phone', 'view', 'android', 1);",
            )
            .unwrap();
        }
        let a = FleetAuth::open(&path).unwrap();
        let toks = a.push_tokens(None).unwrap();
        assert_eq!((toks[0].token.as_str(), toks[0].prefs), ("old", None));
        drop(a);
        // Opening again is fine.
        FleetAuth::open(&path).unwrap();
    }

    #[test]
    fn revoking_or_rejoining_a_view_drops_its_push_tokens() {
        let (_d, a) = auth();
        let (_, phone) = a.redeem(&make(&a, Role::View, "phone")).unwrap();
        let (_, mini) = a.redeem(&make(&a, Role::Machine, "phone")).unwrap();
        a.push_register(&phone, "t1", Platform::Android, None)
            .unwrap();
        a.revoke_roles("phone", Some(Role::Machine)).unwrap();
        assert_eq!(
            a.push_count(&phone).unwrap(),
            1,
            "a machine revoke keeps them"
        );
        let _ = mini;
        a.redeem(&make(&a, Role::View, "phone")).unwrap();
        assert_eq!(
            a.push_count(&phone).unwrap(),
            0,
            "rejoining replaces the device"
        );
        a.push_register(&phone, "t2", Platform::Android, None)
            .unwrap();
        a.revoke("phone").unwrap();
        assert!(a.push_tokens(None).unwrap().is_empty());
    }

    #[test]
    fn pending_codes_list_unused_ones() {
        let (_d, a) = auth();
        make(&a, Role::Machine, "one");
        let used = make(&a, Role::Machine, "two");
        a.redeem(&used).unwrap();
        let p = a.pending_codes().unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].name, "one");
    }
}
