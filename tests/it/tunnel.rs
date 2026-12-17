//! Port tunnels through a scratch fleet server on loopback: grants, pairing, and (with a real
//! agent) bytes to a local HTTP and websocket server.

use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pooltime::fleet::proto::{MachineReport, PortInfo};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use pooltime::fleet::tls::{self, Trust};
use pooltime::fleet::tunnel::client::Dialer;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use crate::fleet_server::{machine, start, Fleet};

/// The server's certificate in a file, as an agent pins it.
async fn pinned_cert(f: &Fleet, dir: &tempfile::TempDir) -> PathBuf {
    let pem = tls::join_trust(&f.base, &f.fingerprint).await.unwrap();
    let path = dir.path().join("server.pem");
    std::fs::write(&path, pem).unwrap();
    path
}

fn with_ports(mut m: MachineReport, caps: &[&str], ports: &[u16]) -> MachineReport {
    m.capabilities.extend(caps.iter().map(|c| c.to_string()));
    m.sessions[0].ports = ports
        .iter()
        .map(|p| PortInfo {
            port: *p,
            process: "node".into(),
        })
        .collect();
    m
}

async fn grant(f: &Fleet, view: &str, body: Value) -> (u16, Value) {
    let r = f
        .req("POST", "/fleet/v1/tunnels", Some(view), Some(body))
        .await;
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn grant_refuses_unowned_port() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "laptop").await;
    let old = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "phone").await;
    f.report(
        &m,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[5173]),
    )
    .await;
    f.report(
        &old,
        &with_ports(machine("mini", &["app"], 1), &[], &[5173]),
    )
    .await;

    let (status, body) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
    assert_eq!(status, 200, "{body}");
    let id = body["id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    assert_eq!(body["expires_in"], 30);

    let (status, body) = grant(&f, &v, json!({"machine": "laptop", "port": 5432})).await;
    assert_eq!(status, 403, "{body}");
    assert!(body["error"].as_str().unwrap().contains("5432"), "{body}");
    // A machine whose agent doesn't open tunnels, and one that isn't there.
    let (status, _) = grant(&f, &v, json!({"machine": "mini", "port": 5173})).await;
    assert_eq!(status, 409);
    let (status, _) = grant(&f, &v, json!({"machine": "nowhere", "port": 5173})).await;
    assert_eq!(status, 404);
    // Only views ask for tunnels.
    let r = f
        .req(
            "POST",
            "/fleet/v1/tunnels",
            Some(&m),
            Some(json!({"machine": "laptop", "port": 5173})),
        )
        .await;
    assert_eq!(r.status(), 403);
    // The snapshot says this server pairs tunnels.
    let snap: Value = f
        .req("GET", "/fleet/v1/sessions", Some(&v), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(snap["server_capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("tunnel")));
    assert_eq!(snap["sessions"][0]["ports"][0]["port"], 5173);
}

#[tokio::test]
async fn internal_tokens_cant_open_tunnels() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "laptop").await;
    f.report(
        &m,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[5173]),
    )
    .await;
    // The daemon's plugin host has a view token of its own; it reads, it doesn't tunnel.
    let plugins = f
        .auth
        .auth
        .issue_internal("plugins:daemon", Role::View)
        .unwrap();
    let (status, body) = grant(&f, &plugins, json!({"machine": "laptop", "port": 5173})).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["error"], "port tunnels need a joined view's token");
    assert_eq!(f.auth.tunnel_count(), 0);
    // A joined view gets its grant.
    let v = f.join(Role::View, "phone").await;
    let (status, _) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn grant_refuses_any_port_without_capability() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(
        &m,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[]),
    )
    .await;
    let any = json!({"machine": "laptop", "port": 6379, "any_port": true});
    let (status, body) = grant(&f, &v, any.clone()).await;
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("any_port"),
        "{body}"
    );
    f.report(
        &m,
        &with_ports(
            machine("laptop", &["app"], 1),
            &["tunnel", "tunnel_any_port"],
            &[],
        ),
    )
    .await;
    let (status, body) = grant(&f, &v, any).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn limits_return_429_over_http() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(
        &m,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[5173]),
    )
    .await;
    for _ in 0..32 {
        let (status, _) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
        assert_eq!(status, 200);
    }
    let (status, body) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
    assert_eq!(status, 429, "{body}");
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
async fn agent_side_needs_that_machines_token() {
    let f = start(Settings::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let cert = pinned_cert(&f, &dir).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let mini = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "phone").await;
    f.report(
        &laptop,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[5173]),
    )
    .await;
    f.report(
        &mini,
        &with_ports(machine("mini", &["app"], 1), &["tunnel"], &[]),
    )
    .await;
    let (_, body) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
    let id = body["id"].as_str().unwrap().to_owned();
    let dial = |token: &str| Dialer::new(&f.base, Trust::Pinned, &cert, token).unwrap();

    // The agent can't come before the view.
    let early = dial(&laptop)
        .dial(&format!("/fleet/v1/tunnels/{id}/agent"))
        .await
        .err()
        .unwrap();
    assert!(early.to_string().contains("404"), "{early}");

    let mut view = dial(&v)
        .dial(&format!("/fleet/v1/tunnels/{id}/view"))
        .await
        .unwrap();
    // The machine is asked to open it.
    let polled: Value = f
        .req("GET", "/fleet/v1/commands?wait=5", Some(&laptop), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(polled[0]["command"]["kind"], "open_tunnel");
    assert_eq!(polled[0]["command"]["id"], id.as_str());
    assert_eq!(polled[0]["command"]["port"], 5173);

    for (token, status) in [(&mini, "403"), (&v, "403")] {
        let e = dial(token)
            .dial(&format!("/fleet/v1/tunnels/{id}/agent"))
            .await
            .err()
            .unwrap();
        assert!(e.to_string().contains(status), "{e}");
    }
    let mut agent = dial(&laptop)
        .dial(&format!("/fleet/v1/tunnels/{id}/agent"))
        .await
        .unwrap();
    view.send(Message::Binary(b"GET / HTTP/1.1\r\n\r\n".to_vec().into()))
        .await
        .unwrap();
    assert_eq!(
        next_data(&mut agent).await,
        Message::Binary(b"GET / HTTP/1.1\r\n\r\n".to_vec().into())
    );
    agent
        .send(Message::Binary(b"HTTP/1.1 200 OK\r\n".to_vec().into()))
        .await
        .unwrap();
    assert_eq!(
        next_data(&mut view).await,
        Message::Binary(b"HTTP/1.1 200 OK\r\n".to_vec().into())
    );
    // The id is used up.
    let again = dial(&v)
        .dial(&format!("/fleet/v1/tunnels/{id}/view"))
        .await
        .err()
        .unwrap();
    assert!(again.to_string().contains("404"), "{again}");
    // The agent closing closes the view, and the tunnel is forgotten.
    agent.close(None).await.unwrap();
    assert!(matches!(next_data(&mut view).await, Message::Close(_)));
    crate::support::eventually("tunnel forgotten", || async { f.auth.tunnel_count() == 0 }).await;
}

#[tokio::test]
async fn an_agent_refusal_closes_the_view_with_its_message() {
    let f = start(Settings::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let cert = pinned_cert(&f, &dir).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(
        &laptop,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[5173]),
    )
    .await;
    let (_, body) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
    let id = body["id"].as_str().unwrap().to_owned();
    let mut view = Dialer::new(&f.base, Trust::Pinned, &cert, &v)
        .unwrap()
        .dial(&format!("/fleet/v1/tunnels/{id}/view"))
        .await
        .unwrap();
    let polled: Value = f
        .req("GET", "/fleet/v1/commands?wait=5", Some(&laptop), None)
        .await
        .json()
        .await
        .unwrap();
    let cid = polled[0]["id"].as_str().unwrap();
    let r = f
        .req(
            "POST",
            &format!("/fleet/v1/commands/{cid}/result"),
            Some(&laptop),
            Some(json!({"ok": false, "error": "nothing is listening on 5173 on laptop"})),
        )
        .await;
    assert_eq!(r.status(), 204);
    match next_data(&mut view).await {
        Message::Close(Some(frame)) => {
            assert_eq!(
                frame.reason.as_str(),
                "nothing is listening on 5173 on laptop"
            )
        }
        m => panic!("expected a close, got {m:?}"),
    }
}

// ---- End to end: a real agent, a local dev server, and a stand-in for the phone app. ----

mod e2e {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use axum::extract::ws::{Message as AxMessage, WebSocketUpgrade};
    use axum::routing::{get, post};
    use pooltime::fleet::agent::{self, AgentConfig};
    use pooltime::fleet::claude::ClaudeCli;
    use pooltime::fleet::server::auth::{CodeTrust, JOIN_TTL};
    use pooltime::fleet::tunnel::agent::pipe;

    use super::*;

    const FAKE_CLAUDE: &str = r#"case "$1" in
  --version) echo "2.1.99 (Claude Code)" ;;
  agents) cat "$FAKE_DIR/agents.json" ;;
esac
"#;

    /// A dev server: pages, a form that sets a cookie, a large body that counts what it has
    /// produced (`/produced`), and `/ws` echoing websocket messages (like an HMR socket).
    async fn dev_server(produced: Arc<AtomicU64>) -> u16 {
        let count = produced.clone();
        let app = axum::Router::new()
            .route("/", get(|| async { "hello from the dev server" }))
            .route(
                "/produced",
                get(move || {
                    let n = count.load(Ordering::Relaxed);
                    async move { n.to_string() }
                }),
            )
            .route(
                "/form",
                post(|headers: axum::http::HeaderMap, body: String| async move {
                    let cookie = headers
                        .get("cookie")
                        .and_then(|c| c.to_str().ok())
                        .unwrap_or("none")
                        .to_owned();
                    (
                        [("set-cookie", "sid=abc123; Path=/")],
                        format!("got {body}; cookie {cookie}"),
                    )
                }),
            )
            .route(
                "/big",
                get(move || {
                    let produced = produced.clone();
                    async move {
                        let chunks = futures_util::stream::iter(0..BIG_CHUNKS).map(move |i| {
                            produced.fetch_add(CHUNK as u64, Ordering::Relaxed);
                            Ok::<_, std::convert::Infallible>(bytes::Bytes::from(vec![
                                (i % 251)
                                    as u8;
                                CHUNK
                            ]))
                        });
                        axum::body::Body::from_stream(chunks)
                    }
                }),
            )
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    "slow"
                }),
            )
            .route(
                "/ws",
                get(|ws: WebSocketUpgrade| async move {
                    ws.on_upgrade(|mut s| async move {
                        while let Some(Ok(m)) = s.next().await {
                            if let AxMessage::Text(t) = m {
                                let _ = s.send(AxMessage::Text(format!("echo {t}").into())).await;
                            }
                        }
                    })
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        port
    }

    const CHUNK: usize = 64 << 10;
    const BIG_CHUNKS: usize = 1024; // 64 MiB

    /// Set for [`dev_server_child`] to run.
    const CHILD_ENV: &str = "POOLTIME_IT_TUNNEL_DEV_SERVER";

    /// The dev server in a process of its own (the agent never owns its own process's ports):
    /// this test binary again, running only this. It prints its port and serves until its stdin
    /// closes (the test that started it ended).
    #[test]
    #[ignore = "started by the end-to-end tunnel tests"]
    fn dev_server_child() {
        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let port = dev_server(Arc::new(AtomicU64::new(0))).await;
            println!("DEV_PORT {port}");
            let _ = tokio::task::spawn_blocking(|| {
                std::io::copy(&mut std::io::stdin(), &mut std::io::sink())
            })
            .await;
        });
    }

    /// Start [`dev_server_child`]: the child and its port.
    async fn spawn_dev_server() -> (std::process::Child, u16) {
        use std::io::BufRead;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "tunnel::e2e::dev_server_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let port = tokio::task::spawn_blocking(move || {
            std::io::BufReader::new(out)
                .lines()
                .map_while(Result::ok)
                .find_map(|l| l.strip_prefix("DEV_PORT ").and_then(|p| p.parse().ok()))
        })
        .await
        .unwrap()
        .expect("the dev server process prints its port");
        (child, port)
    }

    struct Rig {
        f: Fleet,
        view: String,
        cert: PathBuf,
        dev_port: u16,
        dev: std::process::Child,
        stop: Option<tokio::sync::oneshot::Sender<()>>,
        _dirs: Vec<tempfile::TempDir>,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            if let Some(s) = self.stop.take() {
                let _ = s.send(());
            }
            let _ = self.dev.kill();
            let _ = self.dev.wait();
        }
    }

    impl Rig {
        /// Bytes of `/big` the dev server has produced so far.
        async fn produced(&self) -> usize {
            reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(format!("http://127.0.0.1:{}/produced", self.dev_port))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
                .parse()
                .unwrap()
        }
    }

    /// A scratch server, a dev server (a child of this process), and an agent whose one session
    /// is this test process (so the dev server's port is the session's).
    async fn rig() -> Rig {
        let f = start(Settings::default()).await;
        let (dev, dev_port) = spawn_dev_server().await;
        let (fake, fleet_dir, certs) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        let p = fake.path();
        std::fs::write(p.join("claude.sh"), FAKE_CLAUDE).unwrap();
        std::fs::create_dir(p.join("config")).unwrap();
        std::fs::write(
            p.join("agents.json"),
            json!([{
                "id": "aaaa1111", "sessionId": "aaaa1111-0000-0000-0000-000000000001",
                "name": "dev", "cwd": "/nonexistent/app", "kind": "background",
                "state": "working", "pid": std::process::id()
            }])
            .to_string(),
        )
        .unwrap();
        let code = f
            .auth
            .auth
            .create_join_code(
                Role::Machine,
                "laptop",
                JOIN_TTL,
                &f.base,
                CodeTrust::Pinned(&f.fingerprint),
            )
            .unwrap();
        agent::join(fleet_dir.path(), &code).await.unwrap();
        let mut cfg = AgentConfig::load(fleet_dir.path()).unwrap();
        let argv = vec!["sh".into(), p.join("claude.sh").to_string_lossy().into()];
        cfg.claude = argv.clone();
        cfg.auto_update = false;
        cfg.cleanup.enabled = false;
        let mut cli = ClaudeCli::new(argv);
        cli.config_dir = Some(p.join("config"));
        cli.env
            .insert("FAKE_DIR".into(), p.to_string_lossy().into());
        let (stop, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = agent::run(cfg, cli, async {
                let _ = rx.await;
            })
            .await;
        });
        let view = f.join(Role::View, "phone").await;
        let cert = pinned_cert(&f, &certs).await;
        // The agent reports the dev server's port on its session.
        crate::support::eventually("the session's port is reported", || async {
            let snap: Value = f
                .req("GET", "/fleet/v1/sessions", Some(&view), None)
                .await
                .json()
                .await
                .unwrap_or(Value::Null);
            snap["sessions"][0]["ports"]
                .as_array()
                .is_some_and(|ps| ps.iter().any(|p| p["port"] == dev_port))
        })
        .await;
        Rig {
            f,
            view,
            cert,
            dev_port,
            dev,
            stop: Some(stop),
            _dirs: vec![fake, fleet_dir, certs],
        }
    }

    /// What the phone app does: listen on loopback, and for each connection get a grant, open
    /// the view websocket and pipe bytes. At most `cap` at once; more wait their turn.
    async fn phone(r: &Rig, cap: usize) -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let dialer = Dialer::new(&r.f.base, Trust::Pinned, &r.cert, &r.view).unwrap();
        let client = tls::pinned_client(&std::fs::read_to_string(&r.cert).unwrap()).unwrap();
        let (base, view, dev_port) = (r.f.base.clone(), r.view.clone(), r.dev_port);
        let permits = Arc::new(tokio::sync::Semaphore::new(cap));
        tokio::spawn(async move {
            while let Ok((tcp, _)) = l.accept().await {
                let (dialer, client, base, view) =
                    (dialer.clone(), client.clone(), base.clone(), view.clone());
                let permit = permits.clone().acquire_owned();
                tokio::spawn(async move {
                    let _permit = permit.await.unwrap();
                    let g: Value = client
                        .post(format!("{base}/fleet/v1/tunnels"))
                        .header(
                            pooltime::fleet::proto::VERSION_HEADER,
                            pooltime::fleet::proto::PROTOCOL_VERSION.to_string(),
                        )
                        .bearer_auth(&view)
                        .json(&json!({"machine": "laptop", "port": dev_port}))
                        .send()
                        .await
                        .unwrap()
                        .json()
                        .await
                        .unwrap();
                    let id = g["id"].as_str().expect("a grant").to_owned();
                    let ws = dialer
                        .dial(&format!("/fleet/v1/tunnels/{id}/view"))
                        .await
                        .unwrap();
                    pipe(tcp, ws).await;
                });
            }
        });
        port
    }

    fn http() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap()
    }

    async fn no_tunnels_left(r: &Rig) {
        crate::support::eventually("every tunnel closed", || async {
            r.f.auth.tunnel_count() == 0
        })
        .await;
    }

    #[tokio::test]
    async fn http_get_and_post_round_trip_through_the_tunnel() {
        let r = rig().await;
        let port = phone(&r, 32).await;
        let base = format!("http://127.0.0.1:{port}");
        let c = http();
        let page = c.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(page.status(), 200);
        assert_eq!(page.text().await.unwrap(), "hello from the dev server");
        let posted = c
            .post(format!("{base}/form"))
            .header("content-type", "application/x-www-form-urlencoded")
            .header("cookie", "sid=abc123")
            .body("name=pooltime&x=1")
            .send()
            .await
            .unwrap();
        assert_eq!(
            posted.headers()["set-cookie"].to_str().unwrap(),
            "sid=abc123; Path=/"
        );
        assert_eq!(
            posted.text().await.unwrap(),
            "got name=pooltime&x=1; cookie sid=abc123"
        );
        // The browser goes away: every half closes, nothing is left on the server.
        drop(c);
        no_tunnels_left(&r).await;
    }

    #[tokio::test]
    async fn websocket_upgrade_and_echo_through_the_tunnel() {
        let r = rig().await;
        let port = phone(&r, 32).await;
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let (mut ws, resp) =
            tokio_tungstenite::client_async(format!("ws://127.0.0.1:{port}/ws"), tcp)
                .await
                .unwrap();
        assert_eq!(resp.status(), 101);
        for msg in ["hmr update", "full-reload"] {
            ws.send(Message::Text(msg.into())).await.unwrap();
            assert_eq!(
                next_data(&mut ws).await,
                Message::Text(format!("echo {msg}").into())
            );
        }
        ws.close(None).await.unwrap();
        drop(ws);
        no_tunnels_left(&r).await;
    }

    #[tokio::test]
    async fn parallel_connections_under_the_limit() {
        let r = rig().await;
        let port = phone(&r, 32).await;
        let c = reqwest::Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(0)
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap();
        // An asset burst wider than the cap: the extra ones wait for a place, none deadlocks.
        let burst = (0..48).map(|_| {
            let c = c.clone();
            let url = format!("http://127.0.0.1:{port}/slow");
            async move { c.get(url).send().await?.text().await }
        });
        let all = tokio::time::timeout(
            Duration::from_secs(90),
            futures_util::future::join_all(burst),
        )
        .await
        .expect("the burst finishes");
        assert!(
            all.iter().all(|r| r.as_deref().ok() == Some("slow")),
            "{all:?}"
        );
        drop(c);
        no_tunnels_left(&r).await;
    }

    #[tokio::test]
    async fn large_body_streams_with_bounded_memory() {
        let r = rig().await;
        let port = phone(&r, 32).await;
        let mut resp = http()
            .get(format!("http://127.0.0.1:{port}/big"))
            .send()
            .await
            .unwrap();
        // A slow phone: read a little, then nothing for a while.
        let mut read = 0usize;
        while read < (1 << 20) {
            read += resp.chunk().await.unwrap().unwrap().len();
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let ahead = r.produced().await - read;
        // Socket buffers on four hops and a frame or two per side, not the 64 MiB body. Linux
        // grows each socket's buffers to several MiB on its own (25 MiB ahead was seen on CI),
        // so the bound is what would still catch unbounded buffering.
        assert!(ahead < 40 << 20, "the dev server ran {ahead} bytes ahead");
        // Then the rest arrives intact.
        let mut sum = 0u64;
        let mut total = read;
        while let Some(chunk) = resp.chunk().await.unwrap() {
            total += chunk.len();
            sum += chunk.iter().map(|b| *b as u64).sum::<u64>();
        }
        assert_eq!(total, CHUNK * BIG_CHUNKS);
        assert!(sum > 0);
        drop(resp);
        no_tunnels_left(&r).await;
    }
}
