//! Free ports ([`free_port`]) and child processes. Use these instead of `Command::spawn` /
//! `output`, `assert_cmd`'s `assert()`, or a `TcpListener::bind("127.0.0.1:0")` that is closed.

use std::net::SocketAddr;
use std::process::{Child, Command, Output, Stdio};

/// A loopback port nothing listens on, this test's own until its process ends.
pub fn free_port() -> u16 {
    super::ports::reserve()
}

/// [`free_port`] as a loopback address (a connect to it is refused).
pub fn free_addr() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], free_port()))
}

/// `c.spawn()`, which must work.
pub fn spawn(c: &mut Command) -> Child {
    c.spawn().unwrap()
}

/// What `scripts/test-runner.sh` set to keep a run light, for a child that starts with an empty
/// environment: without it a `pooltime` has a thread per core.
pub fn light() -> impl Iterator<Item = (&'static str, std::ffi::OsString)> {
    ["TOKIO_WORKER_THREADS", "LC_MESSAGES", "LC_TIME"]
        .into_iter()
        .filter_map(|k| Some((k, std::env::var_os(k)?)))
}

/// `c.output()` through [`spawn`]: stdout and stderr captured (set stdin yourself).
pub fn output(c: &mut Command) -> Output {
    spawn(c.stdout(Stdio::piped()).stderr(Stdio::piped()))
        .wait_with_output()
        .unwrap()
}

/// [`output`] with stdin closed, as an `assert_cmd` assertion.
pub fn assert(c: &mut Command) -> assert_cmd::assert::Assert {
    use assert_cmd::assert::OutputAssertExt;
    output(c.stdin(Stdio::null())).assert()
}

/// The command Claude Code runs beside an open question dialog and a plan, as the pooltime plugin has it.
pub fn question_hook() -> String {
    permission_hook("AskUserQuestion|ExitPlanMode")
}

/// The one beside a permission prompt.
pub fn prompt_hook() -> String {
    permission_hook("^(?!AskUserQuestion$|ExitPlanMode$)")
}

fn permission_hook(matcher: &str) -> String {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/plugins/pooltime/hooks/hooks.json"
    );
    let hooks: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let all = hooks["hooks"]["PermissionRequest"].as_array().unwrap();
    let its = |h: &&serde_json::Value| h["matcher"] == matcher;
    let command = &all.iter().find(its).unwrap()["hooks"][0]["command"];
    command.as_str().unwrap().to_owned()
}

/// A folder made at `dir` that has this build as `pooltime`, for the front of a `PATH`.
pub fn with_pooltime(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pooltime"), dir.join("pooltime")).unwrap();
    dir.to_owned()
}
