//! `pooltime ssh` end to end on loopback: a scratch fleet server, two in-process agents
//! (`laptop` asks, `mini` serves), and OpenSSH's own `ssh`/`scp`/`rsync` (when this machine has
//! them) going through `pooltime ssh --proxy` with the generated config. Plus the refusals.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use crate::fleet_rig::{agent_named, Agent};
use crate::fleet_server::{machine, start, Fleet};
use crate::support::procs;

const FAKE_CLAUDE: &str = r#"case "$1" in
  --version) echo "2.1.99 (Claude Code)" ;;
  agents) cat "$FAKE_DIR/agents.json" ;;
esac
"#;

/// A login shell that runs `/bin/sh` with HOME in `home` (never the real one).
fn fake_shell(dir: &Path, home: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join("login-shell");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nHOME='{}'\nexport HOME\ncd \"$HOME\" || exit 1\nexec /bin/sh \"$@\"\n",
            home.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

struct Rig {
    f: Fleet,
    _laptop: Agent,
    _mini: Agent,
    /// The laptop's machine token.
    laptop: String,
    /// `POOLTIME_HOME` and `HOME` for the client side (the laptop's agent.toml in `fleet/`).
    client_home: tempfile::TempDir,
    /// The mini's home, as its shells see it.
    mini_home: tempfile::TempDir,
    _shells: tempfile::TempDir,
}

fn token_of(a: &Agent) -> String {
    let text = std::fs::read_to_string(a.fleet_dir().join("agent.toml")).unwrap();
    let v: toml::Value = toml::from_str(&text).unwrap();
    v["token"].as_str().unwrap().to_owned()
}

async fn rig() -> Rig {
    let f = start(Settings::default()).await;
    let shells = tempfile::tempdir().unwrap();
    let mini_home = tempfile::tempdir().unwrap();
    let laptop_home = tempfile::tempdir().unwrap();
    let mini_shell = fake_shell(shells.path(), mini_home.path());
    let laptop_dir = shells.path().join("laptop");
    std::fs::create_dir(&laptop_dir).unwrap();
    let laptop_shell = fake_shell(&laptop_dir, laptop_home.path());
    let mini = agent_named(&f, "mini", FAKE_CLAUDE, json!([]), |c| {
        c.shell.login_shell = Some(mini_shell.to_string_lossy().into_owned());
    })
    .await;
    let laptop = agent_named(&f, "laptop", FAKE_CLAUDE, json!([]), |c| {
        c.shell.login_shell = Some(laptop_shell.to_string_lossy().into_owned());
    })
    .await;
    let token = token_of(&laptop);
    let admin = f.join(Role::Admin, "owner").await;
    // Both report the capability and a host key.
    crate::support::eventually("both machines take shells", || async {
        let v: Value = f
            .req("GET", "/fleet/v1/ssh/hosts", Some(&admin), None)
            .await
            .json()
            .await
            .unwrap_or(Value::Null);
        ["laptop", "mini"].iter().all(|m| {
            v["hosts"]
                .as_array()
                .is_some_and(|h| h.iter().any(|h| h["name"] == *m && h["online"] == true))
        })
    })
    .await;
    let client_home = tempfile::tempdir().unwrap();
    std::fs::create_dir(client_home.path().join("fleet")).unwrap();
    std::fs::copy(
        laptop.fleet_dir().join("agent.toml"),
        client_home.path().join("fleet/agent.toml"),
    )
    .unwrap();
    Rig {
        f,
        _laptop: laptop,
        _mini: mini,
        laptop: token,
        client_home,
        mini_home,
        _shells: shells,
    }
}

impl Rig {
    /// A command run as the client: `HOME` and `POOLTIME_HOME` are the client's temp folder.
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(program);
        c.env("HOME", self.client_home.path())
            .env("POOLTIME_HOME", self.client_home.path())
            .env("POOLTIME_NO_VERSION_CHECK", "1")
            .stdin(Stdio::null());
        c
    }

    fn pooltime(&self) -> Command {
        self.command(env!("CARGO_BIN_EXE_pooltime"))
    }

    fn config(&self) -> PathBuf {
        self.client_home.path().join("ssh/config")
    }

    fn ssh(&self) -> Command {
        let mut c = self.command("ssh");
        c.arg("-F").arg(self.config());
        c
    }
}

async fn run(mut c: Command) -> Output {
    tokio::task::spawn_blocking(move || procs::output(&mut c))
        .await
        .unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn have(tool: &str) -> bool {
    procs::output(
        Command::new("sh")
            .args(["-c", &format!("command -v {tool}")])
            .stdin(Stdio::null()),
    )
    .status
    .success()
}

/// A gigabyte through the relay: backpressure keeps memory bounded and nothing stalls. Slow, so
/// run by hand: `cargo test --test it fleet_ssh::a_gigabyte -- --ignored`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn a_gigabyte_rsync_streams_through_the_relay() {
    if !have("ssh") || !have("rsync") {
        eprintln!("no ssh or rsync here: skipping");
        return;
    }
    let r = rig().await;
    let out = run({
        let mut c = r.pooltime();
        c.args(["ssh", "config"]);
        c
    })
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    // Not sparse on the wire: rsync sends every byte (no -z, no --sparse).
    let big = r.mini_home.path().join("big.bin");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(1 << 30).unwrap();
    let back = r.client_home.path().join("big.bin");
    let started = std::time::Instant::now();
    let out = run({
        let mut c = r.command("rsync");
        c.arg("-a")
            .arg("-e")
            .arg(format!("ssh -F {}", r.config().display()))
            .arg(format!("mini:{}", big.display()))
            .arg(&back);
        c
    })
    .await;
    assert!(out.status.success(), "rsync: {}", text(&out.stderr));
    assert_eq!(std::fs::metadata(&back).unwrap().len(), 1 << 30);
    eprintln!("1 GiB in {:?}", started.elapsed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ssh_scp_and_rsync_through_the_fleet_server() {
    let r = rig().await;
    // The config names mini (not the laptop itself), its key pinned.
    let out = run({
        let mut c = r.pooltime();
        c.args(["ssh", "config"]);
        c
    })
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("mini: ssh mini or ssh mini.pooltime"),
        "{}",
        text(&out.stdout)
    );
    let config = std::fs::read_to_string(r.config()).unwrap();
    assert!(config.contains("Host mini mini.pooltime\n"), "{config}");
    assert!(!config.contains("Host laptop"), "{config}");
    let known = std::fs::read_to_string(r.client_home.path().join("ssh/known_hosts")).unwrap();
    assert!(known.starts_with("mini.pooltime ssh-ed25519 "), "{known}");

    if !have("ssh") {
        eprintln!("no OpenSSH client here: skipping the ssh, scp and rsync part");
        return;
    }
    // A command: its output, its stderr and its exit code, in the mini's home.
    let out = run({
        let mut c = r.ssh();
        c.args([
            "mini",
            "echo out; echo err >&2; pwd; echo \"$POOLTIME_SSH_FROM\"; exit 3",
        ]);
        c
    })
    .await;
    let stdout = text(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(3),
        "{stdout} / {}",
        text(&out.stderr)
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[0], "out", "{stdout}");
    assert_eq!(
        std::fs::canonicalize(lines[1]).unwrap(),
        std::fs::canonicalize(r.mini_home.path()).unwrap()
    );
    assert_eq!(lines[2], "machine laptop");
    assert!(text(&out.stderr).contains("err"), "{}", text(&out.stderr));

    // Standard input reaches the command, and its end closes it.
    let input = r.client_home.path().join("input.bin");
    std::fs::write(&input, vec![7u8; 300_000]).unwrap();
    let out = run({
        let mut c = r.ssh();
        c.args(["mini.pooltime", "wc -c"])
            .stdin(std::fs::File::open(&input).unwrap());
        c
    })
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "300000");

    // A PTY.
    let out = run({
        let mut c = r.ssh();
        c.args(["-tt", "mini", "tty -s && echo has-a-tty; stty size"]);
        c
    })
    .await;
    let stdout = text(&out.stdout);
    assert!(out.status.success(), "{stdout} / {}", text(&out.stderr));
    assert!(stdout.contains("has-a-tty"), "{stdout}");

    // scp both ways: the legacy protocol (exec), and sftp when the mini has an sftp-server.
    let local = r.client_home.path().join("up.bin");
    let payload: Vec<u8> = (0..(3u32 << 20)).map(|i| (i % 251) as u8).collect();
    std::fs::write(&local, &payload).unwrap();
    let remote = r.mini_home.path().join("got.bin");
    let back = r.client_home.path().join("back.bin");
    let sftp = [
        "/usr/libexec/sftp-server",
        "/usr/lib/openssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
        "/usr/lib/ssh/sftp-server",
        "/usr/lib/sftp-server",
    ]
    .iter()
    .any(|p| Path::new(p).is_file());
    let mut modes = vec![Some("-O")];
    if sftp {
        modes.push(None);
    }
    for mode in modes {
        let _ = std::fs::remove_file(&remote);
        let _ = std::fs::remove_file(&back);
        let out = run({
            let mut c = r.command("scp");
            c.arg("-F").arg(r.config()).arg("-q");
            if let Some(m) = mode {
                c.arg(m);
            }
            c.arg(&local).arg(format!("mini:{}", remote.display()));
            c
        })
        .await;
        assert!(
            out.status.success(),
            "scp {mode:?} up: {}",
            text(&out.stderr)
        );
        assert_eq!(std::fs::read(&remote).unwrap(), payload, "scp {mode:?} up");
        let out = run({
            let mut c = r.command("scp");
            c.arg("-F").arg(r.config()).arg("-q");
            if let Some(m) = mode {
                c.arg(m);
            }
            c.arg(format!("mini.pooltime:{}", remote.display()))
                .arg(&back);
            c
        })
        .await;
        assert!(
            out.status.success(),
            "scp {mode:?} down: {}",
            text(&out.stderr)
        );
        assert_eq!(std::fs::read(&back).unwrap(), payload, "scp {mode:?} down");
    }

    // rsync over ssh, when both ends have rsync.
    if have("rsync") {
        let src = r.client_home.path().join("tree");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "a").unwrap();
        std::fs::write(src.join("sub/b.bin"), &payload).unwrap();
        let dest = r.mini_home.path().join("tree");
        let out = run({
            let mut c = r.command("rsync");
            c.arg("-a")
                .arg("-e")
                .arg(format!("ssh -F {}", r.config().display()))
                .arg(format!("{}/", src.display()))
                .arg(format!("mini:{}/", dest.display()));
            c
        })
        .await;
        assert!(out.status.success(), "rsync: {}", text(&out.stderr));
        assert_eq!(std::fs::read(dest.join("sub/b.bin")).unwrap(), payload);
        assert_eq!(std::fs::read_to_string(dest.join("a.txt")).unwrap(), "a");
    }

    // The fleet view lists open SSH connections (none are left now).
    let snap: Value =
        r.f.req(
            "GET",
            "/fleet/v1/sessions",
            Some(&r.f.join(Role::Admin, "owner").await),
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    assert!(snap["server_capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("ssh")));
    crate::support::eventually("closed connections leave the list", || async {
        let snap: Value =
            r.f.req("GET", "/fleet/v1/sessions", Some(&r.laptop), None)
                .await
                .json()
                .await
                .unwrap_or(Value::Null);
        snap["ssh_sessions"].as_array().is_none_or(|a| a.is_empty())
    })
    .await;
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// The pid a remote command wrote into `file` (in the mini's home), once it has.
async fn pid_in(file: &Path) -> i32 {
    let read = || {
        std::fs::read_to_string(file)
            .ok()
            .and_then(|t| t.trim().parse::<i32>().ok())
    };
    crate::support::eventually("the remote command started", || async { read().is_some() }).await;
    read().unwrap()
}

async fn ends(what: &str, pid: i32) {
    crate::support::eventually(what, || async { !alive(pid) }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_client_or_a_revoked_token_ends_the_remote_command() {
    if !have("ssh") {
        eprintln!("no OpenSSH client here: skipping");
        return;
    }
    let r = rig().await;
    let out = run({
        let mut c = r.pooltime();
        c.args(["ssh", "config"]);
        c
    })
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));

    // A command that never reads its stdin, fed without end; then ssh is killed. The agent
    // still sees the connection go, and hangs the command up.
    let pidfile = r.mini_home.path().join("pid1");
    let mut ssh = r.ssh();
    ssh.args(["mini", "echo $$ > pid1; exec sleep 1000"])
        .stdin(std::fs::File::open("/dev/zero").unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = procs::spawn(&mut ssh);
    let pid = pid_in(&pidfile).await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert!(alive(pid));
    child.kill().unwrap();
    let _ = child.wait();
    ends("the remote command ends with its client", pid).await;

    // Revoking the asking machine's token closes its open shell, on both sides.
    let pidfile = r.mini_home.path().join("pid2");
    let mut ssh = r.ssh();
    ssh.args(["mini", "echo $$ > pid2; exec sleep 1000"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = procs::spawn(&mut ssh);
    let pid = pid_in(&pidfile).await;
    assert!(alive(pid));
    // The agent reports it, for `pooltime fleet update` to say what it would cut.
    let view = r.f.join(Role::View, "phone").await;
    crate::support::eventually("the open connection is reported", || async {
        let v: Value =
            r.f.req("GET", "/fleet/v1/sessions", Some(&view), None)
                .await
                .json()
                .await
                .unwrap();
        let machines = v["machines"].as_array().unwrap();
        machines
            .iter()
            .any(|m| m["name"] == "mini" && m["ssh_open"] == 1)
    })
    .await;
    r.f.auth.auth.revoke("laptop").unwrap();
    assert_eq!(r.f.auth.close_revoked_pairings(), 1);
    ends("the remote command ends once its asker is revoked", pid).await;
    let exited = tokio::task::spawn_blocking(move || child.wait())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(exited.code(), Some(0), "ssh saw its connection close");
}

async fn ask(f: &Fleet, token: &str, machine: &str) -> (u16, String) {
    let r = f
        .req(
            "POST",
            "/fleet/v1/ssh",
            Some(token),
            Some(json!({ "machine": machine })),
        )
        .await;
    let status = r.status().as_u16();
    let body: Value = r.json().await.unwrap_or(Value::Null);
    (
        status,
        body["error"].as_str().unwrap_or_default().to_owned(),
    )
}

#[tokio::test]
async fn who_may_ask_and_for_what() {
    let f = start(Settings::default()).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let mini = f.join(Role::Machine, "mini").await;
    let old = f.join(Role::Machine, "old").await;
    let phone = f.join(Role::View, "phone").await;
    let admin = f.join(Role::Admin, "owner").await;
    let evil = f.join(Role::Machine, "evil").await;
    let locked = f.join(Role::Machine, "locked").await;
    let key = pooltime::fleet::ssh::hostkey::public_from_bytes([1; 32]);
    let with_ssh = |name: &str| {
        let mut m = machine(name, &[], 0);
        m.capabilities.push("ssh".into());
        m.ssh_host_key = Some(key.clone());
        m
    };
    f.report(&laptop, &with_ssh("laptop")).await;
    f.report(&mini, &with_ssh("mini")).await;
    f.report(&old, &machine("old", &[], 0)).await;
    // A host key with more in it (a second known_hosts line, a marker) is no key at all.
    let mut injected = with_ssh("evil");
    injected.ssh_host_key = Some(format!("{key}\n@cert-authority * {key}"));
    f.report(&evil, &injected).await;
    // A machine that takes shells only from mini and the admin's view.
    let mut only = with_ssh("locked");
    only.ssh_allow_from = vec!["mini".into(), "view:owner".into()];
    f.report(&locked, &only).await;

    // A machine asks for another: granted.
    assert_eq!(ask(&f, &laptop, "mini").await.0, 200);
    // The admin's view too.
    assert_eq!(ask(&f, &admin, "mini").await.0, 200);
    // Not to itself.
    let (status, error) = ask(&f, &laptop, "laptop").await;
    assert_eq!(status, 403, "{error}");
    assert!(error.contains("itself"), "{error}");
    // Not a machine that isn't there.
    assert_eq!(ask(&f, &laptop, "nowhere").await.0, 404);
    // Not a machine whose agent doesn't take shells (an older one).
    let (status, error) = ask(&f, &laptop, "old").await;
    assert_eq!(status, 409);
    assert!(error.contains("does not take shells"), "{error}");
    let (status, error) = ask(&f, &laptop, "evil").await;
    assert_eq!(status, 409, "{error}");
    // `[shell] allow_from`: refused early by the server (the agent checks it too).
    let (status, error) = ask(&f, &laptop, "locked").await;
    assert_eq!(status, 403, "{error}");
    assert!(error.contains("allow_from"), "{error}");
    assert_eq!(ask(&f, &mini, "locked").await.0, 200);
    assert_eq!(ask(&f, &admin, "locked").await.0, 200);
    // Nor from a machine that doesn't list ssh itself.
    let (status, error) = ask(&f, &old, "mini").await;
    assert_eq!(status, 409);
    assert!(error.contains("does not list ssh"), "{error}");
    // A plain view (the phone) and the server's own tokens may not.
    let (status, error) = ask(&f, &phone, "mini").await;
    assert_eq!(status, 403);
    assert!(error.contains("admin"), "{error}");
    let internal = f
        .auth
        .auth
        .issue_internal("plugins:daemon", Role::Admin)
        .unwrap();
    assert_eq!(ask(&f, &internal, "mini").await.0, 403);
    // Without a token at all.
    let r = f
        .req(
            "POST",
            "/fleet/v1/ssh",
            None,
            Some(json!({"machine": "mini"})),
        )
        .await;
    assert_eq!(r.status(), 401);

    // The hosts list leaves the asker and machines without ssh out.
    let v: Value = f
        .req("GET", "/fleet/v1/ssh/hosts", Some(&laptop), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(v["me"], "laptop");
    let names: Vec<&str> = v["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["locked", "mini"]);
    let keys: Vec<&str> = v["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["host_key"].as_str().unwrap())
        .collect();
    assert!(keys.iter().all(|k| *k == key), "{keys:?}");
    assert_eq!(
        f.req("GET", "/fleet/v1/ssh/hosts", Some(&phone), None)
            .await
            .status(),
        403
    );

    // The old agent was never sent a shell command.
    let polled: Value = f
        .req("GET", "/fleet/v1/commands?wait=0", Some(&old), None)
        .await
        .json()
        .await
        .unwrap_or(Value::Null);
    assert!(polled.as_array().is_none_or(|a| a.is_empty()), "{polled}");

    // A grant is for its asker only, on the ssh route only.
    let r = f
        .req(
            "POST",
            "/fleet/v1/ssh",
            Some(&laptop),
            Some(json!({"machine": "mini"})),
        )
        .await;
    let id = r.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let dir = tempfile::tempdir().unwrap();
    let cert = crate::fleet_rig::pinned_cert(&f, &dir).await;
    let dial = |token: &str| {
        pooltime::fleet::tunnel::client::Dialer::new(
            &f.base,
            pooltime::fleet::tls::Trust::Pinned,
            &cert,
            token,
        )
        .unwrap()
    };
    // Another machine can't connect it.
    let e = dial(&mini)
        .dial(&format!("/fleet/v1/ssh/{id}/client"))
        .await
        .err()
        .unwrap();
    assert!(e.to_string().contains("403"), "{e}");
    // Nor can a view.
    let e = dial(&admin)
        .dial(&format!("/fleet/v1/ssh/{id}/client"))
        .await
        .err()
        .unwrap();
    assert!(e.to_string().contains("403"), "{e}");
}
