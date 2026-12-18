//! The remote admin key and where management credentials count from (security review of the
//! remote pool management PR): requests go through the real router in-process, each with the
//! peer address a served socket would record, so other machines can be played without a LAN.

use crate::support;

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use http::{Request, StatusCode};
use pooltime::config::Paths;
use pooltime::remote_admin;
use pooltime::server::shutdown::ClientAddr;
use support::{Boot, Pool};
use tower::ServiceExt;

const LOCAL_KEY: &str = "mgmt-test-key";

struct Fixture {
    _pool: Pool,
    srv: support::Booted,
    paths: Paths,
}

async fn fixture() -> Fixture {
    let pool = Pool::new();
    let srv = pool.boot(Boot::default()).await;
    let paths = Paths::under(pool.dir.path());
    Fixture {
        _pool: pool,
        srv,
        paths,
    }
}

/// One request through the router. `peer: None` is an in-process call (no socket address).
async fn call(
    f: &Fixture,
    method: &str,
    path: &str,
    peer: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (StatusCode, http::HeaderMap, String) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        // A non-browser client sends whatever `Host` it likes.
        .header("host", format!("127.0.0.1:{}", f.srv.addr.port()));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let mut req = req
        .body(Body::from(body.unwrap_or_default().to_string()))
        .unwrap();
    if let Some(p) = peer {
        let ip: std::net::IpAddr = p.parse().unwrap();
        let addr = SocketAddr::new(ip, 50000);
        req.extensions_mut().insert(ConnectInfo(ClientAddr(addr)));
    }
    let app = pooltime::server::router::router(f.srv.app.clone());
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

fn bearer(k: &str) -> String {
    format!("Bearer {k}")
}

/// The `pooltime_mgmt=...` pair a response set.
fn cookie_of(h: &http::HeaderMap) -> String {
    let set = h
        .get("set-cookie")
        .expect("a session cookie")
        .to_str()
        .unwrap();
    set.split(';').next().unwrap().to_string()
}

async fn can_manage(f: &Fixture, peer: Option<&str>, headers: &[(&str, &str)]) -> bool {
    call(f, "GET", "/api/v1/session", peer, headers, None)
        .await
        .0
        == StatusCode::OK
}

/// A session a remote admin's one-time code opened.
async fn remote_session(f: &Fixture, key: &str, peer: &str) -> String {
    let auth = bearer(key);
    let (st, _, body) = call(
        f,
        "POST",
        "/api/v1/session/code",
        Some(peer),
        &[("authorization", &auth)],
        Some("{}"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let code: serde_json::Value = serde_json::from_str(&body).unwrap();
    let code = code["code"].as_str().unwrap().to_string();
    let (st, h, body) = call(
        f,
        "POST",
        "/api/v1/session",
        Some(peer),
        &[],
        Some(&format!("{{\"code\":\"{code}\"}}")),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    cookie_of(&h)
}

#[tokio::test]
async fn a_remote_admins_session_ends_with_remote_admin_and_never_widens_its_sources() {
    let f = fixture().await;
    let lan = "192.168.1.9";
    let (cfg, _) =
        remote_admin::enable(&f.paths, Some(vec!["192.168.1.0/24".into()]), false).unwrap();
    let cookie = remote_session(&f, &cfg.key, lan).await;
    let local = pooltime::server::mgmt::session_token(LOCAL_KEY);
    assert!(!cookie.contains(&local), "not the local session token");
    let with = [("cookie", cookie.as_str())];
    assert!(can_manage(&f, Some(lan), &with).await);
    // Only from where the remote key itself may come.
    assert!(!can_manage(&f, Some("10.0.0.9"), &with).await);
    assert!(!can_manage(&f, None, &with).await, "in-process");

    // Rotating ends it, from every address (loopback with a spoofed Host included).
    remote_admin::enable(&f.paths, None, true).unwrap();
    assert!(!can_manage(&f, Some(lan), &with).await);
    assert!(!can_manage(&f, Some("127.0.0.1"), &with).await);

    // Disabling ends a fresh one too, and the account survives a delete attempt.
    let cfg = remote_admin::load_host(&f.paths).unwrap().unwrap();
    let cookie = remote_session(&f, &cfg.key, lan).await;
    let with = [("cookie", cookie.as_str())];
    assert!(can_manage(&f, Some(lan), &with).await);
    remote_admin::disable(&f.paths).unwrap();
    for peer in [Some(lan), Some("127.0.0.1"), Some("203.0.113.5"), None] {
        assert!(!can_manage(&f, peer, &with).await, "{peer:?}");
        let (st, _, _) = call(&f, "DELETE", "/api/v1/accounts/work", peer, &with, None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{peer:?}");
    }
    assert!(f.srv.app.registry.get(&"work".parse().unwrap()).is_some());
}

#[tokio::test]
async fn this_machines_key_and_sessions_count_from_another_machine_only_when_allowed() {
    let f = fixture().await;
    let key = bearer(LOCAL_KEY);
    let local_cookie = format!(
        "pooltime_mgmt={}",
        pooltime::server::mgmt::session_token(LOCAL_KEY)
    );
    for creds in [
        [("authorization", key.as_str())],
        [("cookie", local_cookie.as_str())],
    ] {
        assert!(can_manage(&f, Some("127.0.0.1"), &creds).await);
        assert!(can_manage(&f, Some("::1"), &creds).await);
        // In-process (the fleet server's pool passthrough injects the key itself).
        assert!(can_manage(&f, None, &creds).await);
        // From the LAN with a spoofed loopback Host: refused while remote admin is off.
        assert!(!can_manage(&f, Some("192.168.1.9"), &creds).await);
        let (st, _, _) = call(
            &f,
            "DELETE",
            "/api/v1/accounts/nope",
            Some("192.168.1.9"),
            &creds,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    // A LAN peer cannot open a local session with the key either.
    let (st, h, _) = call(
        &f,
        "POST",
        "/api/v1/session",
        Some("192.168.1.9"),
        &[],
        Some(&format!("{{\"k\":\"{LOCAL_KEY}\"}}")),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert!(h.get("set-cookie").is_none());

    remote_admin::enable(&f.paths, Some(vec!["192.168.1.0/24".into()]), false).unwrap();
    assert!(can_manage(&f, Some("192.168.1.9"), &[("authorization", &key)]).await);
    assert!(!can_manage(&f, Some("10.1.1.1"), &[("authorization", &key)]).await);
}

#[tokio::test]
async fn the_remote_key_needs_an_allowed_source_and_in_process_calls_are_not_loopback() {
    let f = fixture().await;
    let (cfg, _) = remote_admin::enable(&f.paths, None, false).unwrap();
    let auth = bearer(&cfg.key);
    let with = [("authorization", auth.as_str())];
    assert!(can_manage(&f, Some("192.168.1.9"), &with).await);
    assert!(can_manage(&f, Some("100.100.1.2"), &with).await);
    assert!(can_manage(&f, Some("127.0.0.1"), &with).await);
    assert!(!can_manage(&f, Some("203.0.113.5"), &with).await);
    // A call made inside the daemon (the fleet server's proxies) has no address: never loopback.
    assert!(!can_manage(&f, None, &with).await);
}

#[tokio::test]
async fn a_code_in_the_dashboard_url_is_redeemed_only_on_a_navigation_the_user_started() {
    let f = fixture().await;
    let key = bearer(LOCAL_KEY);
    let (_, _, body) = call(
        &f,
        "POST",
        "/api/v1/session/code",
        Some("127.0.0.1"),
        &[("authorization", &key)],
        Some("{}"),
    )
    .await;
    let code: serde_json::Value = serde_json::from_str(&body).unwrap();
    let path = format!("/?code={}", code["code"].as_str().unwrap());
    for site in ["cross-site", "same-site"] {
        // Ten tries would burn a live code; these never reach it.
        for _ in 0..10 {
            let (st, h, _) = call(
                &f,
                "GET",
                "/?code=2222-2222",
                Some("127.0.0.1"),
                &[("sec-fetch-site", site)],
                None,
            )
            .await;
            assert_eq!(st, StatusCode::OK);
            assert!(h.get("set-cookie").is_none());
        }
        let (st, _, _) = call(
            &f,
            "GET",
            &path,
            Some("127.0.0.1"),
            &[("sec-fetch-site", site)],
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{site}: not redeemed");
    }
    let (st, h, _) = call(
        &f,
        "GET",
        &path,
        Some("127.0.0.1"),
        &[("sec-fetch-site", "none")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::SEE_OTHER);
    assert!(cookie_of(&h).starts_with("pooltime_mgmt="));
}

#[tokio::test]
async fn an_in_process_call_never_counts_for_the_remote_key_even_with_any() {
    let f = fixture().await;
    let (cfg, _) = remote_admin::enable(&f.paths, Some(vec!["any".into()]), false).unwrap();
    let auth = bearer(&cfg.key);
    let with = [("authorization", auth.as_str())];
    assert!(
        can_manage(&f, Some("203.0.113.5"), &with).await,
        "any: every address"
    );
    assert!(!can_manage(&f, None, &with).await, "never in-process");
    // Nor can an in-process caller mint a remote session.
    let (st, _, _) = call(
        &f,
        "POST",
        "/api/v1/session/code",
        None,
        &[("authorization", &auth)],
        Some("{}"),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // A remote session counts from a real address only.
    let cookie = remote_session(&f, &cfg.key, "203.0.113.5").await;
    assert!(!can_manage(&f, None, &[("cookie", cookie.as_str())]).await);
}

#[tokio::test]
async fn this_machines_key_from_elsewhere_says_it_counts_only_from_loopback() {
    let f = fixture().await;
    let key = bearer(LOCAL_KEY);
    let lan = Some("192.168.1.9");
    let hint = "this machine's key counts only from loopback";
    for path in ["/api/v1/session", "/api/v1/accounts/nope"] {
        let method = if path.ends_with("nope") {
            "DELETE"
        } else {
            "GET"
        };
        let (st, _, body) = call(&f, method, path, lan, &[("authorization", &key)], None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert!(body.contains(hint), "{path}: {body}");
        assert!(body.contains("SSH tunnel"), "{body}");
    }
    // Trading the key for a session from there says so too.
    let (_, _, body) = call(
        &f,
        "POST",
        "/api/v1/session",
        lan,
        &[],
        Some(&format!("{{\"k\":\"{LOCAL_KEY}\"}}")),
    )
    .await;
    assert!(body.contains(hint), "{body}");
    // No credential, or a wrong one, gets the usual answer.
    let (_, _, body) = call(&f, "GET", "/api/v1/session", lan, &[], None).await;
    assert!(!body.contains(hint), "{body}");
    assert!(body.contains("management key required"), "{body}");

    // The dashboard: a session cookie or `?k=` from the LAN shows why it is read-only.
    let cookie = format!(
        "pooltime_mgmt={}",
        pooltime::server::mgmt::session_token(LOCAL_KEY)
    );
    let (st, _, page) = call(&f, "GET", "/", lan, &[("cookie", &cookie)], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(page.contains("data-mode=\"read-only\""));
    assert!(page.contains("id=\"source-hint\">"), "shown");
    let (st, h, page) = call(&f, "GET", &format!("/?k={LOCAL_KEY}"), lan, &[], None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(h.get("set-cookie").is_none());
    assert!(page.contains("id=\"source-hint\">"), "shown");
    // From loopback, or with nothing, the hint stays hidden.
    let (_, _, page) = call(&f, "GET", "/", lan, &[], None).await;
    assert!(page.contains("id=\"source-hint\" hidden>"), "hidden");
    let (_, _, page) = call(
        &f,
        "GET",
        "/",
        Some("127.0.0.1"),
        &[("cookie", &cookie)],
        None,
    )
    .await;
    assert!(page.contains("data-mode=\"manage\""));
    assert!(page.contains("id=\"source-hint\" hidden>"));
}
