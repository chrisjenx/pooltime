//! `pooltime secrets add <collection> [NAME…] [--env FILE:NAME,…]… [--file PATH]…`: put keys
//! typed in (at a hidden prompt, or one line each on stdin), keys from env files, and whole small
//! files into a collection (normally Deploy), using the **owner's own** `bw`. With `BW_SESSION`
//! set, that session is used; without, `add` runs `bw unlock --raw` itself (Touch ID through the
//! desktop app, or the master password at the terminal), keeps the session in memory only and
//! runs `bw lock` when done. It is what a move that found secrets missing from Deploy asks the
//! owner to run on the source machine.
//!
//! Values go to `bw` only on its stdin (base64 JSON, as `bw encode` makes), never on argv; what
//! `bw` prints back (the new item, value included) is never shown. An item already in the
//! collection under the same name is left as it is; when its value differs from the one given,
//! that is said, by name only (the two are compared by hash, in memory).

use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::json;

use super::{envfile, file_item_name, valid_name, Secret, FILE_ITEM_MAX};

/// How long one `bw` step may take.
const STEP_TIMEOUT: Duration = Duration::from_secs(120);

/// How long `bw unlock` may take: the owner touches the sensor or types the master password.
const UNLOCK_TIMEOUT: Duration = Duration::from_secs(300);

/// What to do when `bw` says it is locked (a stale `BW_SESSION`).
pub const UNLOCK_FIRST: &str = "your Bitwarden is locked: unset BW_SESSION and run this again; \
     pooltime secrets add unlocks it itself (Touch ID or your master password) and locks it \
     when done";

/// What to add.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Spec {
    /// Keys whose values are typed in, in order.
    pub typed: Vec<String>,
    /// Env files (as given, and where they are) and the names to take from each.
    pub env: Vec<(String, PathBuf, Vec<String>)>,
    /// Files (as given, and where they are).
    pub files: Vec<(String, PathBuf)>,
}

/// `FILE:NAME,NAME` (the last `:` splits) into the file and its names.
pub fn parse_env_arg(arg: &str) -> Result<(String, Vec<String>)> {
    let (file, names) = arg
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("--env takes FILE:NAME,NAME…, not {arg:?}"))?;
    let names: Vec<String> = names
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect();
    if file.is_empty() || names.is_empty() {
        bail!("--env takes FILE:NAME,NAME…, not {arg:?}");
    }
    if let Some(bad) = names.iter().find(|n| !valid_name(n)) {
        bail!("{bad:?} is not a variable name");
    }
    Ok((file.to_owned(), names))
}

/// `p` with a leading `~/` (or `$HOME/`) as `home`.
pub fn expand(p: &str, home: &Path) -> PathBuf {
    for pre in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(rest) = p.strip_prefix(pre) {
            return home.join(rest);
        }
    }
    PathBuf::from(p)
}

#[derive(Deserialize)]
struct Collection {
    id: String,
    name: String,
    #[serde(default, rename = "organizationId")]
    organization_id: Option<String>,
}

#[derive(Deserialize)]
struct FieldName {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    value: Option<Secret>,
}

/// An item's names, and its values only to compare (never shown or kept).
#[derive(Deserialize)]
struct ItemNames {
    name: String,
    #[serde(default)]
    fields: Option<Vec<FieldName>>,
    #[serde(default)]
    login: Option<LoginValue>,
    #[serde(default)]
    notes: Option<Secret>,
}

#[derive(Deserialize)]
struct LoginValue {
    #[serde(default)]
    password: Option<Secret>,
}

/// A value's hash as values are compared (trimmed), in memory only.
pub(crate) fn digest(s: &str) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(s.trim().as_bytes()).to_vec()
}

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// The owner's `bw`.
pub struct OwnerBw {
    pub bw: PathBuf,
    pub session: Secret,
    /// pooltime's private `bw` state folder: never pointed at.
    pub private_state: PathBuf,
    /// The session is the owner's `BW_SESSION`, not one `add` unlocked itself.
    pub given: bool,
}

/// The owner's `bw` with its own data folder (never pooltime's private one) and no `BW_*` from
/// this environment.
fn owner_cmd(bw: &Path, private_state: &Path) -> Result<Command> {
    let mut cmd = Command::new(bw);
    for (k, _) in std::env::vars_os() {
        let ks = k.to_string_lossy();
        if ks.starts_with("BW_") || ks == super::bw::PASSWORD_ENV {
            cmd.env_remove(&k);
        }
    }
    if std::env::var_os("BITWARDENCLI_APPDATA_DIR")
        .is_some_and(|d| same_dir(Path::new(&d), private_state))
    {
        bail!(
            "BITWARDENCLI_APPDATA_DIR points at pooltime's own Bitwarden folder: unset it, so \
             your own bw is used"
        );
    }
    Ok(cmd)
}

/// What `add` says when it would have to unlock Bitwarden with nobody at a terminal (a Claude
/// session, a script): it never starts `bw unlock` (a Touch ID prompt, a wait) then.
pub const NO_TERMINAL: &str = "pooltime secrets add unlocks your Bitwarden only at a terminal, \
     and there is none here: run this in your own terminal, or set BW_SESSION first";

/// How `add` gets at the owner's Bitwarden.
pub enum Access {
    /// The owner's `BW_SESSION`: used as it is, never locked.
    Session(Secret),
    /// `bw unlock` here, with the master password asked on this input; locked when done.
    Unlock(Stdio),
}

/// Whether stdin and stderr are terminals.
#[derive(Clone, Copy, Debug)]
pub struct Terminal {
    pub stdin: bool,
    pub stderr: bool,
}

/// [`Access::Session`] with `session`; else [`Access::Unlock`] when someone is at a terminal:
/// stdin is one, or (values piped in) stderr is one and `open_tty` opens it. Otherwise
/// [`NO_TERMINAL`].
pub fn access(
    session: Option<Secret>,
    term: Terminal,
    open_tty: impl FnOnce() -> std::io::Result<std::fs::File>,
) -> Result<Access> {
    if let Some(s) = session {
        return Ok(Access::Session(s));
    }
    if term.stdin {
        return Ok(Access::Unlock(Stdio::inherit()));
    }
    if term.stderr {
        if let Ok(tty) = open_tty() {
            return Ok(Access::Unlock(Stdio::from(tty)));
        }
    }
    bail!(NO_TERMINAL)
}

/// How to get at Bitwarden ([`access`], checked first, so nothing is asked when it can't be
/// had), then every value ([`entries`]).
pub fn prepare(
    spec: &Spec,
    home: &Path,
    session: Option<Secret>,
    term: Terminal,
    open_tty: impl FnOnce() -> std::io::Result<std::fs::File>,
    values: Values,
) -> Result<(Access, Vec<Entry>)> {
    let access = access(session, term, open_tty)?;
    Ok((access, entries(spec, home, values)?))
}

/// `bw unlock --raw` on the owner's own `bw`: Touch ID through the desktop app, or the master
/// password asked on `tty` (bw asks on stderr, which is the terminal's). The session key it
/// prints is kept in memory only.
pub fn unlock(bw: &Path, private_state: &Path, tty: Stdio) -> Result<Secret> {
    const HOW: &str = "log in with bw login if you never have, or unlock it yourself (export \
         BW_SESSION=\"$(bw unlock --raw)\") and run this again";
    let mut cmd = owner_cmd(bw, private_state)?;
    cmd.args(["unlock", "--raw"])
        .stdin(tty)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = crate::util::spawn_retrying(&mut cmd).context("run bw unlock")?;
    let mut pipe = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(p) = pipe.as_mut() {
            let _ = p.read_to_end(&mut b);
        }
        b
    });
    let status =
        crate::util::wait_with_deadline(&mut child, UNLOCK_TIMEOUT, Duration::from_millis(50))
            .context("wait for bw unlock")?;
    let key = Secret::new(
        String::from_utf8_lossy(&reader.join().unwrap_or_default())
            .trim()
            .to_owned(),
    );
    match status {
        None => bail!(
            "bw unlock did not finish within {}s",
            UNLOCK_TIMEOUT.as_secs()
        ),
        Some(s) if !s.success() => bail!("bw unlock failed (bw says why above): {HOW}"),
        Some(_) => {}
    }
    let k = key.expose();
    if k.is_empty() || k.chars().any(char::is_whitespace) {
        bail!("bw unlock ended without giving pooltime a session to use: {HOW}");
    }
    Ok(key)
}

/// `SIGINT` ignored in this process, the previous action restored on drop: a Ctrl-C can't stop
/// `add` between unlocking and locking again. (`bw` is a Node script, and Node resets SIGINT to
/// the default, so the `bw` steps meanwhile run in their own process group instead, out of the
/// terminal's reach: see [`OwnerBw::run`].) Holds `run`'s lock on the process-wide signal
/// actions meanwhile.
struct NoInterrupt {
    old: Option<libc::sigaction>,
    _held: std::sync::MutexGuard<'static, ()>,
}

impl NoInterrupt {
    fn install() -> NoInterrupt {
        let held = super::run::RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // SAFETY: SIG_IGN runs no code; `old` receives the previous action, restored on drop.
        let old = unsafe {
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = libc::SIG_IGN;
            libc::sigemptyset(&mut new.sa_mask);
            let mut old: libc::sigaction = std::mem::zeroed();
            (libc::sigaction(libc::SIGINT, &new, &mut old) == 0).then_some(old)
        };
        NoInterrupt { old, _held: held }
    }
}

impl Drop for NoInterrupt {
    fn drop(&mut self) {
        if let Some(old) = self.old.take() {
            // SAFETY: restores the action `install` replaced.
            unsafe {
                libc::sigaction(libc::SIGINT, &old, std::ptr::null_mut());
            }
        }
    }
}

/// Runs `bw lock` on drop unless taken first: the vault `add` unlocked is locked again even
/// when it panics.
struct LockOnDrop<'a>(Option<&'a OwnerBw>);

impl Drop for LockOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(o) = self.0.take() {
            let _ = o.step(&["lock"], None, &[]);
        }
    }
}

/// Runs `f` with the owner's `bw`: with the owner's session as it is, or unlocked here by
/// [`unlock`] and locked again afterwards, whether `f` worked, failed or panicked (a Ctrl-C
/// meanwhile stops neither this process nor its `bw` steps).
pub fn with_owner<T>(
    bw: PathBuf,
    private_state: PathBuf,
    access: Access,
    out: &mut dyn Write,
    f: impl FnOnce(&OwnerBw, &mut dyn Write) -> Result<T>,
) -> Result<T> {
    let (session, given) = match access {
        Access::Session(s) => (s, true),
        Access::Unlock(tty) => (unlock(&bw, &private_state, tty)?, false),
    };
    let owner = OwnerBw {
        bw,
        session,
        private_state,
        given,
    };
    // Declared first, so dropped last: SIGINT stays ignored until the lock is done.
    let _quiet = (!given).then(NoInterrupt::install);
    let mut lock = LockOnDrop((!given).then_some(&owner));
    let r = f(&owner, out);
    if let Some(o) = lock.0.take() {
        // What is said here never hides `r`.
        let _ = match o.step(&["lock"], None, &[]) {
            Ok(_) => writeln!(out, "locked your Bitwarden again"),
            Err(e) => writeln!(out, "{e:#}; run bw lock yourself"),
        };
    }
    r
}

impl OwnerBw {
    fn run(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<Out> {
        let mut cmd = owner_cmd(&self.bw, &self.private_state)?;
        cmd.args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.env("BW_SESSION", self.session.expose())
            .env("BW_NOINTERACTION", "true");
        if !self.given {
            // After `add`'s own unlock: in a process group of its own, so a Ctrl-C at the
            // terminal (sent to the foreground group) can't kill a step before the lock. It
            // never reads the terminal (stdin is piped or null); `bw unlock` stays in the
            // foreground group to ask for the password.
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let step = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        let mut child =
            crate::util::spawn_retrying(&mut cmd).with_context(|| format!("run bw {step}"))?;
        let feed = stdin.map(|b| b.to_vec());
        let mut pipe = child.stdin.take();
        let writer = std::thread::spawn(move || {
            if let (Some(p), Some(b)) = (pipe.as_mut(), feed) {
                let _ = p.write_all(&b);
            }
            drop(pipe);
        });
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
        let _ = writer.join();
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

    /// Runs a step that must succeed; its stdout. `known` values are taken out of `bw`'s
    /// complaint.
    fn step(&self, args: &[&str], stdin: Option<&[u8]>, known: &[&str]) -> Result<String> {
        let out = self.run(args, stdin)?;
        if out.ok {
            return Ok(out.stdout);
        }
        let mut line = out
            .stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .to_owned();
        for v in known
            .iter()
            .chain([&self.session.expose()])
            .filter(|v| !v.is_empty())
        {
            line = line.replace(v, "<redacted>");
        }
        let line = crate::redact::redact(&line, "***");
        let line: String = line.chars().take(200).collect();
        let step = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            bail!("bw {step} failed");
        }
        if line.to_ascii_lowercase().contains("locked") {
            if self.given {
                bail!("bw {step} failed ({line}): {UNLOCK_FIRST}");
            }
            bail!(
                "bw {step} failed ({line}): your Bitwarden locked again while adding; run this \
                 again"
            );
        }
        bail!("bw {step} failed ({line})")
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let c = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    c(a) == c(b)
}

/// One thing to put in the collection.
pub struct Entry {
    /// The item's name: a variable, or [`file_item_name`].
    name: String,
    /// What the owner is told it is.
    shown: String,
    /// A Login's password, or a Secure Note's notes (a file's bytes in base64).
    value: Secret,
    file: bool,
}

/// Where the typed keys' values come from.
pub enum Values<'a> {
    /// Asked one by one (`NAME: `, not echoed).
    Prompt(&'a mut dyn FnMut(&str) -> std::io::Result<String>),
    /// One line per name, in order (stdin when it is not a terminal).
    Lines(&'a mut dyn BufRead),
}

/// The typed names are variable names, and no name is given twice (typed or from an env file).
fn check_names(spec: &Spec) -> Result<()> {
    if let Some(bad) = spec.typed.iter().find(|n| !valid_name(n)) {
        bail!("{bad:?} is not a variable name");
    }
    let mut seen = BTreeMap::new();
    let all = spec.env.iter().flat_map(|(_, _, ns)| ns).chain(&spec.typed);
    for n in all {
        if seen.insert(n.as_str(), ()).is_some() {
            bail!("{n} is given twice");
        }
    }
    Ok(())
}

/// A typed value with only its line ending taken off; never empty.
fn typed_value(name: &str, raw: String) -> Result<Secret> {
    let raw = Secret::new(raw);
    let v = raw.expose();
    let v = v.strip_suffix('\n').unwrap_or(v);
    let v = v.strip_suffix('\r').unwrap_or(v);
    if v.is_empty() {
        bail!("no value given for {name}: nothing added");
    }
    Ok(Secret::new(v))
}

/// The typed keys' values, from `values`, in `names`' order.
fn read_typed(names: &[String], values: Values) -> Result<Vec<(String, Secret)>> {
    let mut got = Vec::with_capacity(names.len());
    match values {
        Values::Prompt(ask) => {
            for n in names {
                let raw = ask(n).map_err(|e| anyhow!("can't read {n}: {}", e.kind()))?;
                got.push((n.clone(), typed_value(n, raw)?));
            }
        }
        Values::Lines(r) => {
            for n in names {
                let mut buf = String::new();
                let read = r.read_line(&mut buf);
                let buf = Secret::new(buf);
                if read.map_err(|e| anyhow!("can't read {n} from stdin: {}", e.kind()))? == 0 {
                    bail!(
                        "stdin has no line for {n}: give one value per name, one per line, in \
                         order; nothing added"
                    );
                }
                got.push((n.clone(), typed_value(n, buf.expose().to_owned())?));
            }
            let mut rest = Vec::new();
            r.read_to_end(&mut rest)
                .map_err(|e| anyhow!("can't read stdin: {}", e.kind()))?;
            let rest = Secret::new(String::from_utf8_lossy(&rest).into_owned());
            if !rest.expose().trim().is_empty() {
                bail!(
                    "stdin has more lines than the {} name(s) given: one value per name, in \
                     order; nothing added",
                    names.len()
                );
            }
        }
    }
    Ok(got)
}

/// Every value to add, read before anything is added: env files' keys and files first (so a
/// missing one fails before anything is asked), then the typed keys' values from `values`.
pub fn entries(spec: &Spec, home: &Path, values: Values) -> Result<Vec<Entry>> {
    if spec.typed.is_empty() && spec.env.is_empty() && spec.files.is_empty() {
        bail!("nothing to add: give NAME…, --env FILE:NAME,… or --file PATH");
    }
    check_names(spec)?;
    let mut entries = Vec::new();
    for (shown, path, names) in &spec.env {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow!("can't read {shown}: {}", e.kind()))?;
        let mut values = envfile::values(&text);
        let missing: Vec<&str> = names
            .iter()
            .filter(|n| !values.contains_key(*n))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            bail!("{shown} has no {}", missing.join(", "));
        }
        for n in names {
            let value = values.remove(n).expect("checked above");
            if value.expose().is_empty() {
                bail!("{n} is empty in {shown}");
            }
            entries.push(Entry {
                name: n.clone(),
                shown: format!("{n} (from {shown})"),
                value,
                file: false,
            });
        }
    }
    for (shown, path) in &spec.files {
        let meta =
            std::fs::metadata(path).map_err(|e| anyhow!("can't read {shown}: {}", e.kind()))?;
        if !meta.is_file() {
            bail!("{shown} is not a file");
        }
        if meta.len() > FILE_ITEM_MAX {
            bail!(
                "{shown} is {} bytes, over the {FILE_ITEM_MAX} a Bitwarden item holds",
                meta.len()
            );
        }
        let bytes = std::fs::read(path).map_err(|e| anyhow!("can't read {shown}: {}", e.kind()))?;
        let canon_home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
        let abs = path.canonicalize().unwrap_or_else(|_| path.clone());
        let rel = abs
            .strip_prefix(&canon_home)
            .or_else(|_| path.strip_prefix(home))
            .map_err(|_| anyhow!("{shown} is not in your home folder"))?
            .to_path_buf();
        entries.push(Entry {
            name: file_item_name(&rel),
            shown: format!("file ~/{}", rel.display()),
            value: Secret::new(base64::engine::general_purpose::STANDARD.encode(bytes)),
            file: true,
        });
    }
    if !spec.typed.is_empty() {
        for (name, value) in read_typed(&spec.typed, values)? {
            entries.push(Entry {
                shown: name.clone(),
                name,
                value,
                file: false,
            });
        }
    }
    let mut seen = BTreeMap::new();
    for e in &entries {
        if seen.insert(e.name.clone(), ()).is_some() {
            bail!("{} is given twice", e.shown);
        }
    }
    Ok(entries)
}

/// Adds each of `entries` the collection lacks. Says what it did, by name only.
pub fn put(
    owner: &OwnerBw,
    collection: &str,
    entries: &[Entry],
    out: &mut dyn Write,
) -> Result<()> {
    owner.step(&["sync"], None, &[])?;
    let cols: Vec<Collection> =
        serde_json::from_str(owner.step(&["list", "collections"], None, &[])?.trim())
            .map_err(|_| anyhow!("bw list collections printed something unexpected"))?;
    let matching: Vec<&Collection> = cols.iter().filter(|c| c.name == collection).collect();
    let col = match matching[..] {
        [c] => c,
        [] => bail!("your Bitwarden has no collection named {collection:?}"),
        _ => bail!("more than one collection is named {collection:?}: rename one in Bitwarden"),
    };
    let org = col
        .organization_id
        .clone()
        .ok_or_else(|| anyhow!("the {collection} collection belongs to no organization"))?;
    let items: Vec<ItemNames> = serde_json::from_str(
        owner
            .step(&["list", "items", "--collectionid", &col.id], None, &[])?
            .trim(),
    )
    .map_err(|_| anyhow!("bw list items printed something unexpected"))?;
    // Each name there, with the hash of its value (an item's password or notes, a field's
    // value).
    let mut have: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    for i in &items {
        let value = i
            .login
            .as_ref()
            .and_then(|l| l.password.as_ref())
            .or(i.notes.as_ref())
            .map(|v| digest(v.expose()));
        have.entry(i.name.clone()).or_insert(value);
        for f in i.fields.iter().flatten() {
            if let Some(n) = &f.name {
                have.entry(n.clone())
                    .or_insert(f.value.as_ref().map(|v| digest(v.expose())));
            }
        }
    }

    let mut added = 0;
    for e in entries {
        if let Some(there) = have.get(&e.name) {
            if there
                .as_ref()
                .is_some_and(|d| *d != digest(e.value.expose()))
            {
                writeln!(
                    out,
                    "{} is in {collection} already, with a different value; left as it is \
                     (change it in Bitwarden if that one is stale)",
                    e.shown
                )?;
            } else {
                writeln!(out, "{} is in {collection} already; left as it is", e.shown)?;
            }
            continue;
        }
        let item = if e.file {
            json!({
                "organizationId": org, "collectionIds": [col.id], "folderId": null,
                "type": 2, "name": e.name, "notes": e.value.expose(), "favorite": false,
                "fields": [], "secureNote": {"type": 0}, "reprompt": 0,
            })
        } else {
            json!({
                "organizationId": org, "collectionIds": [col.id], "folderId": null,
                "type": 1, "name": e.name, "notes": null, "favorite": false, "fields": [],
                "login": {"uris": [], "username": null, "password": e.value.expose(), "totp": null},
                "reprompt": 0,
            })
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&item)?);
        owner
            .step(
                &["create", "item"],
                Some(encoded.as_bytes()),
                &[e.value.expose(), &encoded],
            )
            .with_context(|| {
                if added == 0 {
                    format!("adding {} (nothing was added)", e.shown)
                } else {
                    format!(
                        "adding {} (the keys listed above as added are in {collection} now; run \
                         this again to add the rest, and those are left as they are)",
                        e.shown
                    )
                }
            })?;
        writeln!(out, "added {} to {collection}", e.shown)?;
        added += 1;
    }
    if added > 0 {
        owner.step(&["sync"], None, &[])?;
    }
    writeln!(
        out,
        "done: {added} added. Machines read {collection} at once (move a session again if one \
         was waiting for these)."
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stub of the owner's `bw`: logs its argv and BW_SESSION, keeps what `create item` got
    /// on stdin, lists `collections.json` and `items.json`.
    const STUB: &str = r#"#!/bin/sh
d="$(dirname "$0")"
{ printf 'argv:'; for a in "$@"; do printf ' %s' "$a"; done; printf ' | session=%s\n' "$BW_SESSION"; } >> "$d/log"
ps -o pgid= -p $$ | tr -d ' ' >> "$d/pgids"
case "$1 $2" in
  "sync "*) echo "Syncing complete." ;;
  "list collections") cat "$d/collections.json" ;;
  "list items") if [ -e "$d/locked" ]; then echo "Vault is locked." >&2; exit 1; fi; cat "$d/items.json" ;;
  "create item") n=$(ls "$d" | grep -c '^created'); if [ -e "$d/create-fails-at-$n" ]; then cat > /dev/null; echo "Something went wrong." >&2; exit 1; fi; cat > "$d/created-$n"; echo '{"id":"new"}' ;;
  "unlock --raw") if [ -e "$d/unlock-fails" ]; then echo "Invalid master password." >&2; exit 1; fi; printf 'UNLOCKED-SESSION-FAKE' ;;
  "lock "*) echo "Your vault is locked." ;;
  *) echo "unknown" >&2; exit 2 ;;
esac
"#;

    fn stub() -> (tempfile::TempDir, OwnerBw) {
        let t = tempfile::tempdir().unwrap();
        let bw = t.path().join("bw");
        std::fs::write(&bw, STUB).unwrap();
        std::fs::set_permissions(&bw, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            t.path().join("collections.json"),
            r#"[{"id":"c-deploy","organizationId":"o-1","name":"Deploy"}]"#,
        )
        .unwrap();
        std::fs::write(
            t.path().join("items.json"),
            r#"[{"name":"HAVE_IT","type":1,"login":{"password":"x"}}]"#,
        )
        .unwrap();
        let owner = OwnerBw {
            bw,
            session: Secret::new("OWNER-SESSION-FAKE"),
            private_state: t.path().join("private"),
            given: true,
        };
        (t, owner)
    }

    /// `entries` then `put`, as the command does.
    fn add(
        owner: &OwnerBw,
        spec: &Spec,
        home: &Path,
        values: Values,
        out: &mut dyn Write,
    ) -> Result<()> {
        let entries = entries(spec, home, values)?;
        put(owner, "Deploy", &entries, out)
    }

    fn no_input() -> std::io::Cursor<Vec<u8>> {
        std::io::Cursor::new(Vec::new())
    }

    #[test]
    fn env_arguments() {
        assert_eq!(
            parse_env_arg("~/.infra.env:A,B").unwrap(),
            (
                "~/.infra.env".to_owned(),
                vec!["A".to_owned(), "B".to_owned()]
            )
        );
        assert!(parse_env_arg("~/.infra.env").is_err());
        assert!(parse_env_arg("f:my-key").is_err());
        let home = Path::new("/home/user");
        assert_eq!(expand("~/.x", home), home.join(".x"));
        assert_eq!(expand("/abs", home), PathBuf::from("/abs"));
    }

    #[test]
    fn adds_keys_and_files_through_stdin_never_argv() {
        let (t, owner) = stub();
        let home = t.path().join("home");
        std::fs::create_dir_all(home.join(".state")).unwrap();
        std::fs::write(
            home.join(".infra.env"),
            "export A_TOKEN=VALUE-A-FAKE\nHAVE_IT=old\nUNRELATED=nope\n",
        )
        .unwrap();
        std::fs::write(home.join(".state/signing.key"), [0u8, 1, 2, 250, 255]).unwrap();
        let spec = Spec {
            typed: vec![],
            env: vec![(
                "~/.infra.env".into(),
                home.join(".infra.env"),
                vec!["A_TOKEN".into(), "HAVE_IT".into()],
            )],
            files: vec![(
                "~/.state/signing.key".into(),
                home.join(".state/signing.key"),
            )],
        };
        let mut out = Vec::new();
        add(
            &owner,
            &spec,
            &home,
            Values::Lines(&mut no_input()),
            &mut out,
        )
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("added A_TOKEN (from ~/.infra.env) to Deploy"),
            "{out}"
        );
        assert!(
            out.contains(
                "HAVE_IT (from ~/.infra.env) is in Deploy already, with a different value"
            ),
            "{out}"
        );
        assert!(!out.contains("old") && !out.contains("\"x\""), "{out}");
        assert!(
            out.contains("added file ~/.state/signing.key to Deploy"),
            "{out}"
        );
        assert!(!out.contains("VALUE-A-FAKE"));
        let log = std::fs::read_to_string(t.path().join("log")).unwrap();
        assert!(!log.contains("VALUE-A-FAKE"), "no value on argv: {log}");
        assert!(!log.contains("UNRELATED"));
        assert!(log.contains("session=OWNER-SESSION-FAKE"));
        assert!(!log
            .lines()
            .any(|l| l.split(" | ").next().unwrap().contains("OWNER-SESSION")));
        let created: Vec<serde_json::Value> = (0..2)
            .map(|n| {
                let b64 = std::fs::read_to_string(t.path().join(format!("created-{n}"))).unwrap();
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .unwrap();
                serde_json::from_slice(&raw).unwrap()
            })
            .collect();
        assert_eq!(created[0]["name"], "A_TOKEN");
        assert_eq!(created[0]["login"]["password"], "VALUE-A-FAKE");
        assert_eq!(created[0]["collectionIds"][0], "c-deploy");
        assert_eq!(created[0]["organizationId"], "o-1");
        assert_eq!(created[1]["name"], "file:~/.state/signing.key");
        assert_eq!(created[1]["type"], 2);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(created[1]["notes"].as_str().unwrap())
            .unwrap();
        assert_eq!(bytes, [0u8, 1, 2, 250, 255]);
        assert!(
            !t.path().join("created-2").exists(),
            "HAVE_IT was not added"
        );
    }

    #[test]
    fn a_missing_name_adds_nothing() {
        let (t, owner) = stub();
        let home = t.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".x.env"), "A=1\n").unwrap();
        let spec = Spec {
            typed: vec![],
            env: vec![(
                "~/.x.env".into(),
                home.join(".x.env"),
                vec!["A".into(), "B".into()],
            )],
            files: vec![],
        };
        let err = add(
            &owner,
            &spec,
            &home,
            Values::Lines(&mut no_input()),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "~/.x.env has no B");
        assert!(!t.path().join("log").exists(), "bw never ran");
    }

    fn typed(names: &[&str]) -> Spec {
        Spec {
            typed: names.iter().map(|n| (*n).to_owned()).collect(),
            ..Spec::default()
        }
    }

    /// What `create item` got, decoded, in order.
    fn created(t: &Path) -> Vec<serde_json::Value> {
        (0..)
            .map_while(|n| std::fs::read_to_string(t.join(format!("created-{n}"))).ok())
            .map(|b64| {
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .unwrap();
                serde_json::from_slice(&raw).unwrap()
            })
            .collect()
    }

    #[test]
    fn typed_names_must_be_variables_and_given_once() {
        let home = Path::new("/nonexistent-home");
        let err = |spec: &Spec| {
            entries(spec, home, Values::Lines(&mut no_input()))
                .err()
                .expect("refused")
                .to_string()
        };
        assert_eq!(
            err(&typed(&["my-key"])),
            "\"my-key\" is not a variable name"
        );
        assert_eq!(err(&typed(&["1A"])), "\"1A\" is not a variable name");
        assert_eq!(err(&typed(&["A", "A"])), "A is given twice");
        let mut both = typed(&["A"]);
        both.env
            .push(("~/.x.env".into(), home.join(".x.env"), vec!["A".into()]));
        assert_eq!(err(&both), "A is given twice");
        assert!(err(&Spec::default()).starts_with("nothing to add"));
    }

    #[test]
    fn stdin_lines_are_the_values_in_order_through_stdin_never_argv() {
        let (t, owner) = stub();
        let mut input = std::io::Cursor::new(b"VALUE-A-FAKE\r\nVALUE-B-FAKE".to_vec());
        let mut out = Vec::new();
        add(
            &owner,
            &typed(&["B_TOKEN", "A_TOKEN"]),
            t.path(),
            Values::Lines(&mut input),
            &mut out,
        )
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("added B_TOKEN to Deploy"), "{out}");
        assert!(out.contains("added A_TOKEN to Deploy"), "{out}");
        assert!(!out.contains("VALUE-"), "{out}");
        let c = created(t.path());
        assert_eq!(c.len(), 2);
        assert_eq!(
            (&c[0]["name"], &c[0]["login"]["password"]),
            (&json!("B_TOKEN"), &json!("VALUE-A-FAKE"))
        );
        assert_eq!(
            (&c[1]["name"], &c[1]["login"]["password"]),
            (&json!("A_TOKEN"), &json!("VALUE-B-FAKE"))
        );
        let log = std::fs::read_to_string(t.path().join("log")).unwrap();
        assert!(!log.contains("VALUE-"), "no value on argv: {log}");
    }

    #[test]
    fn a_typed_key_already_there_is_left_as_it_is() {
        let (t, owner) = stub();
        let mut out = Vec::new();
        let mut ask = |_: &str| Ok("VALUE-NEW-FAKE".to_owned());
        add(
            &owner,
            &typed(&["HAVE_IT"]),
            t.path(),
            Values::Prompt(&mut ask),
            &mut out,
        )
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("HAVE_IT is in Deploy already, with a different value; left as it is"),
            "{out}"
        );
        assert!(!out.contains("VALUE-NEW-FAKE"), "{out}");
        assert!(created(t.path()).is_empty());
    }

    #[test]
    fn empty_missing_or_extra_lines_add_nothing_and_never_show_a_value() {
        let names = typed(&["A", "B", "C"]);
        for (input, want) in [
            (
                &b"VALUE-1-FAKE\n\nVALUE-3-FAKE\n"[..],
                "no value given for B",
            ),
            (
                &b"VALUE-1-FAKE\n\r\nVALUE-3-FAKE\n"[..],
                "no value given for B",
            ),
            (
                &b"VALUE-1-FAKE\nVALUE-2-FAKE\n"[..],
                "stdin has no line for C",
            ),
            (
                &b"VALUE-1-FAKE\nVALUE-2-FAKE\nVALUE-3-FAKE\nVALUE-4-FAKE\n"[..],
                "stdin has more lines than the 3 name(s) given",
            ),
        ] {
            let mut r = std::io::Cursor::new(input.to_vec());
            let err = entries(
                &names,
                Path::new("/nonexistent-home"),
                Values::Lines(&mut r),
            )
            .err()
            .expect("refused");
            let msg = format!("{err:#} {err:?}");
            assert!(msg.contains(want), "{msg}");
            assert!(!msg.contains("VALUE-"), "{msg}");
        }
        // A trailing blank line is only the end of the input.
        let mut r = std::io::Cursor::new(b"VALUE-1-FAKE\nVALUE-2-FAKE\nVALUE-3-FAKE\n\n".to_vec());
        assert_eq!(
            entries(&names, Path::new("/x"), Values::Lines(&mut r))
                .unwrap()
                .len(),
            3
        );
        let mut ask = |n: &str| {
            Ok(if n == "B" {
                String::new()
            } else {
                "VALUE-FAKE".into()
            })
        };
        let err = entries(&names, Path::new("/x"), Values::Prompt(&mut ask))
            .err()
            .expect("refused");
        assert_eq!(err.to_string(), "no value given for B: nothing added");
    }

    /// Runs `with_owner` on the stub with `session`, `f` adding one typed key.
    fn run_with_owner(
        t: &tempfile::TempDir,
        owner: &OwnerBw,
        session: Option<Secret>,
        fail: bool,
    ) -> (Result<()>, String, String) {
        let mut ask = |_: &str| Ok("VALUE-FAKE".to_owned());
        let e = entries(&typed(&["NEW_KEY"]), t.path(), Values::Prompt(&mut ask)).unwrap();
        let mut out = Vec::new();
        let access = match session {
            Some(s) => Access::Session(s),
            None => Access::Unlock(Stdio::null()),
        };
        let r = with_owner(
            owner.bw.clone(),
            owner.private_state.clone(),
            access,
            &mut out,
            |o, out| {
                put(o, "Deploy", &e, out)?;
                if fail {
                    bail!("failed after adding");
                }
                Ok(())
            },
        );
        let log = std::fs::read_to_string(t.path().join("log")).unwrap_or_default();
        (r, String::from_utf8(out).unwrap(), log)
    }

    #[test]
    fn without_bw_session_it_unlocks_then_locks_again() {
        let (t, owner) = stub();
        let (r, out, log) = run_with_owner(&t, &owner, None, false);
        r.unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines[0], "argv: unlock --raw | session=", "{log}");
        assert!(
            lines[1..]
                .iter()
                .all(|l| l.ends_with("session=UNLOCKED-SESSION-FAKE")),
            "{log}"
        );
        assert_eq!(
            *lines.last().unwrap(),
            "argv: lock | session=UNLOCKED-SESSION-FAKE"
        );
        assert!(log.contains("argv: create item"), "{log}");
        assert!(out.contains("added NEW_KEY to Deploy"), "{out}");
        assert!(out.ends_with("locked your Bitwarden again\n"), "{out}");
        assert!(!out.contains("UNLOCKED-SESSION-FAKE"), "{out}");
        // `bw unlock` in this process group (the terminal's), every later step in its own.
        let ours = pgids(&t);
        // SAFETY: getpgrp(2) can't fail.
        let here = unsafe { libc::getpgrp() }.to_string();
        assert_eq!(ours[0], here);
        assert_eq!(ours.len(), lines.len());
        assert!(ours[1..].iter().all(|g| *g != here), "{ours:?}");
    }

    /// Each stub run's process group, in order.
    fn pgids(t: &tempfile::TempDir) -> Vec<String> {
        std::fs::read_to_string(t.path().join("pgids"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn it_locks_again_even_when_adding_failed() {
        let (t, owner) = stub();
        let (r, _, log) = run_with_owner(&t, &owner, None, true);
        assert_eq!(r.unwrap_err().to_string(), "failed after adding");
        assert!(
            log.ends_with("argv: lock | session=UNLOCKED-SESSION-FAKE\n"),
            "{log}"
        );
    }

    #[test]
    fn with_bw_session_it_neither_unlocks_nor_locks() {
        let (t, owner) = stub();
        let (r, out, log) =
            run_with_owner(&t, &owner, Some(Secret::new("OWNER-SESSION-FAKE")), false);
        r.unwrap();
        assert!(
            !log.contains("unlock") && !log.contains("argv: lock"),
            "{log}"
        );
        assert!(
            log.lines()
                .all(|l| l.ends_with("session=OWNER-SESSION-FAKE")),
            "{log}"
        );
        assert!(!out.contains("locked"), "{out}");
        // SAFETY: getpgrp(2) can't fail.
        let here = unsafe { libc::getpgrp() }.to_string();
        assert!(pgids(&t).iter().all(|g| *g == here));
    }

    #[test]
    fn a_failed_unlock_adds_nothing_and_locks_nothing() {
        let (t, owner) = stub();
        std::fs::write(t.path().join("unlock-fails"), "").unwrap();
        let (r, _, log) = run_with_owner(&t, &owner, None, false);
        let err = r.unwrap_err().to_string();
        assert!(err.starts_with("bw unlock failed"), "{err}");
        assert_eq!(log, "argv: unlock --raw | session=\n");
    }

    fn no_tty() -> std::io::Result<std::fs::File> {
        Err(std::io::ErrorKind::NotFound.into())
    }

    #[test]
    fn with_no_terminal_it_refuses_at_once_without_asking() {
        let (t, _) = stub();
        let none = Terminal {
            stdin: false,
            stderr: false,
        };
        let mut ask = |_: &str| -> std::io::Result<String> { panic!("asked for a value") };
        for (term, tty_opens) in [
            (none, true),
            (
                Terminal {
                    stdin: false,
                    stderr: true,
                },
                false,
            ),
        ] {
            let open = || {
                if tty_opens {
                    std::fs::File::open("/dev/null")
                } else {
                    no_tty()
                }
            };
            let err = prepare(
                &typed(&["A"]),
                t.path(),
                None,
                term,
                open,
                Values::Prompt(&mut ask),
            )
            .err()
            .expect("refused");
            assert_eq!(err.to_string(), NO_TERMINAL);
            assert!(NO_TERMINAL.contains("in your own terminal"));
            assert!(NO_TERMINAL.contains("set BW_SESSION first"));
        }
        assert!(!t.path().join("log").exists(), "bw never ran");
        // A BW_SESSION needs no terminal.
        let mut lines = std::io::Cursor::new(b"VALUE-FAKE\n".to_vec());
        let (a, e) = prepare(
            &typed(&["A"]),
            t.path(),
            Some(Secret::new("OWNER-SESSION-FAKE")),
            none,
            || panic!("opened the terminal"),
            Values::Lines(&mut lines),
        )
        .unwrap();
        assert!(matches!(a, Access::Session(_)));
        assert_eq!(e.len(), 1);
        // At a terminal, or with values piped in and the terminal there, it unlocks.
        let at = |stdin, stderr| Terminal { stdin, stderr };
        assert!(matches!(
            access(None, at(true, false), || panic!("stdin is the terminal")),
            Ok(Access::Unlock(_))
        ));
        assert!(matches!(
            access(None, at(false, true), || std::fs::File::open("/dev/null")),
            Ok(Access::Unlock(_))
        ));
    }

    #[test]
    fn it_locks_again_after_a_panic_and_ignores_ctrl_c_meanwhile() {
        let (t, owner) = stub();
        let sigint = || {
            // SAFETY: reads the current action only.
            unsafe {
                let mut cur: libc::sigaction = std::mem::zeroed();
                libc::sigaction(libc::SIGINT, std::ptr::null(), &mut cur);
                cur.sa_sigaction
            }
        };
        // Read under run's lock, as below: every change to it is undone before that is let go.
        let before = {
            let _held = super::super::run::RUNNING
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            sigint()
        };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_owner(
                owner.bw.clone(),
                owner.private_state.clone(),
                Access::Unlock(Stdio::null()),
                &mut Vec::new(),
                |_, _| -> Result<()> {
                    assert_eq!(sigint(), libc::SIG_IGN, "Ctrl-C ignored after the unlock");
                    panic!("a bug while adding")
                },
            )
        }));
        assert!(r.is_err());
        let log = std::fs::read_to_string(t.path().join("log")).unwrap();
        assert!(
            log.ends_with("argv: lock | session=UNLOCKED-SESSION-FAKE\n"),
            "{log}"
        );
        // Restored afterwards (under run's lock, so no other test is changing it meanwhile).
        let _held = super::super::run::RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(sigint(), before);
    }

    /// A writer that always fails.
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_locked_line_never_hides_the_result() {
        let (t, owner) = stub();
        let r = with_owner(
            owner.bw.clone(),
            owner.private_state.clone(),
            Access::Unlock(Stdio::null()),
            &mut Broken,
            |_, _| Ok(7),
        );
        assert_eq!(r.unwrap(), 7);
        let r = with_owner(
            owner.bw.clone(),
            owner.private_state.clone(),
            Access::Unlock(Stdio::null()),
            &mut Broken,
            |_, _| -> Result<()> { bail!("the real failure") },
        );
        assert_eq!(r.unwrap_err().to_string(), "the real failure");
        let log = std::fs::read_to_string(t.path().join("log")).unwrap();
        assert_eq!(log.matches("argv: lock").count(), 2, "{log}");
    }

    #[test]
    fn a_create_that_fails_partway_says_what_is_in_and_to_run_again() {
        let (t, owner) = stub();
        std::fs::write(t.path().join("create-fails-at-1"), "").unwrap();
        let mut lines = std::io::Cursor::new(b"VALUE-A-FAKE\nVALUE-B-FAKE\n".to_vec());
        let mut out = Vec::new();
        let err = add(
            &owner,
            &typed(&["A_TOKEN", "B_TOKEN"]),
            t.path(),
            Values::Lines(&mut lines),
            &mut out,
        )
        .unwrap_err();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("added A_TOKEN to Deploy"), "{out}");
        let msg = format!("{err:#}");
        assert!(
            msg.starts_with(
                "adding B_TOKEN (the keys listed above as added are in Deploy now; run this \
                 again to add the rest"
            ),
            "{msg}"
        );
        assert!(!msg.contains("VALUE-"), "{msg}");
        // Failing at the first one: nothing was added.
        let (t, owner) = stub();
        std::fs::write(t.path().join("create-fails-at-0"), "").unwrap();
        let mut lines = std::io::Cursor::new(b"VALUE-A-FAKE\n".to_vec());
        let err = add(
            &owner,
            &typed(&["A_TOKEN"]),
            t.path(),
            Values::Lines(&mut lines),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").starts_with("adding A_TOKEN (nothing was added)"),
            "{err:#}"
        );
    }

    #[test]
    fn a_locked_vault_says_unset_bw_session_only_for_a_given_session() {
        let (t, mut owner) = stub();
        std::fs::write(t.path().join("locked"), "").unwrap();
        let mut ask = |_: &str| Ok("VALUE-FAKE".to_owned());
        let e = entries(&typed(&["A"]), t.path(), Values::Prompt(&mut ask)).unwrap();
        let err = format!(
            "{:#}",
            put(&owner, "Deploy", &e, &mut Vec::new()).unwrap_err()
        );
        assert!(err.ends_with(UNLOCK_FIRST), "{err}");
        owner.given = false;
        let err = format!(
            "{:#}",
            put(&owner, "Deploy", &e, &mut Vec::new()).unwrap_err()
        );
        assert!(!err.contains("BW_SESSION"), "{err}");
        assert!(
            err.contains("locked again while adding; run this again"),
            "{err}"
        );
    }
}
