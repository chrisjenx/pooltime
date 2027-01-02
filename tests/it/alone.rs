//! Fleet mode on one Mac, turned on by `pooltime assistant` and off by `pooltime fleet off`: the built program
//! in a terminal, over a temporary `HOME`, `POOLTIME_HOME` and Claude Code profile. `launchctl` is a stand-in
//! that starts, signals and stops what a plist says ([`LAUNCHCTL`]); the real one is never called.
//! macOS only, as the command is.
#![cfg(target_os = "macos")]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use pooltime::fleet::attach::pty;
use pooltime::fleet::server::auth::{FleetAuth, Role};
use serde_json::{json, Value};

use crate::support::procs::{self, free_port};
use crate::support::scripts::script;

/// Longer than all that one step waits for, on a busy machine.
const WAIT: Duration = Duration::from_secs(240);

/// Each label's process id is in a file of `$JOBS`; `$JOBS/refuse` names a label it can't start.
const LAUNCHCTL: &str = r#"#!/bin/sh
JOBS="@JOBS@"
echo "$*" >> "$JOBS/calls"
alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }
case "$1" in
  print)
    f="$JOBS/${2##*/}"
    alive "$f" || { echo "Could not find service" >&2; exit 113; }
    printf '%s = {\n\tstate = running\n\tpid = %s\n}\n' "$2" "$(cat "$f")" ;;
  bootstrap)
    label=$(plutil -extract Label raw "$3")
    if [ "$(cat "$JOBS/refuse" 2>/dev/null)" = "$label" ]; then echo "Bootstrap failed: 5" >&2; exit 5; fi
    n=$(plutil -extract ProgramArguments raw "$3"); i=0; set -- "$3"
    plist=$1; shift
    while [ $i -lt $n ]; do set -- "$@" "$(plutil -extract ProgramArguments.$i raw "$plist")"; i=$((i+1)); done
    out=$(plutil -extract StandardErrorPath raw "$plist")
    export POOLTIME_HOME="$(plutil -extract EnvironmentVariables.POOLTIME_HOME raw "$plist")"
    nohup "$@" >> "$out" 2>&1 < /dev/null &
    echo $! > "$JOBS/$label" ;;
  bootout)
    f="$JOBS/${2##*/}"
    alive "$f" || { rm -f "$f"; echo "Could not find service" >&2; exit 113; }
    pid=$(cat "$f"); kill "$pid"; i=0
    while kill -0 "$pid" 2>/dev/null && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done
    kill -9 "$pid" 2>/dev/null; rm -f "$f" ;;
  kill) kill "-${2#SIG}" "$(cat "$JOBS/${3##*/}")" ;;
esac
exit 0
"#;

const AGENT: &str = "dev.pooltime.fleet-agent";

pub(crate) struct Mac {
    root: tempfile::TempDir,
    pub(crate) ports: String,
    relay: u16,
}

impl Mac {
    /// With only a pool, as a service; `claude` is the script of Claude Code.
    pub(crate) fn new(claude: &str) -> Mac {
        let root = tempfile::tempdir().unwrap();
        let (server, relay) = (free_port(), free_port());
        let m = Mac {
            root,
            ports: format!("{server},{relay}"),
            relay,
        };
        for d in ["home", "bin", "jobs", "pt"] {
            fs::create_dir_all(m.at(d)).unwrap();
        }
        fs::set_permissions(m.at("pt"), fs::Permissions::from_mode(0o700)).unwrap();
        let jobs = m.at("jobs").display().to_string();
        script(&m.at("bin/launchctl"), LAUNCHCTL.replace("@JOBS@", &jobs));
        script(&m.at("bin/claude"), claude);
        let gh = "#!/bin/sh\necho 'To get started with GitHub CLI, please run: gh auth login' >&2\nexit 4\n";
        script(&m.at("bin/gh"), gh);
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pooltime"), m.at("bin/pooltime")).unwrap();
        let config = format!(
            "# mine\nport = {}\n\n[anthropic]\nusage_refresh = false # not here\n",
            free_port()
        );
        fs::write(m.at("pt/config.toml"), config).unwrap();
        fs::set_permissions(m.at("pt/config.toml"), fs::Permissions::from_mode(0o600)).unwrap();
        // One file as Claude Code writes it, one laid out by hand.
        fs::create_dir_all(m.profile()).unwrap();
        let settings = json!({"env": {"A": "b"}, "theme": "dark"});
        let settings = serde_json::to_string_pretty(&settings).unwrap() + "\n";
        fs::write(m.profile().join("settings.json"), settings).unwrap();
        let claude_json = "{\"numStartups\":3,   \"projects\":{}}";
        fs::write(m.profile().join(".claude.json"), claude_json).unwrap();
        // The repository.
        fs::create_dir_all(m.repo()).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/acme/shop.git",
            ],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=user@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "one",
            ],
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
        ] {
            let mut git = Command::new("git");
            assert!(git
                .current_dir(m.repo())
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        m
    }

    pub(crate) fn at(&self, p: &str) -> PathBuf {
        self.root.path().canonicalize().unwrap().join(p)
    }

    pub(crate) fn profile(&self) -> PathBuf {
        self.at("home/.claude-shop")
    }

    pub(crate) fn repo(&self) -> PathBuf {
        self.at("home/git/shop")
    }

    pub(crate) fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(self.at("bin/pooltime"));
        c.args(args)
            .env_clear()
            .envs(procs::light())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin:/usr/sbin", self.at("bin").display()),
            )
            .env("TMPDIR", std::env::temp_dir())
            .env("HOME", self.at("home"))
            .env("USER", "somebody")
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .env("POOLTIME_HOME", self.at("pt"))
            .env("CLAUDE_CONFIG_DIR", self.profile())
            .env("POOLTIME_NO_BROWSER", "1")
            .env("POOLTIME_ALERTS_NOTIFY", "false")
            .env("POOLTIME_NO_VERSION_CHECK", "1")
            // Nothing leaves this machine.
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .current_dir(self.repo());
        c
    }

    pub(crate) fn run(&self, args: &[&str]) -> (bool, String) {
        let out = procs::output(self.command(args).stdin(Stdio::null()));
        let text = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    }

    pub(crate) fn start_pool(&self) {
        let (ok, said) = self.run(&["service", "install", "--yes"]);
        assert!(ok, "{said}");
        let up = || self.run(&["status"]).0;
        let end = Instant::now() + WAIT;
        while !up() {
            assert!(
                Instant::now() < end,
                "the pool is not up: {}",
                self.log("daemon.err")
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    pub(crate) fn log(&self, name: &str) -> String {
        fs::read_to_string(self.at("pt/logs").join(name)).unwrap_or_default()
    }

    pub(crate) fn assistant(&self) -> Terminal {
        Terminal::start(self.command(&["assistant", "--ports", &self.ports]))
    }

    /// What is his own: the profile's files, `.claude.json` of the default one and the pool's settings.
    pub(crate) fn theirs(&self) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
        let mut all = BTreeMap::new();
        for f in [
            self.profile().join("settings.json"),
            self.profile().join(".claude.json"),
            self.at("home/.claude/settings.json"),
            self.at("home/.claude.json"),
            self.at("pt/config.toml"),
        ] {
            if let Ok(b) = fs::read(&f) {
                let mode = fs::metadata(&f).unwrap().permissions().mode() & 0o777;
                all.insert(f, (mode, b));
            }
        }
        all
    }

    fn running(&self, label: &str) -> bool {
        let pid = fs::read_to_string(self.at("jobs").join(label)).ok();
        let pid = pid.and_then(|p| p.trim().parse::<i32>().ok());
        // SAFETY: signal 0 only asks whether it is there.
        pid.is_some_and(|p| unsafe { libc::kill(p, 0) } == 0)
    }

    fn free(&self) -> bool {
        self.ports.split(',').all(|p| {
            let port: u16 = p.parse().unwrap();
            std::net::TcpStream::connect(("127.0.0.1", port)).is_err()
        })
    }

    fn joined(&self) -> usize {
        let auth = FleetAuth::open(&self.at("pt/fleet/fleet.db")).unwrap();
        let of = |r| auth.active_names(r).unwrap().len();
        of(Role::Machine) + of(Role::Admin) + of(Role::View)
    }

    /// As before it was turned on: the files to the byte, no service but the pool, no port, no token.
    fn is_as_before(&self, before: &BTreeMap<PathBuf, (u32, Vec<u8>)>) {
        for (f, (mode, was)) in &self.theirs() {
            let (m, b) = before
                .get(f)
                .unwrap_or_else(|| panic!("{} is new", f.display()));
            let (is, was) = (String::from_utf8_lossy(was), String::from_utf8_lossy(b));
            assert_eq!(is, was, "{}", f.display());
            assert_eq!(mode, m, "{}", f.display());
        }
        assert_eq!(self.theirs().len(), before.len(), "a file is gone");
        assert!(!self.running(AGENT));
        assert!(!self
            .at(&format!("home/Library/LaunchAgents/{AGENT}.plist"))
            .exists());
        assert!(self.free(), "something still listens");
        for f in [
            "agent.toml",
            "view.toml",
            "alone-claude.json",
            "alone-settings.json",
        ] {
            assert!(!self.at("pt/fleet").join(f).exists(), "{f} is still there");
        }
        assert_eq!(self.joined(), 0, "a token still works");
        assert!(self.running("dev.pooltime.daemon"));
        assert!(self.run(&["status"]).0, "the pool does not answer");
    }
}

impl Drop for Mac {
    fn drop(&mut self) {
        for label in [AGENT, "dev.pooltime.daemon"] {
            let _ = Command::new(self.at("bin/launchctl"))
                .args(["bootout", &format!("gui/0/{label}")])
                .stderr(Stdio::null())
                .status();
        }
        if std::thread::panicking() {
            for l in ["daemon.err", "fleet-agent.log", "agent-restart.log"] {
                let log = self.log(l);
                let lines: Vec<&str> = log.lines().collect();
                let end = lines[lines.len().saturating_sub(40)..].join("\n");
                eprintln!("--- {l}\n{end}");
            }
        }
    }
}

/// The program in a terminal of 100x34.
pub(crate) struct Terminal {
    child: Child,
    file: fs::File,
    screen: vt100::Parser,
    /// All that was written, without its colours.
    pub(crate) raw: Vec<u8>,
}

impl Terminal {
    fn start(mut cmd: Command) -> Terminal {
        let (master, slave): (OwnedFd, OwnedFd) =
            pty::open_pty(Some(pty::winsize(100, 34))).unwrap();
        let (rows, cols) = (34u16, 100u16);
        let child = pty::spawn_in_pty(&mut cmd, slave).unwrap();
        // SAFETY: plain fcntl on a descriptor this test owns.
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        Terminal {
            child,
            file: master.into(),
            screen: vt100::Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), 200),
            raw: Vec::new(),
        }
    }

    pub(crate) fn text(&mut self) -> String {
        let mut buf = [0u8; 8192];
        while let Some(n) = self.file.read(&mut buf).ok().filter(|n| *n > 0) {
            self.screen.process(&buf[..n]);
            self.raw.extend_from_slice(&buf[..n]);
        }
        self.screen.screen().contents()
    }

    pub(crate) fn shows(&mut self, needle: &str) -> String {
        let end = Instant::now() + WAIT;
        loop {
            let text = self.text();
            if text.contains(needle) {
                return text;
            }
            let over = self.child.try_wait().unwrap().is_some() && !self.text().contains(needle);
            assert!(!over && Instant::now() < end, "no {needle:?} in:\n{text}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub(crate) fn keys(&mut self, keys: &str) {
        self.file.write_all(keys.as_bytes()).unwrap();
    }

    /// Its exit code.
    fn ends(&mut self) -> Option<i32> {
        let end = Instant::now() + WAIT;
        while Instant::now() < end {
            self.text();
            if let Some(s) = self.child.try_wait().unwrap() {
                self.text();
                return s.code();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("it goes on:\n{}", self.text());
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        // It can't end while what it wrote last waits to be read.
        let end = Instant::now() + WAIT;
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < end {
            self.text();
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Just enough of Claude Code for the agent: a version, and no sessions.
const CLAUDE: &str =
    "#!/bin/sh\ncase \"$1\" in --version) echo '2.1.358 (Claude Code)' ;; *) echo '[]' ;; esac\n";

#[test]
fn one_yes_turns_it_on_and_fleet_off_leaves_all_as_it_was() {
    let m = Mac::new(CLAUDE);
    m.start_pool();
    // Twice: the second time it finds what the first left, and `.claude.json` as Claude Code writes it.
    for round in 0..2 {
        if round == 1 {
            let text = "{\n  \"numStartups\": 3\n}\n";
            fs::write(m.profile().join(".claude.json"), text).unwrap();
        }
        let before = m.theirs();
        let mut t = m.assistant();
        let asks = t.shows("Turn it on? [Y/n]");
        let asks = asks.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(asks.contains("(profile: claude-shop)"), "{asks}");
        assert!(asks.contains("Only this Mac can reach it."), "{asks}");
        assert_eq!(m.theirs(), before, "changed before the yes");
        assert!(m.free() && !m.at("pt/fleet/agent.toml").exists());
        t.keys("y\r");
        t.shows("Set up an assistant for shop");
        let text = t.shows("works only while this Mac is awake");
        assert!(
            !text.contains("https address") && !text.contains("second Mac"),
            "{text}"
        );
        let said = String::from_utf8_lossy(&t.raw).into_owned();
        assert!(said.contains("on. Opening the set-up for shop"), "{said}");
        drop(t);

        // Who can read the tokens, and that Claude Code has none of them.
        let token = |f: &str| {
            let f = m.at("pt/fleet").join(f);
            assert_eq!(
                fs::metadata(&f).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let t: toml::Table = toml::from_str(&fs::read_to_string(f).unwrap()).unwrap();
            t["token"].as_str().unwrap().to_owned()
        };
        let tokens = [token("agent.toml"), token("view.toml")];
        for (f, (_, b)) in m.theirs() {
            let text = String::from_utf8_lossy(&b).into_owned();
            assert!(
                tokens.iter().all(|t| !text.contains(t.as_str())),
                "{}",
                f.display()
            );
        }
        let v: Value =
            serde_json::from_slice(&fs::read(m.profile().join(".claude.json")).unwrap()).unwrap();
        let url = format!(
            "http://127.0.0.1:{}/fleet/v1/fleet-mcp/claude-shop",
            m.relay
        );
        assert_eq!(v["mcpServers"]["pooltime-fleet"]["url"], url);
        // Nothing is open to another machine.
        let pids: Vec<String> = ["dev.pooltime.daemon", AGENT]
            .iter()
            .flat_map(|l| tree(&m, l))
            .collect();
        let lsof = Command::new("/usr/sbin/lsof")
            .args([
                "-nP",
                "-a",
                "-iTCP",
                "-sTCP:LISTEN",
                "-Fn",
                "-p",
                &pids.join(","),
            ])
            .output()
            .unwrap();
        let open = String::from_utf8_lossy(&lsof.stdout).into_owned();
        let open: Vec<&str> = open.lines().filter_map(|l| l.strip_prefix('n')).collect();
        assert!(open.len() >= 3, "{open:?}");
        assert!(open.iter().all(|a| a.starts_with("127.0.0.1:")), "{open:?}");
        assert!(fs::read_to_string(m.at("pt/fleet/agent.toml"))
            .unwrap()
            .contains("mode = \"off\""));

        let (ok, said) = m.run(&["fleet", "off"]);
        assert!(!ok && said.contains("Nothing was changed"), "{said}");
        let mut t = Terminal::start(m.command(&["fleet", "off"]));
        t.shows("Turn it off? [y/N]");
        t.keys("y\r");
        t.shows("off. Your pool runs as before.");
        assert_eq!(t.ends(), Some(0));
        m.is_as_before(&before);
    }
    let (ok, said) = m.run(&["fleet", "off", "--yes"]);
    assert!(!ok && said.contains("Nothing to turn off"), "{said}");
}

/// Ctrl+C takes it back at once; what a killed one leaves goes with `pooltime fleet off`.
#[test]
fn what_was_stopped_halfway_is_taken_back() {
    let m = Mac::new(CLAUDE);
    m.start_pool();
    let before = m.theirs();
    let begun = |file: &str| {
        let mut t = m.assistant();
        t.shows("Turn it on? [Y/n]");
        t.keys("y\r");
        let end = Instant::now() + WAIT;
        while !m.at("pt/fleet").join(file).exists() {
            t.text();
            assert!(Instant::now() < end, "{}", t.text());
            std::thread::sleep(Duration::from_millis(5));
        }
        t
    };
    // The first while the pool restarts.
    for file in ["alone.json", "view.toml"] {
        let mut t = begun(file);
        t.keys("\x03");
        let text = t.shows("To try again: pooltime assistant");
        assert!(text.contains("All of it was undone"), "{text}");
        assert_eq!(t.ends(), Some(1));
        m.is_as_before(&before);
    }
    drop(begun("view.toml"));
    let record = fs::read_to_string(m.at("pt/fleet/alone.json")).unwrap();
    assert!(record.contains("between"), "{record}");
    let (ok, said) = m.run(&["fleet", "off", "--yes"]);
    assert!(ok, "{said}");
    m.is_as_before(&before);
}

/// A fleet that was joined after it was turned on keeps its machine, its view and its service.
#[test]
fn a_fleet_joined_since_stays() {
    let m = Mac::new(CLAUDE);
    m.start_pool();
    let config = fs::read(m.at("pt/config.toml")).unwrap();
    let mut t = m.assistant();
    t.shows("Turn it on? [Y/n]");
    t.keys("y\r");
    t.shows("Set up an assistant for shop");
    drop(t);
    for f in ["agent.toml", "view.toml"] {
        let f = m.at("pt/fleet").join(f);
        let text = fs::read_to_string(&f).unwrap();
        let ours = format!("https://127.0.0.1:{}", m.ports.split(',').next().unwrap());
        assert!(text.contains(&ours), "{}", f.display());
        fs::write(&f, text.replace(&ours, "https://127.0.0.1:9")).unwrap();
    }
    let read = || ["agent.toml", "view.toml"].map(|f| fs::read(m.at("pt/fleet").join(f)).unwrap());
    let theirs = read();
    let (ok, said) = m.run(&["fleet", "off", "--yes"]);
    assert!(
        ok && said.contains("This Mac joined another fleet since."),
        "{said}"
    );
    assert!(read() == theirs && m.running(AGENT));
    assert_eq!(fs::read(m.at("pt/config.toml")).unwrap(), config);
    assert_eq!(m.joined(), 0, "a token of the server here still works");
}

/// The process of `label` and those it started.
fn tree(m: &Mac, label: &str) -> Vec<String> {
    let first = fs::read_to_string(m.at("jobs").join(label)).unwrap();
    let mut all = vec![first.trim().to_owned()];
    let mut i = 0;
    while i < all.len() {
        let kids = Command::new("/usr/bin/pgrep")
            .args(["-P", &all[i]])
            .output()
            .unwrap();
        all.extend(
            String::from_utf8_lossy(&kids.stdout)
                .lines()
                .map(str::to_owned),
        );
        i += 1;
    }
    all
}

#[test]
fn a_service_that_does_not_start_leaves_all_as_it_was() {
    let m = Mac::new(CLAUDE);
    // A profile that has neither file yet.
    fs::remove_file(m.profile().join("settings.json")).unwrap();
    fs::remove_file(m.profile().join(".claude.json")).unwrap();
    m.start_pool();
    let before = m.theirs();
    // launchd takes no service of that name.
    script(
        &m.at("bin/claude"),
        "#!/bin/sh\necho '2.1.358 (Claude Code)'\n",
    );
    fs::write(m.at("jobs/refuse"), AGENT).unwrap();
    let mut t = m.assistant();
    t.shows("Turn it on? [Y/n]");
    t.keys("\r");
    let text = t.shows("To try again: pooltime assistant");
    assert!(
        text.contains("It didn't turn on: its background service didn't start."),
        "{text}"
    );
    assert!(
        text.contains("All of it was undone, and your pool runs as before."),
        "{text}"
    );
    assert_eq!(t.ends(), Some(1));
    m.is_as_before(&before);
}

#[test]
fn what_is_in_the_way_is_said_and_nothing_is_changed() {
    let m = Mac::new(CLAUDE);
    let all = || {
        let mut all = m.theirs();
        let fleet = fs::read_dir(m.at("pt/fleet"))
            .into_iter()
            .flatten()
            .flatten();
        all.extend(fleet.map(|e| (e.path(), (0, fs::read(e.path()).unwrap_or_default()))));
        all
    };
    let before = all();
    let says = |needle: &str| {
        let mut t = m.assistant();
        assert_eq!(t.ends(), Some(1));
        let text = t.text().replace('\n', " ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(text.contains(needle), "{needle:?}: {text}");
        assert_eq!(all(), before, "{needle}");
    };
    says("pooltime service install, then run pooltime assistant again.");
    m.start_pool();
    for port in m.ports.split(',') {
        let _taken = std::net::TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
        says(&format!("Another program uses port {port} on this Mac"));
    }
    script(
        &m.at("bin/claude"),
        "#!/bin/sh\necho '2.0.1 (Claude Code)'\n",
    );
    says("claude update, then run pooltime assistant again.");
    let file = m.profile().join(".claude.json");
    let text = fs::read(&file).unwrap();
    fs::write(&file, "{ // mine\n}").unwrap();
    let odd = m.theirs();
    let mut t = m.assistant();
    let said = t.shows("Correct that file");
    assert!(said.contains("is not valid JSON"), "{said}");
    assert_eq!(t.ends(), Some(1));
    assert_eq!(m.theirs(), odd);
    fs::write(&file, text).unwrap();
    // No terminal to say yes in, and a no.
    script(&m.at("bin/claude"), CLAUDE);
    let (ok, said) = m.run(&["assistant", "--ports", &m.ports]);
    assert!(!ok && said.contains("Nothing was changed"), "{said}");
    let mut t = m.assistant();
    t.shows("Turn it on? [Y/n]");
    t.keys("n\r");
    assert_eq!(t.ends(), Some(1));
    assert_eq!(all(), before);
    // It joined a fleet while the question stood.
    let mut t = m.assistant();
    t.shows("Turn it on? [Y/n]");
    let agent = m.at("pt/fleet/agent.toml");
    fs::create_dir_all(agent.parent().unwrap()).unwrap();
    fs::write(&agent, "token = \"x\"\n").unwrap();
    t.keys("y\r");
    t.shows("How to set both up:");
    assert_eq!(fs::read_to_string(&agent).unwrap(), "token = \"x\"\n");
    assert!(!m.at("pt/fleet/alone.json").exists());
}

#[test]
fn a_machine_that_is_in_a_fleet_sees_no_change() {
    let m = Mac::new(CLAUDE);
    m.start_pool();
    let fleet = m.at("pt/fleet");
    fs::create_dir_all(&fleet).unwrap();
    let config = fs::read_to_string(m.at("pt/config.toml")).unwrap();
    for (file, text) in [
        ("agent.toml", "token = \"x\"\n"),
        ("fleet.db", ""),
        ("../config.toml", ""),
    ] {
        let f = fleet.join(file);
        let text = match text {
            "" if file != "fleet.db" => format!("{config}\n[fleet]\nbind = \"0.0.0.0\"\n"),
            t => t.to_owned(),
        };
        fs::write(&f, &text).unwrap();
        let (ok, said) = m.run(&["assistant", "--ports", &m.ports]);
        assert!(
            !ok && said.contains("How to set both up:"),
            "{file}: {said}"
        );
        assert!(!said.contains("Turn it on"), "{said}");
        let (ok, said) = m.run(&["fleet", "off", "--yes"]);
        assert!(
            !ok && said.contains("Nothing to turn off"),
            "{file}: {said}"
        );
        assert_eq!(fs::read_to_string(&f).unwrap(), text, "{file}");
        assert!(!fleet.join("alone.json").exists());
        fs::remove_file(&f).unwrap();
        fs::write(m.at("pt/config.toml"), &config).unwrap();
    }
}
