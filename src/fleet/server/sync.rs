//! Config bundles and secrets the server keeps for its agents (`sync.db` beside `fleet.db`).
//!
//! A bundle is a profile's Claude Code config as files (`config/settings.json`, `memory/…`). Every
//! accepted write gets the next value of one counter (`seq`), so an agent asks for what changed
//! since the last write it saw. A write made from an older copy than the server's is a conflict:
//! the newer edit wins and the loser is kept as a file under `sync-conflicts/`. Every overwrite
//! and deletion keeps the copy it replaced (the last [`HISTORY_KEEP`] per file), so
//! `pooltime server sync restore` can bring one back. Secrets are environment values handed to
//! machines; nothing here logs a body or a secret value.

use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, Connection, OptionalExtension};

use crate::fleet::proto::{SyncChange, SyncFile, SyncIndex, SyncOutcome};
use crate::fleet::sync::{self as rules, MAX_FILE_BYTES};

pub const DB_FILE: &str = "sync.db";
pub const CONFLICTS_DIR: &str = "sync-conflicts";
/// Earlier copies kept per file, overwritten or deleted ones alike.
pub const HISTORY_KEEP: i64 = 10;
/// A profile's live files, at most, in bytes and in number: a push past either is refused.
pub const MAX_PROFILE_BYTES: u64 = 50 << 20;
pub const MAX_PROFILE_FILES: u64 = 20_000;
/// Conflict copies, deleted files' bodies and their history are dropped after this long.
pub const KEEP_DELETED_MS: u64 = 30 * 24 * 3600 * 1000;
/// How often old conflict copies and deleted bodies are looked for (on a push).
const PRUNE_EVERY_MS: u64 = 3600 * 1000;
/// Files in one answer to a pull, at most (and about this many bytes of bodies).
pub const PAGE_FILES: usize = 1000;
const PAGE_BYTES: usize = 16 << 20;

/// Cheap to clone.
#[derive(Clone)]
pub struct SyncStore {
    conn: Arc<Mutex<Connection>>,
    conflicts: PathBuf,
    /// [`MAX_PROFILE_BYTES`] and [`MAX_PROFILE_FILES`] (smaller in tests).
    limits: (u64, u64),
    last_prune: Arc<AtomicU64>,
    copies: Arc<AtomicU64>,
}

/// One earlier (or the current) copy of a file, for `pooltime server sync restore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub seq: u64,
    pub edited_ms: u64,
    pub machine: String,
    pub deleted: bool,
    pub bytes: u64,
    pub current: bool,
}

/// A secret's name, when it was last set and which machines get it (never its value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRow {
    pub name: String,
    pub updated_ms: u64,
    /// The machines it is handed to; empty: every machine.
    pub machines: Vec<String>,
    /// Where it came from: `Some((machine, tool))` for a sign-in a machine's agent adopted
    /// (`pooltime agent credentials adopt`), `None` for one an admin set.
    pub adopted: Option<(String, String)>,
}

/// What [`SyncStore::adopt_secrets`] did with each name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdoptedSecrets {
    /// Stored (new, or a different value).
    pub changed: Vec<String>,
    /// Already held this value from this machine and tool: nothing written.
    pub unchanged: Vec<String>,
    /// Left as the owner chose: set by an admin, or an adopted value an admin removed (until the
    /// machine publishes a different one, a new sign-in).
    pub kept: Vec<String>,
}

/// A profile's bundle in numbers, for `pooltime server sync`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSummary {
    pub profile: String,
    pub files: u64,
    pub deleted: u64,
    pub last_ms: u64,
    pub last_machine: String,
}

impl SyncStore {
    /// Open (or make) `sync.db` in `fleet_dir`, 0600, conflict copies beside it.
    pub fn open(fleet_dir: &Path) -> anyhow::Result<SyncStore> {
        crate::fsutil::create_private_dir(fleet_dir)
            .with_context(|| format!("create {}", fleet_dir.display()))?;
        let db = fleet_dir.join(DB_FILE);
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&db)
            .with_context(|| format!("create {}", db.display()))?;
        let conn = Connection::open(&db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // Removed secrets and logins are overwritten, not left in the file's free pages.
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sync_files (
                 profile TEXT NOT NULL,
                 path TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 sha256 TEXT NOT NULL,
                 edited_ms INTEGER NOT NULL,
                 machine TEXT NOT NULL,
                 exec INTEGER NOT NULL,
                 deleted INTEGER NOT NULL,
                 body BLOB NOT NULL,
                 stored_ms INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (profile, path)
             );
             CREATE INDEX IF NOT EXISTS sync_files_seq ON sync_files (profile, seq);
             CREATE TABLE IF NOT EXISTS sync_history (
                 profile TEXT NOT NULL,
                 path TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 sha256 TEXT NOT NULL,
                 edited_ms INTEGER NOT NULL,
                 machine TEXT NOT NULL,
                 exec INTEGER NOT NULL,
                 deleted INTEGER NOT NULL,
                 body BLOB NOT NULL,
                 replaced_ms INTEGER NOT NULL,
                 PRIMARY KEY (profile, path, seq)
             );
             CREATE TABLE IF NOT EXISTS sync_meta (k TEXT PRIMARY KEY, v INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS secrets (
                 name TEXT PRIMARY KEY,
                 value TEXT NOT NULL,
                 updated_ms INTEGER NOT NULL,
                 machines TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS secret_adopters (
                 machine TEXT PRIMARY KEY,
                 since_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS secret_withdrawn (
                 name TEXT PRIMARY KEY,
                 digest TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS secrets_login (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 client_id TEXT NOT NULL,
                 client_secret TEXT NOT NULL,
                 password TEXT NOT NULL,
                 updated_ms INTEGER NOT NULL,
                 source TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS secrets_login_fetches (
                 machine TEXT PRIMARY KEY,
                 updated_ms INTEGER NOT NULL
             );",
        )?;
        // A store made before secrets could be limited to machines.
        let has_machines = conn.prepare("SELECT machines FROM secrets LIMIT 0").is_ok();
        if !has_machines {
            conn.execute_batch("ALTER TABLE secrets ADD COLUMN machines TEXT NOT NULL DEFAULT ''")?;
        }
        // A store made before machines could adopt sign-ins into secrets.
        // Each column on its own, so a start stopped between the two still adds the second.
        for col in ["source", "tool"] {
            if conn
                .prepare(&format!("SELECT {col} FROM secrets LIMIT 0"))
                .is_err()
            {
                conn.execute_batch(&format!(
                    "ALTER TABLE secrets ADD COLUMN {col} TEXT NOT NULL DEFAULT ''"
                ))?;
            }
        }
        Ok(SyncStore {
            conn: Arc::new(Mutex::new(conn)),
            conflicts: fleet_dir.join(CONFLICTS_DIR),
            limits: (MAX_PROFILE_BYTES, MAX_PROFILE_FILES),
            last_prune: Arc::new(AtomicU64::new(0)),
            copies: Arc::new(AtomicU64::new(0)),
        })
    }

    #[cfg(test)]
    fn with_limits(mut self, bytes: u64, files: u64) -> SyncStore {
        self.limits = (bytes, files);
        self
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Machine `old` is `new` now: its files, the secrets it gets and those it published.
    pub fn rename_machine(&self, old: &str, new: &str) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        super::rename::rename_rows(&tx, old, new)?;
        // Its own folder: it publishes that again under its new name.
        let mut seq = current_seq(&tx)?;
        let own: Vec<(String, String)> = tx
            .prepare("SELECT profile, path FROM sync_files WHERE deleted = 0 AND substr(path, 1, 9) = 'machines/'")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (profile, path) in own {
            if rules::machine_of(&path) == Some(old) {
                seq += 1;
                tx.execute(
                    "UPDATE sync_files SET deleted = 1, seq = ?3 WHERE profile = ?1 AND path = ?2",
                    params![profile, path, seq as i64],
                )?;
            }
        }
        tx.execute("UPDATE sync_meta SET v = ?1 WHERE k = 'seq'", [seq as i64])?;
        for table in ["secrets", "secrets_login"] {
            tx.execute(
                &format!("UPDATE {table} SET source = ?2 WHERE source = ?1"),
                [old, new],
            )?;
        }
        tx.execute(
            "UPDATE secrets
             SET machines = trim(replace(',' || machines || ',', ',' || ?1 || ',', ',' || ?2 || ','), ',')
             WHERE instr(',' || machines || ',', ',' || ?1 || ',') > 0",
            [old, new],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Files of `profile` written after `since`, bodies included, oldest first: at most `limit`
    /// (0: [`PAGE_FILES`]) and about 16 MiB. With `more`, `seq` is the last file's and the
    /// rest comes from asking again since it.
    pub fn since(&self, profile: &str, since: u64, limit: usize) -> anyhow::Result<SyncIndex> {
        let limit = if limit == 0 {
            PAGE_FILES
        } else {
            limit.min(PAGE_FILES)
        };
        let conn = self.conn();
        let seq = current_seq(&conn)?;
        let mut stmt = conn.prepare(
            "SELECT path, seq, sha256, edited_ms, machine, exec, deleted, body FROM sync_files
             WHERE profile = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
        )?;
        let mut rows = stmt.query(params![profile, since as i64, (limit + 1) as i64])?;
        let mut files = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        while let Some(r) = rows.next()? {
            if files.len() == limit || (bytes >= PAGE_BYTES && !files.is_empty()) {
                more = true;
                break;
            }
            let f = row_file(r)?;
            bytes += f.body.len();
            files.push(f);
        }
        let seq = match (more, files.last()) {
            (true, Some(last)) => last.seq,
            _ => seq,
        };
        Ok(SyncIndex { seq, files, more })
    }

    /// Apply `changes` from `machine` in one transaction, one outcome each.
    pub fn push(
        &self,
        profile: &str,
        machine: &str,
        changes: &[SyncChange],
        now_ms: u64,
    ) -> anyhow::Result<Vec<SyncOutcome>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut out = Vec::with_capacity(changes.len());
        let mut copies: Vec<(String, Vec<u8>)> = Vec::new();
        let mut size: (u64, u64) = tx.query_row(
            "SELECT COALESCE(SUM(LENGTH(body)), 0), COUNT(*) FROM sync_files
             WHERE profile = ?1 AND deleted = 0",
            params![profile],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
        )?;
        for c in changes {
            out.push(self.push_one(&tx, profile, machine, c, now_ms, &mut copies, &mut size)?);
        }
        tx.commit()?;
        drop(conn);
        // Conflict copies once the writes stand, each under a name of its own. (A copy the
        // incoming write replaced is in the file's history too.)
        for (rel, body) in &copies {
            let at = self.conflicts.join(profile).join(rel);
            let written = at
                .parent()
                .map_or(Ok(()), crate::fsutil::create_private_dir)
                .and_then(|_| crate::fsutil::atomic_write(&at, body, 0o600));
            if let Err(e) = written {
                tracing::warn!("config sync: keeping a conflict copy: {e:#}");
            }
        }
        if now_ms.saturating_sub(self.last_prune.load(Ordering::Relaxed)) >= PRUNE_EVERY_MS {
            self.last_prune.store(now_ms, Ordering::Relaxed);
            if let Err(e) = self.prune(now_ms) {
                tracing::warn!("config sync: pruning: {e:#}");
            }
        }
        Ok(out)
    }

    /// Drop what is older than [`KEEP_DELETED_MS`]: conflict copies, deleted files' bodies
    /// (the tombstone stays, so agents still see the deletion) and deleted files' history.
    pub fn prune(&self, now_ms: u64) -> anyhow::Result<()> {
        let cutoff = now_ms.saturating_sub(KEEP_DELETED_MS) as i64;
        {
            let conn = self.conn();
            conn.execute(
                "DELETE FROM sync_history WHERE replaced_ms < ?1 AND EXISTS (
                     SELECT 1 FROM sync_files f WHERE f.profile = sync_history.profile
                       AND f.path = sync_history.path AND f.deleted = 1)",
                params![cutoff],
            )?;
            conn.execute(
                "UPDATE sync_files SET body = x'' WHERE deleted = 1 AND stored_ms < ?1
                   AND LENGTH(body) > 0",
                params![cutoff],
            )?;
        }
        let mut files = Vec::new();
        walk(&self.conflicts, &self.conflicts, &mut files);
        let cutoff = std::time::UNIX_EPOCH + Duration::from_millis(cutoff.max(0) as u64);
        for rel in files {
            let p = self.conflicts.join(rel);
            let old = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t < cutoff);
            if old {
                let _ = std::fs::remove_file(&p);
            }
        }
        Ok(())
    }

    /// The copies of `profile`'s `path` the store has, newest first: the current one, then the
    /// earlier ones kept.
    pub fn versions(&self, profile: &str, path: &str) -> anyhow::Result<Vec<Version>> {
        let conn = self.conn();
        let mut out = Vec::new();
        let row = |r: &rusqlite::Row<'_>, current: bool| -> rusqlite::Result<Version> {
            Ok(Version {
                seq: r.get::<_, i64>(0)? as u64,
                edited_ms: r.get::<_, i64>(1)? as u64,
                machine: r.get(2)?,
                deleted: r.get(3)?,
                bytes: r.get::<_, i64>(4)? as u64,
                current,
            })
        };
        if let Some(v) = conn
            .query_row(
                "SELECT seq, edited_ms, machine, deleted, LENGTH(body) FROM sync_files
                 WHERE profile = ?1 AND path = ?2",
                params![profile, path],
                |r| row(r, true),
            )
            .optional()?
        {
            out.push(v);
        }
        let mut stmt = conn.prepare(
            "SELECT seq, edited_ms, machine, deleted, LENGTH(body) FROM sync_history
             WHERE profile = ?1 AND path = ?2 ORDER BY seq DESC",
        )?;
        for v in stmt.query_map(params![profile, path], |r| row(r, false))? {
            out.push(v?);
        }
        Ok(out)
    }

    /// Bring back every file of `profile` deleted at or after `since_ms` (server time), each
    /// with its last content, as new writes. The paths and their new `seq`s.
    pub fn restore_deleted_since(
        &self,
        profile: &str,
        since_ms: u64,
        now_ms: u64,
    ) -> anyhow::Result<Vec<(String, u64)>> {
        let gone: Vec<(String, u64)> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT path, seq FROM sync_files WHERE profile = ?1 AND deleted = 1
                   AND stored_ms >= ?2 AND LENGTH(body) > 0 ORDER BY path",
            )?;
            let rows = stmt
                .query_map(params![profile, since_ms as i64], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let mut out = Vec::new();
        for (path, seq) in gone {
            let new = self.restore(profile, &path, seq, now_ms)?;
            out.push((path, new));
        }
        Ok(out)
    }

    /// Make the copy of `path` written at `seq` (an earlier one, or a deleted file's last
    /// content) the current one again, as a new write every machine takes. The new `seq`.
    pub fn restore(&self, profile: &str, path: &str, seq: u64, now_ms: u64) -> anyhow::Result<u64> {
        let found: Option<(Vec<u8>, bool, bool)> = {
            let conn = self.conn();
            let q = |sql: &str| {
                conn.query_row(sql, params![profile, path, seq as i64], |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, bool>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                })
                .optional()
            };
            match q("SELECT body, exec, deleted FROM sync_history
                     WHERE profile = ?1 AND path = ?2 AND seq = ?3")?
            {
                Some(v) => Some(v),
                None => q("SELECT body, exec, deleted FROM sync_files
                           WHERE profile = ?1 AND path = ?2 AND seq = ?3")?,
            }
        };
        let Some((body, exec, deleted)) = found else {
            anyhow::bail!("{path} has no copy written at {seq} (see the list without --version)");
        };
        anyhow::ensure!(
            !(deleted && body.is_empty()),
            "that copy's content is gone (a deleted file's content is kept for 30 days)"
        );
        let base = self
            .versions(profile, path)?
            .into_iter()
            .find(|v| v.current)
            .map_or(0, |v| v.seq);
        let change = SyncChange {
            path: path.to_owned(),
            base_seq: base,
            sha256: rules::sha256_hex(&body),
            edited_ms: now_ms,
            exec,
            deleted: false,
            body: rules::encode(&body),
            force: true,
        };
        match self.push(profile, RESTORED_BY, &[change], now_ms)?.pop() {
            Some(SyncOutcome::Accepted { seq, .. } | SyncOutcome::Won { seq, .. }) => Ok(seq),
            Some(SyncOutcome::Merged { current, .. }) => Ok(current.seq),
            Some(SyncOutcome::Refused { reason, .. }) => anyhow::bail!("{path}: {reason}"),
            other => anyhow::bail!("{path}: not restored ({other:?})"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_one(
        &self,
        tx: &rusqlite::Transaction<'_>,
        profile: &str,
        machine: &str,
        c: &SyncChange,
        now_ms: u64,
        copies: &mut Vec<(String, Vec<u8>)>,
        size: &mut (u64, u64),
    ) -> anyhow::Result<SyncOutcome> {
        let refuse = |reason: &str| SyncOutcome::Refused {
            path: c.path.clone(),
            reason: reason.to_owned(),
        };
        if !rules::valid_path(&c.path) {
            return Ok(refuse("not a bundle path"));
        }
        if rules::machine_of(&c.path).is_some_and(|m| m != machine) {
            return Ok(refuse("another machine's folder"));
        }
        let body = if c.deleted {
            Vec::new()
        } else {
            match rules::decode(&c.body) {
                Ok(b) => b,
                Err(_) => return Ok(refuse("body is not base64")),
            }
        };
        if body.len() > MAX_FILE_BYTES {
            return Ok(refuse("over 1 MiB"));
        }
        if !c.deleted && rules::sha256_hex(&body) != c.sha256 {
            return Ok(refuse("sha256 does not match the body"));
        }
        let current: Option<(SyncFile, Vec<u8>)> = tx
            .query_row(
                "SELECT path, seq, sha256, edited_ms, machine, exec, deleted, body FROM sync_files
                 WHERE profile = ?1 AND path = ?2",
                params![profile, c.path],
                |r| {
                    let f = row_file(r)?;
                    let raw: Vec<u8> = r.get(7)?;
                    Ok((f, raw))
                },
            )
            .optional()?;
        let cur_seq = current.as_ref().map_or(0, |(f, _)| f.seq);
        // An edit time from a clock ahead of the server's counts as now.
        let edited_ms = c.edited_ms.min(now_ms);
        let same = current.as_ref().is_some_and(|(f, _)| {
            f.deleted == c.deleted && (c.deleted || (f.sha256 == c.sha256 && f.exec == c.exec))
        });
        if same {
            return Ok(SyncOutcome::Accepted {
                path: c.path.clone(),
                seq: cur_seq,
            });
        }
        // A deletion of a file the server never had (or already deleted) stores nothing.
        if c.deleted && current.as_ref().is_none_or(|(f, _)| f.deleted) {
            return Ok(SyncOutcome::Accepted {
                path: c.path.clone(),
                seq: cur_seq,
            });
        }
        // The profile's live size after this write: over a limit, it is refused.
        let cur_live = current
            .as_ref()
            .filter(|(f, _)| !f.deleted)
            .map(|(_, raw)| raw.len() as u64);
        let after = if c.deleted {
            (
                size.0.saturating_sub(cur_live.unwrap_or(0)),
                size.1.saturating_sub(u64::from(cur_live.is_some())),
            )
        } else {
            (
                size.0.saturating_sub(cur_live.unwrap_or(0)) + body.len() as u64,
                size.1 + u64::from(cur_live.is_none()),
            )
        };
        if !c.deleted && (after.0 > self.limits.0 || after.1 > self.limits.1) {
            return Ok(refuse(&format!(
                "the profile's files would pass the server's limit ({} MiB, {} files)",
                self.limits.0 >> 20,
                self.limits.1
            )));
        }
        // `over`: store this body instead of the change's (a merge).
        let write = |tx: &rusqlite::Transaction<'_>, over: Option<&[u8]>| -> anyhow::Result<u64> {
            let seq = current_seq(tx)? + 1;
            // The copy being replaced goes into the file's history.
            if let Some((f, raw)) = current.as_ref() {
                tx.execute(
                    "INSERT OR REPLACE INTO sync_history
                       (profile, path, seq, sha256, edited_ms, machine, exec, deleted, body,
                        replaced_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        profile,
                        c.path,
                        f.seq as i64,
                        f.sha256,
                        f.edited_ms as i64,
                        f.machine,
                        f.exec,
                        f.deleted,
                        raw,
                        now_ms as i64
                    ],
                )?;
                tx.execute(
                    "DELETE FROM sync_history WHERE profile = ?1 AND path = ?2 AND seq NOT IN (
                         SELECT seq FROM sync_history WHERE profile = ?1 AND path = ?2
                         ORDER BY seq DESC LIMIT ?3)",
                    params![profile, c.path, HISTORY_KEEP],
                )?;
            }
            tx.execute(
                "INSERT INTO sync_meta (k, v) VALUES ('seq', ?1)
                 ON CONFLICT (k) DO UPDATE SET v = excluded.v",
                params![seq as i64],
            )?;
            // A tombstone keeps the last body, so a deletion can be undone from the store.
            let (sha, stored): (String, Vec<u8>) = if let Some(b) = over {
                (rules::sha256_hex(b), b.to_vec())
            } else if c.deleted {
                current
                    .as_ref()
                    .map(|(f, raw)| (f.sha256.clone(), raw.clone()))
                    .unwrap_or_default()
            } else {
                (c.sha256.clone(), body.clone())
            };
            tx.execute(
                "INSERT INTO sync_files
                   (profile, path, seq, sha256, edited_ms, machine, exec, deleted, body,
                    stored_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (profile, path) DO UPDATE SET
                   seq = excluded.seq, sha256 = excluded.sha256, edited_ms = excluded.edited_ms,
                   machine = excluded.machine, exec = excluded.exec, deleted = excluded.deleted,
                   body = excluded.body, stored_ms = excluded.stored_ms",
                params![
                    profile,
                    c.path,
                    seq as i64,
                    sha,
                    edited_ms as i64,
                    machine,
                    c.exec,
                    c.deleted,
                    stored,
                    now_ms as i64
                ],
            )?;
            Ok(seq)
        };
        let Some((cur, cur_body)) = current.as_ref().filter(|_| c.base_seq != cur_seq) else {
            // Made from the server's current copy (or the first copy of a new file).
            let seq = write(tx, None)?;
            *size = after;
            return Ok(SyncOutcome::Accepted {
                path: c.path.clone(),
                seq,
            });
        };
        // Concurrent writes: the newer edit wins (a tie keeps the server's copy) unless forced
        // (a seed's first contact, a restore). Edit times are capped at when the server got
        // them, so a machine whose clock runs ahead can't win every conflict.
        let incoming_wins = c.force || edited_ms > cur.edited_ms;
        // MCP servers written concurrently (two machines' first contact, a seed's) are merged by
        // server name rather than one set replacing the other: nothing a machine has is lost.
        if c.path == MCP_PATH && !c.deleted && !cur.deleted {
            // The copy the pusher started from, if the store still has it.
            let base: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT body FROM sync_history
                     WHERE profile = ?1 AND path = ?2 AND seq = ?3 AND deleted = 0",
                    params![profile, c.path, c.base_seq as i64],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(merged) =
                rules::union_servers(cur_body, &body, incoming_wins, base.as_deref())
            {
                let seq = write(tx, Some(&merged))?;
                *size = (
                    size.0.saturating_sub(cur_body.len() as u64) + merged.len() as u64,
                    size.1,
                );
                let current = SyncFile {
                    path: c.path.clone(),
                    seq,
                    sha256: rules::sha256_hex(&merged),
                    edited_ms,
                    machine: machine.to_owned(),
                    exec: c.exec,
                    deleted: false,
                    body: rules::encode(&merged),
                };
                return Ok(SyncOutcome::Merged {
                    path: c.path.clone(),
                    current,
                });
            }
        }
        let n = self.copies.fetch_add(1, Ordering::Relaxed);
        let copy_name = |who: &str| {
            format!(
                "{}.{}.{}-{}{}",
                c.path,
                who,
                now_ms,
                n,
                if c.deleted && who == machine {
                    ".deleted"
                } else {
                    ""
                }
            )
        };
        if incoming_wins {
            let kept = copy_name(&cur.machine);
            if !cur.deleted {
                copies.push((kept.clone(), cur_body.clone()));
            }
            let seq = write(tx, None)?;
            *size = after;
            Ok(SyncOutcome::Won {
                path: c.path.clone(),
                seq,
                conflict: kept,
            })
        } else {
            let kept = copy_name(machine);
            if !c.deleted {
                copies.push((kept.clone(), body.clone()));
            }
            let mut current = cur.clone();
            current.body = if cur.deleted {
                String::new()
            } else {
                rules::encode(cur_body)
            };
            Ok(SyncOutcome::Lost {
                path: c.path.clone(),
                conflict: kept,
                current,
            })
        }
    }

    /// Profiles with a bundle, in numbers.
    pub fn summary(&self) -> anyhow::Result<Vec<ProfileSummary>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT profile, SUM(deleted = 0), SUM(deleted = 1), MAX(edited_ms),
                    (SELECT machine FROM sync_files f2 WHERE f2.profile = f.profile
                     ORDER BY seq DESC LIMIT 1)
             FROM sync_files f GROUP BY profile ORDER BY profile",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ProfileSummary {
                    profile: r.get(0)?,
                    files: r.get::<_, i64>(1)? as u64,
                    deleted: r.get::<_, i64>(2)? as u64,
                    last_ms: r.get::<_, i64>(3)? as u64,
                    last_machine: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Conflict copies of `profile` (paths relative to its conflicts folder), oldest first by
    /// name.
    pub fn conflicts(&self, profile: &str) -> Vec<String> {
        let root = self.conflicts.join(profile);
        let mut out = Vec::new();
        walk(&root, &root, &mut out);
        out.sort();
        out
    }

    pub fn conflicts_dir(&self) -> &Path {
        &self.conflicts
    }

    /// Set `name` to `value`, handed to `machines` only (empty: every machine).
    pub fn set_secret(
        &self,
        name: &str,
        value: &str,
        machines: &[String],
        now_ms: u64,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            rules::valid_secret_name(name),
            "a secret name is an environment variable name (A-Z, 0-9, _), not the pool's own key or endpoint, and not one that changes what programs run"
        );
        anyhow::ensure!(!value.is_empty(), "the value is empty");
        anyhow::ensure!(
            machines.iter().all(|m| !m.is_empty() && !m.contains(',')),
            "a machine name is empty or has a comma"
        );
        // An admin's value: no longer a machine's adopted sign-in.
        self.conn().execute(
            "DELETE FROM secret_withdrawn WHERE name = ?1",
            params![name],
        )?;
        self.conn().execute(
            "INSERT INTO secrets (name, value, updated_ms, machines, source, tool)
             VALUES (?1, ?2, ?3, ?4, '', '')
             ON CONFLICT (name) DO UPDATE SET value = excluded.value,
                                              updated_ms = excluded.updated_ms,
                                              machines = excluded.machines,
                                              source = '', tool = ''",
            params![name, value, now_ms as i64, machines.join(",")],
        )?;
        Ok(())
    }

    /// Store the sign-in `machine`'s agent read from `tool` (`values`: env name to value), as
    /// secrets every machine that takes secrets gets. A name holding this very value from this
    /// machine and tool is left alone (its time unchanged); one an admin set, or an adopted value
    /// an admin removed (until a different value comes, a new sign-in), is kept as the owner
    /// chose. The caller checks the machine may ([`SyncStore::may_adopt_secrets`]).
    pub fn adopt_secrets(
        &self,
        machine: &str,
        tool: &str,
        values: &std::collections::BTreeMap<String, String>,
        now_ms: u64,
    ) -> anyhow::Result<AdoptedSecrets> {
        for (name, value) in values {
            anyhow::ensure!(
                rules::valid_secret_name(name),
                "{name}: a secret name is an environment variable name (A-Z, 0-9, _), not the pool's own key or endpoint, and not one that changes what programs run"
            );
            anyhow::ensure!(!value.is_empty(), "{name}: the value is empty");
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut out = AdoptedSecrets::default();
        for (name, value) in values {
            let row: Option<(bool, String)> = tx
                .query_row(
                    "SELECT value = ?2 AND source = ?3 AND tool = ?4, source FROM secrets WHERE name = ?1",
                    params![name, value, machine, tool],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                Some((true, _)) => {
                    out.unchanged.push(name.clone());
                    continue;
                }
                // An admin's value: the owner's choice stands.
                Some((false, source)) if source.is_empty() => {
                    out.kept.push(name.clone());
                    continue;
                }
                _ => {}
            }
            let withdrawn: Option<String> = tx
                .query_row(
                    "SELECT digest FROM secret_withdrawn WHERE name = ?1",
                    params![name],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(d) = withdrawn {
                // Removed by an admin: not this same value again; a new sign-in is published.
                if d == crate::fleet::sync::sha256_hex(value.as_bytes()) {
                    out.kept.push(name.clone());
                    continue;
                }
                tx.execute(
                    "DELETE FROM secret_withdrawn WHERE name = ?1",
                    params![name],
                )?;
            }
            tx.execute(
                "INSERT INTO secrets (name, value, updated_ms, machines, source, tool)
                 VALUES (?1, ?2, ?3, '', ?4, ?5)
                 ON CONFLICT (name) DO UPDATE SET value = excluded.value,
                                                  updated_ms = excluded.updated_ms,
                                                  source = excluded.source,
                                                  tool = excluded.tool",
                params![name, value, now_ms as i64, machine, tool],
            )?;
            out.changed.push(name.clone());
        }
        tx.commit()?;
        Ok(out)
    }

    /// Let `machine` adopt sign-ins into the fleet's secrets
    /// (`pooltime server secret allow-adopt`), or (`on` false) no longer.
    pub fn allow_secret_adopter(
        &self,
        machine: &str,
        on: bool,
        now_ms: u64,
    ) -> anyhow::Result<bool> {
        let conn = self.conn();
        let n = if on {
            conn.execute(
                "INSERT OR IGNORE INTO secret_adopters (machine, since_ms) VALUES (?1, ?2)",
                params![machine, now_ms as i64],
            )?
        } else {
            conn.execute(
                "DELETE FROM secret_adopters WHERE machine = ?1",
                params![machine],
            )?
        };
        Ok(n > 0)
    }

    pub fn may_adopt_secrets(&self, machine: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM secret_adopters WHERE machine = ?1",
                params![machine],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The machines allowed to adopt sign-ins into secrets.
    pub fn secret_adopters(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT machine FROM secret_adopters ORDER BY machine")?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }

    /// Remove `name`. An adopted one is remembered as withdrawn, so the machine it came from
    /// doesn't publish that same value again (a new sign-in there does).
    pub fn remove_secret(&self, name: &str) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let adopted: Option<String> = tx
            .query_row(
                "SELECT value FROM secrets WHERE name = ?1 AND source != ''",
                params![name],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(v) = adopted {
            tx.execute(
                "INSERT INTO secret_withdrawn (name, digest) VALUES (?1, ?2)
                 ON CONFLICT (name) DO UPDATE SET digest = excluded.digest",
                params![name, crate::fleet::sync::sha256_hex(v.as_bytes())],
            )?;
        }
        let n = tx.execute("DELETE FROM secrets WHERE name = ?1", params![name])?;
        tx.commit()?;
        Ok(n > 0)
    }

    pub fn secret_names(&self) -> anyhow::Result<Vec<SecretRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT name, updated_ms, machines, source, tool FROM secrets ORDER BY name",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let source: String = r.get(3)?;
                Ok(SecretRow {
                    name: r.get(0)?,
                    updated_ms: r.get::<_, i64>(1)? as u64,
                    machines: split_machines(&r.get::<_, String>(2)?),
                    adopted: (!source.is_empty())
                        .then(|| Ok::<_, rusqlite::Error>((source, r.get(4)?)))
                        .transpose()?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The secrets `machine` gets, values included: only for the authenticated machine route.
    pub fn secrets_for(
        &self,
        machine: &str,
    ) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT name, value, machines FROM secrets")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .filter(|(_, _, m)| {
                let m = split_machines(m);
                m.is_empty() || m.iter().any(|x| x == machine)
            })
            .map(|(n, v, _)| (n, v))
            .collect())
    }
}

impl SyncStore {
    /// Set the fleet account's Bitwarden login every machine that takes it gets (`source`: the
    /// machine that shared it, empty for an admin). Whether it changed: the same login again
    /// writes nothing (its time stays).
    pub fn set_secrets_login(
        &self,
        login: &crate::fleet::proto::SecretsLogin,
        source: &str,
        now_ms: u64,
    ) -> anyhow::Result<bool> {
        check_login(login)?;
        let conn = self.conn();
        let same: Option<bool> = conn
            .query_row(
                "SELECT client_id = ?1 AND client_secret = ?2 AND password = ?3
                 FROM secrets_login WHERE id = 1",
                params![login.client_id, login.client_secret, login.password],
                |r| r.get(0),
            )
            .optional()?;
        if same == Some(true) {
            return Ok(false);
        }
        conn.execute(
            "INSERT INTO secrets_login (id, client_id, client_secret, password, updated_ms, source)
             VALUES (1, ?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (id) DO UPDATE SET client_id = excluded.client_id,
                                            client_secret = excluded.client_secret,
                                            password = excluded.password,
                                            updated_ms = excluded.updated_ms,
                                            source = excluded.source",
            params![
                login.client_id,
                login.client_secret,
                login.password,
                now_ms as i64,
                source
            ],
        )?;
        Ok(true)
    }

    /// The login and when it was set: only for the authenticated machine route.
    pub fn secrets_login(
        &self,
    ) -> anyhow::Result<Option<(crate::fleet::proto::SecretsLogin, u64)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT client_id, client_secret, password, updated_ms FROM secrets_login
                 WHERE id = 1",
                [],
                |r| {
                    Ok((
                        crate::fleet::proto::SecretsLogin {
                            client_id: r.get(0)?,
                            client_secret: r.get(1)?,
                            password: r.get(2)?,
                        },
                        r.get::<_, i64>(3)? as u64,
                    ))
                },
            )
            .optional()?)
    }

    /// When the login was set and by whom (empty: an admin), never a value; `None` with none.
    pub fn secrets_login_info(&self) -> anyhow::Result<Option<(u64, String)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT updated_ms, source FROM secrets_login WHERE id = 1",
                [],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)),
            )
            .optional()?)
    }

    /// Remove the login; agents take out the copies they saved. Whether there was one.
    pub fn remove_secrets_login(&self) -> anyhow::Result<bool> {
        let conn = self.conn();
        conn.execute("DELETE FROM secrets_login_fetches", [])?;
        Ok(conn.execute("DELETE FROM secrets_login WHERE id = 1", [])? > 0)
    }

    /// Record that `machine` fetched the login set at `updated_ms`: whether that is new (its
    /// first fetch of this login), for one log line per machine and login.
    pub fn note_login_fetch(&self, machine: &str, updated_ms: u64) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "INSERT INTO secrets_login_fetches (machine, updated_ms) VALUES (?1, ?2)
             ON CONFLICT (machine) DO UPDATE SET updated_ms = excluded.updated_ms
             WHERE secrets_login_fetches.updated_ms != excluded.updated_ms",
            params![machine, updated_ms as i64],
        )?;
        Ok(n > 0)
    }

    /// The machines that fetched the current login, by name.
    pub fn login_fetched_by(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT f.machine FROM secrets_login_fetches f JOIN secrets_login l
             ON l.id = 1 AND f.updated_ms = l.updated_ms ORDER BY f.machine",
        )?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }
}

/// The longest value of the Bitwarden login taken.
pub const MAX_LOGIN_VALUE: usize = 4096;

/// Each of the login's values is there, at most [`MAX_LOGIN_VALUE`] bytes, on one line. The
/// error names the field, never its value.
pub fn check_login(login: &crate::fleet::proto::SecretsLogin) -> anyhow::Result<()> {
    for (what, v) in [
        ("client_id", &login.client_id),
        ("client_secret", &login.client_secret),
        ("master password", &login.password),
    ] {
        anyhow::ensure!(!v.is_empty(), "the {what} is empty");
        anyhow::ensure!(
            v.len() <= MAX_LOGIN_VALUE,
            "the {what} is longer than {MAX_LOGIN_VALUE} bytes"
        );
        anyhow::ensure!(
            !v.contains(['\n', '\r', '\0']),
            "the {what} has a line break or NUL in it"
        );
    }
    Ok(())
}

/// Whether two logins are the same Bitwarden account's: their API keys' `client_id`
/// (`user.<id>`, which stays when the key's secret is rotated), compared without case.
pub fn same_account(
    a: &crate::fleet::proto::SecretsLogin,
    b: &crate::fleet::proto::SecretsLogin,
) -> bool {
    a.client_id.eq_ignore_ascii_case(&b.client_id)
}

fn split_machines(s: &str) -> Vec<String> {
    s.split(',')
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The bundle's MCP servers file.
const MCP_PATH: &str = "mcp/servers.json";

/// The machine a `pooltime server sync restore` write is recorded as.
pub const RESTORED_BY: &str = "restore";

fn current_seq(conn: &Connection) -> rusqlite::Result<u64> {
    conn.query_row("SELECT v FROM sync_meta WHERE k = 'seq'", [], |r| {
        r.get::<_, i64>(0)
    })
    .optional()
    .map(|v| v.unwrap_or(0) as u64)
}

fn row_file(r: &rusqlite::Row<'_>) -> rusqlite::Result<SyncFile> {
    let deleted: bool = r.get(6)?;
    let body: Vec<u8> = r.get(7)?;
    Ok(SyncFile {
        path: r.get(0)?,
        seq: r.get::<_, i64>(1)? as u64,
        sha256: r.get(2)?,
        edited_ms: r.get::<_, i64>(3)? as u64,
        machine: r.get(4)?,
        exec: r.get(5)?,
        deleted,
        body: if deleted {
            String::new()
        } else {
            rules::encode(&body)
        },
    })
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push(rel.to_string_lossy().into_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, base: u64, body: &str, edited: u64) -> SyncChange {
        SyncChange {
            path: path.into(),
            base_seq: base,
            sha256: rules::sha256_hex(body.as_bytes()),
            edited_ms: edited,
            body: rules::encode(body.as_bytes()),
            ..Default::default()
        }
    }

    fn seq_of(o: &SyncOutcome) -> u64 {
        match o {
            SyncOutcome::Accepted { seq, .. } | SyncOutcome::Won { seq, .. } => *seq,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn writes_from_the_current_copy_are_accepted_and_listed_since() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let o = s
            .push("p", "lap", &[change("config/CLAUDE.md", 0, "v1", 10)], 1)
            .unwrap();
        let s1 = seq_of(&o[0]);
        let o = s
            .push("p", "mini", &[change("config/CLAUDE.md", s1, "v2", 20)], 2)
            .unwrap();
        let s2 = seq_of(&o[0]);
        assert!(s2 > s1);
        let idx = s.since("p", s1, 0).unwrap();
        assert_eq!(idx.seq, s2);
        assert_eq!(idx.files.len(), 1);
        assert_eq!(rules::decode(&idx.files[0].body).unwrap(), b"v2");
        assert_eq!(idx.files[0].machine, "mini");
        // Other profiles are apart.
        assert!(s.since("q", 0, 0).unwrap().files.is_empty());
        // The same content again writes nothing.
        let o = s
            .push("p", "lap", &[change("config/CLAUDE.md", s1, "v2", 30)], 3)
            .unwrap();
        assert_eq!(seq_of(&o[0]), s2);
    }

    #[test]
    fn a_concurrent_write_keeps_the_loser_as_a_conflict_copy() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let o = s
            .push("p", "lap", &[change("config/CLAUDE.md", 0, "v1", 10)], 1001)
            .unwrap();
        let base = seq_of(&o[0]);
        s.push(
            "p",
            "mini",
            &[change("config/CLAUDE.md", base, "mini", 30)],
            1002,
        )
        .unwrap();
        // The laptop edited earlier than the mini, from the same base: it loses.
        let o = s
            .push(
                "p",
                "lap",
                &[change("config/CLAUDE.md", base, "lap", 20)],
                1003,
            )
            .unwrap();
        let SyncOutcome::Lost {
            conflict, current, ..
        } = &o[0]
        else {
            panic!("{o:?}")
        };
        assert_eq!(rules::decode(&current.body).unwrap(), b"mini");
        let kept = dir.path().join(CONFLICTS_DIR).join("p").join(conflict);
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "lap");
        // A newer edit from a stale base wins, and the server's copy is kept.
        let o = s
            .push(
                "p",
                "lap",
                &[change("config/CLAUDE.md", base, "lap2", 40)],
                1004,
            )
            .unwrap();
        let SyncOutcome::Won { conflict, .. } = &o[0] else {
            panic!("{o:?}")
        };
        let kept = dir.path().join(CONFLICTS_DIR).join("p").join(conflict);
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "mini");
        assert_eq!(s.conflicts("p").len(), 2);
        // Forced (a seed's first contact): wins even when older.
        let mut c = change("config/CLAUDE.md", 0, "seed", 1);
        c.force = true;
        assert!(matches!(
            s.push("p", "lap", &[c], 1005).unwrap()[0],
            SyncOutcome::Won { .. }
        ));
    }

    #[test]
    fn bad_paths_and_other_machines_folders_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let mut bad_sha = change("config/a", 0, "x", 1);
        bad_sha.sha256 = "00".into();
        let o = s
            .push(
                "p",
                "mini",
                &[
                    change("../etc/passwd", 0, "x", 1),
                    change("machines/lap/marketplaces.json", 0, "{}", 1),
                    change("machines/mini/marketplaces.json", 0, "{}", 1),
                    bad_sha,
                ],
                1,
            )
            .unwrap();
        assert!(matches!(o[0], SyncOutcome::Refused { .. }));
        assert!(matches!(o[1], SyncOutcome::Refused { .. }));
        assert!(matches!(o[2], SyncOutcome::Accepted { .. }));
        assert!(matches!(o[3], SyncOutcome::Refused { .. }));
    }

    #[test]
    fn a_deletion_is_a_tombstone_that_keeps_the_body() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let base = seq_of(
            &s.push("p", "lap", &[change("memory/k/a.md", 0, "note", 1)], 1)
                .unwrap()[0],
        );
        let del = SyncChange {
            path: "memory/k/a.md".into(),
            base_seq: base,
            deleted: true,
            edited_ms: 2,
            ..Default::default()
        };
        seq_of(&s.push("p", "mini", &[del], 2).unwrap()[0]);
        let f = &s.since("p", base, 0).unwrap().files[0];
        assert!(f.deleted && f.body.is_empty());
        let raw: Vec<u8> = s
            .conn()
            .query_row("SELECT body FROM sync_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(raw, b"note");
        let s2 = s.summary().unwrap();
        assert_eq!((s2[0].files, s2[0].deleted), (0, 1));
    }

    #[test]
    fn the_bitwarden_login_is_kept_once_and_can_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let login = |pw: &str| crate::fleet::proto::SecretsLogin {
            client_id: "user.FAKE-ID".into(),
            client_secret: "FAKE-SECRET".into(),
            password: pw.into(),
        };
        assert_eq!(s.secrets_login().unwrap(), None);
        assert_eq!(s.secrets_login_info().unwrap(), None);
        assert!(s.set_secrets_login(&login("FAKE-PW"), "", 5).unwrap());
        // The same again changes nothing, not even its time.
        assert!(!s.set_secrets_login(&login("FAKE-PW"), "mini-1", 6).unwrap());
        assert_eq!(s.secrets_login_info().unwrap(), Some((5, String::new())));
        assert!(s
            .set_secrets_login(&login("FAKE-NEW"), "mini-1", 7)
            .unwrap());
        assert_eq!(s.secrets_login().unwrap(), Some((login("FAKE-NEW"), 7)));
        assert_eq!(s.secrets_login_info().unwrap(), Some((7, "mini-1".into())));
        for bad in [login(""), login("FAKE\nPW"), login(&"x".repeat(5000))] {
            let e = s.set_secrets_login(&bad, "", 8).unwrap_err().to_string();
            assert!(!e.contains("FAKE") && e.contains("master password"), "{e}");
        }
        // One line per machine and login: a machine's first fetch of this one is new.
        assert!(s.note_login_fetch("mini-1", 7).unwrap());
        assert!(!s.note_login_fetch("mini-1", 7).unwrap());
        assert!(s.note_login_fetch("mini-2", 5).unwrap());
        assert_eq!(s.login_fetched_by().unwrap(), ["mini-1"]);
        assert!(s.note_login_fetch("mini-2", 7).unwrap());
        assert_eq!(s.login_fetched_by().unwrap(), ["mini-1", "mini-2"]);
        // Removed rows are overwritten, not left in free pages.
        let on: i64 = s
            .conn()
            .query_row("PRAGMA secure_delete", [], |r| r.get(0))
            .unwrap();
        assert_eq!(on, 1);
        // Reopened: still there; then removed.
        let s = SyncStore::open(dir.path()).unwrap();
        assert!(s.secrets_login().unwrap().is_some());
        assert!(s.remove_secrets_login().unwrap());
        assert!(!s.remove_secrets_login().unwrap());
        assert_eq!(s.secrets_login().unwrap(), None);
        assert!(s.login_fetched_by().unwrap().is_empty());
        assert!(
            s.note_login_fetch("mini-1", 7).unwrap(),
            "a new login again"
        );
    }

    #[test]
    fn secrets_are_listed_by_name_only() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        s.set_secret("GH_TOKEN", "value-1", &[], 5).unwrap();
        assert!(s.set_secret("ANTHROPIC_AUTH_TOKEN", "x", &[], 5).is_err());
        assert!(s.set_secret("lower", "x", &[], 5).is_err());
        assert!(s.set_secret("EMPTY", "", &[], 5).is_err());
        let names = s.secret_names().unwrap();
        assert_eq!(
            names,
            [SecretRow {
                name: "GH_TOKEN".into(),
                updated_ms: 5,
                machines: vec![],
                adopted: None,
            }]
        );
        assert_eq!(s.secrets_for("any").unwrap()["GH_TOKEN"], "value-1");
        // Limited to some machines: only those get it.
        s.set_secret("DB_PASS", "v", &["mini-1".into(), "mini-2".into()], 6)
            .unwrap();
        assert!(s.secrets_for("mini-2").unwrap().contains_key("DB_PASS"));
        assert!(!s.secrets_for("laptop").unwrap().contains_key("DB_PASS"));
        assert!(s.set_secret("X_KEY", "v", &["a,b".into()], 6).is_err());
        assert!(s.remove_secret("GH_TOKEN").unwrap());
        assert!(!s.remove_secret("GH_TOKEN").unwrap());
        // The database file is the owner's alone.
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join(DB_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn an_admin_value_or_removal_wins_over_an_adopted_sign_in_until_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let vals =
            |v: &str| std::collections::BTreeMap::from([("GH_TOKEN".to_owned(), v.to_owned())]);
        assert!(!s.may_adopt_secrets("laptop").unwrap());
        assert!(s.allow_secret_adopter("laptop", true, 1).unwrap());
        assert!(s.may_adopt_secrets("laptop").unwrap());
        assert_eq!(s.secret_adopters().unwrap(), ["laptop"]);

        let a = s.adopt_secrets("laptop", "gh", &vals("new"), 3).unwrap();
        assert_eq!(a.changed, ["GH_TOKEN"]);
        let row = &s.secret_names().unwrap()[0];
        assert!(row.machines.is_empty());
        assert_eq!(row.adopted, Some(("laptop".into(), "gh".into())));
        assert_eq!(row.updated_ms, 3);
        // The same value again: nothing written, its time kept.
        let a = s.adopt_secrets("laptop", "gh", &vals("new"), 4).unwrap();
        assert_eq!(a.unchanged, ["GH_TOKEN"]);
        assert_eq!(s.secret_names().unwrap()[0].updated_ms, 3);
        // An admin's value is no longer an adopted one, and a machine doesn't replace it.
        s.set_secret("GH_TOKEN", "admin", &[], 5).unwrap();
        assert_eq!(s.secret_names().unwrap()[0].adopted, None);
        let a = s.adopt_secrets("laptop", "gh", &vals("newer"), 6).unwrap();
        assert_eq!(a.kept, ["GH_TOKEN"]);
        assert_eq!(s.secrets_for("mini").unwrap()["GH_TOKEN"], "admin");
        // Removed by an admin: the same value isn't published again; a new sign-in is.
        s.remove_secret("GH_TOKEN").unwrap();
        let a = s.adopt_secrets("laptop", "gh", &vals("newer"), 7).unwrap();
        assert_eq!(a.changed, ["GH_TOKEN"]);
        assert!(s.remove_secret("GH_TOKEN").unwrap());
        let a = s.adopt_secrets("laptop", "gh", &vals("newer"), 8).unwrap();
        assert_eq!(a.kept, ["GH_TOKEN"]);
        assert!(!s.secrets_for("mini").unwrap().contains_key("GH_TOKEN"));
        let a = s
            .adopt_secrets("laptop", "gh", &vals("signed-in-again"), 9)
            .unwrap();
        assert_eq!(a.changed, ["GH_TOKEN"]);
        // A bad name is refused as a whole.
        let bad = std::collections::BTreeMap::from([("PATH".to_owned(), "x".to_owned())]);
        assert!(s.adopt_secrets("laptop", "gh", &bad, 6).is_err());
        assert!(s.allow_secret_adopter("laptop", false, 7).unwrap());
        assert!(!s.may_adopt_secrets("laptop").unwrap());
    }

    #[test]
    fn overwrites_and_deletions_keep_the_last_ten_copies_and_any_can_be_restored() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let mut base = 0;
        for i in 0..13 {
            base = seq_of(
                &s.push(
                    "p",
                    "lap",
                    &[change("memory/k/a.md", base, &format!("v{i}"), 1000 + i)],
                    2000 + i,
                )
                .unwrap()[0],
            );
        }
        let v = s.versions("p", "memory/k/a.md").unwrap();
        assert!(v[0].current);
        assert_eq!(v.len(), 1 + HISTORY_KEEP as usize);
        // A bad deletion, then the copy before it is brought back as a new write.
        let del = SyncChange {
            path: "memory/k/a.md".into(),
            base_seq: base,
            deleted: true,
            edited_ms: 3000,
            ..Default::default()
        };
        let gone = seq_of(&s.push("p", "mini", &[del], 3000).unwrap()[0]);
        let new = s.restore("p", "memory/k/a.md", base, 4000).unwrap();
        assert!(new > gone);
        let f = &s.since("p", gone, 0).unwrap().files[0];
        assert!(!f.deleted);
        assert_eq!(f.machine, RESTORED_BY);
        assert_eq!(rules::decode(&f.body).unwrap(), b"v12");
        // The oldest copy still kept too.
        let oldest = s
            .versions("p", "memory/k/a.md")
            .unwrap()
            .last()
            .unwrap()
            .seq;
        s.restore("p", "memory/k/a.md", oldest, 5000).unwrap();
        assert!(s.restore("p", "memory/k/a.md", 999_999, 5000).is_err());
    }

    #[test]
    fn a_profile_past_its_limits_refuses_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap().with_limits(10, 2);
        let o = s
            .push(
                "p",
                "lap",
                &[
                    change("config/a", 0, "12345", 1),
                    change("config/b", 0, "123456", 1),
                    change("config/c", 0, "1", 1),
                ],
                1,
            )
            .unwrap();
        assert!(matches!(o[0], SyncOutcome::Accepted { .. }));
        assert!(
            matches!(o[1], SyncOutcome::Refused { .. }),
            "over the bytes"
        );
        assert!(matches!(o[2], SyncOutcome::Accepted { .. }));
        let o = s
            .push("p", "lap", &[change("config/d", 0, "1", 1)], 2)
            .unwrap();
        assert!(
            matches!(o[0], SyncOutcome::Refused { .. }),
            "over the files"
        );
        // Another profile has its own room.
        let o = s
            .push("q", "lap", &[change("config/d", 0, "1", 1)], 2)
            .unwrap();
        assert!(matches!(o[0], SyncOutcome::Accepted { .. }));
    }

    #[test]
    fn a_pull_comes_a_page_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let changes: Vec<SyncChange> = (0..5)
            .map(|i| change(&format!("config/f{i}"), 0, "x", 1))
            .collect();
        s.push("p", "lap", &changes, 1).unwrap();
        let mut since = 0;
        let mut got = Vec::new();
        loop {
            let page = s.since("p", since, 2).unwrap();
            assert!(page.files.len() <= 2);
            got.extend(page.files.iter().map(|f| f.path.clone()));
            since = page.seq;
            if !page.more {
                break;
            }
        }
        assert_eq!(got.len(), 5);
        assert_eq!(since, s.since("p", 0, 0).unwrap().seq);
    }

    #[test]
    fn an_edit_time_from_a_clock_ahead_counts_as_when_the_server_got_it() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let base = seq_of(
            &s.push("p", "lap", &[change("config/x", 0, "v1", 10)], 10)
                .unwrap()[0],
        );
        // The mini's clock is a year ahead; its stale edit would win every conflict.
        s.push(
            "p",
            "mini",
            &[change("config/x", base, "mini", u64::MAX / 2)],
            20,
        )
        .unwrap();
        let o = s
            .push("p", "lap", &[change("config/x", base, "lap", 30)], 30)
            .unwrap();
        assert!(matches!(o[0], SyncOutcome::Won { .. }), "{o:?}");
    }

    #[test]
    fn conflict_copies_get_names_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let base = seq_of(
            &s.push("p", "lap", &[change("config/x", 0, "v1", 1)], 1)
                .unwrap()[0],
        );
        s.push("p", "mini", &[change("config/x", base, "m1", 50)], 100)
            .unwrap();
        // Two losing writes from one machine in the same millisecond.
        s.push("p", "lap", &[change("config/x", base, "l1", 2)], 100)
            .unwrap();
        s.push("p", "lap", &[change("config/x", base, "l2", 2)], 100)
            .unwrap();
        assert_eq!(s.conflicts("p").len(), 2);
    }

    #[test]
    fn old_conflict_copies_and_deleted_bodies_are_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let base = seq_of(
            &s.push("p", "lap", &[change("memory/k/a", 0, "note", 1)], 1)
                .unwrap()[0],
        );
        s.push("p", "mini", &[change("memory/k/a", base, "m", 5)], 5)
            .unwrap();
        s.push("p", "lap", &[change("memory/k/a", base, "l", 2)], 6)
            .unwrap();
        let cur = s.since("p", 0, 0).unwrap().files[0].seq;
        let del = SyncChange {
            path: "memory/k/a".into(),
            base_seq: cur,
            deleted: true,
            edited_ms: 7,
            ..Default::default()
        };
        s.push("p", "lap", &[del], 7).unwrap();
        assert_eq!(s.conflicts("p").len(), 1);
        // The conflict copy is on disk now; make it old.
        let copy = dir
            .path()
            .join(CONFLICTS_DIR)
            .join("p")
            .join(&s.conflicts("p")[0]);
        std::fs::File::options()
            .write(true)
            .open(&copy)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        s.prune(KEEP_DELETED_MS + 60_000).unwrap();
        assert!(s.conflicts("p").is_empty());
        let body: Vec<u8> = s
            .conn()
            .query_row("SELECT body FROM sync_files", [], |r| r.get(0))
            .unwrap();
        assert!(body.is_empty(), "a long-deleted file's body is dropped");
        let history: i64 = s
            .conn()
            .query_row("SELECT COUNT(*) FROM sync_history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(history, 0);
        // The tombstone stays, so machines still see the deletion.
        assert!(s.since("p", 0, 0).unwrap().files[0].deleted);
    }

    #[test]
    fn a_confirmed_mass_deletion_can_be_undone_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let o = s
            .push(
                "p",
                "lap",
                &[
                    change("memory/k/a", 0, "a", 1),
                    change("memory/k/b", 0, "b", 1),
                    change("memory/k/c", 0, "c", 1),
                ],
                100,
            )
            .unwrap();
        let del = |path: &str, base: u64| SyncChange {
            path: path.into(),
            base_seq: base,
            deleted: true,
            edited_ms: 1,
            ..Default::default()
        };
        // `a` went long ago; `b` and `c` in the mistake.
        s.push("p", "lap", &[del("memory/k/a", seq_of(&o[0]))], 200)
            .unwrap();
        s.push(
            "p",
            "lap",
            &[
                del("memory/k/b", seq_of(&o[1])),
                del("memory/k/c", seq_of(&o[2])),
            ],
            1000,
        )
        .unwrap();
        let back = s.restore_deleted_since("p", 900, 2000).unwrap();
        let paths: Vec<&str> = back.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, ["memory/k/b", "memory/k/c"]);
        let files = s.since("p", 0, 0).unwrap().files;
        let live: Vec<&str> = files
            .iter()
            .filter(|f| !f.deleted)
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(live, ["memory/k/b", "memory/k/c"]);
    }

    #[test]
    fn concurrent_mcp_writes_are_merged_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::open(dir.path()).unwrap();
        let p = "mcp/servers.json";
        s.push(
            "p",
            "lap",
            &[change(p, 0, r#"{"lap":{"command":"l"}}"#, 1)],
            10,
        )
        .unwrap();
        // The mini pushes from base 0 too, even forced (a seed): both sets stay.
        let mut c = change(p, 0, r#"{"mini":{"command":"m"}}"#, 2);
        c.force = true;
        let o = s.push("p", "mini", &[c], 20).unwrap();
        let SyncOutcome::Merged { current, .. } = &o[0] else {
            panic!("{o:?}")
        };
        let v: serde_json::Value =
            serde_json::from_slice(&rules::decode(&current.body).unwrap()).unwrap();
        assert!(v.get("lap").is_some() && v.get("mini").is_some());
        assert_eq!(s.since("p", 0, 0).unwrap().files[0].sha256, current.sha256);
    }
}
