//! `pooltime secrets`: set this machine up with the fleet account's Bitwarden login, list what it
//! can read (names only), and run a command with a collection's keys (see `docs/secrets.md`).

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand};

use crate::fleet::agent::doctor::{Check, Mark};
use crate::secrets::store::{creds_path, NEEDS_MACOS};
use crate::secrets::{bw, BwSource, CredStore, Creds, FileStore, Secret, SecretSource};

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
    /// ~/.pooltime/secrets/creds, then show the collections it can read.
    Setup {
        /// Read client_id, client_secret and the master password from stdin, one per line.
        #[arg(long)]
        stdin: bool,
    },
    /// The collections the fleet account can read, or the key names in one. Never values.
    List {
        /// A collection, e.g. Deploy.
        collection: Option<String>,
    },
    /// Run a command with a collection's keys in its environment, its output masked.
    Run(RunArgs),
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
pub fn run(cmd: SecretsCmd) -> Result<i32> {
    let is_run = matches!(cmd, SecretsCmd::Run(_));
    match dispatch(cmd) {
        Err(e) if is_run => Ok(failed(&e, &mut std::io::stderr().lock())),
        r => r,
    }
}

/// Says `e` and gives `run`'s exit code for pooltime's own failure.
fn failed(e: &anyhow::Error, err: &mut dyn Write) -> i32 {
    let _ = writeln!(err, "error: {e:#}");
    crate::secrets::run::EXIT_FAILED
}

fn dispatch(cmd: SecretsCmd) -> Result<i32> {
    if !cfg!(target_os = "macos") {
        bail!(NEEDS_MACOS);
    }
    let home = crate::config::home_dir().context("HOME is not set")?;
    let store = FileStore::new(creds_path(&home));
    let dir = bw::state_dir(&home);
    let make = |c: Creds| -> Result<Box<dyn SecretSource>> {
        Ok(Box::new(BwSource::new(dir.clone(), c)?))
    };
    match cmd {
        SecretsCmd::Setup { stdin } => {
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
            Ok(0)
        }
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
    }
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
    store.save(&creds)?;
    writeln!(out, "Saved the Bitwarden login in {CREDS_FILE}.")?;
    let stays_saved = |e: anyhow::Error| {
        anyhow!(
            "{e:#}\nThe login stays saved in {CREDS_FILE}: once Bitwarden is fixed, check with \
             `pooltime secrets list`, or run `pooltime secrets setup` again to change it."
        )
    };
    bw::reset_state(bw_state).map_err(stays_saved)?;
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
fn prompt() -> Result<Creds> {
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
fn read_lines(r: &mut dyn BufRead) -> Result<Creds> {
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

/// Names the items and fields skipped because they are not variable names.
fn say_skipped(skipped: &[String], err: &mut dyn Write) {
    for n in skipped {
        let _ = writeln!(
            err,
            "pooltime: skipped {n:?}: not a valid environment variable name ([A-Za-z_][A-Za-z0-9_]*)"
        );
    }
}

/// `pooltime agent doctor`'s lines for deploy keys (none off macOS). Blocking: `bw` runs.
pub fn doctor_checks() -> Vec<Check> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    doctor_checks_in(crate::config::home_dir())
}

/// The doctor's line when [`doctor_checks`] itself failed (a panic on its thread).
pub fn doctor_crashed(e: &dyn std::fmt::Display) -> Check {
    Check {
        mark: Mark::Warn,
        text: format!("deploy keys: the check failed ({e})"),
    }
}

fn doctor_checks_in(home: Option<PathBuf>) -> Vec<Check> {
    let Some(home) = home else {
        return vec![Check {
            mark: Mark::Info,
            text: "deploy keys: not checked (HOME is not set)".into(),
        }];
    };
    checks(
        bw::find_bw(),
        &bw::state_dir(&home),
        &FileStore::new(creds_path(&home)),
    )
}

/// The doctor's lines: `bw` and its version, whether the login is stored, and whether it unlocks
/// and which collections it sees. Never a value or the account.
fn checks(bw: Option<PathBuf>, dir: &Path, store: &dyn CredStore) -> Vec<Check> {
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
            if set_up { Mark::Fail } else { Mark::Warn },
            format!("bw's folder isn't usable ({e:#})"),
        ),
        (Some(p), _) => match bw::version(p, dir) {
            Ok(v) => line(Mark::Ok, format!("bw {v} installed")),
            Err(e) => line(Mark::Warn, format!("bw found but not working ({e:#})")),
        },
        (None, _) if set_up => line(Mark::Fail, bw::INSTALL_HINT.to_owned()),
        (None, _) => line(Mark::Info, bw::INSTALL_HINT.to_owned()),
    }];
    let creds = match creds {
        Ok(Some(c)) => {
            out.push(line(Mark::Ok, "Bitwarden login saved: yes".into()));
            c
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
    out.push(
        match BwSource::with_program(bw, dir.to_path_buf(), creds).collections() {
            Ok(names) if names.is_empty() => line(
                Mark::Warn,
                "unlock OK, but the fleet account sees no collections".into(),
            ),
            Ok(names) => line(
                Mark::Ok,
                format!("unlock OK, collections: {}", names.join(", ")),
            ),
            Err(e) => line(Mark::Fail, format!("{e:#}")),
        },
    );
    out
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
        let c = checks(Some(s.bw()), &s.state(), &store);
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
        let c = doctor_checks_in(None);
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
        assert!(parse(&["list"]).is_ok());
        assert!(parse(&["list", "Deploy"]).is_ok());
    }

    fn shown(checks: &[Check]) -> String {
        checks.iter().map(|c| format!("{c}\n")).collect()
    }

    #[test]
    fn doctor_shows_bw_login_unlock_and_collections() {
        let s = Stub::new();
        let store = MemStore::default();
        *store.0.borrow_mut() = Some(creds());
        let c = checks(Some(s.bw()), &s.state(), &store);
        let text = shown(&c);
        assert!(c.iter().all(|c| c.mark == Mark::Ok), "{text}");
        assert!(text.contains("2025.12.0"), "{text}");
        assert!(text.contains("Deploy, Other"), "{text}");
        assert!(!text.contains("FAKE"), "{text}");

        s.put("fail-unlock", "Invalid master password.");
        let c = checks(Some(s.bw()), &s.state(), &store);
        assert!(c.iter().any(|c| c.mark == Mark::Fail), "{}", shown(&c));
        assert!(!shown(&c).contains("FAKE"));

        let c = checks(None, &s.state(), &store);
        assert!(
            c.iter()
                .any(|c| c.mark == Mark::Fail && c.text.contains("brew install")),
            "{}",
            shown(&c)
        );
    }

    #[test]
    fn doctor_without_setup_is_information_only() {
        let s = Stub::new();
        for bw in [Some(s.bw()), None] {
            let c = checks(bw, &s.state(), &MemStore::default());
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
}
