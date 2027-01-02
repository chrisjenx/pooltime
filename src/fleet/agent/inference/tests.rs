use std::sync::Mutex;

use axum::http::{Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use tower::ServiceExt;

use super::*;
use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
use crate::fleet::server::{FleetState, Pool, Settings};
use crate::fleet::tls;

/// A fleet server on loopback over TLS, running in a stand-in pool (`pool`).
struct Rig {
    dir: tempfile::TempDir,
    state: Arc<FleetState>,
    url: String,
    cert: PathBuf,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Rig {
    async fn start(pool: Router) -> Rig {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        Rig::start_on(listener, pool).await
    }

    async fn start_on(listener: TcpListener, pool: Router) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let material = tls::load_or_create(&dir.path().join("tls"), None).unwrap();
        let cert = dir.path().join("agent-server.pem");
        std::fs::write(&cert, &material.cert_pem).unwrap();
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let state = FleetState::new(auth, Settings::default());
        let _ = state.pool.set(Pool {
            router: pool,
            mgmt_key: "mgmt".into(),
            host: "127.0.0.1:3460".into(),
            mcp_key: None,
            mcp_full: false,
        });
        let url = format!(
            "https://127.0.0.1:{}",
            listener.local_addr().unwrap().port()
        );
        let task = tokio::spawn(crate::fleet::server::serve(
            listener,
            tls::server_config(&material).unwrap(),
            crate::fleet::server::router(state.clone()),
        ));
        Rig {
            dir,
            state,
            url,
            cert,
            task,
        }
    }

    /// A standalone fleet server (`pooltime server run`) whose pool (`pool`) runs beside it on
    /// this host, over plain HTTP on loopback.
    async fn standalone(pool: Router) -> (Rig, tokio::task::JoinHandle<()>) {
        let pool_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pool_url = format!("http://{}", pool_listener.local_addr().unwrap());
        let pool_task = tokio::spawn(async move {
            let _ = axum::serve(pool_listener, pool).await;
        });
        let dir = tempfile::tempdir().unwrap();
        let material = tls::load_or_create(&dir.path().join("tls"), None).unwrap();
        let cert = dir.path().join("agent-server.pem");
        std::fs::write(&cert, &material.cert_pem).unwrap();
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let local = Arc::new(crate::fleet::server::local_pool::LocalPool::new(&pool_url).unwrap());
        let state = FleetState::new(
            auth,
            Settings {
                local_pool: Some(local),
                ..Settings::default()
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "https://127.0.0.1:{}",
            listener.local_addr().unwrap().port()
        );
        let task = tokio::spawn(crate::fleet::server::serve(
            listener,
            tls::server_config(&material).unwrap(),
            crate::fleet::server::router(state.clone()),
        ));
        (
            Rig {
                dir,
                state,
                url,
                cert,
                task,
            },
            pool_task,
        )
    }

    fn token(&self, role: Role, name: &str) -> String {
        let code = self
            .state
            .auth
            .create_join_code(role, name, JOIN_TTL, &self.url, CodeTrust::Pinned("00"))
            .unwrap();
        let secret = JoinCode::decode(&code).unwrap().code;
        self.state.auth.redeem(&secret).unwrap().0
    }

    fn client(&self) -> reqwest::Client {
        tuned(tls::client_builder_for(tls::Trust::Pinned, &self.cert).unwrap())
            .build()
            .unwrap()
    }

    /// A relay to this server with `token`, listening on loopback; its URL.
    async fn relay(&self, token: &str) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
        let relay = Relay::with_client(self.client(), &self.url, token);
        serve_relay(relay).await
    }
}

async fn serve_relay(relay: Relay) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
    let listener = bind(0).await.unwrap();
    let url = relay_url(listener.local_addr().unwrap().port());
    (url, tokio::spawn(relay.serve(listener)))
}

/// Sets the flag when dropped: the pool's handler (and its upstream request) went away.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

type Seen = Arc<Mutex<Vec<HeaderMap>>>;

/// A stand-in pool whose `/v1/messages` answers an SSE stream of `n` events `gap` apart (it never
/// ends when `n` is 0), and records each request's headers. `dropped` is set when a stream's body
/// is dropped before its end.
fn streaming_pool(n: usize, gap: Duration, seen: Seen, dropped: Arc<AtomicBool>) -> Router {
    Router::new()
        .route(
            "/v1/messages",
            post(move |req: Request| {
                let (seen, dropped) = (seen.clone(), dropped.clone());
                async move {
                    seen.lock().unwrap().push(req.headers().clone());
                    let guard = DropFlag(dropped);
                    let events = futures_util::stream::unfold((0usize, guard), move |(i, g)| async move {
                        if n > 0 && i == n {
                            // Finished normally: not a cancellation.
                            std::mem::forget(g);
                            return None;
                        }
                        if i > 0 {
                            tokio::time::sleep(gap).await;
                        }
                        let ev = format!("event: ping\ndata: {{\"i\":{i}}}\n\n");
                        Some((Ok::<_, std::convert::Infallible>(Bytes::from(ev)), (i + 1, g)))
                    });
                    Response::builder()
                        .status(200)
                        .header("content-type", "text/event-stream")
                        .header(POOL_ANSWER_HEADER, "req-1")
                        .header("anthropic-ratelimit-requests-remaining", "7")
                        .body(Body::from_stream(events))
                        .unwrap()
                }
            }),
        )
        .route(
            "/v1/models",
            get(|| async {
                (
                    [(POOL_ANSWER_HEADER, "req-2")],
                    axum::Json(serde_json::json!({"data": []})),
                )
            }),
        )
        .route(
            "/v1/messages/count_tokens",
            post(|| async {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(POOL_ANSWER_HEADER, "req-3"), ("retry-after", "4")],
                    axum::Json(serde_json::json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}})),
                )
            }),
        )
}

fn claude(url: &str, path: &str) -> reqwest::RequestBuilder {
    reqwest::Client::new()
        .post(format!("{url}{path}"))
        .bearer_auth("ptk_machine_pool_key")
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .body(r#"{"model":"claude","stream":true,"messages":[]}"#)
}

#[tokio::test]
async fn each_chunk_streams_through_as_the_pool_sends_it() {
    let seen = Seen::default();
    let dropped = Arc::new(AtomicBool::new(false));
    let gap = Duration::from_millis(300);
    let rig = Rig::start(streaming_pool(4, gap, seen.clone(), dropped.clone())).await;
    let machine = rig.token(Role::Machine, "mini");
    let (url, _relay) = rig.relay(&machine).await;

    let sent = Instant::now();
    let resp = claude(&url, "/v1/messages").send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    assert_eq!(resp.headers()[POOL_ANSWER_HEADER], "req-1");
    assert_eq!(
        resp.headers()["anthropic-ratelimit-requests-remaining"],
        "7"
    );
    let mut arrivals = Vec::new();
    let mut text = String::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        arrivals.push(sent.elapsed());
        text.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    assert_eq!(text.matches("event: ping").count(), 4, "{text}");
    // Each event arrives on its own, about `gap` after the one before: nothing is held back
    // until the stream ends.
    assert!(arrivals.len() >= 4, "{arrivals:?}");
    assert!(arrivals[0] < Duration::from_millis(250), "{arrivals:?}");
    for w in arrivals.windows(2) {
        assert!(w[1] - w[0] >= Duration::from_millis(200), "{arrivals:?}");
    }
    // The pool got Claude Code's own key, and nothing of the fleet's.
    let h = seen.lock().unwrap()[0].clone();
    assert_eq!(h[header::AUTHORIZATION], "Bearer ptk_machine_pool_key");
    assert_eq!(h["anthropic-version"], "2023-06-01");
    assert!(h.get(VERSION_HEADER).is_none() && h.get(CLIENT_AUTH_HEADER).is_none());
    assert!(!format!("{h:?}").contains(&machine));
    assert!(!dropped.load(Ordering::SeqCst));

    // Other paths, and the pool's error status and headers, come back as the pool answered.
    let models = reqwest::Client::new()
        .get(format!("{url}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(models.status(), 200);
    assert!(models.json::<serde_json::Value>().await.unwrap()["data"].is_array());
    let limited = claude(&url, "/v1/messages/count_tokens")
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), 429);
    assert_eq!(limited.headers()["retry-after"], "4");
    let body: serde_json::Value = limited.json().await.unwrap();
    assert_eq!(body["error"]["type"], "rate_limit_error");

    // The relay's connection to the server is HTTP/2 (one TLS connection, many requests).
    let r = rig
        .client()
        .get(format!("{}/fleet/v1/whoami", rig.url))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(&machine)
        .send()
        .await
        .unwrap();
    assert_eq!(r.version(), reqwest::Version::HTTP_2);
}

/// The live layout: the pool and the fleet server as separate services on one host.
#[tokio::test]
async fn through_a_standalone_server_chunks_stream_and_a_caller_going_away_cancels() {
    let seen = Seen::default();
    let dropped = Arc::new(AtomicBool::new(false));
    let gap = Duration::from_millis(250);
    let (rig, pool_task) =
        Rig::standalone(streaming_pool(3, gap, seen.clone(), dropped.clone())).await;
    let (url, _relay) = rig.relay(&rig.token(Role::Machine, "mini")).await;
    let sent = Instant::now();
    let resp = claude(&url, "/v1/messages").send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()[POOL_ANSWER_HEADER], "req-1");
    let mut arrivals = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        chunk.unwrap();
        arrivals.push(sent.elapsed());
    }
    assert!(arrivals.len() >= 3, "{arrivals:?}");
    assert!(arrivals[0] < Duration::from_millis(200), "{arrivals:?}");
    for w in arrivals.windows(2) {
        assert!(w[1] - w[0] >= Duration::from_millis(150), "{arrivals:?}");
    }
    let h = seen.lock().unwrap()[0].clone();
    assert_eq!(h[header::AUTHORIZATION], "Bearer ptk_machine_pool_key");
    assert!(h.get(VERSION_HEADER).is_none() && h.get(CLIENT_AUTH_HEADER).is_none());
    pool_task.abort();

    // An endless stream, dropped by its caller: the pool's handler goes too.
    let dropped = Arc::new(AtomicBool::new(false));
    let (rig, pool_task) = Rig::standalone(streaming_pool(
        0,
        Duration::from_millis(50),
        Seen::default(),
        dropped.clone(),
    ))
    .await;
    let (url, _relay) = rig.relay(&rig.token(Role::Machine, "mini")).await;
    let resp = claude(&url, "/v1/messages").send().await.unwrap();
    let mut stream = resp.bytes_stream();
    stream.next().await.unwrap().unwrap();
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dropped.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "the pool's stream outlived its caller"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    pool_task.abort();
}

#[tokio::test]
async fn a_caller_that_goes_away_cancels_the_pools_request() {
    let dropped = Arc::new(AtomicBool::new(false));
    let rig = Rig::start(streaming_pool(
        0,
        Duration::from_millis(50),
        Seen::default(),
        dropped.clone(),
    ))
    .await;
    let (url, _relay) = rig.relay(&rig.token(Role::Machine, "mini")).await;
    let resp = claude(&url, "/v1/messages").send().await.unwrap();
    let mut stream = resp.bytes_stream();
    stream.next().await.unwrap().unwrap();
    assert!(!dropped.load(Ordering::SeqCst));
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dropped.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "the pool's stream outlived its caller"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn only_a_machine_token_relays() {
    let seen = Seen::default();
    let rig = Rig::start(streaming_pool(
        1,
        Duration::ZERO,
        seen.clone(),
        Arc::default(),
    ))
    .await;
    for token in [
        rig.token(Role::View, "laptop"),
        rig.token(Role::Admin, "phone"),
        "ptf_not_a_token".to_owned(),
    ] {
        let (url, _relay) = rig.relay(&token).await;
        let resp = claude(&url, "/v1/messages").send().await.unwrap();
        // Claude Code sees a retryable gateway error that says why, never the fleet's JSON.
        assert_eq!(resp.status(), 502);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["type"], "error");
        assert_eq!(body["error"]["type"], "api_error");
        let msg = body["error"]["message"].as_str().unwrap();
        assert!(msg.contains("refused the relay"), "{msg}");
        assert!(!msg.contains(&token), "{msg}");
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_relay_takes_only_loopback_callers_and_inference_paths() {
    // Nothing listens at this server: a request the relay passed on would be a 502.
    let closed = bind(0).await.unwrap();
    let server = format!("https://127.0.0.1:{}", closed.local_addr().unwrap().port());
    drop(closed);
    let router = Relay::with_client(reqwest::Client::new(), &server, "ptf_t")
        .retry_for(Duration::ZERO)
        .router();
    let call = |host: &str, origin: Option<&str>, method: Method, path: &str| {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header("host", host);
        if let Some(o) = origin {
            b = b.header("origin", o);
        }
        router.clone().oneshot(b.body(Body::empty()).unwrap())
    };
    for host in [
        "evil.example:3466",
        "127.0.0.1.evil.example",
        "192.0.2.10:3466",
    ] {
        let r = call(host, None, Method::POST, "/v1/messages")
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "{host}");
    }
    let r = call(
        "127.0.0.1:3466",
        Some("http://127.0.0.1:3466"),
        Method::POST,
        "/v1/messages",
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 403);
    // Nothing but inference: no other path, and no dot segment, encoded or not, that a URL
    // parser would fold into the fleet API (with the machine's token on it). A 404 here: never
    // sent (a request passed on would be a 502).
    for path in [
        "/api/v1/status",
        "/mcp",
        "/",
        "/v1/../api/v1/status",
        "/v1/%2e%2e/%2e%2e/%2e%2e/%2e%2e/fleet/v1/machines",
        "/v1/.%2e/.%2e/.%2e/.%2e/fleet/v1/machines",
        "/v1/%2E./%2E./%2E./%2E./fleet/v1/machines",
        "/v1/%252e%252e/%252e%252e/fleet/v1/machines",
        "/v1/messages%2f..%2f..%2f..%2f..%2ffleet%2fv1%2fmachines",
        "/v1/%2e/messages",
        "/v1/mess%61ges",
    ] {
        let r = call("localhost:3466", None, Method::GET, path)
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "{path}");
    }
    // A loopback caller on an inference path is passed on (and the server isn't there).
    for host in ["127.0.0.1:3466", "localhost:3466", "[::1]:3466"] {
        let r = call(host, None, Method::POST, "/v1/messages")
            .await
            .unwrap();
        assert_eq!(r.status(), 502, "{host}");
    }
}

#[tokio::test]
async fn an_unreachable_server_is_a_502_after_trying_again_for_a_while() {
    let closed = bind(0).await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let relay = Relay::with_client(
        reqwest::Client::new(),
        &format!("https://127.0.0.1:{port}"),
        "ptf_t",
    )
    .retry_for(Duration::from_millis(700));
    let (url, _relay) = serve_relay(relay).await;
    let started = Instant::now();
    let resp = claude(&url, "/v1/messages").send().await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(resp.status(), 502);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "api_error");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unreachable"),
        "{body}"
    );
}

#[tokio::test]
async fn a_request_waits_for_a_restarting_server() {
    let seen = Seen::default();
    let rig = Rig::start(streaming_pool(
        1,
        Duration::ZERO,
        seen.clone(),
        Arc::default(),
    ))
    .await;
    let port: u16 = rig.url.rsplit(':').next().unwrap().parse().unwrap();
    let relay = Relay::with_client(rig.client(), &rig.url, &rig.token(Role::Machine, "mini"));
    let (url, _relay) = serve_relay(relay).await;
    // The server stops (its pool restarting), a call comes in, and the server comes back on
    // the same port a moment later.
    rig.task.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = Instant::now();
    let call = tokio::spawn(async move { claude(&url, "/v1/messages").send().await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let material = tls::load_or_create(&rig.dir.path().join("tls"), None).unwrap();
    let again = tokio::spawn(crate::fleet::server::serve(
        bind(port).await.unwrap(),
        tls::server_config(&material).unwrap(),
        crate::fleet::server::router(rig.state.clone()),
    ));
    let resp = call.await.unwrap().unwrap();
    assert_eq!(resp.status(), 200);
    assert!(started.elapsed() >= Duration::from_millis(500));
    assert_eq!(seen.lock().unwrap().len(), 1);
    again.abort();
}

/// A pool handing off to a newer generation drops its fleet server: the relay's open HTTP/2
/// connection to it must not keep reaching the old generation's pool.
#[tokio::test]
async fn after_a_handoff_new_requests_reach_the_server_that_serves_now() {
    let (old_seen, new_seen) = (Seen::default(), Seen::default());
    let rig = Rig::start(streaming_pool(
        1,
        Duration::ZERO,
        old_seen.clone(),
        Arc::default(),
    ))
    .await;
    let port: u16 = rig.url.rsplit(':').next().unwrap().parse().unwrap();
    let (url, _relay) = rig.relay(&rig.token(Role::Machine, "mini")).await;
    let ok = |url: String| async move {
        let r = claude(&url, "/v1/messages").send().await.unwrap();
        assert_eq!(r.status(), 200);
        r.bytes().await.unwrap();
    };
    ok(url.clone()).await;
    assert_eq!(old_seen.lock().unwrap().len(), 1);
    // The old generation's server task goes; the new one listens on the same port.
    rig.task.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let material = tls::load_or_create(&rig.dir.path().join("tls"), None).unwrap();
    let state = FleetState::new(rig.state.auth.clone(), Settings::default());
    let _ = state.pool.set(Pool {
        router: streaming_pool(1, Duration::ZERO, new_seen.clone(), Arc::default()),
        mgmt_key: "mgmt".into(),
        host: "127.0.0.1:3460".into(),
        mcp_key: None,
        mcp_full: false,
    });
    let again = tokio::spawn(crate::fleet::server::serve(
        bind(port).await.unwrap(),
        tls::server_config(&material).unwrap(),
        crate::fleet::server::router(state),
    ));
    ok(url).await;
    assert_eq!(old_seen.lock().unwrap().len(), 1);
    assert_eq!(new_seen.lock().unwrap().len(), 1);
    again.abort();
}

/// An agent about to restart: the answer streaming through the relay reaches its end, and a new
/// request waits, unsent, until the relay takes requests again.
#[tokio::test]
async fn a_closed_relay_finishes_its_answers_and_holds_new_requests() {
    use futures_util::StreamExt;
    let seen = Seen::default();
    let rig = Rig::start(streaming_pool(
        5,
        Duration::from_millis(100),
        seen.clone(),
        Arc::default(),
    ))
    .await;
    let in_flight = InFlight::default();
    let relay = Relay::with_client(rig.client(), &rig.url, &rig.token(Role::Machine, "mini"))
        .counted_in(in_flight.clone());
    let (url, _relay) = serve_relay(relay).await;
    let mut first = claude(&url, "/v1/messages")
        .send()
        .await
        .unwrap()
        .bytes_stream();
    first.next().await.unwrap().unwrap();
    assert_eq!(in_flight.count(), 1);

    in_flight.close();
    let held = tokio::spawn(claude(&url, "/v1/messages").send());
    let mut rest = Vec::new();
    while let Some(chunk) = first.next().await {
        rest.extend_from_slice(&chunk.unwrap());
    }
    assert!(String::from_utf8(rest).unwrap().contains(r#"{"i":4}"#));
    tokio::time::timeout(Duration::from_secs(5), in_flight.idle())
        .await
        .expect("the ended answer is no longer counted");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!held.is_finished(), "a new request is held");
    assert_eq!(seen.lock().unwrap().len(), 1, "and reaches no pool");

    in_flight.reopen();
    let resp = held.await.unwrap().unwrap();
    assert_eq!(resp.status(), 200);
    resp.bytes().await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
}

/// What the relay adds to a request on loopback, measured: the same small request to the
/// stand-in pool served directly over plain HTTP, and through the relay and the TLS server.
#[tokio::test]
async fn the_relay_adds_little_latency() {
    let pool = || {
        Router::new().route(
            "/v1/messages/count_tokens",
            post(|| async {
                (
                    [(POOL_ANSWER_HEADER, "r")],
                    axum::Json(serde_json::json!({"input_tokens": 3})),
                )
            }),
        )
    };
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let direct_url = format!("http://{}", direct.local_addr().unwrap());
    let direct_task = tokio::spawn(std::future::IntoFuture::into_future(axum::serve(
        direct,
        pool(),
    )));
    let rig = Rig::start(pool()).await;
    let (relay_url, _relay) = rig.relay(&rig.token(Role::Machine, "mini")).await;
    async fn median(url: &str) -> Duration {
        let client = reqwest::Client::new();
        let call = || {
            client
                .post(format!("{url}/v1/messages/count_tokens"))
                .bearer_auth("k")
                .body(vec![b'x'; 16 << 10])
                .send()
        };
        for _ in 0..5 {
            call().await.unwrap().bytes().await.unwrap();
        }
        let mut times = Vec::new();
        for _ in 0..40 {
            let t = Instant::now();
            let r = call().await.unwrap();
            assert_eq!(r.status(), 200);
            r.bytes().await.unwrap();
            times.push(t.elapsed());
        }
        times.sort();
        times[times.len() / 2]
    }
    let d = median(&direct_url).await;
    let r = median(&relay_url).await;
    eprintln!("count_tokens median: direct {d:?}, through the relay {r:?}");
    assert!(
        r.saturating_sub(d) < Duration::from_millis(50),
        "{d:?} {r:?}"
    );
    direct_task.abort();
}

// ---- profiles ----

const GATEWAY: &str = "http://pool.example.lan:3460";

fn profile(dir: &Path, json: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("settings.json"), json).unwrap();
}

fn cfg() -> AgentConfig {
    let mut c = AgentConfig::new(
        "https://fleet.example.test:3470".into(),
        "t".into(),
        "mini".into(),
        "/c".into(),
    );
    c.gateway_url = Some(GATEWAY.into());
    c
}

fn relays(urls: &[&str]) -> Option<Heard> {
    Some(Heard {
        relays: true,
        urls: urls.iter().map(|u| u.to_string()).collect(),
    })
}

fn off() -> Option<Heard> {
    Some(Heard::default())
}

#[test]
fn profiles_on_the_pools_own_url_follow_the_server_and_no_others() {
    let home = tempfile::tempdir().unwrap();
    let (personal, work, local, missing) = (
        home.path().join(".claude-personal"),
        home.path().join(".claude-work"),
        home.path().join(".claude-local"),
        home.path().join(".claude-gone"),
    );
    let pooled = format!(
        r#"{{"theme":"dark","env":{{"ANTHROPIC_BASE_URL":"{GATEWAY}/","ANTHROPIC_AUTH_TOKEN":"ptk_k","X":"1"}}}}"#
    );
    profile(&personal, &pooled);
    let work_json = r#"{"env":{"ANTHROPIC_BASE_URL":"https://api.example.test"}}"#;
    profile(&work, work_json);
    let local_json = r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:3460"}}"#;
    profile(&local, local_json);
    let dirs = vec![
        personal.clone(),
        work.clone(),
        local.clone(),
        missing.clone(),
    ];
    let pt_home = home.path().join(".pooltime");
    let paths = crate::config::Paths::under(&pt_home);
    crate::claude_code::remote::record(
        &paths,
        crate::claude_code::remote::RemoteProfile {
            id: "claude-personal".into(),
            settings_dir: personal.clone(),
            base_url: GATEWAY.into(),
        },
    )
    .unwrap();
    let relay = relay_url(DEFAULT_PORT);
    let mut s = Switch::new(&cfg(), dirs.clone(), Some(&pt_home), true);
    // Not heard from the server yet: nothing moves.
    assert!(s.apply(None).is_empty());
    assert_eq!(base_url_of(&personal).unwrap(), format!("{GATEWAY}/"));
    // A server that relays (even one naming the local pool's loopback URL): only the profile on
    // the pool's own URL moves, its key and the rest of the file kept; a missing profile is not
    // made.
    assert_eq!(
        s.apply(relays(&["http://127.0.0.1:3460"])),
        vec![personal.clone()]
    );
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(personal.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(v["env"]["ANTHROPIC_BASE_URL"], relay.as_str());
    assert_eq!(v["env"]["ANTHROPIC_AUTH_TOKEN"], "ptk_k");
    assert_eq!(
        (v["theme"].as_str(), v["env"]["X"].as_str()),
        (Some("dark"), Some("1"))
    );
    assert_eq!(
        std::fs::read_to_string(work.join("settings.json")).unwrap(),
        work_json
    );
    assert_eq!(
        std::fs::read_to_string(local.join("settings.json")).unwrap(),
        local_json
    );
    assert!(!missing.exists());
    // The status line's record follows.
    let rec = crate::claude_code::remote::record_for(&paths, "claude-personal").unwrap();
    assert_eq!(rec.base_url, relay);
    // Heard again, unchanged: nothing to do; unreadable: the route stays.
    assert!(s.apply(relays(&["http://127.0.0.1:3460"])).is_empty());
    assert!(s.apply(None).is_empty());
    // An older server (no relay): back to exactly the URL it had.
    assert_eq!(s.apply(off()), vec![personal.clone()]);
    assert_eq!(base_url_of(&personal).unwrap(), format!("{GATEWAY}/"));
    let rec = crate::claude_code::remote::record_for(&paths, "claude-personal").unwrap();
    assert_eq!(rec.base_url, format!("{GATEWAY}/"));
    assert!(!pt_home.join("fleet").join(MOVED_FILE).exists());

    // A relay that could not listen (its port taken) never takes a profile, and gives back one
    // a run before left on it.
    s.apply(relays(&[]));
    assert_eq!(base_url_of(&personal).unwrap(), relay);
    let mut down = Switch::new(&cfg(), dirs.clone(), Some(&pt_home), false);
    assert_eq!(down.apply(relays(&[])), vec![personal.clone()]);
    assert_eq!(base_url_of(&personal).unwrap(), format!("{GATEWAY}/"));
    // So does `[inference] relay = false`.
    s.last = None;
    s.apply(relays(&[]));
    let mut no = cfg();
    no.inference.relay = false;
    let mut s2 = Switch::new(&no, dirs.clone(), Some(&pt_home), true);
    assert_eq!(s2.apply(relays(&[])), vec![personal.clone()]);
    // And removing the agent service.
    s.last = None;
    s.apply(relays(&[]));
    let mut c = cfg();
    c.claude_profiles = dirs
        .iter()
        .map(|d| d.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        restore_direct(&c, None, Some(&pt_home)),
        vec![personal.clone()]
    );
    assert_eq!(base_url_of(&personal).unwrap(), format!("{GATEWAY}/"));
}

/// A standalone fleet server next to the pool: machines set up with `agent setup` point at the
/// pool host's own URL and have no `gateway_url`; the server names the pool's URLs.
#[test]
fn profiles_on_a_url_the_server_names_move_and_come_back() {
    let home = tempfile::tempdir().unwrap();
    let pt_home = home.path().join(".pooltime");
    let (a, b, c, d) = (
        home.path().join(".claude"),
        home.path().join(".claude-b"),
        home.path().join(".claude-c"),
        home.path().join(".claude-d"),
    );
    // Named by the server (its bind address), by the server's own host name with the pool's
    // port, another pool on the network, and nothing.
    profile(
        &a,
        r#"{"env":{"ANTHROPIC_BASE_URL":"http://192.0.2.5:3460"}}"#,
    );
    profile(
        &b,
        r#"{"env":{"ANTHROPIC_BASE_URL":"http://Fleet.example.test:3460/"}}"#,
    );
    let other = r#"{"env":{"ANTHROPIC_BASE_URL":"http://other.example.test:3460"}}"#;
    profile(&c, other);
    profile(&d, r#"{"theme":"dark"}"#);
    let mut cf = cfg();
    cf.gateway_url = None;
    let dirs = vec![a.clone(), b.clone(), c.clone(), d.clone()];
    let mut s = Switch::new(&cf, dirs.clone(), Some(&pt_home), true);
    let changed = s.apply(relays(&["http://192.0.2.5:3460"]));
    assert_eq!(changed, vec![a.clone(), b.clone()]);
    let relay = relay_url(DEFAULT_PORT);
    assert_eq!(base_url_of(&a).unwrap(), relay);
    assert_eq!(base_url_of(&b).unwrap(), relay);
    assert_eq!(
        std::fs::read_to_string(c.join("settings.json")).unwrap(),
        other
    );
    assert!(base_url_of(&d).is_none());
    // Remembered, so each gets its own URL back (no gateway to fall back on).
    assert!(pt_home.join("fleet").join(MOVED_FILE).exists());
    let mut later = Switch::new(&cf, dirs.clone(), Some(&pt_home), true);
    assert_eq!(later.apply(off()), vec![a.clone(), b.clone()]);
    assert_eq!(base_url_of(&a).unwrap(), "http://192.0.2.5:3460");
    assert_eq!(base_url_of(&b).unwrap(), "http://Fleet.example.test:3460/");
    assert!(!pt_home.join("fleet").join(MOVED_FILE).exists());
    // A profile on the relay whose URL nobody knows stays there (logged).
    profile(
        &c,
        &format!(r#"{{"env":{{"ANTHROPIC_BASE_URL":"{relay}"}}}}"#),
    );
    later.last = None;
    assert!(later.apply(off()).is_empty());
    assert_eq!(base_url_of(&c).unwrap(), relay);
}

/// Profiles are on the relay only while it listens: one that loses its port (another program
/// took it) gives them back, and takes them again once it listens.
#[test]
fn profiles_follow_whether_the_relay_listens() {
    let home = tempfile::tempdir().unwrap();
    let pt_home = home.path().join(".pooltime");
    let a = home.path().join(".claude");
    profile(
        &a,
        &format!(r#"{{"env":{{"ANTHROPIC_BASE_URL":"{GATEWAY}"}}}}"#),
    );
    let listening = Listening::starting();
    let mut s =
        Switch::new(&cfg(), vec![a.clone()], Some(&pt_home), true).following(listening.clone());
    let relay = relay_url(DEFAULT_PORT);
    // Starting: the server relaying changes nothing yet.
    assert!(s.apply(relays(&[])).is_empty());
    assert_eq!(base_url_of(&a).unwrap(), GATEWAY);
    // Not listening: nothing either.
    listening.set(false);
    assert!(s.apply(relays(&[])).is_empty());
    assert_eq!(base_url_of(&a).unwrap(), GATEWAY);
    // Listening: moved at the next answer.
    listening.set(true);
    assert_eq!(s.apply(relays(&[])), vec![a.clone()]);
    assert_eq!(base_url_of(&a).unwrap(), relay);
    // Lost its port: back, without waiting for the recheck.
    listening.set(false);
    assert_eq!(s.apply(None), vec![a.clone()]);
    assert_eq!(base_url_of(&a).unwrap(), GATEWAY);
    // Listening again: what the server said last still holds.
    listening.set(true);
    assert_eq!(s.apply(None), vec![a.clone()]);
    assert_eq!(base_url_of(&a).unwrap(), relay);
    // A new agent starting (the old one still holding the port): profiles a run before left on
    // the relay stay there, even told the server doesn't relay, until it is known.
    let mut next =
        Switch::new(&cfg(), vec![a.clone()], Some(&pt_home), true).following(Listening::starting());
    assert!(next.apply(off()).is_empty());
    assert_eq!(base_url_of(&a).unwrap(), relay);
}

/// The server's own 503 (its pool stopping: nothing reached the pool) is tried again while the
/// next server starts; a 503 from the pool itself is passed on as it is.
#[tokio::test]
async fn a_stopping_servers_503_is_tried_again() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let server = Router::new().route(
        &format!("{INFERENCE_PATH}/v1/messages"),
        post({
            let calls = calls.clone();
            move || async move {
                match calls.fetch_add(1, Ordering::SeqCst) {
                    0 | 1 => (StatusCode::SERVICE_UNAVAILABLE, "stopping").into_response(),
                    2 => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [(POOL_ANSWER_HEADER, "r0")],
                        "the pool's own 503",
                    )
                        .into_response(),
                    _ => (StatusCode::OK, [(POOL_ANSWER_HEADER, "r1")], "ok").into_response(),
                }
            }
        }),
    );
    let listener = bind(0).await.unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let task = tokio::spawn(async move { axum::serve(listener, server).await });
    let router = Relay::with_client(reqwest::Client::new(), &url, "ptf_t").router();
    let r = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/messages")
                .header("host", "127.0.0.1:3466")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    // Two of the server's own 503s tried again; the pool's own answer passed on.
    assert_eq!(r.status(), 503);
    assert_eq!(r.headers()[POOL_ANSWER_HEADER], "r0");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    // A server that keeps refusing: a 502 once the retry time is up.
    calls.store(0, Ordering::SeqCst);
    let short = Relay::with_client(reqwest::Client::new(), &url, "ptf_t")
        .retry_for(Duration::from_millis(100))
        .router();
    let r = short
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/messages")
                .header("host", "127.0.0.1:3466")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), 502);
    task.abort();
}

/// A profile whose settings can't be read for a moment (being written) keeps its remembered
/// URL: it still gets that URL back later.
#[test]
fn a_profile_read_failing_for_a_moment_keeps_its_url() {
    let home = tempfile::tempdir().unwrap();
    let pt_home = home.path().join(".pooltime");
    let a = home.path().join(".claude");
    let own = "http://192.0.2.5:3460";
    profile(
        &a,
        &format!(r#"{{"env":{{"ANTHROPIC_BASE_URL":"{own}"}}}}"#),
    );
    let mut cf = cfg();
    cf.gateway_url = None;
    let mut s = Switch::new(&cf, vec![a.clone()], Some(&pt_home), true);
    assert_eq!(s.apply(relays(&[own])), vec![a.clone()]);
    let relay = relay_url(DEFAULT_PORT);
    let on_relay = format!(r#"{{"env":{{"ANTHROPIC_BASE_URL":"{relay}"}}}}"#);
    // Half written: unreadable for this pass.
    profile(&a, r#"{"env":{"ANTHROPI"#);
    assert!(s.apply(relays(&[own, "http://192.0.2.6:3460"])).is_empty());
    assert!(pt_home.join("fleet").join(MOVED_FILE).exists());
    profile(&a, &on_relay);
    assert_eq!(s.apply(off()), vec![a.clone()]);
    assert_eq!(base_url_of(&a).unwrap(), own);
}

#[test]
fn a_configured_port_is_the_relay_url() {
    let mut c = cfg();
    c.inference.port = 3999;
    let home = tempfile::tempdir().unwrap();
    let p = home.path().join(".claude");
    profile(
        &p,
        &format!(r#"{{"env":{{"ANTHROPIC_BASE_URL":"{GATEWAY}"}}}}"#),
    );
    let mut s = Switch::new(&c, vec![p.clone()], None, true);
    s.apply(relays(&[]));
    assert_eq!(base_url_of(&p).unwrap(), "http://127.0.0.1:3999");
}

#[test]
fn report_answers_say_whether_the_server_relays() {
    use reqwest::StatusCode as S;
    assert_eq!(answer_relays(S::NO_CONTENT, b""), off());
    assert_eq!(answer_relays(S::OK, b"{}"), off());
    assert_eq!(
        answer_relays(
            S::OK,
            br#"{"update":{"policy":"server","server_version":"1.0.0"}}"#
        ),
        off()
    );
    assert_eq!(
        answer_relays(S::OK, br#"{"inference_relay":true}"#),
        relays(&[])
    );
    assert_eq!(
        answer_relays(
            S::OK,
            br#"{"inference_relay":true,"inference_relay_urls":["http://192.0.2.5:3460"]}"#
        ),
        relays(&["http://192.0.2.5:3460"])
    );
    assert_eq!(answer_relays(S::OK, b"not json"), None);
    assert_eq!(answer_relays(S::OK, b""), None);
}

#[test]
fn outbound_headers_carry_the_fleet_token_and_set_the_callers_key_aside() {
    let mut h = HeaderMap::new();
    h.insert(header::AUTHORIZATION, "Bearer ptk_k".parse().unwrap());
    h.insert("x-api-key", "k2".parse().unwrap());
    h.insert(header::HOST, "127.0.0.1:3466".parse().unwrap());
    h.insert(header::CONTENT_LENGTH, "12".parse().unwrap());
    h.insert(header::CONNECTION, "keep-alive".parse().unwrap());
    h.insert(CLIENT_AUTH_HEADER, "Bearer forged".parse().unwrap());
    h.insert(VERSION_HEADER, "0".parse().unwrap());
    h.insert("anthropic-beta", "a".parse().unwrap());
    h.append("anthropic-beta", "b".parse().unwrap());
    let out = outbound_headers(&h, "ptf_tok");
    assert_eq!(out[header::AUTHORIZATION], "Bearer ptf_tok");
    assert_eq!(out[CLIENT_AUTH_HEADER], "Bearer ptk_k");
    assert_eq!(out[VERSION_HEADER], PROTOCOL_VERSION.to_string().as_str());
    assert_eq!(out["x-api-key"], "k2");
    assert_eq!(out.get_all("anthropic-beta").iter().count(), 2);
    for gone in [header::HOST, header::CONTENT_LENGTH, header::CONNECTION] {
        assert!(out.get(&gone).is_none(), "{gone}");
    }
    // Without a caller key nothing is set aside (a forged one never passes).
    h.remove(header::AUTHORIZATION);
    assert!(outbound_headers(&h, "ptf_tok")
        .get(CLIENT_AUTH_HEADER)
        .is_none());
}

/// Sessions' tool connections through the same listener, to the real server's own endpoints.
#[tokio::test]
async fn the_fleets_tools_answer_through_the_relay() {
    let rig = Rig::start(Router::new()).await;
    let token = rig.token(Role::Machine, "mini");
    let mut relay = Relay::with_client(rig.client(), &rig.url, &token);
    relay.mcp_key = crate::fleet::agent::mcp_relay::Key::new(Some(rig.dir.path()));
    let (url, _relay) = serve_relay(relay).await;
    // Any answer: it serves, so its key is there.
    let _ = reqwest::get(format!("{url}/health")).await.unwrap();
    let key = crate::fleet::agent::mcp_relay::local_key(rig.dir.path()).unwrap();
    let ask = |method: &str| {
        reqwest::Client::new()
            .post(format!("{url}/fleet/v1/fleet-mcp/claude"))
            .bearer_auth(&key)
            .json(&serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": {}}))
            .send()
    };
    let hello: serde_json::Value = ask("initialize").await.unwrap().json().await.unwrap();
    assert_eq!(
        hello["result"]["serverInfo"]["name"], "pooltime-fleet",
        "{hello}"
    );
    let tools: serde_json::Value = ask("tools/list").await.unwrap().json().await.unwrap();
    let names = tools["result"]["tools"].as_array().unwrap();
    assert!(
        names.iter().any(|t| t["name"] == "fleet_needs_you"),
        "{tools}"
    );
}
