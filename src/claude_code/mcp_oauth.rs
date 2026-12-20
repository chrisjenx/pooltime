//! Claude Code's own MCP OAuth sign-ins (`claude mcp login`, `/mcp`), as Claude Code keeps them
//! with its login: the `mcpOAuth` map of its credential store.
//!
//! - **Where.** On macOS a Keychain generic password whose service is `Claude Code-credentials`
//!   for the default config dir, or `Claude Code-credentials-<h>` for a `CLAUDE_CONFIG_DIR`,
//!   `<h>` being the first 8 hex digits of the SHA-256 of that path; elsewhere, and on macOS when
//!   the Keychain can't be written (over SSH), `<config dir>/.credentials.json` (0600). Both hold
//!   the same JSON object.
//! - **What.** `{"claudeAiOauth": {…}, "mcpOAuth": {"<server name>|<16 hex>": {…}}}`. The hex is
//!   the start of the SHA-256 of the server's `{"type","url","headers"}` config. An entry has
//!   `serverName` (`plugin:<plugin>:<server>` for a plugin's), `serverUrl`, `clientId`,
//!   `accessToken`, `refreshToken`, `expiresAt` (ms), `scope`, `issuer`, `redirectUri` and a
//!   `discoveryState` (`authorizationServerUrl`, `resourceMetadataUrl`…); a client secret, when
//!   there is one, as `clientSecret` (read from `mcpOAuthClientConfig` under the same key too).
//!
//! Everything here is a credential: nothing read is ever logged or printed, and [`McpCred`]'s
//! `Debug` leaves the tokens out. Writes only ever take entries out, re-reading the store right
//! before (Claude Code writes it too), and keep every other byte's meaning.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::Value;

const SERVICE: &str = "Claude Code-credentials";
const FILE: &str = ".credentials.json";
const KEY: &str = "mcpOAuth";
const CLIENT_CONFIG_KEY: &str = "mcpOAuthClientConfig";

/// One MCP server's sign-in.
#[derive(Clone, PartialEq, Eq)]
pub struct McpCred {
    /// Its key in `mcpOAuth` (`<server name>|<hash>`).
    pub key: String,
    pub server_name: String,
    pub server_url: String,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub refresh_token: Option<String>,
    /// When the access token expires (ms since the epoch); 0: unknown.
    pub expires_ms: u64,
    pub scope: Option<String>,
    /// The authorization server it signed in with.
    pub issuer: Option<String>,
}

impl std::fmt::Debug for McpCred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpCred")
            .field("server_name", &self.server_name)
            .field("server_url", &self.server_url)
            .field("has_refresh_token", &self.refresh_token.is_some())
            .field("expires_ms", &self.expires_ms)
            .finish_non_exhaustive()
    }
}

/// Where a store lives: a Keychain item or a file.
pub trait Store: Send + Sync {
    /// For messages (never a value).
    fn describe(&self) -> String;
    /// The store's text; `None` when there is none.
    fn read(&self) -> Result<Option<String>>;
    fn write(&self, body: &str) -> Result<()>;
    /// Look up what a write needs before the read it follows, so the gap between the last read
    /// and the write is as short as the store allows (the Keychain item's account takes a
    /// `security` run).
    fn prepare(&self) -> Result<()> {
        Ok(())
    }
}

/// `<config dir>/.credentials.json`.
pub struct FileStore(pub PathBuf);

impl Store for FileStore {
    fn describe(&self) -> String {
        self.0.display().to_string()
    }

    fn read(&self) -> Result<Option<String>> {
        match std::fs::read_to_string(&self.0) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {}", self.0.display())),
        }
    }

    fn write(&self, body: &str) -> Result<()> {
        crate::fsutil::atomic_write(&self.0, body.as_bytes(), 0o600)
            .with_context(|| format!("write {}", self.0.display()))
    }
}

/// A macOS Keychain generic password, read and written only through `/usr/bin/security`, the
/// way Claude Code itself does: the item stays in `security`'s (`apple-tool:`) partition, so who
/// may read it silently never changes. (A write through the Security framework from the pooltime
/// binary changed that, and every later read of the item, Claude Code's own too, asked for the
/// login Keychain's password.) A write is `security -i` with one `add-generic-password -U` line
/// on its stdin, the value as hex: never an argument, which every process could see. `security
/// -i` takes a line whole only up to [`SECURITY_LINE_MAX`] bytes; a longer one fails before
/// anything runs (there is no other safe way).
///
/// Every `security` run has a hard limit ([`Keychain::wait`]): one still running then is killed
/// and the call fails, so a dialog nobody answers never holds anything up: in the agent a few
/// seconds; in a terminal, long enough to answer one.
pub struct Keychain {
    pub service: String,
    /// `/usr/bin/security` (tests: a fake).
    pub security: PathBuf,
    /// How long one `security` run may take.
    pub wait: std::time::Duration,
    /// The item's account, once looked up ([`Store::prepare`]).
    pub account: std::sync::Mutex<Option<String>>,
}

const SECURITY: &str = "/usr/bin/security";

/// How long one `security` run may take in the agent: never long enough to wait on a dialog.
pub const SECURITY_WAIT_UNATTENDED: std::time::Duration = std::time::Duration::from_secs(5);
/// How long one `security` run may take in a terminal: long enough to answer a dialog, no more.
pub const SECURITY_WAIT_ATTENDED: std::time::Duration = std::time::Duration::from_secs(60);
/// The longest line (with its newline) `security -i` reads whole: it reads stdin in 4 KiB
/// pieces, and the rest of a longer line would run as a command of its own after the first part
/// was written. Claude Code keeps to the same limit.
pub const SECURITY_LINE_MAX: usize = 4096 - 64;

/// Keychain failures since this process started, any store ([`keychain_failures`]).
static KEYCHAIN_FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many Keychain reads or writes have failed in this process (refused, timed out, too
/// long…; an item that isn't there doesn't count): the agent backs off when a pass adds any.
pub fn keychain_failures() -> u64 {
    KEYCHAIN_FAILURES.load(std::sync::atomic::Ordering::SeqCst)
}

/// What one `security` run came to.
enum Ran {
    Exited(std::process::ExitStatus, Vec<u8>),
    /// Still running at the limit (most likely waiting on a dialog): killed.
    Stopped,
}

/// Run `security` with `args`, `input` on its stdin, for at most `wait`.
fn run_security(
    bin: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    wait: std::time::Duration,
) -> Result<Ran> {
    use std::io::{Read, Write};
    use std::process::Stdio;
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child =
        crate::util::spawn_retrying(&mut cmd).with_context(|| format!("run {}", bin.display()))?;
    // On threads of their own, so neither a child that never reads nor one that fills its
    // stdout can hold this past the limit.
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        let input = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let out = child.stdout.take().map(|mut o| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = o.read_to_end(&mut b);
            b
        })
    });
    match crate::util::wait_with_deadline(&mut child, wait, std::time::Duration::from_millis(20))
        .with_context(|| format!("wait for {}", bin.display()))?
    {
        Some(status) => Ok(Ran::Exited(
            status,
            out.and_then(|t| t.join().ok()).unwrap_or_default(),
        )),
        None => Ok(Ran::Stopped),
    }
}

/// `security`'s exit status is the low byte of the `OSStatus` it failed with.
fn security_failure(code: Option<i32>) -> &'static str {
    match code {
        // errSecInteractionNotAllowed, errSecAuthFailed, userCanceledErr
        Some(36) | Some(51) | Some(128) => "access was refused, or the Keychain is locked",
        _ => "security failed",
    }
}

impl Keychain {
    pub fn new(service: String, unattended: bool) -> Keychain {
        Keychain {
            service,
            security: PathBuf::from(SECURITY),
            wait: if unattended {
                SECURITY_WAIT_UNATTENDED
            } else {
                SECURITY_WAIT_ATTENDED
            },
            account: Default::default(),
        }
    }

    /// A failed read or write, counted ([`keychain_failures`]).
    fn failed(&self, what: &str, why: String) -> anyhow::Error {
        KEYCHAIN_FAILURES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        anyhow::anyhow!("{} couldn't be {what}: {why}", self.describe())
    }

    fn stopped(&self) -> String {
        format!(
            "{} was still running after {} s (macOS was most likely asking for the Keychain's \
             password or for access, and nobody answered) and was stopped",
            self.security.display(),
            self.wait.as_secs()
        )
    }

    fn run(&self, what: &str, args: &[&str], input: Option<&[u8]>) -> Result<Ran> {
        run_security(&self.security, args, input, self.wait)
            .map_err(|e| self.failed(what, format!("{e:#}")))
    }

    /// The item's account (needed to update it in place), from its attributes.
    fn account(&self) -> Result<String> {
        let what = "looked up";
        match self.run(what, &["find-generic-password", "-s", &self.service], None)? {
            Ran::Stopped => Err(self.failed(what, self.stopped())),
            Ran::Exited(s, _) if s.code() == Some(44) => {
                Err(self.failed(what, "it is gone".into()))
            }
            Ran::Exited(s, _) if !s.success() => {
                Err(self.failed(what, security_failure(s.code()).into()))
            }
            Ran::Exited(_, out) => String::from_utf8_lossy(&out)
                .lines()
                .find_map(|l| {
                    l.trim()
                        .strip_prefix("\"acct\"<blob>=\"")
                        .and_then(|r| r.strip_suffix('"'))
                        .map(str::to_owned)
                })
                .ok_or_else(|| self.failed(what, "it names no account".into())),
        }
    }

    /// The `security -i` line that sets the item to `body` (with its newline): what Claude Code
    /// writes, `add-generic-password -U -a "<account>" -s "<service>" -X "<hex>"`.
    fn write_line(&self, account: &str, body: &str) -> Result<String> {
        let plain = |s: &str| !s.chars().any(|c| c == '"' || c == '\\' || c.is_control());
        if !plain(account) || !plain(&self.service) {
            return Err(self.failed(
                "written",
                "its account or service name has characters security -i can't take".into(),
            ));
        }
        let line = format!(
            "add-generic-password -U -a \"{account}\" -s \"{}\" -X \"{}\"\n",
            self.service,
            hex::encode(body.as_bytes())
        );
        if line.len() > SECURITY_LINE_MAX {
            return Err(self.failed(
                "written",
                format!(
                    "it would be {} bytes on security's stdin, more than the {SECURITY_LINE_MAX} \
                     security -i takes whole (about {} bytes of credentials), and pooltime never \
                     passes credentials as an argument: nothing was changed (a sign-in held out \
                     of it can't go back: sign in to that server again with /mcp)",
                    line.len(),
                    (SECURITY_LINE_MAX - (line.len() - 2 * body.len())) / 2
                ),
            ));
        }
        Ok(line)
    }
}

impl Store for Keychain {
    fn describe(&self) -> String {
        format!("the Keychain item {:?}", self.service)
    }

    fn read(&self) -> Result<Option<String>> {
        let what = "read";
        let out = match self.run(
            what,
            &["find-generic-password", "-s", &self.service, "-w"],
            None,
        )? {
            Ran::Stopped => return Err(self.failed(what, self.stopped())),
            // 44: no such item.
            Ran::Exited(s, _) if s.code() == Some(44) => return Ok(None),
            Ran::Exited(s, _) if !s.success() => {
                return Err(self.failed(what, security_failure(s.code()).into()))
            }
            Ran::Exited(_, out) => out,
        };
        let text = String::from_utf8(out)
            .map_err(|_| self.failed(what, "not text".into()))?
            .trim_end_matches('\n')
            .to_owned();
        // `security -w` prints a value that isn't plain text as hex.
        if !text.trim_start().starts_with('{') {
            if let Some(s) = hex::decode(text.trim())
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
            {
                return Ok(Some(s));
            }
        }
        Ok(Some(text))
    }

    fn prepare(&self) -> Result<()> {
        let mut a = self.account.lock().unwrap_or_else(|e| e.into_inner());
        if a.is_none() {
            *a = Some(self.account()?);
        }
        Ok(())
    }

    fn write(&self, body: &str) -> Result<()> {
        self.prepare()?;
        let account = self
            .account
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default();
        let line = self.write_line(&account, body)?;
        let what = "written";
        match self.run(what, &["-i"], Some(line.as_bytes()))? {
            Ran::Stopped => Err(self.failed(what, self.stopped())),
            Ran::Exited(s, _) if !s.success() => {
                Err(self.failed(what, security_failure(s.code()).into()))
            }
            Ran::Exited(..) => Ok(()),
        }
    }
}

/// The Keychain service names Claude Code may use for the config dir `dir`: with a suffix for a
/// `CLAUDE_CONFIG_DIR` (as given, then as resolved), and none for the default `~/.claude`.
pub fn keychain_services(dir: &Path, home: &Path) -> Vec<String> {
    let suffix = |p: &Path| {
        let h = crate::fleet::sync::sha256_hex(p.to_string_lossy().as_bytes());
        format!("{SERVICE}-{}", &h[..8])
    };
    let mut out = Vec::new();
    if dir == home.join(".claude") {
        out.push(SERVICE.to_owned());
    }
    out.push(suffix(dir));
    if let Ok(real) = std::fs::canonicalize(dir) {
        let s = suffix(&real);
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// The stores Claude Code may keep `dir`'s sign-ins in, the one it reads first first. A
/// Keychain call may wait on a dialog for up to [`SECURITY_WAIT_ATTENDED`] (in a terminal:
/// `pooltime agent mcp adopt`).
pub fn stores(dir: &Path, home: &Path) -> Vec<Box<dyn Store>> {
    stores_of(dir, home, false)
}

/// [`stores`] for the agent: a Keychain call still running after [`SECURITY_WAIT_UNATTENDED`]
/// (a dialog nobody sees) is stopped and fails.
pub fn unattended_stores(dir: &Path, home: &Path) -> Vec<Box<dyn Store>> {
    stores_of(dir, home, true)
}

fn stores_of(dir: &Path, home: &Path, unattended: bool) -> Vec<Box<dyn Store>> {
    let mut out: Vec<Box<dyn Store>> = Vec::new();
    if cfg!(target_os = "macos") {
        for service in keychain_services(dir, home) {
            out.push(Box::new(Keychain::new(service, unattended)));
        }
    }
    out.push(Box::new(FileStore(dir.join(FILE))));
    out
}

fn text(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The sign-ins in a store's text.
pub fn parse(body: &str) -> Result<Vec<McpCred>> {
    let v: Value = serde_json::from_str(body).context("the credential store isn't JSON")?;
    let client_cfg = v.get(CLIENT_CONFIG_KEY);
    let mut out = Vec::new();
    for (key, e) in v.get(KEY).and_then(Value::as_object).into_iter().flatten() {
        let server_name = text(e, "serverName")
            .or_else(|| key.split_once('|').map(|(n, _)| n.to_owned()))
            .unwrap_or_default();
        let issuer = text(e, "issuer").or_else(|| {
            e.get("discoveryState")
                .and_then(|d| text(d, "authorizationServerUrl"))
        });
        out.push(McpCred {
            key: key.clone(),
            server_name,
            server_url: text(e, "serverUrl").unwrap_or_default(),
            client_id: text(e, "clientId"),
            client_secret: text(e, "clientSecret").or_else(|| {
                client_cfg
                    .and_then(|c| c.get(key))
                    .and_then(|c| text(c, "clientSecret"))
            }),
            refresh_token: text(e, "refreshToken"),
            expires_ms: e.get("expiresAt").and_then(Value::as_u64).unwrap_or(0),
            scope: text(e, "scope"),
            issuer,
        });
    }
    Ok(out)
}

/// Every sign-in in `stores`, each key once (the first store's wins, as Claude Code reads it),
/// and what couldn't be read.
pub fn read_all(stores: &[Box<dyn Store>]) -> (Vec<McpCred>, Vec<String>) {
    let (mut out, mut errors) = (Vec::<McpCred>::new(), Vec::new());
    for s in stores {
        match s.read() {
            Ok(Some(body)) => match parse(&body) {
                Ok(creds) => {
                    for c in creds {
                        if !out.iter().any(|o| o.key == c.key) {
                            out.push(c);
                        }
                    }
                }
                Err(e) => errors.push(format!("{}: {e:#}", s.describe())),
            },
            Ok(None) => {}
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    (out, errors)
}

/// `body` without the `mcpOAuth` (and `mcpOAuthClientConfig`) entries `keys`; `None` when it has
/// none of them. Everything else is kept as it was (order included); the text stays compact or
/// pretty as it was.
pub fn without(body: &str, keys: &[String]) -> Result<Option<String>> {
    let mut v: Value = serde_json::from_str(body).context("the credential store isn't JSON")?;
    let Some(obj) = v.as_object_mut() else {
        bail!("the credential store isn't a JSON object");
    };
    let mut changed = false;
    for k in [KEY, CLIENT_CONFIG_KEY] {
        if let Some(m) = obj.get_mut(k).and_then(Value::as_object_mut) {
            for key in keys {
                changed |= m.shift_remove(key).is_some();
            }
        }
    }
    if !changed {
        return Ok(None);
    }
    let pretty = body.trim_start().starts_with("{\n");
    let out = if pretty {
        serde_json::to_string_pretty(&v)?
    } else {
        serde_json::to_string(&v)?
    };
    Ok(Some(out))
}

/// How many times a store that changed under us is read again.
const TRIES: usize = 3;

/// A write whose result couldn't be read back (the read refused, or stopped waiting on a
/// dialog): nothing more is written, and it isn't called damaged, since nothing showed it was.
fn not_read_back(store: &dyn Store, wrote: Result<()>, read: &anyhow::Error) -> anyhow::Error {
    let written = match wrote {
        Ok(()) => "was written".to_owned(),
        Err(e) => format!("may not have been written ({e:#})"),
    };
    anyhow::anyhow!(
        "{} {written}, but couldn't be read back to check it ({read:#}): left as it is (not known \
         to be damaged); tried again later",
        store.describe()
    )
}

/// After a write that read back cut short, not JSON or gone: write `before` again and check it.
/// Damaged only when it then reads back wrong; a read that fails says so instead.
fn put_as_it_was(store: &dyn Store, before: &str) -> Result<()> {
    let back = store.write(before);
    match store.read() {
        Ok(Some(c)) if c == before => Ok(()),
        Err(e) => {
            bail!(
            "{} read back wrong after a write and was written again as it was{}, but couldn't be \
             read to check that ({e:#}): not known to be damaged; if Claude Code loses its \
             sign-ins, sign it in again",
            store.describe(),
            back.err().map(|e| format!(" (which failed: {e:#})")).unwrap_or_default()
        )
        }
        _ => bail!(
            "{} was left damaged by a write and couldn't be put back: sign Claude Code in again",
            store.describe()
        ),
    }
}

/// Take the sign-ins `keys` out of one store. Claude Code writes the same store (rotated tokens,
/// its own login), so: edit only those entries of the freshest read, read again just before
/// writing and start over if anything changed, then read back. A store the write left unreadable
/// or cut short is put back as it was (kept in memory) and the change counts as failed. Whether
/// there was anything to take out.
pub fn remove_from(store: &dyn Store, keys: &[String]) -> Result<bool> {
    remove_from_if(store, keys, &|_, _| true)
}

/// [`remove_from`] for the entries of `keys` that `matches` (key, entry) only, judged on every
/// read: an entry someone wrote in between that no longer matches (a session saving a refreshed
/// sign-in) is never taken out. As close to a compare-and-swap as a file or Keychain item
/// allows: the store is read again immediately before the write (anything changed: start over)
/// and read back after it.
pub fn remove_from_if(
    store: &dyn Store,
    keys: &[String],
    matches: &dyn Fn(&str, &Value) -> bool,
) -> Result<bool> {
    let selected = |body: &str| -> Result<Vec<String>> {
        let v: Value = serde_json::from_str(body).context("the credential store isn't JSON")?;
        Ok(keys
            .iter()
            .filter(|k| {
                v.get(KEY)
                    .and_then(|m| m.get(k.as_str()))
                    .is_some_and(|e| matches(k, e))
            })
            .cloned()
            .collect())
    };
    for _ in 0..TRIES {
        let Some(before) = store.read()? else {
            return Ok(false);
        };
        // Before the re-read below, not between it and the write.
        store.prepare()?;
        let these = selected(&before)?;
        if these.is_empty() {
            return Ok(false);
        }
        let Some(next) = without(&before, &these)? else {
            return Ok(false);
        };
        if store.read()?.as_deref() != Some(before.as_str()) {
            continue;
        }
        let wrote = store.write(&next);
        let after = store.read();
        match &after {
            // Ours, or someone's later write that holds none of the matching entries.
            Ok(Some(a)) if a == &next || selected(a).is_ok_and(|k| k.is_empty()) => {
                return wrote.map(|_| true)
            }
            // Unchanged (the write failed cleanly), or a valid store someone else wrote meanwhile
            // with matching entries still in: never undo that one, judge it again.
            Ok(Some(a)) if a == &before => {
                wrote?;
                continue;
            }
            Ok(Some(a)) if serde_json::from_str::<Value>(a).is_ok_and(|v| v.is_object()) => {
                continue
            }
            // Not read at all (refused, or a dialog nobody answered): not known to be damaged.
            Err(e) => return Err(not_read_back(store, wrote, e)),
            _ => {}
        }
        // Cut short, not JSON or gone: put it back as it was.
        put_as_it_was(store, &before)?;
        match wrote {
            Err(e) => return Err(e.context(format!("{}: put back as it was", store.describe()))),
            Ok(()) => bail!(
                "{} didn't keep the change (it read back different): put back as it was",
                store.describe()
            ),
        }
    }
    bail!(
        "{} kept changing while it was edited: try again",
        store.describe()
    )
}

/// Take out of every store the entries that are still exactly a held sign-in (the same key and
/// refresh token): a newer one Claude Code saved under the key is left alone. The stores written.
pub fn remove_held(stores: &[Box<dyn Store>], held: &[Held]) -> Result<Vec<String>> {
    let keys: Vec<String> = held.iter().map(|h| h.key.clone()).collect();
    let is_held = |k: &str, e: &Value| {
        let rt = text(e, "refreshToken");
        rt.is_some() && held.iter().any(|h| h.key == k && h.refresh_token() == rt)
    };
    let mut wrote = Vec::new();
    for s in stores {
        if remove_from_if(s.as_ref(), &keys, &is_held)? {
            wrote.push(s.describe());
        }
    }
    Ok(wrote)
}

/// The entries of `keys` in every store now: key and refresh token (`None`: an entry without
/// one, a sign-in Claude Code is in the middle of).
pub fn present(stores: &[Box<dyn Store>], keys: &[String]) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for s in stores {
        let Ok(Some(body)) = s.read() else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&body) else {
            continue;
        };
        for k in keys {
            if let Some(e) = v.get(KEY).and_then(|m| m.get(k)) {
                out.push((k.clone(), text(e, "refreshToken")));
            }
        }
    }
    out
}

/// Take the sign-ins `keys` out of every store holding one ([`remove_from`]). The stores
/// written.
pub fn remove(stores: &[Box<dyn Store>], keys: &[String]) -> Result<Vec<String>> {
    let mut wrote = Vec::new();
    for s in stores {
        if remove_from(s.as_ref(), keys)? {
            wrote.push(s.describe());
        }
    }
    Ok(wrote)
}

/// One sign-in exactly as one store held it (its `mcpOAuth` entry, and its
/// `mcpOAuthClientConfig` one when there is one), kept while it is out of the store so it can be
/// put back as it was. A credential: `Debug` names the store and key only.
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Held {
    /// The store it came from ([`Store::describe`]).
    pub store: String,
    pub key: String,
    pub entry: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<Value>,
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("store", &self.store)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl Held {
    /// The sign-in it holds.
    pub fn cred(&self) -> Option<McpCred> {
        let mut body = serde_json::json!({ KEY: { self.key.clone(): self.entry.clone() } });
        if let Some(c) = &self.client {
            body[CLIENT_CONFIG_KEY] = serde_json::json!({ self.key.clone(): c.clone() });
        }
        parse(&body.to_string()).ok()?.into_iter().next()
    }

    fn refresh_token(&self) -> Option<String> {
        text(&self.entry, "refreshToken")
    }
}

/// The entries `keys` as every store holds them now.
pub fn hold(stores: &[Box<dyn Store>], keys: &[String]) -> Result<Vec<Held>> {
    let mut out = Vec::new();
    for s in stores {
        let Some(body) = s.read()? else { continue };
        let v: Value =
            serde_json::from_str(&body).with_context(|| format!("{} isn't JSON", s.describe()))?;
        for k in keys {
            if let Some(e) = v.get(KEY).and_then(|m| m.get(k)) {
                out.push(Held {
                    store: s.describe(),
                    key: k.clone(),
                    entry: e.clone(),
                    client: v.get(CLIENT_CONFIG_KEY).and_then(|m| m.get(k)).cloned(),
                });
            }
        }
    }
    Ok(out)
}

/// What [`put_back`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutBack {
    /// Written back as it was.
    Restored,
    /// The store has it again already (the same refresh token).
    There,
    /// The store has a sign-in with another refresh token now (Claude Code refreshed it, or a
    /// new sign-in): that one is kept, the held one dropped.
    Newer,
    /// Claude Code is signing in to it again (an entry with no refresh token yet): left alone;
    /// the held one is kept and tried again later.
    InProgress,
}

impl PutBack {
    /// Whether the held copy is no longer needed.
    pub fn settled(self) -> bool {
        !matches!(self, PutBack::InProgress)
    }
}

/// Put a held sign-in back into its store, as [`remove_from`] edits it: only that entry of the
/// freshest read, read again immediately before writing (anything changed: start over), read
/// back. Only into an empty place: an entry already there (a newer sign-in, or one Claude Code is
/// in the middle of) is never overwritten.
pub fn put_back(stores: &[Box<dyn Store>], h: &Held) -> Result<PutBack> {
    let Some(store) = stores.iter().find(|s| s.describe() == h.store) else {
        bail!(
            "{} isn't one of Claude Code's stores here any more",
            h.store
        );
    };
    let store = store.as_ref();
    for _ in 0..TRIES {
        let Some(before) = store.read()? else {
            bail!(
                "{} is gone: sign Claude Code in to the server again",
                store.describe()
            );
        };
        // Before the re-read below, not between it and the write.
        store.prepare()?;
        let mut v: Value =
            serde_json::from_str(&before).context("the credential store isn't JSON")?;
        let Some(obj) = v.as_object_mut() else {
            bail!("the credential store isn't a JSON object");
        };
        let m = obj
            .entry(KEY)
            .or_insert_with(|| Value::Object(Default::default()));
        let Some(m) = m.as_object_mut() else {
            bail!("the credential store's {KEY} isn't an object");
        };
        if let Some(cur) = m.get(&h.key) {
            return Ok(match text(cur, "refreshToken") {
                Some(rt) if Some(&rt) == h.refresh_token().as_ref() => PutBack::There,
                Some(_) => PutBack::Newer,
                // A sign-in Claude Code is in the middle of (its client registered, no tokens
                // yet): never overwritten, nor its client config.
                None => PutBack::InProgress,
            });
        }
        m.insert(h.key.clone(), h.entry.clone());
        if let Some(c) = &h.client {
            if let Some(cm) = obj
                .entry(CLIENT_CONFIG_KEY)
                .or_insert_with(|| Value::Object(Default::default()))
                .as_object_mut()
            {
                cm.insert(h.key.clone(), c.clone());
            }
        }
        let next = if before.trim_start().starts_with("{\n") {
            serde_json::to_string_pretty(&v)?
        } else {
            serde_json::to_string(&v)?
        };
        if store.read()?.as_deref() != Some(before.as_str()) {
            continue;
        }
        let wrote = store.write(&next);
        let after = match store.read() {
            Ok(a) => a,
            // Not read at all (refused, or a dialog nobody answered): not known to be damaged.
            Err(e) => return Err(not_read_back(store, wrote, &e)),
        };
        let holds = |a: &str| {
            serde_json::from_str::<Value>(a).ok().is_some_and(|v| {
                v.get(KEY)
                    .and_then(|m| m.get(&h.key))
                    .and_then(|e| text(e, "refreshToken"))
                    == h.refresh_token()
            })
        };
        match after.as_deref() {
            Some(a) if a == next || holds(a) => return wrote.map(|_| PutBack::Restored),
            Some(a) if a == before => {
                wrote?;
                continue;
            }
            Some(a) if serde_json::from_str::<Value>(a).is_ok_and(|v| v.is_object()) => continue,
            _ => {}
        }
        put_as_it_was(store, &before)?;
        wrote?;
        bail!(
            "{} didn't keep the change: put back as it was",
            store.describe()
        );
    }
    bail!(
        "{} kept changing while it was edited: try again",
        store.describe()
    )
}

/// Whether a sign-in's key (`<server name>|<hash>`) is for `name`.
pub fn key_is_for(key: &str, name: &str) -> bool {
    key.split_once('|').is_some_and(|(n, _)| n == name)
}

/// The names in `.claude.json`'s `claudeAiMcpEverConnected`: connectors of the claude.ai
/// account (`claude.ai Gmail`), signed in on claude.ai, not kept here.
pub fn claude_ai_connectors(claude_json: &Value) -> Vec<String> {
    claude_json
        .get("claudeAiMcpEverConnected")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> String {
        json!({
            "claudeAiOauth": {"accessToken": "", "expiresAt": 1},
            "mcpOAuth": {
                "plugin:chat:chat|0123456789abcdef": {
                    "serverName": "plugin:chat:chat",
                    "serverUrl": "https://mcp.example.com/mcp",
                    "clientId": "client-1",
                    "accessToken": "AT-SECRET",
                    "refreshToken": "RT-SECRET",
                    "expiresAt": 1_900_000_000_000u64,
                    "scope": "read",
                    "discoveryState": {"authorizationServerUrl": "https://auth.example.com"},
                },
                "tracker|fedcba9876543210": {
                    "serverName": "tracker",
                    "serverUrl": "https://tracker.example.com/mcp",
                    "clientId": "client-2",
                    "accessToken": "AT2",
                    "issuer": "https://tracker.example.com",
                },
            },
            "mcpOAuthClientConfig": {
                "tracker|fedcba9876543210": {"clientSecret": "CS-SECRET"}
            }
        })
        .to_string()
    }

    #[test]
    fn sign_ins_are_read_with_their_client_and_issuer_and_never_debug_printed() {
        let c = parse(&sample()).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].server_name, "plugin:chat:chat");
        assert_eq!(c[0].refresh_token.as_deref(), Some("RT-SECRET"));
        assert_eq!(c[0].issuer.as_deref(), Some("https://auth.example.com"));
        assert_eq!(c[0].expires_ms, 1_900_000_000_000);
        assert_eq!(c[1].refresh_token, None);
        assert_eq!(c[1].client_secret.as_deref(), Some("CS-SECRET"));
        assert_eq!(c[1].issuer.as_deref(), Some("https://tracker.example.com"));
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("SECRET") && !dbg.contains("client-"), "{dbg}");
        assert!(key_is_for(&c[1].key, "tracker") && !key_is_for(&c[1].key, "track"));
    }

    #[test]
    fn removing_takes_out_only_those_entries_and_keeps_the_rest() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join(FILE);
        std::fs::write(&f, sample()).unwrap();
        let stores: Vec<Box<dyn Store>> = vec![Box::new(FileStore(f.clone()))];
        let wrote = remove(&stores, &["tracker|fedcba9876543210".into()]).unwrap();
        assert_eq!(wrote.len(), 1);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert!(v["mcpOAuth"]["tracker|fedcba9876543210"].is_null());
        assert!(v["mcpOAuthClientConfig"]["tracker|fedcba9876543210"].is_null());
        assert_eq!(
            v["mcpOAuth"]["plugin:chat:chat|0123456789abcdef"]["refreshToken"],
            "RT-SECRET"
        );
        assert_eq!(v["claudeAiOauth"]["expiresAt"], 1);
        // Top-level key order kept.
        let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["claudeAiOauth", "mcpOAuth", "mcpOAuthClientConfig"]);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Nothing left to take: not written again.
        assert!(remove(&stores, &["tracker|fedcba9876543210".into()])
            .unwrap()
            .is_empty());
        let (all, errors) = read_all(&stores);
        assert_eq!(all.len(), 1);
        assert!(errors.is_empty());
    }

    /// An in-memory store that can cut writes short (as `security -i` did past ~4 KiB) or have
    /// another writer change it between two reads.
    struct Mem {
        body: std::sync::Mutex<Option<String>>,
        /// The next write is cut at this length (once).
        cut_at: std::sync::Mutex<Option<usize>>,
        /// Written over the store at this read (1-based), once.
        meddle: std::sync::Mutex<Option<(usize, String)>>,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl Mem {
        fn new(body: &str) -> Mem {
            Mem {
                body: std::sync::Mutex::new(Some(body.to_owned())),
                cut_at: Default::default(),
                meddle: Default::default(),
                reads: Default::default(),
            }
        }
        fn get(&self) -> String {
            self.body.lock().unwrap().clone().unwrap()
        }
    }

    impl Store for Mem {
        fn describe(&self) -> String {
            "the test store".into()
        }
        fn read(&self) -> Result<Option<String>> {
            let n = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let mut m = self.meddle.lock().unwrap();
            if m.as_ref().is_some_and(|(at, _)| *at == n) {
                *self.body.lock().unwrap() = m.take().map(|(_, b)| b);
            }
            Ok(self.body.lock().unwrap().clone())
        }
        fn write(&self, body: &str) -> Result<()> {
            let b = match self.cut_at.lock().unwrap().take() {
                Some(n) if body.len() > n => body[..n].to_owned(),
                _ => body.to_owned(),
            };
            *self.body.lock().unwrap() = Some(b);
            Ok(())
        }
    }

    /// A store as big as a real one (Claude Code's login and a dozen sign-ins: over 4 KiB).
    fn big() -> String {
        let mut v: Value = serde_json::from_str(&sample()).unwrap();
        for i in 0..20 {
            v["mcpOAuth"][format!("server-{i}|0123456789abcdef")] = json!({
                "serverName": format!("server-{i}"),
                "serverUrl": "https://s.example.com/mcp",
                "accessToken": "A".repeat(300),
            });
        }
        let s = v.to_string();
        assert!(s.len() > 4096);
        s
    }

    #[test]
    fn a_held_sign_in_goes_back_exactly_and_never_over_a_newer_one() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join(FILE);
        std::fs::write(&f, sample()).unwrap();
        let stores: Vec<Box<dyn Store>> = vec![Box::new(FileStore(f.clone()))];
        let keys = vec!["tracker|fedcba9876543210".to_owned()];
        let held = hold(&stores, &keys).unwrap();
        assert_eq!(held.len(), 1);
        assert!(!format!("{held:?}").contains("SECRET"));
        assert_eq!(
            held[0].cred().unwrap().client_secret.as_deref(),
            Some("CS-SECRET")
        );
        remove(&stores, &keys).unwrap();
        assert_eq!(put_back(&stores, &held[0]).unwrap(), PutBack::Restored);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        let orig: Value = serde_json::from_str(&sample()).unwrap();
        assert_eq!(v, orig, "as it was");
        // Back already (the same refresh token): left alone.
        let chat = hold(&stores, &["plugin:chat:chat|0123456789abcdef".into()]).unwrap();
        assert_eq!(put_back(&stores, &chat[0]).unwrap(), PutBack::There);
        // Claude Code refreshed it meanwhile: its sign-in is kept.
        let mut v = orig.clone();
        v["mcpOAuth"]["plugin:chat:chat|0123456789abcdef"]["refreshToken"] = json!("RT-NEWER");
        std::fs::write(&f, v.to_string()).unwrap();
        assert_eq!(put_back(&stores, &chat[0]).unwrap(), PutBack::Newer);
        let now: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(
            now["mcpOAuth"]["plugin:chat:chat|0123456789abcdef"]["refreshToken"],
            "RT-NEWER"
        );
        // A sign-in Claude Code is in the middle of (no refresh token yet): never overwritten.
        v["mcpOAuth"]["plugin:chat:chat|0123456789abcdef"] = json!({"clientId": "x"});
        v["mcpOAuthClientConfig"]["plugin:chat:chat|0123456789abcdef"] =
            json!({"clientSecret": "NEW"});
        std::fs::write(&f, v.to_string()).unwrap();
        assert_eq!(put_back(&stores, &chat[0]).unwrap(), PutBack::InProgress);
        let now: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(
            now["mcpOAuth"]["plugin:chat:chat|0123456789abcdef"],
            json!({"clientId": "x"})
        );
        assert_eq!(
            now["mcpOAuthClientConfig"]["plugin:chat:chat|0123456789abcdef"]["clientSecret"],
            "NEW"
        );
    }

    #[test]
    fn only_the_held_sign_in_is_taken_out_never_a_newer_one_saved_meanwhile() {
        // Blocker 1: a session saves RT-B under the key right after the read; the removal must
        // leave it, whichever read sees it.
        let held_body = sample();
        let mut newer: Value = serde_json::from_str(&held_body).unwrap();
        newer["mcpOAuth"]["plugin:chat:chat|0123456789abcdef"]["refreshToken"] = json!("RT-B");
        let newer = newer.to_string();
        let held = {
            let m = Mem::new(&held_body);
            let b: Vec<Box<dyn Store>> = vec![Box::new(m)];
            hold(&b, &["plugin:chat:chat|0123456789abcdef".into()]).unwrap()
        };
        for at in 1..=3 {
            let m = Mem::new(&held_body);
            *m.meddle.lock().unwrap() = Some((at, newer.clone()));
            let stores: Vec<Box<dyn Store>> = vec![Box::new(m)];
            let _ = remove_held(&stores, &held);
            let now = stores[0].read().unwrap().unwrap();
            let v: Value = serde_json::from_str(&now).unwrap();
            assert_eq!(
                v["mcpOAuth"]["plugin:chat:chat|0123456789abcdef"]["refreshToken"], "RT-B",
                "the newer sign-in kept (written at read {at})"
            );
        }
        // Unchanged, it goes.
        let stores: Vec<Box<dyn Store>> = vec![Box::new(Mem::new(&held_body))];
        assert_eq!(remove_held(&stores, &held).unwrap().len(), 1);
        assert!(present(&stores, &["plugin:chat:chat|0123456789abcdef".into()]).is_empty());
    }

    #[test]
    fn a_write_cut_short_is_put_back_and_fails() {
        let body = big();
        let m = Mem::new(&body);
        *m.cut_at.lock().unwrap() = Some(4096);
        let e = remove_from(&m, &["tracker|fedcba9876543210".into()]).unwrap_err();
        assert!(format!("{e:#}").contains("put back"), "{e:#}");
        assert_eq!(m.get(), body, "the store is as it was");
        // The same body with nothing cut: taken out, the rest kept.
        let m = Mem::new(&body);
        assert!(remove_from(&m, &["tracker|fedcba9876543210".into()]).unwrap());
        let v: Value = serde_json::from_str(&m.get()).unwrap();
        assert!(v["mcpOAuth"]["tracker|fedcba9876543210"].is_null());
        assert!(v["mcpOAuth"]["server-19|0123456789abcdef"].is_object());
    }

    #[test]
    fn a_store_changed_meanwhile_is_read_again_and_its_change_kept() {
        let body = big();
        let m = Mem::new(&body);
        // Claude Code rotates its login between our read and our check.
        let mut changed: Value = serde_json::from_str(&body).unwrap();
        changed["claudeAiOauth"]["accessToken"] = json!("rotated");
        *m.meddle.lock().unwrap() = Some((2, changed.to_string()));
        assert!(remove_from(&m, &["tracker|fedcba9876543210".into()]).unwrap());
        let v: Value = serde_json::from_str(&m.get()).unwrap();
        assert_eq!(
            v["claudeAiOauth"]["accessToken"], "rotated",
            "never rolled back"
        );
        assert!(v["mcpOAuth"]["tracker|fedcba9876543210"].is_null());
    }

    /// A store whose reads fail (as a refused Keychain read does) from read `n` on, or whose
    /// writes all leave something that isn't JSON.
    struct Flaky {
        mem: Mem,
        refuse_from: Option<usize>,
        garbage: bool,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl Store for Flaky {
        fn describe(&self) -> String {
            "the test store".into()
        }
        fn read(&self) -> Result<Option<String>> {
            let n = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if self.refuse_from.is_some_and(|f| n >= f) {
                bail!("access was refused");
            }
            self.mem.read()
        }
        fn write(&self, body: &str) -> Result<()> {
            self.mem.write(if self.garbage { "{\"cut" } else { body })
        }
    }

    #[test]
    fn a_read_back_refused_is_not_called_damage_and_nothing_more_is_written() {
        let body = sample();
        // Read 1: before; read 2: the check before the write; read 3: the read back.
        let f = Flaky {
            mem: Mem::new(&body),
            refuse_from: Some(3),
            garbage: false,
            reads: Default::default(),
        };
        let e = format!(
            "{:#}",
            remove_from(&f, &["tracker|fedcba9876543210".into()]).unwrap_err()
        );
        assert!(e.contains("couldn't be read back"), "{e}");
        assert!(
            !e.contains("damaged") || e.contains("not known to be damaged"),
            "{e}"
        );
        assert!(!e.contains("sign Claude Code in again"), "{e}");
        // Written once (the change), never "put back" over it.
        let v: Value = serde_json::from_str(&f.mem.get()).unwrap();
        assert!(v["mcpOAuth"]["tracker|fedcba9876543210"].is_null());
        // The same for a held sign-in going back.
        let held = hold(
            &[Box::new(Mem::new(&body)) as Box<dyn Store>],
            &["tracker|fedcba9876543210".into()],
        )
        .unwrap();
        let h = held[0].clone();
        let without = without(&body, &["tracker|fedcba9876543210".into()])
            .unwrap()
            .unwrap();
        let stores: Vec<Box<dyn Store>> = vec![Box::new(Flaky {
            mem: Mem::new(&without),
            refuse_from: Some(3),
            garbage: false,
            reads: Default::default(),
        })];
        let e = format!("{:#}", put_back(&stores, &h).unwrap_err());
        assert!(e.contains("couldn't be read back"), "{e}");
        assert!(!e.contains("sign Claude Code in again"), "{e}");
    }

    #[test]
    fn a_store_a_write_really_broke_is_called_damaged() {
        let f = Flaky {
            mem: Mem::new(&sample()),
            refuse_from: None,
            garbage: true,
            reads: Default::default(),
        };
        let e = format!(
            "{:#}",
            remove_from(&f, &["tracker|fedcba9876543210".into()]).unwrap_err()
        );
        assert!(e.contains("left damaged"), "{e}");
        // Read wrong, put back, and then the check refused: not called damaged.
        let f = Flaky {
            mem: Mem::new(&sample()),
            // 3: the read back (cut); 4: the check after putting it back.
            refuse_from: Some(4),
            garbage: false,
            reads: Default::default(),
        };
        *f.mem.cut_at.lock().unwrap() = Some(10);
        let e = format!(
            "{:#}",
            remove_from(&f, &["tracker|fedcba9876543210".into()]).unwrap_err()
        );
        assert!(e.contains("not known to be damaged"), "{e}");
        assert!(!e.contains("left damaged"), "{e}");
    }

    /// A fake `security` in a temp dir: every run appends its arguments (one per line, then a
    /// `--` line) to `args`, and `-i` copies its stdin to `stdin`. `find-generic-password`
    /// without `-w` names the account `acct-a`; with `-w` it prints `value` or exits `read_exit`.
    fn fake_security(dir: &Path, read: &str) -> PathBuf {
        let bin = dir.join("security");
        let script = format!(
            "#!/bin/sh\n\
             d='{d}'\n\
             for a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$d/args\"; done\n\
             echo -- >> \"$d/args\"\n\
             case \"$1\" in\n\
               -i) cat > \"$d/stdin\"; exit 0 ;;\n\
               find-generic-password)\n\
                 case \"$*\" in\n\
                   *-w*) {read} ;;\n\
                   *) echo '    \"acct\"<blob>=\"acct-a\"'; exit 0 ;;\n\
                 esac ;;\n\
             esac\n\
             exit 1\n",
            d = dir.display()
        );
        std::fs::write(&bin, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    fn keychain_with(bin: PathBuf, wait: std::time::Duration) -> Keychain {
        Keychain {
            service: "Claude Code-credentials-0123abcd".into(),
            security: bin,
            wait,
            account: Default::default(),
        }
    }

    #[test]
    fn a_keychain_write_goes_to_security_on_stdin_never_in_argv() {
        let d = tempfile::tempdir().unwrap();
        let k = keychain_with(
            fake_security(d.path(), "echo '{}'; exit 0"),
            std::time::Duration::from_secs(20),
        );
        let body = r#"{"mcpOAuth":{"x|0":{"refreshToken":"RT-SECRET-VALUE"}}}"#;
        k.write(body).unwrap();
        let args = std::fs::read_to_string(d.path().join("args")).unwrap();
        let hex = hex::encode(body);
        assert!(!args.contains("SECRET"), "{args}");
        assert!(!args.contains(&hex), "{args}");
        assert!(args.contains("\n-i\n"), "{args}");
        assert_eq!(
            std::fs::read_to_string(d.path().join("stdin")).unwrap(),
            format!(
                "add-generic-password -U -a \"acct-a\" -s \"Claude Code-credentials-0123abcd\" \
                 -X \"{hex}\"\n"
            )
        );
        assert_eq!(k.read().unwrap().as_deref(), Some("{}"));
    }

    #[test]
    fn a_keychain_value_too_long_for_security_i_fails_before_anything_runs() {
        let d = tempfile::tempdir().unwrap();
        let k = keychain_with(
            fake_security(d.path(), "exit 0"),
            std::time::Duration::from_secs(20),
        );
        k.prepare().unwrap();
        let before = keychain_failures();
        let e = format!("{:#}", k.write(&big()).unwrap_err());
        assert!(e.contains("never passes credentials as an argument"), "{e}");
        assert!(keychain_failures() > before);
        let args = std::fs::read_to_string(d.path().join("args")).unwrap();
        assert!(
            !args.contains("\n-i\n") && !args.starts_with("-i\n"),
            "{args}"
        );
        assert!(!d.path().join("stdin").exists());
    }

    #[test]
    fn a_keychain_read_refused_fails_and_a_missing_item_is_none() {
        let d = tempfile::tempdir().unwrap();
        let k = keychain_with(
            fake_security(d.path(), "exit 51"),
            std::time::Duration::from_secs(20),
        );
        let e = format!("{:#}", k.read().unwrap_err());
        assert!(e.contains("refused"), "{e}");
        let d = tempfile::tempdir().unwrap();
        let k = keychain_with(
            fake_security(d.path(), "exit 44"),
            std::time::Duration::from_secs(20),
        );
        assert_eq!(k.read().unwrap(), None);
    }

    #[test]
    fn a_hung_security_is_killed_at_the_limit_and_the_call_fails() {
        let d = tempfile::tempdir().unwrap();
        let pid = d.path().join("pid");
        let k = keychain_with(
            fake_security(
                d.path(),
                &format!("echo $$ > '{}'; exec sleep 60", pid.display()),
            ),
            // Long enough for the fake to start and say its pid under a loaded test run.
            std::time::Duration::from_secs(3),
        );
        let before = keychain_failures();
        let t = std::time::Instant::now();
        let e = format!("{:#}", k.read().unwrap_err());
        assert!(
            t.elapsed() < std::time::Duration::from_secs(30),
            "{:?}",
            t.elapsed()
        );
        assert!(e.contains("was stopped"), "{e}");
        assert!(keychain_failures() > before);
        let pid = std::fs::read_to_string(&pid).unwrap();
        let alive = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the hung security was killed");
    }

    #[test]
    fn the_keychain_service_follows_the_config_dir() {
        let home = Path::new("/home/user");
        assert_eq!(
            keychain_services(&home.join(".claude"), home)[0],
            "Claude Code-credentials"
        );
        let s = keychain_services(&home.join(".claude-personal"), home);
        let h = crate::fleet::sync::sha256_hex(b"/home/user/.claude-personal");
        assert_eq!(s, vec![format!("Claude Code-credentials-{}", &h[..8])]);
    }

    #[test]
    fn connectors_of_the_claude_ai_account_are_named() {
        let cj = json!({"claudeAiMcpEverConnected": ["claude.ai Mail", "claude.ai Drive"]});
        assert_eq!(
            claude_ai_connectors(&cj),
            ["claude.ai Mail", "claude.ai Drive"]
        );
    }
}
