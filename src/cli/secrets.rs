//! `pooltime secrets`: set this machine up with the fleet account's Bitwarden login, list what it
//! can read (names only), and run a command with a collection's keys (see `docs/secrets.md`).

use std::ffi::OsStr;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand};

use crate::fleet::agent::doctor::{Check, Mark};
use crate::fleet::agent::guard_rules::served;
use crate::secrets::store::{creds_path, NEEDS_MACOS};
use crate::secrets::{bw, guard, BwSource, CredStore, Creds, FileStore, Secret, SecretSource};

/// Where the login is kept, as the docs and messages name it.
const CREDS_FILE: &str = "~/.pooltime/secrets/creds";

/// What every command but `setup` says when the login isn't there.
pub const NO_LOGIN: &str = "no Bitwarden login on this machine: run pooltime secrets setup";

/// What `setup` says with no terminal to ask on and no `--stdin`.
const NEEDS_INPUT: &str = "pooltime secrets setup asks for the login on a terminal; without one, \
     pass --stdin and give three lines: client_id, client_secret, master password";

/// What `setup` asks for, in order.
const ASKED: [&str; 3] = ["client_id", "client_secret", "master password"];

#[derive(Debug, Subcommand)]
pub enum SecretsCmd {
    /// Save the fleet account's Bitwarden login (its API key and master password) in
    /// ~/.pooltime/secrets/creds, then show the collections it can read. Optional on a fleet
    /// machine: its agent saves the fleet server's login there on its own.
    Setup {
        /// Read client_id, client_secret and the master password from stdin, one per line.
        #[arg(long)]
        stdin: bool,
        /// Then send it to the fleet server too, as `pooltime secrets share` does (asks first,
        /// on a terminal).
        #[arg(long)]
        share: bool,
    },
    /// Send this machine's Bitwarden login to the fleet server, over its agent's own
    /// connection, so the server hands it to every machine that takes it. Checks the login
    /// works, then asks on the terminal (no flag skips that); refused with POOLTIME_HOME set.
    /// The server must allow this machine first: pooltime server secret allow-adopt <this
    /// machine>.
    Share,
    /// The collections the fleet account can read, or the key names in one. Never values.
    List {
        /// A collection, e.g. Deploy.
        collection: Option<String>,
    },
    /// Run a command with a collection's keys in its environment, its output masked.
    Run(RunArgs),
    /// Add keys (typed in, or from env files) and small files (a key file, up to 2 KiB) to a
    /// collection with your own Bitwarden: BW_SESSION when set, else it unlocks Bitwarden itself
    /// (Touch ID or, at a terminal, your master password) and locks it again when done; with no
    /// terminal (over pooltime ssh, the value piped in) only Touch ID, through the Bitwarden
    /// desktop app, never a password. The session is never stored. What a move that found
    /// keys of the checkout's env files missing from Deploy asks you to run (--env), and what a session runs on your laptop
    /// through the tunnel once you said yes. Values reach bw only on its stdin; an item already
    /// there is left as it is. A value may be up to 7439 bytes long: up to 3695 it is a Login's
    /// password, above that a Secure Note marked as a key. Exits 1, after adding the rest, when
    /// one given is there with a different value or under an item that is not usable as a key.
    Add(AddArgs),
    /// Add the guard rules that keep Claude sessions away from the Bitwarden login to Claude Code
    /// profiles' settings.json (default: every profile the fleet agent serves). Exit 1 when one
    /// still lacks them; with --check, also when one allows `pooltime secrets run` without auto
    /// mode's check.
    Guard {
        /// A Claude Code profile folder, such as ~/.claude (repeatable).
        #[arg(long = "profile", value_name = "DIR")]
        profiles: Vec<String>,
        /// Only report whether each profile has the rules; change nothing.
        #[arg(long)]
        check: bool,
    },
}

/// `pooltime secrets run <collection> [--only NAME,…] -- <command…>`.
#[derive(Debug, Args)]
pub struct RunArgs {
    /// The collection, e.g. Deploy.
    pub collection: String,
    /// Give the command only these keys (comma-separated names).
    #[arg(long, value_delimiter = ',', value_name = "NAME,...")]
    pub only: Option<Vec<String>>,
    /// The command and its arguments, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub cmd: Vec<String>,
}

/// `pooltime secrets add <collection> [NAME…] [--env FILE:NAME,…]… [--file PATH]…`.
#[derive(Debug, Args)]
pub struct AddArgs {
    /// The collection, e.g. Deploy.
    pub collection: String,
    /// Keys to type in, e.g. LINODE_TOKEN: each value is asked for at a hidden prompt, or, when
    /// stdin is not a terminal, read from it, one line per name in order (pbpaste | pooltime
    /// secrets add Deploy LINODE_TOKEN).
    #[arg(value_name = "NAME")]
    pub names: Vec<String>,
    /// An env file and the keys of it to add (repeatable), e.g. '~/.infra.env:API_TOKEN,DB_URL'.
    /// The file may be a pipe: --env <(printf 'STORE=%s' "$(base64 < upload.jks | tr -d '\n')"):STORE.
    #[arg(long = "env", value_name = "FILE:NAME,...")]
    pub env: Vec<String>,
    /// A small file in your home folder to keep whole in the collection (repeatable), as the item
    /// file:~/<path>. Only kept there: pooltime restores it nowhere, and a move doesn't bring it.
    #[arg(long = "file", value_name = "PATH")]
    pub files: Vec<String>,
}

/// `add`: asks for the typed keys' values (on the terminal, not echoed, or one line each on
/// stdin when it is not a terminal), then adds with the owner's `bw`, unlocking it here when
/// `BW_SESSION` isn't set.
fn add_with(a: &AddArgs, home: &Path, private_state: &Path) -> Result<i32> {
    let bw_bin = bw::find_bw().ok_or_else(|| anyhow!(bw::INSTALL_HINT))?;
    add_using(bw_bin, a, home, private_state)
}

/// [`add_with`] with the `bw` at `bw_bin`.
fn add_using(bw_bin: PathBuf, a: &AddArgs, home: &Path, private_state: &Path) -> Result<i32> {
    use crate::secrets::add;
    use std::io::IsTerminal;
    let mut spec = add::Spec {
        typed: a.names.clone(),
        ..add::Spec::default()
    };
    for e in &a.env {
        let (file, names) = add::parse_env_arg(e)?;
        let path = add::expand(&file, home);
        spec.env.push((file, path, names));
    }
    for f in &a.files {
        spec.files.push((f.clone(), add::expand(f, home)));
    }
    let term = add::Terminal {
        stdin: std::io::stdin().is_terminal(),
        stderr: std::io::stderr().is_terminal(),
    };
    let session = std::env::var("BW_SESSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(Secret::new);
    let mut ask = |n: &str| rpassword::prompt_password(format!("{n}: "));
    let mut lines;
    let values = if term.stdin {
        add::Values::Prompt(&mut ask)
    } else {
        lines = std::io::stdin().lock();
        add::Values::Lines(&mut lines)
    };
    // bw asks for the master password on the terminal, even when the values came on stdin;
    // with none, it unlocks only with Touch ID. Every value is read here, before bw unlock
    // starts.
    let (access, entries) = add::prepare(
        &spec,
        home,
        session,
        term,
        || std::fs::File::open("/dev/tty"),
        values,
    )?;
    add::with_owner(
        bw_bin,
        private_state.to_path_buf(),
        access,
        &mut std::io::stdout().lock(),
        |owner, out| add::put(owner, &a.collection, &entries, out),
    )?;
    Ok(0)
}

/// Where the login comes from when the command needs it.
type MakeSource<'a> = &'a dyn Fn(Creds) -> Result<Box<dyn SecretSource>>;

/// Where `setup` reads the login from.
enum Input<'a> {
    /// Hidden prompts on the terminal.
    Terminal,
    /// Three lines (`--stdin`).
    Lines(&'a mut dyn BufRead),
    /// No terminal and no `--stdin`.
    Missing,
}

/// `pooltime secrets …`. Runs with no async runtime. `run` exits as env(1) does: 125 when
/// pooltime itself fails, 126 or 127 when the command can't start, else the command's code.
pub fn run(paths: &crate::config::Paths, cmd: SecretsCmd) -> Result<i32> {
    let is_run = matches!(cmd, SecretsCmd::Run(_));
    match dispatch(paths, cmd) {
        Err(e) if is_run => Ok(failed(&e, &mut std::io::stderr().lock())),
        r => r,
    }
}

/// Says `e` and gives `run`'s exit code for pooltime's own failure.
fn failed(e: &anyhow::Error, err: &mut dyn Write) -> i32 {
    let _ = writeln!(err, "error: {e:#}");
    crate::secrets::run::EXIT_FAILED
}

fn dispatch(paths: &crate::config::Paths, cmd: SecretsCmd) -> Result<i32> {
    if let SecretsCmd::Guard { profiles, check } = cmd {
        // Settings files only, on any machine: the fleet's tokens are on Linux ones too.
        return guard_cmd(paths, &profiles, check);
    }
    let home = crate::secrets::home::user_home()?;
    if let SecretsCmd::Add(a) = &cmd {
        // The owner's own bw, wherever it runs.
        return add_with(a, &home, &bw::state_dir(&home));
    }
    if !cfg!(target_os = "macos") {
        bail!(NEEDS_MACOS);
    }
    let store = FileStore::new(creds_path(&home));
    let dir = bw::state_dir(&home);
    // The login is read again under bw's lock: the fleet agent may replace it meanwhile.
    let make = |c: Creds| -> Result<Box<dyn SecretSource>> {
        Ok(Box::new(
            BwSource::new(dir.clone(), c)?.reload_from(store.path().to_path_buf()),
        ))
    };
    // share's: the login it was given, which is the one it sends.
    let given = |c: Creds| -> Result<Box<dyn SecretSource>> {
        Ok(Box::new(BwSource::new(dir.clone(), c)?))
    };
    match cmd {
        SecretsCmd::Setup { stdin, share } => {
            use std::io::IsTerminal;
            let mut out = std::io::stdout().lock();
            if stdin {
                let mut lines = std::io::stdin().lock();
                setup(Input::Lines(&mut lines), &store, &make, &dir, &mut out)?;
            } else if std::io::stdin().is_terminal() {
                setup(Input::Terminal, &store, &make, &dir, &mut out)?;
            } else {
                setup(Input::Missing, &store, &make, &dir, &mut out)?;
            }
            let fleet_dir = paths.fleet_dir();
            let agent = crate::fleet::agent::config::AgentConfig::load(&fleet_dir).ok();
            if share {
                share_here(paths, &home, &store, &given, &mut out)?;
            } else if agent
                .as_ref()
                .is_some_and(|c| c.takes_secrets_login(std::env::consts::OS, &fleet_dir))
            {
                writeln!(out, "{TAKES_FLEET_LOGIN}")?;
            }
            if let Some(hint) = guard_hint(&served_profiles(paths)) {
                writeln!(out, "{hint}")?;
            }
            Ok(0)
        }
        SecretsCmd::Share => {
            share_here(paths, &home, &store, &given, &mut std::io::stdout().lock())?;
            Ok(0)
        }
        SecretsCmd::Guard { .. } => unreachable!("handled above"),
        SecretsCmd::List { collection } => {
            let source = source(&store, &make)?;
            list(
                &*source,
                collection.as_deref(),
                &mut std::io::stdout().lock(),
                &mut std::io::stderr().lock(),
            )?;
            Ok(0)
        }
        SecretsCmd::Run(a) => run_with(&a, &store, &make),
        SecretsCmd::Add(_) => unreachable!("handled above"),
    }
}

/// `guard`: the profiles named, else the ones this machine's fleet agent serves.
fn guard_cmd(paths: &crate::config::Paths, profiles: &[String], check: bool) -> Result<i32> {
    let mut shown = Vec::new();
    let dirs = if profiles.is_empty() {
        let dir = paths.fleet_dir();
        let all = crate::fleet::agent::config::AgentConfig::load(&dir)
            .map(|cfg| served(&cfg, &dir))
            .unwrap_or_default();
        let (dirs, rest) = split_served(all);
        shown = rest;
        if dirs.is_empty() {
            bail!(
                "no fleet agent on this machine to say which profiles it serves: pass \
                 --profile DIR"
            );
        }
        dirs
    } else {
        profiles
            .iter()
            .map(|p| crate::fleet::agent::config::expand_home(p))
            .collect()
    };
    let machines = crate::cli::ssh::known_machines(paths);
    let locals = crate::cli::ssh::known_locals(paths);
    let fleet = guard::Fleet {
        machines: &machines,
        locals: locals.as_deref(),
    };
    let mut out = std::io::stdout().lock();
    for d in &shown {
        writeln!(out, "{}", skipped_line(d))?;
    }
    Ok(guard(&dirs, check, &fleet, &mut out))
}

/// What `setup` ends with on a machine that takes the fleet server's login.
const TAKES_FLEET_LOGIN: &str = "This machine takes the fleet server's Bitwarden login: once the \
     server has one, its agent puts that one here instead. To make this login the fleet's, run \
     pooltime secrets share; to keep it on this machine only, set fleet_login = false under \
     [secrets] in ~/.pooltime/fleet/agent.toml.";

/// Where `share` reads agent.toml: `~/.pooltime/fleet`, beside the login it sends
/// (`~/.pooltime/secrets/creds`), and nowhere else. Refused with `POOLTIME_HOME` set
/// (`pooltime_home`) or a fleet dir elsewhere (`fleet_dir`, as this run resolved it): a planted
/// agent.toml there could name another server to send the login to.
fn share_fleet_dir(
    home: &Path,
    pooltime_home: Option<&OsStr>,
    fleet_dir: &Path,
) -> Result<PathBuf> {
    if pooltime_home.is_some_and(|v| !v.is_empty()) {
        bail!(
            "pooltime secrets share sends the login only to the fleet server in \
             ~/.pooltime/fleet/agent.toml: run it without POOLTIME_HOME"
        );
    }
    crate::secrets::home::fleet_dir_of(home, fleet_dir)
}

/// Sends a login, answering whether the server's changed ([`crate::fleet::agent::secrets_login::share`]).
type SendLogin<'a> = &'a dyn Fn(&crate::fleet::agent::config::AgentConfig, &Creds) -> Result<bool>;

/// `share` (and `setup --share`): checks the login saved here works, asks on the terminal
/// (`answer`; `None`: there is none, refused) whether to send it to the server agent.toml names,
/// and only on `y` sends it. Never shows a value. The login is read once: `make` must check the
/// one it is given (not read the file again, as `run`'s does), so what is sent is exactly what
/// was checked, even if the agent replaces the file meanwhile.
fn share_login(
    agent: Option<&crate::fleet::agent::config::AgentConfig>,
    store: &dyn CredStore,
    make: MakeSource,
    answer: Option<&mut dyn BufRead>,
    out: &mut dyn Write,
    send: SendLogin,
) -> Result<()> {
    let cfg = agent.ok_or_else(|| {
        anyhow!("this machine hasn't joined a fleet (no agent.toml): pooltime agent join first")
    })?;
    let Some(answer) = answer else {
        bail!(
            "pooltime secrets share asks before it sends the login: run it on a terminal (no flag \
             skips the question)"
        );
    };
    let creds = store.load()?.ok_or_else(|| anyhow!(NO_LOGIN))?;
    // A login that doesn't work is never handed to every machine.
    let names = make(creds.clone())
        .and_then(|s| s.collections())
        .map_err(|e| anyhow!("{e:#}\nThis login doesn't work here, so it wasn't sent."))?;
    if names.is_empty() {
        bail!("the fleet account sees no collections with this login, so it wasn't sent");
    }
    write!(
        out,
        "Send this machine's Bitwarden login to the fleet server at {}? Every machine that takes \
         it will use it. [y/N] ",
        cfg.server
    )?;
    out.flush()?;
    let mut line = String::new();
    answer.read_line(&mut line)?;
    if !matches!(line.trim(), "y" | "Y") {
        bail!("not sent");
    }
    if send(cfg, &creds)? {
        writeln!(
            out,
            "Sent the Bitwarden login to the fleet server: every machine that takes it saves it \
             within a minute."
        )?;
    } else {
        writeln!(out, "The fleet server already has this Bitwarden login.")?;
    }
    Ok(())
}

/// [`share_login`] from the command line: agent.toml from the login's own root, the question
/// on this terminal (stdin and stdout both), the login sent over the agent's connection.
fn share_here(
    paths: &crate::config::Paths,
    home: &Path,
    store: &FileStore,
    make: MakeSource,
    out: &mut dyn Write,
) -> Result<()> {
    use std::io::IsTerminal;
    let fleet_dir = share_fleet_dir(
        home,
        std::env::var_os("POOLTIME_HOME").as_deref(),
        &paths.fleet_dir(),
    )?;
    let agent = crate::fleet::agent::config::AgentConfig::load(&fleet_dir).ok();
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let mut stdin = std::io::stdin().lock();
    let answer: Option<&mut dyn BufRead> = if terminal { Some(&mut stdin) } else { None };
    let send = |cfg: &crate::fleet::agent::config::AgentConfig, c: &Creds| -> Result<bool> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(crate::fleet::agent::secrets_login::share(cfg, c))
    };
    share_login(agent.as_ref(), store, make, answer, out, &send)
}

/// `run`: reads the collection's keys, then runs the command with them. An error is pooltime's
/// own failure; the command's exit code (or 126/127) is `Ok`.
fn run_with(a: &RunArgs, store: &dyn CredStore, make: MakeSource) -> Result<i32> {
    let source = source(store, make)?;
    let (keys, skipped) = source.keys(&a.collection)?;
    // Not held while the command runs: its output goes to stderr too.
    say_skipped(&skipped, &mut std::io::stderr().lock());
    crate::secrets::run::run(keys, a.only.as_deref(), &a.cmd)
}

/// The source for the stored login.
fn source(store: &dyn CredStore, make: MakeSource) -> Result<Box<dyn SecretSource>> {
    let creds = store.load()?.ok_or_else(|| anyhow!(NO_LOGIN))?;
    make(creds)
}

/// `setup`: reads the login, saves it, empties `bw`'s state folder `bw_state` (so `bw` logs in
/// afresh with it, not with what it kept of an older login), then shows what it can read. When
/// that fails the login stays saved, and the error says so.
fn setup(
    input: Input,
    store: &dyn CredStore,
    make: MakeSource,
    bw_state: &Path,
    out: &mut dyn Write,
) -> Result<()> {
    let creds = match input {
        Input::Terminal => {
            writeln!(
                out,
                "The fleet account's Bitwarden API key and master password (nothing is shown as \
                 you type):"
            )?;
            out.flush()?;
            prompt()?
        }
        Input::Lines(r) => read_lines(r)?,
        Input::Missing => bail!(NEEDS_INPUT),
    };
    // Under bw's lock, as the fleet agent saves its login: neither changes the file (or the
    // marker saying the fleet server's login is there) under the other or a running command.
    let lock = bw::lock_state(bw_state)?;
    store.save(&creds)?;
    writeln!(out, "Saved the Bitwarden login in {CREDS_FILE}.")?;
    let stays_saved = |e: anyhow::Error| {
        anyhow!(
            "{e:#}\nThe login stays saved in {CREDS_FILE}: once Bitwarden is fixed, check with \
             `pooltime secrets list`, or run `pooltime secrets setup` again to change it."
        )
    };
    bw::clear_state(bw_state, &lock).map_err(stays_saved)?;
    drop(lock);
    let names = make(creds)
        .and_then(|s| s.collections())
        .map_err(stays_saved)?;
    if names.is_empty() {
        writeln!(
            out,
            "The fleet account sees no collections: give it read access to one (docs/secrets.md)."
        )?;
    } else {
        writeln!(out, "The fleet account sees these collections:")?;
        for n in names {
            writeln!(out, "  {n}")?;
        }
    }
    Ok(())
}

/// Asks for each value on the terminal, not echoed.
pub(crate) fn prompt() -> Result<Creds> {
    let mut got = Vec::with_capacity(ASKED.len());
    for what in ASKED {
        let v = Secret::new(
            rpassword::prompt_password(format!("{what}: "))
                .with_context(|| format!("read the {what}"))?,
        );
        if v.expose().is_empty() {
            bail!("no {what} given");
        }
        got.push(v);
    }
    creds_of(got)
}

/// Three lines, each with only its line ending taken off; none may be empty.
pub(crate) fn read_lines(r: &mut dyn BufRead) -> Result<Creds> {
    let mut got = Vec::with_capacity(ASKED.len());
    for what in ASKED {
        let mut buf = String::new();
        let n = r
            .read_line(&mut buf)
            .with_context(|| format!("read the {what} from stdin"))?;
        let line = Secret::new(buf);
        if n == 0 {
            bail!(
                "--stdin needs three lines (client_id, client_secret, master password): no {what} \
                 line"
            );
        }
        let v = line.expose();
        let v = v.strip_suffix('\n').unwrap_or(v);
        let v = v.strip_suffix('\r').unwrap_or(v);
        if v.is_empty() {
            bail!("the {what} line on stdin is empty");
        }
        got.push(Secret::new(v));
    }
    creds_of(got)
}

/// The values in [`ASKED`] order.
fn creds_of(got: Vec<Secret>) -> Result<Creds> {
    let [client_id, client_secret, password]: [Secret; 3] = got
        .try_into()
        .map_err(|_| anyhow!("expected three values"))?;
    Ok(Creds {
        client_id,
        client_secret,
        password,
    })
}

/// `list`: collection names, or the key names in `collection`, one per line.
fn list(
    source: &dyn SecretSource,
    collection: Option<&str>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<()> {
    match collection {
        None => {
            for n in source.collections()? {
                writeln!(out, "{n}")?;
            }
        }
        Some(c) => {
            let (keys, skipped) = source.keys(c)?;
            for n in keys.names() {
                writeln!(out, "{n}")?;
            }
            say_skipped(&skipped, err);
        }
    }
    Ok(())
}

/// Names the items and fields skipped, and why ([`SecretSource::keys`]).
fn say_skipped(skipped: &[String], err: &mut dyn Write) {
    for n in skipped {
        let why = if crate::secrets::valid_name(n) {
            "its note has a line break inside the text, and a key's note is one line: fix it in \
             Bitwarden"
        } else {
            "not a valid environment variable name ([A-Za-z_][A-Za-z0-9_]*)"
        };
        let _ = writeln!(err, "pooltime: skipped {n:?}: {why}");
    }
}

/// `pooltime agent doctor`'s lines for deploy keys (none off macOS); `takes`: this machine
/// takes the fleet server's Bitwarden login. Blocking: `bw` runs.
pub fn doctor_checks(takes: bool) -> Vec<Check> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    doctor_checks_in(crate::config::home_dir(), takes)
}

/// The doctor's line when [`doctor_checks`] itself failed (a panic on its thread).
pub fn doctor_crashed(e: &dyn std::fmt::Display) -> Check {
    Check {
        mark: Mark::Warn,
        text: format!("deploy keys: the check failed ({e})"),
    }
}

fn doctor_checks_in(home: Option<PathBuf>, takes: bool) -> Vec<Check> {
    let Some(home) = home else {
        return vec![Check {
            mark: Mark::Info,
            text: "deploy keys: not checked (HOME is not set)".into(),
        }];
    };
    let store = FileStore::new(creds_path(&home));
    let origin = Origin {
        takes,
        from_server: store.from_server(),
    };
    checks(bw::find_bw(), &bw::state_dir(&home), &store, origin)
}

/// Where the login comes from, for the doctor's lines.
#[derive(Debug, Clone, Copy, Default)]
struct Origin {
    /// This machine takes the fleet server's login.
    takes: bool,
    /// The login here was saved from the fleet server.
    from_server: bool,
}

impl Origin {
    /// The words after "Bitwarden login saved: yes".
    fn saved(self) -> &'static str {
        match self {
            Origin {
                from_server: true, ..
            } => " (from the fleet server)",
            Origin { takes: true, .. } => {
                " (typed here; the fleet server's replaces it once the server has one)"
            }
            Origin { takes: false, .. } => {
                " (typed here; this machine doesn't take the fleet server's: a light machine, one \
                 set up with --no-secrets, or [secrets] fleet_login = false)"
            }
        }
    }
}

/// How long the doctor waits for another `pooltime secrets` command to finish with Bitwarden.
const DOCTOR_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The doctor's lines: `bw` and its version, whether the login is stored, and whether it unlocks
/// and which collections it sees. Never a value or the account.
fn checks(bw: Option<PathBuf>, dir: &Path, store: &dyn CredStore, origin: Origin) -> Vec<Check> {
    let line = |mark, text: String| Check {
        mark,
        text: format!("deploy keys: {text}"),
    };
    let creds = store.load();
    let set_up = matches!(creds, Ok(Some(_)));
    // A folder problem is that, not a broken `bw`; with it, `bw` isn't run at all.
    let folder = bw.as_ref().map(|_| bw::private_state(dir));
    let mut out = vec![match (&bw, &folder) {
        (Some(_), Some(Err(e))) => line(
            if set_up { Mark::Fail } else { Mark::Info },
            format!("bw's folder isn't usable ({e:#})"),
        ),
        (Some(p), _) => match bw::version(p, dir) {
            Ok(v) => line(Mark::Ok, format!("bw {v} installed")),
            Err(e) => line(Mark::Warn, format!("bw found but not working ({e:#})")),
        },
        (None, _) if set_up => line(Mark::Fail, bw::INSTALL_HINT.to_owned()),
        // The fleet server's login comes on its own; bw is all that is missing then.
        (None, _) if origin.takes => line(Mark::Warn, bw::INSTALL_HINT.to_owned()),
        (None, _) => line(Mark::Info, bw::INSTALL_HINT.to_owned()),
    }];
    let creds = match creds {
        Ok(Some(c)) => {
            out.push(line(
                Mark::Ok,
                format!("Bitwarden login saved: yes{}", origin.saved()),
            ));
            c
        }
        Ok(None) if origin.takes => {
            out.push(line(
                Mark::Info,
                "no Bitwarden login saved yet: the fleet agent saves the fleet server's within a \
                 minute of the server having one (pooltime server secrets-login set there), or \
                 pooltime secrets setup; see docs/secrets.md"
                    .into(),
            ));
            return out;
        }
        Ok(None) => {
            out.push(line(
                Mark::Info,
                "not set up (no Bitwarden login saved): pooltime secrets setup, see \
                 docs/secrets.md"
                    .into(),
            ));
            return out;
        }
        Err(e) => {
            out.push(line(
                Mark::Warn,
                format!("couldn't read the saved Bitwarden login ({e:#})"),
            ));
            return out;
        }
    };
    let (Some(bw), Some(Ok(()))) = (bw, folder) else {
        return out;
    };
    let source =
        BwSource::with_program(bw, dir.to_path_buf(), creds).with_lock_wait(DOCTOR_LOCK_WAIT);
    out.push(match source.collections() {
        // A deploy in progress: nothing is wrong, and the doctor doesn't wait for it.
        Err(e) if e.downcast_ref::<bw::Busy>().is_some() => line(
            Mark::Info,
            "Bitwarden in use by another pooltime secrets command; skipped".into(),
        ),
        Ok(names) if names.is_empty() => line(
            Mark::Warn,
            "unlock OK, but the fleet account sees no collections".into(),
        ),
        Ok(names) => line(
            Mark::Ok,
            format!("unlock OK, collections: {}", names.join(", ")),
        ),
        Err(e) => line(Mark::Fail, format!("{e:#}")),
    });
    out
}

/// The profiles the fleet agent serves here that the guard rules are for; none without an agent.
pub fn served_profiles(paths: &crate::config::Paths) -> Vec<PathBuf> {
    served_profiles_in(&paths.fleet_dir())
}

fn served_profiles_in(fleet_dir: &Path) -> Vec<PathBuf> {
    crate::fleet::agent::config::AgentConfig::load(fleet_dir)
        .map(|cfg| split_served(served(&cfg, fleet_dir)).0)
        .unwrap_or_default()
}

/// The served profiles the guard rules are for, and those only shown
/// ([`crate::fleet::agent::guard_rules::kept`]).
pub fn split_served(all: Vec<(PathBuf, bool)>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (ours, shown): (Vec<_>, Vec<_>) = all.into_iter().partition(|(_, kept)| *kept);
    let dirs = |v: Vec<(PathBuf, bool)>| v.into_iter().map(|(d, _)| d).collect();
    (dirs(ours), dirs(shown))
}

/// What `guard` and `ssh setup` say of a served profile they leave alone.
pub fn skipped_line(dir: &Path) -> String {
    format!(
        "{}: left alone (the agent shows it, but it doesn't use the pool; to add the guard rules \
         anyway: {})",
        settings_of(dir).display(),
        guard_command(dir)
    )
}

fn settings_of(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

/// Whether the profile at `dir` needs the guard rules: its settings read, and lack some.
fn lacks_guard(dir: &Path) -> bool {
    guard::read(&settings_of(dir))
        .is_ok_and(|top| !guard::status(&top.unwrap_or_default()).present())
}

/// The line `setup` ends with when a served profile lacks the guard rules.
fn guard_hint(dirs: &[PathBuf]) -> Option<String> {
    dirs.iter().any(|d| lacks_guard(d)).then(|| {
        "Claude sessions here are not kept away from this login yet: run `pooltime secrets \
         guard` (docs/secrets.md, \"Guard rules\")."
            .to_owned()
    })
}

/// `guard`: adds the rules to each profile in `dirs` (with `check`, only reports). Exit 1 when a
/// profile lacks them after, or its settings can't be read or written; with `check`, also when an
/// allow rule lets `pooltime secrets run` skip the classifier (without, that is reported only:
/// the rules can't fix it).
fn guard(dirs: &[PathBuf], check: bool, fleet: &guard::Fleet, out: &mut dyn Write) -> i32 {
    let mut code = 0;
    for dir in dirs {
        let settings = settings_of(dir);
        if !check {
            match guard::install_fleet(&settings, fleet) {
                Ok(done) => {
                    let _ = writeln!(out, "{}", installed_line(&settings, done));
                }
                Err(e) => {
                    code = 1;
                    let _ = writeln!(out, "✗ deploy keys: guard rules not added: {e:#}");
                    continue;
                }
            }
        }
        for (i, c) in guard_lines(dir).into_iter().enumerate() {
            // The first line is the rules' status; the rest are allow-rule warnings.
            if c.mark != Mark::Ok && (check || i == 0) {
                code = 1;
            }
            let _ = writeln!(out, "{c}");
        }
    }
    code
}

/// What [`guard::install`] did to `settings`, in words.
fn installed_line(settings: &Path, done: guard::Installed) -> String {
    match done {
        guard::Installed {
            changed: true,
            backed_up: true,
        } => format!(
            "{}: guard rules added (the file as it was is kept in {})",
            settings.display(),
            guard::backup_path(settings).display()
        ),
        guard::Installed { changed: true, .. } => {
            format!("{}: guard rules added", settings.display())
        }
        guard::Installed { changed: false, .. } => {
            format!("{}: guard rules already present", settings.display())
        }
    }
}

/// One profile's lines: the rules present, missing or partly, then each allow rule that lets
/// `pooltime secrets run` skip the classifier.
fn guard_lines(dir: &Path) -> Vec<Check> {
    let settings = settings_of(dir);
    let line = |mark, text: String| Check {
        mark,
        text: format!("deploy keys: {text}"),
    };
    let top = match guard::read(&settings) {
        Ok(top) => top.unwrap_or_default(),
        Err(e) => return vec![line(Mark::Warn, format!("guard rules not checked: {e:#}"))],
    };
    let st = guard::status(&top);
    let mut out = vec![if st.present() {
        line(
            Mark::Ok,
            format!("guard rules in {}: present", settings.display()),
        )
    } else {
        line(
            Mark::Warn,
            format!(
                "guard rules in {}: {} (add them: pooltime secrets guard, or pooltime agent \
                 doctor --fix)",
                settings.display(),
                st.word()
            ),
        )
    }];
    for (rule, what) in guard::risky_allows(&top) {
        out.push(line(
            Mark::Warn,
            format!(
                "{}: permissions.allow has {rule:?}, which lets {what} skip auto mode's check; \
                 remove it",
                settings.display()
            ),
        ));
    }
    out
}

/// `pooltime agent doctor`'s guard rule lines, one set per served profile in `dirs`; none when
/// this machine has nothing they guard. Reads files only (no `bw`, no lock).
pub fn guard_checks(home: Option<&Path>, dirs: &[PathBuf]) -> Vec<Check> {
    guard_checks_in(home, dirs, cfg!(target_os = "macos"))
}

fn guard_checks_in(home: Option<&Path>, dirs: &[PathBuf], mac: bool) -> Vec<Check> {
    if !home.is_some_and(|h| guarded(h, mac)) {
        return Vec::new();
    }
    dirs.iter().flat_map(|d| guard_lines(d)).collect()
}

/// A Bitwarden login is saved here (the file exists; whether it reads is the other checks').
fn set_up(home: &Path) -> bool {
    creds_path(home).symlink_metadata().is_ok()
}

/// Whether the rules guard something here: a Bitwarden login (macOS, where `pooltime secrets`
/// runs), or, on any machine, a fleet agent's or view's token, which opens the fleet server's
/// API, the Bitwarden login included.
fn guarded(home: &Path, mac: bool) -> bool {
    let fleet = home.join(".pooltime").join("fleet");
    (mac && set_up(home))
        || ["agent.toml", "view.toml"]
            .iter()
            .any(|f| fleet.join(f).symlink_metadata().is_ok())
}

/// `pooltime agent doctor --fix`: the served profiles to offer the guard rules to (something
/// here is guarded, and the profile's settings read but lack some of them).
pub fn guard_offers(home: Option<&Path>, dirs: &[PathBuf]) -> Vec<PathBuf> {
    guard_offers_in(home, dirs, cfg!(target_os = "macos"))
}

fn guard_offers_in(home: Option<&Path>, dirs: &[PathBuf], mac: bool) -> Vec<PathBuf> {
    if !home.is_some_and(|h| guarded(h, mac)) {
        return Vec::new();
    }
    dirs.iter().filter(|d| lacks_guard(d)).cloned().collect()
}

/// What `--fix` asks before adding the rules to the profile at `dir`.
pub fn guard_question(dir: &Path) -> String {
    format!(
        "Add pooltime's guard rules to {}? They deny reading or changing ~/.pooltime/secrets and \
         the fleet's tokens (~/.pooltime/fleet/agent.toml, view.toml), and add auto mode rules \
         for pooltime secrets and pooltime ssh.",
        settings_of(dir).display()
    )
}

/// `--fix` with no terminal to ask on: the command that adds the rules to `dir`.
pub fn guard_command(dir: &Path) -> String {
    format!("pooltime secrets guard --profile {}", dir.display())
}

/// `pooltime agent doctor`'s shell lines: with shells on (`[shell] enabled`), a warning for
/// each served profile in `dirs` that lacks the SSH classifier rules, with the command that adds
/// them. Doctor never adds them itself. Reads files only.
pub fn shell_guard_checks(
    cfg: &crate::fleet::agent::config::AgentConfig,
    dirs: &[PathBuf],
) -> Vec<Check> {
    if !cfg.shell.enabled {
        return Vec::new();
    }
    dirs.iter()
        .filter_map(|dir| {
            let settings = settings_of(dir);
            let top = guard::read(&settings).ok()?.unwrap_or_default();
            (!guard::ssh_present(&top)).then(|| Check {
                mark: Mark::Warn,
                text: format!(
                    "shells: [shell] is on (any fleet machine can open a shell here, and sessions \
                     here can open shells elsewhere), but {} lacks the SSH classifier rules: run \
                     pooltime ssh setup (or pooltime secrets guard --profile {})",
                    settings.display(),
                    dir.display()
                ),
            })
        })
        .collect()
}

/// Adds the guard rules to the profile at `dir`, naming what `fleet` says (its machines, its
/// laptop): the line saying what happened.
pub fn guard_install(dir: &Path, fleet: &guard::Fleet) -> String {
    let settings = settings_of(dir);
    match guard::install_fleet(&settings, fleet) {
        Ok(done) => format!("✓ {}", installed_line(&settings, done)),
        Err(e) => format!("✗ guard rules not added: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Command};
    use crate::secrets::bw::tests::Stub;
    use crate::secrets::store::MemStore;
    use clap::Parser;
    use std::os::unix::fs::PermissionsExt;

    fn creds() -> Creds {
        Creds {
            client_id: Secret::new("user.ID-FAKE"),
            client_secret: Secret::new("SECRET-FAKE"),
            password: Secret::new("PW-FAKE"),
        }
    }

    fn maker(s: &Stub) -> impl Fn(Creds) -> Result<Box<dyn SecretSource>> + '_ {
        |c| Ok(Box::new(BwSource::with_program(s.bw(), s.state(), c)))
    }

    fn text(b: &[u8]) -> String {
        String::from_utf8(b.to_vec()).unwrap()
    }

    #[test]
    fn setup_without_a_terminal_needs_stdin_flag() {
        let s = Stub::new();
        let store = MemStore::default();
        let mut out = Vec::new();
        let e = setup(Input::Missing, &store, &maker(&s), &s.state(), &mut out).unwrap_err();
        assert!(e.to_string().contains("--stdin"), "{e}");
        assert_eq!(*store.0.borrow(), None);
        assert!(s.steps().is_empty(), "bw never ran");
    }

    #[test]
    fn setup_stdin_saves_creds_and_lists_collections() {
        let s = Stub::new();
        let store = MemStore::default();
        let mut out = Vec::new();
        let mut lines: &[u8] = b"user.ID-FAKE\nSECRET-FAKE\nPW FAKE with spaces \n";
        setup(
            Input::Lines(&mut lines),
            &store,
            &maker(&s),
            &s.state(),
            &mut out,
        )
        .unwrap();
        let mut want = creds();
        want.password = Secret::new("PW FAKE with spaces ");
        assert_eq!(*store.0.borrow(), Some(want));
        let out = text(&out);
        assert!(out.contains("  Deploy\n  Other\n"), "{out}");
        assert!(!out.contains("FAKE"), "{out}");
        assert_eq!(s.steps().last().unwrap(), "argv: lock");
    }

    #[test]
    fn setup_again_logs_bw_in_afresh() {
        let s = Stub::new();
        let store = MemStore::default();
        let logins = || {
            s.steps()
                .iter()
                .filter(|l| l.starts_with("argv: login --apikey"))
                .count()
        };
        let mut lines: &[u8] = b"user.ID-FAKE\nSECRET-FAKE\nPW-FAKE\n";
        setup(
            Input::Lines(&mut lines),
            &store,
            &maker(&s),
            &s.state(),
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(logins(), 1);
        // Without setup, bw keeps its login: no new one.
        source(&store, &maker(&s)).unwrap().collections().unwrap();
        assert_eq!(logins(), 1);
        // A changed login (a rotated key, a new password or another account) logs in again.
        let mut lines: &[u8] = b"user.ID2-FAKE\nSECRET2-FAKE\nPW2-FAKE\n";
        setup(
            Input::Lines(&mut lines),
            &store,
            &maker(&s),
            &s.state(),
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(logins(), 2);
        let last_login = s
            .steps()
            .iter()
            .rposition(|l| l.starts_with("argv: login --apikey"))
            .unwrap();
        assert!(
            s.steps()[last_login - 1] == "argv: status",
            "{:?}",
            s.steps()
        );
        assert!(crate::fsutil::is_private_dir(&s.state()));
    }

    #[test]
    fn setup_stdin_refuses_empty_or_missing_lines() {
        let s = Stub::new();
        let store = MemStore::default();
        for input in [
            &b"user.ID-FAKE\n\nPW-FAKE\n"[..],
            b"user.ID-FAKE\nSECRET-FAKE\n",
        ] {
            let mut lines = input;
            let e = setup(
                Input::Lines(&mut lines),
                &store,
                &maker(&s),
                &s.state(),
                &mut Vec::new(),
            )
            .unwrap_err()
            .to_string();
            assert!(!e.contains("FAKE"), "{e}");
            assert!(
                e.contains("client_secret") || e.contains("master password"),
                "{e}"
            );
        }
        assert_eq!(*store.0.borrow(), None);
        assert!(s.steps().is_empty());
    }

    #[test]
    fn setup_keeps_the_login_when_bitwarden_fails() {
        let s = Stub::new();
        s.put("fail-unlock", "Invalid master password.");
        let store = MemStore::default();
        let mut lines: &[u8] = b"user.ID-FAKE\nSECRET-FAKE\nPW-FAKE\n";
        let e = setup(
            Input::Lines(&mut lines),
            &store,
            &maker(&s),
            &s.state(),
            &mut Vec::new(),
        )
        .unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("unlock") && e.contains("stays saved"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
        assert_eq!(*store.0.borrow(), Some(creds()));
    }

    #[test]
    fn setup_keeps_the_login_when_bw_state_cant_be_cleared() {
        let s = Stub::new();
        // A folder in bw's state that can't be emptied.
        let stuck = s.state().join("stuck");
        std::fs::create_dir_all(&stuck).unwrap();
        std::fs::write(stuck.join("f"), "x").unwrap();
        std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o500)).unwrap();
        let store = MemStore::default();
        let mut lines: &[u8] = b"user.ID-FAKE\nSECRET-FAKE\nPW-FAKE\n";
        let e = setup(
            Input::Lines(&mut lines),
            &store,
            &maker(&s),
            &s.state(),
            &mut Vec::new(),
        )
        .unwrap_err();
        std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o700)).unwrap();
        let e = format!("{e:#}");
        assert!(e.contains("clear") && e.contains("stays saved"), "{e}");
        assert!(e.contains("pooltime secrets setup"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
        assert_eq!(*store.0.borrow(), Some(creds()));
    }

    #[test]
    fn doctor_names_a_folder_problem_as_such() {
        let s = Stub::new();
        let store = MemStore::default();
        *store.0.borrow_mut() = Some(creds());
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(s.state().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), s.state()).unwrap();
        let c = checks(Some(s.bw()), &s.state(), &store, Origin::default());
        let text = shown(&c);
        assert!(!text.contains("not working"), "{text}");
        assert!(
            text.contains(&s.state().display().to_string()) && text.contains("symlink"),
            "{text}"
        );
        assert!(c.iter().any(|c| c.mark == Mark::Fail), "{text}");
        assert!(s.steps().is_empty(), "bw never ran: {:?}", s.steps());
    }

    fn run_args(collection: &str, only: Option<&[&str]>, cmd: &[&str]) -> RunArgs {
        RunArgs {
            collection: collection.into(),
            only: only.map(|o| o.iter().map(|s| s.to_string()).collect()),
            cmd: cmd.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// `run`'s exit code, as `pooltime secrets run` exits.
    fn exit_code(a: &RunArgs, store: &dyn CredStore, s: &Stub) -> i32 {
        run_with(a, store, &maker(s)).unwrap_or_else(|e| failed(&e, &mut Vec::new()))
    }

    #[test]
    fn run_exits_like_env() {
        let s = Stub::new();
        s.put(
            "items.json",
            r#"[{"name":"A_KEY","type":1,"login":{"password":"aaaa-FAKE"}}]"#,
        );
        let store = MemStore::default();
        let ok = run_args("Deploy", None, &["/bin/sh", "-c", "exit 3"]);
        // pooltime's own failures: 125.
        assert_eq!(exit_code(&ok, &store, &s), 125, "no setup");
        *store.0.borrow_mut() = Some(creds());
        let unknown = run_args("Prod", None, &["/bin/sh", "-c", "exit 0"]);
        assert_eq!(exit_code(&unknown, &store, &s), 125, "unknown collection");
        let only = run_args("Deploy", Some(&["NOPE"]), &["/bin/sh", "-c", "exit 0"]);
        assert_eq!(exit_code(&only, &store, &s), 125, "unknown key");
        // The command's own outcome.
        assert_eq!(exit_code(&ok, &store, &s), 3);
        let killed = run_args("Deploy", None, &["/bin/sh", "-c", "kill -TERM $$"]);
        assert_eq!(exit_code(&killed, &store, &s), 128 + 15);
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing").display().to_string();
        assert_eq!(
            exit_code(&run_args("Deploy", None, &[&missing]), &store, &s),
            127
        );
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "#!/bin/sh\n").unwrap();
        let plain = plain.display().to_string();
        assert_eq!(
            exit_code(&run_args("Deploy", None, &[&plain]), &store, &s),
            126
        );
        s.put("fail-unlock", "Invalid master password.");
        assert_eq!(exit_code(&ok, &store, &s), 125, "bw error");
    }

    #[test]
    fn doctor_without_home_says_so() {
        let c = doctor_checks_in(None, false);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].mark, Mark::Info);
        assert!(c[0].text.contains("HOME is not set"), "{}", c[0].text);
    }

    #[test]
    fn list_shows_names_only() {
        let s = Stub::new();
        s.put(
            "items.json",
            r#"[{"name":"PLAY_STORE_KEY","type":1,"login":{"password":"play-FAKE"}},
                {"name":"Fly","type":2,"fields":[{"name":"FLY_API_TOKEN","value":"fly-FAKE","type":1},
                                                 {"name":"my-key","value":"v-FAKE","type":0}]}]"#,
        );
        let source = BwSource::with_program(s.bw(), s.state(), creds());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        list(&source, Some("Deploy"), &mut out, &mut err).unwrap();
        assert_eq!(text(&out), "FLY_API_TOKEN\nPLAY_STORE_KEY\n");
        let err = text(&err);
        assert!(err.contains("my-key"), "{err}");
        assert!(!err.contains("FAKE"), "{err}");
        let mut out = Vec::new();
        list(&source, None, &mut out, &mut Vec::new()).unwrap();
        assert_eq!(text(&out), "Deploy\nOther\n");
    }

    #[test]
    fn no_login_says_to_run_setup() {
        let s = Stub::new();
        let e = source(&MemStore::default(), &maker(&s)).err().unwrap();
        assert_eq!(
            e.to_string(),
            "no Bitwarden login on this machine: run pooltime secrets setup"
        );
    }

    #[test]
    fn the_run_args_parse_with_double_dash() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["pooltime", "secrets"], args].concat());
        let run = |args: &[&str]| match parse(args).unwrap().command {
            Some(Command::Secrets(SecretsCmd::Run(a))) => a,
            other => panic!("{other:?}"),
        };
        let a = run(&[
            "run",
            "Deploy",
            "--only",
            "A,B",
            "--",
            "./deploy.sh",
            "--only",
            "x",
        ]);
        assert_eq!(a.collection, "Deploy");
        assert_eq!(a.only, Some(vec!["A".to_owned(), "B".to_owned()]));
        assert_eq!(a.cmd, ["./deploy.sh", "--only", "x"]);
        let a = run(&["run", "Deploy", "--", "make", "deploy"]);
        assert_eq!(
            (a.only, a.cmd),
            (None, vec!["make".into(), "deploy".into()])
        );
        assert!(
            parse(&["run", "Deploy", "./deploy.sh"]).is_err(),
            "needs --"
        );
        assert!(parse(&["run", "Deploy", "--"]).is_err(), "needs a command");
        assert!(parse(&["setup", "--stdin"]).is_ok());
        let Some(Command::Secrets(SecretsCmd::Add(a))) = parse(&[
            "add",
            "Deploy",
            "LINODE_TOKEN",
            "B",
            "--env",
            "~/.x.env:C",
            "--file",
            "~/.k",
        ])
        .unwrap()
        .command
        else {
            panic!("not add")
        };
        assert_eq!(
            (a.collection.as_str(), a.names, a.env, a.files),
            (
                "Deploy",
                vec!["LINODE_TOKEN".to_owned(), "B".to_owned()],
                vec!["~/.x.env:C".to_owned()],
                vec!["~/.k".to_owned()]
            )
        );
        assert!(parse(&["list"]).is_ok());
        assert!(parse(&["list", "Deploy"]).is_ok());
    }

    /// A home with (or without) a saved login, and two profile folders in it.
    struct GuardFx {
        home: tempfile::TempDir,
        a: PathBuf,
        b: PathBuf,
    }

    impl GuardFx {
        fn new(login: bool) -> GuardFx {
            let home = tempfile::tempdir().unwrap();
            let (a, b) = (home.path().join(".claude-a"), home.path().join(".claude-b"));
            for d in [&a, &b] {
                std::fs::create_dir_all(d).unwrap();
            }
            if login {
                let c = creds_path(home.path());
                std::fs::create_dir_all(c.parent().unwrap()).unwrap();
                std::fs::write(&c, "{}").unwrap();
            }
            GuardFx { home, a, b }
        }

        fn dirs(&self) -> Vec<PathBuf> {
            vec![self.a.clone(), self.b.clone()]
        }

        fn checks(&self) -> Vec<Check> {
            guard_checks_in(Some(self.home.path()), &self.dirs(), true)
        }
    }

    #[test]
    fn doctor_says_nothing_of_guard_rules_without_a_login() {
        let fx = GuardFx::new(false);
        assert!(fx.checks().is_empty());
        assert!(guard_offers_in(Some(fx.home.path()), &fx.dirs(), true).is_empty());
        assert!(guard_checks_in(None, &fx.dirs(), true).is_empty());
    }

    #[test]
    fn doctor_checks_the_guard_rules_on_any_fleet_machine() {
        // No Bitwarden login, but the fleet agent's token: it opens the fleet server's API.
        let fx = GuardFx::new(false);
        let fleet = fx.home.path().join(".pooltime/fleet");
        std::fs::create_dir_all(&fleet).unwrap();
        std::fs::write(fleet.join("agent.toml"), "").unwrap();
        for mac in [true, false] {
            let c = guard_checks_in(Some(fx.home.path()), &fx.dirs(), mac);
            assert_eq!(c.len(), 2, "{}", shown(&c));
            assert_eq!(
                guard_offers_in(Some(fx.home.path()), &fx.dirs(), mac),
                fx.dirs()
            );
        }
        // A login alone counts only where pooltime secrets runs.
        let fx = GuardFx::new(true);
        assert!(guard_checks_in(Some(fx.home.path()), &fx.dirs(), false).is_empty());
    }

    #[test]
    fn doctor_shows_guard_rules_present_missing_or_partly() {
        let fx = GuardFx::new(true);
        let c = fx.checks();
        let text = shown(&c);
        assert_eq!(c.len(), 2, "{text}");
        assert!(c.iter().all(|c| c.mark == Mark::Warn), "{text}");
        assert!(text.contains(".claude-a/settings.json: missing"), "{text}");
        assert!(text.contains("pooltime secrets guard"), "{text}");
        assert_eq!(
            guard_offers_in(Some(fx.home.path()), &fx.dirs(), true),
            fx.dirs()
        );

        guard::install(&fx.a.join("settings.json")).unwrap();
        let mut top = guard::read(&fx.b.join("settings.json"))
            .unwrap()
            .unwrap_or_default();
        guard::add(&mut top).unwrap();
        top["permissions"]["deny"].as_array_mut().unwrap().pop();
        std::fs::write(
            fx.b.join("settings.json"),
            serde_json::to_vec(&top).unwrap(),
        )
        .unwrap();
        let c = fx.checks();
        let text = shown(&c);
        assert_eq!(c[0].mark, Mark::Ok, "{text}");
        assert!(text.contains(".claude-a/settings.json: present"), "{text}");
        assert!(
            text.contains(".claude-b/settings.json: partly (31 of 32"),
            "{text}"
        );
        assert_eq!(c[1].mark, Mark::Warn, "{text}");
        assert_eq!(
            guard_offers_in(Some(fx.home.path()), &fx.dirs(), true),
            vec![fx.b.clone()]
        );

        std::fs::write(fx.b.join("settings.json"), "{ nope").unwrap();
        let c = fx.checks();
        let text = shown(&c);
        assert!(
            text.contains("not valid JSON") && text.contains(".claude-b"),
            "{text}"
        );
        assert!(guard_offers_in(Some(fx.home.path()), &fx.dirs(), true).is_empty());
    }

    #[test]
    fn doctor_warns_of_allow_rules_that_skip_the_classifier() {
        let fx = GuardFx::new(true);
        let s = fx.a.join("settings.json");
        std::fs::write(
            &s,
            r#"{"permissions": {"allow": ["Bash(ls:*)", "Bash(pooltime:*)", "Bash(bw:*)"]}}"#,
        )
        .unwrap();
        guard::install(&s).unwrap();
        let c = guard_lines(&fx.a);
        let text = shown(&c);
        assert_eq!(c.len(), 2, "{text}");
        assert_eq!(c[0].mark, Mark::Ok, "{text}");
        assert!(
            text.contains("\"Bash(pooltime:*)\", which lets pooltime secrets run"),
            "{text}"
        );
        // Allowing bw is the owner's business: the guard doesn't touch running it.
        assert!(!text.contains("Bash(bw:*)"), "{text}");
        assert!(!text.contains("Bash(ls:*)"), "{text}");
    }

    #[test]
    fn guard_installs_and_check_exits_non_zero_when_missing() {
        let fx = GuardFx::new(false);
        let mut out = Vec::new();
        assert_eq!(
            guard(&fx.dirs(), true, &guard::Fleet::default(), &mut out),
            1
        );
        assert!(text(&out).contains("missing"), "{}", text(&out));
        assert!(
            !fx.a.join("settings.json").exists(),
            "--check writes nothing"
        );

        let mut out = Vec::new();
        assert_eq!(
            guard(&fx.dirs(), false, &guard::Fleet::default(), &mut out),
            0
        );
        assert!(text(&out).contains("guard rules added"), "{}", text(&out));
        let mut out = Vec::new();
        assert_eq!(
            guard(&fx.dirs(), false, &guard::Fleet::default(), &mut out),
            0
        );
        assert!(text(&out).contains("already present"), "{}", text(&out));
        assert!(!text(&out).contains("added"), "{}", text(&out));
        assert_eq!(
            guard(&fx.dirs(), true, &guard::Fleet::default(), &mut Vec::new()),
            0
        );

        std::fs::write(fx.b.join("settings.json"), "{ nope").unwrap();
        assert_eq!(
            guard(&fx.dirs(), true, &guard::Fleet::default(), &mut Vec::new()),
            1
        );
        let mut out = Vec::new();
        assert_eq!(
            guard(&fx.dirs(), false, &guard::Fleet::default(), &mut out),
            1
        );
        assert_eq!(
            std::fs::read_to_string(fx.b.join("settings.json")).unwrap(),
            "{ nope"
        );
        assert!(text(&out).contains("not valid JSON"), "{}", text(&out));
    }

    #[test]
    fn an_allow_rule_it_cant_fix_fails_only_the_check() {
        let fx = GuardFx::new(false);
        let s = fx.a.join("settings.json");
        std::fs::write(&s, r#"{"permissions": {"allow": ["Bash(pooltime:*)"]}}"#).unwrap();
        let mut out = Vec::new();
        assert_eq!(
            guard(
                std::slice::from_ref(&fx.a),
                false,
                &guard::Fleet::default(),
                &mut out
            ),
            0
        );
        let out = text(&out);
        assert!(
            out.contains("guard rules added (the file as it was is kept in"),
            "{out}"
        );
        assert!(out.contains("\"Bash(pooltime:*)\""), "{out}");
        assert_eq!(
            guard(
                std::slice::from_ref(&fx.a),
                true,
                &guard::Fleet::default(),
                &mut Vec::new()
            ),
            1
        );
    }

    #[test]
    fn doctor_fix_says_already_present_when_nothing_changed() {
        let fx = GuardFx::new(true);
        assert!(guard_install(&fx.a, &guard::Fleet::default()).contains("guard rules added"));
        let again = guard_install(&fx.a, &guard::Fleet::default());
        assert!(
            again.contains("already present") && !again.contains("added"),
            "{again}"
        );
    }

    #[test]
    fn a_skipped_name_says_why() {
        let mut err = Vec::new();
        say_skipped(&["my-key".into(), "LONG_KEY".into()], &mut err);
        let err = text(&err);
        let lines: Vec<&str> = err.lines().collect();
        assert!(lines[0].contains("my-key") && lines[0].contains("not a valid environment"));
        assert!(lines[1].contains("LONG_KEY") && lines[1].contains("line break"));
    }

    /// A key piped over a fake `ssh` (no network: it runs the remote command here, its stdin
    /// passed on as ssh does, with no terminal) reaches `bw create item` on stdin, and `bw
    /// unlock` gets none of it: Touch ID only. The "remote" side is this test run again.
    #[test]
    fn a_key_piped_over_ssh_is_added_with_touch_id_and_never_reaches_bw_unlock() {
        const CHILD: &str = "POOLTIME_TEST_ADD_OVER_SSH";
        if let Some(dir) = std::env::var_os(CHILD) {
            let dir = Path::new(&dir);
            let a = AddArgs {
                collection: "Deploy".into(),
                names: vec!["NEW_KEY".into()],
                env: vec![],
                files: vec![],
            };
            assert_eq!(
                add_using(dir.join("bw"), &a, dir, &dir.join("private")).unwrap(),
                0
            );
            return;
        }
        let (t, _) = crate::secrets::add::tests::stub();
        let ssh = t.path().join("ssh");
        std::fs::write(
            &ssh,
            "#!/bin/sh\nprintf '%s' \"$1\" > \"$(dirname \"$0\")/ssh-to\"; shift; \
             [ \"$1\" = -- ] && shift; exec \"$@\"\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut child = std::process::Command::new(&ssh)
            .arg("laptop")
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::secrets::tests::a_key_piped_over_ssh_is_added_with_touch_id_and_never_reaches_bw_unlock",
                "--nocapture",
            ])
            .env(CHILD, t.path())
            .env_remove("BW_SESSION")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"VALUE-OVER-SSH-FAKE\n")
            .unwrap();
        let st = child.wait_with_output().unwrap();
        let (out, err) = (
            String::from_utf8_lossy(&st.stdout),
            String::from_utf8_lossy(&st.stderr),
        );
        assert!(st.status.success(), "{out}{err}");
        assert!(out.contains("1 passed"), "{out}");
        assert!(out.contains("added NEW_KEY to Deploy"), "{out}");
        assert!(out.contains("locked your Bitwarden again"), "{out}");
        assert!(err.contains("Unlocking with biometrics..."), "{err}");
        assert!(
            !out.contains("VALUE-OVER") && !err.contains("VALUE-OVER"),
            "{out}{err}"
        );
        let read = |f: &str| std::fs::read_to_string(t.path().join(f)).unwrap();
        assert_eq!(read("ssh-to"), "laptop");
        // Unlocked first, with nothing on its stdin; the value went to create item only.
        let log = read("log");
        assert!(log.starts_with("argv: unlock --raw | session=\n"), "{log}");
        assert!(!log.contains("VALUE-OVER"), "{log}");
        assert_eq!(read("unlock-stdin"), "");
        let b64 = read("created-0");
        let item: serde_json::Value = serde_json::from_slice(
            &base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.trim())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(item["name"], "NEW_KEY");
        assert_eq!(item["login"]["password"], "VALUE-OVER-SSH-FAKE");
    }

    /// The served profiles come from agent.toml as the service resolves them, never from the
    /// caller's CLAUDE_CONFIG_DIR. Runs itself again with that variable set, so the test
    /// process's own environment is never changed.
    #[test]
    fn served_profiles_ignore_the_callers_claude_config_dir() {
        const CHILD: &str = "POOLTIME_TEST_SERVED_PROFILES_FLEET";
        if let Some(fleet) = std::env::var_os(CHILD) {
            let home = crate::config::home_dir().unwrap();
            assert_eq!(
                served_profiles_in(Path::new(&fleet)),
                vec![home.join(".claude")]
            );
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let fleet = home.path().join("fleet");
        std::fs::create_dir_all(&fleet).unwrap();
        crate::fleet::agent::config::AgentConfig::new(
            "s".into(),
            "t".into(),
            "m".into(),
            "/c".into(),
        )
        .save(&fleet)
        .unwrap();
        let st = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::secrets::tests::served_profiles_ignore_the_callers_claude_config_dir",
                "--nocapture",
            ])
            .env(CHILD, &fleet)
            .env("HOME", home.path())
            .env("CLAUDE_CONFIG_DIR", home.path().join(".claude-work"))
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&st.stdout);
        assert!(
            st.status.success(),
            "{out}{}",
            String::from_utf8_lossy(&st.stderr)
        );
        assert!(out.contains("1 passed"), "{out}");
    }

    /// A second served profile that doesn't use the pool is shown, not guarded.
    #[test]
    fn guard_takes_the_served_profiles_used_with_pooltime() {
        let home = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            home.path().join(".claude-a"),
            home.path().join(".claude-b"),
            home.path().join(".claude-c"),
        );
        let fleet = home.path().join(".pooltime/fleet");
        std::fs::create_dir_all(&fleet).unwrap();
        let mut cfg = crate::fleet::agent::config::AgentConfig::new(
            "s".into(),
            "t".into(),
            "m".into(),
            "/c".into(),
        );
        cfg.gateway_url = Some("https://pool.example".into());
        cfg.claude_profiles = [&a, &b, &c].map(|d| d.display().to_string()).to_vec();
        cfg.save(&fleet).unwrap();
        for d in [&a, &b, &c] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            settings_of(&c),
            r#"{"env": {"ANTHROPIC_BASE_URL": "https://pool.example"}}"#,
        )
        .unwrap();
        assert_eq!(served_profiles_in(&fleet), [a, c]);
        let (_, shown) = split_served(served(&cfg, &fleet));
        assert_eq!(shown, std::slice::from_ref(&b));
        assert!(skipped_line(&b).contains(&guard_command(&b)));
    }

    #[test]
    fn setup_hints_at_guard_when_a_profile_lacks_the_rules() {
        let fx = GuardFx::new(true);
        let hint = guard_hint(&fx.dirs()).unwrap();
        assert!(hint.contains("pooltime secrets guard"), "{hint}");
        guard(&fx.dirs(), false, &guard::Fleet::default(), &mut Vec::new());
        assert_eq!(guard_hint(&fx.dirs()), None);
        assert_eq!(guard_hint(&[]), None);
    }

    #[test]
    fn guard_and_doctor_fix_parse() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["pooltime"], args].concat());
        match parse(&[
            "secrets",
            "guard",
            "--profile",
            "/a",
            "--profile",
            "~/b",
            "--check",
        ])
        .unwrap()
        .command
        {
            Some(Command::Secrets(SecretsCmd::Guard { profiles, check })) => {
                assert_eq!(profiles, ["/a", "~/b"]);
                assert!(check);
            }
            other => panic!("{other:?}"),
        }
        assert!(parse(&["secrets", "guard"]).is_ok());
        assert!(parse(&["agent", "doctor", "--fix"]).is_ok());
        assert!(parse(&["agent", "doctor"]).is_ok());
    }

    fn shown(checks: &[Check]) -> String {
        checks.iter().map(|c| format!("{c}\n")).collect()
    }

    #[test]
    fn doctor_shows_bw_login_unlock_and_collections() {
        let s = Stub::new();
        let store = MemStore::default();
        *store.0.borrow_mut() = Some(creds());
        let c = checks(Some(s.bw()), &s.state(), &store, Origin::default());
        let text = shown(&c);
        assert!(c.iter().all(|c| c.mark == Mark::Ok), "{text}");
        assert!(text.contains("2025.12.0"), "{text}");
        assert!(text.contains("Deploy, Other"), "{text}");
        assert!(!text.contains("FAKE"), "{text}");

        s.put("fail-unlock", "Invalid master password.");
        let c = checks(Some(s.bw()), &s.state(), &store, Origin::default());
        assert!(c.iter().any(|c| c.mark == Mark::Fail), "{}", shown(&c));
        assert!(!shown(&c).contains("FAKE"));

        let c = checks(None, &s.state(), &store, Origin::default());
        assert!(
            c.iter()
                .any(|c| c.mark == Mark::Fail && c.text.contains("brew install")),
            "{}",
            shown(&c)
        );
    }

    #[test]
    fn doctor_skips_the_unlock_while_bitwarden_is_busy() {
        let s = Stub::new();
        let store = MemStore::default();
        *store.0.borrow_mut() = Some(creds());
        let held = bw::lock_state(&s.state()).unwrap();
        let t = std::time::Instant::now();
        let c = checks(Some(s.bw()), &s.state(), &store, Origin::default());
        assert!(t.elapsed() < std::time::Duration::from_secs(10));
        drop(held);
        let text = shown(&c);
        assert!(c.iter().all(|c| c.mark != Mark::Fail), "{text}");
        let last = c.last().unwrap();
        assert_eq!(last.mark, Mark::Info, "{text}");
        assert!(
            last.text
                .contains("Bitwarden in use by another pooltime secrets command; skipped"),
            "{text}"
        );
    }

    #[test]
    fn a_folder_problem_without_setup_is_information() {
        let s = Stub::new();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(s.state().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), s.state()).unwrap();
        let c = checks(
            Some(s.bw()),
            &s.state(),
            &MemStore::default(),
            Origin::default(),
        );
        let text = shown(&c);
        assert!(text.contains("isn't usable"), "{text}");
        assert!(c.iter().all(|c| c.mark == Mark::Info), "{text}");
    }

    #[test]
    fn doctor_without_setup_is_information_only() {
        let s = Stub::new();
        for bw in [Some(s.bw()), None] {
            let c = checks(bw, &s.state(), &MemStore::default(), Origin::default());
            let text = shown(&c);
            assert!(
                c.iter().all(|c| matches!(c.mark, Mark::Ok | Mark::Info)),
                "{text}"
            );
            assert!(text.contains("not set up"), "{text}");
        }
        assert!(
            !s.steps().iter().any(|l| l != "argv: --version"),
            "{:?}",
            s.steps()
        );
    }

    #[test]
    fn share_reads_agent_toml_only_beside_the_login() {
        let home = Path::new("/Users/me");
        let ok = home.join(".pooltime/fleet");
        assert_eq!(share_fleet_dir(home, None, &ok).unwrap(), ok);
        assert_eq!(
            share_fleet_dir(home, Some(OsStr::new("")), &ok).unwrap(),
            ok
        );
        let e = share_fleet_dir(home, Some(OsStr::new("/tmp/x")), Path::new("/tmp/x/fleet"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("POOLTIME_HOME"), "{e}");
        // Even pointing at the usual place.
        assert!(share_fleet_dir(home, Some(OsStr::new("/Users/me/.pooltime")), &ok).is_err());
        let e = share_fleet_dir(home, None, Path::new("/tmp/x/fleet"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("/tmp/x/fleet"), "{e}");
    }

    #[test]
    fn share_checks_the_login_and_asks_first() {
        use std::cell::Cell;
        let s = Stub::new();
        let store = MemStore::default();
        *store.0.borrow_mut() = Some(creds());
        let cfg = crate::fleet::agent::config::AgentConfig::new(
            "https://fleet.example.com".into(),
            "t".into(),
            "mini-1".into(),
            "/c".into(),
        );
        let sent = Cell::new(0);
        let send = |_: &crate::fleet::agent::config::AgentConfig, c: &Creds| -> Result<bool> {
            assert_eq!(c, &creds());
            sent.set(sent.get() + 1);
            Ok(true)
        };
        let run = |answer: Option<&[u8]>| {
            let mut out = Vec::new();
            let mut a = answer.unwrap_or_default();
            let r = share_login(
                Some(&cfg),
                &store,
                &maker(&s),
                answer.map(|_| &mut a as &mut dyn BufRead),
                &mut out,
                &send,
            );
            (r.map_err(|e| format!("{e:#}")), text(&out))
        };
        // No terminal: refused, nothing sent, bw not even run.
        let (r, _) = run(None);
        assert!(r.unwrap_err().contains("terminal"));
        assert!(s.steps().is_empty(), "{:?}", s.steps());
        // Anything but y: not sent. The question names the server.
        for no in [&b"n\n"[..], b"\n", b"yes please\n", b""] {
            let (r, out) = run(Some(no));
            assert_eq!(r.unwrap_err(), "not sent");
            assert!(out.contains("https://fleet.example.com"), "{out}");
        }
        assert_eq!(sent.get(), 0);
        let (r, out) = run(Some(b"y\n"));
        r.unwrap();
        assert!(out.contains("Sent the Bitwarden login"), "{out}");
        assert_eq!(sent.get(), 1);
        assert!(!out.contains("FAKE"), "{out}");
        // A login that doesn't work is never sent, even with y.
        s.put("fail-unlock", "Invalid master password.");
        let (r, _) = run(Some(b"y\n"));
        let e = r.unwrap_err();
        assert!(e.contains("wasn't sent"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
        assert_eq!(sent.get(), 1);
        // No agent.toml: nothing to send to.
        let mut a: &[u8] = b"y\n";
        let e = share_login(
            None,
            &store,
            &maker(&s),
            Some(&mut a),
            &mut Vec::new(),
            &send,
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("agent join"), "{e}");
    }

    #[test]
    fn share_sends_exactly_the_login_it_checked() {
        use std::cell::{Cell, RefCell};
        // A file the agent replaces right after share reads it.
        struct Replaced(Cell<u32>);
        impl CredStore for Replaced {
            fn load(&self) -> Result<Option<Creds>> {
                self.0.set(self.0.get() + 1);
                let mut c = creds();
                if self.0.get() > 1 {
                    c.password = Secret::new("PW-FAKE-NEWER");
                }
                Ok(Some(c))
            }
            fn save(&self, _: &Creds) -> Result<()> {
                unreachable!()
            }
        }
        let s = Stub::new();
        let store = Replaced(Cell::new(0));
        let checked = RefCell::new(Vec::new());
        let make = |c: Creds| -> Result<Box<dyn SecretSource>> {
            checked.borrow_mut().push(c.clone());
            Ok(Box::new(BwSource::with_program(s.bw(), s.state(), c)))
        };
        let sent = RefCell::new(Vec::new());
        let send = |_: &crate::fleet::agent::config::AgentConfig, c: &Creds| -> Result<bool> {
            sent.borrow_mut().push(c.clone());
            Ok(true)
        };
        let cfg = crate::fleet::agent::config::AgentConfig::new(
            "https://fleet.example.com".into(),
            "t".into(),
            "mini-1".into(),
            "/c".into(),
        );
        let mut a: &[u8] = b"y\n";
        share_login(
            Some(&cfg),
            &store,
            &make,
            Some(&mut a),
            &mut Vec::new(),
            &send,
        )
        .unwrap();
        assert_eq!(store.0.get(), 1, "read once");
        assert_eq!(*checked.borrow(), vec![creds()]);
        assert_eq!(*sent.borrow(), vec![creds()]);
    }

    #[test]
    fn doctor_says_where_the_login_comes_from() {
        let s = Stub::new();
        let takes = Origin {
            takes: true,
            from_server: false,
        };
        // Not there yet on a machine that takes the fleet's: it comes on its own, but bw must
        // be installed for it.
        let c = checks(None, &s.state(), &MemStore::default(), takes);
        let text = shown(&c);
        assert!(
            c.iter()
                .any(|c| c.mark == Mark::Warn && c.text.contains("brew install bitwarden-cli")),
            "{text}"
        );
        assert!(text.contains("secrets-login set"), "{text}");
        let store = MemStore::default();
        *store.0.borrow_mut() = Some(creds());
        for (origin, says) in [
            (
                Origin {
                    takes: true,
                    from_server: true,
                },
                "yes (from the fleet server)",
            ),
            (takes, "the fleet server's replaces it"),
            (Origin::default(), "fleet_login = false"),
        ] {
            let c = checks(Some(s.bw()), &s.state(), &store, origin);
            let text = shown(&c);
            assert!(text.contains(says), "{says}: {text}");
            assert!(!text.contains("FAKE"), "{text}");
        }
    }

    #[test]
    fn doctor_warns_when_shells_are_on_without_the_ssh_rules() {
        let d = tempfile::tempdir().unwrap();
        let prof = d.path().join(".claude-a");
        std::fs::create_dir(&prof).unwrap();
        let mut cfg = crate::fleet::agent::config::AgentConfig::new(
            "https://127.0.0.1:1".into(),
            "t".into(),
            "m".into(),
            d.path().join("server.pem"),
        );
        let dirs = vec![prof.clone()];
        let c = shell_guard_checks(&cfg, &dirs);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].mark, Mark::Warn);
        assert!(c[0].text.contains("pooltime ssh setup"), "{}", c[0].text);
        // Doctor only says so: nothing was written.
        assert!(!prof.join("settings.json").exists());
        guard::install(&prof.join("settings.json")).unwrap();
        assert!(shell_guard_checks(&cfg, &dirs).is_empty());
        std::fs::remove_file(prof.join("settings.json")).unwrap();
        cfg.shell.enabled = false;
        assert!(shell_guard_checks(&cfg, &dirs).is_empty());
    }
}
