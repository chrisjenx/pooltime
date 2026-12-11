//! The Slack Web API over reqwest: JSON or form POSTs with a bearer token, `ok:false` errors,
//! `429` with `Retry-After`, and the two-step external file upload. Tokens never appear in
//! errors or logs.

use std::time::Duration;

use serde_json::{json, Value};

/// How often a rate-limited call is retried.
const RATE_LIMIT_RETRIES: u32 = 3;
/// The longest `Retry-After` we honour.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// Slack answered `ok: false` with this error code (`channel_not_found`, `missing_scope`, …).
    Slack(String),
    /// No usable answer: network, TLS, timeout, not JSON.
    Transport(String),
    /// Still rate limited after the retries.
    RateLimited,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    pub method: String,
    pub kind: ErrorKind,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            ErrorKind::Slack(e) => write!(f, "{}: {e}", self.method),
            ErrorKind::Transport(e) => write!(f, "{}: Slack unreachable ({e})", self.method),
            ErrorKind::RateLimited => write!(f, "{}: rate limited", self.method),
        }
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    /// Slack's error code.
    pub fn code(&self) -> Option<&str> {
        match &self.kind {
            ErrorKind::Slack(e) => Some(e),
            _ => None,
        }
    }

    pub fn is_transport(&self) -> bool {
        matches!(self.kind, ErrorKind::Transport(_))
    }

    /// The thing to delete is already gone: nothing to retry.
    pub fn already_gone(&self) -> bool {
        matches!(
            self.code(),
            Some("message_not_found" | "file_not_found" | "file_deleted" | "channel_not_found")
        )
    }
}

/// A Web API client for one base URL (`https://slack.com/api`, or a fake in tests).
#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    base: String,
}

/// `application/x-www-form-urlencoded` encoding of one value.
pub fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn form(params: &[(&str, &str)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

enum Body {
    Json(Vec<u8>),
    Form(String),
}

impl Api {
    pub fn new(base: &str) -> anyhow::Result<Api> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Api {
            http,
            base: base.trim_end_matches('/').to_string(),
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// POST `method` with a JSON body.
    pub async fn call(&self, method: &str, token: &str, body: &Value) -> Result<Value, ApiError> {
        let bytes = serde_json::to_vec(body).unwrap_or_default();
        self.send(method, token, Body::Json(bytes)).await
    }

    /// POST `method` form-encoded (methods that read their arguments from a form, like
    /// `dnd.info`, `users.lookupByEmail`, `files.getUploadURLExternal`).
    pub async fn call_form(
        &self,
        method: &str,
        token: &str,
        params: &[(&str, &str)],
    ) -> Result<Value, ApiError> {
        self.send(method, token, Body::Form(form(params))).await
    }

    async fn send(&self, method: &str, token: &str, body: Body) -> Result<Value, ApiError> {
        let err = |kind| ApiError {
            method: method.to_string(),
            kind,
        };
        let url = format!("{}/{method}", self.base);
        let mut attempt = 0;
        loop {
            let req = self.http.post(&url).bearer_auth(token);
            let req = match &body {
                Body::Json(b) => req
                    .header("content-type", "application/json; charset=utf-8")
                    .body(b.clone()),
                Body::Form(f) => req
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(f.clone()),
            };
            let res = req
                .send()
                .await
                .map_err(|e| err(ErrorKind::Transport(transport_reason(&e))))?;
            if res.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                attempt += 1;
                if attempt > RATE_LIMIT_RETRIES {
                    return Err(err(ErrorKind::RateLimited));
                }
                let wait = res
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(Duration::from_secs)
                    .unwrap_or(Duration::from_secs(1))
                    .min(MAX_RETRY_AFTER);
                tokio::time::sleep(wait).await;
                continue;
            }
            let status = res.status();
            let bytes = res
                .bytes()
                .await
                .map_err(|e| err(ErrorKind::Transport(transport_reason(&e))))?;
            let v: Value = serde_json::from_slice(&bytes)
                .map_err(|_| err(ErrorKind::Transport(format!("HTTP {status}, not JSON"))))?;
            if v.get("ok").and_then(Value::as_bool) == Some(true) {
                return Ok(v);
            }
            let code = v
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown_error");
            return Err(err(ErrorKind::Slack(code.to_string())));
        }
    }

    /// Upload `bytes` as `filename` into the thread `thread_ts` of `channel`; returns the file id.
    pub async fn upload(
        &self,
        token: &str,
        channel: &str,
        thread_ts: &str,
        filename: &str,
        bytes: Vec<u8>,
    ) -> Result<String, ApiError> {
        let len = bytes.len().to_string();
        let res = self
            .call_form(
                "files.getUploadURLExternal",
                token,
                &[("filename", filename), ("length", &len)],
            )
            .await?;
        let (Some(url), Some(id)) = (
            res.get("upload_url").and_then(Value::as_str),
            res.get("file_id").and_then(Value::as_str),
        ) else {
            return Err(ApiError {
                method: "files.getUploadURLExternal".into(),
                kind: ErrorKind::Transport("no upload url".into()),
            });
        };
        let up = self
            .http
            .post(url)
            .header("content-type", "application/octet-stream")
            .body(bytes)
            .send()
            .await
            .map_err(|e| ApiError {
                method: "file upload".into(),
                kind: ErrorKind::Transport(transport_reason(&e)),
            })?;
        if !up.status().is_success() {
            return Err(ApiError {
                method: "file upload".into(),
                kind: ErrorKind::Transport(format!("HTTP {}", up.status())),
            });
        }
        self.call(
            "files.completeUploadExternal",
            token,
            &json!({"files": [{"id": id, "title": filename}], "channel_id": channel, "thread_ts": thread_ts}),
        )
        .await?;
        Ok(id.to_string())
    }
}

/// A short reason for a reqwest error (no URL, no headers).
fn transport_reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_connect() {
        "can't connect".into()
    } else if e.is_decode() || e.is_body() {
        "bad response body".into()
    } else {
        "request failed".into()
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A fake Slack Web API on 127.0.0.1 for tests: records every call, answers from a script.
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use axum::body::Bytes;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use serde_json::{json, Value};

    #[derive(Clone, Debug)]
    pub struct Call {
        pub method: String,
        pub auth: String,
        pub content_type: String,
        /// JSON body, or the form as an object.
        pub body: Value,
    }

    #[derive(Clone, Default)]
    pub struct Fake {
        pub calls: Arc<Mutex<Vec<Call>>>,
        /// Per method: canned answers (popped front; the last one repeats). A number answers
        /// with that HTTP status and `Retry-After: 0`.
        pub script: Arc<Mutex<HashMap<String, Vec<Value>>>>,
        /// `slack:<method>` per call, shared with other fakes to check ordering.
        pub order: Arc<Mutex<Vec<String>>>,
    }

    impl Fake {
        pub fn on(&self, method: &str, answers: Vec<Value>) {
            self.script.lock().unwrap().insert(method.into(), answers);
        }

        pub fn calls(&self, method: &str) -> Vec<Call> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.method == method)
                .cloned()
                .collect()
        }
    }

    fn parse_form(s: &str) -> Value {
        let mut m = serde_json::Map::new();
        for pair in s.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            m.insert(dec(k), Value::String(dec(v)));
        }
        Value::Object(m)
    }

    fn dec(s: &str) -> String {
        let b = s.replace('+', " ").into_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                let h = std::str::from_utf8(&b[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(h, 16).unwrap());
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }

    async fn handle(
        State(f): State<Fake>,
        Path(method): Path<String>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let h = |k: &str| {
            headers
                .get(k)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        };
        let ct = h("content-type");
        let text = String::from_utf8_lossy(&body).to_string();
        let parsed = if ct.starts_with("application/json") {
            serde_json::from_str(&text).unwrap_or(Value::Null)
        } else if ct.starts_with("application/x-www-form-urlencoded") {
            parse_form(&text)
        } else {
            json!({"bytes": body.len()})
        };
        f.order.lock().unwrap().push(format!("slack:{method}"));
        f.calls.lock().unwrap().push(Call {
            method: method.clone(),
            auth: h("authorization"),
            content_type: ct,
            body: parsed,
        });
        let answer = {
            let mut s = f.script.lock().unwrap();
            match s.get_mut(&method) {
                Some(v) if v.len() > 1 => Some(v.remove(0)),
                Some(v) => v.first().cloned(),
                None => None,
            }
        };
        match answer {
            Some(Value::Number(n)) => {
                let code = StatusCode::from_u16(n.as_u64().unwrap() as u16).unwrap();
                (code, [("retry-after", "0")], "").into_response()
            }
            Some(v) => axum::Json(v).into_response(),
            None => axum::Json(json!({"ok": true, "ts": "1.000", "channel": "D0123456789"}))
                .into_response(),
        }
    }

    /// Serve on 127.0.0.1; returns the base URL (`http://127.0.0.1:N/api`).
    pub async fn serve(f: Fake) -> String {
        let app = axum::Router::new()
            .route("/api/{method}", axum::routing::post(handle))
            .with_state(f);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        format!("http://{addr}/api")
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{serve, Fake};
    use super::*;

    #[tokio::test]
    async fn json_call_sends_bearer_and_body() {
        let f = Fake::default();
        f.on("chat.postMessage", vec![json!({"ok": true, "ts": "9.9"})]);
        let api = Api::new(&serve(f.clone()).await).unwrap();
        let v = api
            .call(
                "chat.postMessage",
                "xoxb-FAKE",
                &json!({"channel": "D1", "text": "hi"}),
            )
            .await
            .unwrap();
        assert_eq!(v["ts"], "9.9");
        let c = &f.calls("chat.postMessage")[0];
        assert_eq!(c.auth, "Bearer xoxb-FAKE");
        assert!(c.content_type.starts_with("application/json"));
        assert_eq!(c.body["text"], "hi");
    }

    #[tokio::test]
    async fn form_call_encodes_params() {
        let f = Fake::default();
        let api = Api::new(&serve(f.clone()).await).unwrap();
        api.call_form(
            "users.lookupByEmail",
            "xoxb-FAKE",
            &[("email", "user@example.com"), ("x", "a b&c")],
        )
        .await
        .unwrap();
        let c = &f.calls("users.lookupByEmail")[0];
        assert_eq!(c.body["email"], "user@example.com");
        assert_eq!(c.body["x"], "a b&c");
    }

    #[tokio::test]
    async fn ok_false_is_an_error_with_slacks_code_and_no_token() {
        let f = Fake::default();
        f.on(
            "chat.delete",
            vec![json!({"ok": false, "error": "message_not_found"})],
        );
        let api = Api::new(&serve(f.clone()).await).unwrap();
        let e = api
            .call("chat.delete", "xoxb-FAKE-SECRET", &json!({}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("message_not_found"));
        assert!(e.already_gone() && !e.is_transport());
        assert!(!format!("{e} {e:?}").contains("FAKE-SECRET"));
    }

    #[tokio::test]
    async fn rate_limits_are_retried_then_given_up() {
        let f = Fake::default();
        f.on(
            "chat.update",
            vec![json!(429), json!(429), json!({"ok": true, "ts": "1"})],
        );
        let api = Api::new(&serve(f.clone()).await).unwrap();
        api.call("chat.update", "xoxb-FAKE", &json!({}))
            .await
            .unwrap();
        assert_eq!(f.calls("chat.update").len(), 3);
        f.on("chat.update", vec![json!(429)]);
        let e = api
            .call("chat.update", "xoxb-FAKE", &json!({}))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::RateLimited);
    }

    #[tokio::test]
    async fn unreachable_is_a_transport_error() {
        let api = Api::new("http://127.0.0.1:9/api").unwrap();
        let e = api
            .call("auth.test", "xoxb-FAKE", &json!({}))
            .await
            .unwrap_err();
        assert!(e.is_transport(), "{e:?}");
    }

    #[tokio::test]
    async fn upload_takes_two_steps_and_lands_in_the_thread() {
        let f = Fake::default();
        let base = serve(f.clone()).await;
        f.on(
            "files.getUploadURLExternal",
            vec![json!({"ok": true, "upload_url": format!("{base}/upload.bin"), "file_id": "F1"})],
        );
        let api = Api::new(&base).unwrap();
        let id = api
            .upload("xoxb-FAKE", "D1", "1.000", "mock.png", vec![1, 2, 3])
            .await
            .unwrap();
        assert_eq!(id, "F1");
        let get = &f.calls("files.getUploadURLExternal")[0];
        assert_eq!(get.body["filename"], "mock.png");
        assert_eq!(get.body["length"], "3");
        let up = &f.calls("upload.bin")[0];
        assert_eq!(up.body["bytes"], 3);
        assert_eq!(up.auth, "", "the upload URL is pre-signed: no token");
        let done = &f.calls("files.completeUploadExternal")[0];
        assert_eq!(done.body["files"][0]["id"], "F1");
        assert_eq!(done.body["thread_ts"], "1.000");
    }

    #[test]
    fn urlencode_escapes() {
        assert_eq!(urlencode("a b&c=d/é"), "a+b%26c%3Dd%2F%C3%A9");
    }
}
