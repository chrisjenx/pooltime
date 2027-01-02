//! The broker against a fake MCP server and authorization server on 127.0.0.1 (no external
//! network), through the fleet router in this thread (so its logs can be captured).

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use bytes::Bytes;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::*;
use crate::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
use crate::fleet::server::{FleetState, JoinTarget, Settings};

const PUBLIC: &str = "https://fleet.example.com";

// --- The fake upstream -------------------------------------------------------------------------

#[derive(Default)]
struct Fake {
    base: Mutex<String>,
    /// The PKCE challenge of the last authorize link (the "browser" hands it over).
    challenge: Mutex<String>,
    /// Current tokens; a refresh rotates both.
    access: Mutex<String>,
    refresh: Mutex<String>,
    /// `expires_in` of the next token answered.
    expires_in: Mutex<u64>,
    refreshes: AtomicUsize,
    /// Every Authorization the MCP endpoint saw.
    seen_auth: Mutex<Vec<String>>,
    /// SSE events the GET stream sends, fed by the test.
    sse: Mutex<Option<tokio::sync::mpsc::Receiver<String>>>,
    /// What a misbehaving server says instead: the 401's resource metadata URL, the metadata's
    /// `resource`, the authorization server's `issuer`.
    prm_at: Mutex<Option<String>>,
    resource: Mutex<Option<String>>,
    issuer: Mutex<Option<String>>,
    /// The refresh answer waits this long (to drop a caller mid-refresh).
    refresh_delay: Mutex<Duration>,
    /// The same for the exchange of a sign-in's code.
    code_delay: Mutex<Duration>,
    /// Run when a refresh is granted (to break the broker's store meanwhile).
    on_refresh: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Every token request's form.
    forms: Mutex<Vec<std::collections::HashMap<String, String>>>,
    /// Refuse a refresh as Slack does: HTTP 200, `{"ok": false, "error": …}`.
    slack_errors: Mutex<bool>,
    /// The redirect of every client registered.
    registered: Mutex<Vec<String>>,
}

type F = Arc<Fake>;

async fn prm(State(f): State<F>) -> Response {
    let base = f.base.lock().unwrap().clone();
    let resource = f
        .resource
        .lock()
        .unwrap()
        .clone()
        .unwrap_or(format!("{base}/mcp"));
    axum::Json(json!({
        "resource": resource,
        "authorization_servers": [format!("{base}/as")],
        "scopes_supported": ["read", "write"],
    }))
    .into_response()
}

async fn as_meta(State(f): State<F>) -> Response {
    let base = f.base.lock().unwrap().clone();
    let issuer = f
        .issuer
        .lock()
        .unwrap()
        .clone()
        .unwrap_or(format!("{base}/as"));
    axum::Json(json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{base}/as/authorize"),
        "token_endpoint": format!("{base}/as/token"),
        "registration_endpoint": format!("{base}/as/register"),
        "code_challenge_methods_supported": ["S256"],
    }))
    .into_response()
}

async fn register(State(f): State<F>, body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap();
    let redirect = v["redirect_uris"][0].as_str().unwrap().to_owned();
    assert!(
        redirect == format!("{PUBLIC}{CALLBACK_PATH}") || redirect.starts_with("http://localhost:"),
        "{redirect}"
    );
    f.registered.lock().unwrap().push(redirect);
    assert_eq!(v["token_endpoint_auth_method"], "none");
    (
        StatusCode::CREATED,
        axum::Json(json!({"client_id": "cid-1"})),
    )
        .into_response()
}

fn form(body: &[u8]) -> std::collections::HashMap<String, String> {
    reqwest::Url::parse(&format!("http://x/?{}", String::from_utf8_lossy(body)))
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

async fn token(State(f): State<F>, body: Bytes) -> Response {
    let q = form(&body);
    f.forms.lock().unwrap().push(q.clone());
    assert_eq!(q["client_id"], "cid-1");
    let base = f.base.lock().unwrap().clone();
    assert_eq!(q["resource"], format!("{base}/mcp"));
    match q["grant_type"].as_str() {
        "authorization_code" => {
            let wait = *f.code_delay.lock().unwrap();
            tokio::time::sleep(wait).await;
            if q["code"] != "code-1"
                || crate::signin::pkce::challenge(&q["code_verifier"])
                    != *f.challenge.lock().unwrap()
            {
                return (
                    StatusCode::BAD_REQUEST,
                    axum::Json(json!({"error": "invalid_grant"})),
                )
                    .into_response();
            }
        }
        "refresh_token" => {
            // Slow, so concurrent callers overlap; a rotated-out token is refused.
            let wait = *f.refresh_delay.lock().unwrap();
            tokio::time::sleep(wait).await;
            if q["refresh_token"] != *f.refresh.lock().unwrap() {
                if *f.slack_errors.lock().unwrap() {
                    return axum::Json(json!({"ok": false, "error": "invalid_refresh_token"}))
                        .into_response();
                }
                return (
                    StatusCode::BAD_REQUEST,
                    axum::Json(json!({"error": "invalid_grant", "error_description": "rotated"})),
                )
                    .into_response();
            }
            f.refreshes.fetch_add(1, Ordering::SeqCst);
            if let Some(hook) = f.on_refresh.lock().unwrap().as_ref() {
                hook();
            }
        }
        other => panic!("grant {other}"),
    }
    let n = f.refreshes.load(Ordering::SeqCst);
    let (at, rt) = (format!("AT-SECRET-{n}"), format!("RT-SECRET-{n}"));
    *f.access.lock().unwrap() = at.clone();
    *f.refresh.lock().unwrap() = rt.clone();
    let exp = *f.expires_in.lock().unwrap();
    axum::Json(json!({
        "access_token": at, "refresh_token": rt, "token_type": "Bearer", "expires_in": exp,
    }))
    .into_response()
}

fn authorized(f: &Fake, h: &HeaderMap) -> bool {
    let got = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if !got.is_empty() {
        f.seen_auth.lock().unwrap().push(got.clone());
    }
    got == format!("Bearer {}", f.access.lock().unwrap())
}

fn unauthorized(f: &Fake) -> Response {
    let base = f.base.lock().unwrap().clone();
    let at = f
        .prm_at
        .lock()
        .unwrap()
        .clone()
        .unwrap_or(format!("{base}/.well-known/oauth-protected-resource/mcp"));
    let mut r = StatusCode::UNAUTHORIZED.into_response();
    r.headers_mut().insert(
        "www-authenticate",
        format!(r#"Bearer resource_metadata="{at}""#)
            .parse()
            .unwrap(),
    );
    r
}

async fn mcp_post(State(f): State<F>, h: HeaderMap, body: Bytes) -> Response {
    if !authorized(&f, &h) {
        return unauthorized(&f);
    }
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mut r = axum::Json(json!({
        "jsonrpc": "2.0", "id": req["id"], "result": {
            "echo": req["method"],
            "session": h.get("mcp-session-id").and_then(|v| v.to_str().ok()),
            "cookie": h.get("cookie").is_some(),
        }
    }))
    .into_response();
    r.headers_mut()
        .insert("mcp-session-id", "sess-1".parse().unwrap());
    r.headers_mut()
        .insert("set-cookie", "upstream=1".parse().unwrap());
    r
}

async fn mcp_get(State(f): State<F>, h: HeaderMap) -> Response {
    if !authorized(&f, &h) {
        return unauthorized(&f);
    }
    let rx = f.sse.lock().unwrap().take().expect("one stream");
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|e| {
            (
                Ok::<_, io::Error>(Bytes::from(format!("data: {e}\n\n"))),
                rx,
            )
        })
    });
    let mut r = Response::new(Body::from_stream(stream));
    r.headers_mut()
        .insert("content-type", "text/event-stream".parse().unwrap());
    r
}

async fn fake_upstream() -> F {
    let f: F = Arc::default();
    *f.expires_in.lock().unwrap() = 3600;
    *f.refresh_delay.lock().unwrap() = Duration::from_millis(150);
    let app = Router::new()
        .route("/.well-known/oauth-protected-resource/mcp", get(prm))
        .route("/.well-known/oauth-authorization-server/as", get(as_meta))
        .route("/as/register", post(register))
        .route("/as/token", post(token))
        .route("/mcp", post(mcp_post).get(mcp_get))
        .with_state(f.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *f.base.lock().unwrap() = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    f
}

// --- The fleet side ----------------------------------------------------------------------------

struct Fx {
    _dir: tempfile::TempDir,
    router: Router,
    state: Arc<FleetState>,
    machine: String,
    view: String,
    admin: String,
}

fn token_for(auth: &FleetAuth, role: Role, name: &str) -> String {
    let code = auth
        .create_join_code(role, name, JOIN_TTL, PUBLIC, CodeTrust::Pinned("ab"))
        .unwrap();
    auth.redeem(&JoinCode::decode(&code).unwrap().code)
        .unwrap()
        .0
}

fn fleet() -> Fx {
    fleet_with(false)
}

/// `sync`: with config sync's store too (secret adopters live there).
fn fleet_with(sync: bool) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
    let machine = token_for(&auth, Role::Machine, "mini-1");
    let view = token_for(&auth, Role::View, "phone");
    let admin = token_for(&auth, Role::Admin, "owner");
    let state = FleetState::new(
        auth,
        Settings {
            mcp_dir: Some(dir.path().to_path_buf()),
            sync_dir: sync.then(|| dir.path().to_path_buf()),
            join: Some(JoinTarget {
                url: PUBLIC.into(),
                system: true,
                fingerprint: String::new(),
                spki: String::new(),
                saved_in: None,
            }),
            ..Settings::default()
        },
    );
    Fx {
        _dir: dir,
        router: crate::fleet::server::router(state.clone()),
        state,
        machine,
        view,
        admin,
    }
}

impl Fx {
    async fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        gated: bool,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Response {
        let mut b = Request::builder().method(method).uri(path);
        if gated {
            b = b.header(VERSION_HEADER, PROTOCOL_VERSION.to_string());
        }
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let body = match body {
            Some(v) => {
                b = b.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&v).unwrap())
            }
            None => Body::empty(),
        };
        self.router
            .clone()
            .oneshot(b.body(body).unwrap())
            .await
            .unwrap()
    }

    async fn start(&self, token: &str, url: &str) -> Response {
        self.call(
            "POST",
            "/fleet/v1/mcp-broker/claude-personal/linear/login",
            Some(token),
            true,
            &[],
            Some(json!({ "url": url })),
        )
        .await
    }

    /// Sign in through the API and the callback, as the owner would from a phone.
    async fn sign_in(&self, f: &Fake) -> String {
        // Adding a server is the owner's (an admin's) call.
        let r = self
            .start(&self.admin, &format!("{}/mcp", f.base.lock().unwrap()))
            .await;
        assert_eq!(r.status(), 200);
        let a: Value = serde_json::from_slice(&text(r).await).unwrap();
        let link = reqwest::Url::parse(a["authorize_url"].as_str().unwrap()).unwrap();
        let q: std::collections::HashMap<_, _> = link.query_pairs().into_owned().collect();
        assert!(link
            .as_str()
            .starts_with(&format!("{}/as/authorize?", f.base.lock().unwrap())));
        assert_eq!(q["redirect_uri"], format!("{PUBLIC}{CALLBACK_PATH}"));
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["client_id"], "cid-1");
        assert_eq!(q["scope"], "read write");
        assert_eq!(q["resource"], format!("{}/mcp", f.base.lock().unwrap()));
        *f.challenge.lock().unwrap() = q["code_challenge"].clone();
        let state = q["state"].clone();
        let r = self
            .call(
                "GET",
                &format!("{CALLBACK_PATH}?code=code-1&state={state}"),
                None,
                false,
                &[],
                None,
            )
            .await;
        assert_eq!(r.status(), 200);
        assert!(String::from_utf8(text(r).await.to_vec())
            .unwrap()
            .contains("Signed in to linear"));
        state
    }

    async fn proxy_post(&self, id: u32) -> Response {
        self.call(
            "POST",
            "/fleet/v1/mcp/claude-personal/linear",
            Some(&self.machine),
            false,
            &[
                ("accept", "application/json, text/event-stream"),
                ("mcp-session-id", "sess-1"),
                ("cookie", "fleet=1"),
            ],
            Some(json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"})),
        )
        .await
    }
}

async fn text(r: Response) -> Bytes {
    r.into_body().collect().await.unwrap().to_bytes()
}

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buf {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// --- Tests -------------------------------------------------------------------------------------

#[tokio::test]
async fn sign_in_proxy_and_stream_without_leaking_a_token() {
    crate::test_support::ensure_callsites_stay_enabled();
    let logs = Buf::default();
    let sub = {
        let b = logs.clone();
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || b.clone())
            .finish()
    };
    // Current-thread runtime: the server's tasks log into this thread's subscriber.
    let _guard = tracing::subscriber::set_default(sub);
    let f = fake_upstream().await;
    let fx = fleet();
    let mut seen_bodies: Vec<Bytes> = Vec::new();

    // Nothing brokered yet.
    let r = fx.proxy_post(1).await;
    assert_eq!(r.status(), 404);

    let state = fx.sign_in(&f).await;
    // The same state again (a replay) and one never issued are refused.
    for s in [state.as_str(), "made-up-state"] {
        let r = fx
            .call(
                "GET",
                &format!("{CALLBACK_PATH}?code=code-1&state={s}"),
                None,
                false,
                &[],
                None,
            )
            .await;
        assert_eq!(r.status(), 400);
        let body = text(r).await;
        assert!(String::from_utf8_lossy(&body).contains("unknown, already used or expired"));
        seen_bodies.push(body);
    }

    // Without a fleet token: 401; a view's token: 403; both before any upstream call.
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp/claude-personal/linear",
            None,
            false,
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status(), 401);
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp/claude-personal/linear",
            Some(&fx.view),
            false,
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status(), 403);
    assert!(f.seen_auth.lock().unwrap().is_empty());

    // A JSON-RPC call goes through with the broker's token, the session id both ways.
    let r = fx.proxy_post(7).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["mcp-session-id"], "sess-1");
    assert!(r.headers().get("set-cookie").is_none());
    let body = text(r).await;
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["id"], 7);
    assert_eq!(v["result"]["session"], "sess-1");
    assert_eq!(
        v["result"]["cookie"], false,
        "the caller's cookies stay here"
    );
    seen_bodies.push(body);
    assert_eq!(
        *f.seen_auth.lock().unwrap(),
        vec!["Bearer AT-SECRET-0".to_owned()],
        "the upstream sees the broker's token, never the machine's"
    );

    // The SSE stream: each event arrives while the upstream is still sending.
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    *f.sse.lock().unwrap() = Some(rx);
    let r = fx
        .call(
            "GET",
            "/fleet/v1/mcp/claude-personal/linear",
            Some(&fx.machine),
            false,
            &[("accept", "text/event-stream")],
            None,
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "text/event-stream");
    assert!(r.headers().get("content-length").is_none());
    let mut body = r.into_body();
    for e in ["one", "two"] {
        tx.send(e.to_owned()).await.unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .expect("an event before the stream ends")
            .unwrap()
            .unwrap();
        assert_eq!(frame.into_data().unwrap(), format!("data: {e}\n\n"));
    }
    drop(tx);
    assert!(body.frame().await.is_none());

    // The list shows state, never tokens; the store is 0600.
    let r = fx
        .call(
            "GET",
            "/fleet/v1/mcp-broker",
            Some(&fx.view),
            true,
            &[],
            None,
        )
        .await;
    assert_eq!(r.status(), 200);
    let body = text(r).await;
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["servers"][0]["name"], "linear");
    assert_eq!(v["servers"][0]["status"], "ok");
    seen_bodies.push(body);
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(fx._dir.path().join(DB_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // The upstream revokes the access token: one refresh, the request sent again.
    *f.access.lock().unwrap() = "revoked".into();
    let r = fx.proxy_post(8).await;
    assert_eq!(r.status(), 200);
    seen_bodies.push(text(r).await);
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);

    // Signed out: gone from the list, the proxy answers 404.
    let r = fx
        .call(
            "DELETE",
            "/fleet/v1/mcp-broker/claude-personal/linear",
            Some(&fx.view),
            true,
            &[],
            None,
        )
        .await;
    assert_eq!(r.status(), 403, "a view can't sign the broker out");
    let r = fx
        .call(
            "DELETE",
            "/fleet/v1/mcp-broker/claude-personal/linear",
            Some(&fx.machine),
            true,
            &[],
            None,
        )
        .await;
    assert_eq!(r.status(), 403, "nor can a machine");
    let r = fx
        .call(
            "DELETE",
            "/fleet/v1/mcp-broker/claude-personal/linear",
            Some(&fx.admin),
            true,
            &[],
            None,
        )
        .await;
    assert_eq!(r.status(), 204);
    assert_eq!(fx.proxy_post(9).await.status(), 404);

    let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(logged.contains("mcp broker: signed in"), "{logged}");
    assert!(logged.contains("mcp broker: token refreshed"), "{logged}");
    for secret in [
        "AT-SECRET",
        "RT-SECRET",
        "code-1",
        state.as_str(),
        fx.machine.as_str(),
        fx.view.as_str(),
    ] {
        assert!(!logged.contains(secret), "{secret} reached the logs");
        for b in &seen_bodies {
            assert!(
                !String::from_utf8_lossy(b).contains(secret),
                "{secret} reached an answer"
            );
        }
    }
    drop(fx.state);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expiring_token_is_refreshed_once_under_concurrency() {
    let f = fake_upstream().await;
    // The first token lives 1 s, so it is due for a refresh after half of that.
    *f.expires_in.lock().unwrap() = 1;
    let fx = Arc::new(fleet());
    fx.sign_in(&f).await;
    *f.expires_in.lock().unwrap() = 3600;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let calls: Vec<_> = (0..12)
        .map(|i| {
            let fx = fx.clone();
            tokio::spawn(async move { fx.proxy_post(i).await.status() })
        })
        .collect();
    for c in calls {
        assert_eq!(c.await.unwrap(), 200);
    }
    assert_eq!(
        f.refreshes.load(Ordering::SeqCst),
        1,
        "one refresh for every caller; a second would have used a rotated-out token"
    );
    let g = fx
        .state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .grant("claude-personal", "linear")
        .unwrap()
        .unwrap();
    assert_eq!(g.refresh_token.as_deref(), Some("RT-SECRET-1"));
    assert_eq!(g.status, Status::Ok);
}

#[tokio::test]
async fn a_refused_refresh_needs_a_new_sign_in_and_a_network_error_does_not() {
    let f = fake_upstream().await;
    let fx = fleet();
    fx.sign_in(&f).await;
    let b = fx.state.mcp.as_ref().unwrap();
    // The authorization server forgot the refresh token.
    *f.refresh.lock().unwrap() = "something else".into();
    *f.access.lock().unwrap() = "revoked".into();
    let r = fx.proxy_post(1).await;
    assert_eq!(r.status(), 503);
    let g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert_eq!(g.status, Status::NeedsLogin);
    assert_eq!(g.error.as_deref(), Some("invalid_grant"));

    // A token endpoint that can't be reached is an error that may pass, not a lost sign-in.
    let mut g = g;
    g.status = Status::Ok;
    g.access_token = "stale".into();
    g.client.token_endpoint = "http://127.0.0.1:9/token".into();
    b.store.save(&g).unwrap();
    let r = fx.proxy_post(2).await;
    assert_eq!(r.status(), 502);
    let g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert_eq!(g.status, Status::Error);
    assert!(g.refresh_token.is_some(), "the refresh token is kept");
}

#[tokio::test]
async fn a_pending_sign_in_expires_and_is_used_once() {
    let d = tempfile::tempdir().unwrap();
    let s = McpStore::open(d.path()).unwrap();
    let p = Pending {
        profile: "claude-personal".into(),
        name: "x".into(),
        repo: String::new(),
        url: "https://x.example/mcp".into(),
        verifier: "v".into(),
        redirect_uri: "https://f.example/cb".into(),
        client: Client {
            client_id: "c".into(),
            client_secret: None,
            auth_method: "none".into(),
            token_endpoint: "https://x.example/token".into(),
            resource: "https://x.example/mcp".into(),
            scope: None,
        },
        expires_ms: 1_000,
        replaces_url: Some("https://x.example/mcp".into()),
    };
    s.put_pending("st-1", &p, 0).unwrap();
    assert!(s.take_pending("st-1", 2_000).unwrap().is_none(), "expired");
    s.put_pending("st-2", &p, 0).unwrap();
    assert_eq!(
        s.take_pending("st-2", 500)
            .unwrap()
            .unwrap()
            .replaces_url
            .as_deref(),
        Some("https://x.example/mcp")
    );
    assert!(s.take_pending("st-2", 500).unwrap().is_none(), "used");
    let raw = std::fs::read(d.path().join(DB_FILE)).unwrap();
    assert!(
        !String::from_utf8_lossy(&raw).contains("st-2"),
        "only the state's hash is stored"
    );
}

#[test]
fn urls_names_and_headers() {
    assert!(check_url("https://mcp.example.com/mcp").is_ok());
    assert!(check_url("http://127.0.0.1:8080/mcp").is_ok());
    assert!(check_url("http://localhost/mcp").is_ok());
    assert!(check_url("http://[::1]:9/mcp").is_ok());
    assert!(check_url("http://mcp.example.com/mcp").is_err());
    assert!(check_url("https://u:p@mcp.example.com/mcp").is_err());
    assert!(check_url("file:///etc/passwd").is_err());
    assert!(valid_name("linear") && valid_name("home-assistant") && valid_name("a.b_c"));
    assert!(!valid_name("") && !valid_name("../x") && !valid_name("a/b") && !valid_name(".x"));
    assert_eq!(
        parse_www_authenticate(
            r#"Bearer error="invalid_token", resource_metadata="https://x.example/.well-known/oauth-protected-resource", scope="a b""#
        ),
        (
            Some("https://x.example/.well-known/oauth-protected-resource".into()),
            Some("a b".into())
        )
    );
    assert_eq!(
        form_encode(&[("a b", "x&y=z/é".into()), ("k", "v".into())]),
        "a+b=x%26y%3Dz%2F%C3%A9&k=v"
    );
    let u = reqwest::Url::parse("https://h.example/p/q/").unwrap();
    assert_eq!(
        well_known(&u, "oauth-protected-resource", true),
        "https://h.example/.well-known/oauth-protected-resource/p/q"
    );
    assert_eq!(
        well_known(&u, "oauth-authorization-server", false),
        "https://h.example/.well-known/oauth-authorization-server"
    );
}

#[test]
fn a_short_lived_token_is_not_refreshed_on_every_request() {
    let mut g = Grant {
        profile: "p".into(),
        name: "n".into(),
        repo: String::new(),
        url: "https://x.example".into(),
        client: Client {
            client_id: "c".into(),
            client_secret: None,
            auth_method: "none".into(),
            token_endpoint: "https://x.example/t".into(),
            resource: "r".into(),
            scope: None,
        },
        access_token: "a".into(),
        refresh_token: None,
        expires_ms: 0,
        status: Status::Ok,
        error: None,
        updated_ms: 1_000_000,
    };
    assert!(fresh(&g, 5_000_000), "unknown expiry");
    g.expires_ms = 1_000_000 + 30_000;
    assert!(fresh(&g, 1_000_000 + 10_000));
    assert!(!fresh(&g, 1_000_000 + 16_000));
    g.expires_ms = 1_000_000 + 3_600_000;
    assert!(fresh(&g, 1_000_000 + 3_500_000));
    assert!(!fresh(&g, 1_000_000 + 3_545_000));
    assert!(!format!("{g:?}").contains("\"a\""), "Debug hides tokens");
}

async fn login_error(fx: &Fx, f: &Fake) -> String {
    let r = fx
        .start(&fx.admin, &format!("{}/mcp", f.base.lock().unwrap()))
        .await;
    assert_eq!(r.status(), 400);
    let v: Value = serde_json::from_slice(&text(r).await).unwrap();
    v["error"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn metadata_for_another_origin_resource_or_issuer_is_refused() {
    let f = fake_upstream().await;
    let fx = fleet();
    let base = f.base.lock().unwrap().clone();
    // The 401 points at metadata on another origin.
    *f.prm_at.lock().unwrap() =
        Some("http://localhost:1/.well-known/oauth-protected-resource".into());
    assert!(login_error(&fx, &f).await.contains("another origin"));
    *f.prm_at.lock().unwrap() = None;
    // The metadata is for another resource.
    *f.resource.lock().unwrap() = Some(format!("{base}/other"));
    assert!(login_error(&fx, &f).await.contains("different resource"));
    // A prefix of the URL (or its origin) covers it.
    *f.resource.lock().unwrap() = Some(format!("{base}/"));
    assert_eq!(
        fx.start(&fx.admin, &format!("{base}/mcp")).await.status(),
        200
    );
    *f.resource.lock().unwrap() = None;
    // The authorization server's metadata names another issuer.
    *f.issuer.lock().unwrap() = Some("https://evil.example".into());
    assert!(login_error(&fx, &f).await.contains("another issuer"));
    assert!(resource_covers(
        "https://h.example/mcp",
        "https://H.example:443/mcp/"
    ));
    assert!(!resource_covers(
        "https://h.example/mc",
        "https://h.example/mcp"
    ));
    assert!(same_issuer("https://a.example/as/", "https://a.example/as"));
    assert!(!same_issuer("https://a.example/as", "https://a.example/bs"));
}

#[tokio::test]
async fn a_machine_may_only_sign_the_same_url_in_again() {
    let f = fake_upstream().await;
    let fx = fleet();
    fx.sign_in(&f).await;
    let base = f.base.lock().unwrap().clone();
    assert_eq!(
        fx.start(&fx.machine, &format!("{base}/mcp/"))
            .await
            .status(),
        200,
        "the same URL (a trailing slash aside)"
    );
    // Another URL under the same name: an admin's call.
    let other = format!("{base}/mcp?tenant=2");
    assert_eq!(fx.start(&fx.machine, &other).await.status(), 403);
    assert_ne!(fx.start(&fx.admin, &other).await.status(), 403);
}

#[tokio::test]
async fn a_refresh_whose_caller_goes_away_still_stores_the_rotated_token() {
    let f = fake_upstream().await;
    *f.expires_in.lock().unwrap() = 1;
    let fx = fleet();
    fx.sign_in(&f).await;
    *f.expires_in.lock().unwrap() = 3600;
    *f.refresh_delay.lock().unwrap() = Duration::from_millis(400);
    tokio::time::sleep(Duration::from_millis(700)).await;
    let b = fx.state.mcp.as_ref().unwrap();
    // The caller gives up while the token endpoint is still answering: once it was asked, so
    // however slowly the refresh began, it is under way.
    let asked = || {
        let forms = f.forms.lock().unwrap();
        forms.iter().any(|q| q["grant_type"] == "refresh_token")
    };
    tokio::select! {
        got = b.access_token("claude-personal", "linear", None) => {
            panic!("answered before the caller went away: {}", got.is_ok())
        }
        () = async {
            while !asked() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        } => {}
    }
    let stored = || {
        let g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
        g.refresh_token
    };
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while stored().as_deref() != Some("RT-SECRET-1") {
        assert!(
            std::time::Instant::now() < until,
            "the rotated refresh token was not stored"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);
    // And the next request uses it without another refresh.
    assert_eq!(fx.proxy_post(1).await.status(), 200);
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_signed_out_server_is_not_brought_back_by_a_refresh() {
    let f = fake_upstream().await;
    let fx = fleet();
    fx.sign_in(&f).await;
    let b = fx.state.mcp.as_ref().unwrap();
    let mut g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert!(b.store.remove("claude-personal", "linear").unwrap());
    g.access_token = "late".into();
    assert!(!b.store.update_tokens(&g).unwrap());
    assert!(b
        .store
        .grant("claude-personal", "linear")
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn refreshes_back_off_while_the_authorization_server_is_down() {
    let f = fake_upstream().await;
    let fx = fleet();
    fx.sign_in(&f).await;
    let b = fx.state.mcp.as_ref().unwrap();
    let mut g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    g.access_token = "stale".into();
    g.client.token_endpoint = "http://127.0.0.1:9/token".into();
    b.store.save(&g).unwrap();
    assert_eq!(fx.proxy_post(1).await.status(), 502);
    // The next caller fails at once instead of trying the dead server again.
    let t = std::time::Instant::now();
    let r = fx.proxy_post(2).await;
    assert_eq!(r.status(), 502);
    assert!(String::from_utf8_lossy(&text(r).await).contains("trying again in"));
    assert!(t.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn the_broker_never_reaches_private_or_local_addresses_for_a_public_server() {
    let b = Broker::open(tempfile::tempdir().unwrap().path()).unwrap();
    let public = b.net_for("https://mcp.example.com/mcp");
    for u in [
        "https://10.1.2.3/mcp",
        "https://192.168.1.10/mcp",
        "https://172.16.0.1/mcp",
        "https://100.64.0.1/mcp",
        "https://169.254.169.254/latest",
        "https://[fd00::1]/mcp",
        "https://[fe80::1]/mcp",
        "https://[::ffff:10.0.0.1]/mcp",
        "https://127.0.0.1/mcp",
        "https://localhost/mcp",
        "https://0.0.0.0/mcp",
    ] {
        assert!(public.to(u).is_err(), "{u}");
    }
    assert!(public.to("https://93.184.215.14/mcp").is_ok());
    // A loopback MCP server may use loopback (a server on the fleet server's own machine).
    let local = b.net_for("http://127.0.0.1:8123/mcp");
    assert!(local.to("http://127.0.0.1:8123/token").is_ok());
    assert!(local.to("https://10.0.0.1/token").is_err());
    // A name resolving to loopback is refused when connecting, with a coarse error only.
    let e = discover(public, "https://localhost/mcp", None)
        .await
        .unwrap_err();
    assert!(format!("{e:#}").contains("public servers"), "{e:#}");
    let (client, u) = local.to("http://127.0.0.1:9/x").unwrap();
    let _ = (client, u);
}

#[tokio::test]
async fn only_an_admin_adds_a_name_or_signs_one_out() {
    let f = fake_upstream().await;
    let fx = fleet();
    let url = format!("{}/mcp", f.base.lock().unwrap());
    // A machine can't add a name (else: sign out, then in again at any URL).
    let r = fx.start(&fx.machine, &url).await;
    assert_eq!(r.status(), 403);
    assert!(String::from_utf8_lossy(&text(r).await).contains("pooltime server mcp login"));
    fx.sign_in(&f).await;
    // It may sign the same one in again (after needs_login).
    assert_eq!(fx.start(&fx.machine, &url).await.status(), 200);
    let del = |t: String| {
        let fx = &fx;
        async move {
            fx.call(
                "DELETE",
                "/fleet/v1/mcp-broker/claude-personal/linear",
                Some(&t),
                true,
                &[],
                None,
            )
            .await
            .status()
        }
    };
    assert_eq!(del(fx.machine.clone()).await, 403);
    assert!(fx
        .state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .grant("claude-personal", "linear")
        .unwrap()
        .is_some());
    assert_eq!(del(fx.admin.clone()).await, 204);
}

#[test]
fn reserved_and_translated_ranges_are_refused() {
    for ip in [
        "240.0.0.1",
        "255.255.255.255",
        "198.18.0.1",
        "198.19.255.1",
        "64:ff9b::a00:1",
        "64:ff9b:1::a00:1",
        "2002:a00:1::1",
        "fec0::1",
    ] {
        assert!(!allowed_ip(ip.parse().unwrap(), true), "{ip}");
    }
    for ip in ["198.20.0.1", "93.184.215.14", "2606:4700::1"] {
        assert!(allowed_ip(ip.parse().unwrap(), false), "{ip}");
    }
}

#[tokio::test]
async fn a_sign_in_started_before_the_url_changed_does_not_complete() {
    let f = fake_upstream().await;
    let fx = fleet();
    fx.sign_in(&f).await;
    let base = f.base.lock().unwrap().clone();
    // A machine signs the name in again at its URL...
    let r = fx.start(&fx.machine, &format!("{base}/mcp")).await;
    assert_eq!(r.status(), 200);
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    let link = reqwest::Url::parse(a["authorize_url"].as_str().unwrap()).unwrap();
    let q: std::collections::HashMap<_, _> = link.query_pairs().into_owned().collect();
    *f.challenge.lock().unwrap() = q["code_challenge"].clone();
    // ...meanwhile an admin points it at another URL.
    let b = fx.state.mcp.as_ref().unwrap();
    let mut g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    g.url = format!("{base}/mcp?tenant=2");
    b.store.save(&g).unwrap();
    let r = fx
        .call(
            "GET",
            &format!("{CALLBACK_PATH}?code=code-1&state={}", q["state"]),
            None,
            false,
            &[],
            None,
        )
        .await;
    let page = String::from_utf8(text(r).await.to_vec()).unwrap();
    assert!(page.contains("changed on the fleet server"), "{page}");
    let g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert_eq!(
        g.url,
        format!("{base}/mcp?tenant=2"),
        "the admin's change stands"
    );
}

#[test]
fn a_db_from_before_replaces_url_is_upgraded() {
    let d = tempfile::tempdir().unwrap();
    let c = rusqlite::Connection::open(d.path().join(DB_FILE)).unwrap();
    c.execute_batch(
        "CREATE TABLE mcp_logins (state_hash TEXT PRIMARY KEY, profile TEXT NOT NULL,
             name TEXT NOT NULL, url TEXT NOT NULL, verifier TEXT NOT NULL,
             redirect_uri TEXT NOT NULL, client_id TEXT NOT NULL, client_secret TEXT,
             auth_method TEXT NOT NULL, token_endpoint TEXT NOT NULL, resource TEXT NOT NULL,
             scope TEXT, expires_ms INTEGER NOT NULL);",
    )
    .unwrap();
    drop(c);
    McpStore::open(d.path()).unwrap();
    let s = McpStore::open(d.path()).unwrap();
    assert!(s.take_pending("none", 0).unwrap().is_none());
}

const REPO: &str = "git__github.com__acme__my%5Fapp";

/// A sign-in bound to one repo: its own grant, its own proxy URL, listed only to a client that
/// asks for repo-bound ones, and signed out on its own.
#[tokio::test]
async fn a_repo_bound_sign_in_has_its_own_grant_route_and_listing() {
    let f = fake_upstream().await;
    let fx = fleet();
    let url = format!("{}/mcp", f.base.lock().unwrap());
    // A machine can't add one.
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp-broker/claude-personal/linear/login",
            Some(&fx.machine),
            true,
            &[],
            Some(json!({ "url": url, "repo": REPO })),
        )
        .await;
    assert_eq!(r.status(), 403);
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp-broker/claude-personal/linear/login",
            Some(&fx.admin),
            true,
            &[],
            Some(json!({ "url": url, "repo": "not a key" })),
        )
        .await;
    assert_eq!(r.status(), 400);
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp-broker/claude-personal/linear/login",
            Some(&fx.admin),
            true,
            &[],
            Some(json!({ "url": url, "repo": REPO })),
        )
        .await;
    assert_eq!(r.status(), 200);
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    let link = reqwest::Url::parse(a["authorize_url"].as_str().unwrap()).unwrap();
    let q: std::collections::HashMap<_, _> = link.query_pairs().into_owned().collect();
    *f.challenge.lock().unwrap() = q["code_challenge"].clone();
    let r = fx
        .call(
            "GET",
            &format!("{CALLBACK_PATH}?code=code-1&state={}", q["state"]),
            None,
            false,
            &[],
            None,
        )
        .await;
    assert_eq!(r.status(), 200);
    assert!(String::from_utf8(text(r).await.to_vec())
        .unwrap()
        .contains("(repo git__github.com__acme__my%5Fapp)"));
    let b = fx.state.mcp.as_ref().unwrap();
    assert!(b
        .store
        .grant("claude-personal", "linear")
        .unwrap()
        .is_none());
    let g = b
        .store
        .grant_at("claude-personal", "linear", REPO)
        .unwrap()
        .unwrap();
    assert_eq!(g.repo, REPO);

    let post = |path: String| {
        let fx = &fx;
        async move {
            fx.call(
                "POST",
                &path,
                Some(&fx.machine),
                false,
                &[("accept", "application/json, text/event-stream")],
                Some(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
            )
            .await
            .status()
        }
    };
    let bound = format!(
        "/fleet/v1/mcp/claude-personal/linear/repo/{}",
        repo_segment(REPO)
    );
    assert_eq!(post(bound.clone()).await, 200);
    assert_eq!(
        post("/fleet/v1/mcp/claude-personal/linear".into()).await,
        404,
        "not every repo's"
    );
    assert_eq!(
        post("/fleet/v1/mcp/claude-personal/linear/repo/git__github.com__acme__else".into()).await,
        404
    );
    let r = fx
        .call("POST", &bound, Some(&fx.view), false, &[], Some(json!({})))
        .await;
    assert_eq!(r.status(), 403);

    let list = |q: &'static str| {
        let fx = &fx;
        async move {
            let r = fx
                .call(
                    "GET",
                    &format!("/fleet/v1/mcp-broker{q}"),
                    Some(&fx.machine),
                    true,
                    &[],
                    None,
                )
                .await;
            serde_json::from_slice::<Value>(&text(r).await).unwrap()
        }
    };
    assert_eq!(
        list("").await["servers"],
        json!([]),
        "an older agent never sees it"
    );
    let l = list("?repos=1").await;
    assert_eq!(l["servers"][0]["repo"], REPO, "{l}");
    assert_eq!(l["pool_mcp"], Value::Null, "no pool here");
    assert!(l["pool_mcp_off"].as_str().unwrap().contains("runs no pool"));

    // A machine may sign it in again at its URL, not at another.
    let again = |u: String| {
        let fx = &fx;
        async move {
            fx.call(
                "POST",
                "/fleet/v1/mcp-broker/claude-personal/linear/login",
                Some(&fx.machine),
                true,
                &[],
                Some(json!({ "url": u, "repo": REPO })),
            )
            .await
            .status()
        }
    };
    assert_eq!(again(url.clone()).await, 200);
    assert_eq!(again(format!("{url}/other")).await, 403);

    let del = |q: String| {
        let fx = &fx;
        async move {
            fx.call(
                "DELETE",
                &format!("/fleet/v1/mcp-broker/claude-personal/linear{q}"),
                Some(&fx.admin),
                true,
                &[],
                None,
            )
            .await
            .status()
        }
    };
    assert_eq!(
        del(String::new()).await,
        404,
        "the every-repo one isn't there"
    );
    assert_eq!(del(format!("?repo={}", repo_segment(REPO))).await, 204);
    assert_eq!(post(bound).await, 404);
}

/// A `mcp.db` from before repo-bound sign-ins opens with its grants every repo's.
#[test]
fn an_older_mcp_db_is_migrated() {
    let d = tempfile::tempdir().unwrap();
    let conn = rusqlite::Connection::open(d.path().join(DB_FILE)).unwrap();
    conn.execute_batch(
        "CREATE TABLE mcp_grants (profile TEXT NOT NULL, name TEXT NOT NULL, url TEXT NOT NULL,
             client_id TEXT NOT NULL, client_secret TEXT, auth_method TEXT NOT NULL,
             token_endpoint TEXT NOT NULL, resource TEXT NOT NULL, scope TEXT,
             access_token TEXT NOT NULL, refresh_token TEXT, expires_ms INTEGER NOT NULL,
             status TEXT NOT NULL, error TEXT, updated_ms INTEGER NOT NULL,
             PRIMARY KEY (profile, name));
         CREATE TABLE mcp_logins (state_hash TEXT PRIMARY KEY, profile TEXT NOT NULL,
             name TEXT NOT NULL, url TEXT NOT NULL, verifier TEXT NOT NULL,
             redirect_uri TEXT NOT NULL, client_id TEXT NOT NULL, client_secret TEXT,
             auth_method TEXT NOT NULL, token_endpoint TEXT NOT NULL, resource TEXT NOT NULL,
             scope TEXT, expires_ms INTEGER NOT NULL);
         INSERT INTO mcp_grants VALUES ('p', 'linear', 'https://x.example/mcp', 'c', NULL,
             'none', 'https://x.example/t', 'r', NULL, 'a', 'rt', 0, 'ok', NULL, 1);",
    )
    .unwrap();
    drop(conn);
    let s = McpStore::open(d.path()).unwrap();
    let g = s.grant("p", "linear").unwrap().unwrap();
    assert_eq!(
        (g.repo.as_str(), g.refresh_token.as_deref()),
        ("", Some("rt"))
    );
    // The same name can now be signed in once more, for a repo.
    let mut r = g.clone();
    r.repo = REPO.into();
    s.save(&r).unwrap();
    assert_eq!(s.list(Some("p"), true).unwrap().len(), 2);
    assert_eq!(s.list(Some("p"), false).unwrap().len(), 1);
    // Opening again changes nothing.
    drop(s);
    let s = McpStore::open(d.path()).unwrap();
    assert_eq!(s.list(None, true).unwrap().len(), 2);
}

/// `--repo` takes the repo's remote in any spelling, or the key itself, and makes the key config
/// sync makes for a checkout of it.
#[test]
fn a_repo_argument_is_the_same_key_config_sync_makes() {
    for s in [
        "github.com/Acme/My_App",
        "git@github.com:acme/my_app.git",
        "https://github.com/acme/my_app",
        REPO,
    ] {
        assert_eq!(repo_key_arg(s).unwrap(), REPO, "{s}");
    }
    assert!(repo_key_arg("not a repo").is_err());
    assert!(valid_repo_key("path__tools"));
    assert!(!valid_repo_key("git__") && !valid_repo_key("git__a/b") && !valid_repo_key("x"));
    // A real checkout (local git, no network).
    let d = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(std::process::Command::new("git")
            .args(args)
            .current_dir(d.path())
            .output()
            .unwrap()
            .status
            .success());
    };
    git(&["init", "-q"]);
    git(&["remote", "add", "origin", "git@github.com:acme/my_app.git"]);
    assert_eq!(
        crate::fleet::agent::sync::repo_key(d.path(), &[]).as_deref(),
        Some(REPO)
    );
}

// --- Adopting a machine's own sign-in ---------------------------------------------------------

impl Fx {
    /// A machine's Claude Code sign-in (client `cid-1`, the fake's current refresh token) handed
    /// to the broker.
    async fn adopt(&self, token: &str, f: &Fake, extra: Value) -> Response {
        let base = f.base.lock().unwrap().clone();
        let mut body = json!({
            "url": format!("{base}/mcp"),
            "client_id": "cid-1",
            "refresh_token": f.refresh.lock().unwrap().clone(),
            "scope": "read",
            "issuer": format!("{base}/as"),
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        // The fake upstream is on loopback, which only admins may name outside tests.
        self.state
            .mcp
            .as_ref()
            .unwrap()
            .loopback_for_machines
            .store(true, Ordering::SeqCst);
        self.call(
            "POST",
            "/fleet/v1/mcp-broker/claude-personal/linear/adopt",
            Some(token),
            true,
            &[],
            Some(body),
        )
        .await
    }

    fn allow(&self, machine: &str) {
        self.state
            .mcp
            .as_ref()
            .unwrap()
            .store
            .allow_adopter(machine, Some("claude-personal"), true)
            .unwrap();
    }
}

#[tokio::test]
async fn an_adopted_sign_in_is_refreshed_once_then_brokered_and_a_retry_is_known() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    fx.allow("mini-1");
    let r = fx.adopt(&fx.machine, &f, json!({})).await;
    assert_eq!(r.status(), 200);
    let body = text(r).await;
    assert!(!String::from_utf8_lossy(&body).contains("SECRET"));
    let a: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(a["outcome"], "adopted");
    assert_eq!(
        f.refreshes.load(Ordering::SeqCst),
        1,
        "proved by one refresh"
    );
    let b = fx.state.mcp.as_ref().unwrap();
    let g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert_eq!(g.refresh_token.as_deref(), Some("RT-SECRET-1"));
    assert_eq!(g.client.client_id, "cid-1");
    assert_eq!(g.client.scope.as_deref(), Some("read"));
    assert_eq!(g.status, Status::Ok);
    // Machines reach it like any brokered server.
    assert_eq!(fx.proxy_post(1).await.status(), 200);
    let l = b.store.list(None, true).unwrap();
    assert_eq!(l[0].adopted_from.as_deref(), Some("mini-1"));
    // The machine never heard back (offline) and sends its, now rotated-out, copy again.
    *f.refresh.lock().unwrap() = "RT-SECRET-1".into();
    let r = fx
        .adopt(&fx.machine, &f, json!({"refresh_token": "RT-LAPTOP"}))
        .await;
    assert_eq!(r.status(), 200);
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(a["outcome"], "adopted-before", "its own, used up");
    assert_eq!(
        f.refreshes.load(Ordering::SeqCst),
        1,
        "nothing refreshed again"
    );
    let g2 = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert_eq!(g2.refresh_token, g.refresh_token, "the broker's copy kept");
}

#[tokio::test]
async fn only_an_admin_or_an_allowed_machine_adopts_a_new_name() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    let r = fx.adopt(&fx.machine, &f, json!({})).await;
    assert_eq!(r.status(), 403);
    assert!(String::from_utf8_lossy(&text(r).await).contains("allow-adopt"));
    assert_eq!(fx.adopt(&fx.view, &f, json!({})).await.status(), 403);
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 0, "nothing was tried");
    assert!(fx
        .state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .grant("claude-personal", "linear")
        .unwrap()
        .is_none());
    assert_eq!(fx.adopt(&fx.admin, &f, json!({})).await.status(), 200);
    // Taken away again: refused.
    fx.state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .allow_adopter("mini-1", Some("claude-personal"), true)
        .unwrap();
    assert!(fx
        .state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .may_adopt("mini-1", "claude-personal")
        .unwrap());
    fx.state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .allow_adopter("mini-1", Some("claude-personal"), false)
        .unwrap();
    assert!(!fx
        .state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .may_adopt("mini-1", "claude-personal")
        .unwrap());
}

impl Fx {
    /// `machine` reports serving `profiles`.
    fn serves(&self, machine: &str, profiles: &[&str]) {
        use crate::fleet::proto::{MachineReport, ProfileInfo};
        self.state.registry().report(
            machine,
            MachineReport {
                profiles: profiles
                    .iter()
                    .map(|p| ProfileInfo {
                        id: (*p).into(),
                        ..ProfileInfo::default()
                    })
                    .collect(),
                ..MachineReport::default()
            },
            std::time::Instant::now(),
        );
    }

    async fn adopt_to(&self, token: &str, f: &Fake, profile: &str) -> Response {
        let base = f.base.lock().unwrap().clone();
        let body = json!({
            "url": format!("{base}/mcp"),
            "client_id": "cid-1",
            "refresh_token": f.refresh.lock().unwrap().clone(),
            "issuer": format!("{base}/as"),
        });
        self.state
            .mcp
            .as_ref()
            .unwrap()
            .loopback_for_machines
            .store(true, Ordering::SeqCst);
        self.call(
            "POST",
            &format!("/fleet/v1/mcp-broker/{profile}/linear/adopt"),
            Some(token),
            true,
            &[],
            Some(body),
        )
        .await
    }
}

#[tokio::test]
async fn the_machine_the_owner_signs_in_on_adds_a_new_name_of_a_profile_it_serves() {
    // A plugin's server signed in to on the laptop for the first time: the broker lacks the
    // name. The owner named the laptop as where it signs in (`server secret allow-adopt`), so
    // no `server mcp allow-adopt` is needed for a profile it serves; any other machine, another
    // profile and the work profile are still refused.
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet_with(true);
    fx.serves("mini-1", &["claude-personal", "claude-work"]);
    let sync = fx.state.sync.as_ref().unwrap();
    assert!(sync.allow_secret_adopter("phone", true, 1).unwrap());
    let r = fx.adopt(&fx.machine, &f, json!({})).await;
    assert_eq!(r.status(), 403, "mini-1 isn't the sign-in machine");
    let msg = String::from_utf8_lossy(&text(r).await).into_owned();
    assert!(msg.contains("secret allow-adopt mini-1"), "{msg}");
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 0);
    assert!(sync.allow_secret_adopter("mini-1", true, 2).unwrap());
    // Not a profile it serves (another account's, say): refused.
    assert_eq!(
        fx.adopt_to(&fx.machine, &f, "claude-other").await.status(),
        403
    );
    // The work profile: refused for any machine, even one allowed for it explicitly.
    let b = fx.state.mcp.as_ref().unwrap();
    b.store
        .allow_adopter("mini-1", Some("claude-work"), true)
        .unwrap();
    let r = fx.adopt_to(&fx.machine, &f, "claude-work").await;
    assert_eq!(r.status(), 403);
    assert!(String::from_utf8_lossy(&text(r).await).contains("work profile"));
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 0, "nothing was tried");
    let r = fx.adopt(&fx.machine, &f, json!({})).await;
    assert_eq!(r.status(), 200);
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(a["outcome"], "adopted");
    assert!(!b.store.may_adopt("mini-1", "claude-personal").unwrap());
    let l = b.store.list(None, true).unwrap();
    assert_eq!(l[0].adopted_from.as_deref(), Some("mini-1"));
    // Taken back: a new name is refused again.
    assert!(sync.allow_secret_adopter("mini-1", false, 3).unwrap());
    assert!(b.store.remove("claude-personal", "linear").unwrap());
    *f.refresh.lock().unwrap() = "RT-LAPTOP-2".into();
    let r = fx
        .adopt(&fx.machine, &f, json!({"refresh_token": "RT-LAPTOP-2"}))
        .await;
    assert_eq!(r.status(), 403);
}

#[tokio::test]
async fn a_machine_can_ask_whether_the_broker_took_its_sign_in_without_handing_it_over() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    fx.allow("mini-1");
    let check = |hash: String| {
        fx.call(
            "POST",
            "/fleet/v1/mcp-broker/claude-personal/linear/adopt-check",
            Some(&fx.machine),
            true,
            &[],
            Some(json!({ "token_hash": hash })),
        )
    };
    let hash = crate::fleet::sync::sha256_hex(b"RT-LAPTOP");
    let r = check(hash.clone()).await;
    assert_eq!(r.status(), 200);
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(a["outcome"], "not-taken");
    let r = fx.adopt(&fx.machine, &f, json!({})).await;
    assert_eq!(r.status(), 200);
    assert!(r
        .headers()
        .contains_key(crate::fleet::proto::ADOPT_ANSWER_HEADER));
    let a: Value = serde_json::from_slice(&text(check(hash).await).await).unwrap();
    assert_eq!(a["outcome"], "adopted-before");
    let other = crate::fleet::sync::sha256_hex(b"RT-OTHER");
    let a: Value = serde_json::from_slice(&text(check(other).await).await).unwrap();
    assert_eq!(a["outcome"], "not-taken");
    assert_eq!(
        f.refreshes.load(Ordering::SeqCst),
        1,
        "asking refreshes nothing"
    );
    // A refusal carries the header too (so a machine knows it isn't a proxy's 5xx).
    let r = fx.adopt(&fx.view, &f, json!({})).await;
    assert!(r
        .headers()
        .contains_key(crate::fleet::proto::ADOPT_ANSWER_HEADER));
}

#[tokio::test]
async fn profiles_the_owner_lists_as_refused_are_never_adopted_into() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let dir = tempfile::tempdir().unwrap();
    let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
    let machine = token_for(&auth, Role::Machine, "mini-1");
    let state = FleetState::new(
        auth,
        Settings {
            mcp_dir: Some(dir.path().to_path_buf()),
            adopt_refused_profiles: vec!["claude-client".into()],
            ..Settings::default()
        },
    );
    let fx = Fx {
        _dir: dir,
        router: crate::fleet::server::router(state.clone()),
        state,
        machine: machine.clone(),
        view: String::new(),
        admin: String::new(),
    };
    fx.state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .allow_adopter("mini-1", Some("claude-client"), true)
        .unwrap();
    let r = fx.adopt_to(&machine, &f, "claude-client").await;
    assert_eq!(r.status(), 403);
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_refused_or_mismatched_adoption_stores_nothing() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-CURRENT".into();
    let fx = fleet();
    fx.allow("mini-1");
    // A rotated-out refresh token (Claude Code refreshed meanwhile).
    let r = fx
        .adopt(&fx.machine, &f, json!({"refresh_token": "RT-OLD"}))
        .await;
    assert_eq!(r.status(), 422);
    let msg = String::from_utf8_lossy(&text(r).await).into_owned();
    assert!(
        msg.contains("invalid_grant") && !msg.contains("RT-"),
        "{msg}"
    );
    // Another authorization server than the one the client was registered with.
    let r = fx
        .adopt(
            &fx.machine,
            &f,
            json!({"issuer": "https://other.example.com/as"}),
        )
        .await;
    assert_eq!(r.status(), 400);
    // No refresh token at all.
    let r = fx
        .adopt(&fx.machine, &f, json!({"refresh_token": ""}))
        .await;
    assert_eq!(r.status(), 400);
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 0);
    assert!(fx
        .state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .list(None, true)
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_working_brokered_name_is_kept_and_another_url_is_never_taken() {
    let f = fake_upstream().await;
    let fx = fleet();
    fx.sign_in(&f).await;
    fx.allow("mini-1");
    let b = fx.state.mcp.as_ref().unwrap();
    let before = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    // A second seed's own sign-in of the same server: the broker's working one stays.
    let r = fx
        .adopt(&fx.machine, &f, json!({"refresh_token": "RT-OTHER-SEED"}))
        .await;
    assert_eq!(r.status(), 200);
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(a["outcome"], "already");
    assert_eq!(
        b.store.grant("claude-personal", "linear").unwrap().unwrap(),
        before
    );
    // The same name at another URL: an admin's call, even for an allowed machine.
    let base = f.base.lock().unwrap().clone();
    let r = fx
        .adopt(
            &fx.machine,
            &f,
            json!({"url": format!("{base}/mcp?tenant=2")}),
        )
        .await;
    assert_eq!(r.status(), 403);
    // A name that needs a new sign-in at the same URL: any machine may hand its own over.
    fx.state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .allow_adopter("mini-1", Some("claude-personal"), false)
        .unwrap();
    let mut g = before.clone();
    g.status = Status::NeedsLogin;
    b.store.save(&g).unwrap();
    let n = f.refreshes.load(Ordering::SeqCst);
    let r = fx.adopt(&fx.machine, &f, json!({})).await;
    assert_eq!(r.status(), 200);
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(a["outcome"], "adopted");
    assert_eq!(f.refreshes.load(Ordering::SeqCst), n + 1);
    let g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert_eq!(g.status, Status::Ok);
}

#[tokio::test]
async fn a_repo_bound_adoption_keeps_its_repo() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    fx.allow("mini-1");
    let r = fx.adopt(&fx.machine, &f, json!({"repo": REPO})).await;
    assert_eq!(r.status(), 200);
    let b = fx.state.mcp.as_ref().unwrap();
    assert!(b
        .store
        .grant("claude-personal", "linear")
        .unwrap()
        .is_none());
    assert!(b
        .store
        .grant_at("claude-personal", "linear", REPO)
        .unwrap()
        .is_some());
    assert_eq!(
        fx.adopt(&fx.machine, &f, json!({"repo": "bad key"}))
            .await
            .status(),
        400
    );
}

#[tokio::test]
async fn a_machine_never_makes_the_broker_reach_loopback_or_a_private_address() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    fx.allow("mini-1");
    let b = fx.state.mcp.as_ref().unwrap();
    for url in [
        format!("{}/mcp", f.base.lock().unwrap()),
        "https://10.0.0.5/mcp".to_owned(),
        "https://[fd00::1]/mcp".to_owned(),
    ] {
        b.loopback_for_machines.store(false, Ordering::SeqCst);
        let r = fx
            .call(
                "POST",
                "/fleet/v1/mcp-broker/claude-personal/linear/adopt",
                Some(&fx.machine),
                true,
                &[],
                Some(
                    json!({"url": url, "client_id": "cid-1", "refresh_token": "RT-LAPTOP",
                            "issuer": format!("{}/as", f.base.lock().unwrap())}),
                ),
            )
            .await;
        assert_eq!(r.status(), 403, "{url}");
        assert!(String::from_utf8_lossy(&text(r).await).contains("admin only"));
    }
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 0);
    // An admin may (a server on the fleet server's own machine).
    b.loopback_for_machines.store(false, Ordering::SeqCst);
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp-broker/claude-personal/linear/adopt",
            Some(&fx.admin),
            true,
            &[],
            Some(json!({"url": format!("{}/mcp", f.base.lock().unwrap()), "client_id": "cid-1",
                        "refresh_token": "RT-LAPTOP", "issuer": format!("{}/as", f.base.lock().unwrap())})),
        )
        .await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn a_sign_in_used_up_by_the_refresh_but_not_stored_is_reported_as_lost() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    fx.allow("mini-1");
    // The row the broker wrote before refreshing disappears while the refresh runs.
    let store = fx.state.mcp.as_ref().unwrap().store.clone();
    *f.on_refresh.lock().unwrap() = Some(Box::new(move || {
        store.remove("claude-personal", "linear").unwrap();
    }));
    let r = fx.adopt(&fx.machine, &f, json!({})).await;
    assert_eq!(r.status(), 409);
    let msg = String::from_utf8_lossy(&text(r).await).into_owned();
    assert!(
        msg.contains("sign it in again") && !msg.contains("RT-"),
        "{msg}"
    );
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);
    assert!(fx
        .state
        .mcp
        .as_ref()
        .unwrap()
        .store
        .grant("claude-personal", "linear")
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_refused_hand_over_puts_back_the_sign_in_it_would_have_replaced() {
    let f = fake_upstream().await;
    let fx = fleet();
    fx.sign_in(&f).await;
    let b = fx.state.mcp.as_ref().unwrap();
    let mut g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    g.status = Status::NeedsLogin;
    b.store.save(&g).unwrap();
    let r = fx
        .adopt(&fx.machine, &f, json!({"refresh_token": "RT-STALE"}))
        .await;
    assert_eq!(r.status(), 422);
    assert_eq!(
        b.store.grant("claude-personal", "linear").unwrap().unwrap(),
        g
    );
}

#[tokio::test]
async fn only_a_refused_sign_in_is_replaced_by_any_machine_and_only_with_an_issuer() {
    let f = fake_upstream().await;
    let fx = fleet();
    fx.sign_in(&f).await;
    let b = fx.state.mcp.as_ref().unwrap();
    let mut g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    g.status = Status::Error;
    b.store.save(&g).unwrap();
    // Failing for a reason that may pass: not a machine's to replace without the permission.
    assert_eq!(fx.adopt(&fx.machine, &f, json!({})).await.status(), 403);
    // No issuer recorded with the sign-in.
    fx.allow("mini-1");
    assert_eq!(
        fx.adopt(&fx.machine, &f, json!({"issuer": ""}))
            .await
            .status(),
        400
    );
    assert_eq!(fx.adopt(&fx.machine, &f, json!({})).await.status(), 200);
}

/// The tab is closed, or the phone locks, while the code is exchanged: the sign-in is used up by then, so
/// it has to be kept.
#[tokio::test]
async fn a_sign_in_whose_browser_goes_away_during_the_exchange_is_kept() {
    let f = fake_upstream().await;
    *f.code_delay.lock().unwrap() = Duration::from_millis(300);
    let fx = fleet();
    let url = format!("{}/mcp", f.base.lock().unwrap());
    let r = fx.start(&fx.admin, &url).await;
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    let link = reqwest::Url::parse(a["authorize_url"].as_str().unwrap()).unwrap();
    let q: std::collections::HashMap<_, _> = link.query_pairs().into_owned().collect();
    *f.challenge.lock().unwrap() = q["code_challenge"].clone();
    let path = format!("{CALLBACK_PATH}?code=code-1&state={}", q["state"]);
    let exchanged = async {
        while f.forms.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = fx.call("GET", &path, None, false, &[], None) => panic!("answered before the drop"),
        () = exchanged => {}
    }
    let b = fx.state.mcp.as_ref().unwrap();
    let kept = || b.store.grant("claude-personal", "linear").unwrap();
    for _ in 0..400 {
        if kept().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(kept().expect("the sign-in is lost").status, Status::Ok);
}

#[tokio::test]
async fn the_permission_to_adopt_is_per_profile() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    let b = fx.state.mcp.as_ref().unwrap();
    b.store
        .allow_adopter("mini-1", Some("claude-other"), true)
        .unwrap();
    assert_eq!(fx.adopt(&fx.machine, &f, json!({})).await.status(), 403);
    assert_eq!(
        b.store.adopters().unwrap(),
        vec![("mini-1".to_owned(), "claude-other".to_owned())]
    );
    // Revoking the machine takes every profile's away.
    b.store.allow_adopter("mini-1", None, false).unwrap();
    assert!(b.store.adopters().unwrap().is_empty());
}

#[tokio::test]
async fn an_adopt_whose_machine_stops_waiting_after_the_refresh_still_stores_the_tokens() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    fx.allow("mini-1");
    let b = fx.state.mcp.as_ref().unwrap().clone();
    // The machine gives up (its request dropped) just as the authorization server has rotated
    // the tokens, before the broker has their answer.
    let rotated = Arc::new(tokio::sync::Notify::new());
    let r2 = rotated.clone();
    *f.on_refresh.lock().unwrap() = Some(Box::new(move || r2.notify_one()));
    tokio::select! {
        _ = fx.adopt(&fx.machine, &f, json!({})) => panic!("answered before the drop"),
        _ = rotated.notified() => {}
    }
    // The adoption goes on without the machine.
    for _ in 0..400 {
        let g = b.store.grant("claude-personal", "linear").unwrap();
        if g.is_some_and(|g| g.status == Status::Ok)
            && b.store.unfinished_adoptions().unwrap().is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);
    let g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert_eq!(g.status, Status::Ok);
    assert_eq!(
        g.refresh_token.as_deref(),
        Some("RT-SECRET-1"),
        "the rotated refresh token was stored"
    );
    assert!(b.store.unfinished_adoptions().unwrap().is_empty());
    // The machine asks again with its copy: known as this hand-over.
    *f.refresh.lock().unwrap() = "RT-SECRET-1".into();
    let r = fx
        .adopt(&fx.machine, &f, json!({"refresh_token": "RT-LAPTOP"}))
        .await;
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(a["outcome"], "adopted-before");
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);
}

/// From here on `mcp.db` refuses `write` (`INSERT ON mcp_adopted`, say): what is on disk then is
/// what a server that stopped right before that write leaves behind.
fn stop_before(fleet_dir: &Path, write: &str) {
    Connection::open(fleet_dir.join(DB_FILE))
        .unwrap()
        .execute_batch(&format!(
            "CREATE TRIGGER stopped BEFORE {write} BEGIN SELECT RAISE(ABORT, 'stopped'); END;"
        ))
        .unwrap();
}

/// `mcp.db` takes what [`stop_before`] had it refuse again.
fn writes_again(fleet_dir: &Path) {
    Connection::open(fleet_dir.join(DB_FILE))
        .unwrap()
        .execute_batch("DROP TRIGGER stopped")
        .unwrap();
}

/// The server starts again on what [`stop_before`] left.
fn start_again(fleet_dir: &Path) -> Broker {
    writes_again(fleet_dir);
    Broker::open(fleet_dir).unwrap()
}

#[tokio::test]
async fn a_server_that_stops_while_it_stores_an_adoption_never_holds_tokens_it_says_it_did_not_take(
) {
    // Each write after the refresh. Together: each waits out the store's retries.
    let stops = [
        "UPDATE ON mcp_grants WHEN NEW.status = 'ok'",
        "INSERT ON mcp_adopted",
        "DELETE ON mcp_adopting WHEN (SELECT status FROM mcp_grants) = 'ok'",
    ];
    futures_util::future::join_all(stops.map(|write| async move {
        let f = fake_upstream().await;
        *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
        let fx = fleet();
        fx.allow("mini-1");
        let dir = fx._dir.path();
        stop_before(dir, write);
        let r = fx.adopt(&fx.machine, &f, json!({})).await;
        assert_eq!(r.status(), 409, "{write}: the stop was reached");
        assert_eq!(f.refreshes.load(Ordering::SeqCst), 1, "{write}");

        let b = start_again(dir);
        let hash = crate::fleet::sync::sha256_hex(b"RT-LAPTOP");
        let taken = adopted_before(&b, "claude-personal", "linear", "", &hash)
            .await
            .unwrap();
        let held = b.store.grant("claude-personal", "linear").unwrap();
        // Holding the new tokens while the machine is told to go on with its used-up copy is
        // what gets both revoked.
        assert_eq!(
            (held.map(|g| g.status), taken),
            (None, false),
            "{write}: all of it or nothing"
        );
        assert!(b.store.unfinished_adoptions().unwrap().is_empty());
    }))
    .await;
}

#[tokio::test]
async fn a_hand_over_after_one_that_could_not_be_stored_still_puts_back_what_was_there_first() {
    // With a sign-in there before (one that may work again), and with none.
    futures_util::future::join_all([true, false].map(|signed_in| async move {
        let f = fake_upstream().await;
        let fx = fleet();
        fx.allow("mini-1");
        let store = &fx.state.mcp.as_ref().unwrap().store;
        if signed_in {
            fx.sign_in(&f).await;
            let mut g = store.grant("claude-personal", "linear").unwrap().unwrap();
            g.status = Status::Error;
            store.save(&g).unwrap();
        }
        let before = store.grant("claude-personal", "linear").unwrap();
        assert_eq!(before.is_some(), signed_in);

        *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
        stop_before(fx._dir.path(), "INSERT ON mcp_adopted");
        assert_eq!(fx.adopt(&fx.machine, &f, json!({})).await.status(), 409);
        // The store works again, the server never stopped, and the machine hands its copy, used
        // up by now, over once more.
        writes_again(fx._dir.path());
        let r = fx
            .adopt(&fx.machine, &f, json!({"refresh_token": "RT-LAPTOP"}))
            .await;
        assert_eq!(r.status(), 422);
        // Not `assert_eq`: a failure would be told without the rows.
        assert!(
            store.grant("claude-personal", "linear").unwrap() == before,
            "signed in before: {signed_in}"
        );
        assert!(store.unfinished_adoptions().unwrap().is_empty());
    }))
    .await;
}

#[tokio::test]
async fn a_resent_hand_over_is_known_while_the_store_takes_no_writes() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    fx.allow("mini-1");
    assert_eq!(fx.adopt(&fx.machine, &f, json!({})).await.status(), 200);
    let other = Connection::open(fx._dir.path().join(DB_FILE)).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let r = fx
        .adopt(&fx.machine, &f, json!({"refresh_token": "RT-LAPTOP"}))
        .await;
    assert_eq!(r.status(), 200);
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(a["outcome"], "adopted-before");
}

#[tokio::test]
async fn a_sign_in_taken_before_is_known_behind_another_machines_that_could_not_be_stored() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    fx.allow("mini-1");
    assert_eq!(fx.adopt(&fx.machine, &f, json!({})).await.status(), 200);
    let b = fx.state.mcp.as_ref().unwrap();
    let mut g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    g.status = Status::Error;
    b.store.save(&g).unwrap();
    // It was made with another client than the next one (the fake upstream takes one only).
    Connection::open(fx._dir.path().join(DB_FILE))
        .unwrap()
        .execute_batch(
            "UPDATE mcp_grants SET client_id = 'cid-0'; UPDATE mcp_adopted SET client_id = 'cid-0'",
        )
        .unwrap();
    // Another machine's sign-in to the same server, used up but not stored.
    *f.refresh.lock().unwrap() = "RT-OTHER".into();
    stop_before(fx._dir.path(), "INSERT ON mcp_adopted");
    assert_eq!(fx.adopt(&fx.machine, &f, json!({})).await.status(), 409);
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 2, "both were used up");
    writes_again(fx._dir.path());
    let hash = crate::fleet::sync::sha256_hex(b"RT-LAPTOP");
    assert!(
        adopted_before(b, "claude-personal", "linear", "", &hash)
            .await
            .unwrap(),
        "the broker still holds what it took first"
    );
}

#[tokio::test]
async fn a_sign_out_that_stops_halfway_changes_nothing() {
    let f = fake_upstream().await;
    *f.refresh.lock().unwrap() = "RT-LAPTOP".into();
    let fx = fleet();
    fx.allow("mini-1");
    assert_eq!(fx.adopt(&fx.machine, &f, json!({})).await.status(), 200);
    let dir = fx._dir.path();
    stop_before(dir, "DELETE ON mcp_grants");
    let store = &fx.state.mcp.as_ref().unwrap().store;
    assert!(store.remove("claude-personal", "linear").is_err());

    let b = start_again(dir);
    let hash = crate::fleet::sync::sha256_hex(b"RT-LAPTOP");
    assert!(b
        .store
        .grant("claude-personal", "linear")
        .unwrap()
        .is_some());
    assert!(
        adopted_before(&b, "claude-personal", "linear", "", &hash)
            .await
            .unwrap(),
        "still signed in, so still known as taken from the machine"
    );
    assert!(b.store.remove("claude-personal", "linear").unwrap());
    assert!(!b.store.remove("claude-personal", "linear").unwrap());
}

#[test]
fn an_adoption_a_stopped_server_left_halfway_is_undone_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let grant = |name: &str, rt: &str, status: Status, error: Option<&str>| Grant {
        profile: "claude-personal".into(),
        name: name.into(),
        repo: String::new(),
        url: "https://mcp.example.com/mcp".into(),
        client: Client {
            client_id: "cid".into(),
            client_secret: None,
            auth_method: "none".into(),
            token_endpoint: "https://auth.example.com/token".into(),
            resource: "https://mcp.example.com/mcp".into(),
            scope: Some("read".into()),
        },
        access_token: "AT".into(),
        refresh_token: Some(rt.into()),
        expires_ms: 1,
        status,
        error: error.map(str::to_owned),
        updated_ms: 1,
    };
    let prev = grant("linear", "RT-PREV", Status::NeedsLogin, Some("refused"));
    {
        let b = Broker::open(dir.path()).unwrap();
        b.store.save(&prev).unwrap();
        // Two adoptions the server stopped during: one replacing a sign-in, one of a new name.
        b.store
            .begin_adopting(&grant(
                "linear",
                "RT-NEW",
                Status::NeedsLogin,
                Some(BEING_ADOPTED),
            ))
            .unwrap();
        b.store
            .begin_adopting(&grant(
                "tracker",
                "RT-NEW",
                Status::NeedsLogin,
                Some(BEING_ADOPTED),
            ))
            .unwrap();
        // And one that saved its tokens but stopped before forgetting what it kept aside.
        b.store
            .begin_adopting(&grant(
                "wiki",
                "RT-NEW",
                Status::NeedsLogin,
                Some(BEING_ADOPTED),
            ))
            .unwrap();
        b.store
            .save(&grant("wiki", "RT-DONE", Status::Ok, None))
            .unwrap();
        assert_eq!(b.store.unfinished_adoptions().unwrap().len(), 3);
    }
    let b = Broker::open(dir.path()).unwrap();
    assert_eq!(
        b.store.grant("claude-personal", "linear").unwrap().unwrap(),
        prev,
        "the replaced sign-in is back"
    );
    assert!(b
        .store
        .grant("claude-personal", "tracker")
        .unwrap()
        .is_none());
    assert_eq!(
        b.store
            .grant("claude-personal", "wiki")
            .unwrap()
            .unwrap()
            .refresh_token
            .as_deref(),
        Some("RT-DONE"),
        "a finished one is kept"
    );
    assert!(b.store.unfinished_adoptions().unwrap().is_empty());
}

// --- Localhost callbacks (a plugin's public client, e.g. Slack's) -----------------------------

impl Fx {
    /// Start a sign-in with a pre-registered public client and a localhost callback, as
    /// `pooltime agent mcp login` does for a plugin's server.
    async fn start_local(&self, token: &str, f: &Fake, name: &str) -> Response {
        self.call(
            "POST",
            &format!("/fleet/v1/mcp-broker/claude-personal/{name}/login"),
            Some(token),
            true,
            &[],
            Some(json!({
                "url": format!("{}/mcp", f.base.lock().unwrap()),
                "client_id": "cid-1",
                "callback_port": 3118,
            })),
        )
        .await
    }

    async fn finish(&self, token: &str, body: Value) -> Response {
        self.call(
            "POST",
            "/fleet/v1/mcp-broker/finish",
            Some(token),
            true,
            &[],
            Some(body),
        )
        .await
    }
}

#[test]
fn a_localhost_redirect_is_the_one_claude_code_registers_and_a_pasted_address_is_read() {
    assert_eq!(local_redirect_uri(3118), "http://localhost:3118/callback");
    let p = parse_callback("http://localhost:3118/callback?code=c-1&state=s-1").unwrap();
    assert_eq!(
        (p.state.as_str(), p.code.as_deref(), p.error.as_deref()),
        ("s-1", Some("c-1"), None)
    );
    assert!(
        !format!("{p:?}").contains("c-1"),
        "the code is never in Debug"
    );
    let p = parse_callback("state=s-2&error=access_denied").unwrap();
    assert_eq!(p.error.as_deref(), Some("access_denied"));
    assert!(parse_callback("http://localhost:3118/callback").is_err());
    assert!(parse_callback("http://localhost:3118/callback?code=c").is_err());
}

#[tokio::test]
async fn a_sign_in_with_a_plugin_client_and_a_localhost_callback_is_relayed_and_refreshed_without_a_secret(
) {
    let f = fake_upstream().await;
    let fx = fleet();
    let b = fx.state.mcp.as_ref().unwrap();
    // A port of 0 is no port.
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp-broker/claude-personal/linear/login",
            Some(&fx.admin),
            true,
            &[],
            Some(json!({
                "url": format!("{}/mcp", f.base.lock().unwrap()),
                "client_id": "cid-1",
                "callback_port": 0,
            })),
        )
        .await;
    assert_eq!(r.status(), 400);
    // No registration (the fake's would refuse this redirect): the plugin's client id.
    let r = fx.start_local(&fx.admin, &f, "linear").await;
    assert_eq!(r.status(), 200);
    let a: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(a["redirect_uri"], "http://localhost:3118/callback");
    let link = reqwest::Url::parse(a["authorize_url"].as_str().unwrap()).unwrap();
    let q: std::collections::HashMap<_, _> = link.query_pairs().into_owned().collect();
    assert_eq!(q["redirect_uri"], "http://localhost:3118/callback");
    assert_eq!(q["client_id"], "cid-1");
    assert_eq!(q["code_challenge_method"], "S256");
    *f.challenge.lock().unwrap() = q["code_challenge"].clone();
    let state = q["state"].clone();

    // The relay takes a machine or admin token, and a state it issued.
    let r = fx
        .finish(&fx.view, json!({"state": state, "code": "code-1"}))
        .await;
    assert_eq!(r.status(), 403);
    let r = fx
        .finish(&fx.machine, json!({"state": "made-up", "code": "code-1"}))
        .await;
    assert_eq!(r.status(), 200);
    let v: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(v["outcome"], "unknown-state");
    let r = fx
        .finish(&fx.machine, json!({"state": state, "code": "code-1"}))
        .await;
    assert_eq!(r.status(), 200);
    let v: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(v["outcome"], "signed-in");
    assert_eq!(v["name"], "linear");
    assert_eq!(v["profile"], "claude-personal");
    // Used once.
    let r = fx
        .finish(&fx.machine, json!({"state": state, "code": "code-1"}))
        .await;
    let v: Value = serde_json::from_slice(&text(r).await).unwrap();
    assert_eq!(v["outcome"], "unknown-state");

    // The code went with the localhost redirect, as a public client: no secret.
    let exchange = f.forms.lock().unwrap()[0].clone();
    assert_eq!(exchange["grant_type"], "authorization_code");
    assert_eq!(exchange["redirect_uri"], "http://localhost:3118/callback");
    assert!(!exchange.contains_key("client_secret"));
    let g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert_eq!(g.client.auth_method, "none");
    assert_eq!(g.client.client_secret, None);

    // A refresh: the client id alone.
    let mut g = g;
    g.expires_ms = 1;
    b.store.save(&g).unwrap();
    assert_eq!(fx.proxy_post(1).await.status(), 200);
    assert_eq!(f.refreshes.load(Ordering::SeqCst), 1);
    let refresh = f.forms.lock().unwrap().last().unwrap().clone();
    assert_eq!(refresh["grant_type"], "refresh_token");
    assert_eq!(refresh["client_id"], "cid-1");
    assert!(!refresh.contains_key("client_secret"));

    // Slack refuses a refresh with a 200 and `ok: false`: a new sign-in, not a passing error.
    *f.slack_errors.lock().unwrap() = true;
    *f.refresh.lock().unwrap() = "something else".into();
    let mut g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    g.expires_ms = 1;
    b.store.save(&g).unwrap();
    assert_eq!(fx.proxy_post(2).await.status(), 503);
    let g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert_eq!(g.status, Status::NeedsLogin);
    assert_eq!(g.error.as_deref(), Some("invalid_refresh_token"));
}

#[tokio::test]
async fn a_pending_localhost_sign_in_keeps_its_redirect_and_finishes_from_a_pasted_address() {
    let f = fake_upstream().await;
    let fx = fleet();
    let b = fx.state.mcp.as_ref().unwrap();
    let req = McpLoginRequest {
        url: format!("{}/mcp", f.base.lock().unwrap()),
        client_id: Some("cid-1".into()),
        callback_port: Some(3118),
        ..McpLoginRequest::default()
    };
    // The redirect must be the port's.
    assert!(start_login(
        b,
        "claude-personal",
        "linear",
        &req,
        &redirect_uri(PUBLIC),
        None
    )
    .await
    .is_err());
    let (link, _) = start_login(
        b,
        "claude-personal",
        "linear",
        &req,
        &local_redirect_uri(3118),
        None,
    )
    .await
    .unwrap();
    let q: std::collections::HashMap<_, _> = reqwest::Url::parse(&link)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    *f.challenge.lock().unwrap() = q["code_challenge"].clone();
    // What `pooltime server mcp finish` reads: the address the browser ended on.
    let pasted = format!(
        "http://localhost:3118/callback?code=code-1&state={}",
        q["state"]
    );
    let p = parse_callback(&pasted).unwrap();
    // The pending sign-in holds the localhost redirect (peeked at, then put back).
    let pending = b
        .store
        .take_pending(&p.state, crate::util::now_ms())
        .unwrap()
        .unwrap();
    assert_eq!(pending.redirect_uri, "http://localhost:3118/callback");
    assert_eq!(pending.client.auth_method, "none");
    b.store
        .put_pending(&p.state, &pending, crate::util::now_ms())
        .unwrap();
    assert_eq!(
        finish_login(b, &p.state, p.code.as_deref(), p.error.as_deref()).await,
        Callback::SignedIn {
            profile: "claude-personal".into(),
            name: "linear".into(),
            repo: String::new(),
        }
    );
    assert_eq!(
        f.forms.lock().unwrap()[0]["redirect_uri"],
        "http://localhost:3118/callback"
    );
}

#[tokio::test]
async fn a_machine_adds_a_name_by_signing_in_only_with_the_owners_grant() {
    let f = fake_upstream().await;
    let fx = fleet_with(true);
    let b = fx.state.mcp.as_ref().unwrap();
    // The fake upstream is on loopback, which only admins may name outside tests.
    b.loopback_for_machines.store(true, Ordering::SeqCst);
    let r = fx.start_local(&fx.machine, &f, "slack").await;
    assert_eq!(r.status(), 403);
    let msg = String::from_utf8_lossy(&text(r).await).into_owned();
    assert!(msg.contains("allow-adopt mini-1"), "{msg}");
    // The machine the owner signs in on, for a profile it serves.
    fx.serves("mini-1", &["claude-personal"]);
    let sync = fx.state.sync.as_ref().unwrap();
    assert!(sync.allow_secret_adopter("mini-1", true, 1).unwrap());
    assert_eq!(fx.start_local(&fx.machine, &f, "slack").await.status(), 200);
    // Never the work profile: not even for a machine that serves it and is allowed it by name.
    fx.serves("mini-1", &["claude-personal", "claude-work"]);
    b.store
        .allow_adopter("mini-1", Some("claude-work"), true)
        .unwrap();
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp-broker/claude-work/slack/login",
            Some(&fx.machine),
            true,
            &[],
            Some(json!({"url": format!("{}/mcp", f.base.lock().unwrap()), "client_id": "cid-1", "callback_port": 3118})),
        )
        .await;
    assert_eq!(r.status(), 403);
    assert!(String::from_utf8_lossy(&text(r).await).contains("work profile"));
    // Nor (outside tests) a private address.
    b.loopback_for_machines.store(false, Ordering::SeqCst);
    let r = fx.start_local(&fx.machine, &f, "slack").await;
    assert_eq!(r.status(), 403);
    assert!(String::from_utf8_lossy(&text(r).await).contains("private address"));
}

#[tokio::test]
async fn same_named_servers_of_two_repos_sign_in_refresh_and_proxy_apart() {
    // Two repos' own `sentry` (another org, another account each), signed in from the laptop
    // with a localhost callback and a dynamically registered client: two sign-ins, each bound
    // to its repo, refreshed and proxied apart.
    let (fa, fb) = (fake_upstream().await, fake_upstream().await);
    let fx = fleet();
    let b = fx.state.mcp.as_ref().unwrap();
    let (ra, rb) = (
        "git__example.com__acme__app-a",
        "git__example.com__acme__app-b",
    );
    for (f, repo, port) in [(&fa, ra, 4101u16), (&fb, rb, 4102u16)] {
        let r = fx
            .call(
                "POST",
                "/fleet/v1/mcp-broker/claude-personal/sentry/login",
                Some(&fx.admin),
                true,
                &[],
                Some(json!({
                    "url": format!("{}/mcp", f.base.lock().unwrap()),
                    "repo": repo,
                    "callback_port": port,
                })),
            )
            .await;
        assert_eq!(r.status(), 200);
        let a: Value = serde_json::from_slice(&text(r).await).unwrap();
        let local = format!("http://localhost:{port}/callback");
        assert_eq!(a["redirect_uri"], local.as_str());
        // Registered dynamically with the localhost redirect, as Claude Code does.
        assert_eq!(*f.registered.lock().unwrap(), vec![local.clone()]);
        let link = reqwest::Url::parse(a["authorize_url"].as_str().unwrap()).unwrap();
        let q: std::collections::HashMap<_, _> = link.query_pairs().into_owned().collect();
        assert_eq!(q["redirect_uri"], local);
        *f.challenge.lock().unwrap() = q["code_challenge"].clone();
        let r = fx
            .finish(&fx.machine, json!({"state": q["state"], "code": "code-1"}))
            .await;
        let v: Value = serde_json::from_slice(&text(r).await).unwrap();
        assert_eq!(v["outcome"], "signed-in");
        assert_eq!(v["name"], "sentry");
        assert_eq!(v["repo"], repo);
        assert_eq!(f.forms.lock().unwrap()[0]["redirect_uri"], local);
    }
    let ga = b
        .store
        .grant_at("claude-personal", "sentry", ra)
        .unwrap()
        .unwrap();
    let gb = b
        .store
        .grant_at("claude-personal", "sentry", rb)
        .unwrap()
        .unwrap();
    assert_eq!(ga.url, format!("{}/mcp", fa.base.lock().unwrap()));
    assert_eq!(gb.url, format!("{}/mcp", fb.base.lock().unwrap()));
    assert!(
        b.store
            .grant("claude-personal", "sentry")
            .unwrap()
            .is_none(),
        "no sign-in for every repo"
    );
    let rows = b.store.list(Some("claude-personal"), true).unwrap();
    let mut repos: Vec<_> = rows.iter().map(|r| r.repo.clone()).collect();
    repos.sort();
    assert_eq!(repos, vec![Some(ra.to_owned()), Some(rb.to_owned())]);

    let proxy = |repo: &'static str| {
        let fx = &fx;
        async move {
            fx.call(
                "POST",
                &format!("/fleet/v1/mcp/claude-personal/sentry/repo/{repo}"),
                Some(&fx.machine),
                false,
                &[("accept", "application/json, text/event-stream")],
                Some(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
            )
            .await
            .status()
        }
    };
    assert_eq!(proxy(ra).await, 200);
    assert_eq!(fa.seen_auth.lock().unwrap().len(), 1);
    assert!(
        fb.seen_auth.lock().unwrap().is_empty(),
        "app-a's goes to its own org only"
    );
    assert_eq!(proxy(rb).await, 200);
    assert_eq!(fb.seen_auth.lock().unwrap().len(), 1);
    // The unbound name isn't signed in.
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp/claude-personal/sentry",
            Some(&fx.machine),
            false,
            &[],
            Some(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
        )
        .await;
    assert_eq!(r.status(), 404);

    // app-a's token expires: only it is refreshed, at its own server; app-b's stays as it was.
    let mut ga = ga;
    ga.expires_ms = 1;
    b.store.save(&ga).unwrap();
    assert_eq!(proxy(ra).await, 200);
    assert_eq!(fa.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(fb.refreshes.load(Ordering::SeqCst), 0);
    let ga2 = b
        .store
        .grant_at("claude-personal", "sentry", ra)
        .unwrap()
        .unwrap();
    let gb2 = b
        .store
        .grant_at("claude-personal", "sentry", rb)
        .unwrap()
        .unwrap();
    assert_ne!(ga2.refresh_token, ga.refresh_token);
    assert_eq!(gb2.refresh_token, gb.refresh_token);
    assert_eq!(gb2.updated_ms, gb.updated_ms);
}

#[tokio::test]
async fn a_machine_signs_a_repos_name_in_again_without_a_grant_but_adds_one_only_with_it() {
    let f = fake_upstream().await;
    let fx = fleet_with(true);
    let b = fx.state.mcp.as_ref().unwrap();
    b.loopback_for_machines.store(true, Ordering::SeqCst);
    let url = format!("{}/mcp", f.base.lock().unwrap());
    let start = |repo: &'static str| {
        let (fx, url) = (&fx, url.clone());
        async move {
            fx.call(
                "POST",
                "/fleet/v1/mcp-broker/claude-personal/sentry/login",
                Some(&fx.machine),
                true,
                &[],
                Some(json!({"url": url, "repo": repo, "callback_port": 4101})),
            )
            .await
            .status()
        }
    };
    // Not brokered for app-a: a new name, refused without the grant.
    assert_eq!(start("git__example.com__acme__app-a").await, 403);
    // Brokered for app-b (signed in by the owner, now refused upstream): signed in again.
    let mut g = Grant {
        profile: "claude-personal".into(),
        name: "sentry".into(),
        repo: "git__example.com__acme__app-b".into(),
        url: url.clone(),
        client: Client {
            client_id: "cid-1".into(),
            client_secret: None,
            auth_method: "none".into(),
            token_endpoint: format!("{}/as/token", f.base.lock().unwrap()),
            resource: url.clone(),
            scope: None,
        },
        access_token: "old".into(),
        refresh_token: None,
        expires_ms: 0,
        status: Status::NeedsLogin,
        error: Some("invalid_grant".into()),
        updated_ms: 1,
    };
    b.store.save(&g).unwrap();
    assert_eq!(start("git__example.com__acme__app-b").await, 200);
    // That doesn't let it add app-a's.
    assert_eq!(start("git__example.com__acme__app-a").await, 403);
    g.repo = String::new();
    b.store.save(&g).unwrap();
    assert_eq!(
        start("git__example.com__acme__app-a").await,
        403,
        "the unbound name doesn't stand for a repo's"
    );
    // A work profile's name is never signed in again by a machine, even at its own URL and for
    // a machine that serves the profile and is allowed it by name: as adopt.
    fx.serves("mini-1", &["claude-personal", "claude-work"]);
    b.store
        .allow_adopter("mini-1", Some("claude-work"), true)
        .unwrap();
    g.profile = "claude-work".into();
    b.store.save(&g).unwrap();
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp-broker/claude-work/sentry/login",
            Some(&fx.machine),
            true,
            &[],
            Some(json!({"url": url, "callback_port": 4101})),
        )
        .await;
    assert_eq!(r.status(), 403);
    assert!(String::from_utf8_lossy(&text(r).await).contains("work profile"));
    // The owner still may.
    let r = fx
        .call(
            "POST",
            "/fleet/v1/mcp-broker/claude-work/sentry/login",
            Some(&fx.admin),
            true,
            &[],
            Some(json!({"url": url, "callback_port": 4101})),
        )
        .await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn a_sign_in_replaces_only_the_url_its_start_was_decided_on() {
    // A sign-in started while the name pointed at A (as the route saw it) doesn't complete once
    // the owner pointed it at B, even if B was stored before discovery finished.
    let f = fake_upstream().await;
    let fx = fleet();
    let b = fx.state.mcp.as_ref().unwrap();
    let url = format!("{}/mcp", f.base.lock().unwrap());
    let req = McpLoginRequest {
        url: url.clone(),
        client_id: Some("cid-1".into()),
        callback_port: Some(3118),
        ..McpLoginRequest::default()
    };
    // The name already points at B when start_login runs, but the caller decided on A.
    let mut g = Grant {
        profile: "claude-personal".into(),
        name: "linear".into(),
        repo: String::new(),
        url: "https://b.example/mcp".into(),
        client: Client {
            client_id: "c".into(),
            client_secret: None,
            auth_method: "none".into(),
            token_endpoint: "https://b.example/token".into(),
            resource: "https://b.example/mcp".into(),
            scope: None,
        },
        access_token: "x".into(),
        refresh_token: None,
        expires_ms: 0,
        status: Status::Ok,
        error: None,
        updated_ms: 1,
    };
    b.store.save(&g).unwrap();
    let (link, _) = start_login(
        b,
        "claude-personal",
        "linear",
        &req,
        &local_redirect_uri(3118),
        Some(url.clone()),
    )
    .await
    .unwrap();
    let q: std::collections::HashMap<_, _> = reqwest::Url::parse(&link)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    *f.challenge.lock().unwrap() = q["code_challenge"].clone();
    match finish_login(b, &q["state"], Some("code-1"), None).await {
        Callback::Failed(why) => assert!(why.contains("changed"), "{why}"),
        other => panic!("{other:?}"),
    }
    g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    assert_eq!(g.url, "https://b.example/mcp", "B stays");
}

#[tokio::test]
async fn slack_style_errors_are_refusals_but_a_rate_limit() {
    let f = fake_upstream().await;
    let fx = fleet();
    let b = fx.state.mcp.as_ref().unwrap();
    fx.sign_in(&f).await;
    let l: Value = serde_json::from_slice(
        &text(
            fx.call(
                "GET",
                "/fleet/v1/mcp-broker",
                Some(&fx.machine),
                true,
                &[],
                None,
            )
            .await,
        )
        .await,
    )
    .unwrap();
    assert_eq!(l["local_callbacks"], true, "the capability is listed");
    let net = b.net_for(&format!("{}/mcp", f.base.lock().unwrap()));
    let g = b.store.grant("claude-personal", "linear").unwrap().unwrap();
    // A token endpoint answering 200 with ok:false.
    let app = Router::new().route(
        "/token",
        post(|body: Bytes| async move {
            let q = form(&body);
            axum::Json(json!({"ok": false, "error": q["refresh_token"].clone()})).into_response()
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ep = format!("http://127.0.0.1:{}/token", l.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let mut client = g.client.clone();
    client.token_endpoint = ep;
    for (code, refused) in [
        ("invalid_refresh_token", true),
        ("token_revoked", true),
        ("some_new_error", true),
        ("ratelimited", false),
        ("internal_error", false),
    ] {
        let r = token_request(
            net,
            &client,
            vec![
                ("grant_type", "refresh_token".to_owned()),
                ("refresh_token", code.to_owned()),
            ],
        )
        .await;
        match r {
            Err(OAuthError::Refused(c)) => assert!(refused && c == code, "{code}"),
            Err(OAuthError::Other(_)) => assert!(!refused, "{code}"),
            _ => panic!("{code}"),
        }
    }
}
