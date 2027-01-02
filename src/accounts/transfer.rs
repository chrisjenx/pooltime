//! The pool-transfer bundle behind `pooltime accounts export|import`: every account's
//! `account.toml` and `credentials.json`, plus the portable parts of `config.toml` and
//! `models.toml`, as one JSON document sealed with a passphrase.
//!
//! Encryption is the [age](https://age-encryption.org/v1) format with its scrypt passphrase
//! recipient (the `age` crate): scrypt (work factor calibrated to about a second on the
//! exporting machine) wraps a random file key, the header is HMAC'd and the payload is
//! ChaCha20-Poly1305 in age's STREAM construction, so any change to the file fails to decrypt.
//! An export is a standard age file: `age -d` / `rage -d` can open it too.
//!
//! Left out on purpose (machine-specific or rebuilt by the daemon): `config.toml`'s
//! `[[profiles]]` (Claude Code profile paths on this machine), `run/` (pid, management key) and
//! `logs/`. `pooltime.db` (journal, usage history, rate-limit and error state) goes along only on
//! request (`--with-history`), as a consistent SQLite copy ([`snapshot_db`]).
//!
//! A *transfer* (`export --transfer`) also takes the accounts out of the exporting pool: each
//! account directory is moved, under its account lock (the lock a token refresh holds), to
//! `transferred/<stamp>/<id>/`, so this pool can never refresh those sign-ins again (refresh
//! tokens rotate: two pools refreshing the same account log each other out). `accounts reclaim`
//! moves them back ([`reclaim`]).
//!
//! Nothing in here prints or logs a token: [`Bundle`] has no `Debug`, and parse errors are
//! described by category only.

use std::fs;
use std::io;

use age::secrecy::SecretString;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::creds::Credentials;
use super::id::AccountId;
use super::registry::{AccountMeta, Registry};
use crate::config::Paths;
use crate::fsutil::FileLock;
use crate::models::ModelTable;
use crate::providers::ProviderId;

/// `format` of every bundle.
pub const FORMAT: &str = "pooltime-accounts-export";
/// The bundle layout this build writes and reads.
pub const VERSION: u32 = 1;
/// Env var holding the passphrase for scripted export/import (never a CLI argument).
pub const PASSPHRASE_ENV: &str = "POOLTIME_EXPORT_PASSPHRASE";

/// The decrypted export. No `Debug`: it holds tokens (and possibly the proxy key).
#[derive(Serialize, Deserialize)]
pub struct Bundle {
    pub format: String,
    pub version: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// The exporting pooltime's version (informational).
    pub pooltime_version: String,
    pub accounts: Vec<BundledAccount>,
    /// `config.toml` without `profiles`; `None` when the exporter had none.
    #[serde(default)]
    pub config_toml: Option<String>,
    /// `models.toml` as it was on disk; `None` when the exporter had none.
    #[serde(default)]
    pub models_toml: Option<String>,
    /// Written by `export --transfer`: the exporting pool no longer holds these accounts.
    #[serde(default, skip_serializing_if = "is_false")]
    pub transfer: bool,
    /// `pooltime.db` (base64 of a consistent SQLite copy), with `--with-history`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_db: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One account: its `account.toml` and, when it had one, its `credentials.json`.
#[derive(Serialize, Deserialize)]
pub struct BundledAccount {
    pub meta: AccountMeta,
    #[serde(default)]
    pub credentials: Option<Credentials>,
}

/// Whether an account's saved sign-in can still serve on arrival.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Usable,
    /// No credentials, or the login (refresh token) has expired: needs `accounts login`.
    NeedsSignIn,
}

impl BundledAccount {
    pub fn login(&self, now: OffsetDateTime) -> Login {
        match &self.credentials {
            Some(c) if !expired(c, now) => Login::Usable,
            _ => Login::NeedsSignIn,
        }
    }
}

/// A login is over when its refresh token is past its known expiry, or when there is no refresh
/// token and the access token has expired. An unknown expiry counts as usable.
pub fn expired(c: &Credentials, now: OffsetDateTime) -> bool {
    if c.refresh_expires_at.is_some_and(|t| t <= now) {
        return true;
    }
    c.refresh_token.is_none() && c.expires_at.is_some_and(|t| t <= now)
}

impl Bundle {
    /// Accounts per provider, for summaries: `(anthropic, openai)`.
    pub fn provider_counts(&self) -> (usize, usize) {
        let a = self
            .accounts
            .iter()
            .filter(|b| b.meta.provider == ProviderId::Anthropic)
            .count();
        (a, self.accounts.len() - a)
    }
}

/// What [`collect`] could not take along (never fatal; reported by the CLI).
pub struct Collected {
    pub bundle: Bundle,
    /// Accounts whose `credentials.json` was unreadable: exported without credentials.
    pub unreadable: Vec<String>,
}

/// Gather everything under `paths` into a bundle stamped `now`.
pub fn collect(paths: &Paths, now: OffsetDateTime) -> anyhow::Result<Collected> {
    let reg = Registry::load(paths)?;
    let mut accounts = Vec::new();
    let mut unreadable = Vec::new();
    for mut meta in reg.list() {
        let credentials = match reg.read_creds(&meta.id) {
            Ok(c) => c,
            Err(_) => {
                unreadable.push(meta.id.to_string());
                None
            }
        };
        // The old pool check belongs to the machine those accounts were migrated on.
        meta.imported = false;
        accounts.push(BundledAccount { meta, credentials });
    }
    let config_toml = match read_optional(&paths.config)? {
        Some(text) => Some(portable_config(&text).with_context(|| {
            format!("{} is not valid TOML; fix it first", paths.config.display())
        })?),
        None => None,
    };
    let models_toml = read_optional(&ModelTable::path(paths))?;
    Ok(Collected {
        bundle: Bundle {
            format: FORMAT.into(),
            version: VERSION,
            created_at: now,
            pooltime_version: env!("CARGO_PKG_VERSION").into(),
            accounts,
            config_toml,
            models_toml,
            transfer: false,
            history_db: None,
        },
        unreadable,
    })
}

// ---- transfer: take the accounts out of this pool -------------------------------------------

/// Directory under the pooltime home that holds transferred-away accounts.
pub const STASH_DIR: &str = "transferred";

/// Every account here, each locked with the lock a token refresh takes (so no refresh is in
/// flight, and none starts, while the guards are held). Blocks while a refresh holds one.
pub fn lock_all(paths: &Paths) -> anyhow::Result<Vec<(AccountId, FileLock)>> {
    let reg = Registry::load(paths)?;
    let mut held = Vec::new();
    for m in reg.list() {
        let g = reg
            .lock_existing(&m.id)
            .with_context(|| format!("locking account {}", m.id))?;
        held.push((m.id, g));
    }
    Ok(held)
}

/// `transferred/<stamp>` for a transfer made at `now` (`<stamp>-2`, ... when that exists).
pub fn stash_path(paths: &Paths, now: OffsetDateTime) -> std::path::PathBuf {
    let base = paths.home.join(STASH_DIR);
    let stamp = format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    let mut p = base.join(&stamp);
    let mut n = 2;
    while p.exists() {
        p = base.join(format!("{stamp}-{n}"));
        n += 1;
    }
    p
}

/// Move each held account's directory into `stash` (a rename: `stash` must be on the same
/// filesystem), keeping every lock held. All or nothing: if one move fails, the ones already
/// moved are moved back and the error says nothing was transferred.
fn stash_held(
    paths: &Paths,
    held: &[(AccountId, FileLock)],
    stash: &std::path::Path,
    fail: FailPoint,
) -> anyhow::Result<Vec<AccountId>> {
    let mut moved: Vec<AccountId> = Vec::new();
    let mut failure = None;
    for (id, _) in held {
        if fail == FailPoint::MidStash && !moved.is_empty() {
            failure = Some(anyhow::anyhow!("injected failure"));
            break;
        }
        match fs::rename(paths.accounts.join(id.as_str()), stash.join(id.as_str())) {
            Ok(()) => moved.push(id.clone()),
            Err(e) => {
                failure = Some(anyhow::Error::new(e).context(format!("moving account {id}")));
                break;
            }
        }
    }
    if let Some(e) = failure {
        let stuck = unstash(paths, &moved, stash);
        if stuck.is_empty() {
            return Err(e.context("nothing was transferred: every account is still in this pool"));
        }
        return Err(e.context(format!(
            "moving back failed too for {}: they are in {} (`pooltime accounts reclaim` puts \
             them back)",
            stuck.join(", "),
            stash.display()
        )));
    }
    crate::fsutil::fsync_dir(&paths.accounts).ok();
    crate::fsutil::fsync_dir(stash).ok();
    Ok(moved)
}

/// Move `ids` back from `stash` into the pool; returns those that could not be moved.
fn unstash(paths: &Paths, ids: &[AccountId], stash: &std::path::Path) -> Vec<String> {
    let stuck: Vec<String> = ids
        .iter()
        .filter(|id| fs::rename(stash.join(id.as_str()), paths.accounts.join(id.as_str())).is_err())
        .map(AccountId::to_string)
        .collect();
    crate::fsutil::fsync_dir(&paths.accounts).ok();
    if fs::read_dir(stash).is_ok_and(|mut d| d.next().is_none()) {
        let _ = fs::remove_dir(stash);
    }
    stuck
}

/// [`stash_held`], releasing the locks afterwards (tests and simple callers).
pub fn stash(
    paths: &Paths,
    held: Vec<(AccountId, FileLock)>,
    stash: &std::path::Path,
) -> anyhow::Result<Vec<AccountId>> {
    prepare_stash(paths, stash)?;
    stash_held(paths, &held, stash, FailPoint::None)
}

/// Create `stash` (0700) and make sure a rename from `accounts/` into it can work: the same
/// filesystem. On failure nothing is left behind.
fn prepare_stash(paths: &Paths, stash: &std::path::Path) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt;
    crate::fsutil::create_private_dir(stash)
        .with_context(|| format!("creating {}", stash.display()))?;
    let dev = |p: &std::path::Path| fs::metadata(p).map(|m| m.dev());
    let same = matches!((dev(&paths.accounts), dev(stash)), (Ok(a), Ok(b)) if a == b);
    if !same {
        let _ = fs::remove_dir(stash);
        anyhow::bail!(
            "{} is not on the same filesystem as {}; nothing was transferred",
            stash.display(),
            paths.accounts.display()
        );
    }
    Ok(())
}

/// Test hooks for [`transfer_out`]: where to fail as if the process died or a move failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailPoint {
    None,
    /// Stop right after the file is written (as a crash would), before any account moves.
    AfterWrite,
    /// Fail the second account's move.
    MidStash,
}

/// What [`transfer_out`] did.
pub struct TransferredOut {
    /// The exported bundle (for the summary; it holds tokens, drop it soon).
    pub bundle: Bundle,
    pub moved: Vec<AccountId>,
    pub stash: std::path::PathBuf,
    pub unreadable: Vec<String>,
}

/// The `export --transfer` core. With every account locked (no refresh in flight or starting):
///
/// 1. the stash directory is created and checked to be on the accounts' filesystem;
/// 2. the bundle is collected, sealed and written to `FILE.partial` (0600);
/// 3. every account directory is moved into the stash (all or nothing);
/// 4. `FILE.partial` is renamed to `file`, then the locks are released.
///
/// So `file` exists only once the accounts are out of this pool: a crash before step 3 leaves
/// the accounts here and only a `.partial` file; a crash between 3 and 4 leaves them in the stash
/// (`accounts reclaim`) and the `.partial` file complete. Any failure before step 4 completes
/// moves the accounts back and deletes the `.partial` file.
pub fn transfer_out(
    paths: &Paths,
    file: &std::path::Path,
    passphrase: SecretString,
    now: OffsetDateTime,
    history: impl FnOnce() -> anyhow::Result<Option<String>>,
    work_factor: Option<u8>,
    fail: FailPoint,
) -> anyhow::Result<TransferredOut> {
    let held = lock_all(paths)?;
    if held.is_empty() {
        anyhow::bail!("there are no accounts to export");
    }
    let stash_dir = stash_path(paths, now);
    prepare_stash(paths, &stash_dir)?;
    let partial = {
        let mut p = file.as_os_str().to_owned();
        p.push(".partial");
        std::path::PathBuf::from(p)
    };
    let cleanup = |e: anyhow::Error| {
        let _ = fs::remove_file(&partial);
        let _ = fs::remove_dir(&stash_dir);
        e
    };
    let written = (|| {
        let mut collected = collect(paths, now)?;
        // Only what is locked: an account added meanwhile stays here.
        collected
            .bundle
            .accounts
            .retain(|a| held.iter().any(|(id, _)| id == &a.meta.id));
        collected.bundle.transfer = true;
        collected.bundle.history_db = history()?;
        let bytes = seal(&collected.bundle, passphrase, work_factor)?;
        crate::fsutil::atomic_write(&partial, &bytes, 0o600)
            .with_context(|| format!("writing {}", partial.display()))?;
        Ok::<_, anyhow::Error>(collected)
    })()
    .map_err(cleanup)?;
    if fail == FailPoint::AfterWrite {
        // As if the process died here: the accounts stay, only the `.partial` file exists.
        anyhow::bail!("injected failure after writing {}", partial.display());
    }
    let moved = stash_held(paths, &held, &stash_dir, fail).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })?;
    if let Err(e) = fs::rename(&partial, file) {
        let stuck = unstash(paths, &moved, &stash_dir);
        let _ = fs::remove_file(&partial);
        let e = anyhow::Error::new(e).context(format!("writing {}", file.display()));
        return Err(if stuck.is_empty() {
            e.context("nothing was transferred: every account is still in this pool")
        } else {
            e.context(format!(
                "and moving back failed for {} (in {}: `pooltime accounts reclaim`)",
                stuck.join(", "),
                stash_dir.display()
            ))
        });
    }
    if let Some(parent) = file.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::fsutil::fsync_dir(parent).ok();
    }
    drop(held);
    Ok(TransferredOut {
        bundle: written.bundle,
        moved,
        stash: stash_dir,
        unreadable: written.unreadable,
    })
}

/// The transfers kept here, oldest first: `(name, path)`.
pub fn stashes(paths: &Paths) -> Vec<(String, std::path::PathBuf)> {
    let Ok(rd) = fs::read_dir(paths.home.join(STASH_DIR)) else {
        return Vec::new();
    };
    let mut out: Vec<(String, std::path::PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    out.sort();
    out
}

/// What [`reclaim`] does (or did) with one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reclaim {
    Restored(String),
    /// An account with this name is in the pool already (left as is, kept in the stash).
    Exists(String),
}

/// Move the accounts of the transfer at `stash` back into this pool (all of them unless one
/// exists here already; `dry_run` decides without moving). Each move holds the account lock.
/// An emptied stash directory is removed.
pub fn reclaim(
    paths: &Paths,
    stash: &std::path::Path,
    dry_run: bool,
) -> anyhow::Result<Vec<Reclaim>> {
    let reg = Registry::load(paths)?;
    let mut names: Vec<String> = fs::read_dir(stash)
        .with_context(|| format!("reading {}", stash.display()))?
        .flatten()
        .filter(|e| e.path().join("account.toml").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let id: AccountId = match name.parse() {
            Ok(id) => id,
            Err(_) => continue,
        };
        if reg.get(&id).is_some() {
            out.push(Reclaim::Exists(name));
            continue;
        }
        if !dry_run {
            let target = paths.accounts.join(id.as_str());
            // A refresh that was waiting when the account left may have recreated an empty
            // directory holding only its lock file: clear that first.
            if target.is_dir() {
                let only_lock = fs::read_dir(&target)?
                    .flatten()
                    .all(|e| e.file_name() == "lock");
                if !only_lock {
                    anyhow::bail!(
                        "{} exists and is not empty; move it aside, then retry",
                        target.display()
                    );
                }
                fs::remove_dir_all(&target)
                    .with_context(|| format!("removing {}", target.display()))?;
            }
            let _guard = FileLock::acquire(&stash.join(id.as_str()).join("lock"))?;
            fs::rename(stash.join(id.as_str()), &target)
                .with_context(|| format!("moving account {id} back"))?;
        }
        out.push(Reclaim::Restored(name));
    }
    if !dry_run {
        crate::fsutil::fsync_dir(&paths.accounts).ok();
        if fs::read_dir(stash).is_ok_and(|mut d| d.next().is_none()) {
            let _ = fs::remove_dir(stash);
        }
    }
    Ok(out)
}

/// Directory under the pooltime home where superseded transferred copies go.
pub const SUPERSEDED_DIR: &str = "superseded";

/// When the transfer named `name` (`20261119T120000Z`, maybe with `-2`) was made.
pub fn stash_time(name: &str) -> Option<OffsetDateTime> {
    let stamp = name.split('-').next()?;
    let fmt = time::macros::format_description!("[year][month][day]T[hour][minute][second]Z");
    time::PrimitiveDateTime::parse(stamp, &fmt)
        .ok()
        .map(|t| t.assume_utc())
}

/// An import brought usable sign-ins for `ids`, exported at `exported_at`. Stashed copies of
/// those accounts from transfers made *before* that are older, so they are moved aside to
/// `superseded/<transfer>/` (never deleted: a mistaken import must not cost the only good copy).
/// Copies from a transfer at or after `exported_at` (the import is the older one) stay. Returns
/// how many were moved.
pub fn supersede_stashed(paths: &Paths, ids: &[&str], exported_at: OffsetDateTime) -> usize {
    let mut n = 0;
    for (name, dir) in stashes(paths) {
        if stash_time(&name).is_none_or(|t| t >= exported_at) {
            continue;
        }
        let target = paths.home.join(SUPERSEDED_DIR).join(&name);
        for id in ids {
            let d = dir.join(id);
            if !d.join("account.toml").is_file() {
                continue;
            }
            if crate::fsutil::create_private_dir(&target).is_ok()
                && fs::rename(&d, target.join(id)).is_ok()
            {
                n += 1;
            }
        }
        if fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_none()) {
            let _ = fs::remove_dir(&dir);
        }
    }
    n
}

// ---- usage history ---------------------------------------------------------------------------

/// A consistent copy of `pooltime.db` (`VACUUM INTO`, safe while the daemon writes), in rollback
/// journal mode so it is one self-contained file. `None` when there is no database.
pub fn snapshot_db(paths: &Paths) -> anyhow::Result<Option<Vec<u8>>> {
    if !paths.db.is_file() {
        return Ok(None);
    }
    let tmp = tempfile::Builder::new()
        .prefix(".history-")
        .tempdir_in(&paths.home)
        .context("creating a private temp dir")?;
    let out = tmp.path().join("history.db");
    {
        let conn = rusqlite::Connection::open(&paths.db).context("opening pooltime.db")?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute("VACUUM INTO ?1", [out.to_string_lossy().as_ref()])
            .context("copying pooltime.db")?;
    }
    {
        let conn = rusqlite::Connection::open(&out)?;
        let _: String = conn.query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))?;
    }
    Ok(Some(
        fs::read(&out).context("reading the copy of pooltime.db")?,
    ))
}

/// Check that `bytes` is a pooltime database this build can open: SQLite, intact, and a schema
/// no newer than this build's.
pub fn check_db(bytes: &[u8], scratch: &std::path::Path) -> anyhow::Result<()> {
    if !bytes.starts_with(b"SQLite format 3\0") {
        anyhow::bail!("the export's usage history is not a SQLite database");
    }
    crate::fsutil::atomic_write(scratch, bytes, 0o600)?;
    let conn =
        rusqlite::Connection::open_with_flags(scratch, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .context("opening the export's usage history")?;
    let ok: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if ok != "ok" {
        anyhow::bail!("the export's usage history is damaged");
    }
    let v: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v == 0 || v > crate::store::SCHEMA_VERSION {
        anyhow::bail!(
            "the export's usage history has schema v{v}; this pooltime reads up to v{}",
            crate::store::SCHEMA_VERSION
        );
    }
    Ok(())
}

/// Replace `pooltime.db` with `bytes` (checked by [`check_db`] first). The daemon must not be
/// running: its open database would be replaced under it. Stale `-wal`/`-shm` files of the old
/// database are removed before the new one is renamed into place.
pub fn restore_db(paths: &Paths, bytes: &[u8]) -> anyhow::Result<()> {
    let scratch = paths.home.join("pooltime.db.import");
    let r = check_db(bytes, &scratch);
    if let Err(e) = r {
        let _ = fs::remove_file(&scratch);
        return Err(e);
    }
    for suffix in ["-wal", "-shm"] {
        let mut p = paths.db.as_os_str().to_owned();
        p.push(suffix);
        match fs::remove_file(std::path::PathBuf::from(p)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    fs::rename(&scratch, &paths.db).context("putting the usage history in place")?;
    crate::fsutil::fsync_dir(&paths.home).ok();
    Ok(())
}

fn read_optional(path: &std::path::Path) -> anyhow::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// `config.toml` minus `profiles` (Claude Code profile paths that only exist on this machine).
/// The TOML error is not chained: its message could quote the file (the proxy key).
pub fn portable_config(text: &str) -> anyhow::Result<String> {
    let mut t: toml::Table =
        toml::from_str(text).map_err(|_| anyhow::anyhow!("config.toml does not parse"))?;
    t.remove("profiles");
    Ok(toml::to_string_pretty(&t)?)
}

/// The settings that tie Claude Code profiles to this machine's pool: `connect`ed profiles point
/// at this address and send this key. Kept from this machine unless explicitly taken.
pub const NETWORK_KEYS: [&str; 3] = ["host", "port", "proxy_key"];

/// [`merge_config`]'s result.
pub struct MergedConfig {
    /// The new `config.toml`.
    pub text: String,
    /// Dotted keys whose effective value changes (names only: values may be secret).
    pub changed: Vec<String>,
    /// [`NETWORK_KEYS`] the export sets differently, kept from this machine instead.
    pub kept_network: Vec<&'static str>,
}

/// The export's `config.toml` for this machine. Always keeps `existing`'s `profiles`; keeps its
/// [`NETWORK_KEYS`] (or the defaults) too unless `take_network`. The result must load and pass
/// [`Config::validate`](crate::config::Config::validate) with the `POOLTIME_*` overlay `env`
/// (the non-loopback host check), else nothing is returned. Errors never quote either file.
pub fn merge_config(
    incoming: &str,
    existing: Option<&str>,
    take_network: bool,
    env: impl Fn(&str) -> Option<String>,
) -> anyhow::Result<MergedConfig> {
    use crate::config::Config;
    let bad = || anyhow::anyhow!("the export's config.toml is not a valid pooltime config");
    let mut t: toml::Table = toml::from_str(incoming).map_err(|_| bad())?;
    let here: toml::Table = match existing {
        Some(e) => toml::from_str(e).map_err(|_| {
            anyhow::anyhow!("this machine's config.toml does not parse; fix it first")
        })?,
        None => toml::Table::new(),
    };
    let before: Config = toml::Value::Table(here.clone()).try_into().map_err(|_| {
        anyhow::anyhow!("this machine's config.toml is not a valid pooltime config")
    })?;
    let exported: Config = toml::Value::Table(t.clone())
        .try_into()
        .map_err(|_| bad())?;
    t.remove("profiles");
    if let Some(p) = here.get("profiles") {
        t.insert("profiles".into(), p.clone());
    }
    let mut kept_network = Vec::new();
    if !take_network {
        for k in NETWORK_KEYS {
            t.remove(k);
            if let Some(v) = here.get(k) {
                t.insert(k.into(), v.clone());
            }
        }
        if exported.host != before.host {
            kept_network.push("host");
        }
        if exported.port != before.port {
            kept_network.push("port");
        }
        if exported.proxy_key != before.proxy_key {
            kept_network.push("proxy_key");
        }
    }
    let text = toml::to_string_pretty(&t)?;
    let after: Config = toml::from_str(&text).map_err(|_| bad())?;
    let mut runtime = after.clone();
    runtime.apply_env(env)?;
    runtime
        .validate()
        .context("the export's config.toml would not run here")?;
    let changed = changed_keys(&before, &after);
    Ok(MergedConfig {
        text,
        changed,
        kept_network,
    })
}

/// Dotted keys (`routing.min_headroom`) whose values differ between two configs, `profiles`
/// left out.
fn changed_keys(a: &crate::config::Config, b: &crate::config::Config) -> Vec<String> {
    fn flat(prefix: &str, v: &toml::Value, out: &mut std::collections::BTreeMap<String, String>) {
        match v {
            toml::Value::Table(t) => {
                for (k, v) in t {
                    let key = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    flat(&key, v, out);
                }
            }
            other => {
                out.insert(prefix.to_string(), other.to_string());
            }
        }
    }
    let map = |c: &crate::config::Config| {
        let mut out = std::collections::BTreeMap::new();
        if let Ok(v) = toml::Value::try_from(c) {
            flat("", &v, &mut out);
        }
        out.retain(|k, _| k != "profiles" && !k.starts_with("profiles."));
        out
    };
    let (a, b) = (map(a), map(b));
    let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    keys.into_iter()
        .filter(|k| a.get(*k) != b.get(*k))
        .cloned()
        .collect()
}

/// Encrypt `bundle` to `passphrase`. `work_factor` overrides age's calibrated scrypt `log_n`
/// (tests only; `None` in the CLI).
pub fn seal(
    bundle: &Bundle,
    passphrase: SecretString,
    work_factor: Option<u8>,
) -> anyhow::Result<Vec<u8>> {
    let plain = serde_json::to_vec(bundle).context("serializing the export")?;
    let mut r = age::scrypt::Recipient::new(passphrase);
    if let Some(n) = work_factor {
        r.set_work_factor(n);
    }
    age::encrypt(&r, &plain).map_err(|e| anyhow::anyhow!("encrypting the export: {e}"))
}

/// Why an export could not be opened. Messages never echo file content.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("wrong passphrase, or the file was changed or damaged")]
    Decrypt,
    #[error("the file was changed or damaged")]
    Damaged,
    #[error("not a pooltime export (not an age passphrase-encrypted file)")]
    NotAnExport,
    #[error(
        "the export needs more scrypt work (2^{required}) than this machine allows (about 16 \
         seconds, 2^{max})"
    )]
    TooSlow { required: u8, max: u8 },
    #[error("unsupported export: {0}")]
    Unsupported(String),
}

/// Decrypt and validate an export.
pub fn open(bytes: &[u8], passphrase: SecretString) -> Result<Bundle, OpenError> {
    use age::DecryptError as D;
    let id = age::scrypt::Identity::new(passphrase);
    let plain = age::decrypt(&id, bytes).map_err(|e| match e {
        D::DecryptionFailed | D::KeyDecryptionFailed => OpenError::Decrypt,
        D::InvalidMac | D::Io(_) => OpenError::Damaged,
        D::ExcessiveWork { required, target } => OpenError::TooSlow {
            required,
            max: target.saturating_add(4),
        },
        // NoMatchingKeys (an age file for public-key recipients), InvalidHeader, UnknownFormat
        // and anything a newer age adds.
        _ => OpenError::NotAnExport,
    })?;
    parse(&plain)
}

fn parse(plain: &[u8]) -> Result<Bundle, OpenError> {
    #[derive(Deserialize)]
    struct Head {
        format: Option<String>,
        version: Option<u32>,
    }
    let head: Head = serde_json::from_slice(plain).map_err(|_| {
        OpenError::Unsupported("the decrypted content is not a pooltime export".into())
    })?;
    if head.format.as_deref() != Some(FORMAT) {
        return Err(OpenError::Unsupported(
            "the decrypted content is not a pooltime export".into(),
        ));
    }
    match head.version {
        Some(VERSION) => {}
        Some(v) if v > VERSION => {
            return Err(OpenError::Unsupported(format!(
                "format version {v} is newer than this pooltime understands ({VERSION}); \
                 upgrade pooltime"
            )))
        }
        v => {
            return Err(OpenError::Unsupported(format!(
                "unknown format version {}",
                v.map_or("(none)".into(), |v| v.to_string())
            )))
        }
    }
    // serde_json's Display can quote values (tokens): report the position only.
    let b: Bundle = serde_json::from_slice(plain).map_err(|e| {
        OpenError::Unsupported(format!(
            "malformed export (line {} column {})",
            e.line(),
            e.column()
        ))
    })?;
    for a in &b.accounts {
        a.meta
            .validate()
            .map_err(|e| OpenError::Unsupported(format!("account {}: {e}", a.meta.id)))?;
        if let Some(c) = &a.credentials {
            if c.provider != a.meta.provider {
                return Err(OpenError::Unsupported(format!(
                    "account {}: credentials are for a different provider",
                    a.meta.id
                )));
            }
        }
    }
    let mut ids: Vec<&str> = b.accounts.iter().map(|a| a.meta.id.as_str()).collect();
    ids.sort_unstable();
    if ids.windows(2).any(|w| w[0] == w[1]) {
        return Err(OpenError::Unsupported("an account id appears twice".into()));
    }
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::AccountId;
    use age::secrecy::SecretString;
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-11-19 12:00 UTC);

    fn pw(s: &str) -> SecretString {
        SecretString::from(s.to_string())
    }

    fn creds(p: ProviderId) -> Credentials {
        Credentials {
            provider: p,
            access_token: "SECRET-ACCESS".into(),
            refresh_token: Some("SECRET-REFRESH".into()),
            expires_at: Some(datetime!(2026-11-19 13:00 UTC)),
            refresh_expires_at: None,
            scopes: vec![],
            plan: None,
            tier: None,
            openai_account_id: None,
        }
    }

    fn home() -> (tempfile::TempDir, Paths) {
        let d = tempfile::tempdir().unwrap();
        let p = Paths::under(d.path());
        p.ensure().unwrap();
        (d, p)
    }

    fn seed(p: &Paths) {
        let reg = Registry::load(p).unwrap();
        let id: AccountId = "acct-a".parse().unwrap();
        let mut m = AccountMeta::new(id.clone(), ProviderId::Anthropic);
        m.weight = 2.5;
        m.priority = 7;
        m.imported = true;
        m.identity.email = Some("user@example.com".into());
        reg.upsert(m).unwrap();
        reg.write_creds(&id, &creds(ProviderId::Anthropic)).unwrap();
        let id: AccountId = "acct-b".parse().unwrap();
        reg.upsert(AccountMeta::new(id, ProviderId::OpenAi))
            .unwrap();
        fs::write(
            &p.config,
            "port = 4100\n[routing]\nmin_headroom = 0.2\n[[profiles]]\nid = \"main\"\nsettings_dir = \"/x/.claude\"\n",
        )
        .unwrap();
        fs::write(ModelTable::path(p), "mapping_enabled = true\n").unwrap();
    }

    #[test]
    fn collect_seal_open_round_trip() {
        let (_d, p) = home();
        seed(&p);
        let c = collect(&p, NOW).unwrap();
        assert!(c.unreadable.is_empty());
        let sealed = seal(&c.bundle, pw("correct horse"), Some(2)).unwrap();
        let s = String::from_utf8_lossy(&sealed);
        assert!(s.starts_with("age-encryption.org/v1"), "{s}");
        assert!(!s.contains("SECRET") && !s.contains("example.com"));

        let b = open(&sealed, pw("correct horse")).unwrap();
        assert_eq!(b.version, VERSION);
        assert_eq!(b.created_at, NOW);
        assert_eq!(b.provider_counts(), (1, 1));
        let a = &b.accounts[0];
        assert_eq!(a.meta.id.as_str(), "acct-a");
        assert_eq!((a.meta.weight, a.meta.priority), (2.5, 7));
        assert!(!a.meta.imported, "the migration flag stays behind");
        assert_eq!(a.credentials.as_ref(), Some(&creds(ProviderId::Anthropic)));
        assert_eq!(a.login(NOW), Login::Usable);
        assert_eq!(b.accounts[1].login(NOW), Login::NeedsSignIn);
        let cfg = b.config_toml.unwrap();
        assert!(
            cfg.contains("4100") && cfg.contains("min_headroom"),
            "{cfg}"
        );
        assert!(!cfg.contains("profiles"), "{cfg}");
        assert_eq!(b.models_toml.as_deref(), Some("mapping_enabled = true\n"));
    }

    #[test]
    fn wrong_passphrase_and_tampering_fail_cleanly() {
        let (_d, p) = home();
        seed(&p);
        let b = collect(&p, NOW).unwrap().bundle;
        let sealed = seal(&b, pw("right"), Some(2)).unwrap();
        assert!(matches!(
            open(&sealed, pw("wrong")),
            Err(OpenError::Decrypt)
        ));
        // Flip a payload byte (the last one: inside the final STREAM chunk's tag).
        let mut t = sealed.clone();
        *t.last_mut().unwrap() ^= 1;
        let e = open(&t, pw("right")).err().unwrap();
        assert!(matches!(e, OpenError::Damaged | OpenError::Decrypt), "{e}");
        // Truncated.
        let e = open(&sealed[..sealed.len() - 20], pw("right"))
            .err()
            .unwrap();
        assert!(matches!(e, OpenError::Damaged | OpenError::Decrypt), "{e}");
        // Not age at all.
        assert!(matches!(
            open(b"hello", pw("right")),
            Err(OpenError::NotAnExport)
        ));
    }

    /// An export written with age 0.12 (pooltime up to 1.76) still opens: the files outlive the
    /// version that wrote them.
    #[test]
    fn opens_an_export_written_by_an_older_age() {
        const OLD: &str = "\
        6167652d656e6372797074696f6e2e6f72672f76310a2d3e20736372797074206c4f4f345a556a6c70326e4f\
        6176364f6a787630686720320a5839557149457a515843317050542f46306c425068494f3462426731536754\
        3757324f4d6159316b364b550a2d2d2d2065344c6e686131634337464a52417a797a4177456c545a7a707564\
        7356374e6849565359414e753944436f0aa333c373a8c4537317fe95deb9675db56327af616c17014eb36f0f\
        bb516a2f30685ea1e0015c7dadabd0ff9002305433c848f963b7dd9bffab8d05242453ceffcac16e4a535463\
        bafca2d587c8564f482cbe59580e571bf9a7ae661594fdc7badcb05fc89a1a752aaad5d355846c53d3b91ab9\
        ee48c3b739f156a317fd3c755976a939c6bf5449468f4af0568fb93b21a0841f5f607328d1ece929167a03a8";
        let bytes: Vec<u8> = (0..OLD.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&OLD[i..i + 2], 16).unwrap())
            .collect();
        let b = open(&bytes, pw("fixture")).unwrap();
        assert_eq!(b.pooltime_version, "1.76.0");
    }

    #[test]
    fn version_and_format_are_checked() {
        let seal_json = |v: serde_json::Value| {
            let r = {
                let mut r = age::scrypt::Recipient::new(pw("p"));
                r.set_work_factor(2);
                r
            };
            age::encrypt(&r, v.to_string().as_bytes()).unwrap()
        };
        let e = open(&seal_json(serde_json::json!({"hello": 1})), pw("p"))
            .err()
            .unwrap();
        assert!(e.to_string().contains("not a pooltime export"), "{e}");
        let e = open(
            &seal_json(serde_json::json!({"format": FORMAT, "version": 99})),
            pw("p"),
        )
        .err()
        .unwrap();
        assert!(e.to_string().contains("upgrade pooltime"), "{e}");
        let e = open(
            &seal_json(serde_json::json!({"format": FORMAT, "version": 1, "accounts": 3})),
            pw("p"),
        )
        .err()
        .unwrap();
        assert!(e.to_string().contains("malformed"), "{e}");
    }

    #[test]
    fn transfer_stash_and_reclaim_hold_the_locks_and_clear_a_lock_only_leftover() {
        let (_d, p) = home();
        seed(&p);
        let held = lock_all(&p).unwrap();
        assert_eq!(held.len(), 2);
        let stash_dir = stash_path(&p, NOW);
        assert!(stash_dir.ends_with("transferred/20261119T120000Z"));
        let moved = stash(&p, held, &stash_dir).unwrap();
        assert_eq!(moved.len(), 2);
        let reg = Registry::load(&p).unwrap();
        assert!(reg.list().is_empty(), "out of the pool");
        assert_eq!(stashes(&p).len(), 1);
        // A second transfer in the same second gets its own directory.
        assert!(stash_path(&p, NOW).ends_with("20261119T120000Z-2"));

        // A refresh that was waiting on the lock recreated an empty dir with just the lock.
        let id: AccountId = "acct-a".parse().unwrap();
        drop(reg.lock(&id).unwrap());
        let plan = reclaim(&p, &stash_dir, true).unwrap();
        assert_eq!(plan.len(), 2);
        let done = reclaim(&p, &stash_dir, false).unwrap();
        assert!(
            done.iter().all(|r| matches!(r, Reclaim::Restored(_))),
            "{done:?}"
        );
        assert_eq!(Registry::load(&p).unwrap().list().len(), 2);
        assert!(!stash_dir.exists());
        assert_eq!(
            Registry::load(&p).unwrap().read_creds(&id).unwrap(),
            Some(creds(ProviderId::Anthropic))
        );
    }

    #[test]
    fn supersede_moves_only_older_copies_and_never_deletes() {
        let (_d, p) = home();
        seed(&p);
        let dir = stash_path(&p, NOW);
        stash(&p, lock_all(&p).unwrap(), &dir).unwrap();
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(stash_time(&name), Some(NOW));
        assert_eq!(stash_time(&format!("{name}-2")), Some(NOW));

        // An import of an *older* export (made before this transfer) leaves the copies alone.
        let older = NOW - time::Duration::hours(1);
        assert_eq!(supersede_stashed(&p, &["acct-a", "acct-b"], older), 0);
        assert!(dir.join("acct-a/credentials.json").is_file());
        // Nor does one from the same moment.
        assert_eq!(supersede_stashed(&p, &["acct-a"], NOW), 0);

        // A newer export: moved aside, not deleted; only the named account.
        let newer = NOW + time::Duration::hours(1);
        assert_eq!(supersede_stashed(&p, &["acct-a", "acct-z"], newer), 1);
        assert!(dir.join("acct-b").is_dir());
        let aside = p.home.join(SUPERSEDED_DIR).join(&name).join("acct-a");
        assert_eq!(
            Registry::load(&p).unwrap().list().len(),
            0,
            "nothing went back into the pool"
        );
        assert!(aside.join("credentials.json").is_file());
        assert_eq!(supersede_stashed(&p, &["acct-b"], newer), 1);
        assert!(!dir.exists(), "an emptied transfer is removed");
    }

    fn sealed_ok(file: &std::path::Path) -> Bundle {
        open(&fs::read(file).unwrap(), pw("pw")).unwrap()
    }

    #[test]
    fn transfer_out_writes_the_file_only_once_the_accounts_are_out() {
        let (d, p) = home();
        seed(&p);
        let file = d.path().join("pool.age");
        let out = transfer_out(
            &p,
            &file,
            pw("pw"),
            NOW,
            || Ok(None),
            Some(2),
            FailPoint::None,
        )
        .unwrap();
        assert_eq!(out.moved.len(), 2);
        assert!(Registry::load(&p).unwrap().list().is_empty());
        let b = sealed_ok(&file);
        assert!(b.transfer);
        assert_eq!(b.accounts.len(), 2);
        assert!(!d.path().join("pool.age.partial").exists());
    }

    #[test]
    fn a_crash_after_the_write_leaves_the_accounts_and_no_file() {
        let (d, p) = home();
        seed(&p);
        let file = d.path().join("pool.age");
        let e = transfer_out(
            &p,
            &file,
            pw("pw"),
            NOW,
            || Ok(None),
            Some(2),
            FailPoint::AfterWrite,
        );
        assert!(e.is_err());
        assert!(!file.exists(), "no importable file");
        assert_eq!(
            Registry::load(&p).unwrap().list().len(),
            2,
            "still in the pool"
        );
        // Only a `.partial` file is left, as a crash would leave it.
        assert!(d.path().join("pool.age.partial").exists());
        // The locks were released: the next try works.
        transfer_out(
            &p,
            &file,
            pw("pw"),
            NOW,
            || Ok(None),
            Some(2),
            FailPoint::None,
        )
        .unwrap();
        assert!(sealed_ok(&file).transfer);
    }

    #[test]
    fn a_move_failing_partway_moves_everything_back() {
        let (d, p) = home();
        seed(&p);
        let file = d.path().join("pool.age");
        let e = transfer_out(
            &p,
            &file,
            pw("pw"),
            NOW,
            || Ok(None),
            Some(2),
            FailPoint::MidStash,
        )
        .err()
        .unwrap();
        assert!(
            format!("{e:#}").contains("nothing was transferred"),
            "{e:#}"
        );
        assert_eq!(Registry::load(&p).unwrap().list().len(), 2);
        assert!(!file.exists() && !d.path().join("pool.age.partial").exists());
        assert!(stashes(&p).is_empty(), "no stash left behind");

        // A real failure partway: acct-a (first) moves, acct-b cannot (moving a directory to
        // another parent needs write access to it, for its `..` entry).
        use std::os::unix::fs::PermissionsExt;
        let acct_b = p.accounts.join("acct-b");
        fs::set_permissions(&acct_b, fs::Permissions::from_mode(0o500)).unwrap();
        let e = transfer_out(
            &p,
            &file,
            pw("pw"),
            NOW,
            || Ok(None),
            Some(2),
            FailPoint::None,
        );
        fs::set_permissions(&acct_b, fs::Permissions::from_mode(0o700)).unwrap();
        let e = e.err().expect("acct-b cannot move");
        assert!(
            format!("{e:#}").contains("nothing was transferred"),
            "{e:#}"
        );
        assert!(
            p.accounts.join("acct-a/credentials.json").is_file(),
            "acct-a moved back"
        );
        assert_eq!(Registry::load(&p).unwrap().list().len(), 2);
        assert!(!file.exists() && !d.path().join("pool.age.partial").exists());
        assert!(stashes(&p).is_empty());
    }

    #[test]
    fn history_snapshot_round_trips_and_bad_ones_are_refused() {
        let (_d, p) = home();
        assert!(snapshot_db(&p).unwrap().is_none());
        drop(crate::store::Store::open(&p.db).unwrap());
        let bytes = snapshot_db(&p).unwrap().unwrap();
        assert!(bytes.starts_with(b"SQLite format 3\0"));
        let (_d2, q) = home();
        restore_db(&q, &bytes).unwrap();
        drop(crate::store::Store::open(&q.db).unwrap());
        let scratch = q.home.join("scratch.db");
        assert!(check_db(b"not a database", &scratch).is_err());
        // A schema newer than this build.
        let newer = q.home.join("newer.db");
        {
            let c = rusqlite::Connection::open(&newer).unwrap();
            c.execute_batch("CREATE TABLE t(x); PRAGMA user_version = 999;")
                .unwrap();
        }
        let e = check_db(&fs::read(&newer).unwrap(), &scratch).unwrap_err();
        assert!(format!("{e:#}").contains("v999"), "{e:#}");
    }

    #[test]
    fn expiry_rules() {
        let mut c = creds(ProviderId::Anthropic);
        assert!(!expired(&c, NOW));
        c.expires_at = Some(datetime!(2026-11-01 0:00 UTC));
        assert!(!expired(&c, NOW), "an old access token refreshes");
        c.refresh_token = None;
        assert!(expired(&c, NOW));
        let mut c = creds(ProviderId::Anthropic);
        c.refresh_expires_at = Some(datetime!(2026-11-18 0:00 UTC));
        assert!(expired(&c, NOW));
    }

    #[test]
    fn merge_config_keeps_this_machines_profiles_and_network_settings() {
        let no_env = |_: &str| None;
        let incoming = "port = 4100\nproxy_key = \"OLD-KEY\"\n[routing]\nmin_headroom = 0.3\n\
                        [[profiles]]\nid = \"old\"\nsettings_dir = \"/old\"\n";
        let here = "port = 3460\nproxy_key = \"NEW-KEY\"\n[[profiles]]\nid = \"new\"\n\
                    settings_dir = \"/new\"\n";
        let m = merge_config(incoming, Some(here), false, no_env).unwrap();
        let out = &m.text;
        assert!(out.contains("3460") && out.contains("NEW-KEY"), "{out}");
        assert!(!out.contains("4100") && !out.contains("OLD-KEY"), "{out}");
        assert!(out.contains("/new") && !out.contains("/old"), "{out}");
        assert!(out.contains("min_headroom = 0.3"), "{out}");
        assert_eq!(m.kept_network, ["port", "proxy_key"]);
        assert_eq!(m.changed, ["routing.min_headroom"]);

        let m = merge_config(incoming, Some(here), true, no_env).unwrap();
        assert!(
            m.text.contains("4100") && m.text.contains("OLD-KEY"),
            "{}",
            m.text
        );
        assert!(m.kept_network.is_empty());
        assert_eq!(m.changed, ["port", "proxy_key", "routing.min_headroom"]);

        // A fresh machine: defaults stand in for this machine's values.
        let m = merge_config(incoming, None, false, no_env).unwrap();
        assert!(
            !m.text.contains("profiles") && !m.text.contains("port"),
            "{}",
            m.text
        );
        assert_eq!(m.kept_network, ["port", "proxy_key"]);

        assert!(merge_config("port = \"x\"", None, false, no_env).is_err());
        // Full validation: a network bind without a proxy key is refused.
        let open = "host = \"0.0.0.0\"\n";
        let e = merge_config(open, None, true, no_env).err().unwrap();
        assert!(format!("{e:#}").contains("loopback"), "{e:#}");
        assert!(merge_config(open, None, true, |k: &str| {
            (k == "POOLTIME_PROXY_KEY").then(|| "k".to_string())
        })
        .is_ok());
    }
}
