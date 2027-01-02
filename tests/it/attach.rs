//! Attach streams through a scratch fleet server on loopback: grants and refusals, and the
//! pairing of a view's websocket with an agent's.

use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use pooltime::fleet::tls::Trust;
use pooltime::fleet::tunnel::client::Dialer;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use crate::fleet_rig::pinned_cert;
use crate::fleet_server::{machine, start, start_restarting, Fleet};

fn with_caps(caps: &[&str]) -> pooltime::fleet::proto::MachineReport {
    let mut m = machine("laptop", &["app"], 1);
    m.capabilities.extend(caps.iter().map(|c| c.to_string()));
    m
}

async fn grant(f: &Fleet, token: &str, machine: &str) -> (u16, Value) {
    let r = f
        .req(
            "POST",
            "/fleet/v1/attach",
            Some(token),
            Some(json!({ "machine": machine })),
        )
        .await;
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

async fn next_data<S, E>(ws: &mut S) -> Message
where
    S: futures_util::Stream<Item = Result<Message, E>> + Unpin,
    E: std::fmt::Debug,
{
    loop {
        match tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("a frame in time")
        {
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(m)) => return m,
            other => panic!("websocket ended: {other:?}"),
        }
    }
}

#[tokio::test]
async fn attach_grant_refusals() {
    let f = start(Settings::default()).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let old = f.join(Role::Machine, "mini-1").await;
    let v = f.join(Role::View, "phone").await;
    f.report(&laptop, &with_caps(&["attach"])).await;
    f.report(&old, &machine("mini-1", &["app"], 1)).await;

    let (status, body) = grant(&f, &v, "laptop").await;
    assert_eq!(status, 200, "{body}");
    let id = body["id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(body["expires_in"], 30);

    // Unknown, and an agent that doesn't open sessions.
    let (status, _) = grant(&f, &v, "nowhere").await;
    assert_eq!(status, 404);
    let (status, body) = grant(&f, &v, "mini-1").await;
    assert_eq!(status, 409, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("does not open sessions"),
        "{body}"
    );
    // Only a joined view's token: not a machine's, not the daemon's own.
    let (status, _) = grant(&f, &laptop, "laptop").await;
    assert_eq!(status, 403);
    let plugins = f
        .auth
        .auth
        .issue_internal("plugins:daemon", Role::View)
        .unwrap();
    let (status, body) = grant(&f, &plugins, "laptop").await;
    assert_eq!(status, 403, "{body}");
}

#[tokio::test]
async fn attach_pairs_view_and_agent() {
    let f = start(Settings::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let cert = pinned_cert(&f, &dir).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(&laptop, &with_caps(&["attach"])).await;
    let (_, body) = grant(&f, &v, "laptop").await;
    let id = body["id"].as_str().unwrap().to_owned();
    let dial = |token: &str| Dialer::new(&f.base, Trust::Pinned, &cert, token).unwrap();

    // The agent can't come before the view.
    let early = dial(&laptop)
        .dial(&format!("/fleet/v1/attach/{id}/agent"))
        .await
        .err()
        .unwrap();
    assert!(early.to_string().contains("404"), "{early}");

    let mut view = dial(&v)
        .dial(&format!("/fleet/v1/attach/{id}/view"))
        .await
        .unwrap();
    let polled: Value = f
        .req("GET", "/fleet/v1/commands?wait=5", Some(&laptop), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(polled[0]["command"]["kind"], "open_attach");
    assert_eq!(polled[0]["command"]["id"], id.as_str());

    let mut agent = dial(&laptop)
        .dial(&format!("/fleet/v1/attach/{id}/agent"))
        .await
        .unwrap();
    let start_frame = r#"{"t":"start","session":"s","cols":80,"rows":24,"term":"xterm"}"#;
    view.send(Message::Text(start_frame.into())).await.unwrap();
    assert_eq!(
        next_data(&mut agent).await,
        Message::Text(start_frame.into())
    );
    view.send(Message::Binary(b"\x1b[A".to_vec().into()))
        .await
        .unwrap();
    assert_eq!(
        next_data(&mut agent).await,
        Message::Binary(b"\x1b[A".to_vec().into())
    );
    let exit = r#"{"t":"exit","code":0}"#;
    agent.send(Message::Text(exit.into())).await.unwrap();
    assert_eq!(next_data(&mut view).await, Message::Text(exit.into()));
    agent
        .send(Message::Binary(b"\x1b[2Jhello".to_vec().into()))
        .await
        .unwrap();
    assert_eq!(
        next_data(&mut view).await,
        Message::Binary(b"\x1b[2Jhello".to_vec().into())
    );
    // The id is used up, and closing the agent closes the view and frees the place.
    let again = dial(&v)
        .dial(&format!("/fleet/v1/attach/{id}/view"))
        .await
        .err()
        .unwrap();
    assert!(again.to_string().contains("404"), "{again}");
    agent.close(None).await.unwrap();
    assert!(matches!(next_data(&mut view).await, Message::Close(_)));
    crate::support::eventually("attach forgotten", || async { f.auth.tunnel_count() == 0 }).await;
}

#[tokio::test]
async fn an_attach_grant_is_not_good_for_the_tunnel_routes() {
    let f = start(Settings::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let cert = pinned_cert(&f, &dir).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(&laptop, &with_caps(&["attach"])).await;
    let (_, body) = grant(&f, &v, "laptop").await;
    let id = body["id"].as_str().unwrap().to_owned();
    let dial = Dialer::new(&f.base, Trust::Pinned, &cert, &v).unwrap();
    let wrong = dial
        .dial(&format!("/fleet/v1/tunnels/{id}/view"))
        .await
        .err()
        .unwrap();
    assert!(wrong.to_string().contains("404"), "{wrong}");
    // Spent either way.
    let right = dial
        .dial(&format!("/fleet/v1/attach/{id}/view"))
        .await
        .err()
        .unwrap();
    assert!(right.to_string().contains("404"), "{right}");
    assert_eq!(f.auth.tunnel_count(), 0);
}

#[tokio::test]
async fn attach_grant_refuses_an_offline_machine() {
    let f = start(Settings {
        stale_after: Duration::from_millis(300),
        ..Settings::default()
    })
    .await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(&laptop, &with_caps(&["attach"])).await;
    assert_eq!(grant(&f, &v, "laptop").await.0, 200);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let (status, body) = grant(&f, &v, "laptop").await;
    assert_eq!(status, 409, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("offline"),
        "{body}"
    );
}

/// With a real agent and a fake Claude Code whose `attach` prints its argv, folder, `TERM`,
/// size, `COLORTERM` and `TERM_PROGRAM` (with its version), echoes lines as `got:<line>`, prints
/// its size again on `size`, exits 3 on `q`, and on `h` as a hung-up `claude attach` does (129).
mod e2e {
    use pooltime::fleet::attach::frame::Control;
    use pooltime::fleet::tunnel::client::Ws;

    use super::*;

    const FAKE_CLAUDE: &str = r#"case "$1" in
  --version) echo "2.1.99 (Claude Code)" ;;
  agents) cat "$FAKE_DIR/agents.json" ;;
  attach)
    touch "$FAKE_DIR/attached"
    trap 'echo hup > "$FAKE_DIR/hup"; exit 129' HUP
    echo "argv=$* cwd=$PWD term=$TERM size=$(stty size) colorterm=${COLORTERM:-none} term_program=${TERM_PROGRAM:-none}/${TERM_PROGRAM_VERSION:-none}"
    while IFS= read -r line; do
      case "$line" in
        q) exit 3 ;;
        h) exit 129 ;;
        size) echo "size=$(stty size)" ;;
        *) echo "got:$line" ;;
      esac
    done ;;
esac
"#;

    /// A fake whose `attach` echoes every byte straight back, raw (no line editing, no echo of
    /// its own), as a TUI redraws on a keystroke.
    const FAKE_ECHO: &str = r#"case "$1" in
  --version) echo "2.1.99 (Claude Code)" ;;
  agents) cat "$FAKE_DIR/agents.json" ;;
  attach) stty raw -echo; exec cat ;;
esac
"#;

    const SESSION: &str = "aaaa1111-0000-0000-0000-000000000001";

    struct Rig {
        f: Fleet,
        view: String,
        cert: PathBuf,
        agent: crate::fleet_rig::Agent,
        /// The session's folder.
        work: tempfile::TempDir,
        _certs: tempfile::TempDir,
    }

    /// A scratch server and an agent with one session (job `aaaa1111`, in the fake's folder),
    /// `[attach] enabled` as given, once the session is reported.
    async fn rig(enabled: bool) -> Rig {
        rig_running(FAKE_CLAUDE, enabled).await
    }

    async fn rig_running(script: &str, enabled: bool) -> Rig {
        rig_on(start(Settings::default()).await, script, enabled).await
    }

    async fn rig_on(f: Fleet, script: &str, enabled: bool) -> Rig {
        let certs = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let sessions = json!([{
            "id": "aaaa1111", "sessionId": SESSION,
            "name": "dev", "cwd": work.path().canonicalize().unwrap(), "kind": "background",
            "state": "working", "pid": std::process::id()
        }]);
        let agent =
            crate::fleet_rig::agent(&f, script, sessions, |c| c.attach.enabled = enabled).await;
        let view = f.join(Role::View, "phone").await;
        let cert = pinned_cert(&f, &certs).await;
        crate::support::eventually("the session is reported", || async {
            let snap: Value = f
                .req("GET", "/fleet/v1/sessions", Some(&view), None)
                .await
                .json()
                .await
                .unwrap_or(Value::Null);
            snap["sessions"][0]["session_id"] == SESSION
        })
        .await;
        Rig {
            f,
            view,
            cert,
            agent,
            work,
            _certs: certs,
        }
    }

    /// A grant and the view's websocket, sending `start` for `session`.
    async fn open(r: &Rig, session: &str) -> Ws {
        let (status, body) = grant(&r.f, &r.view, "laptop").await;
        assert_eq!(status, 200, "{body}");
        let id = body["id"].as_str().unwrap();
        let mut ws = Dialer::new(&r.f.base, Trust::Pinned, &r.cert, &r.view)
            .unwrap()
            .dial(&format!("/fleet/v1/attach/{id}/view"))
            .await
            .unwrap();
        let start = Control::Start {
            session: session.into(),
            cols: 100,
            rows: 30,
            term: "screen-256color".into(),
            colorterm: None,
            term_program: None,
            term_program_version: None,
        };
        ws.send(Message::Text(start.to_text().into()))
            .await
            .unwrap();
        ws
    }

    /// Terminal output until it contains `needle`; everything read so far.
    async fn output_until(ws: &mut Ws, needle: &str) -> String {
        let mut out = String::new();
        while !out.contains(needle) {
            match next_data(ws).await {
                Message::Binary(b) => out.push_str(&String::from_utf8_lossy(&b)),
                other => panic!("{other:?} before {needle:?} in {out:?}"),
            }
        }
        out
    }

    async fn keys(ws: &mut Ws, bytes: &[u8]) {
        ws.send(Message::Binary(bytes.to_vec().into()))
            .await
            .unwrap();
    }

    /// The next control frame, skipping terminal output.
    async fn next_control(ws: &mut Ws) -> Control {
        loop {
            match next_data(ws).await {
                Message::Binary(_) => continue,
                Message::Text(t) => return Control::parse(&t).expect("a control frame"),
                other => panic!("{other:?}"),
            }
        }
    }

    async fn closes(ws: &mut Ws) {
        loop {
            match next_data(ws).await {
                Message::Binary(_) => continue,
                Message::Close(_) => return,
                other => panic!("{other:?} instead of a close"),
            }
        }
    }

    #[tokio::test]
    async fn attach_runs_the_sessions_own_command() {
        let r = rig(true).await;
        let mut ws = open(&r, SESSION).await;
        let out = output_until(&mut ws, "size=30 100").await;
        assert!(out.contains("argv=attach aaaa1111 "), "{out}");
        assert!(out.contains("term=screen-256color "), "{out}");
        let cwd = r.work.path().canonicalize().unwrap();
        assert!(out.contains(&format!("cwd={} ", cwd.display())), "{out}");
        keys(&mut ws, b"hi\r").await;
        output_until(&mut ws, "got:hi").await;
        let size = Control::Size {
            cols: 120,
            rows: 40,
        };
        ws.send(Message::Text(size.to_text().into())).await.unwrap();
        keys(&mut ws, b"size\r").await;
        output_until(&mut ws, "size=40 120").await;
        keys(&mut ws, b"q\r").await;
        assert_eq!(next_control(&mut ws).await, Control::Exit { code: 3 });
        closes(&mut ws).await;
        crate::support::eventually("attach forgotten", || async {
            r.f.auth.tunnel_count() == 0
        })
        .await;
    }

    /// A keystroke's round trip through the server (view, server, agent, PTY and back) on
    /// loopback: tiny frames, one at a time, a few hundred microseconds each. A hop that held
    /// bytes back (a batching or flush delay) would slow every one of them; a busy machine slows
    /// only some, so the fast ones are measured, and the median and the slow ones only against
    /// stalls far beyond its noise. Switching Nagle's algorithm on does not show here: nothing
    /// is unacknowledged when the next keystroke is sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn keystroke_echo_is_fast() {
        let r = rig_running(FAKE_ECHO, true).await;
        let mut ws = open(&r, SESSION).await;
        // The PTY starts cooked: wait until `stty raw -echo` has run, so no byte is echoed twice
        // or held for a newline.
        crate::support::until(
            "the echo is raw",
            Duration::from_secs(10),
            Duration::from_millis(100),
            async || {
                keys(&mut ws, b"\x01").await;
                match tokio::time::timeout(Duration::from_millis(200), ws.next()).await {
                    Ok(Some(Ok(Message::Binary(b)))) if b.as_ref() == b"\x01" => Some(()),
                    _ => None,
                }
            },
        )
        .await;
        // Settle: anything still in flight from the probing above.
        tokio::time::sleep(Duration::from_millis(300)).await;
        while tokio::time::timeout(Duration::from_millis(50), ws.next())
            .await
            .is_ok()
        {}

        let mut took = Vec::with_capacity(200);
        for i in 0..200u8 {
            let byte = b'a' + i % 26;
            let t = std::time::Instant::now();
            keys(&mut ws, &[byte]).await;
            match next_data(&mut ws).await {
                Message::Binary(b) => assert_eq!(b.as_ref(), [byte], "keystroke {i}"),
                other => panic!("{other:?}"),
            }
            took.push(t.elapsed());
        }
        took.sort();
        let [tenth, median, p95] = [10, 50, 95].map(|p| took[took.len() * p / 100]);
        let all = format!("10th percentile {tenth:?}, median {median:?}, p95 {p95:?}");
        eprintln!("keystroke echo over loopback: {all}");
        assert!(tenth < Duration::from_millis(10), "{all}");
        assert!(median < Duration::from_millis(100), "{all}");
        assert!(p95 < Duration::from_millis(500), "{all}");
    }

    #[tokio::test]
    async fn start_for_unknown_or_bad_session_is_refused() {
        let r = rig(true).await;
        for (session, says) in [
            ("bbbb2222-0000-0000-0000-000000000002", "unknown session"),
            ("../aaaa1111", "not a session id"),
        ] {
            let mut ws = open(&r, session).await;
            match next_control(&mut ws).await {
                Control::Error { message } => assert!(message.contains(says), "{message}"),
                other => panic!("{other:?}"),
            }
            closes(&mut ws).await;
        }
        assert!(!r.agent.fake_dir().join("attached").exists());
    }

    #[tokio::test]
    async fn attach_off_in_config_is_refused() {
        let r = rig(false).await;
        let snap: Value =
            r.f.req("GET", "/fleet/v1/sessions", Some(&r.view), None)
                .await
                .json()
                .await
                .unwrap();
        let caps = &snap["machines"][0]["capabilities"];
        assert!(
            caps.as_array().unwrap().iter().any(|c| c == "dispatch"),
            "{caps}"
        );
        assert!(
            !caps.as_array().unwrap().iter().any(|c| c == "attach"),
            "{caps}"
        );
        let (status, body) = grant(&r.f, &r.view, "laptop").await;
        assert_eq!(status, 409, "{body}");
    }

    #[tokio::test]
    async fn link_loss_hangs_up_the_child() {
        let r = rig(true).await;
        let mut ws = open(&r, SESSION).await;
        output_until(&mut ws, "size=30 100").await;
        ws.close(None).await.unwrap();
        drop(ws);
        let hup = r.agent.fake_dir().join("hup");
        crate::support::until(
            "the child is hung up",
            Duration::from_secs(3),
            Duration::from_millis(50),
            async || hup.exists().then_some(()),
        )
        .await;
        crate::support::eventually("attach forgotten", || async {
            r.f.auth.tunnel_count() == 0
        })
        .await;
    }

    /// `pooltime view attach-pty` (the built binary) in a PTY of 100x30, as the view's relay
    /// runs it: a view joined to the rig's server in a scratch `POOLTIME_HOME`, `TERM` =
    /// `screen-256color`, no `COLORTERM` or `TERM_PROGRAM`, and `env` besides.
    struct Helper {
        child: std::process::Child,
        master: std::os::fd::OwnedFd,
        out: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        reader: std::thread::JoinHandle<()>,
        _home: tempfile::TempDir,
    }

    async fn helper(f: &Fleet, args: &[&str], env: &[(&str, &str)]) -> Helper {
        helper_by(f, None, args, env).await
    }

    /// [`helper`], which reaches the server at the port `by` instead of its own.
    async fn helper_by(f: &Fleet, by: Option<u16>, args: &[&str], env: &[(&str, &str)]) -> Helper {
        use pooltime::fleet::attach::pty;
        use pooltime::fleet::server::auth::{CodeTrust, JOIN_TTL};
        use std::io::Read;

        let home = tempfile::tempdir().unwrap();
        let code = f
            .auth
            .auth
            .create_join_code(
                Role::View,
                "desk",
                JOIN_TTL,
                &f.base,
                CodeTrust::Pinned(&f.fingerprint),
            )
            .unwrap();
        pooltime::fleet::view::client::join(&home.path().join("fleet"), &code)
            .await
            .unwrap();
        if let Some(port) = by {
            let file = home.path().join("fleet/view.toml");
            let text = std::fs::read_to_string(&file).unwrap();
            let other = text.replace(&f.base, &format!("https://127.0.0.1:{port}"));
            assert_ne!(text, other);
            std::fs::write(&file, other).unwrap();
        }
        let (master, slave) = pty::open_pty(Some(pty::winsize(100, 30))).unwrap();
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
        cmd.env("POOLTIME_HOME", home.path())
            .env("TERM", "screen-256color")
            .env_remove("COLORTERM")
            .env_remove("TERM_PROGRAM")
            .env_remove("TERM_PROGRAM_VERSION")
            .envs(env.iter().copied())
            .args(["view", "attach-pty"])
            .args(args);
        if !args.contains(&"--machine") {
            cmd.args(["--machine", "laptop"]);
        }
        let child = pty::spawn_in_pty(&mut cmd, slave).unwrap();
        // `cmd` holds the slave as stdio: release it so the master sees the helper's end.
        drop(cmd);
        let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut reader = std::fs::File::from(master.try_clone().unwrap());
        let sink = out.clone();
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            // EIO once the helper (the slave's last holder) is gone.
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Helper {
            child,
            master,
            out,
            reader,
            _home: home,
        }
    }

    impl Helper {
        fn output(&self) -> String {
            String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned()
        }

        /// Everything it printed, once that contains `needle`.
        async fn shows(&self, needle: &str) -> String {
            crate::support::until(
                needle,
                Duration::from_secs(15),
                Duration::from_millis(20),
                async || {
                    let out = self.output();
                    out.contains(needle).then_some(out)
                },
            )
            .await
        }

        /// Type `bytes` at it.
        fn keys(&self, bytes: &[u8]) {
            use std::io::Write;
            use std::os::fd::AsFd;
            let mut f = std::fs::File::from(self.master.as_fd().try_clone_to_owned().unwrap());
            if let Err(e) = f.write_all(bytes) {
                panic!("typing at the helper: {e}; it printed: {:?}", self.output());
            }
        }

        /// Resize its terminal, as the view's relay does.
        fn resize(&self, cols: u16, rows: u16) {
            use std::os::fd::AsRawFd;
            pooltime::fleet::attach::pty::set_size(self.master.as_raw_fd(), cols, rows);
            // SAFETY: plain kill of our own child.
            unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGWINCH) };
        }

        /// How it ended, once all it printed is in [`Helper::output`].
        async fn exit_code(&mut self) -> Option<i32> {
            let child = &mut self.child;
            let code = crate::support::until(
                "the helper exits",
                Duration::from_secs(15),
                Duration::from_millis(20),
                async || child.try_wait().unwrap(),
            )
            .await
            .code();
            crate::support::eventually("the helper's last words are read", || async {
                self.reader.is_finished()
            })
            .await;
            code
        }
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn helper_relays_a_session() {
        let r = rig(true).await;
        let env = [
            ("COLORTERM", "24bit"),
            ("TERM_PROGRAM", "iTerm.app"),
            ("TERM_PROGRAM_VERSION", "3.7.9"),
        ];
        let mut h = helper(&r.f, &["--session", SESSION], &env).await;
        let out = h.shows("size=30 100").await;
        assert!(out.contains("argv=attach aaaa1111 "), "{out}");
        assert!(out.contains("term=screen-256color "), "{out}");
        // The view's terminal is named, so Claude Code there tells Shift+Enter from Enter.
        h.shows("colorterm=truecolor term_program=iTerm.app/3.7.9")
            .await;
        h.keys(b"hi\r");
        h.shows("got:hi").await;
        h.resize(120, 40);
        // The resize and the keys go separately: ask until the new size has arrived.
        crate::support::until(
            "the new size",
            Duration::from_secs(15),
            Duration::from_millis(200),
            async || {
                h.keys(b"size\r");
                h.output().contains("size=40 120").then_some(())
            },
        )
        .await;
        h.keys(b"q\r");
        assert_eq!(h.exit_code().await, Some(3));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn helper_spare_waits_for_its_session() {
        let r = rig(true).await;
        let mut h = helper(&r.f, &["--spare"], &[]).await;
        crate::support::eventually("the spare is connected", || async {
            r.f.auth.tunnel_count() == 1
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!r.agent.fake_dir().join("attached").exists());
        h.keys(format!("{SESSION}\n").as_bytes());
        let out = h.shows("size=30 100").await;
        assert!(out.contains("argv=attach aaaa1111 "), "{out}");
        assert!(out.contains("colorterm=none"), "{out}");
        h.shows("term_program=none/none").await;
        h.keys(b"hi\r");
        h.shows("got:hi").await;
        h.keys(b"q\r");
        assert_eq!(h.exit_code().await, Some(3));
        // Read with no echo.
        assert!(!h.output().contains(SESSION), "{}", h.output());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn helper_shows_an_error_and_exits_1() {
        let r = rig(true).await;
        let mut h = helper(
            &r.f,
            &["--session", "bbbb2222-0000-0000-0000-000000000002"],
            &[],
        )
        .await;
        assert_eq!(h.exit_code().await, Some(1));
        let out = h.shows("unknown session").await;
        let last = out.trim_end().lines().last().unwrap_or_default();
        assert!(last.contains("unknown session"), "{out:?}");
        assert!(out.ends_with("\r\n"), "{out:?}");
        assert!(!r.agent.fake_dir().join("attached").exists());
    }

    /// The way to the server at a port of its own, which drops the first `drops` connections; and how many came.
    async fn blinking(
        f: &Fleet,
        drops: usize,
    ) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let to: u16 = f.base.rsplit(':').next().unwrap().parse().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let came = std::sync::Arc::new(AtomicUsize::new(0));
        let count = came.clone();
        tokio::spawn(async move {
            while let Ok((mut from, _)) = listener.accept().await {
                if count.fetch_add(1, Ordering::SeqCst) < drops {
                    continue;
                }
                tokio::spawn(async move {
                    let mut to = tokio::net::TcpStream::connect(("127.0.0.1", to))
                        .await
                        .unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
                });
            }
        });
        (port, came)
    }

    /// The connection fails for a moment while a session is opened: it is tried again, and what was typed
    /// meanwhile goes to the session. An answer of the server's is final.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_blip_while_a_session_is_opened_is_waited_out() {
        let r = rig(true).await;
        let (port, came) = blinking(&r.f, 3).await;
        let mut h = helper_by(&r.f, Some(port), &["--session", SESSION], &[]).await;
        h.keys(b"early\r");
        h.shows("size=30 100").await;
        h.shows("got:early").await;
        h.keys(b"q\r");
        assert_eq!(h.exit_code().await, Some(3));
        assert!(came.load(std::sync::atomic::Ordering::SeqCst) > 3);

        // No machine of that name: asked once.
        let (port, came) = blinking(&r.f, 0).await;
        let mut h = helper_by(
            &r.f,
            Some(port),
            &["--session", SESSION, "--machine", "attic"],
            &[],
        )
        .await;
        assert_eq!(h.exit_code().await, Some(1));
        assert_eq!(
            came.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "{}",
            h.output()
        );

        // It never comes back: given up, in plain words.
        let (port, _) = blinking(&r.f, usize::MAX).await;
        let args = ["--session", SESSION, "--give-up-secs", "1"];
        let mut h = helper_by(&r.f, Some(port), &args, &[]).await;
        assert_eq!(h.exit_code().await, Some(1));
        assert!(
            h.output().contains("the fleet server can't be reached"),
            "{}",
            h.output()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reconnects_after_the_agent_restarts() {
        let mut r = rig(true).await;
        let mut h = helper(&r.f, &["--session", SESSION], &[]).await;
        h.shows("size=30 100").await;
        // As an agent restart does: its process (here its runtime) ends, and with it the
        // attach and its websocket.
        r.agent.stop().await;
        h.keys(b"gone1\r");
        // And once more while it reconnects (its new stream waits for an agent).
        tokio::time::sleep(Duration::from_millis(800)).await;
        h.keys(b"gone2\r");
        r.agent.restart().await;
        crate::support::until(
            "a second attach",
            Duration::from_secs(30),
            Duration::from_millis(50),
            async || (h.output().matches("argv=attach").count() == 2).then_some(()),
        )
        .await;
        h.keys(b"hi\r");
        h.shows("got:hi").await;
        h.keys(b"q\r");
        assert_eq!(h.exit_code().await, Some(3));
        let out = h.output();
        assert!(!out.contains("gone"), "{out}");
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    /// The helper's mark `body` for the relay ([`pooltime::fleet::view::marks`]) with [`TOKEN`].
    fn mark(body: &str) -> String {
        format!("\x1b_pooltime-attach;{TOKEN};{body}\x1b\\")
    }

    /// [`helper`] for `--session SESSION`, as the view's relay starts it: with a token for its
    /// marks.
    async fn marked_helper(f: &Fleet, more: &[&str]) -> Helper {
        let mut args = vec!["--session", SESSION];
        args.extend_from_slice(more);
        helper(f, &args, &[(pooltime::fleet::view::marks::ENV, TOKEN)]).await
    }

    /// The fleet server restarts (onto an update, say) while a session is open: the helper
    /// tells the relay the link went, gets it back once the server and the machine's agent
    /// are up again, says so before the new attach's first output, and the session goes on.
    /// Keys typed meanwhile never reach it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_server_restart_reattaches_the_session() {
        let (f, mut server) = start_restarting().await;
        let r = rig_on(f, FAKE_CLAUDE, true).await;
        let env = [
            (pooltime::fleet::view::marks::ENV, TOKEN),
            ("TERM_PROGRAM", "iTerm.app"),
            ("TERM_PROGRAM_VERSION", "3.7.9"),
        ];
        let mut h = helper(&r.f, &["--session", SESSION], &env).await;
        h.shows("size=30 100").await;
        server.restart().await;
        h.shows(&mark("lost;laptop")).await;
        h.keys(b"gone1\r");
        crate::support::until(
            "a second attach",
            Duration::from_secs(60),
            Duration::from_millis(50),
            async || (h.output().matches("argv=attach").count() == 2).then_some(()),
        )
        .await;
        h.keys(b"hi\r");
        h.shows("got:hi").await;
        h.keys(b"q\r");
        assert_eq!(h.exit_code().await, Some(3));
        let out = h.output();
        assert!(!out.contains("gone"), "{out}");
        let lost = out.find(&mark("lost;laptop")).unwrap();
        let back = out.find(&mark("back")).expect("a back mark");
        let second = out.rfind("argv=attach").unwrap();
        assert!(lost < back && back < second, "{out:?}");
        // Said once each.
        assert_eq!(out.matches("\x1b_pooltime-attach;").count(), 2, "{out:?}");
        // The new attach is told the terminal's name again: Shift+Enter still works there.
        let again = &out[second..];
        assert!(again.contains("term_program=iTerm.app/3.7.9"), "{again:?}");
    }

    /// An agent before this release reports its own hang-up of `claude attach` (before it
    /// restarts onto an update) as an exit, 129: not the session's end, so it is opened again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_attach_ended_by_a_hangup_is_opened_again() {
        let r = rig(true).await;
        let mut h = marked_helper(&r.f, &[]).await;
        h.shows("size=30 100").await;
        h.keys(b"h\r");
        crate::support::until(
            "a second attach",
            Duration::from_secs(30),
            Duration::from_millis(50),
            async || (h.output().matches("argv=attach").count() == 2).then_some(()),
        )
        .await;
        h.keys(b"hi\r");
        h.shows("got:hi").await;
        h.keys(b"q\r");
        assert_eq!(h.exit_code().await, Some(3));
        let out = h.output();
        assert!(out.contains(&mark("lost;laptop")), "{out:?}");
        assert!(out.contains(&mark("back")), "{out:?}");
    }

    /// The link comes back but the session is gone (its machine no longer lists it): that is
    /// its end, said to the relay with the machine's reason.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_gone_when_the_link_is_back_ends_saying_why() {
        let mut r = rig(true).await;
        let mut h = marked_helper(&r.f, &[]).await;
        h.shows("size=30 100").await;
        r.agent.stop().await;
        h.shows(&mark("lost;laptop")).await;
        std::fs::write(r.agent.fake_dir().join("agents.json"), "[]").unwrap();
        r.agent.restart().await;
        assert_eq!(h.exit_code().await, Some(1));
        let out = h.output();
        let fail = out
            .split(&format!("\x1b_pooltime-attach;{TOKEN};fail;"))
            .nth(1)
            .and_then(|t| t.split_once("\x1b\\"))
            .map(|(m, _)| m.to_owned())
            .unwrap_or_default();
        assert!(fail.contains("unknown session"), "{out:?}");
        assert_eq!(out.matches("argv=attach").count(), 1, "{out:?}");
    }

    /// The link never comes back: after its budget the helper ends, telling the relay why.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn helper_gives_up_when_the_link_never_comes_back() {
        let mut r = rig(true).await;
        let mut h = marked_helper(&r.f, &["--give-up-secs", "3"]).await;
        h.shows("size=30 100").await;
        let t0 = std::time::Instant::now();
        r.agent.stop().await;
        assert_eq!(h.exit_code().await, Some(1));
        assert!(t0.elapsed() >= Duration::from_secs(3), "{:?}", t0.elapsed());
        let out = h.output();
        let lost = out.find(&mark("lost;laptop")).expect("a lost mark");
        let fail = out
            .find(&format!(
                "\x1b_pooltime-attach;{TOKEN};fail;lost the connection to laptop"
            ))
            .expect("a fail mark");
        assert!(lost < fail, "{out:?}");
        let last = out.trim_end().lines().last().unwrap_or_default().to_owned();
        assert!(
            last.contains("tried for 3s, the session goes on there"),
            "{out:?}"
        );
    }

    /// A spare whose link goes while it waits (an agent restart, then grants refused for a
    /// while) still opens the session it is handed meanwhile: the id typed while it reconnects
    /// is kept, never dropped as a started session's keys are.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_spare_handed_its_session_while_reconnecting_still_opens_it() {
        let mut r = rig(true).await;
        let mut h = helper(&r.f, &["--spare"], &[]).await;
        // Joined by the agent, not only granted: a spare still waiting for its machine would
        // be handed to the restarted agent below, which refuses it (and that ends a helper).
        crate::support::eventually("the spare is joined by its machine", || async {
            r.f.auth.open_tunnel_count() == 1
        })
        .await;
        // The agent comes back with attach off: its stream is gone and every grant refused,
        // so the spare stays in its reconnect loop. The helper is paused meanwhile: had it asked
        // again before the server heard the new report, the agent itself would refuse the stream,
        // which ends a helper at once (a refusal, not a lost link).
        let pid = h.child.id() as libc::pid_t;
        // SAFETY: plain kill of our own child.
        unsafe { libc::kill(pid, libc::SIGSTOP) };
        r.agent.configure(|c| c.attach.enabled = false);
        r.agent.restart().await;
        crate::support::eventually("grants are refused", || async {
            grant(&r.f, &r.view, "laptop").await.0 == 409
        })
        .await;
        // SAFETY: as above.
        unsafe { libc::kill(pid, libc::SIGCONT) };
        tokio::time::sleep(Duration::from_millis(500)).await;
        h.keys(format!("{SESSION}\n").as_bytes());
        tokio::time::sleep(Duration::from_millis(500)).await;
        r.agent.configure(|c| c.attach.enabled = true);
        r.agent.restart().await;
        let out = h.shows("size=30 100").await;
        assert!(out.contains("argv=attach aaaa1111 "), "{out}");
        h.keys(b"hi\r");
        h.shows("got:hi").await;
        h.keys(b"q\r");
        assert_eq!(h.exit_code().await, Some(3));
        assert!(!h.output().contains(SESSION), "{}", h.output());
    }

    /// A scripted machine that answers every attach it is asked for with `answer` (an error,
    /// or none) without ever joining the stream; counts what it was asked in `asked`.
    async fn answering(
        f: &Fleet,
        token: &str,
        answer: Option<&str>,
        asked: &std::sync::atomic::AtomicUsize,
    ) {
        use pooltime::fleet::proto::{Command as FleetCommand, CommandResult, QueuedCommand};
        loop {
            let cmds: Vec<QueuedCommand> = f
                .req("GET", "/fleet/v1/commands?wait=5", Some(token), None)
                .await
                .json()
                .await
                .unwrap_or_default();
            for c in cmds {
                if matches!(c.command, FleetCommand::OpenAttach { .. }) {
                    asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let no = CommandResult {
                        ok: false,
                        error: answer.map(str::to_owned),
                        ..Default::default()
                    };
                    let path = format!("/fleet/v1/commands/{}/result", c.id);
                    f.req("POST", &path, Some(token), Some(json!(no))).await;
                }
            }
        }
    }

    /// A machine that refuses the attach (its limit, say): the server closes the stream with
    /// the machine's reason before anything starts, and the helper ends at once saying it,
    /// rather than asking again until its budget runs out.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn helper_ends_at_once_when_the_machine_refuses() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let f = start(Settings::default()).await;
        let laptop = f.join(Role::Machine, "laptop").await;
        f.report(&laptop, &with_caps(&["attach"])).await;
        let asked = AtomicUsize::new(0);
        let refuse = answering(&f, &laptop, Some("too many attach streams here"), &asked);
        let t0 = std::time::Instant::now();
        let check = async {
            let mut h = helper(&f, &["--session", SESSION, "--give-up-secs", "60"], &[]).await;
            assert_eq!(h.exit_code().await, Some(1));
            h.output()
        };
        let out = tokio::select! {
            out = check => out,
            _ = refuse => unreachable!(),
        };
        let last = out.trim_end().lines().last().unwrap_or_default().to_owned();
        assert_eq!(last, "too many attach streams here", "{out:?}");
        assert!(out.ends_with("\r\n"), "{out:?}");
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    }

    /// A refusal with no reason of its own is still a refusal, said in attach's words.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refusal_without_a_reason_says_the_machine_refused_the_session() {
        use std::sync::atomic::AtomicUsize;

        let f = start(Settings::default()).await;
        let laptop = f.join(Role::Machine, "laptop").await;
        f.report(&laptop, &with_caps(&["attach"])).await;
        let asked = AtomicUsize::new(0);
        let refuse = answering(&f, &laptop, None, &asked);
        let check = async {
            let mut h = helper(&f, &["--session", SESSION, "--give-up-secs", "60"], &[]).await;
            assert_eq!(h.exit_code().await, Some(1));
            h.output()
        };
        let out = tokio::select! {
            out = check => out,
            _ = refuse => unreachable!(),
        };
        let last = out.trim_end().lines().last().unwrap_or_default().to_owned();
        assert_eq!(last, "the machine refused to open the session", "{out:?}");
    }

    /// New streams that never get going without the machine refusing them (here each closed
    /// with the server's "didn't answer", as when the machine never joins): the helper must
    /// not take one for a link it got back. One budget runs over all of them, and it gives up
    /// saying why.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn helper_gives_up_when_no_new_stream_is_answered() {
        use pooltime::fleet::server::tunnel::NO_ANSWER;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let f = start(Settings::default()).await;
        let laptop = f.join(Role::Machine, "laptop").await;
        f.report(&laptop, &with_caps(&["attach"])).await;
        let asked = AtomicUsize::new(0);
        // The server's own no-answer close takes 30 s a stream; the machine saying the same
        // makes it come at once.
        let silent = answering(&f, &laptop, Some(NO_ANSWER), &asked);
        let t0 = std::time::Instant::now();
        let check = async {
            let mut h = helper(&f, &["--session", SESSION, "--give-up-secs", "3"], &[]).await;
            assert_eq!(h.exit_code().await, Some(1));
            h.output()
        };
        let out = tokio::select! {
            out = check => out,
            _ = silent => unreachable!(),
        };
        let last = out.trim_end().lines().last().unwrap_or_default().to_owned();
        assert!(
            last.contains(&format!("lost the connection to laptop: {NO_ANSWER}")),
            "{out:?}"
        );
        // 3 s: the first stream, then tries after 0.2, 0.5 and 1 s (2 s more would pass it).
        let n = asked.load(Ordering::SeqCst);
        assert!((2..=5).contains(&n), "{n} grants");
        assert!(t0.elapsed() < Duration::from_secs(12), "{:?}", t0.elapsed());
    }

    /// Idle for longer than the server lets a silent half live: its pings are answered, so the
    /// stream stays as it is (no reconnect) and keys still go through.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_idle_session_stays_open() {
        let r = rig(true).await;
        let mut h = helper(&r.f, &["--session", SESSION], &[]).await;
        h.shows("size=30 100").await;
        let dead = pooltime::fleet::server::tunnel::ATTACH_DEAD_AFTER;
        tokio::time::sleep(dead + Duration::from_secs(2)).await;
        h.keys(b"hi\r");
        h.shows("got:hi").await;
        assert_eq!(h.output().matches("argv=attach").count(), 1);
        h.keys(b"q\r");
        assert_eq!(h.exit_code().await, Some(3));
    }

    /// SIGHUP (its terminal went) or SIGTERM ends it with 1, not by the signal.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn helper_ends_on_hangup_or_term() {
        let r = rig(true).await;
        for sig in [libc::SIGHUP, libc::SIGTERM] {
            let mut h = helper(&r.f, &["--session", SESSION], &[]).await;
            h.shows("size=30 100").await;
            // SAFETY: plain kill of our own child.
            unsafe { libc::kill(h.child.id() as libc::pid_t, sig) };
            assert_eq!(h.exit_code().await, Some(1), "signal {sig}");
        }
    }
}
