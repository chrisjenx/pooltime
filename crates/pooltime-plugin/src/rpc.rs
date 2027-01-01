//! JSON-RPC 2.0 over newline-delimited JSON: the message codec and a [`Peer`] that both the host
//! and Rust plugins use (either side may call the other).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::types::{codes, MAX_LINE};

/// A JSON-RPC error object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> RpcError {
        RpcError {
            code,
            message: message.into(),
            data: None,
        }
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for RpcError {}

/// Why a call failed.
#[derive(Debug)]
pub enum Error {
    /// The other side answered with an error.
    Rpc(RpcError),
    /// The connection closed before an answer.
    Closed,
    /// The answer did not have the expected shape.
    Decode(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Rpc(e) => write!(f, "{e}"),
            Error::Closed => f.write_str("connection closed"),
            Error::Decode(e) => write!(f, "unexpected answer: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// The JSON-RPC error code, when the other side sent one.
    pub fn code(&self) -> Option<i64> {
        match self {
            Error::Rpc(e) => Some(e.code),
            _ => None,
        }
    }
}

/// One decoded line.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: Value,
        result: Result<Value, RpcError>,
    },
}

#[derive(Default, Serialize, Deserialize)]
struct Wire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    jsonrpc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    params: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<RpcError>,
}

impl Message {
    /// Decode one line (without its newline). Errors are what to answer with (id `null`).
    pub fn decode(line: &[u8]) -> Result<Message, RpcError> {
        let w: Wire = serde_json::from_slice(line)
            .map_err(|e| RpcError::new(codes::PARSE, format!("not JSON-RPC: {e}")))?;
        if w.jsonrpc.as_deref().is_some_and(|v| v != "2.0") {
            return Err(RpcError::new(
                codes::INVALID_REQUEST,
                "jsonrpc must be \"2.0\"",
            ));
        }
        match (w.method, w.id) {
            (Some(method), Some(id)) if !id.is_null() => Ok(Message::Request {
                id,
                method,
                params: w.params.unwrap_or(Value::Null),
            }),
            (Some(method), _) => Ok(Message::Notification {
                method,
                params: w.params.unwrap_or(Value::Null),
            }),
            (None, Some(id)) => Ok(Message::Response {
                id,
                result: match w.error {
                    Some(e) => Err(e),
                    None => Ok(w.result.unwrap_or(Value::Null)),
                },
            }),
            (None, None) => Err(RpcError::new(
                codes::INVALID_REQUEST,
                "a message needs a method or an id",
            )),
        }
    }

    /// One line of JSON with its newline.
    pub fn encode(&self) -> Vec<u8> {
        let w = match self {
            Message::Request { id, method, params } => Wire {
                id: Some(id.clone()),
                method: Some(method.clone()),
                params: Some(params.clone()),
                ..Wire::default()
            },
            Message::Notification { method, params } => Wire {
                method: Some(method.clone()),
                params: Some(params.clone()),
                ..Wire::default()
            },
            Message::Response { id, result } => match result {
                Ok(v) => Wire {
                    id: Some(id.clone()),
                    result: Some(v.clone()),
                    ..Wire::default()
                },
                Err(e) => Wire {
                    id: Some(id.clone()),
                    error: Some(e.clone()),
                    ..Wire::default()
                },
            },
        };
        let w = Wire {
            jsonrpc: Some("2.0".into()),
            ..w
        };
        // A `result: null` must still be sent: serialize by hand when the Ok value is null.
        let mut v = serde_json::to_value(&w).unwrap_or(Value::Null);
        if let Message::Response { result: Ok(r), .. } = self {
            if r.is_null() {
                v["result"] = Value::Null;
            }
        }
        let mut out = serde_json::to_vec(&v).unwrap_or_default();
        out.push(b'\n');
        out
    }
}

/// A request or notification from the other side.
#[derive(Clone, Debug, PartialEq)]
pub enum Inbound {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

type Waiting = HashMap<String, oneshot::Sender<Result<Value, RpcError>>>;

/// The calls that wait for an answer; `None` once the connection has ended.
type Pending = Arc<Mutex<Option<Waiting>>>;

/// One end of a JSON-RPC connection. Cheap to clone; every clone shares the connection.
#[derive(Clone)]
pub struct Peer {
    out: mpsc::UnboundedSender<Vec<u8>>,
    pending: Pending,
    next: Arc<AtomicU64>,
    /// Bytes handed to the writer and not yet written.
    queued: Arc<AtomicUsize>,
    /// Messages dropped because the other side stopped reading.
    dropped: Arc<AtomicU64>,
    max_queue: usize,
}

/// Default bound on bytes waiting to be written to the other side (see [`Peer::dropped`]).
pub const MAX_QUEUE: usize = 32 << 20;

fn key(id: &Value) -> String {
    id.to_string()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Read one line of at most `max` bytes. `Ok(None)` at EOF; an over-long line is skipped and
/// reported as `Err(len)`.
async fn read_line<R: AsyncRead + Unpin>(
    r: &mut BufReader<R>,
    max: usize,
) -> std::io::Result<Option<Result<Vec<u8>, usize>>> {
    let mut line = Vec::new();
    let mut too_long = false;
    let mut seen = 0usize;
    loop {
        let buf = r.fill_buf().await?;
        if buf.is_empty() {
            return Ok((seen > 0).then_some(if too_long { Err(seen) } else { Ok(line) }));
        }
        let (chunk, done) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (&buf[..i], Some(i + 1)),
            None => (buf, None),
        };
        seen += chunk.len();
        if !too_long {
            if line.len() + chunk.len() > max {
                too_long = true;
                line = Vec::new();
            } else {
                line.extend_from_slice(chunk);
            }
        }
        let used = done.unwrap_or(buf.len());
        r.consume(used);
        if done.is_some() {
            return Ok(Some(if too_long { Err(seen) } else { Ok(line) }));
        }
    }
}

impl Peer {
    /// Run the connection over `reader`/`writer`. Requests and notifications from the other side
    /// arrive on the returned receiver; it ends when the other side closes.
    pub fn spawn<R, W>(reader: R, writer: W) -> (Peer, mpsc::Receiver<Inbound>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::spawn_with_limit(reader, writer, MAX_LINE)
    }

    /// [`Peer::spawn`] with a different line limit (tests).
    pub fn spawn_with_limit<R, W>(
        reader: R,
        writer: W,
        max_line: usize,
    ) -> (Peer, mpsc::Receiver<Inbound>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::spawn_with_limits(reader, writer, max_line, MAX_QUEUE)
    }

    /// [`Peer::spawn`] with a line limit and a bound on unwritten outgoing bytes: past it,
    /// messages are dropped (and counted in [`Peer::dropped`]) instead of growing memory while
    /// the other side doesn't read.
    pub fn spawn_with_limits<R, W>(
        reader: R,
        mut writer: W,
        max_line: usize,
        max_queue: usize,
    ) -> (Peer, mpsc::Receiver<Inbound>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (in_tx, in_rx) = mpsc::channel(1024);
        let pending: Pending = Arc::new(Mutex::new(Some(Waiting::new())));
        let unwritten = pending.clone();
        let queued = Arc::new(AtomicUsize::new(0));
        let written = queued.clone();
        tokio::spawn(async move {
            while let Some(bytes) = out_rx.recv().await {
                let n = bytes.len();
                let failed =
                    writer.write_all(&bytes).await.is_err() || writer.flush().await.is_err();
                written.fetch_sub(n, Ordering::Relaxed);
                if failed {
                    // Nobody reads the questions any more, so no answer comes either.
                    *lock(&unwritten) = None;
                    break;
                }
            }
        });
        let peer = Peer {
            out,
            pending: pending.clone(),
            next: Arc::new(AtomicU64::new(1)),
            queued,
            dropped: Arc::new(AtomicU64::new(0)),
            max_queue,
        };
        let replier = peer.clone();
        tokio::spawn(async move {
            let mut r = BufReader::new(reader);
            while let Ok(Some(line)) = read_line(&mut r, max_line).await {
                let msg = match line {
                    Ok(l) if l.iter().all(u8::is_ascii_whitespace) => continue,
                    Ok(l) => Message::decode(&l),
                    Err(n) => Err(RpcError::new(
                        codes::INVALID_REQUEST,
                        format!("message of {n} bytes is over the {max_line} byte limit"),
                    )),
                };
                match msg {
                    Ok(Message::Response { id, result }) => {
                        let waiting = lock(&pending).as_mut().and_then(|p| p.remove(&key(&id)));
                        if let Some(tx) = waiting {
                            let _ = tx.send(result);
                        }
                    }
                    Ok(Message::Request { id, method, params }) => {
                        if in_tx
                            .send(Inbound::Request {
                                id: id.clone(),
                                method,
                                params,
                            })
                            .await
                            .is_err()
                        {
                            replier.respond(id, Err(RpcError::new(codes::INTERNAL, "closing")));
                        }
                    }
                    Ok(Message::Notification { method, params }) => {
                        let _ = in_tx.send(Inbound::Notification { method, params }).await;
                    }
                    Err(e) => replier.send(&Message::Response {
                        id: Value::Null,
                        result: Err(e),
                    }),
                }
            }
            // Fail every call still waiting (dropping the senders wakes them with `Closed`), and
            // those made from now on.
            *lock(&pending) = None;
        });
        (peer, in_rx)
    }

    fn send(&self, msg: &Message) {
        let _ = self.enqueue(msg.encode());
    }

    /// Queue bytes for the writer: `Ok(false)` when dropped because the queue is full.
    fn enqueue(&self, bytes: Vec<u8>) -> Result<bool, ()> {
        let n = bytes.len();
        if self.queued.fetch_add(n, Ordering::Relaxed) + n > self.max_queue {
            self.queued.fetch_sub(n, Ordering::Relaxed);
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return Ok(false);
        }
        self.out.send(bytes).map(|_| true).map_err(|_| {
            self.queued.fetch_sub(n, Ordering::Relaxed);
        })
    }

    /// Messages dropped so far because the other side stopped reading.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Call `method` and wait for the answer.
    pub async fn call_raw(&self, method: &str, params: Value) -> Result<Value, Error> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let id = Value::from(id);
        let bytes = Message::Request {
            id: id.clone(),
            method: method.to_owned(),
            params,
        }
        .encode();
        // The other side would drop it without knowing whose call it was.
        let n = bytes.len() - 1;
        if n > MAX_LINE {
            let why = format!("the call is {n} bytes, over the {MAX_LINE} byte limit of a message");
            return Err(Error::Rpc(RpcError::new(codes::LIMIT, why)));
        }
        let (tx, rx) = oneshot::channel();
        match lock(&self.pending).as_mut() {
            Some(p) => p.insert(key(&id), tx),
            None => return Err(Error::Closed),
        };
        let sent = self.enqueue(bytes);
        if sent != Ok(true) {
            if let Some(p) = lock(&self.pending).as_mut() {
                p.remove(&key(&id));
            }
            return Err(match sent {
                Ok(_) => Error::Rpc(RpcError::new(
                    codes::LIMIT,
                    "the other side is not reading; message dropped",
                )),
                Err(()) => Error::Closed,
            });
        }
        match rx.await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(Error::Rpc(e)),
            Err(_) => Err(Error::Closed),
        }
    }

    /// Call `method` with typed params and result.
    pub async fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, Error> {
        let params = serde_json::to_value(params).map_err(|e| Error::Decode(e.to_string()))?;
        let v = self.call_raw(method, params).await?;
        serde_json::from_value(v).map_err(|e| Error::Decode(e.to_string()))
    }

    /// Send a notification (no answer).
    pub fn notify<P: Serialize>(&self, method: &str, params: &P) {
        let params = serde_json::to_value(params).unwrap_or(Value::Null);
        self.send(&Message::Notification {
            method: method.to_owned(),
            params,
        });
    }

    /// Answer a request from the other side. An answer longer than it takes in one line
    /// ([`MAX_LINE`]) would be dropped there and leave the call waiting for good: it gets an error
    /// that says so.
    pub fn respond(&self, id: Value, result: Result<Value, RpcError>) {
        let answer = Message::Response {
            id: id.clone(),
            result,
        };
        let bytes = answer.encode();
        // Without its newline.
        let n = bytes.len() - 1;
        if n <= MAX_LINE {
            let _ = self.enqueue(bytes);
            return;
        }
        let why = format!("the answer is {n} bytes, over the {MAX_LINE} byte limit of a message");
        self.send(&Message::Response {
            id,
            result: Err(RpcError::new(codes::LIMIT, why)),
        });
    }

    /// Whether the writer still runs (the other side may still read).
    pub fn is_open(&self) -> bool {
        !self.out.is_closed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_the_three_kinds() {
        let r = Message::decode(br#"{"jsonrpc":"2.0","id":1,"method":"m","params":{"a":1}}"#);
        assert_eq!(
            r.unwrap(),
            Message::Request {
                id: json!(1),
                method: "m".into(),
                params: json!({"a": 1})
            }
        );
        let n = Message::decode(br#"{"method":"event","params":[1]}"#).unwrap();
        assert!(matches!(n, Message::Notification { .. }));
        let ok = Message::decode(br#"{"jsonrpc":"2.0","id":"x","result":null}"#).unwrap();
        assert_eq!(
            ok,
            Message::Response {
                id: json!("x"),
                result: Ok(Value::Null)
            }
        );
        let err = Message::decode(br#"{"id":2,"error":{"code":-32001,"message":"no"}}"#).unwrap();
        assert!(matches!(
            err,
            Message::Response {
                result: Err(RpcError { code: -32001, .. }),
                ..
            }
        ));
    }

    #[test]
    fn rejects_garbage_and_other_versions() {
        assert_eq!(Message::decode(b"hello").unwrap_err().code, codes::PARSE);
        assert_eq!(
            Message::decode(br#"{"jsonrpc":"1.0","id":1,"method":"m"}"#)
                .unwrap_err()
                .code,
            codes::INVALID_REQUEST
        );
        assert_eq!(
            Message::decode(br#"{"params":1}"#).unwrap_err().code,
            codes::INVALID_REQUEST
        );
    }

    #[test]
    fn encode_is_one_line_and_keeps_a_null_result() {
        let m = Message::Response {
            id: json!(3),
            result: Ok(Value::Null),
        };
        let bytes = m.encode();
        assert_eq!(bytes.last(), Some(&b'\n'));
        assert_eq!(bytes.iter().filter(|b| **b == b'\n').count(), 1);
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v, json!({"jsonrpc": "2.0", "id": 3, "result": null}));
        assert_eq!(Message::decode(&bytes[..bytes.len() - 1]).unwrap(), m);
    }

    #[tokio::test]
    async fn two_peers_call_each_other() {
        let (a_io, b_io) = tokio::io::duplex(1 << 16);
        let (ar, aw) = tokio::io::split(a_io);
        let (br, bw) = tokio::io::split(b_io);
        let (a, _a_in) = Peer::spawn(ar, aw);
        let (b, mut b_in) = Peer::spawn(br, bw);
        let server = tokio::spawn(async move {
            while let Some(m) = b_in.recv().await {
                if let Inbound::Request { id, method, params } = m {
                    let r = if method == "echo" {
                        Ok(params)
                    } else {
                        Err(RpcError::new(codes::METHOD_NOT_FOUND, "nope"))
                    };
                    b.respond(id, r);
                }
            }
        });
        let v: Value = a.call("echo", &json!({"x": 1})).await.unwrap();
        assert_eq!(v, json!({"x": 1}));
        let e = a.call_raw("other", Value::Null).await.unwrap_err();
        assert_eq!(e.code(), Some(codes::METHOD_NOT_FOUND));
        drop(a);
        server.abort();
    }

    #[tokio::test]
    async fn over_long_lines_are_answered_with_an_error_and_skipped() {
        let (a_io, b_io) = tokio::io::duplex(1 << 16);
        let (ar, mut aw) = tokio::io::split(a_io);
        let (br, bw) = tokio::io::split(b_io);
        let (_b, mut b_in) = Peer::spawn_with_limit(br, bw, 64);
        let long = format!("{{\"method\":\"x\",\"params\":\"{}\"}}\n", "a".repeat(200));
        aw.write_all(long.as_bytes()).await.unwrap();
        aw.write_all(b"{\"method\":\"ok\"}\n").await.unwrap();
        let mut r = BufReader::new(ar);
        let mut line = String::new();
        r.read_line(&mut line).await.unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["error"]["code"], codes::INVALID_REQUEST);
        assert_eq!(
            b_in.recv().await,
            Some(Inbound::Notification {
                method: "ok".into(),
                params: Value::Null
            })
        );
    }

    #[tokio::test]
    async fn a_reader_that_stops_reading_bounds_the_queue() {
        // The other end is never read: writes stall once the pipe buffer is full.
        let (a_io, _b_io) = tokio::io::duplex(64);
        let (ar, aw) = tokio::io::split(a_io);
        let (a, _in) = Peer::spawn_with_limits(ar, aw, MAX_LINE, 1024);
        for _ in 0..100 {
            a.notify("event", &"x".repeat(100));
        }
        tokio::task::yield_now().await;
        assert!(a.dropped() > 80, "dropped {}", a.dropped());
        assert!(a.queued.load(Ordering::Relaxed) <= 1024);
        // A call that doesn't fit fails at once instead of waiting forever.
        let e = a
            .call_raw("m", Value::from("x".repeat(2000)))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some(codes::LIMIT));
    }

    #[tokio::test]
    async fn pending_calls_fail_when_the_other_side_closes() {
        let (a_io, b_io) = tokio::io::duplex(1 << 16);
        let (ar, aw) = tokio::io::split(a_io);
        let (a, _in) = Peer::spawn(ar, aw);
        let call = tokio::spawn(async move { a.call_raw("m", Value::Null).await });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        drop(b_io);
        assert!(matches!(call.await.unwrap(), Err(Error::Closed)));
    }

    #[tokio::test]
    async fn a_call_after_the_other_side_closed_fails_at_once() {
        let (a_io, b_io) = tokio::io::duplex(1 << 16);
        let (ar, aw) = tokio::io::split(a_io);
        let (a, mut a_in) = Peer::spawn(ar, aw);
        drop(b_io);
        assert_eq!(a_in.recv().await, None);
        let limit = std::time::Duration::from_secs(20);
        for _ in 0..2 {
            let r = tokio::time::timeout(limit, a.call_raw("m", Value::Null)).await;
            assert!(matches!(r.expect("no wait"), Err(Error::Closed)));
        }
    }

    #[tokio::test]
    async fn an_answer_too_long_for_a_line_is_an_error_for_its_call() {
        let (a_io, b_io) = tokio::io::duplex(1 << 16);
        let (ar, aw) = tokio::io::split(a_io);
        let (br, bw) = tokio::io::split(b_io);
        let (a, _a_in) = Peer::spawn(ar, aw);
        let (b, mut b_in) = Peer::spawn(br, bw);
        tokio::spawn(async move {
            while let Some(Inbound::Request { id, .. }) = b_in.recv().await {
                b.respond(id, Ok(Value::from("x".repeat(MAX_LINE))));
            }
        });
        let limit = std::time::Duration::from_secs(20);
        let r = tokio::time::timeout(limit, a.call_raw("files.read", Value::Null)).await;
        assert_eq!(r.expect("no wait").unwrap_err().code(), Some(codes::LIMIT));
        // So is a call that is too long itself.
        let long = Value::from("x".repeat(MAX_LINE));
        let r = tokio::time::timeout(limit, a.call_raw("files.read", long)).await;
        assert_eq!(r.expect("no wait").unwrap_err().code(), Some(codes::LIMIT));
    }
}
