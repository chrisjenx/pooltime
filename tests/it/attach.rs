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
use crate::fleet_server::{machine, start, Fleet};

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

/// With a real agent and a fake Claude Code whose `attach` prints its argv, folder, `TERM` and
/// size, echoes lines as `got:<line>`, prints its size again on `size`, and exits 3 on `q`.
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
    echo "argv=$* cwd=$PWD term=$TERM size=$(stty size)"
    while IFS= read -r line; do
      case "$line" in
        q) exit 3 ;;
        size) echo "size=$(stty size)" ;;
        *) echo "got:$line" ;;
      esac
    done ;;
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
        let f = start(Settings::default()).await;
        let certs = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let sessions = json!([{
            "id": "aaaa1111", "sessionId": SESSION,
            "name": "dev", "cwd": work.path().canonicalize().unwrap(), "kind": "background",
            "state": "working", "pid": std::process::id()
        }]);
        let agent =
            crate::fleet_rig::agent(&f, FAKE_CLAUDE, sessions, |c| c.attach.enabled = enabled)
                .await;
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
}
