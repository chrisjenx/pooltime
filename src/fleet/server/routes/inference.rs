//! `/fleet/v1/inference/*`: a machine's Claude Code inference, relayed by its agent
//! ([`crate::fleet::agent::inference`]) over the fleet server's TLS, made on the pool's own router
//! in-process. Only machine tokens pass. The pool sees the request as Claude Code sent it: the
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
use crate::fleet::proto::{ACKS_HEADER, CLIENT_AUTH_HEADER, INFERENCE_PATH, VERSION_HEADER};
use crate::fleet::server::auth::Role;

pub(super) fn routes() -> Router<Shared> {
    // The pool reads and limits the body itself (64 MiB, compressed bodies inflated): no
    // extractor here buffers it.
    Router::new().route(&format!("{INFERENCE_PATH}/{{*rest}}"), any(relay))
}

/// What a machine may relay to the pool: the inference paths (`/v1/*`, any method: the pool
/// answers an unknown one with its usual 404), its health and Claude Code's connectivity probe.
/// Never the dashboard, the management API or the MCP endpoint.
pub(crate) fn relay_allowed(method: &Method, path: &str) -> bool {
    let segs: Vec<&str> = path.split('/').collect();
    if segs
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == ".." || s.contains('\\'))
    {
        return false;
    }
    let read = method == Method::GET || method == Method::HEAD;
    match segs.as_slice() {
        ["v1", ..] => true,
        ["health"] | ["api", "hello"] => read,
        _ => false,
    }
}

async fn relay(
    State(state): State<Shared>,
    Path(rest): Path<String>,
    req: Request,
) -> Result<Response, ApiError> {
    authorize(&state, req.headers(), Role::Machine)?;
    let Some(pool) = state.pool.get() else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "this fleet server does not run inside a pool (`pooltime serve` with [fleet]): \
             point Claude Code at the pool directly",
        ));
    };
    if !relay_allowed(req.method(), &rest) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("{} /{rest} is not relayed to the pool", req.method()),
        ));
    }
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    // A fresh request: this route's extensions (its path parameters) must not reach the pool's,
    // and nothing here sets the pool's fleet-client extension: its own key check decides.
    let (parts, body) = req.into_parts();
    let mut out = Request::builder()
        .method(parts.method)
        .uri(format!("/{rest}{query}"))
        .body(body)
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "bad path"))?;
    *out.headers_mut() = parts.headers;
    let headers = out.headers_mut();
    // The fleet's own headers stay here.
    headers.remove(header::AUTHORIZATION);
    headers.remove(VERSION_HEADER);
    headers.remove(ACKS_HEADER);
    headers.remove(header::ORIGIN);
    if let Some(client) = headers.remove(CLIENT_AUTH_HEADER) {
        headers.insert(header::AUTHORIZATION, client);
    }
    let host = HeaderValue::from_str(&pool.host)
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "bad pool address"))?;
    headers.insert(header::HOST, host);
    use tower::ServiceExt;
    let mut resp = pool.router.clone().oneshot(out).await.into_response();
    // A reverse proxy in front of the fleet server must not hold an SSE stream back.
    resp.headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(resp)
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
        ] {
            assert!(!relay_allowed(&m, p), "{m} {p}");
        }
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
            .route("/health", get(|| async { "healthy" }))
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
}
