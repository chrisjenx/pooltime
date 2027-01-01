//! Socket Mode: `apps.connections.open` → a websocket URL; every envelope is acknowledged with its
//! `envelope_id` at once, before it is handled; duplicates (Slack retries) are acknowledged but
//! handled once; `hello` marks the connection up, `disconnect` (and any error) reconnects with
//! backoff. The connection goes through a [`Transport`] so tests can script it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use super::api::Api;

/// First reconnect delay after a failed connect; doubles up to [`MAX_BACKOFF`].
pub const MIN_BACKOFF: Duration = Duration::from_secs(2);
pub const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Pause before reconnecting after a dropped connection.
pub const RECONNECT_PAUSE: Duration = Duration::from_secs(1);
/// No frame for this long (Slack pings far more often) → the connection is dead.
pub const READ_TIMEOUT: Duration = Duration::from_secs(120);
/// Envelope ids remembered for deduplication.
const SEEN: usize = 200;

/// One websocket connection, text frames only.
#[async_trait]
pub trait Conn: Send {
    /// The next text frame; `None` once closed.
    async fn recv(&mut self) -> Option<Result<String, String>>;
    async fn send(&mut self, text: String) -> Result<(), String>;
}

/// Opens Socket Mode connections.
#[async_trait]
pub trait Transport: Send + Sync {
    async fn connect(&self) -> Result<Box<dyn Conn>, String>;
}

/// An envelope to handle.
#[derive(Clone, Debug, PartialEq)]
pub struct Envelope {
    pub id: String,
    /// `events_api`, `interactive`, `slash_commands`.
    pub kind: String,
    pub payload: Value,
}

/// Whether Socket Mode is up, for the self-check.
#[derive(Default)]
pub struct Status {
    down_since: Mutex<Option<Instant>>,
}

impl Status {
    pub fn new_down() -> Status {
        Status {
            down_since: Mutex::new(Some(Instant::now())),
        }
    }

    fn down(&self) {
        let mut d = self.down_since.lock().unwrap_or_else(|p| p.into_inner());
        d.get_or_insert_with(Instant::now);
    }

    fn up(&self) {
        *self.down_since.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// How long it has been down (zero while connected).
    pub fn down_for(&self) -> Duration {
        self.down_since
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .map_or(Duration::ZERO, |s| s.elapsed())
    }
}

/// Decides the ack's `payload` (e.g. modal validation errors) synchronously, without I/O.
pub type AckHook = Arc<dyn Fn(&str, &Value) -> Option<Value> + Send + Sync>;
/// `(level, message)`.
pub type Logger = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Run Socket Mode until `out` is closed.
pub async fn run(
    transport: Arc<dyn Transport>,
    hook: AckHook,
    out: mpsc::Sender<Envelope>,
    status: Arc<Status>,
    log: Logger,
) {
    let mut backoff = MIN_BACKOFF;
    let mut seen: VecDeque<String> = VecDeque::new();
    status.down();
    while !out.is_closed() {
        let mut conn = match transport.connect().await {
            Ok(c) => c,
            Err(e) => {
                log(
                    "warn",
                    &format!("socket mode: {e}; retrying in {}s", backoff.as_secs()),
                );
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
        };
        loop {
            let text = match tokio::time::timeout(READ_TIMEOUT, conn.recv()).await {
                Ok(Some(Ok(t))) => t,
                Ok(Some(Err(e))) => {
                    log("warn", &format!("socket mode read: {e}; reconnecting"));
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    log("warn", "socket mode: no frames for 2 min; reconnecting");
                    break;
                }
            };
            let Ok(env) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let kind = env.get("type").and_then(Value::as_str).unwrap_or("");
            match kind {
                "hello" => {
                    backoff = MIN_BACKOFF;
                    status.up();
                    log("info", "socket mode connected");
                    continue;
                }
                "disconnect" => {
                    let why = env.get("reason").and_then(Value::as_str).unwrap_or("");
                    log(
                        "info",
                        &format!("socket mode disconnect ({why}); reconnecting"),
                    );
                    break;
                }
                _ => {}
            }
            let Some(id) = env.get("envelope_id").and_then(Value::as_str) else {
                continue;
            };
            let payload = env.get("payload").cloned().unwrap_or(Value::Null);
            let fresh = !seen.iter().any(|s| s == id);
            let mut ack = json!({"envelope_id": id});
            if fresh {
                if let Some(p) = hook(kind, &payload) {
                    ack["payload"] = p;
                }
            }
            if let Err(e) = conn.send(ack.to_string()).await {
                log("warn", &format!("socket mode ack: {e}; reconnecting"));
                break;
            }
            if !fresh {
                continue;
            }
            seen.push_back(id.to_string());
            if seen.len() > SEEN {
                seen.pop_front();
            }
            let env = Envelope {
                id: id.to_string(),
                kind: kind.to_string(),
                payload,
            };
            if out.send(env).await.is_err() {
                return;
            }
        }
        status.down();
        tokio::time::sleep(RECONNECT_PAUSE).await;
    }
}

/// A websocket over any stream.
struct WsConn<S>(WebSocketStream<S>);

#[async_trait]
impl<S: AsyncRead + AsyncWrite + Unpin + Send> Conn for WsConn<S> {
    async fn recv(&mut self) -> Option<Result<String, String>> {
        loop {
            match self.0.next().await? {
                Ok(Message::Text(t)) => return Some(Ok(t.to_string())),
                Ok(Message::Close(_)) => return None,
                // Pings are answered by tungstenite on the next read/write.
                Ok(_) => continue,
                Err(e) => return Some(Err(e.to_string())),
            }
        }
    }

    async fn send(&mut self, text: String) -> Result<(), String> {
        self.0
            .send(Message::Text(text.into()))
            .await
            .map_err(|e| e.to_string())
    }
}

/// Connect a websocket: `wss://` over rustls with the platform verifier, `ws://` over plain TCP
/// (only used against local fakes).
pub async fn connect_ws(url: &str) -> Result<Box<dyn Conn>, String> {
    tokio::time::timeout(CONNECT_TIMEOUT, connect_untimed(url))
        .await
        .map_err(|_| "connect timed out".to_string())?
}

/// From the first packet to the end of the websocket handshake: a server that accepts the
/// connection and then says nothing must not hold up the next attempt.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

async fn connect_untimed(url: &str) -> Result<Box<dyn Conn>, String> {
    let u = reqwest::Url::parse(url).map_err(|e| format!("bad socket url: {e}"))?;
    let host = u.host_str().ok_or("socket url has no host")?.to_string();
    let port = u
        .port_or_known_default()
        .unwrap_or(if u.scheme() == "wss" { 443 } else { 80 });
    let tcp = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::net::TcpStream::connect((host.trim_matches(['[', ']']), port)),
    )
    .await
    .map_err(|_| "connect timed out".to_string())?
    .map_err(|e| format!("connect: {e}"))?;
    match u.scheme() {
        "ws" => {
            let (ws, _) = tokio_tungstenite::client_async(url, tcp)
                .await
                .map_err(|e| format!("websocket handshake: {e}"))?;
            Ok(Box::new(WsConn(ws)))
        }
        "wss" => {
            use rustls_platform_verifier::BuilderVerifierExt;
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let cfg = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .with_platform_verifier()
                .map_err(|e| e.to_string())?
                .with_no_client_auth();
            let name = rustls_pki_types::ServerName::try_from(host.clone())
                .map_err(|e| format!("bad host: {e}"))?;
            let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg))
                .connect(name, tcp)
                .await
                .map_err(|e| format!("TLS: {e}"))?;
            let (ws, _) = tokio_tungstenite::client_async(url, tls)
                .await
                .map_err(|e| format!("websocket handshake: {e}"))?;
            Ok(Box::new(WsConn(ws)))
        }
        other => Err(format!("unsupported socket url scheme {other}")),
    }
}

/// The real transport: `apps.connections.open` with the app-level token, then [`connect_ws`].
pub struct SlackTransport {
    pub api: Api,
    pub app_token: String,
}

#[async_trait]
impl Transport for SlackTransport {
    async fn connect(&self) -> Result<Box<dyn Conn>, String> {
        let res = self
            .api
            .call_form("apps.connections.open", &self.app_token, &[])
            .await
            .map_err(|e| e.to_string())?;
        let url = res
            .get("url")
            .and_then(Value::as_str)
            .ok_or("apps.connections.open: no url")?;
        connect_ws(url).await
    }
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;

    /// One scripted connection: the test pushes frames in and reads what the client sent.
    pub struct FakeConn {
        pub incoming: mpsc::UnboundedReceiver<String>,
        pub log: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Conn for FakeConn {
        async fn recv(&mut self) -> Option<Result<String, String>> {
            self.incoming.recv().await.map(Ok)
        }
        async fn send(&mut self, text: String) -> Result<(), String> {
            self.log.lock().unwrap().push(format!("sent {text}"));
            Ok(())
        }
    }

    /// Hands out scripted connections (or errors) in order; afterwards waits forever.
    #[derive(Default)]
    pub struct FakeTransport {
        pub conns: Mutex<VecDeque<Result<FakeConn, String>>>,
        pub connects: Mutex<Vec<Instant>>,
    }

    #[async_trait]
    impl Transport for FakeTransport {
        async fn connect(&self) -> Result<Box<dyn Conn>, String> {
            self.connects.lock().unwrap().push(Instant::now());
            let next = self.conns.lock().unwrap().pop_front();
            match next {
                Some(Ok(c)) => Ok(Box::new(c)),
                Some(Err(e)) => Err(e),
                None => std::future::pending().await,
            }
        }
    }

    /// A scripted connection and its frame sender.
    pub fn conn(log: &Arc<Mutex<Vec<String>>>) -> (FakeConn, mpsc::UnboundedSender<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            FakeConn {
                incoming: rx,
                log: log.clone(),
            },
            tx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;

    fn quiet_log() -> Logger {
        Arc::new(|_, _| {})
    }

    fn no_hook() -> AckHook {
        Arc::new(|_, _| None)
    }

    fn envelope(id: &str) -> String {
        json!({"envelope_id": id, "type": "interactive", "payload": {"type": "block_actions"}})
            .to_string()
    }

    #[tokio::test(start_paused = true)]
    async fn acks_before_handling_and_dedupes() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (c, frames) = conn(&log);
        let t = Arc::new(FakeTransport::default());
        t.conns.lock().unwrap().push_back(Ok(c));
        let status = Arc::new(Status::new_down());
        let (tx, mut rx) = mpsc::channel(8);
        tokio::spawn(run(t, no_hook(), tx, status.clone(), quiet_log()));
        frames.send(json!({"type": "hello"}).to_string()).unwrap();
        frames.send(envelope("e1")).unwrap();
        frames.send(envelope("e1")).unwrap();
        frames.send(envelope("e2")).unwrap();
        let first = rx.recv().await.unwrap();
        assert_eq!(first.id, "e1");
        assert_eq!(first.kind, "interactive");
        assert!(
            log.lock().unwrap()[0].contains("\"envelope_id\":\"e1\""),
            "acked before handed out"
        );
        assert_eq!(
            rx.recv().await.unwrap().id,
            "e2",
            "the duplicate is skipped"
        );
        let sent = log.lock().unwrap().clone();
        assert_eq!(sent.len(), 3, "the duplicate is still acked: {sent:?}");
        assert_eq!(status.down_for(), Duration::ZERO, "hello marks it up");
    }

    #[tokio::test(start_paused = true)]
    async fn the_hook_fills_the_ack_payload() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (c, frames) = conn(&log);
        let t = Arc::new(FakeTransport::default());
        t.conns.lock().unwrap().push_back(Ok(c));
        let (tx, mut rx) = mpsc::channel(8);
        let hook: AckHook = Arc::new(|kind, _| {
            (kind == "interactive").then(|| json!({"response_action": "errors"}))
        });
        tokio::spawn(run(t, hook, tx, Arc::default(), quiet_log()));
        frames.send(envelope("e1")).unwrap();
        rx.recv().await.unwrap();
        assert!(log.lock().unwrap()[0].contains("response_action"));
    }

    #[tokio::test(start_paused = true)]
    async fn disconnect_reconnects_and_marks_down() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (c1, f1) = conn(&log);
        let (c2, f2) = conn(&log);
        let t = Arc::new(FakeTransport::default());
        t.conns.lock().unwrap().extend([Ok(c1), Ok(c2)]);
        let status = Arc::new(Status::new_down());
        let (tx, mut rx) = mpsc::channel(8);
        tokio::spawn(run(t.clone(), no_hook(), tx, status.clone(), quiet_log()));
        f1.send(json!({"type": "hello"}).to_string()).unwrap();
        f1.send(json!({"type": "disconnect", "reason": "refresh_requested"}).to_string())
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            status.down_for() > Duration::ZERO,
            "down while reconnecting"
        );
        tokio::time::sleep(RECONNECT_PAUSE).await;
        assert_eq!(t.connects.lock().unwrap().len(), 2);
        f2.send(json!({"type": "hello"}).to_string()).unwrap();
        f2.send(envelope("e9")).unwrap();
        assert_eq!(rx.recv().await.unwrap().id, "e9");
        assert_eq!(status.down_for(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_connection_reconnects_too() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (c1, f1) = conn(&log);
        let t = Arc::new(FakeTransport::default());
        t.conns.lock().unwrap().push_back(Ok(c1));
        let (tx, _rx) = mpsc::channel(8);
        tokio::spawn(run(t.clone(), no_hook(), tx, Arc::default(), quiet_log()));
        tokio::time::sleep(Duration::from_millis(10)).await;
        drop(f1);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(t.connects.lock().unwrap().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_connects_back_off_doubling_to_a_cap() {
        let t = Arc::new(FakeTransport::default());
        t.conns
            .lock()
            .unwrap()
            .extend((0..7).map(|_| Err::<FakeConn, _>("nope".to_string())));
        let (tx, _rx) = mpsc::channel(8);
        tokio::spawn(run(t.clone(), no_hook(), tx, Arc::default(), quiet_log()));
        tokio::time::sleep(Duration::from_secs(400)).await;
        let at = t.connects.lock().unwrap().clone();
        let gaps: Vec<u64> = at.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
        assert_eq!(gaps, vec![2, 4, 8, 16, 32, 60, 60]);
    }

    #[tokio::test]
    async fn real_websocket_over_plain_tcp() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
            ws.send(Message::Text(envelope("w1").into())).await.unwrap();
            match ws.next().await.unwrap().unwrap() {
                Message::Text(t) => t.to_string(),
                other => panic!("{other:?}"),
            }
        });
        let mut c = connect_ws(&format!("ws://{addr}/link")).await.unwrap();
        let got = c.recv().await.unwrap().unwrap();
        assert!(got.contains("w1"));
        c.send("{\"envelope_id\":\"w1\"}".into()).await.unwrap();
        assert_eq!(server.await.unwrap(), "{\"envelope_id\":\"w1\"}");
    }
}
