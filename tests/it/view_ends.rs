//! `pooltime view` ended from outside while a flag the owner dismissed is still held: the terminal
//! window closed, or a `SIGTERM`. The dismissal is sent before the view goes.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::Path;
use axum::routing::{get, post};
use axum::{Json, Router};
use pooltime::fleet::attach::pty;
use serde_json::{json, Value};

/// Sessions whose flag was dismissed, and since when it was up.
type Dismissed = Arc<Mutex<Vec<(String, Option<u64>)>>>;

/// A fleet server with one session that has a flag up; what was dismissed lands in the list.
async fn fake_server() -> (String, Dismissed) {
    let dismissed: Dismissed = Arc::default();
    // Whatever an older server's Assistant holds, a view shows none of it.
    let snapshot = json!({
        "machines": [],
        "sessions": [{
            "machine": "desk", "session_id": "s-one", "name": "one", "state": "working",
            "needs_you": {"what": "Plug in your iPhone", "source": "agent", "since": 5},
        }],
        "server_capabilities": ["assistant"],
        "assistant": {"version": 1, "needs_you": 3},
    });
    let got = dismissed.clone();
    let events = move || async move {
        use futures_util::StreamExt;
        let first = format!("event: snapshot\ndata: {snapshot}\n\n");
        let stream = futures_util::stream::once(async { Ok::<_, std::io::Error>(first) })
            .chain(futures_util::stream::pending());
        axum::body::Body::from_stream(stream)
    };
    let app = Router::new().route("/fleet/v1/events", get(events)).route(
        "/fleet/v1/sessions/{id}/needs-you",
        post(
            async move |Path(id): Path<String>, Json(body): Json<Value>| {
                got.lock().unwrap().push((id, body["since"].as_u64()));
                Json(json!({"machine": "desk", "result": {"ok": true}}))
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, dismissed)
}

/// The built `pooltime view` on a terminal of its own.
pub(crate) struct View {
    child: std::process::Child,
    pub(crate) terminal: Option<std::fs::File>,
    pub(crate) screen: vt100::Parser,
    pub(crate) home: tempfile::TempDir,
}

impl View {
    pub(crate) fn start(server: &str) -> View {
        View::start_in(tempfile::tempdir().unwrap(), server)
    }

    /// With `home` as its pooltime home.
    pub(crate) fn start_in(home: tempfile::TempDir, server: &str) -> View {
        let view = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
        View::start_by(view, home, server)
    }

    /// Run by `cmd`, which is given `view` as its last argument.
    pub(crate) fn start_by(
        cmd: std::process::Command,
        home: tempfile::TempDir,
        server: &str,
    ) -> View {
        View::start_sized(cmd, home, server, (120, 40))
    }

    /// The same, in a terminal of so many columns and rows.
    pub(crate) fn start_sized(
        mut cmd: std::process::Command,
        home: tempfile::TempDir,
        server: &str,
        (cols, rows): (u16, u16),
    ) -> View {
        // Unless it has joined one.
        if !home.path().join("fleet/view.toml").exists() {
            let fleet = home.path().join("fleet");
            std::fs::create_dir_all(&fleet).unwrap();
            let cert = fleet.join("cert.pem");
            let key = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
            std::fs::write(&cert, key.cert.pem()).unwrap();
            std::fs::write(
                fleet.join("view.toml"),
                format!(
                    "server = \"{server}\"\ntoken = \"t\"\nname = \"desk\"\ncert = \"{}\"\n",
                    cert.display()
                ),
            )
            .unwrap();
        }
        let (master, slave): (OwnedFd, OwnedFd) =
            pty::open_pty(Some(pty::winsize(cols, rows))).unwrap();
        cmd.env("POOLTIME_HOME", home.path())
            .env("HOME", home.path())
            .env("TERM", "xterm-256color")
            // No release check: nothing leaves this machine.
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env_remove("CLAUDE_CONFIG_DIR")
            .arg("view");
        let child = pty::spawn_in_pty(&mut cmd, slave).unwrap();
        drop(cmd);
        // SAFETY: plain fcntl on a descriptor this test owns.
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        View {
            child,
            terminal: Some(master.into()),
            screen: vt100::Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), 0),
            home,
        }
    }

    pub(crate) fn read(&mut self) {
        let mut buf = [0u8; 8192];
        while let Some(n) = self
            .terminal
            .as_mut()
            .and_then(|t| t.read(&mut buf).ok())
            .filter(|n| *n > 0)
        {
            self.screen.process(&buf[..n]);
        }
    }

    pub(crate) async fn shows(&mut self, needle: &str) {
        for _ in 0..3_000 {
            self.read();
            if self.screen.screen().contents().contains(needle) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no {needle:?} on:\n{}", self.screen.screen().contents());
    }

    /// Wait until the view writes `query`, which the screen doesn't show.
    pub(crate) async fn asks(&mut self, query: &str) {
        let mut got = Vec::new();
        for _ in 0..750 {
            let mut buf = [0u8; 8192];
            if let Ok(n) = self.terminal.as_mut().unwrap().read(&mut buf) {
                got.extend_from_slice(&buf[..n]);
                self.screen.process(&buf[..n]);
            }
            if got.windows(query.len()).any(|w| w == query.as_bytes()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("no {query:?} in {:?}", String::from_utf8_lossy(&got));
    }

    pub(crate) fn keys(&mut self, bytes: &[u8]) {
        self.terminal.as_mut().unwrap().write_all(bytes).unwrap();
    }

    /// It ends by itself; whether with success.
    pub(crate) async fn ends(&mut self) -> bool {
        for _ in 0..300 {
            self.read();
            if let Some(s) = self.child.try_wait().unwrap() {
                return s.success();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("still running");
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // A process can't be reaped while its terminal holds output nobody reads.
        drop(self.terminal.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The view with the flag dismissed, a moment into its hold.
async fn holding(server: &str) -> View {
    let mut v = View::start(server);
    v.shows("Plug in your iPhone").await;
    v.keys(b"\x1bd");
    v.shows("dismissed").await;
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_terminal_sends_what_is_held() {
    let (server, dismissed) = fake_server().await;
    let mut v = holding(&server).await;
    assert!(dismissed.lock().unwrap().is_empty(), "held");
    drop(v.terminal.take());
    v.ends().await;
    assert_eq!(*dismissed.lock().unwrap(), [("s-one".to_owned(), Some(5))]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sigterm_sends_what_is_held() {
    let (server, dismissed) = fake_server().await;
    let mut v = holding(&server).await;
    assert!(dismissed.lock().unwrap().is_empty(), "held");
    // SAFETY: plain kill of our own child.
    unsafe { libc::kill(v.child.id() as libc::pid_t, libc::SIGTERM) };
    assert!(v.ends().await);
    assert_eq!(*dismissed.lock().unwrap(), [("s-one".to_owned(), Some(5))]);
}

/// The Assistant was removed: with an older server that still runs it, `ctrl+n` leaves the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ctrl_n_does_nothing_with_a_server_that_runs_the_assistant() {
    let (server, _) = fake_server().await;
    let mut v = View::start(&server);
    v.shows("Plug in your iPhone").await;
    v.keys(b"\x0e");
    // Typed after it, so on screen only once it was handled.
    v.keys(b"next");
    v.shows("next").await;
    let text = v.screen.screen().contents();
    assert!(text.contains("Plug in your iPhone"), "{text}");
    assert!(
        !text.contains("Assistant") && !text.contains("3 need you"),
        "{text}"
    );
}

/// While it starts, the view asks its terminal about its keyboard and waits for the reply, in a
/// read that takes a closed terminal for "try again" (#460).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_terminal_in_the_middle_of_a_read_ends_the_view() {
    let (server, _) = fake_server().await;
    let mut v = View::start(&server);
    // This terminal never replies.
    v.asks("\x1b[c").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(v.terminal.take());
    let closed = std::time::Instant::now();
    assert!(v.ends().await, "as when it is quit");
    assert!(closed.elapsed() < Duration::from_secs(5), "{closed:?}");
}

/// The same for a view run in a shell, as it is in a terminal window: the shell ends first and
/// takes the terminal with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_terminal_of_the_views_shell_in_the_middle_of_a_read_ends_the_view() {
    let (server, _) = fake_server().await;
    let home = tempfile::tempdir().unwrap();
    let pid_file = home.path().join("pid");
    let mut sh = std::process::Command::new("sh");
    sh.arg("-c").arg(format!(
        "trap 'exit 0' HUP; exec 3<&0; '{}' \"$1\" <&3 & echo $! > '{}'; wait",
        env!("CARGO_BIN_EXE_pooltime"),
        pid_file.display()
    ));
    sh.arg("sh");
    let mut v = View::start_by(sh, home, &server);
    v.asks("\x1b[c").await;
    let pid: libc::pid_t = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: plain kills of the view this test started.
    let signal = |s| unsafe { libc::kill(pid, s) } == 0;
    // It looks only once the shell is gone, whichever of them is quicker.
    assert!(signal(libc::SIGSTOP));
    drop(v.terminal.take());
    v.ends().await;
    signal(libc::SIGCONT);
    let closed = std::time::Instant::now();
    while signal(0) {
        if closed.elapsed() > Duration::from_secs(6) {
            signal(libc::SIGKILL);
            panic!("the view was still running");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
