//! The `bw` source: deploy keys from a collection the fleet account can read, through Bitwarden's
//! CLI in pooltime's own state folder (`BITWARDENCLI_APPDATA_DIR`), so a `bw` login the owner
//! may have is never touched. Credentials reach `bw` only in its environment, each only in the
//! step that needs it; nothing `bw` prints is shown before it is cleaned of values and the account.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;

use super::{valid_name, CredStore, Creds, Keys, Secret, SecretSource};

/// The variable `bw unlock --passwordenv` reads the master password from.
pub const PASSWORD_ENV: &str = "POOLTIME_BW_PASSWORD";

/// What to do when `bw` isn't installed.
pub const INSTALL_HINT: &str =
    "the Bitwarden CLI (bw) is not installed: brew install bitwarden-cli";

/// What to do when the login doesn't work.
const SETUP_AGAIN: &str = "run pooltime secrets setup";

/// The `PATH` `bw` runs with, whatever this process has: Homebrew's, then the system's.
const BW_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin";

/// Of this process's variables (`vars`), the only ones `bw` gets, with `HOME` set to `home`
/// (this user's, from the user database) and `PATH` to [`BW_PATH`]; pooltime adds its own
/// (`BITWARDENCLI_APPDATA_DIR`, `BW_*`, the password) per step. Nothing else goes through: not
/// `NODE_OPTIONS` or another `NODE_*` (bw is a Node program, and these load code into it),
/// `DYLD_*`, a `PATH` of the caller's, or any `BW_*` that changes what it prints. The proxy
/// variables go through, so `bw` reaches Bitwarden where only a proxy can. `NODE_EXTRA_CA_CERTS`
/// does not, on purpose: it would make `bw` trust another certificate authority, so a
/// Bitwarden server behind a private CA isn't supported with the fleet login.
fn bw_env(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    home: Option<&Path>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    const KEPT: [&str; 9] = [
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "http_proxy",
        "https_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "no_proxy",
        "NO_PROXY",
    ];
    let mut env: Vec<_> = vars.filter(|(k, _)| KEPT.iter().any(|w| k == w)).collect();
    env.extend(home.map(|h| ("HOME".into(), h.as_os_str().to_owned())));
    env.push(("PATH".into(), BW_PATH.into()));
    env
}

/// How long one `bw` step may take (a sync of a big vault on a slow link).
const STEP_TIMEOUT: Duration = Duration::from_secs(120);

/// Where `bw` is looked for: where Homebrew puts it on macOS, then Linuxbrew's and the
/// system's place (for `pooltime secrets add` on Linux), and nowhere else. Never on `PATH`,
/// which a session can put a `bw` of its own ahead on.
const BW_AT: [&str; 4] = [
    "/opt/homebrew/bin/bw",
    "/usr/local/bin/bw",
    "/home/linuxbrew/.linuxbrew/bin/bw",
    "/usr/bin/bw",
];

/// `bw`'s state folder under `home`: `~/.pooltime/secrets/bw`.
pub fn state_dir(home: &Path) -> PathBuf {
    home.join(".pooltime/secrets/bw")
}

/// The first of `at` that is a file.
fn find_bw_at(at: &[&Path]) -> Option<PathBuf> {
    at.iter().find(|f| f.is_file()).map(|f| f.to_path_buf())
}

/// `bw` where Homebrew puts it ([`BW_AT`]).
pub fn find_bw() -> Option<PathBuf> {
    find_bw_at(&BW_AT.map(Path::new))
}

/// Creates the state folder `dir` (mode 0700) if missing, and refuses one others can use, or a
/// symlink at it or above it.
pub fn private_state(dir: &Path) -> Result<()> {
    super::store::private_folder(dir)
}

/// How long a `pooltime secrets` command waits for another one to finish with `bw`: longer than
/// any one `bw` step may take ([`STEP_TIMEOUT`]), so a slow but working sync isn't taken for a
/// stuck one.
pub const LOCK_WAIT: Duration = Duration::from_secs(300);

/// Holds the lock on `bw`'s state (`bw.lock` beside the state folder) until dropped.
pub struct StateLock(File);

impl Drop for StateLock {
    /// Unlocked, not just closed: a child another thread is starting at this moment has a copy of
    /// the open file until it runs its program, and the lock would last as long.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// The error when another `pooltime secrets` command kept the lock past the wait. Callers that
/// shouldn't wait long (the doctor) look for it with `downcast_ref`.
#[derive(Debug)]
pub struct Busy(pub Duration);

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "another pooltime secrets command is using Bitwarden on this machine (waited {}s for \
             it to finish unlocking, syncing and reading the vault): try again when it has \
             finished",
            self.0.as_secs()
        )
    }
}

impl std::error::Error for Busy {}

/// Takes the lock on `bw`'s state folder `dir`, waiting up to [`LOCK_WAIT`] for another
/// `pooltime secrets` command (here or in another process) to finish with it. Held for setup's
/// reset and for the whole unlock, read and lock of every read, so two of them never change
/// `bw`'s state at once. Not re-entrant: a second take in the same process, while the first is
/// held, waits for itself and fails with [`Busy`], so never nest it.
pub fn lock_state(dir: &Path) -> Result<StateLock> {
    lock_state_within(dir, LOCK_WAIT)
}

/// [`lock_state`], waiting at most `wait` (`Duration::ZERO`: one try).
pub fn lock_state_within(dir: &Path, wait: Duration) -> Result<StateLock> {
    let folder = dir.parent().unwrap_or(Path::new("."));
    super::store::private_folder(folder)?;
    let path = folder.join("bw.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(StateLock(file)),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(TryLockError::WouldBlock) => return Err(Busy(wait).into()),
            Err(TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("lock {}", path.display()))
            }
        }
    }
}

/// Starts `bw` afresh in the state folder `dir`: empties it (keeping it, mode 0700), so the next
/// read logs in with the login saved now, not whatever `bw` kept from an older one.
pub fn reset_state(dir: &Path) -> Result<()> {
    let lock = lock_state(dir)?;
    clear_state(dir, &lock)
}

/// [`reset_state`] with the lock already held (`_held`, taken on `dir`): for a caller that
/// changes the login under the same lock (the fleet agent).
pub fn clear_state(dir: &Path, _held: &StateLock) -> Result<()> {
    // Above `dir`, a link would make the removal reach outside pooltime's folder.
    if let Some(parent) = dir.parent() {
        super::store::refuse_links(parent)?;
    }
    match std::fs::symlink_metadata(dir) {
        // A link is removed itself, never what it points to.
        Ok(m) if !m.is_dir() => std::fs::remove_file(dir),
        Ok(_) => std::fs::remove_dir_all(dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
    .with_context(|| format!("clear {}", dir.display()))?;
    private_state(dir)
}

/// The version `bw` at `bw` reports, run in the state folder `dir` like every other `bw` run.
pub fn version(bw: &Path, dir: &Path) -> Result<String> {
    private_state(dir)?;
    let out = run_bw(bw, dir, &["--version"], &[])?;
    let v = out.stdout.lines().next().unwrap_or_default().trim();
    if !out.ok || v.is_empty() || v.len() > 40 {
        bail!("bw --version did not say its version");
    }
    Ok(v.to_owned())
}

/// Runs `bw args…` in the state folder `dir` with only `env` of pooltime's variables set.
fn run_bw(bw: &Path, dir: &Path, args: &[&str], env: &[(&str, &Secret)]) -> Result<Out> {
    let mut cmd = Command::new(bw);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .envs(bw_env(
            std::env::vars_os(),
            super::home::passwd_home().as_deref(),
        ));
    cmd.env("BITWARDENCLI_APPDATA_DIR", dir)
        .env("BW_NOINTERACTION", "true");
    for (k, v) in env {
        cmd.env(k, v.expose());
    }
    let step = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
    let mut child =
        crate::util::spawn_retrying(&mut cmd).with_context(|| format!("run bw {step}"))?;
    // Read while it runs: a big vault fills a pipe.
    let drain = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut b);
            }
            String::from_utf8_lossy(&b).into_owned()
        })
    };
    let out = drain(child.stdout.take().map(|r| Box::new(r) as _));
    let err = drain(child.stderr.take().map(|r| Box::new(r) as _));
    let status =
        crate::util::wait_with_deadline(&mut child, STEP_TIMEOUT, Duration::from_millis(20))
            .with_context(|| format!("wait for bw {step}"))?;
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    let Some(status) = status else {
        bail!(
            "bw {step} did not finish within {}s",
            STEP_TIMEOUT.as_secs()
        );
    };
    Ok(Out {
        ok: status.success(),
        stdout,
        stderr,
    })
}

/// Reads a collection through `bw`.
pub struct BwSource {
    bw: PathBuf,
    dir: PathBuf,
    /// The login used: the one given, or (with `reload`) the one in the file once the state lock
    /// is held.
    creds: std::sync::Mutex<Creds>,
    /// The login file, read again under the state lock ([`BwSource::reload_from`]).
    reload: Option<PathBuf>,
    /// How long a read waits for the state lock ([`LOCK_WAIT`] unless set).
    lock_wait: Duration,
}

/// One `bw` run's output.
struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

#[derive(Deserialize)]
struct Status {
    status: String,
    /// The account `bw` is logged in as (absent when it isn't).
    #[serde(default, rename = "userId")]
    user_id: Option<String>,
}

#[derive(Deserialize)]
struct Collection {
    id: String,
    name: String,
}

#[derive(Deserialize)]
pub(super) struct Item {
    pub(super) name: String,
    #[serde(rename = "type")]
    pub(super) kind: u8,
    #[serde(default, rename = "collectionIds")]
    collection_ids: Option<Vec<String>>,
    #[serde(default)]
    pub(super) login: Option<Login>,
    #[serde(default)]
    pub(super) fields: Option<Vec<Field>>,
    #[serde(default)]
    pub(super) notes: Option<Secret>,
}

impl Item {
    /// The value of the key this item is under its own name (its custom fields are keys of their
    /// own): a Login's password, or a marked note's text without the line ending an edit by hand
    /// may have left. Else why no machine reads one from it.
    pub(super) fn own_value(&self) -> std::result::Result<Secret, NoValue> {
        let value = match self.kind {
            LOGIN => self.login.as_ref().and_then(|l| l.password.clone()),
            SECURE_NOTE if self.is_key_note() => self
                .notes
                .as_ref()
                .map(|n| Secret::new(n.expose().trim_end_matches(['\r', '\n']))),
            SECURE_NOTE => return Err(NoValue::Unmarked),
            _ => return Err(NoValue::OtherType),
        };
        let value = value
            .filter(|v| !v.expose().is_empty())
            .ok_or(NoValue::Empty)?;
        if self.kind == SECURE_NOTE && value.expose().contains(['\r', '\n']) {
            return Err(NoValue::LineBreak);
        }
        Ok(value)
    }

    /// A Secure Note marked as a key ([`super::KEY_NOTE_FIELD`]).
    fn is_key_note(&self) -> bool {
        self.kind == SECURE_NOTE
            && self.fields.iter().flatten().any(|f| {
                f.kind == CHECKBOX_FIELD
                    && f.name.as_deref() == Some(super::KEY_NOTE_FIELD)
                    && f.value.as_ref().is_some_and(|v| v.expose() == "true")
            })
    }
}

/// Why an item is no key under its own name ([`Item::own_value`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoValue {
    /// A Secure Note without the mark ([`super::KEY_NOTE_FIELD`]).
    Unmarked,
    /// No password, or a marked note with no text.
    Empty,
    /// A marked note whose text has a line break inside: `add` makes notes of one line, so what
    /// the value is meant to be can't be told.
    LineBreak,
    /// Neither a Login nor a Secure Note.
    OtherType,
}

#[derive(Deserialize)]
pub(super) struct Login {
    #[serde(default)]
    pub(super) password: Option<Secret>,
}

#[derive(Deserialize)]
pub(super) struct Field {
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) value: Option<Secret>,
    #[serde(rename = "type")]
    pub(super) kind: u8,
}

/// Bitwarden's item type for a Login.
pub(super) const LOGIN: u8 = 1;
/// Bitwarden's item type for a Secure Note.
pub(super) const SECURE_NOTE: u8 = 2;
/// Custom field types that hold a value: text and hidden (not boolean or linked).
pub(super) const VALUE_FIELDS: [u8; 2] = [0, 1];
/// The custom field type of a checkbox (its value is `true` or `false`).
pub(super) const CHECKBOX_FIELD: u8 = 2;

impl BwSource {
    /// `bw` as found on `PATH` (or where Homebrew puts it), with its state in `dir`.
    pub fn new(dir: PathBuf, creds: Creds) -> Result<Self> {
        let bw = find_bw().ok_or_else(|| anyhow!(INSTALL_HINT))?;
        Ok(Self::with_program(bw, dir, creds))
    }

    /// `bw` at `bw`, with its state in `dir`.
    pub fn with_program(bw: PathBuf, dir: PathBuf, creds: Creds) -> Self {
        BwSource {
            bw,
            dir,
            creds: std::sync::Mutex::new(creds),
            reload: None,
            lock_wait: LOCK_WAIT,
        }
    }

    /// Reads the login from the file at `path` again once the state lock is held, and uses that:
    /// the fleet agent may have replaced it (under the same lock) since it was first read.
    pub fn reload_from(mut self, path: PathBuf) -> Self {
        self.reload = Some(path);
        self
    }

    fn creds(&self) -> Creds {
        self.creds.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Waits at most `wait` for the state lock, then fails with [`Busy`].
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
        self
    }

    fn run(&self, args: &[&str], env: &[(&str, &Secret)]) -> Result<Out> {
        run_bw(&self.bw, &self.dir, args, env)
    }

    /// Runs a step that must succeed: its stdout, or an error saying what failed (`hint`), with
    /// `bw`'s first line of complaint cleaned of values and the account.
    fn step(&self, args: &[&str], env: &[(&str, &Secret)], hint: &str) -> Result<String> {
        let out = self.run(args, env)?;
        if out.ok {
            return Ok(out.stdout);
        }
        let creds = self.creds();
        let mut known: Vec<&str> = [&creds.client_id, &creds.client_secret, &creds.password]
            .iter()
            .map(|s| s.expose())
            .collect();
        // The API key's id is `user.<uuid>`: bw may say the uuid alone.
        known.extend(creds.client_id.expose().strip_prefix("user."));
        known.extend(env.iter().map(|(_, v)| v.expose()));
        let detail = clean(&out.stderr, &known);
        let step = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        if detail.is_empty() {
            bail!("bw {step} failed: {hint}");
        }
        bail!("bw {step} failed ({detail}): {hint}")
    }

    /// Unlocks the vault, gives `f` the session, and locks again whatever `f` returns, all under
    /// [`lock_state`]. A vault found unlocked is locked first.
    fn unlocked<T>(&self, f: impl FnOnce(&Secret) -> Result<T>) -> Result<T> {
        // Held until this returns, after the lock below.
        let lock = lock_state_within(&self.dir, self.lock_wait)?;
        // The login as it is now: the fleet agent changes it only under this lock.
        if let Some(path) = &self.reload {
            let now = super::store::FileStore::new(path.clone())
                .load()?
                .ok_or_else(|| anyhow!("no Bitwarden login on this machine: {SETUP_AGAIN}"))?;
            *self.creds.lock().unwrap_or_else(|p| p.into_inner()) = now;
        }
        let creds = self.creds();
        private_state(&self.dir)?;
        let status = self.step(&["status"], &[], "is bw working?")?;
        let mut status: Status =
            parse_json(&status).context("bw status printed something unexpected")?;
        // Logged in as another account than this login's (a login changed under a state that
        // outlived it): start afresh, as setup does.
        let ours = creds.client_id.expose().strip_prefix("user.");
        if let (Some(ours), Some(theirs)) = (ours, status.user_id.as_deref()) {
            if status.status != "unauthenticated" && !theirs.eq_ignore_ascii_case(ours) {
                let _ = self.run(&["logout"], &[]);
                clear_state(&self.dir, &lock)?;
                status.status = "unauthenticated".into();
            }
        }
        if status.status == "unlocked" {
            // A safety net that rarely applies: real `bw` reports `unlocked` only with BW_SESSION
            // set, and pooltime removes it, so a pooltime killed before its lock ran usually
            // leaves a vault `bw status` calls locked.
            self.step(
                &["lock"],
                &[],
                "couldn't lock the vault a previous run left unlocked",
            )?;
        }
        if status.status == "unauthenticated" {
            self.step(
                &["login", "--apikey"],
                &[
                    ("BW_CLIENTID", &creds.client_id),
                    ("BW_CLIENTSECRET", &creds.client_secret),
                ],
                &format!("the fleet account's API key was refused: {SETUP_AGAIN}"),
            )?;
        }
        let session = self.step(
            &["unlock", "--raw", "--passwordenv", PASSWORD_ENV],
            &[(PASSWORD_ENV, &creds.password)],
            &format!("couldn't unlock (has the fleet account's password changed?): {SETUP_AGAIN}"),
        )?;
        let session = Secret::new(session.trim());
        if session.expose().is_empty() {
            bail!("bw unlock gave no session: {SETUP_AGAIN}");
        }
        // Locks on every way out, a panic included; the normal path locks below and checks it.
        let guard = Relock {
            src: self,
            session: Some(session),
        };
        let session = guard.session.as_ref().expect("set above");
        let got = (|| {
            self.step(&["sync"], &[("BW_SESSION", session)], "is the network up?")?;
            f(session)
        })();
        let locked = guard.lock();
        match (got, locked) {
            (Ok(got), Ok(())) => Ok(got),
            (Err(e), Ok(())) | (Ok(_), Err(e)) => Err(e),
            (Err(read), Err(lock)) => Err(anyhow!("{read:#}; then {lock:#}")),
        }
    }

    fn list_collections(&self, session: &Secret) -> Result<Vec<Collection>> {
        let out = self.step(
            &["list", "collections"],
            &[("BW_SESSION", session)],
            "couldn't list the collections",
        )?;
        parse_json(&out).context("bw list collections printed something unexpected")
    }
}

impl SecretSource for BwSource {
    fn collections(&self) -> Result<Vec<String>> {
        self.unlocked(|session| {
            let mut names: Vec<String> = self
                .list_collections(session)?
                .into_iter()
                .map(|c| c.name)
                .collect();
            names.sort();
            Ok(names)
        })
    }

    fn keys(&self, collection: &str) -> Result<(Keys, Vec<String>)> {
        self.unlocked(|session| {
            let (id, items) = self.items(session, collection)?;
            to_keys(items, &id, collection)
        })
    }

    fn entries(&self, collection: &str) -> Result<super::Entries> {
        self.unlocked(|session| {
            let (id, items) = self.items(session, collection)?;
            let files = to_files(&items, &id)?;
            let (keys, _) = to_keys(items, &id, collection)?;
            Ok(super::Entries { keys, files })
        })
    }
}

impl BwSource {
    /// The id of the collection named `collection` and its items, with the vault unlocked.
    fn items(&self, session: &Secret, collection: &str) -> Result<(String, Vec<Item>)> {
        let all = self.list_collections(session)?;
        let id = collection_id(&all, collection)?.to_owned();
        let out = self.step(
            &["list", "items", "--collectionid", &id],
            &[("BW_SESSION", session)],
            "couldn't list the collection's items",
        )?;
        let items: Vec<Item> =
            parse_json(&out).context("bw list items printed something unexpected")?;
        Ok((id, items))
    }
}

/// The id of the one collection named `collection` in `all`, else why not (the names seen).
fn collection_id<'a>(all: &'a [Collection], collection: &str) -> Result<&'a str> {
    let ids: Vec<&str> = all
        .iter()
        .filter(|c| c.name == collection)
        .map(|c| c.id.as_str())
        .collect();
    match ids[..] {
        [id] => Ok(id),
        [] => {
            let mut seen: Vec<&str> = all.iter().map(|c| c.name.as_str()).collect();
            seen.sort();
            let seen = if seen.is_empty() {
                "none".to_owned()
            } else {
                seen.join(", ")
            };
            bail!("no collection named {collection:?}: the fleet account sees {seen}");
        }
        _ => bail!("more than one collection is named {collection:?}: rename one in Bitwarden"),
    }
}

/// Runs `bw lock` for an unlocked session when dropped, best effort, unless [`Relock::lock`] ran.
struct Relock<'a> {
    src: &'a BwSource,
    session: Option<Secret>,
}

impl Relock<'_> {
    /// Locks, and says whether that worked.
    fn lock(mut self) -> Result<()> {
        let session = self.session.take().expect("locked once");
        self.src
            .step(
                &["lock"],
                &[("BW_SESSION", &session)],
                "the vault may still be unlocked",
            )
            .map(drop)
    }
}

impl Drop for Relock<'_> {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            let _ = self.src.run(&["lock"], &[("BW_SESSION", &session)]);
        }
    }
}

/// `text` as JSON, without serde's message (it can quote a value).
fn parse_json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_str(text.trim()).map_err(|_| anyhow!("not the JSON pooltime expects"))
}

/// The keys in `items` of the collection `id` (named `collection`), and the names skipped.
fn to_keys(items: Vec<Item>, id: &str, collection: &str) -> Result<(Keys, Vec<String>)> {
    let mut keys = BTreeMap::new();
    let mut skipped = Vec::new();
    let mut broken = Vec::new();
    let mut add = |name: String, value: Secret| -> Result<()> {
        if !valid_name(&name) {
            if !skipped.contains(&name) {
                skipped.push(name);
            }
            return Ok(());
        }
        if keys.contains_key(&name) {
            bail!(
                "the key {name} appears more than once in the {collection} collection: rename or \
                 remove one in Bitwarden"
            );
        }
        keys.insert(name, value);
        Ok(())
    };
    for item in items {
        if !in_collection(&item, id) || item.name.starts_with(super::FILE_PREFIX) {
            continue;
        }
        match item.own_value() {
            Ok(v) => add(item.name, v)?,
            // Never half a value, nor one with a line break nobody meant: named instead.
            Err(NoValue::LineBreak) => broken.push(item.name),
            Err(_) => {}
        }
        for f in item.fields.unwrap_or_default() {
            if let (true, Some(name), Some(value)) =
                (VALUE_FIELDS.contains(&f.kind), f.name, f.value)
            {
                add(name, value)?;
            }
        }
    }
    for n in broken {
        if !skipped.contains(&n) {
            skipped.push(n);
        }
    }
    Ok((Keys::from(keys), skipped))
}

/// Whether `item` is in the collection `id` (an item that doesn't say is taken to be: `bw`
/// listed it for that collection).
fn in_collection(item: &Item, id: &str) -> bool {
    item.collection_ids
        .as_ref()
        .is_none_or(|c| c.iter().any(|c| c == id))
}

/// The file items in `items` of the collection `id`: [`super::FILE_PREFIX`] names, each with its
/// notes (the file's bytes in base64). Two items for one file are refused.
fn to_files(items: &[Item], id: &str) -> Result<BTreeMap<String, Secret>> {
    let mut out = BTreeMap::new();
    for item in items {
        if !in_collection(item, id) || !item.name.starts_with(super::FILE_PREFIX) {
            continue;
        }
        let Some(notes) = item.notes.clone().filter(|n| !n.expose().trim().is_empty()) else {
            continue;
        };
        if out.insert(item.name.clone(), notes).is_some() {
            bail!(
                "the file {} appears more than once in the collection: remove one in Bitwarden",
                item.name
            );
        }
    }
    Ok(out)
}

/// The longest detail of `bw`'s shown in an error.
const DETAIL_MAX: usize = 200;

/// The first line of `text` that says something, with `known` values, anything that looks like
/// an email address and the password variable's name taken out, then credential shapes masked.
fn clean(text: &str, known: &[&str]) -> String {
    let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty()) else {
        return String::new();
    };
    let mut line = line.to_owned();
    for v in known.iter().filter(|v| !v.is_empty()) {
        line = line.replace(v, "<redacted>");
    }
    line = line.replace(PASSWORD_ENV, "the password variable");
    let line = line
        .split(' ')
        .map(|w| if w.contains('@') { "<account>" } else { w })
        .collect::<Vec<_>>()
        .join(" ");
    let mut line = crate::redact::redact(&line, "***");
    if line.len() > DETAIL_MAX {
        let mut end = DETAIL_MAX;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        line.push('…');
    }
    line
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::secrets::Secret;
    use std::os::unix::fs::PermissionsExt;

    /// A stub `bw` in a temp dir: it appends one line per run to `log` (its argv, then the
    /// variables pooltime may set), fails a step when `fail-<step>` exists (printing that file to
    /// stderr), and otherwise prints canned output (`collections.json`, `items.json`). Its status
    /// is `locked` once `login` has written `data.json` into the state folder, `unauthenticated`
    /// before; a `status.json` overrides that.
    pub(crate) struct Stub {
        tmp: tempfile::TempDir,
    }

    const STUB: &str = r#"#!/bin/sh
d="$(dirname "$0")"
{
  printf 'argv:'
  for a in "$@"; do printf ' %s' "$a"; done
  printf ' | dir=%s id=%s secret=%s pw=%s session=%s\n' "$BITWARDENCLI_APPDATA_DIR" \
    "$BW_CLIENTID" "$BW_CLIENTSECRET" "$POOLTIME_BW_PASSWORD" "$BW_SESSION"
} >> "$d/log"
step="$1"
[ "$1" = list ] && step="list-$2"
if [ -f "$d/fail-$step" ]; then cat "$d/fail-$step" >&2; exit 1; fi
case "$step" in
  status)
    if [ -f "$d/status.json" ]; then cat "$d/status.json"
    elif [ -f "$BITWARDENCLI_APPDATA_DIR/data.json" ]; then echo '{"status":"locked"}'
    else echo '{"status":"unauthenticated"}'; fi ;;
  login) echo "You are logged in!"; echo '{}' > "$BITWARDENCLI_APPDATA_DIR/data.json" ;;
  unlock) printf 'SESSION-FAKE' ;;
  sync) echo "Syncing complete." ;;
  list-collections) cat "$d/collections.json" ;;
  list-items) cat "$d/items.json" ;;
  lock) echo "Your vault is locked." ;;
  logout) echo "You have logged out." ;;
  --version) echo "2025.12.0" ;;
  env) env ;;
  *) echo "unknown $step" >&2; exit 2 ;;
esac
"#;

    impl Stub {
        pub(crate) fn new() -> Stub {
            let tmp = tempfile::tempdir().unwrap();
            let bw = tmp.path().join("bw");
            std::fs::write(&bw, STUB).unwrap();
            std::fs::set_permissions(&bw, std::fs::Permissions::from_mode(0o755)).unwrap();
            let s = Stub { tmp };
            s.put(
                "collections.json",
                r#"[{"id":"c-deploy","organizationId":"o-1","name":"Deploy"},
                    {"id":"c-other","organizationId":"o-1","name":"Other"}]"#,
            );
            s.put("items.json", "[]");
            s
        }

        pub(crate) fn put(&self, name: &str, text: &str) {
            std::fs::write(self.tmp.path().join(name), text).unwrap();
        }

        pub(crate) fn state(&self) -> PathBuf {
            self.tmp.path().join("home/.pooltime/secrets/bw")
        }

        /// The stub `bw` itself.
        pub(crate) fn bw(&self) -> PathBuf {
            self.tmp.path().join("bw")
        }

        fn source(&self) -> BwSource {
            BwSource::with_program(self.tmp.path().join("bw"), self.state(), creds())
        }

        fn log(&self) -> Vec<String> {
            std::fs::read_to_string(self.tmp.path().join("log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        /// The argv of each run, in order.
        pub(crate) fn steps(&self) -> Vec<String> {
            self.log()
                .iter()
                .map(|l| l.split(" | ").next().unwrap().to_owned())
                .collect()
        }
    }

    fn creds() -> Creds {
        Creds {
            client_id: Secret::new("user.CLIENT-ID-FAKE"),
            client_secret: Secret::new("CLIENT-SECRET-FAKE"),
            password: Secret::new("MASTER-PW-FAKE"),
        }
    }

    const ALL_SECRETS: [&str; 4] = [
        "CLIENT-ID-FAKE",
        "CLIENT-SECRET-FAKE",
        "MASTER-PW-FAKE",
        "SESSION-FAKE",
    ];

    fn items(json: &str) -> Stub {
        let s = Stub::new();
        s.put("items.json", json);
        s
    }

    fn names(k: &Keys) -> Vec<&str> {
        k.names().collect()
    }

    #[test]
    fn the_login_is_read_again_under_the_lock() {
        use super::super::store::FileStore;
        let s = Stub::new();
        let file = s.tmp.path().join("home/.pooltime/secrets/creds");
        let mut newer = creds();
        newer.password = Secret::new("NEWER-PW-FAKE");
        FileStore::new(file.clone()).save(&newer).unwrap();
        s.source().reload_from(file.clone()).collections().unwrap();
        let unlock = s
            .log()
            .into_iter()
            .find(|l| l.starts_with("argv: unlock"))
            .unwrap();
        assert!(unlock.contains("pw=NEWER-PW-FAKE"), "{unlock}");
        // Gone meanwhile: an error, not the old login.
        std::fs::remove_file(&file).unwrap();
        let e = format!(
            "{:#}",
            s.source().reload_from(file).collections().unwrap_err()
        );
        assert!(e.contains("no Bitwarden login"), "{e}");
    }

    #[test]
    fn another_accounts_state_is_logged_out_first() {
        let s = Stub::new();
        std::fs::create_dir_all(s.state()).unwrap();
        std::fs::write(s.state().join("data.json"), "{}").unwrap();
        std::fs::write(s.state().join("old-vault"), "x").unwrap();
        s.put(
            "status.json",
            r#"{"status":"locked","userId":"someone-else"}"#,
        );
        s.source().collections().unwrap();
        assert_eq!(
            s.steps()[..3],
            ["argv: status", "argv: logout", "argv: login --apikey"]
        );
        assert!(!s.state().join("old-vault").exists());
        // Its own account (the client_id's `user.<id>`): unlocked as it is.
        let s = Stub::new();
        s.put(
            "status.json",
            r#"{"status":"locked","userId":"client-id-fake"}"#,
        );
        s.source().collections().unwrap();
        assert_eq!(
            s.steps()[..2],
            [
                "argv: status",
                "argv: unlock --raw --passwordenv POOLTIME_BW_PASSWORD"
            ]
        );
    }

    #[test]
    fn credentials_never_reach_argv() {
        let s = Stub::new();
        s.source().keys("Deploy").unwrap();
        let log = s.log();
        for l in &log {
            let argv = l.split(" | ").next().unwrap();
            for v in ALL_SECRETS {
                assert!(!argv.contains(v), "{v} in {argv}");
            }
        }
        let line = |step: &str| {
            log.iter()
                .find(|l| l.starts_with(&format!("argv: {step}")))
                .unwrap_or_else(|| panic!("no {step} in {log:?}"))
                .clone()
        };
        let login = line("login");
        assert!(login.starts_with("argv: login --apikey |"), "{login}");
        assert!(login.contains("id=user.CLIENT-ID-FAKE secret=CLIENT-SECRET-FAKE pw= "));
        let unlock = line("unlock");
        assert!(
            unlock.starts_with("argv: unlock --raw --passwordenv POOLTIME_BW_PASSWORD |"),
            "{unlock}"
        );
        assert!(
            unlock.contains("id= secret= pw=MASTER-PW-FAKE session="),
            "{unlock}"
        );
        for step in ["sync", "list items"] {
            let l = line(step);
            assert!(l.ends_with("id= secret= pw= session=SESSION-FAKE"), "{l}");
        }
    }

    #[test]
    fn login_only_when_logged_out() {
        let s = Stub::new();
        s.put("status.json", r#"{"status":"locked"}"#);
        s.source().keys("Deploy").unwrap();
        assert!(!s.steps().iter().any(|l| l.starts_with("argv: login")));
        assert_eq!(s.steps()[0], "argv: status");
    }

    #[test]
    fn a_vault_left_unlocked_is_locked_first() {
        // A pooltime killed by a signal before its lock ran leaves the vault unlocked.
        let s = Stub::new();
        s.put("status.json", r#"{"status":"unlocked"}"#);
        s.source().collections().unwrap();
        assert_eq!(
            s.steps(),
            [
                "argv: status",
                "argv: lock",
                "argv: unlock --raw --passwordenv POOLTIME_BW_PASSWORD",
                "argv: sync",
                "argv: list collections",
                "argv: lock",
            ]
        );
    }

    #[test]
    fn a_dropped_state_lock_is_free_though_a_child_being_started_has_a_copy() {
        let s = Stub::new();
        let held = lock_state(&s.state()).unwrap();
        let _copy = held.0.try_clone().unwrap();
        drop(held);
        lock_state_within(&s.state(), Duration::ZERO).unwrap();
    }

    #[test]
    fn two_holders_of_the_state_lock_take_turns() {
        let s = Stub::new();
        let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let first = lock_state(&s.state()).unwrap();
        let second = {
            let (dir, order) = (s.state(), order.clone());
            std::thread::spawn(move || {
                let got = lock_state(&dir).unwrap();
                order.lock().unwrap().push("second holds");
                drop(got);
            })
        };
        std::thread::sleep(Duration::from_millis(300));
        order.lock().unwrap().push("first lets go");
        drop(first);
        second.join().unwrap();
        assert_eq!(*order.lock().unwrap(), ["first lets go", "second holds"]);
        let mode = std::fs::metadata(s.state().parent().unwrap().join("bw.lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn setups_reset_waits_for_a_read_in_progress() {
        let s = Stub::new();
        private_state(&s.state()).unwrap();
        std::fs::write(s.state().join("data.json"), "{}").unwrap();
        let held = lock_state(&s.state()).unwrap();
        let reset = {
            let dir = s.state();
            std::thread::spawn(move || reset_state(&dir).unwrap())
        };
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            s.state().join("data.json").exists(),
            "reset ran while a read held the lock"
        );
        drop(held);
        reset.join().unwrap();
        assert!(!s.state().join("data.json").exists());
    }

    #[test]
    fn a_held_state_lock_makes_reads_wait_then_give_up() {
        let s = Stub::new();
        let _held = lock_state(&s.state()).unwrap();
        let e = format!(
            "{:#}",
            lock_state_within(&s.state(), Duration::from_millis(200))
                .err()
                .unwrap()
        );
        assert!(
            e.contains("another pooltime secrets command is using Bitwarden")
                && e.contains("unlocking, syncing and reading"),
            "{e}"
        );
        let busy = lock_state_within(&s.state(), Duration::ZERO).err().unwrap();
        assert!(busy.downcast_ref::<Busy>().is_some(), "{busy:#}");
        // A source with a short wait gives up as quickly, with the same typed error.
        let quick = s.source().with_lock_wait(Duration::from_millis(100));
        let t = Instant::now();
        let e = quick.collections().unwrap_err();
        assert!(e.downcast_ref::<Busy>().is_some(), "{e:#}");
        assert!(t.elapsed() < Duration::from_secs(2));
        // A read holds it from before bw's first step to after its last.
        drop(_held);
        let src = s.source();
        src.unlocked(|_| {
            assert!(lock_state_within(&s.state(), Duration::ZERO).is_err());
            Ok(())
        })
        .unwrap();
        // Free again. Not with no wait at all: a process another test forks at that moment
        // holds a copy of the lock's descriptor until it execs (the copy closes then), and
        // under a loaded `cargo test` that can take a moment.
        assert!(lock_state_within(&s.state(), Duration::from_secs(10)).is_ok());
    }

    #[test]
    fn file_items_are_files_never_keys() {
        let stub = items(
            r#"[{"name":"file:~/.st/signing","type":2,"collectionIds":["c-deploy"],"notes":"AAEC"},
                {"name":"API_TOKEN","type":1,"collectionIds":["c-deploy"],"login":{"password":"TOKEN-FAKE"}},
                {"name":"file:~/.st/elsewhere","type":2,"collectionIds":["c-other"],"notes":"AAEC"}]"#,
        );
        let (keys, skipped) = stub.source().keys("Deploy").unwrap();
        assert_eq!(names(&keys), ["API_TOKEN"]);
        assert!(
            skipped.is_empty(),
            "a file item is not a bad key name: {skipped:?}"
        );
        let e = stub.source().entries("Deploy").unwrap();
        assert_eq!(names(&e.keys), ["API_TOKEN"]);
        assert_eq!(
            e.files.keys().collect::<Vec<_>>(),
            ["file:~/.st/signing"],
            "only the collection's"
        );
        assert_eq!(e.files["file:~/.st/signing"].expose(), "AAEC");
        // One unlock for both, locked after.
        let steps = stub.steps();
        assert_eq!(steps.iter().filter(|s| s.contains(" unlock")).count(), 2);
        assert_eq!(steps.last().map(String::as_str), Some("argv: lock"));
    }

    #[test]
    fn items_and_custom_fields_map_to_keys() {
        let s = items(
            r#"[
              {"name":"CLOUDFLARE_API_TOKEN","type":1,"collectionIds":["c-deploy"],
               "login":{"username":null,"password":"cf-FAKE"}},
              {"name":"Fly","type":1,"collectionIds":["c-deploy"],"login":{"password":null},
               "fields":[{"name":"FLY_API_TOKEN","value":"fly-FAKE","type":1},
                         {"name":"FLY_ORG","value":"org-FAKE","type":0},
                         {"name":"ENABLED","value":"true","type":2}]},
              {"name":"Notes","type":2,"collectionIds":["c-deploy"],"secureNote":{"type":0},
               "fields":[{"name":"NPM_TOKEN","value":"npm-FAKE","type":1}]},
              {"name":"EMPTY_ONE","type":1,"collectionIds":["c-deploy"],"login":{"password":""}}
            ]"#,
        );
        let (keys, skipped) = s.source().keys("Deploy").unwrap();
        assert_eq!(
            names(&keys),
            [
                "CLOUDFLARE_API_TOKEN",
                "FLY_API_TOKEN",
                "FLY_ORG",
                "NPM_TOKEN"
            ]
        );
        assert_eq!(
            keys.get("CLOUDFLARE_API_TOKEN").unwrap().expose(),
            "cf-FAKE"
        );
        assert_eq!(keys.get("FLY_API_TOKEN").unwrap().expose(), "fly-FAKE");
        assert_eq!(keys.get("NPM_TOKEN").unwrap().expose(), "npm-FAKE");
        assert!(skipped.is_empty(), "{skipped:?}");
        assert!(
            s.steps()
                .contains(&"argv: list items --collectionid c-deploy".to_owned()),
            "{:?}",
            s.steps()
        );
    }

    #[test]
    fn a_note_is_a_key_only_when_marked() {
        let long = crate::secrets::add::tests::fake_value(7000);
        let mark = |name: &str, value: serde_json::Value, kind: u8| serde_json::json!([{"name": name, "value": value, "type": kind}]);
        let note = |name: &str, fields: serde_json::Value| {
            serde_json::json!({"name": name, "type": 2, "collectionIds": ["c-deploy"],
                "notes": long, "fields": fields})
        };
        let all = serde_json::json!([
            note("LONG_KEY", mark("pooltime-key", "true".into(), 2)),
            note("PLAIN_NOTE", serde_json::json!(null)),
            note("UNTICKED", mark("pooltime-key", "false".into(), 2)),
            note("NO_VALUE", mark("pooltime-key", serde_json::json!(null), 2)),
            note("OTHER_BOX", mark("something else", "true".into(), 2)),
            note("file:~/.st/signing", mark("pooltime-key", "true".into(), 2)),
            note("not a name", mark("pooltime-key", "true".into(), 2)),
            {"name": "EMPTY", "type": 2, "notes": null,
             "fields": mark("pooltime-key", "true".into(), 2)},
        ]);
        let s = items(&all.to_string());
        let (keys, skipped) = s.source().keys("Deploy").unwrap();
        assert_eq!(names(&keys), ["LONG_KEY"]);
        assert!(keys.get("LONG_KEY").unwrap().expose() == long);
        assert_eq!(skipped, ["not a name"]);
        // What a move compares and restores.
        let e = s.source().entries("Deploy").unwrap();
        assert!(e.keys.get("LONG_KEY").unwrap().expose() == long);
        assert_eq!(e.files.len(), 1);
        // Twice in the collection: refused by name.
        let twice = serde_json::json!([
            note("LONG_KEY", mark("pooltime-key", "true".into(), 2)),
            {"name": "LONG_KEY", "type": 1, "login": {"password": "x-FAKE"}},
        ]);
        let e = format!(
            "{:#}",
            items(&twice.to_string())
                .source()
                .keys("Deploy")
                .unwrap_err()
        );
        assert!(e.contains("LONG_KEY appears more than once"), "{e}");
        assert!(!e.contains(&long[..12]), "the value is shown");
    }

    #[test]
    fn a_marked_note_edited_by_hand_gives_one_line_or_nothing() {
        let note = |notes: &str| {
            serde_json::json!([{"name": "K", "type": 2, "notes": notes,
                "fields": [{"name": "pooltime-key", "value": "true", "type": 2}]}])
        };
        for (notes, want) in [
            ("v-FAKE\n", "v-FAKE"),
            ("v-FAKE\r\n\n", "v-FAKE"),
            (" v-FAKE \n", " v-FAKE "),
        ] {
            let (keys, skipped) = items(&note(notes).to_string())
                .source()
                .keys("Deploy")
                .unwrap();
            assert_eq!(keys.get("K").unwrap().expose(), want);
            assert!(skipped.is_empty());
        }
        // A line break inside: not given, and named.
        for notes in ["one-FAKE\ntwo-FAKE", "one-FAKE\rtwo-FAKE\n", "\nv-FAKE"] {
            let (keys, skipped) = items(&note(notes).to_string())
                .source()
                .keys("Deploy")
                .unwrap();
            assert!(keys.is_empty());
            assert_eq!(skipped, ["K"]);
        }
        let (keys, skipped) = items(&note("\n").to_string())
            .source()
            .keys("Deploy")
            .unwrap();
        assert!(keys.is_empty() && skipped.is_empty());
    }

    #[test]
    fn duplicate_names_are_refused() {
        let s = items(
            r#"[
              {"name":"NPM_TOKEN","type":1,"login":{"password":"one-FAKE"}},
              {"name":"Other","type":2,"fields":[{"name":"NPM_TOKEN","value":"two-FAKE","type":1}]}
            ]"#,
        );
        let e = format!("{:#}", s.source().keys("Deploy").unwrap_err());
        assert!(e.contains("NPM_TOKEN"), "{e}");
        assert!(e.contains("Deploy"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
    }

    #[test]
    fn invalid_names_are_skipped_and_named() {
        let s = items(
            r#"[
              {"name":"Cloudflare token","type":1,"login":{"password":"cf-FAKE"}},
              {"name":"OK_KEY","type":1,"login":{"password":"ok-FAKE"}},
              {"name":"x","type":2,"fields":[{"name":"my-key","value":"v-FAKE","type":0},
                                            {"name":"9LIVES","value":"v-FAKE","type":1}]}
            ]"#,
        );
        let (keys, skipped) = s.source().keys("Deploy").unwrap();
        assert_eq!(names(&keys), ["OK_KEY"]);
        assert_eq!(skipped, ["Cloudflare token", "my-key", "9LIVES"]);
    }

    #[test]
    fn an_unknown_collection_lists_the_visible_ones() {
        let s = Stub::new();
        let e = format!("{:#}", s.source().keys("Prod").unwrap_err());
        assert!(e.contains("Prod"), "{e}");
        assert!(e.contains("Deploy, Other"), "{e}");
        assert!(!s.steps().iter().any(|l| l.starts_with("argv: list items")));
        assert_eq!(s.steps().last().unwrap(), "argv: lock");
        assert_eq!(s.source().collections().unwrap(), ["Deploy", "Other"]);
    }

    #[test]
    fn bw_errors_are_reported_without_account_or_secrets() {
        let s = Stub::new();
        s.put("status.json", r#"{"status":"locked"}"#);
        s.put(
            "fail-unlock",
            "Invalid master password for fleet@example.com (POOLTIME_BW_PASSWORD=MASTER-PW-FAKE)\n",
        );
        let e = format!("{:#}", s.source().keys("Deploy").unwrap_err());
        assert!(e.contains("run pooltime secrets setup"), "{e}");
        assert!(e.contains("Invalid master password"), "{e}");
        for bad in [
            "fleet@example.com",
            "example.com",
            "POOLTIME_BW_PASSWORD",
            "FAKE",
        ] {
            assert!(!e.contains(bad), "{bad} in {e}");
        }

        let s = Stub::new();
        s.put(
            "fail-login",
            "client_id user.CLIENT-ID-FAKE (CLIENT-ID-FAKE) / CLIENT-SECRET-FAKE refused for <fleet@example.com>",
        );
        let e = format!("{:#}", s.source().collections().unwrap_err());
        assert!(e.contains("run pooltime secrets setup"), "{e}");
        for bad in ["fleet@example.com", "FAKE"] {
            assert!(!e.contains(bad), "{bad} in {e}");
        }

        let s = Stub::new();
        s.put("fail-sync", "sync failed: session SESSION-FAKE expired\n");
        let e = format!("{:#}", s.source().keys("Deploy").unwrap_err());
        assert!(e.contains("sync"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
        // Still locked after a failure.
        assert_eq!(s.steps().last().unwrap(), "argv: lock");
    }

    #[test]
    fn bw_runs_in_the_private_state_folder() {
        let s = Stub::new();
        assert!(!s.state().exists());
        s.source().collections().unwrap();
        let mode = std::fs::metadata(s.state()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let dir = format!("dir={} ", s.state().display());
        for l in s.log() {
            assert!(l.contains(&dir), "{l}");
        }
        // An existing folder others could read is tightened.
        std::fs::set_permissions(s.state(), std::fs::Permissions::from_mode(0o755)).unwrap();
        s.source().collections().unwrap();
        let mode = std::fs::metadata(s.state()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn it_locks_after_reading() {
        let s = items(r#"[{"name":"A","type":1,"login":{"password":"a-FAKE"}}]"#);
        s.source().keys("Deploy").unwrap();
        assert_eq!(
            s.steps(),
            [
                "argv: status",
                "argv: login --apikey",
                "argv: unlock --raw --passwordenv POOLTIME_BW_PASSWORD",
                "argv: sync",
                "argv: list collections",
                "argv: list items --collectionid c-deploy",
                "argv: lock",
            ]
        );
        let l = s.log();
        assert!(l.last().unwrap().ends_with("session=SESSION-FAKE"));
    }

    #[test]
    fn a_panic_while_unlocked_still_locks() {
        let s = Stub::new();
        let src = s.source();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            src.unlocked(|_| -> Result<()> { panic!("boom") })
        }));
        assert!(r.is_err());
        assert_eq!(s.steps().last().unwrap(), "argv: lock");
        assert!(s.log().last().unwrap().ends_with("session=SESSION-FAKE"));
    }

    #[test]
    fn it_locks_once_on_each_path() {
        for fail in [None, Some("fail-sync"), Some("fail-list-collections")] {
            let s = Stub::new();
            if let Some(f) = fail {
                s.put(f, "nope");
            }
            let _ = s.source().collections();
            let locks = s.steps().iter().filter(|l| *l == "argv: lock").count();
            assert_eq!(locks, 1, "{fail:?}: {:?}", s.steps());
        }
    }

    #[test]
    fn a_failed_read_and_a_failed_lock_are_both_reported() {
        let s = Stub::new();
        s.put("fail-sync", "sync failed: session SESSION-FAKE expired\n");
        s.put("fail-lock", "lock failed for SESSION-FAKE\n");
        let e = format!("{:#}", s.source().keys("Deploy").unwrap_err());
        assert!(e.contains("bw sync failed"), "{e}");
        assert!(
            e.contains("bw lock failed") && e.contains("may still be unlocked"),
            "{e}"
        );
        assert!(!e.contains("FAKE"), "{e}");

        // A lock that fails after a good read fails the call too.
        let s = Stub::new();
        s.put("fail-lock", "lock failed\n");
        let e = format!("{:#}", s.source().collections().unwrap_err());
        assert!(e.contains("may still be unlocked"), "{e}");
    }

    #[test]
    fn a_reset_state_logs_in_afresh() {
        let s = Stub::new();
        s.source().collections().unwrap();
        s.source().collections().unwrap();
        let logins = |s: &Stub| {
            s.steps()
                .iter()
                .filter(|l| l.starts_with("argv: login --apikey"))
                .count()
        };
        assert_eq!(logins(&s), 1, "the second read reuses the login");
        std::fs::write(s.state().join("stale"), "x").unwrap();
        reset_state(&s.state()).unwrap();
        assert!(crate::fsutil::is_private_dir(&s.state()));
        assert_eq!(std::fs::read_dir(s.state()).unwrap().count(), 0);
        s.source().collections().unwrap();
        assert_eq!(logins(&s), 2);
        // A missing folder is made; a link in its place is replaced, not followed.
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("keep"), "x").unwrap();
        std::fs::remove_dir_all(s.state()).unwrap();
        reset_state(&s.state()).unwrap();
        assert!(crate::fsutil::is_private_dir(&s.state()));
        std::fs::remove_dir_all(s.state()).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), s.state()).unwrap();
        reset_state(&s.state()).unwrap();
        assert!(crate::fsutil::is_private_dir(&s.state()));
        assert!(elsewhere.path().join("keep").exists());
    }

    #[test]
    fn only_an_allowlist_of_the_environment_reaches_bw() {
        let vars = [
            ("PATH", "/tmp/evil:/usr/bin"),
            ("HOME", "/tmp/elsewhere"),
            ("NODE_OPTIONS", "--require /tmp/evil.js"),
            ("NODE_PATH", "/tmp/evil"),
            ("DYLD_INSERT_LIBRARIES", "/tmp/evil.dylib"),
            ("BW_RESPONSE", "true"),
            ("BW_SESSION", "FAKE-SESSION"),
            ("POOLTIME_BW_PASSWORD", "FAKE-PW"),
            ("BITWARDENCLI_APPDATA_DIR", "/tmp/evil"),
            ("LANG", "en_US.UTF-8"),
            ("TMPDIR", "/tmp/t/"),
            ("HTTPS_PROXY", "http://proxy.example.com:3128"),
            ("no_proxy", "localhost"),
            ("NODE_EXTRA_CA_CERTS", "/tmp/evil-ca.pem"),
        ]
        .map(|(k, v)| (k.into(), v.into()));
        let env = bw_env(vars.into_iter(), Some(Path::new("/var/empty/u")));
        let want: Vec<(std::ffi::OsString, std::ffi::OsString)> = [
            ("LANG", "en_US.UTF-8"),
            ("TMPDIR", "/tmp/t/"),
            ("HTTPS_PROXY", "http://proxy.example.com:3128"),
            ("no_proxy", "localhost"),
            ("HOME", "/var/empty/u"),
            ("PATH", BW_PATH),
        ]
        .map(|(k, v)| (k.into(), v.into()))
        .to_vec();
        assert_eq!(env, want);
    }

    #[test]
    fn bw_runs_with_nothing_of_the_callers_environment() {
        // Run for real: whatever this test process has (cargo's CARGO_*, a PATH of its own)
        // never reaches bw.
        let s = Stub::new();
        private_state(&s.state()).unwrap();
        let out = run_bw(&s.bw(), &s.state(), &["env"], &[]).unwrap();
        assert!(out.ok, "{}", out.stderr);
        let mut seen = Vec::new();
        for line in out.stdout.lines() {
            let (k, v) = line.split_once('=').unwrap_or((line, ""));
            if k == "PATH" {
                assert_eq!(v, BW_PATH);
            }
            seen.push(k.to_owned());
        }
        // What the stub's own shell sets, and what bw is given.
        const MAY: [&str; 18] = [
            "http_proxy",
            "https_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "no_proxy",
            "NO_PROXY",
            "PATH",
            "HOME",
            "LANG",
            "LC_ALL",
            "TMPDIR",
            "BITWARDENCLI_APPDATA_DIR",
            "BW_NOINTERACTION",
            "PWD",
            "SHLVL",
            "_",
            "OLDPWD",
            "__CF_USER_TEXT_ENCODING",
        ];
        for k in &seen {
            assert!(MAY.contains(&k.as_str()), "{k} reached bw: {seen:?}");
        }
        assert!(seen.iter().any(|k| k == "BW_NOINTERACTION"), "{seen:?}");
    }

    #[test]
    fn bw_is_found_only_where_homebrew_puts_it() {
        let s = Stub::new();
        let other = tempfile::tempdir().unwrap();
        assert_eq!(
            find_bw_at(&[&other.path().join("bw"), &s.bw()]),
            Some(s.bw())
        );
        assert_eq!(find_bw_at(&[&other.path().join("bw")]), None);
        // Absolute, fixed places: never a PATH lookup, so a bw earlier on PATH is never run.
        assert_eq!(
            &BW_AT[..2],
            ["/opt/homebrew/bin/bw", "/usr/local/bin/bw"],
            "macOS first"
        );
        for at in BW_AT {
            assert!(Path::new(at).is_absolute() && at.ends_with("/bw"), "{at}");
        }
        let src = include_str!("bw.rs");
        let lookup = ["var_os(\"", "PATH\")"].concat();
        assert!(!src.contains(&lookup), "bw.rs reads PATH");
    }

    #[test]
    fn the_version_comes_from_the_private_state_folder() {
        let s = Stub::new();
        assert_eq!(version(&s.bw(), &s.state()).unwrap(), "2025.12.0");
        assert!(crate::fsutil::is_private_dir(&s.state()));
        let log = s.log();
        assert_eq!(log.len(), 1);
        assert!(log[0].starts_with("argv: --version | dir="), "{log:?}");
        assert!(log[0].contains(&s.state().display().to_string()));
        s.put("fail---version", "");
        assert!(version(&s.bw(), &s.state()).is_err());
    }
}
