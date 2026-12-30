//! `/fleet/v1/inference/*`: a machine's Claude Code inference, relayed by its agent
//! ([`crate::fleet::agent::inference`]) over the fleet server's TLS, made on the pool's own router
//! in-process, or, for a standalone `pooltime server run`, sent to the pool on its own host over
//! loopback (or to a pool over https: never plain HTTP across the network; see
//! [`crate::fleet::server::local_pool`]). Only machine tokens pass, and client keys
//! ([`crate::client_keys`]): a program outside the fleet that presents a live one, as Claude Code
//! sends any API key, reaches the same paths, and the pool names the key in the journal. The pool sees the request as Claude Code sent it: the
//! key Claude Code presented (the machine's own pool key) goes back into `Authorization`, so the
//! pool's own key check names the machine in the journal exactly as for a direct call. Bodies
//! stream both ways; dropping the response (the agent's caller went away) drops the pool's
//! handler and with it the upstream request.

use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;

use super::{authorize, ApiError, Shared};
use crate::client_keys;
use crate::fleet::proto::{ACKS_HEADER, CLIENT_AUTH_HEADER, INFERENCE_PATH, VERSION_HEADER};
use crate::fleet::server::auth::Role;
use crate::server::auth::{client_key_refused, presented_client_key};

pub(super) fn routes() -> Router<Shared> {
    // The pool reads and limits the body itself (64 MiB, compressed bodies inflated): no
    // extractor here buffers it.
    Router::new().route(&format!("{INFERENCE_PATH}/{{*rest}}"), any(relay))
}

/// What a machine may relay to the pool: the inference paths (`/v1/*`, any method: the pool
/// answers an unknown one with its usual 404), its health and Claude Code's connectivity probe.
/// Never the dashboard, the management API or the MCP endpoint.
///
/// `path` (no leading `/`) is taken as it will be sent: each segment only unreserved URL
/// characters (letters, digits, `-`, `.`, `_`, `~`), so nothing is percent-encoded (an encoded
/// `.` or `/` a URL parser would decode and normalize later), and no `.` or `..` segment.
pub(crate) fn relay_allowed(method: &Method, path: &str) -> bool {
    let segs: Vec<&str> = path.split('/').collect();
    let plain = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
    };
    if !segs.iter().all(|s| plain(s)) {
        return false;
    }
    let read = method == Method::GET || method == Method::HEAD;
    match segs.as_slice() {
        ["v1", ..] => true,
        ["health"] | ["api", "hello"] => read,
        _ => false,
    }
}

/// `base` with `path`'s segments (checked by [`relay_allowed`]) and `query` added, refused
/// unless the URL's path came out as exactly `base`'s path then `path`: what a URL parser makes
/// of it is what was checked.
pub(crate) fn relay_url(
    base: &reqwest::Url,
    path: &str,
    query: Option<&str>,
) -> Option<reqwest::Url> {
    let mut url = base.clone();
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(path.split('/'));
    url.set_query(query);
    url.set_fragment(None);
    let expected = format!("{}/{path}", base.path().trim_end_matches('/'));
    (url.path() == expected).then_some(url)
}

async fn relay(
    State(state): State<Shared>,
    Path(rest): Path<String>,
    req: Request,
) -> Result<Response, ApiError> {
    // A machine's own token first: its Claude Code may present a client key of its own.
    let client_key = match authorize(&state, req.headers(), Role::Machine) {
        Ok(_) => None,
        Err(refused) => {
            let Some(key) = presented_client_key(req.headers()).map(str::to_owned) else {
                return Err(refused);
            };
            let home = state.settings.keys_home.as_deref();
            if home.and_then(|h| client_keys::owner(h, &key)).is_none() {
                return Ok(client_key_refused());
            }
            Some(key)
        }
    };
    let in_process = state.pool.get();
    if in_process.is_none() && state.settings.local_pool.is_none() {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "this fleet server relays to no pool (none in its process or on its host): point \
             Claude Code at the pool directly",
        ));
    }
    // Counted until the answer's body ends or is dropped: a server stopping (or a pool handing
    // off) waits for relayed streams as the pool waits for its own. Counted before the check
    // (both sequentially consistent): a drain that closes and then reads the count either sees
    // this request or this request sees it closed.
    let in_flight = state.settings.relays_in_flight.enter();
    if state.settings.relays_in_flight.closed() {
        // Nothing reached the pool: the machine's relay tries again.
        drop(in_flight);
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the pool is stopping; retry shortly",
        ));
    }
    // Both as routed (decoded once) and as sent: neither may hold an encoded or dot segment.
    let raw = req
        .uri()
        .path()
        .strip_prefix(INFERENCE_PATH)
        .and_then(|p| p.strip_prefix('/'))
        .unwrap_or_default();
    // The pool's health (its accounts, version) is for machines.
    let open = relay_allowed(req.method(), &rest) && !(client_key.is_some() && rest == "health");
    if raw != rest || !open {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("{} /{raw} is not relayed to the pool", req.method()),
        ));
    }
    let query_str = req.uri().query().map(str::to_owned);
    let (parts, body) = req.into_parts();
    let mut headers = parts.headers;
    // The fleet's own headers stay here. A client key goes on alone, for the pool to check again.
    headers.remove(header::AUTHORIZATION);
    let client_auth = headers.remove(CLIENT_AUTH_HEADER);
    match client_key {
        Some(key) => {
            let key = HeaderValue::from_str(&key)
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "bad key"))?;
            headers.insert("x-api-key", key);
        }
        None => {
            if let Some(client) = client_auth {
                headers.insert(header::AUTHORIZATION, client);
            }
        }
    }
    headers.remove(VERSION_HEADER);
    headers.remove(ACKS_HEADER);
    headers.remove(header::ORIGIN);
    headers.remove(header::HOST);
    let mut resp = match in_process {
        Some(pool) => {
            // A fresh request: this route's extensions (its path parameters) must not reach the
            // pool's, and nothing here sets the pool's fleet-client extension: its own key check
            // decides.
            let base = reqwest::Url::parse(&format!("http://{}/", pool.host)).map_err(|_| {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "bad pool address")
            })?;
            let url = relay_url(&base, &rest, query_str.as_deref()).ok_or_else(not_relayed)?;
            let target = match url.query() {
                Some(q) => format!("{}?{q}", url.path()),
                None => url.path().to_owned(),
            };
            let mut out = Request::builder()
                .method(parts.method)
                .uri(target)
                .body(body)
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "bad path"))?;
            let host = HeaderValue::from_str(&pool.host).map_err(|_| {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "bad pool address")
            })?;
            headers.insert(header::HOST, host);
            *out.headers_mut() = headers;
            use tower::ServiceExt;
            pool.router.clone().oneshot(out).await.into_response()
        }
        None => {
            let Some(local) = &state.settings.local_pool else {
                unreachable!("checked above")
            };
            forward(
                local,
                parts.method,
                &rest,
                query_str.as_deref(),
                headers,
                body,
            )
            .await?
        }
    };
    // A reverse proxy in front of the fleet server must not hold an SSE stream back.
    resp.headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(resp.map(|b| in_flight.hold(b)))
}

fn not_relayed() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "this path is not relayed to the pool",
    )
}

/// Headers of one hop only, never forwarded either way.
fn hop_by_hop(name: &header::HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// The request to a standalone server's pool over HTTP (its own host) or https: the body
/// streams up, the answer streams back. Dropping the answer closes the connection, which the
/// pool takes as the caller going away. A 502 while no pool was found, or it can't be reached.
async fn forward(
    pool: &super::super::local_pool::LocalPool,
    method: Method,
    path: &str,
    query: Option<&str>,
    headers: axum::http::HeaderMap,
    body: axum::body::Body,
) -> Result<Response, ApiError> {
    let Some(base) = pool.url() else {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "no pool found on the fleet server's host yet",
        ));
    };
    let base = reqwest::Url::parse(&format!("{base}/"))
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "bad pool address"))?;
    let url = relay_url(&base, path, query).ok_or_else(not_relayed)?;
    let mut out = axum::http::HeaderMap::with_capacity(headers.len());
    for (k, v) in &headers {
        if !hop_by_hop(k) && k != header::CONTENT_LENGTH {
            out.append(k.clone(), v.clone());
        }
    }
    let sent = pool
        .http()
        .request(method, url)
        .headers(out)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await
        .map_err(|e| {
            let why = if e.is_connect() {
                "could not connect to the pool"
            } else {
                "the pool connection failed"
            };
            tracing::warn!(pool = %base, "inference relay: {why}");
            ApiError::new(StatusCode::BAD_GATEWAY, why)
        })?;
    let mut resp = Response::builder().status(sent.status().as_u16());
    for (k, v) in sent.headers() {
        if !hop_by_hop(k) && k != header::CONTENT_LENGTH {
            resp = resp.header(k, v);
        }
    }
    resp.body(axum::body::Body::from_stream(sent.bytes_stream()))
        .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "the pool's answer was malformed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use axum::body::Body;
    use axum::routing::{get, post};

    use crate::fleet::proto::PROTOCOL_VERSION;
    use crate::fleet::server::auth::FleetAuth;
    use crate::fleet::server::{FleetState, Pool, Settings};

    #[test]
    fn only_inference_health_and_the_probe_are_relayed() {
        for (m, p) in [
            (Method::POST, "v1/messages"),
            (Method::POST, "v1/messages/count_tokens"),
            (Method::GET, "v1/models"),
            (Method::POST, "v1/anything"),
            (Method::GET, "health"),
            (Method::HEAD, "api/hello"),
            (Method::GET, "api/hello"),
        ] {
            assert!(relay_allowed(&m, p), "{m} {p}");
        }
        for (m, p) in [
            (Method::GET, "api/v1/status"),
            (Method::POST, "api/v1/accounts/a/login"),
            (Method::POST, "mcp"),
            (Method::GET, ""),
            (Method::GET, "assets/app.js"),
            (Method::POST, "health"),
            (Method::POST, "v1/../api/v1/status"),
            (Method::POST, "v1//messages"),
            (Method::POST, "v1/./messages"),
            (Method::GET, "v1x"),
            // Encoded, so a URL parser would decode and fold them later.
            (Method::GET, "v1/%2e%2e/api/v1/status"),
            (Method::GET, "v1/.%2e/api/v1/status"),
            (Method::GET, "v1/%2E./api/v1/status"),
            (Method::GET, "v1/%252e%252e/api/v1/status"),
            (Method::GET, "v1/messages%2f..%2fapi"),
            (Method::GET, "v1/mess%61ges"),
            (Method::GET, "v1/a\\b"),
            (Method::GET, "v1/a?b"),
            (Method::GET, "v1/a#b"),
            (Method::GET, "v1/a;b"),
        ] {
            assert!(!relay_allowed(&m, p), "{m} {p}");
        }
    }

    #[test]
    fn the_url_sent_is_the_path_checked() {
        let base =
            reqwest::Url::parse("https://fleet.example.test:3470/fleet/v1/inference").unwrap();
        let u = relay_url(&base, "v1/messages", Some("beta=true")).unwrap();
        assert_eq!(
            u.as_str(),
            "https://fleet.example.test:3470/fleet/v1/inference/v1/messages?beta=true"
        );
        let root = reqwest::Url::parse("http://127.0.0.1:3460/").unwrap();
        assert_eq!(
            relay_url(&root, "health", None).unwrap().as_str(),
            "http://127.0.0.1:3460/health"
        );
        // Whatever a parser would fold or encode is refused, not sent somewhere else.
        for p in ["v1/../api", "v1/%2e%2e/api", "v1/a%2fb", "v1/a b"] {
            if let Some(u) = relay_url(&root, p, None) {
                assert_eq!(u.path(), format!("/{p}"), "{p}");
            }
        }
        assert!(relay_url(&root, "v1/../api", None).is_none());
    }

    /// Dot segments, encoded once or twice, never reach anything but the pool's inference:
    /// not its loopback-only API (in the pool's process, or on its host).
    #[tokio::test]
    async fn encoded_dot_segments_reach_nothing_but_inference() {
        use crate::fleet::server::local_pool::LocalPool;
        let hits = Arc::new(Mutex::new(0usize));
        let app = |hits: Arc<Mutex<usize>>| {
            fake_pool(Arc::new(Mutex::new(Vec::new()))).route(
                "/api/v1/status",
                get(move || async move {
                    *hits.lock().unwrap() += 1;
                    "status"
                }),
            )
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn({
            let app = app(hits.clone());
            async move { axum::serve(listener, app).await }
        });
        let (_d1, in_pool) = state_with_pool(Some(app(hits.clone())));
        let dir = tempfile::tempdir().unwrap();
        let standalone = FleetState::new(
            FleetAuth::open(&dir.path().join("fleet.db")).unwrap(),
            Settings {
                local_pool: Some(Arc::new(LocalPool::new(&format!("http://{addr}")).unwrap())),
                ..Settings::default()
            },
        );
        for state in [&in_pool, &standalone] {
            let machine = token(state, Role::Machine, "mini");
            for path in [
                "/v1/%2e%2e/api/v1/status",
                "/v1/.%2e/api/v1/status",
                "/v1/%2E./api/v1/status",
                "/v1/%252e%252e/api/v1/status",
                "/v1/%252E%252E/api/v1/status",
                "/v1/messages%2f..%2f..%2fapi%2fv1%2fstatus",
                "/v1/messages%252f..%252f..%252fapi%252fv1%252fstatus",
            ] {
                let r = call(state, Method::GET, path, Some(&machine)).await;
                assert_eq!(r.status(), StatusCode::FORBIDDEN, "{path}");
            }
            // The same pool answers what is relayed.
            let r = call(state, Method::GET, "/health", Some(&machine)).await;
            assert_eq!(r.status(), StatusCode::OK);
        }
        assert_eq!(*hits.lock().unwrap(), 0);
        task.abort();
    }

    /// A stand-in pool: `/v1/messages` echoes what reached it (headers, path, query, body).
    fn fake_pool(seen: Arc<Mutex<Vec<(String, axum::http::HeaderMap, String)>>>) -> Router {
        Router::new()
            .route(
                "/v1/messages",
                post(move |req: Request| {
                    let seen = seen.clone();
                    async move {
                        let uri = req.uri().to_string();
                        let (parts, body) = req.into_parts();
                        let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
                        seen.lock().unwrap().push((
                            uri,
                            parts.headers,
                            String::from_utf8_lossy(&body).into_owned(),
                        ));
                        (
                            StatusCode::CREATED,
                            [("x-pooltime-request-id", "r1"), ("anthropic-x", "y")],
                            "pool said hi",
                        )
                    }
                }),
            )
            .route(
                "/health",
                get(|| async {
                    axum::Json(serde_json::json!({"service": "pooltime", "status": "ok"}))
                }),
            )
    }

    fn state_with_pool(pool: Option<Router>) -> (tempfile::TempDir, Arc<FleetState>) {
        let dir = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let state = FleetState::new(auth, Settings::default());
        if let Some(router) = pool {
            let _ = state.pool.set(Pool {
                router,
                mgmt_key: "mgmt".into(),
                host: "127.0.0.1:3460".into(),
                mcp_key: None,
                mcp_full: false,
            });
        }
        (dir, state)
    }

    fn token(state: &FleetState, role: Role, name: &str) -> String {
        let code = state
            .auth
            .create_join_code(
                role,
                name,
                crate::fleet::server::auth::JOIN_TTL,
                "https://127.0.0.1:3470",
                crate::fleet::server::auth::CodeTrust::Pinned(&"0".repeat(64)),
            )
            .unwrap();
        let secret = crate::fleet::server::auth::JoinCode::decode(&code)
            .unwrap()
            .code;
        state.auth.redeem(&secret).unwrap().0
    }

    async fn call(
        state: &Arc<FleetState>,
        method: Method,
        path: &str,
        token: Option<&str>,
    ) -> Response {
        use tower::ServiceExt;
        let mut b = Request::builder()
            .method(method)
            .uri(format!("{INFERENCE_PATH}{path}"))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .header(CLIENT_AUTH_HEADER, "Bearer ptk_machine_key")
            .header("x-api-key", "also-passed")
            .header("anthropic-version", "2023-06-01")
            .header(header::ORIGIN, "https://evil.example")
            .header(header::HOST, "fleet.example.test:3470");
        if let Some(t) = token {
            b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        crate::fleet::server::router(state.clone())
            .oneshot(b.body(Body::from("{\"model\":\"m\"}")).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_machine_reaches_the_pool_with_its_own_key_and_nothing_of_the_fleets() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (_d, state) = state_with_pool(Some(fake_pool(seen.clone())));
        let machine = token(&state, Role::Machine, "mini");
        let resp = call(
            &state,
            Method::POST,
            "/v1/messages?beta=true",
            Some(&machine),
        )
        .await;
        // Status and the pool's headers come back as the pool answered.
        assert_eq!(resp.status(), StatusCode::CREATED);
        assert_eq!(resp.headers()["x-pooltime-request-id"], "r1");
        assert_eq!(resp.headers()["anthropic-x"], "y");
        assert_eq!(resp.headers()["x-accel-buffering"], "no");
        let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(&body[..], b"pool said hi");
        let seen = seen.lock().unwrap();
        let (uri, h, body) = &seen[0];
        assert_eq!(uri, "/v1/messages?beta=true");
        assert_eq!(body, "{\"model\":\"m\"}");
        // Claude Code's key is back in Authorization; the fleet token, the protocol header and
        // the relocation header are gone; Host is the pool's own; no Origin.
        assert_eq!(h[header::AUTHORIZATION], "Bearer ptk_machine_key");
        assert_eq!(h["x-api-key"], "also-passed");
        assert_eq!(h["anthropic-version"], "2023-06-01");
        assert_eq!(h[header::HOST], "127.0.0.1:3460");
        assert!(h.get(CLIENT_AUTH_HEADER).is_none());
        assert!(h.get(VERSION_HEADER).is_none());
        assert!(h.get(header::ORIGIN).is_none());
        assert!(!format!("{h:?}").contains(&machine));
    }

    #[tokio::test]
    async fn only_machine_tokens_relay_and_only_to_a_pool() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (_d, state) = state_with_pool(Some(fake_pool(seen.clone())));
        let view = token(&state, Role::View, "laptop");
        let admin = token(&state, Role::Admin, "phone");
        assert_eq!(
            call(&state, Method::POST, "/v1/messages", None)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&state, Method::POST, "/v1/messages", Some("ptf_nope"))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        for t in [&view, &admin] {
            assert_eq!(
                call(&state, Method::POST, "/v1/messages", Some(t))
                    .await
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
        // A machine, but a path that is not inference.
        let machine = token(&state, Role::Machine, "mini");
        let r = call(&state, Method::GET, "/api/v1/status", Some(&machine)).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        // Health passes.
        let r = call(&state, Method::GET, "/health", Some(&machine)).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(seen.lock().unwrap().len(), 0);

        // A server in no pool says so (and tells its machines no relay in report answers).
        let (_d2, bare) = state_with_pool(None);
        let machine = token(&bare, Role::Machine, "mini");
        let r = call(&bare, Method::POST, "/v1/messages", Some(&machine)).await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }

    /// Once the pool this server runs in is stopping, new relayed requests are refused with a
    /// 503 (the machine's relay tries again) and never reach it: the drain waits only for what
    /// is in flight.
    #[tokio::test]
    async fn a_stopping_pool_takes_no_new_relayed_requests() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (_d, state) = state_with_pool(Some(fake_pool(seen.clone())));
        let machine = token(&state, Role::Machine, "mini");
        let running = call(&state, Method::POST, "/v1/messages", Some(&machine)).await;
        assert_eq!(running.status(), StatusCode::CREATED);
        assert_eq!(state.settings.relays_in_flight.count(), 1);
        state.settings.relays_in_flight.close();
        let r = call(&state, Method::POST, "/v1/messages", Some(&machine)).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(r.headers().get("x-pooltime-request-id").is_none());
        // The refused one was counted only while it was checked.
        assert_eq!(state.settings.relays_in_flight.count(), 1);
        assert_eq!(seen.lock().unwrap().len(), 1);
        // The one in flight still finishes.
        let body = axum::body::to_bytes(running.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(&body[..], b"pool said hi");
        assert_eq!(state.settings.relays_in_flight.count(), 0);
    }

    /// Inference doesn't depend on the fleet protocol version: a server and its machines a
    /// protocol apart (a rolling update) keep relaying.
    #[tokio::test]
    async fn inference_is_outside_the_protocol_version_check() {
        use tower::ServiceExt;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (_d, state) = state_with_pool(Some(fake_pool(seen.clone())));
        let machine = token(&state, Role::Machine, "mini");
        for version in [None, Some("0"), Some("99")] {
            let mut b = Request::builder()
                .method(Method::POST)
                .uri(format!("{INFERENCE_PATH}/v1/messages"))
                .header(header::AUTHORIZATION, format!("Bearer {machine}"))
                .header(CLIENT_AUTH_HEADER, "Bearer ptk_machine_key");
            if let Some(v) = version {
                b = b.header(VERSION_HEADER, v);
            }
            let r = crate::fleet::server::router(state.clone())
                .oneshot(b.body(Body::from("{}")).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::CREATED, "{version:?}");
        }
        // Other routes still check it.
        let r = crate::fleet::server::router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/fleet/v1/whoami")
                    .header(header::AUTHORIZATION, format!("Bearer {machine}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UPGRADE_REQUIRED);
    }

    /// A standalone server (`pooltime server run`) next to a pool on its own host: inference goes
    /// to the pool over loopback, the same way, and machines are told the server relays once
    /// the pool has answered `/health`.
    #[tokio::test]
    async fn a_standalone_server_forwards_to_the_pool_on_its_host() {
        use crate::fleet::server::local_pool::LocalPool;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = fake_pool(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await });
        let dir = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let local = Arc::new(LocalPool::new(&format!("http://{addr}")).unwrap());
        let state = FleetState::new(
            auth,
            Settings {
                local_pool: Some(local.clone()),
                relay_hosts: vec![
                    "fleet.example.lan".into(),
                    "192.0.2.5".into(),
                    "127.0.0.1".into(),
                ],
                relay_url_hint: Some("http://pool.example.lan:3460".into()),
                ..Settings::default()
            },
        );
        // Not checked yet: no relay announced (but a call is still tried).
        assert_eq!(state.inference_relay(), (false, Vec::new()));
        assert!(local.check().await);
        let port = addr.port();
        assert_eq!(
            state.inference_relay(),
            (
                true,
                vec![
                    format!("http://fleet.example.lan:{port}"),
                    format!("http://192.0.2.5:{port}"),
                    "http://pool.example.lan:3460".to_string(),
                ]
            )
        );
        let machine = token(&state, Role::Machine, "mini");
        let resp = call(
            &state,
            Method::POST,
            "/v1/messages?beta=true",
            Some(&machine),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        assert_eq!(resp.headers()["x-pooltime-request-id"], "r1");
        assert_eq!(resp.headers()["anthropic-x"], "y");
        // In flight until its answer is read (a stopping server waits for it).
        assert_eq!(state.settings.relays_in_flight.count(), 1);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(&body[..], b"pool said hi");
        assert_eq!(state.settings.relays_in_flight.count(), 0);
        {
            let seen = seen.lock().unwrap();
            let (uri, h, body) = &seen[0];
            assert_eq!(uri, "/v1/messages?beta=true");
            assert_eq!(body, "{\"model\":\"m\"}");
            assert_eq!(h[header::AUTHORIZATION], "Bearer ptk_machine_key");
            assert_eq!(h["x-api-key"], "also-passed");
            assert_eq!(h[header::HOST], addr.to_string().as_str());
            assert!(h.get(CLIENT_AUTH_HEADER).is_none());
            assert!(h.get(VERSION_HEADER).is_none());
            assert!(h.get(header::ORIGIN).is_none());
            assert!(!format!("{h:?}").contains(&machine));
        }
        // Views and admins are refused here too.
        let view = token(&state, Role::View, "laptop");
        let r = call(&state, Method::POST, "/v1/messages", Some(&view)).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        // The pool gone: a 502 the relay turns into Claude Code's retryable error.
        task.abort();
        let closed_url = format!("http://127.0.0.1:{}", crate::test_ports::reserve());
        let (_d2, gone) = {
            let dir = tempfile::tempdir().unwrap();
            let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
            let s = FleetState::new(
                auth,
                Settings {
                    local_pool: Some(Arc::new(LocalPool::new(&closed_url).unwrap())),
                    ..Settings::default()
                },
            );
            (dir, s)
        };
        let machine = token(&gone, Role::Machine, "mini");
        let r = call(&gone, Method::POST, "/v1/messages", Some(&machine)).await;
        assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
        assert!(r.headers().get("x-pooltime-request-id").is_none());
        assert_eq!(gone.inference_relay(), (false, Vec::new()));
    }
}
