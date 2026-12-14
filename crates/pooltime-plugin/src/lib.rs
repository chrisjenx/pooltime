//! The pooltime plugin protocol (version 1): wire types, the JSON-RPC line codec, and a small
//! async client for plugins written in Rust. See `docs/plugins.md`.
//!
//! A Rust plugin:
//!
//! ```no_run
//! # async fn run() -> Result<(), pooltime_plugin::Error> {
//! let mut plugin = pooltime_plugin::Plugin::start("my-plugin", "0.1.0").await?;
//! plugin.subscribe(&["session.waiting"]).await?;
//! while let Some(event) = plugin.next_event().await {
//!     plugin.log("info", &format!("{} {:?}", event.kind, event.session.map(|s| s.name)));
//! }
//! # Ok(()) }
//! ```

pub mod rpc;
pub mod types;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

pub use rpc::{Error, Inbound, Message, Peer, RpcError};
pub use types::*;

/// A started plugin: the connection to the host and what the host said at `initialize`.
pub struct Plugin {
    pub host: Host,
    pub init: InitializeParams,
    inbound: mpsc::Receiver<Inbound>,
}

impl Plugin {
    /// Connect on stdin/stdout and answer the host's `initialize`.
    pub async fn start(name: &str, version: &str) -> Result<Plugin, Error> {
        Self::start_on(tokio::io::stdin(), tokio::io::stdout(), name, version).await
    }

    /// [`Plugin::start`] over any reader/writer (tests, embedding).
    pub async fn start_on<R, W>(
        reader: R,
        writer: W,
        name: &str,
        version: &str,
    ) -> Result<Plugin, Error>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (peer, mut inbound) = Peer::spawn(reader, writer);
        loop {
            match inbound.recv().await.ok_or(Error::Closed)? {
                Inbound::Request { id, method, params } if method == methods::INITIALIZE => {
                    let init: InitializeParams = match serde_json::from_value(params) {
                        Ok(p) => p,
                        Err(e) => {
                            peer.respond(
                                id,
                                Err(RpcError::new(codes::INVALID_PARAMS, e.to_string())),
                            );
                            continue;
                        }
                    };
                    if !init.protocol_versions.contains(&PROTOCOL_VERSION) {
                        let e = RpcError::new(
                            codes::UNSUPPORTED_PROTOCOL,
                            format!(
                                "this plugin speaks protocol {PROTOCOL_VERSION}; the host offers {:?}",
                                init.protocol_versions
                            ),
                        );
                        peer.respond(id, Err(e.clone()));
                        return Err(Error::Rpc(e));
                    }
                    let result = InitializeResult {
                        protocol: PROTOCOL_VERSION,
                        name: name.to_owned(),
                        version: version.to_owned(),
                    };
                    peer.respond(id, Ok(serde_json::to_value(result).unwrap_or(Value::Null)));
                    return Ok(Plugin {
                        host: Host(peer),
                        init,
                        inbound,
                    });
                }
                Inbound::Request { id, .. } => peer.respond(
                    id,
                    Err(RpcError::new(codes::INVALID_REQUEST, "initialize first")),
                ),
                Inbound::Notification { .. } => {}
            }
        }
    }

    /// The next event. `None` once the host asks to shut down or goes away (the shutdown request
    /// is answered here). Requests the plugin doesn't know are answered with "method not found".
    pub async fn next_event(&mut self) -> Option<Event> {
        loop {
            match self.inbound.recv().await? {
                Inbound::Notification { method, params } if method == methods::EVENT => {
                    if let Ok(e) = serde_json::from_value(params) {
                        return Some(e);
                    }
                }
                Inbound::Notification { .. } => {}
                Inbound::Request { id, method, .. } if method == methods::SHUTDOWN => {
                    self.host.0.respond(id, Ok(Value::Null));
                    return None;
                }
                Inbound::Request { id, method, .. } => self.host.0.respond(
                    id,
                    Err(RpcError::new(
                        codes::METHOD_NOT_FOUND,
                        format!("unknown method {method}"),
                    )),
                ),
            }
        }
    }

    /// A string setting from `config.toml`.
    pub fn setting(&self, key: &str) -> Option<&str> {
        self.init.config.get(key).and_then(Value::as_str)
    }

    /// [`Host::subscribe`].
    pub async fn subscribe(&self, events: &[&str]) -> Result<SubscribeResult, Error> {
        self.host.subscribe(events).await
    }

    /// [`Host::log`].
    pub fn log(&self, level: &str, message: &str) {
        self.host.log(level, message)
    }
}

/// Typed calls to the host. Cheap to clone.
#[derive(Clone)]
pub struct Host(pub Peer);

impl Host {
    pub fn log(&self, level: &str, message: &str) {
        self.0.notify(
            methods::LOG,
            &LogParams {
                level: level.into(),
                message: message.into(),
            },
        );
    }

    pub async fn info(&self) -> Result<HostInfoResult, Error> {
        self.0.call(methods::HOST_INFO, &Value::Null).await
    }

    pub async fn subscribe(&self, events: &[&str]) -> Result<SubscribeResult, Error> {
        let p = SubscribeParams {
            events: events.iter().map(|s| s.to_string()).collect(),
        };
        self.0.call(methods::EVENTS_SUBSCRIBE, &p).await
    }

    pub async fn sessions(&self) -> Result<Vec<Session>, Error> {
        let r: SessionsResult = self.0.call(methods::SESSIONS_LIST, &Value::Null).await?;
        Ok(r.sessions)
    }

    pub async fn session(&self, session_id: &str) -> Result<Session, Error> {
        let r: SessionResult = self
            .0
            .call(methods::SESSIONS_GET, &sref(session_id))
            .await?;
        Ok(r.session)
    }

    pub async fn machines(&self) -> Result<Vec<Machine>, Error> {
        let r: MachinesResult = self.0.call(methods::MACHINES_LIST, &Value::Null).await?;
        Ok(r.machines)
    }

    pub async fn repos(&self) -> Result<Vec<Repo>, Error> {
        let r: ReposResult = self.0.call(methods::REPOS_LIST, &Value::Null).await?;
        Ok(r.repos)
    }

    pub async fn peek(&self, session_id: &str, tools: Option<u32>) -> Result<Peek, Error> {
        let p = PeekParams {
            session_id: session_id.into(),
            tools,
        };
        self.0.call(methods::SESSIONS_PEEK, &p).await
    }

    pub async fn reply(&self, session_id: &str, text: &str) -> Result<ActionResult, Error> {
        let p = ReplyParams {
            session_id: session_id.into(),
            text: text.into(),
        };
        self.0.call(methods::SESSIONS_REPLY, &p).await
    }

    pub async fn stop(&self, session_id: &str) -> Result<ActionResult, Error> {
        self.0.call(methods::SESSIONS_STOP, &sref(session_id)).await
    }

    pub async fn remove(&self, session_id: &str) -> Result<ActionResult, Error> {
        self.0
            .call(methods::SESSIONS_REMOVE, &sref(session_id))
            .await
    }

    pub async fn pin(&self, session_id: &str, pinned: bool) -> Result<ActionResult, Error> {
        let p = PinParams {
            session_id: session_id.into(),
            pinned,
        };
        self.0.call(methods::SESSIONS_PIN, &p).await
    }

    pub async fn rename(&self, session_id: &str, name: &str) -> Result<ActionResult, Error> {
        let p = RenameParams {
            session_id: session_id.into(),
            name: name.into(),
        };
        self.0.call(methods::SESSIONS_RENAME, &p).await
    }

    pub async fn start(&self, p: &StartParams) -> Result<StartResult, Error> {
        self.0.call(methods::SESSIONS_START, p).await
    }

    pub async fn read_file(&self, machine: &str, path: &str) -> Result<FileReadResult, Error> {
        let p = FileReadParams {
            machine: machine.into(),
            path: path.into(),
        };
        self.0.call(methods::FILES_READ, &p).await
    }

    pub async fn pool_status(&self) -> Result<Value, Error> {
        self.0.call(methods::POOL_STATUS, &Value::Null).await
    }

    pub async fn presence(&self) -> Result<PresenceResult, Error> {
        self.0.call(methods::HOST_PRESENCE, &Value::Null).await
    }

    /// Whether the fleet pushes events to the owner's phone (`presence:read`).
    pub async fn push_status(&self) -> Result<PushResult, Error> {
        self.0.call(methods::HOST_PUSH, &Value::Null).await
    }

    pub async fn kv_get(&self, key: &str) -> Result<Option<Value>, Error> {
        let r: KvValue = self
            .0
            .call(methods::KV_GET, &KeyParams { key: key.into() })
            .await?;
        Ok(r.value)
    }

    pub async fn kv_set(&self, key: &str, value: Value) -> Result<(), Error> {
        let p = KvSetParams {
            key: key.into(),
            value,
        };
        self.0
            .call_raw(methods::KV_SET, serde_json::to_value(p).unwrap_or_default())
            .await
            .map(drop)
    }

    pub async fn kv_delete(&self, key: &str) -> Result<(), Error> {
        self.0
            .call_raw(methods::KV_DELETE, serde_json::json!({ "key": key }))
            .await
            .map(drop)
    }

    pub async fn kv_list(&self, prefix: Option<&str>) -> Result<Vec<String>, Error> {
        let p = KvListParams {
            prefix: prefix.map(str::to_owned),
        };
        let r: KvKeys = self.0.call(methods::KV_LIST, &p).await?;
        Ok(r.keys)
    }

    /// A secret configured for this plugin (`[plugins.<name>.secrets]`).
    pub async fn secret(&self, name: &str) -> Result<String, Error> {
        let r: SecretValue = self
            .0
            .call(methods::SECRETS_GET, &SecretParams { name: name.into() })
            .await?;
        Ok(r.value)
    }
}

fn sref(session_id: &str) -> SessionRef {
    SessionRef {
        session_id: session_id.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A host end over an in-memory pipe.
    fn pair() -> (
        Peer,
        mpsc::Receiver<Inbound>,
        impl std::future::Future<Output = Result<Plugin, Error>>,
    ) {
        let (h_io, p_io) = tokio::io::duplex(1 << 16);
        let (hr, hw) = tokio::io::split(h_io);
        let (pr, pw) = tokio::io::split(p_io);
        let (host, host_in) = Peer::spawn(hr, hw);
        (host, host_in, Plugin::start_on(pr, pw, "t", "0.1.0"))
    }

    fn init(versions: &[u32]) -> Value {
        json!({"protocol_versions": versions, "host": {"name": "pooltime", "version": "1"},
               "plugin": {"name": "t", "data_dir": "/tmp/t"}, "config": {"greeting": "hi"},
               "granted": ["sessions:read"], "source": "local"})
    }

    #[tokio::test]
    async fn handshake_negotiates_the_version_and_delivers_events_until_shutdown() {
        let (host, _host_in, start) = pair();
        let plugin = tokio::spawn(start);
        let r: InitializeResult = host
            .call(methods::INITIALIZE, &init(&[1, 2]))
            .await
            .unwrap();
        assert_eq!((r.protocol, r.name.as_str()), (1, "t"));
        let mut plugin = plugin.await.unwrap().unwrap();
        assert_eq!(plugin.setting("greeting"), Some("hi"));
        host.notify(
            methods::EVENT,
            &Event {
                kind: events::SESSION_ADDED.into(),
                at: 1,
                ..Event::default()
            },
        );
        assert_eq!(plugin.next_event().await.unwrap().kind, "session.added");
        let ack = tokio::spawn(async move { host.call_raw(methods::SHUTDOWN, Value::Null).await });
        assert!(plugin.next_event().await.is_none());
        assert_eq!(ack.await.unwrap().unwrap(), Value::Null);
    }

    #[tokio::test]
    async fn an_unsupported_protocol_is_refused() {
        let (host, _host_in, start) = pair();
        let plugin = tokio::spawn(start);
        let e = host
            .call_raw(methods::INITIALIZE, init(&[7]))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some(codes::UNSUPPORTED_PROTOCOL));
        assert!(plugin.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn host_calls_carry_typed_params() {
        let (host, mut host_in, start) = pair();
        let plugin = tokio::spawn(start);
        let _: InitializeResult = host.call(methods::INITIALIZE, &init(&[1])).await.unwrap();
        let plugin = plugin.await.unwrap().unwrap();
        let h = plugin.host.clone();
        let call = tokio::spawn(async move { h.reply("s1", "yes").await });
        match host_in.recv().await.unwrap() {
            Inbound::Request { id, method, params } => {
                assert_eq!(method, "sessions.reply");
                assert_eq!(params, json!({"session_id": "s1", "text": "yes"}));
                host.respond(id, Ok(json!({"machine": "mini-1"})));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(call.await.unwrap().unwrap().machine, "mini-1");
    }
}
