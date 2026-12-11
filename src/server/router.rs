//! Route table and middleware.
//!
//! [`routes`] is the bare route table (state applied, no layers); [`finish`] adds the layers
//! every route shares; [`router`] is both. Splitting them lets tests mount extra routes before
//! the layers go on, so those routes get the same pending-request accounting as real ones.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Request, State};
use axum::http::{Method, Uri};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use futures_util::StreamExt;
use http::header::{ALLOW, CONTENT_LENGTH};
use http::{HeaderMap, HeaderValue};
use http_body::Frame;
use serde_json::Value;

use super::inference::{self, RequestId, REQUEST_ID_HEADER};
use super::{auth, count_tokens, dashboard, health, mgmt, models_route, AppState, PendingGuard};
use crate::logging::{debug_headers, new_request_id, redact_uri};
use crate::providers::anthropic::anthropic_error;
use crate::store::journal::Journal;
use axum::Extension;
use time::OffsetDateTime;

/// Largest accepted request body (Claude Code sends whole conversations).
pub const BODY_LIMIT: usize = 64 * 1024 * 1024;

/// The standard router: routes plus layers.
pub fn router(state: Arc<AppState>) -> Router {
    finish(routes(state.clone()), state)
}

/// All routes, with `state` applied but no middleware.
pub fn routes(state: Arc<AppState>) -> Router {
    // Auth is a route layer on the handler only, so a wrong method answers 405 before any
    // credential check (bro parity) and the key is never consulted for health.
    let messages = post(inference::messages)
        .route_layer(from_fn_with_state(state.clone(), auth::require_proxy_key))
        .fallback(|| async { method_not_allowed("POST") });
    let count_tokens = post(count_tokens::count_tokens)
        .route_layer(from_fn_with_state(state.clone(), auth::require_proxy_key))
        .fallback(|| async { method_not_allowed("POST") });
    Router::new()
        .route(
            "/health",
            get(health::health).fallback(|| async { method_not_allowed("GET") }),
        )
        // Claude Code's connectivity probe (`HEAD /api/hello`): answer it without the
        // unknown-endpoint log line and journal row. `get` also serves HEAD.
        .route(
            "/api/hello",
            get(|| async {}).fallback(|| async { method_not_allowed("GET") }),
        )
        .route("/v1/messages", messages)
        .route("/v1/messages/count_tokens", count_tokens)
        .route(
            "/v1/models",
            get(models_route::models).fallback(|| async { method_not_allowed("GET") }),
        )
        .merge(mgmt::routes(state.clone()))
        .merge(crate::mcp::routes(state.clone()))
        .merge(dashboard::routes())
        .fallback(not_found)
        .with_state(state)
}

/// Layers shared by every route (and the 404 fallback). Outermost first: pending-request
/// accounting, the request id, then the Host/Origin guard.
pub fn finish(app: Router, state: Arc<AppState>) -> Router {
    app.layer(from_fn_with_state(state.clone(), auth::host_origin_guard))
        .layer(from_fn_with_state(state.clone(), assign_request_id))
        .layer(from_fn_with_state(state, track_pending))
}

/// Give every request an id (request extension [`RequestId`]) and return it as the
/// `x-pooltime-request-id` header on every response, errors and 404s included.
///
/// In debug mode (`/api/v1/debug`) the inbound request and response *headers* are logged at
/// `info` with the request id, redacted ([`redact_headers`](crate::logging::redact_headers));
/// the query string is redacted too. Never bodies.
async fn assign_request_id(
    State(app): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let id = new_request_id();
    req.extensions_mut().insert(RequestId(id.clone()));
    let debug = app.debug.active();
    if debug {
        let uri = req.uri().path_and_query().map_or_else(
            || req.uri().path().to_string(),
            |pq| pq.as_str().to_string(),
        );
        tracing::info!(
            request_id = %id,
            direction = "inbound_request",
            method = %req.method(),
            uri = %redact_uri(&uri),
            headers = %debug_headers(req.headers()),
            "debug headers"
        );
    }
    let mut resp = next.run(req).await;
    if debug {
        tracing::info!(
            request_id = %id,
            direction = "inbound_response",
            status = resp.status().as_u16(),
            headers = %debug_headers(resp.headers()),
            "debug headers"
        );
    }
    if let Ok(v) = HeaderValue::from_str(&id) {
        resp.headers_mut().insert(REQUEST_ID_HEADER, v);
    }
    resp
}

// ---- handlers ----

/// Unknown endpoint: Anthropic-shaped 404. Logs method and path only, never the query string
/// (it can carry `code=`/`state=`/keys).
/// Journaled as an `error` with reason `unknown_path` and the path (so new Claude Code endpoints
/// show up).
async fn not_found(
    State(app): State<Arc<AppState>>,
    method: Method,
    uri: Uri,
    id: Option<Extension<RequestId>>,
) -> Response {
    tracing::info!(method = %method, path = uri.path(), "unknown endpoint");
    let id = id.map_or_else(new_request_id, |Extension(r)| r.0);
    let journal = Journal::start(app.store.clone(), &id, OffsetDateTime::now_utc());
    journal.set_path(uri.path());
    journal.respond(404, "error", Some("unknown_path".into()));
    anthropic_error(
        404,
        "not_found_error",
        &format!("pooltime: unknown endpoint {method} {}", uri.path()),
    )
}

pub(crate) fn method_not_allowed(allow: &'static str) -> Response {
    let mut r = anthropic_error(405, "invalid_request_error", "pooltime: method not allowed");
    r.headers_mut()
        .insert(ALLOW, HeaderValue::from_static(allow));
    r
}

/// Read and parse a JSON request body: 413 past [`BODY_LIMIT`] (a declared oversize length is
/// refused without reading, and the limit also bounds a gzip/zstd body once inflated), 415 on
/// another `Content-Encoding`, 400 `invalid_request_error` on malformed JSON. Returns the decoded
/// bytes (forwarded upstream, compressed again per provider) and the parsed value.
///
/// hyper has no ingress idle timer here, so an accepted inference request is never cut off while
/// it waits on an upstream; this is the point where bro disabled its timer.
// The error is the response to send as-is; boxing it would only add noise for callers.
#[allow(clippy::result_large_err)]
pub async fn read_json(headers: &HeaderMap, body: Body) -> Result<(Bytes, Value), Response> {
    read_json_limited(headers, body, BODY_LIMIT).await
}

/// Marks the error response of a request body that broke off mid-read (normally the client
/// going away), so the inference handler journals it as `client_cancelled`.
#[derive(Debug, Clone, Copy)]
pub struct BodyReadAborted;

/// [`read_json`] with an explicit byte limit (tests lower it). The limit is enforced here, while
/// accumulating frames, so overflow is a plain comparison rather than an error to be recognised.
#[allow(clippy::result_large_err)]
pub async fn read_json_limited(
    headers: &HeaderMap,
    body: Body,
    limit: usize,
) -> Result<(Bytes, Value), Response> {
    let too_large = || {
        anthropic_error(
            413,
            "request_too_large",
            "pooltime: request body exceeds the size limit",
        )
    };
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > limit as u64) {
        return Err(too_large());
    }
    let mut buf = Vec::new();
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        // An error here is the client going away (or a malformed chunked body) mid-request.
        let chunk = chunk.map_err(|_| {
            let mut r = anthropic_error(
                400,
                "invalid_request_error",
                "pooltime: could not read request body",
            );
            r.extensions_mut().insert(BodyReadAborted);
            r
        })?;
        if buf.len() + chunk.len() > limit {
            return Err(too_large());
        }
        buf.extend_from_slice(&chunk);
    }
    let bytes = crate::compress::decode_inbound_off_thread(headers, Bytes::from(buf), limit)
        .await
        .map_err(|e| {
            use crate::compress::DecodeError;
            match e {
                DecodeError::TooLarge => too_large(),
                DecodeError::Unsupported => anthropic_error(
                    415,
                    "invalid_request_error",
                    "pooltime: unsupported Content-Encoding (send identity, gzip or zstd)",
                ),
                DecodeError::Corrupt => anthropic_error(
                    400,
                    "invalid_request_error",
                    "pooltime: request body does not match its Content-Encoding",
                ),
            }
        })?;
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) => Ok((bytes, v)),
        Err(_) => Err(anthropic_error(
            400,
            "invalid_request_error",
            "Invalid JSON body",
        )),
    }
}

// ---- pending-request accounting ----

/// Count every request except `/health` as in flight until its response body is finished or
/// dropped. The guard rides on the response body, so a long SSE stream keeps counting after the
/// handler returned; dropping the handler future (client gone) drops the guard too.
async fn track_pending(State(app): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    if req.uri().path() == "/health" {
        return next.run(req).await;
    }
    let guard = PendingGuard::new(app);
    let resp = next.run(req).await;
    let (parts, body) = resp.into_parts();
    Response::from_parts(
        parts,
        Body::new(Guarded {
            inner: body,
            _guard: guard,
        }),
    )
}

/// A response body that owns a [`PendingGuard`]; framing, size hints and trailers pass through.
struct Guarded {
    inner: Body,
    _guard: PendingGuard,
}

impl HttpBody for Guarded {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    /// A body with no known length (as a chunked request arrives), one frame per chunk.
    fn chunked(chunks: &[&'static str]) -> Body {
        let items: Vec<Result<Bytes, Infallible>> = chunks
            .iter()
            .map(|c| Ok(Bytes::from_static(c.as_bytes())))
            .collect();
        Body::from_stream(futures_util::stream::iter(items))
    }

    async fn status_of(r: Result<(Bytes, Value), Response>) -> u16 {
        match r {
            Ok(_) => 200,
            Err(resp) => resp.status().as_u16(),
        }
    }

    #[tokio::test]
    async fn chunked_body_over_limit_is_413_without_content_length() {
        let h = HeaderMap::new();
        // 14 bytes of valid JSON in three chunks against a limit of 10.
        let over = chunked(&[r#"{"a":"#, r#""bbbb""#, "}"]);
        assert_eq!(status_of(read_json_limited(&h, over, 10).await).await, 413);
        // Exactly at the limit is accepted (and the raw bytes come back unchanged).
        let (bytes, v) = read_json_limited(&h, chunked(&[r#"{"a":"#, "1}"]), 7)
            .await
            .unwrap();
        assert_eq!(&bytes[..], br#"{"a":1}"#);
        assert_eq!(v["a"], 1);
        // One byte over, split so no single chunk exceeds the limit.
        let r = read_json_limited(&h, chunked(&[r#"{"a":"#, "12}"]), 7).await;
        assert_eq!(status_of(r).await, 413);
    }

    #[tokio::test]
    async fn declared_length_over_limit_is_413_before_reading() {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_LENGTH, HeaderValue::from_static("11"));
        // The body would block forever if it were read.
        let never = Body::from_stream(futures_util::stream::pending::<Result<Bytes, Infallible>>());
        assert_eq!(status_of(read_json_limited(&h, never, 10).await).await, 413);
    }

    #[tokio::test]
    async fn malformed_json_and_broken_body_are_400() {
        let h = HeaderMap::new();
        assert_eq!(
            status_of(read_json_limited(&h, chunked(&["{nope"]), 100).await).await,
            400
        );
        let broken = Body::from_stream(futures_util::stream::iter(vec![
            Ok(Bytes::from_static(b"{")),
            Err(std::io::Error::other("client went away")),
        ]));
        assert_eq!(
            status_of(read_json_limited(&h, broken, 100).await).await,
            400
        );
    }
}
