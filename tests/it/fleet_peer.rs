//! The hidden `pooltime agent peer` stand-in process, as the real binary: it must stop promptly
//! on SIGTERM even while its stdin is still held open by the agent.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::support::procs;

/// `/tmp/ptp-it-<8 hex>` (unix socket paths are short on macOS), removed on drop.
struct Dirs(PathBuf);

impl Dirs {
    fn new() -> Dirs {
        let d = PathBuf::from(format!("/tmp/ptp-it-{}", rand_hex()));
        std::fs::create_dir_all(d.join("sessions")).unwrap();
        std::fs::create_dir_all(d.join("socks")).unwrap();
        std::fs::set_permissions(
            d.join("socks"),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        Dirs(d)
    }
}

impl Drop for Dirs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rand_hex() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("{:08x}", t ^ std::process::id().rotate_left(16))
}

fn count(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0)
}

#[test]
fn sigterm_stops_the_stand_in_promptly_with_stdin_still_open() {
    let d = Dirs::new();
    let home = tempfile::tempdir().unwrap();
    let mut child = procs::spawn(
        Command::new(env!("CARGO_BIN_EXE_pooltime"))
            .env("POOLTIME_HOME", home.path().join("pt"))
            .env("HOME", home.path())
            .args(["agent", "peer", "--sessions-dir"])
            .arg(d.0.join("sessions"))
            .arg("--sock-dir")
            .arg(d.0.join("socks"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    );
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        r#"{{"init":{{"machine":"mini-1","remote":{{"session_id":"0a1b2c3d-1111","name":"x","status":"idle","cwd":"/Users/me/p"}},"template":{{"version":"2.1.353","entrypoint":"cli","pid_domain":"darwin"}}}}}}"#
    )
    .unwrap();
    stdin.flush().unwrap();

    // Wait for `ready` (on a thread, so a hung child fails the test instead of hanging it).
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let ready = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("no ready line");
    assert!(ready.contains("\"ready\""), "{ready}");
    assert_eq!(count(&d.0.join("sessions")), 2, "entry + key");
    assert_eq!(count(&d.0.join("socks")), 1);

    // SAFETY: plain kill(2) on our own child.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if start.elapsed() > Duration::from_secs(3) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the stand-in did not exit within 3 s of SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{status:?}");
    assert_eq!(count(&d.0.join("sessions")), 0);
    assert_eq!(count(&d.0.join("socks")), 0);
    drop(stdin);
}
