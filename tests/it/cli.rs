use predicates::prelude::*;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[test]
fn version_flag_prints_name_and_version() {
    procs::assert(Command::new(env!("CARGO_BIN_EXE_pooltime")).arg("--version"))
        .success()
        .stdout(predicate::str::starts_with("pooltime "));
}

const BOOT_BUDGET: Duration = Duration::from_secs(10);

/// A `pooltime serve` command over a temp home (never the real `$HOME`).
fn serve_cmd(home: &TempDir, port: u16) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pooltime"));
    c.args(["serve", "--old-pool-stopped", "--port", &port.to_string()])
        .env("POOLTIME_HOME", home.path().join("pt"))
        .env("HOME", home.path())
        .env_remove("POOLTIME_PORT")
        .env_remove("POOLTIME_HOST")
        // Never a real desktop notification from a test daemon.
        .env("POOLTIME_ALERTS_NOTIFY", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    c
}

/// A running daemon, killed on drop.
struct Daemon {
    child: Child,
    port: u16,
    _home: TempDir,
}

impl Daemon {
    fn spawn(home: TempDir, port: u16) -> Daemon {
        let child = procs::spawn(serve_cmd(&home, port).stderr(Stdio::piped()));
        Daemon {
            child,
            port,
            _home: home,
        }
    }

    fn wait_healthy(&mut self) {
        let start = Instant::now();
        while start.elapsed() < BOOT_BUDGET {
            if let Some(st) = self.child.try_wait().unwrap() {
                panic!("daemon exited early: {st}");
            }
            if let Some((200, body)) = get_health(self.port) {
                assert!(body.contains(r#""service":"pooltime""#), "{body}");
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("daemon did not answer /health within {BOOT_BUDGET:?}");
    }

    fn sigterm(&self) {
        let st = procs::spawn(Command::new("kill").args(["-TERM", &self.child.id().to_string()]))
            .wait()
            .unwrap();
        assert!(st.success());
    }

    fn wait_exit(&mut self) -> std::process::ExitStatus {
        let start = Instant::now();
        while start.elapsed() < BOOT_BUDGET {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("daemon did not exit after SIGTERM");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn get_health(port: u16) -> Option<(u16, String)> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut raw = String::new();
    s.read_to_string(&mut raw).ok()?;
    let status = raw.split_whitespace().nth(1)?.parse().ok()?;
    let body = raw.split("\r\n\r\n").nth(1)?.to_string();
    Some((status, body))
}

#[test]
fn serve_boots_and_answers_health() {
    let mut d = Daemon::spawn(tempfile::tempdir().unwrap(), free_port());
    d.wait_healthy();
    d.sigterm();
    let st = d.wait_exit();
    assert_eq!(st.code(), Some(0), "graceful SIGTERM exits 0, got {st}");
}

#[test]
fn second_serve_on_same_port_says_already_running() {
    let mut first = Daemon::spawn(tempfile::tempdir().unwrap(), free_port());
    first.wait_healthy();
    let second_home = tempfile::tempdir().unwrap();
    let out = procs::output(&mut serve_cmd(&second_home, first.port));
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("already running"), "{err}");
    // The first daemon is unharmed.
    assert!(matches!(get_health(first.port), Some((200, _))));
}

// ---- Task 30: thin-client commands ------------------------------------------------------------

use crate::support;

use support::procs::{self, free_port};

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// Nothing listens on the discard port: an upstream base that can never reach the network.
const DEAD_UPSTREAM: &str = "http://127.0.0.1:9";

/// A temp `HOME` with a pooltime home under `pt/` and a `config.toml` pinning the port and
/// pointing every Anthropic URL at `upstream` (never the real network).
struct Home {
    dir: TempDir,
    port: u16,
}

impl Home {
    fn new() -> Home {
        Home::with_upstream(DEAD_UPSTREAM)
    }

    fn with_upstream(upstream: &str) -> Home {
        let h = Home {
            dir: tempfile::tempdir().unwrap(),
            port: free_port(),
        };
        std::fs::create_dir_all(h.pt()).unwrap();
        std::fs::write(
            h.pt().join("config.toml"),
            format!(
                "port = {port}\n\n[anthropic]\napi_base = \"{upstream}\"\n\
                 token_url = \"{upstream}/v1/oauth/token\"\nusage_refresh = false\n",
                port = h.port
            ),
        )
        .unwrap();
        h
    }

    fn pt(&self) -> PathBuf {
        self.dir.path().join("pt")
    }

    /// Environment for every child: nothing inherited but PATH/TMPDIR (so no stray `POOLTIME_*`,
    /// `SSH_TTY` or `DISPLAY`), the temp homes, and never a browser.
    fn env(&self, c: &mut Command) {
        c.env_clear()
            .envs(crate::support::procs::light())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TMPDIR", std::env::temp_dir())
            .env("HOME", self.dir.path())
            .env("POOLTIME_HOME", self.pt())
            .env("POOLTIME_NO_BROWSER", "1")
            // Never a real desktop notification from a test daemon.
            .env("POOLTIME_ALERTS_NOTIFY", "false");
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_pooltime"));
        c.args(args);
        self.env(&mut c);
        c
    }

    fn cli(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        procs::assert(&mut self.command(args))
    }

    fn serve(&self) -> Served {
        let mut child = procs::spawn(
            self.command(&["serve", "--old-pool-stopped"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        );
        let start = Instant::now();
        loop {
            if let Some(st) = child.try_wait().unwrap() {
                panic!("daemon exited early: {st}");
            }
            if let Some((200, _)) = get_health(self.port) {
                return Served(child);
            }
            assert!(start.elapsed() < BOOT_BUDGET, "daemon did not come up");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn mgmt_key(&self) -> String {
        std::fs::read_to_string(self.pt().join("run/mgmt.key"))
            .unwrap()
            .trim()
            .to_string()
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.pt().join("config.toml")).unwrap()
    }
}

/// A `pooltime serve` child, killed on drop.
struct Served(Child);

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn stdout_of(a: &assert_cmd::assert::Assert) -> String {
    String::from_utf8_lossy(&a.get_output().stdout).into_owned()
}

fn status_json(h: &Home) -> Value {
    let a = h.cli(&["status", "--json"]).success();
    serde_json::from_str(&stdout_of(&a)).unwrap()
}

/// `pooltime status | head -1`: no panic, nothing on standard error, and a shell's code for it.
#[test]
fn a_closed_pipe_ends_a_command_quietly() {
    let h = Home::new();
    let err = h.dir.path().join("err");
    // Writes until the pipe is closed for certain, then runs the command into it.
    let script = r#"trap "" PIPE
        { while (printf x) 2>/dev/null; do sleep 0.02; done
          "$0" "$@"; echo "code $?" >&2; } 2>"$ERR" | true"#;
    for (args, code) in [(&["server", "tokens"][..], 141), (&["--help"][..], 0)] {
        let mut sh = Command::new("sh");
        sh.args(["-c", script, env!("CARGO_BIN_EXE_pooltime")])
            .args(args)
            .env("ERR", &err)
            .env("HOME", h.dir.path())
            .env("POOLTIME_HOME", h.dir.path().join("pt"));
        procs::assert(&mut sh).success();
        let said = std::fs::read_to_string(&err).unwrap();
        assert_eq!(said, format!("code {code}\n"), "{args:?}");
    }
}

/// Bare `pooltime` says that the config isn't the one it goes by, and nothing quotes the file.
#[test]
fn a_broken_config_is_said_without_what_is_in_it() {
    let h = Home::new();
    let home = h.dir.path().join("broken");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "proxy_key = \"SEKRIT\n").unwrap();
    let run = |args: &[&str]| {
        let mut c = h.command(args);
        let out = procs::output(c.env("POOLTIME_HOME", &home));
        let text = [out.stdout, out.stderr].map(|b| String::from_utf8_lossy(&b).into_owned());
        text.concat()
    };
    for args in [
        &[][..],
        &["status"][..],
        &["doctor", "--no-version-check"][..],
    ] {
        let said = run(args);
        assert!(said.contains("line 1, column"), "{args:?}: {said}");
        assert!(!said.contains("SEKRIT"), "{args:?}: {said}");
    }
    // Commands that edit the file keep its comments, so they read it another way.
    for args in [
        &["server", "weights", "--set", "app=heavy"][..],
        &["server", "cleanup", "mini", "--set", "old_days=3"][..],
    ] {
        let said = run(args);
        assert!(said.contains("line 1, column"), "{args:?}: {said}");
        assert!(!said.contains("SEKRIT"), "{args:?}: {said}");
    }
}

/// What is missing names every way to give it, not only one.
#[test]
fn a_missing_choice_names_all_of_them() {
    let h = Home::new();
    for (args, want) in [
        (&["agent", "share"][..], "--server"),
        (&["agent", "trust"][..], "--all"),
        (&["server", "sync", "restore", "p"][..], "--deleted-since"),
    ] {
        h.cli(args)
            .failure()
            .code(2)
            .stderr(predicate::str::contains(want));
    }
}

#[test]
fn accounts_add_list_remove() {
    let h = Home::new();
    // Without a daemon the thin client says how to start one.
    h.cli(&["accounts", "add", "alpha"])
        .failure()
        .stderr(predicate::str::contains("pooltime serve"));

    let _d = h.serve();
    h.cli(&["accounts", "add", "alpha"])
        .success()
        .stdout(predicate::str::contains("alpha"));
    h.cli(&["accounts", "add", "alpha"])
        .failure()
        .stderr(predicate::str::contains("already exists"));
    h.cli(&["accounts", "add", "Bad Name"]).failure();

    let out = stdout_of(&h.cli(&["accounts", "list"]).success());
    assert!(out.contains("alpha"), "{out}");
    assert!(out.contains("anthropic"), "{out}");
    assert!(out.contains("needs_login"), "{out}");

    // Removing asks first; no answer means no. One that isn't there is no question.
    h.cli(&["accounts", "remove", "alpha"])
        .failure()
        .stdout(predicate::str::contains("Remove account 'alpha'"));
    h.cli(&["accounts", "remove", "nobody"])
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("no account 'nobody'"));
    assert!(stdout_of(&h.cli(&["accounts", "list"]).success()).contains("alpha"));

    h.cli(&["accounts", "remove", "alpha", "--yes"])
        .success()
        .stdout(predicate::str::contains("removed"));
    let out = stdout_of(&h.cli(&["accounts", "list"]).success());
    assert!(!out.contains("alpha"), "{out}");
    assert!(out.contains("no accounts"), "{out}");
    h.cli(&["accounts", "remove", "alpha", "--yes"])
        .failure()
        .stderr(predicate::str::contains("no account 'alpha'"));

    // `--email` without `--login` records the expected identity (shown in the list).
    h.cli(&["accounts", "add", "beta", "--email", "b@example.com"])
        .success();
    let out = stdout_of(&h.cli(&["accounts", "list"]).success());
    assert!(out.contains("b@example.com"), "{out}");
}

#[test]
fn accounts_set_bounds() {
    let h = Home::new();
    let _d = h.serve();
    h.cli(&["accounts", "add", "alpha"]).success();

    for bad in ["0", "10.5", "-1"] {
        h.cli(&["accounts", "set", "alpha", "--weight", bad])
            .failure()
            .stderr(predicate::str::contains(
                "weight must be a number between 0.1 and 10",
            ));
    }
    h.cli(&["accounts", "set", "alpha", "--priority", "-3"])
        .failure();
    h.cli(&["accounts", "set", "alpha"])
        .failure()
        .stderr(predicate::str::contains("priority"));
    h.cli(&["accounts", "set", "alpha", "--until", "2h"])
        .failure()
        .stderr(predicate::str::contains("until requires weight"));
    h.cli(&["accounts", "set", "nobody", "--weight", "2"])
        .failure()
        .stderr(predicate::str::contains("Unknown account"));

    h.cli(&[
        "accounts",
        "set",
        "alpha",
        "--priority",
        "3",
        "--weight",
        "2.5",
    ])
    .success();
    let a = &status_json(&h)["accounts"][0];
    assert_eq!(a["priority"], 3);
    assert_eq!(a["weight"].as_f64(), Some(2.5));

    // A timed override (relative duration) applies on top, then can be cleared.
    h.cli(&[
        "accounts", "set", "alpha", "--weight", "0.1", "--until", "2h",
    ])
    .success();
    let a = &status_json(&h)["accounts"][0];
    assert_eq!(a["weight"].as_f64(), Some(2.5));
    assert_eq!(a["effective_weight"].as_f64(), Some(0.1));
    h.cli(&["accounts", "set", "alpha", "--clear-override"])
        .success();
    let a = &status_json(&h)["accounts"][0];
    assert_eq!(a["effective_weight"].as_f64(), Some(2.5));
}

/// Seed an account with credentials and a usage snapshot (7-day window `util` used) before the
/// daemon starts, so `status` has something to show without any upstream call.
async fn seed_account(pt: &Path, name: &str, util: f64) {
    use pooltime::accounts::{
        AccountMeta, RateLimitSnapshot, Registry, StateBook, Window, WindowStatus,
    };
    let paths = pooltime::config::Paths::under(pt);
    paths.ensure().unwrap();
    let reg = Registry::load(&paths).unwrap();
    let meta = AccountMeta::new(
        name.parse().unwrap(),
        pooltime::providers::ProviderId::Anthropic,
    );
    reg.upsert(meta.clone()).unwrap();
    reg.write_creds(&meta.id, &support::creds("seed-access-SECRET", 3600))
        .unwrap();
    let store = std::sync::Arc::new(pooltime::store::Store::open(&paths.db).unwrap());
    let state = StateBook::load(store).unwrap();
    let now = time::OffsetDateTime::now_utc();
    let window = |key: &str, u: f64| Window {
        reset_synthetic: false,
        key: key.into(),
        model: None,
        status: WindowStatus::Allowed,
        utilization: u,
        reset: Some(now + time::Duration::days(2)),
    };
    state.replace_poll_snapshot(
        &meta.id,
        RateLimitSnapshot {
            unified_status: Some("allowed".into()),
            windows: vec![window("5h", 0.1), window("7d", util)],
            updated_at: now,
        },
        now,
    );
    state.flush().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_prints_7d_used() {
    let h = Home::new();
    seed_account(&h.pt(), "alpha", 0.4).await;
    seed_account(&h.pt(), "beta", 0.9).await;
    tokio::task::block_in_place(|| {
        let _d = h.serve();
        h.cli(&["accounts", "add", "gamma"]).success(); // never logged in

        let out = stdout_of(&h.cli(&["status"]).success());
        // Pool line: 2 of 3 ready; this week's use (no history yet: none) beside the rolling
        // headroom: 7-day usage 0.4 + 0.9 + 1.0 (gamma, never logged in: no headroom) = 2.3 of
        // 3 accounts, 0.7 left.
        // (No pace in the week's first hour.)
        let pool = out.lines().find(|l| l.starts_with("pool ")).unwrap();
        assert!(
            pool.starts_with("pool 2/3 ready · week 0.0 subs used"),
            "{out}"
        );
        assert!(pool.ends_with(" · 0.7 left now"), "{out}");
        assert!(out.contains("7D USED"), "{out}");
        let line = |name: &str| {
            out.lines()
                .find(|l| l.trim_start().starts_with(name))
                .unwrap_or_else(|| panic!("no row for {name} in\n{out}"))
                .to_string()
        };
        assert!(line("alpha").contains("40%"), "{out}");
        assert!(line("beta").contains("90%"), "{out}");
        assert!(line("gamma").contains("needs_login"), "{out}");
        assert!(out.contains("gamma needs login"), "{out}");
        assert!(!out.contains("SECRET"), "{out}");

        let v = status_json(&h);
        assert_eq!(v["pool"]["seven_day_left_total"].as_f64(), Some(0.7));
        assert_eq!(v["pool"]["seven_day_used_total"].as_f64(), Some(2.3));
    });
}

fn settings_of(p: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(p.join("settings.json")).unwrap()).unwrap()
}

#[test]
fn connect_disconnect_roundtrip_on_temp_profile() {
    let h = Home::new();
    let prof = h.dir.path().join(".claude-test");
    std::fs::create_dir_all(&prof).unwrap();
    let original = json!({"model": "opus", "env": {"KEEP": "1"}});
    std::fs::write(prof.join("settings.json"), original.to_string()).unwrap();

    // connect needs the pool running.
    h.cli(&["connect", "claude-test"])
        .failure()
        .stderr(predicate::str::contains("pooltime serve"));

    let d = h.serve();
    // No profile named: nothing is touched; the discovered ones are listed.
    h.cli(&["connect"])
        .failure()
        .stderr(predicate::str::contains("claude-test"));
    assert_eq!(settings_of(&prof), original);
    h.cli(&["connect", "nope"])
        .failure()
        .stderr(predicate::str::contains("unknown profile"));

    h.cli(&["connect", "claude-test"])
        .success()
        .stdout(predicate::str::contains("claude-test"));
    let s = settings_of(&prof);
    assert_eq!(
        s["env"]["ANTHROPIC_BASE_URL"],
        format!("http://127.0.0.1:{}", h.port)
    );
    assert_eq!(s["env"]["KEEP"], "1");
    assert!(h.config().contains(".claude-test"), "{}", h.config());

    h.cli(&["disconnect", "claude-test"]).success();
    assert_eq!(settings_of(&prof), original);
    assert!(!h.config().contains(".claude-test"));

    // Connected again, then disconnected (all connected profiles) with the pool down.
    h.cli(&["connect", "claude-test"]).success();
    drop(d);
    h.cli(&["disconnect"])
        .success()
        .stdout(predicate::str::contains("claude-test"));
    assert_eq!(settings_of(&prof), original);
    assert!(!h.config().contains(".claude-test"));
}

#[test]
fn connect_dot_claude_name_resolves_to_home_profile_not_cwd() {
    let h = Home::new();
    // The user's default profile ...
    let home_prof = h.dir.path().join(".claude");
    std::fs::create_dir_all(&home_prof).unwrap();
    std::fs::write(home_prof.join("settings.json"), r#"{"env":{}}"#).unwrap();
    // ... and a repository with its own (git-tracked) .claude/settings.json, used as the cwd.
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".claude")).unwrap();
    let repo_settings = repo.path().join(".claude/settings.json");
    let repo_bytes = br#"{"permissions":{"allow":["Bash(ls)"]}}"#;
    std::fs::write(&repo_settings, repo_bytes).unwrap();

    let _d = h.serve();
    let run = |args: &[&str]| {
        let mut c = h.command(args);
        c.current_dir(repo.path());
        procs::assert(&mut c)
    };
    run(&["connect", ".claude"])
        .success()
        .stdout(predicate::str::contains("default"));
    assert_eq!(std::fs::read(&repo_settings).unwrap(), repo_bytes);
    assert_eq!(
        settings_of(&home_prof)["env"]["ANTHROPIC_BASE_URL"],
        format!("http://127.0.0.1:{}", h.port)
    );

    // $HOME itself is never a profile dir (its .claude.json belongs to ~/.claude), even with a
    // settings.json in it.
    std::fs::write(h.dir.path().join("settings.json"), "{}").unwrap();
    run(&["connect", h.dir.path().to_str().unwrap()])
        .failure()
        .stderr(predicate::str::contains("home directory"));
    assert_eq!(
        std::fs::read_to_string(h.dir.path().join("settings.json")).unwrap(),
        "{}"
    );
    run(&["disconnect", "default"]).success();
    assert_eq!(std::fs::read(&repo_settings).unwrap(), repo_bytes);
}

#[test]
fn disconnect_falls_back_offline_when_port_is_not_pooltime() {
    let h = Home::new();
    let prof = h.dir.path().join(".claude-test");
    std::fs::create_dir_all(&prof).unwrap();
    let original = json!({"env": {"KEEP": "1"}});
    std::fs::write(prof.join("settings.json"), original.to_string()).unwrap();
    let d = h.serve();
    h.cli(&["connect", "claude-test"]).success();
    drop(d);

    // Something that accepts connections but never answers holds the port now.
    let squatter = TcpListener::bind(("127.0.0.1", h.port)).unwrap();
    h.cli(&["disconnect"])
        .success()
        .stderr(predicate::str::contains("gives no answer"))
        .stdout(predicate::str::contains("claude-test"));
    assert_eq!(settings_of(&prof), original);
    assert!(!h.config().contains(".claude-test"));
    drop(squatter);
}

const TOKEN_PATH: &str = "/v1/oauth/token";
const PROFILE_PATH: &str = "/api/oauth/profile";
const EMAIL: &str = "you@example.com";

async fn fake_signin_upstream() -> support::FakeAnthropic {
    use support::Reply;
    let fake = support::FakeAnthropic::start().await;
    fake.script(
        TOKEN_PATH,
        vec![Reply::json(
            200,
            &json!({
                "access_token": "signin-access-SECRET",
                "refresh_token": "signin-refresh-SECRET",
                "expires_in": 3600,
                "scope": "user:inference user:profile",
                "account": {"uuid": "uuid-1", "email_address": EMAIL},
                "organization": {"uuid": "org-1"}
            }),
        )],
    );
    fake.script(
        PROFILE_PATH,
        vec![Reply::json(
            200,
            &json!({
                "account": {"uuid": "uuid-1", "email": EMAIL},
                "organization": {"uuid": "org-1", "organization_type": "claude_max"}
            }),
        )],
    );
    fake
}

/// Run `pooltime <args>` headless (an SSH session): read stdout until the authorize URL appears,
/// paste `code#<state>`, confirm the binding, and return (exit success, all output, URL).
fn headless_login(h: &Home, args: &[&str]) -> (bool, String, String) {
    let mut child = procs::spawn(
        h.command(args)
            .env("SSH_TTY", "/dev/ttys999")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    // Watchdog: a regression that leaves the CLI waiting must fail the test, not hang the suite.
    let (done, watch) = std::sync::mpsc::channel::<()>();
    let pid = child.id().to_string();
    let watchdog = std::thread::spawn(move || {
        if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = watch.recv_timeout(LOGIN_WATCHDOG)
        {
            let _ = procs::spawn(Command::new("kill").args(["-KILL", &pid])).wait();
        }
    });
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut seen = String::new();
    let url = loop {
        let Some(line) = lines.next() else {
            let mut err = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut err)
                .unwrap();
            panic!("no authorize URL in:\n{seen}\nstderr:\n{err}");
        };
        let line = line.unwrap();
        seen.push_str(&line);
        seen.push('\n');
        if let Some(i) = line.find("http") {
            if line.contains("code_challenge") {
                break line[i..].trim().to_string();
            }
        }
    };
    let state = url
        .split(['?', '&'])
        .find_map(|kv| kv.strip_prefix("state="))
        .unwrap()
        .to_string();
    writeln!(stdin, "the-code#{state}").unwrap();
    writeln!(stdin, "y").unwrap();
    for line in lines {
        seen.push_str(&line.unwrap());
        seen.push('\n');
    }
    let st = child.wait().unwrap();
    let _ = done.send(());
    watchdog.join().unwrap();
    let mut err = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    seen.push_str(&err);
    (st.success(), seen, url)
}

/// How long a scripted login may run before the watchdog kills it.
const LOGIN_WATCHDOG: Duration = Duration::from_secs(30);

fn assert_signed_in(h: &Home, fake: &support::FakeAnthropic, ok: bool, out: &str, url: &str) {
    assert!(ok, "login failed:\n{out}");
    assert!(url.contains("login_hint=you%40example.com"), "{url}");
    assert!(out.contains(EMAIL), "{out}");
    assert!(
        !out.contains("SECRET"),
        "tokens must never be printed:\n{out}"
    );
    let tok = fake.requests_to(TOKEN_PATH);
    assert_eq!(tok.len(), 1);
    assert_eq!(tok[0].json()["code"], "the-code");
    let creds = std::fs::read_to_string(h.pt().join("accounts/work/credentials.json")).unwrap();
    assert!(creds.contains("signin-access-SECRET"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_headless_prints_url_and_accepts_code() {
    let fake = fake_signin_upstream().await;
    let h = Home::with_upstream(&fake.url());
    tokio::task::block_in_place(|| {
        let _d = h.serve();
        let (ok, out, url) = headless_login(&h, &["accounts", "login", "work", "--email", EMAIL]);
        assert_signed_in(&h, &fake, ok, &out, &url);
        let a = &status_json(&h)["accounts"][0];
        assert_eq!(a["id"], "work");
        assert_eq!(a["status"], "ready");
        assert_eq!(a["identity"]["email"], EMAIL);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_runs_in_process_without_daemon() {
    let fake = fake_signin_upstream().await;
    let h = Home::with_upstream(&fake.url());
    let (ok, out, url) = tokio::task::block_in_place(|| {
        headless_login(&h, &["accounts", "login", "work", "--email", EMAIL])
    });
    assert_signed_in(&h, &fake, ok, &out, &url);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spike_login_hint_reports_identity_and_saves_nothing() {
    let fake = fake_signin_upstream().await;
    let h = Home::with_upstream(&fake.url());
    let (ok, out, url) = tokio::task::block_in_place(|| {
        headless_login(&h, &["accounts", "login", "--spike-login-hint", EMAIL])
    });
    assert!(ok, "{out}");
    assert!(url.contains("login_hint=you%40example.com"), "{url}");
    assert!(out.contains(EMAIL) && out.contains("org-1"), "{out}");
    assert!(!out.contains("SECRET"), "{out}");
    let accounts = h.pt().join("accounts");
    assert!(
        !accounts.exists() || std::fs::read_dir(&accounts).unwrap().next().is_none(),
        "the spike must not save an account"
    );
}

#[test]
fn open_prints_dashboard_url() {
    let h = Home::new();
    h.cli(&["open"])
        .failure()
        .stderr(predicate::str::contains("pooltime serve"));
    let _d = h.serve();
    let out = stdout_of(&h.cli(&["open"]).success());
    assert_eq!(
        out.trim(),
        format!("http://127.0.0.1:{}/?k={}", h.port, h.mgmt_key())
    );
}

#[test]
fn logs_filters_by_request_id() {
    let h = Home::new();
    let logs = h.pt().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("pooltime.log.2026-11-06"),
        concat!(
            r#"{"timestamp":"2026-11-06T10:00:00Z","level":"INFO","fields":{"message":"older","request_id":"req_a"},"target":"pooltime"}"#,
            "\n"
        ),
    )
    .unwrap();
    std::fs::write(
        logs.join("pooltime.log.2026-11-07"),
        concat!(
            r#"{"timestamp":"2026-11-07T10:00:00Z","level":"INFO","fields":{"message":"hello"},"target":"pooltime","span":{"request_id":"req_b","name":"request"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-07T10:00:01Z","level":"WARN","fields":{"message":"other","request_id":"req_c"},"target":"pooltime"}"#,
            "\n",
            "not json at all\n"
        ),
    )
    .unwrap();

    let all = stdout_of(&h.cli(&["logs"]).success());
    let older = all.find("older").expect("older line");
    let hello = all.find("hello").expect("hello line");
    assert!(older < hello, "files are read oldest first:\n{all}");
    assert!(
        all.contains("other") && all.contains("not json at all"),
        "{all}"
    );

    let one = stdout_of(&h.cli(&["logs", "--request", "req_b"]).success());
    assert!(one.contains("hello"), "{one}");
    assert!(!one.contains("older") && !one.contains("other"), "{one}");

    let raw = stdout_of(&h.cli(&["logs", "--request", "req_c", "--json"]).success());
    let v: Value = serde_json::from_str(raw.trim()).unwrap();
    assert_eq!(v["fields"]["message"], "other");
}

#[test]
fn logs_request_prints_the_journaled_attempt_chain() {
    let h = Home::new();
    let _d = h.serve();
    // An unknown endpoint is journaled (no upstream involved).
    let addr = SocketAddr::from(([127, 0, 0, 1], h.port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(b"GET /v1/nope?state=not-to-be-logged HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    assert!(raw.starts_with("HTTP/1.1 404"), "{raw}");
    let id = raw
        .split("\r\n")
        .find_map(|l| l.strip_prefix("x-pooltime-request-id: "))
        .expect("request id header")
        .to_string();

    // Straight after the response: the row may still sit in the store writer's queue, and the
    // server flushes it before answering 404 (no retry loop here).
    let out = stdout_of(&h.cli(&["logs", "--request", &id]).success());
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with(&id), "{out}");
    assert!(
        lines[0].contains("error") && lines[0].contains("reason=unknown_path"),
        "{out}"
    );
    assert!(
        lines[0].contains("/v1/nope") && !out.contains("not-to-be-logged"),
        "{out}"
    );
    assert_eq!(lines[1], "  (no upstream attempt)", "{out}");

    let json = stdout_of(&h.cli(&["logs", "--request", &id, "--json"]).success());
    let v: Value = serde_json::from_str(json.trim()).unwrap();
    assert_eq!(v["request"]["path"], "/v1/nope");

    h.cli(&["logs", "--request", "req_unknownunknownunkn"])
        .code(1)
        .stderr(predicate::str::contains("no journal entry"));
}

#[test]
fn statusline_reads_the_daemons_cache() {
    let h = Home::new();
    // No daemon, no cache: `pool down`, exit 0, for both forms.
    let out = stdout_of(&h.cli(&["statusline"]).success());
    assert_eq!(out, "pool down\n");
    let out = stdout_of(&h.cli(&["statusline", "--wrap", "nope"]).success());
    assert_eq!(out, "pool down\n");

    let cache = h.pt().join("run/status-cache.json");
    {
        let _d = h.serve();
        let start = Instant::now();
        while !cache.exists() {
            assert!(start.elapsed() < BOOT_BUDGET, "no status cache written");
            std::thread::sleep(Duration::from_millis(20));
        }
        let v: Value = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        assert_eq!(v["port"], h.port);
        assert!(
            v["written_at"].is_i64() && v["counts"]["erroring"] == 0,
            "{v}"
        );
        let out = stdout_of(&h.cli(&["statusline"]).success());
        assert_eq!(out, "pool 0/0\n");
        // A profile without a snapshot: the segment alone.
        let out = stdout_of(&h.cli(&["statusline", "--wrap", "claude-work"]).success());
        assert_eq!(out, "pool 0/0\n");
    }
}

#[test]
fn installed_wrapper_finds_its_pool_without_pooltime_home() {
    let h = Home::new();
    let dir = h.dir.path().join(".claude-work");
    std::fs::create_dir_all(&dir).unwrap();
    let original = json!({"type": "command", "command": "printf orig", "padding": 1});
    let settings = dir.join("settings.json");
    std::fs::write(&settings, json!({"statusLine": original}).to_string()).unwrap();
    let _d = h.serve();
    let cache = h.pt().join("run/status-cache.json");
    let start = Instant::now();
    while !cache.exists() {
        assert!(start.elapsed() < BOOT_BUDGET, "no status cache written");
        std::thread::sleep(Duration::from_millis(20));
    }
    h.cli(&["connect", "--statusline", "claude-work"]).success();
    let s: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(s["statusLine"]["padding"], 1);
    let command = s["statusLine"]["command"].as_str().unwrap().to_string();

    // Claude Code's environment: no POOLTIME_HOME (the data dir is not ~/.pooltime here).
    let mut sh = Command::new("sh");
    sh.args(["-c", &command])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", h.dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = procs::spawn(&mut sh);
    child.stdin.take().unwrap().write_all(b"{}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "orig · pool 0/0");

    h.cli(&["disconnect", "claude-work"]).success();
    let s: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(s["statusLine"], original);
}

/// A session under launchd has no locale, and bash then cuts `${bar:0:1}` inside a character.
#[test]
fn statusline_scripts_get_a_utf8_locale_when_the_session_has_none() {
    let h = Home::new();
    let repo = h.dir.path().join("repo");
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::write(
        repo.join("line.sh"),
        "full='████'; empty='░░░░'; echo \"${full:0:1}${empty:0:3}\"\n",
    )
    .unwrap();
    let line = json!({"statusLine": {"type": "command", "command": "bash \"$CLAUDE_PROJECT_DIR/line.sh\""}});
    std::fs::write(repo.join(".claude/settings.json"), line.to_string()).unwrap();
    let run = |locale: Option<(&str, &str)>| {
        let mut c = h.command(&["statusline", "--project"]);
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", h.dir.path())
            .env("CLAUDE_PROJECT_DIR", &repo)
            .envs(locale)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = procs::spawn(&mut c);
        child.stdin.take().unwrap().write_all(b"{}").unwrap();
        child.wait_with_output().unwrap().stdout
    };
    assert_eq!(String::from_utf8_lossy(&run(None)), "█░░░\n");
    // A locale somebody chose stays: the script cuts bytes, as they asked.
    assert_ne!(run(Some(("LC_ALL", "C"))), "█░░░\n".as_bytes());
}

/// Run `args` in `h` with `input` on stdin; (success, stdout, stderr).
fn cli_with_input(h: &Home, args: &[&str], input: &str) -> (bool, String, String) {
    let mut child = procs::spawn(
        h.command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    // The command may exit before reading (that is the point of some tests).
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A raw `GET path` to `port` with these headers; the status code.
fn raw_get(port: u16, path: &str, headers: &[(&str, &str)]) -> u16 {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut req = format!("GET {path} HTTP/1.1\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
    let mut buf = String::new();
    let _ = s.read_to_string(&mut buf);
    buf.split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0)
}

/// The pool machine's remote admin key, through the pipe `remote-admin key` insists on.
fn remote_admin_key(host: &Home) -> String {
    let out = stdout_of(&host.cli(&["remote-admin", "key"]).success());
    out.trim().to_string()
}

#[test]
fn a_pool_on_another_machine_is_managed_with_its_remote_admin_key() {
    let host = Home::new();
    let _d = host.serve();
    host.cli(&["accounts", "add", "alpha"]).success();
    host.cli(&["accounts", "add", "beta"]).success();
    let url = format!("http://127.0.0.1:{}", host.port);

    // Off until enabled: `key` says so, and no key works.
    host.cli(&["remote-admin", "key"])
        .failure()
        .stderr(predicate::str::contains("remote-admin enable"));
    host.cli(&["remote-admin", "enable"])
        .success()
        .stdout(predicate::str::contains("FULL admin"))
        .stdout(predicate::str::contains("loopback is always trusted"))
        .stdout(predicate::str::contains("WARNING").not());
    let key = remote_admin_key(&host);
    assert_eq!(key.len(), 64);
    host.cli(&["remote-admin", "status"])
        .success()
        .stdout(predicate::str::contains("on, for private LAN"));

    // The laptop: no pool of its own.
    let laptop = Home::new();
    let key_file = laptop.dir.path().join("key");
    std::fs::write(&key_file, format!("{key}\n")).unwrap();
    laptop
        .cli(&["pool", "use-remote", &url, "--key-file", "/nonexistent"])
        .failure();
    std::fs::write(laptop.dir.path().join("bad"), "0".repeat(64)).unwrap();
    laptop
        .cli(&[
            "pool",
            "use-remote",
            &url,
            "--key-file",
            laptop.dir.path().join("bad").to_str().unwrap(),
        ])
        .failure()
        .stderr(predicate::str::contains(
            "refused this machine's remote admin key",
        ));
    let (ok, out, err) = cli_with_input(
        &laptop,
        &["pool", "use-remote", &url, "--key-file", "-"],
        &format!("{key}\n"),
    );
    assert!(ok, "{out}{err}");
    assert!(!out.contains(&key) && !err.contains(&key), "never printed");
    let saved = laptop.pt().join("remote-pool.toml");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Management commands now go to the host's pool.
    let out = stdout_of(&laptop.cli(&["accounts", "list"]).success());
    assert!(out.contains("alpha") && out.contains("beta"), "{out}");
    laptop
        .cli(&["pool", "show"])
        .success()
        .stdout(predicate::str::contains(format!("the pool at {url}")));
    let code = stdout_of(&laptop.cli(&["unlock"]).success());
    assert_eq!(code.trim().len(), 9, "{code}");
    // The dashboard trades a one-time code for its session, once.
    let local_host = format!("127.0.0.1:{}", host.port);
    let with_code = format!("/?code={}", code.trim());
    assert_eq!(
        raw_get(host.port, &with_code, &[("Host", &local_host)]),
        303
    );
    assert_eq!(
        raw_get(host.port, &with_code, &[("Host", &local_host)]),
        200
    );
    // `open`: a code in the URL (never the key), and how to tunnel to the dashboard.
    let a = laptop.cli(&["open"]).success();
    let (out, err) = (
        stdout_of(&a),
        String::from_utf8_lossy(&a.get_output().stderr).into_owned(),
    );
    assert!(out.contains("/?code=") && !out.contains(&key), "{out}");
    assert!(err.contains("ssh -N -L"), "{err}");
    laptop
        .cli(&["accounts", "set", "beta", "--weight", "2"])
        .success();
    laptop
        .cli(&["accounts", "remove", "alpha", "--yes"])
        .success()
        .stdout(predicate::str::contains("removed account 'alpha'"));
    assert!(!stdout_of(&host.cli(&["accounts", "list"]).success()).contains("alpha"));
    let out = stdout_of(&laptop.cli(&[]).success());
    assert!(
        out.contains("managed from here (remote admin key)"),
        "{out}"
    );
    assert!(
        out.contains(&format!("{url} (another machine): up")),
        "{out}"
    );
    assert!(out.contains("0 of 1 accounts ready"), "{out}");
    assert!(out.contains("beta needs login"), "alerts: {out}");
    assert!(out.contains("run `pooltime --help` for commands"), "{out}");

    // The Host guard lets the key through under a foreign name, never a browser or no key.
    let bearer = format!("Bearer {key}");
    let session = "/api/v1/session";
    assert_eq!(
        raw_get(host.port, session, &[("Host", "pool-host:3460")]),
        403
    );
    let named = [
        ("Host", "pool-host:3460"),
        ("Authorization", bearer.as_str()),
    ];
    assert_eq!(raw_get(host.port, session, &named), 200);
    let browser = [
        ("Host", "pool-host:3460"),
        ("Authorization", bearer.as_str()),
        ("Origin", "http://pool-host:3460"),
    ];
    assert_eq!(raw_get(host.port, session, &browser), 403);
    assert_eq!(raw_get(host.port, "/", &named), 403, "not the dashboard");

    // Questions name the pool they act on.
    let (ok, out, _) = cli_with_input(&laptop, &["accounts", "remove", "beta"], "n\n");
    assert!(!ok);
    assert!(
        out.contains(&format!(
            "Remove account 'beta' and its saved credentials from the pool at {url}?"
        )),
        "{out}"
    );
    let (_, out, _) = cli_with_input(&host, &["accounts", "remove", "beta"], "n\n");
    assert!(
        out.contains(&format!(
            "from this machine's pool (127.0.0.1:{})?",
            host.port
        )),
        "{out}"
    );

    // A rotated key: refused before any question, with the way to fix it.
    host.cli(&["remote-admin", "enable", "--rotate"]).success();
    let (ok, out, err) = cli_with_input(&laptop, &["accounts", "remove", "beta"], "y\n");
    assert!(!ok);
    assert!(!out.contains("Remove account"), "asked first: {out}");
    assert!(
        err.contains("refused this machine's remote admin key"),
        "{err}"
    );
    assert!(err.contains("pooltime pool use-remote"), "{err}");
    assert!(stdout_of(&host.cli(&["accounts", "list"]).success()).contains("beta"));

    // Disabled: the key is not accepted at all, under any name.
    let key2 = remote_admin_key(&host);
    host.cli(&["remote-admin", "disable"]).success();
    let named = [
        ("Host", "pool-host:3460"),
        ("Authorization", &*format!("Bearer {key2}")),
    ];
    assert_eq!(raw_get(host.port, session, &named), 403);
    let loopback = [
        ("Host", &*format!("127.0.0.1:{}", host.port)),
        ("Authorization", &*format!("Bearer {key2}")),
    ];
    assert_eq!(raw_get(host.port, session, &loopback), 401);

    laptop
        .cli(&["pool", "forget-remote"])
        .success()
        .stdout(predicate::str::contains("forgot"));
    assert!(!saved.exists());
}

/// Through a relay (a pool answers here, but not this machine's), `accounts
/// remove` once asked "Remove account ...?" and only then failed. It must fail first, and say why.
#[test]
fn a_pool_that_refuses_this_machines_key_fails_before_any_question() {
    let host = Home::new();
    let _d = host.serve();
    host.cli(&["accounts", "add", "alpha"]).success();
    // The "laptop" probes the host's port (as through the relay) but has no key of its own.
    let laptop = Home::new();
    std::fs::write(
        laptop.pt().join("config.toml"),
        format!("port = {}\n", host.port),
    )
    .unwrap();
    let (ok, out, err) = cli_with_input(&laptop, &["accounts", "remove", "alpha"], "y\n");
    assert!(!ok);
    assert!(!out.contains("Remove account"), "asked first: {out}");
    assert!(err.contains("management key"), "{err}");
    assert!(
        err.contains("remote-admin enable"),
        "says how to fix it: {err}"
    );
    assert!(
        !err.contains("Authorization: Bearer"),
        "not the raw 401: {err}"
    );
    assert!(stdout_of(&host.cli(&["accounts", "list"]).success()).contains("alpha"));
    // A stale key too (a pool restarted elsewhere): still before the question.
    std::fs::create_dir_all(laptop.pt().join("run")).unwrap();
    std::fs::write(laptop.pt().join("run/mgmt.key"), "ab".repeat(32)).unwrap();
    let (ok, out, _) = cli_with_input(&laptop, &["accounts", "remove", "alpha"], "y\n");
    assert!(!ok && !out.contains("Remove account"), "{out}");
}

/// `pool use-remote --ssh HOST` fetches the key with `ssh HOST pooltime remote-admin key` and
/// never shows it (a fake `ssh` stands in for the real one).
#[test]
fn use_remote_over_ssh_never_shows_the_key() {
    let host = Home::new();
    let _d = host.serve();
    host.cli(&["remote-admin", "enable"]).success();
    let key = remote_admin_key(&host);
    let laptop = Home::new();
    let bin = laptop.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let args = laptop.dir.path().join("ssh-args");
    let script = bin.join("ssh");
    crate::support::scripts::script(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho {key}\n",
            args.display()
        ),
    );
    let url = format!("http://127.0.0.1:{}", host.port);
    let mut c = laptop.command(&["pool", "use-remote", &url, "--ssh", "pool-host"]);
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    c.env("PATH", path);
    let a = procs::assert(&mut c).success();
    let out = String::from_utf8_lossy(&a.get_output().stdout).into_owned();
    let err = String::from_utf8_lossy(&a.get_output().stderr).into_owned();
    assert!(!out.contains(&key) && !err.contains(&key), "{out}{err}");
    assert_eq!(
        std::fs::read_to_string(&args).unwrap(),
        "-T\n--\npool-host\npooltime remote-admin key\n"
    );
    assert!(stdout_of(&laptop.cli(&["accounts", "list"]).success()).contains("no accounts"));
    // An option-looking host is refused before anything runs.
    laptop
        .cli(&["pool", "use-remote", &url, "--ssh", "-oProxyCommand=x"])
        .failure();
    // Neither source: refused by the parser.
    laptop.cli(&["pool", "use-remote", &url]).failure();
}

/// A broken `remote-pool.toml` never blocks managing the pool that runs here.
#[test]
fn a_broken_remote_pool_file_falls_back_to_this_machines_pool() {
    let h = Home::new();
    let _d = h.serve();
    h.cli(&["accounts", "add", "alpha"]).success();
    std::fs::write(
        h.pt().join("remote-pool.toml"),
        "url = \"x\"\nkey = \"short\"\n",
    )
    .unwrap();
    let a = h.cli(&["accounts", "list"]).success();
    assert!(stdout_of(&a).contains("alpha"));
    let err = String::from_utf8_lossy(&a.get_output().stderr).into_owned();
    assert!(err.contains("ignoring the remote pool"), "{err}");
    assert!(!err.contains("short"), "never quotes the file: {err}");
}

/// A pool answering here that fails the key check (not a refusal) is retried, and the switch to
/// the remote pool is said, not silent.
#[test]
fn a_failed_local_key_check_is_retried_and_the_switch_is_announced() {
    let host = Home::new();
    let _d = host.serve();
    host.cli(&["remote-admin", "enable"]).success();
    let key = remote_admin_key(&host);
    // A "pool" here whose /health says pooltime and whose API fails with 500.
    let fake = TcpListener::bind("127.0.0.1:0").unwrap();
    let fake_port = fake.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = hits.clone();
    std::thread::spawn(move || {
        for s in fake.incoming() {
            let Ok(mut s) = s else { continue };
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let (status, body) = if req.starts_with("GET /health") {
                (
                    "200 OK",
                    r#"{"service":"pooltime","status":"ok","version":"0","accounts":0,"available":0}"#,
                )
            } else {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ("500 Internal Server Error", "{}")
            };
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let laptop = Home::new();
    std::fs::write(
        laptop.pt().join("config.toml"),
        format!("port = {fake_port}\n"),
    )
    .unwrap();
    std::fs::create_dir_all(laptop.pt().join("run")).unwrap();
    std::fs::write(laptop.pt().join("run/mgmt.key"), "ab".repeat(32)).unwrap();
    let url = format!("http://127.0.0.1:{}", host.port);
    let (ok, _, err) = cli_with_input(
        &laptop,
        &["pool", "use-remote", &url, "--key-file", "-"],
        &format!("{key}\n"),
    );
    assert!(ok, "{err}");
    let a = laptop.cli(&["accounts", "list"]).success();
    let err = String::from_utf8_lossy(&a.get_output().stderr).into_owned();
    assert!(
        err.contains(&format!(
            "did not answer the key check; using the pool at {url}"
        )),
        "{err}"
    );
    assert!(
        hits.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "retried once"
    );
}

#[test]
fn enable_with_any_warns_that_this_machines_key_counts_from_anywhere() {
    let host = Home::new();
    host.cli(&["remote-admin", "enable", "--allow-from", "any"])
        .success()
        .stdout(predicate::str::contains("WARNING: --allow-from any"))
        .stdout(predicate::str::contains("this machine's own key"))
        .stdout(predicate::str::contains("any internet address"));
    host.cli(&["remote-admin", "enable", "--allow-from", "private"])
        .success()
        .stdout(predicate::str::contains("WARNING").not());
}

/// A pool with a fleet server inside it (`[fleet]`), and that server's URL.
fn home_with_fleet(upstream: &str) -> (Home, String) {
    let h = Home::with_upstream(upstream);
    let port = free_port();
    let cfg =
        h.config() + &format!("\n[fleet]\nenabled = true\nbind = \"127.0.0.1\"\nport = {port}\n");
    std::fs::write(h.pt().join("config.toml"), cfg).unwrap();
    (h, format!("https://127.0.0.1:{port}"))
}

/// The relay a fleet machine's agent serves, as its profiles name it.
const RELAY: &str = "http://127.0.0.1:3466";

/// Point the Claude Code profile in `m`'s `name` folder at the pool at `url`.
fn point_profile(m: &Home, name: &str, url: &str) {
    let dir = m.dir.path().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let settings = json!({"env": {"ANTHROPIC_BASE_URL": url, "ANTHROPIC_AUTH_TOKEN": "t"}});
    std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
}

/// List the profile in `m`'s `name` folder as one of the pool on `m`.
fn own_profile(m: &Home, id: &str, name: &str) {
    let dir = m.dir.path().join(name);
    let cfg = m.config()
        + &format!(
            "\n[[profiles]]\nid = \"{id}\"\nsettings_dir = \"{}\"\n",
            dir.display()
        );
    std::fs::write(m.pt().join("config.toml"), cfg).unwrap();
}

/// A fleet machine: its agent is on `agent_server`, its profiles use the agent's relay, and it
/// has a view of `host`'s fleet server. `pool_port`: where it looks for a pool of its own.
fn fleet_machine(host: &Home, admin: bool, agent_server: &str, pool_port: u16) -> Home {
    let m = Home::new();
    std::fs::write(m.pt().join("config.toml"), format!("port = {pool_port}\n")).unwrap();
    let mut add = vec!["server", "add-view", "desk"];
    if admin {
        add.push("--admin");
    }
    let code = stdout_of(&host.cli(&add).success());
    m.cli(&["view", "join", code.trim()]).success();
    // No terminal to draw on: said, with what works there.
    m.cli(&["view"])
        .failure()
        .stderr(predicate::str::contains("the view needs a terminal"));
    std::fs::write(
        m.pt().join("fleet/agent.toml"),
        format!(
            "server = \"{agent_server}\"\ntoken = \"t\"\nmachine = \"mini\"\ncert = \"none.pem\"\n"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(m.pt().join("run")).unwrap();
    // A key of a pool that ran here once, or (not an admin's machine) none.
    if admin {
        std::fs::write(m.pt().join("run/mgmt.key"), "ab".repeat(32)).unwrap();
    }
    point_profile(&m, ".claude", RELAY);
    let records = json!({"profiles": [
        {"id": "default", "settings_dir": m.dir.path().join(".claude"), "base_url": RELAY}
    ]});
    std::fs::write(m.pt().join("run/remote-profiles.json"), records.to_string()).unwrap();
    m
}

/// Issue 436: the profiles use the pool in the fleet server (through the agent's relay) and this
/// machine has an admin view of that server, so `accounts login` signs in there, whether a
/// tunnel to a pool answers on this machine's pool port or nothing does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_goes_to_the_fleet_servers_pool_with_an_admin_view() {
    for tunnel in [true, false] {
        let fake = fake_signin_upstream().await;
        tokio::task::block_in_place(|| {
            let (host, server) = home_with_fleet(&fake.url());
            let _d = host.serve();
            let port = if tunnel { host.port } else { free_port() };
            let m = fleet_machine(&host, true, &server, port);
            // `agent join` leaves the entry of a profile that was on a pool here before.
            own_profile(&m, "default", ".claude");
            let args = ["accounts", "login", "work", "--email", EMAIL];
            let (ok, out, url) = headless_login(&m, &args);
            assert_signed_in(&host, &fake, ok, &out, &url);
            assert!(out.contains("pooltime view login"), "says where: {out}");
            assert!(!m.pt().join("accounts/work").exists(), "nothing made here");

            // The sign-in callback would listen on the server's machine.
            let (ok, _, err) =
                cli_with_input(&m, &[&args[..], &["--mode", "callback"]].concat(), "");
            assert!(!ok);
            assert!(err.contains("--mode paste"), "{err}");

            // `relogin` picks the accounts of the same pool.
            let (ok, out, err) = cli_with_input(&m, &["accounts", "relogin", "--dead"], "");
            assert!(ok, "{out}{err}");
            assert!(out.contains("no accounts to re-login"), "{out}");
            assert!(err.contains("the pool in the fleet server"), "{err}");
        });
    }
}

/// A machine with a pool of its own too (a profile is on it): which pool an account belongs to
/// isn't certain, so nothing is signed in while its own pool is down. Where the profiles point
/// now counts, not the record of the remote ones, which can be out of date.
#[test]
fn login_never_picks_the_fleets_pool_on_a_machine_with_its_own() {
    let (host, server) = home_with_fleet(DEAD_UPSTREAM);
    let _d = host.serve();
    // Another profile is on the pool here; the recorded one is back on it; or that one is, and
    // only its settings say so.
    for (id, name, listed) in [
        ("claude-own", ".claude-own", true),
        ("default", ".claude", true),
        ("default", ".claude", false),
    ] {
        let m = fleet_machine(&host, true, &server, free_port());
        point_profile(&m, name, "http://127.0.0.1:3460");
        if listed {
            own_profile(&m, id, name);
        }
        for args in [
            &["accounts", "login", "work"][..],
            &["accounts", "relogin", "--dead"],
        ] {
            let (ok, out, err) = cli_with_input(&m, args, "");
            assert!(!ok, "{out}{err}");
            assert!(err.contains("no pool runs on this machine"), "{err}");
        }
        host.cli(&["server", "revoke", "desk"]).success();
    }
    let out = stdout_of(&host.cli(&["accounts", "list"]).success());
    assert!(out.contains("no accounts"), "{out}");
}

/// `pooltime keys` on a machine that has only an admin view: the fleet's pool, also when a profile
/// uses a gateway elsewhere or none does; never while one uses a pool on this machine.
#[test]
fn keys_go_through_the_admin_view_whatever_other_gateway_a_profile_uses() {
    let (host, server) = home_with_fleet(DEAD_UPSTREAM);
    let _d = host.serve();
    let m = fleet_machine(&host, true, &server, free_port());
    for (i, url) in [None, Some("https://gateway.example.com")]
        .into_iter()
        .enumerate()
    {
        if let Some(url) = url {
            point_profile(&m, ".claude", url);
        }
        let name = format!("ci-{i}");
        let (ok, out, err) = cli_with_input(&m, &["keys", "add", &name], "");
        assert!(ok, "{out}{err}");
        assert!(
            out.starts_with("ptc_") && out.trim().len() == 68,
            "only the key"
        );
        assert!(err.contains("the pool in the fleet server"), "{err}");
        let (ok, out, err) = cli_with_input(&m, &["keys", "list"], "");
        assert!(ok && out.contains(&name), "{out}{err}");
        let (ok, out, err) = cli_with_input(&m, &["keys", "remove", &name, "--yes"], "");
        assert!(ok, "{out}{err}");
    }
    // Not a fleet machine at all: only the view.
    let bare = fleet_machine(&host, true, &server, free_port());
    for f in ["fleet/agent.toml", "run/remote-profiles.json"] {
        std::fs::remove_file(bare.pt().join(f)).unwrap();
    }
    let (ok, out, err) = cli_with_input(&bare, &["keys", "list"], "");
    assert!(ok && out.contains("no client keys"), "{out}{err}");
    let refused = |m: &Home, why: &str| {
        let (ok, out, err) = cli_with_input(m, &["keys", "add", "ci"], "");
        assert!(!ok && out.is_empty(), "{err}");
        assert!(err.contains(why), "{err}");
    };
    point_profile(&m, ".claude", "http://127.0.0.1:3460");
    refused(&m, "uses another one, at http://127.0.0.1:3460");
    // The relay leads to another fleet server than the view's.
    let other = fleet_machine(&host, true, "https://fleet.example.com:3470", free_port());
    refused(&other, "uses another one, at http://127.0.0.1:");
    // A view that is no admin's.
    let plain = fleet_machine(&host, false, &server, free_port());
    refused(&plain, "can't manage client keys through the fleet server");
    let out = stdout_of(&host.cli(&["keys", "list"]).success());
    assert!(out.contains("no client keys"), "{out}");
}

/// The right fleet server, but it can't be used: say why, not only what to set up.
#[test]
fn login_says_why_the_fleet_server_was_no_use() {
    let (host, server) = home_with_fleet(DEAD_UPSTREAM);
    let served = host.serve();
    let m = fleet_machine(&host, true, &server, free_port());
    drop(served);
    let (ok, out, err) = cli_with_input(&m, &["accounts", "login", "work"], "");
    assert!(!ok, "{out}{err}");
    assert!(
        err.contains(&format!(
            "can't sign in through the fleet server at {server}"
        )),
        "{err}"
    );
}

/// Without a view that is an admin of the server this machine's inference goes to, `accounts
/// login` only says what to run, and never names this machine as the other one.
#[test]
fn a_refused_login_points_at_the_view_and_never_at_loopback() {
    let (host, server) = home_with_fleet(DEAD_UPSTREAM);
    let _d = host.serve();
    let elsewhere = "https://fleet.example.com:3470";
    for (admin, agent_server) in [(false, server.as_str()), (true, elsewhere)] {
        for port in [host.port, free_port()] {
            let m = fleet_machine(&host, admin, agent_server, port);
            let (ok, out, err) = cli_with_input(&m, &["accounts", "login", "work"], "");
            assert!(!ok, "{out}{err}");
            assert!(err.contains("`pooltime view login NAME`"), "{err}");
            assert!(err.contains("pooltime server promote desk"), "{err}");
            assert!(
                err.contains("pool use-remote http://<pool-host>:3460 --ssh <pool-host>"),
                "{err}"
            );
            assert!(!err.contains("--ssh 127.0.0.1"), "{err}");
            // The right server, but no admin view: the server's own reason.
            assert_eq!(err.contains("needs a admin token"), !admin, "{err}");
            host.cli(&["server", "revoke", "desk"]).success();
        }
    }
    let out = stdout_of(&host.cli(&["accounts", "list"]).success());
    assert!(out.contains("no accounts"), "{out}");
}

/// The ids in `h`'s record of profiles pointed at a remote pool.
fn recorded_ids(h: &Home) -> Vec<String> {
    let Ok(text) = std::fs::read(h.pt().join("run/remote-profiles.json")) else {
        return Vec::new();
    };
    let v: Value = serde_json::from_slice(&text).unwrap();
    let ids = v["profiles"].as_array().unwrap().iter();
    ids.map(|p| p["id"].as_str().unwrap().to_string()).collect()
}

/// Issue 441: one profile that can't be moved doesn't keep the record of the ones that were.
#[test]
fn a_moved_profile_loses_its_remote_record_when_another_one_fails() {
    let h = Home::new();
    let _d = h.serve();
    let ids = ["claude-a", "claude-b"];
    let mut list = Vec::new();
    for id in ids {
        let name = format!(".{id}");
        point_profile(&h, &name, RELAY);
        list.push(json!({"id": id, "settings_dir": h.dir.path().join(&name), "base_url": RELAY}));
    }
    let records = json!({ "profiles": list }).to_string();
    std::fs::write(h.pt().join("run/remote-profiles.json"), records).unwrap();
    let broken = h.dir.path().join(".claude-b/settings.json");
    std::fs::write(&broken, "{broken").unwrap();
    h.cli(&["connect", "--local", "claude-a", "claude-b"])
        .failure()
        .stderr(predicate::str::contains("claude-b"));
    let a = settings_of(&h.dir.path().join(".claude-a"));
    let here = format!("http://127.0.0.1:{}", h.port);
    assert_eq!(a["env"]["ANTHROPIC_BASE_URL"], here);
    assert_eq!(recorded_ids(&h), ["claude-b"], "b never moved");

    // Tried again once it can be read.
    point_profile(&h, ".claude-b", RELAY);
    h.cli(&["connect", "--local", "claude-a", "claude-b"])
        .success();
    assert!(recorded_ids(&h).is_empty());
}

#[test]
fn removed_import_commands_are_refused_as_unknown() {
    let home = TempDir::new().unwrap();
    for (args, says) in [
        (&["import", "bro"][..], "unrecognized subcommand 'import'"),
        (
            &["setup", "--import-bro"][..],
            "unexpected argument '--import-bro'",
        ),
    ] {
        let mut c = Command::new(env!("CARGO_BIN_EXE_pooltime"));
        c.args(args)
            .env("POOLTIME_HOME", home.path().join("pt"))
            .env("HOME", home.path())
            .stdin(Stdio::null());
        procs::assert(&mut c)
            .failure()
            .code(2)
            .stderr(predicate::str::contains(says));
    }
    assert!(!home.path().join("pt").exists(), "nothing was started");
}
