//! `pooltime plugin …` against a temp `POOLTIME_HOME`: install, enable, disable, list, logs, and
//! a foreground `run` of a tiny shell plugin over this machine's (fake) Claude Code.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

use crate::support::procs;

fn pooltime(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pooltime"));
    c.env("POOLTIME_HOME", home.join("pt"))
        .env("HOME", home)
        .env_remove("POOLTIME_PORT")
        .env_remove("POOLTIME_HOST")
        .stdin(Stdio::null());
    c
}

fn run(home: &Path, args: &[&str]) -> (bool, String, String) {
    let out = procs::output(pooltime(home).arg("plugin").args(args));
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn config(home: &Path) -> String {
    std::fs::read_to_string(home.join("pt/config.toml")).unwrap_or_default()
}

/// A plugin that answers `initialize` and `shutdown` and logs to stderr.
const SCRIPT: &str = r#"#!/bin/sh
read line
id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
printf '{"jsonrpc":"2.0","id":%s,"result":{"protocol":1,"name":"demo","version":"0.1.0"}}\n' "$id"
echo "hello from demo" >&2
while read line; do
  case "$line" in
    *'"shutdown"'*)
      id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
      printf '{"jsonrpc":"2.0","id":%s,"result":null}\n' "$id"
      exit 0;;
  esac
done
"#;

fn plugin_dir(root: &Path, manifest: &str) -> PathBuf {
    let dir = root.join("demo-plugin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    let run = dir.join("run");
    std::fs::write(&run, SCRIPT).unwrap();
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

const MANIFEST: &str = r#"name = "demo"
version = "0.1.0"
description = "A demo plugin"
protocol = 1
command = ["./run"]
capabilities = ["sessions:read", "sessions:peek"]
"#;

#[test]
fn install_enable_disable_and_list() {
    let home = TempDir::new().unwrap();
    let (ok, out, _) = run(home.path(), &["list"]);
    assert!(ok);
    // Only the built-in Claude Jobs plugin, not enabled.
    assert!(out.contains("slack"), "{out}");
    assert!(!out.contains("demo"), "{out}");

    let dir = plugin_dir(home.path(), MANIFEST);
    let (ok, out, err) = run(home.path(), &["install", &dir.to_string_lossy()]);
    assert!(ok, "{err}");
    assert!(out.contains("sessions:read, sessions:peek"), "{out}");
    assert!(out.contains("(disabled)"), "{out}");
    let cfg = config(home.path());
    assert!(cfg.contains("[plugins.demo]"), "{cfg}");
    assert!(cfg.contains("enabled = false"), "{cfg}");
    assert!(cfg.contains(r#""sessions:peek""#), "{cfg}");

    let (ok, out, _) = run(home.path(), &["enable", "demo"]);
    assert!(ok);
    assert!(out.contains("Enabled demo"), "{out}");
    assert!(config(home.path()).contains("enabled = true"));

    let (ok, out, _) = run(home.path(), &["list"]);
    assert!(ok);
    let row = out.lines().find(|l| l.starts_with("demo")).expect(&out);
    assert!(row.contains("yes"), "{row}");
    assert!(row.contains("sessions:read,sessions:peek"), "{row}");
    assert!(row.contains("demo-plugin"), "{row}");

    let (ok, _, _) = run(home.path(), &["disable", "demo"]);
    assert!(ok);
    assert!(config(home.path()).contains("enabled = false"));

    let (ok, _, err) = run(home.path(), &["enable", "nope"]);
    assert!(!ok);
    assert!(err.contains("no plugin nope"), "{err}");
    let (ok, _, err) = run(home.path(), &["disable", "nope"]);
    assert!(!ok, "{err}");
}

#[test]
fn install_refuses_a_bad_manifest() {
    let home = TempDir::new().unwrap();
    let dir = plugin_dir(
        home.path(),
        &MANIFEST.replace("sessions:peek", "sessions:everything"),
    );
    let (ok, _, err) = run(home.path(), &["install", &dir.to_string_lossy()]);
    assert!(!ok);
    assert!(err.contains("unknown capability"), "{err}");
    assert!(config(home.path()).is_empty());
    let (ok, _, err) = run(home.path(), &["install", "/does/not/exist"]);
    assert!(!ok);
    assert!(err.contains("no directory"), "{err}");
}

#[test]
fn inline_secrets_in_config_are_refused() {
    let home = TempDir::new().unwrap();
    std::fs::create_dir_all(home.path().join("pt")).unwrap();
    std::fs::write(
        home.path().join("pt/config.toml"),
        "[plugins.demo.secrets]\ntoken = \"xoxb-FAKE\"\n",
    )
    .unwrap();
    let (ok, _, err) = run(home.path(), &["list"]);
    assert!(!ok);
    assert!(err.contains("must be references"), "{err}");
    assert!(!err.contains("FAKE"), "{err}");
}

#[test]
fn logs_shows_the_last_lines() {
    let home = TempDir::new().unwrap();
    let logs = home.path().join("pt/logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("plugin-demo.log"), "one\ntwo\nthree\n").unwrap();
    let (ok, out, _) = run(home.path(), &["logs", "demo", "-n", "2"]);
    assert!(ok);
    assert_eq!(out, "two\nthree\n");
    let (ok, _, err) = run(home.path(), &["logs", "other"]);
    assert!(ok);
    assert!(err.contains("No log"), "{err}");
}

fn status(home: &Path) -> String {
    std::fs::read_to_string(home.join("pt/run/plugin-demo.status.json")).unwrap_or_default()
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn run_supervises_one_plugin_in_the_foreground_until_interrupted() {
    let home = TempDir::new().unwrap();
    let dir = plugin_dir(home.path(), MANIFEST);
    // This machine's Claude Code: a fake with no sessions.
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    std::fs::write(&claude, "#!/bin/sh\necho '[]'\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (ok, _, err) = run(home.path(), &["install", &dir.to_string_lossy()]);
    assert!(ok, "{err}");
    let cfg = config(home.path());
    std::fs::write(
        home.path().join("pt/config.toml"),
        format!("{cfg}\n[plugins]\nsource = \"local\"\n"),
    )
    .unwrap();

    let mut child = procs::spawn(
        pooltime(home.path())
            .args(["plugin", "run", "demo"])
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::piped()),
    );
    wait_for("running", || status(home.path()).contains("\"running\""));
    wait_for("its log line", || {
        std::fs::read_to_string(home.path().join("pt/logs/plugin-demo.log"))
            .is_ok_and(|l| l.contains("hello from demo"))
    });
    // SAFETY: interrupting the child this test spawned.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    wait_for("exit", || child.try_wait().unwrap().is_some());
    assert!(child.wait().unwrap().success());
    assert!(
        status(home.path()).contains("\"stopped\""),
        "{}",
        status(home.path())
    );
    let mut err = String::new();
    std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut err).unwrap();
    assert!(err.contains("session source: local"), "{err}");
    assert!(
        err.contains("hello from demo"),
        "echoed to the terminal: {err}"
    );
}
