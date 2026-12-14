//! One plugin connection: the `initialize` handshake, then the router for the plugin's calls.
//! Every call is checked against the grant first (D8); bad params, unknown methods and source
//! failures get the protocol's error codes.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use pooltime_plugin::{
    codes, events, methods, ActionResult, Event, FileReadParams, FileReadResult, HostInfo,
    HostInfoResult, InitializeParams, InitializeResult, KeyParams, KvKeys, KvListParams,
    KvSetParams, KvValue, LogParams, MachinesResult, PeekParams, PinParams, PluginInfo,
    PresenceResult, RenameParams, ReplyParams, RpcError, SecretParams, SecretValue, SessionRef,
    SessionResult, SessionsResult, StartParams, SubscribeParams, SubscribeResult,
};
use pooltime_plugin::{Inbound, Peer, ReposResult};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinSet;

use super::config::SecretRef;
use super::hub::Hub;
use super::kv::{Kv, KvError};
use super::logfile::PluginLog;
use super::manifest::SUPPORTED_PROTOCOLS;
use super::source::{no_transcript, Invalid, NotFound, Task};

/// How long a plugin has to answer `initialize`.
pub const INIT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a waiting event waits for its peek before going out without one.
const EVENT_PEEK_TIMEOUT: Duration = Duration::from_secs(10);
/// Requests one plugin may have in flight at once; more are refused with `LIMIT`.
pub const MAX_IN_FLIGHT: usize = 64;

/// What the host reads for plugins besides sessions: the pool and the owner's presence.
#[async_trait]
pub trait Services: Send + Sync {
    /// The daemon's `/api/v1/status`.
    async fn pool_status(&self) -> anyhow::Result<Value>;
    /// Keyboard/mouse idle seconds of the host's machine.
    async fn idle_secs(&self) -> Option<u64>;
}

/// The real services: the local daemon's management API and the HID idle time.
pub struct SystemServices {
    pub paths: crate::config::Paths,
}

#[async_trait]
impl Services for SystemServices {
    async fn pool_status(&self) -> anyhow::Result<Value> {
        let c = crate::cli::client::require(&self.paths).await?;
        c.get("/api/v1/status").await
    }

    async fn idle_secs(&self) -> Option<u64> {
        super::presence::idle_secs().await
    }
}

/// Everything one connection serves from.
pub struct ConnCtx {
    pub name: String,
    pub settings: Map<String, Value>,
    pub granted: Vec<String>,
    pub secrets: BTreeMap<String, SecretRef>,
    pub hub: Arc<Hub>,
    pub services: Arc<dyn Services>,
    pub log: Arc<PluginLog>,
    /// `plugins/<name>`: `kv.json` lives here.
    pub plugin_dir: PathBuf,
    /// `plugins/<name>/data`: handed to the plugin.
    pub data_dir: PathBuf,
    kv: Arc<Mutex<Option<Kv>>>,
}

impl ConnCtx {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        settings: Map<String, Value>,
        granted: Vec<String>,
        secrets: BTreeMap<String, SecretRef>,
        hub: Arc<Hub>,
        services: Arc<dyn Services>,
        log: Arc<PluginLog>,
        plugin_dir: PathBuf,
        data_dir: PathBuf,
    ) -> ConnCtx {
        ConnCtx {
            name,
            settings,
            granted,
            secrets,
            hub,
            services,
            log,
            plugin_dir,
            data_dir,
            kv: Arc::default(),
        }
    }

    fn granted(&self, cap: &str) -> bool {
        self.granted.iter().any(|g| g == cap)
    }
}

/// Why a start failed at the handshake.
#[derive(Debug)]
pub enum InitError {
    /// The plugin speaks another protocol: a configuration error, not retried.
    Protocol(String),
    /// No answer in time, the plugin went away, or a malformed answer.
    Failed(String),
}

impl std::fmt::Display for InitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InitError::Protocol(m) | InitError::Failed(m) => f.write_str(m),
        }
    }
}

/// Send `initialize` and check the protocol the plugin answers with.
pub async fn initialize(
    peer: &Peer,
    ctx: &ConnCtx,
    timeout: Duration,
) -> Result<InitializeResult, InitError> {
    let params = InitializeParams {
        protocol_versions: SUPPORTED_PROTOCOLS.to_vec(),
        host: HostInfo {
            name: "pooltime".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        },
        plugin: PluginInfo {
            name: ctx.name.clone(),
            data_dir: ctx.data_dir.to_string_lossy().into_owned(),
        },
        config: ctx.settings.clone(),
        granted: ctx.granted.clone(),
        source: ctx.hub.source().kind().into(),
    };
    let call = peer.call::<_, InitializeResult>(methods::INITIALIZE, &params);
    let r = match tokio::time::timeout(timeout, call).await {
        Err(_) => {
            return Err(InitError::Failed(format!(
                "no answer to initialize within {}s",
                timeout.as_secs()
            )))
        }
        Ok(Err(e)) if e.code() == Some(codes::UNSUPPORTED_PROTOCOL) => {
            return Err(InitError::Protocol(format!("the plugin refused: {e}")))
        }
        Ok(Err(e)) => return Err(InitError::Failed(format!("initialize failed: {e}"))),
        Ok(Ok(r)) => r,
    };
    if !SUPPORTED_PROTOCOLS.contains(&r.protocol) {
        return Err(InitError::Protocol(format!(
            "the plugin answered protocol {}; this pooltime speaks {SUPPORTED_PROTOCOLS:?}",
            r.protocol
        )));
    }
    Ok(r)
}

fn err(code: i64, msg: impl Into<String>) -> RpcError {
    RpcError::new(code, msg)
}

/// Decode params (absent params are an empty object).
fn params<T: DeserializeOwned>(v: Value) -> Result<T, RpcError> {
    let v = if v.is_null() {
        Value::Object(Map::new())
    } else {
        v
    };
    serde_json::from_value(v).map_err(|e| err(codes::INVALID_PARAMS, format!("bad params: {e}")))
}

fn required(v: &str, what: &str) -> Result<(), RpcError> {
    if v.trim().is_empty() {
        Err(err(codes::INVALID_PARAMS, format!("`{what}` is required")))
    } else {
        Ok(())
    }
}

fn ok<T: Serialize>(t: T) -> Result<Value, RpcError> {
    serde_json::to_value(t).map_err(|e| err(codes::INTERNAL, e.to_string()))
}

/// A source failure as the protocol's error.
fn source_err(e: anyhow::Error) -> RpcError {
    if let Some(n) = e.downcast_ref::<NotFound>() {
        return err(codes::NOT_FOUND, n.0.clone());
    }
    if let Some(i) = e.downcast_ref::<Invalid>() {
        return err(codes::INVALID_PARAMS, i.0.clone());
    }
    err(codes::SOURCE, format!("{e:#}"))
}

fn kv_err(e: KvError) -> RpcError {
    match e {
        KvError::Limit(m) => err(codes::LIMIT, m),
        KvError::Invalid(m) => err(codes::INVALID_PARAMS, m),
        KvError::Io(e) => err(codes::INTERNAL, format!("{e:#}")),
    }
}

fn action(machine: anyhow::Result<String>) -> Result<Value, RpcError> {
    ok(ActionResult {
        machine: machine.map_err(source_err)?,
    })
}

/// The capability check every call goes through first.
fn check_capability(ctx: &ConnCtx, method: &str) -> Result<(), RpcError> {
    match methods::capability(method) {
        Some(cap) if !ctx.granted(cap) => Err(err(
            codes::CAPABILITY,
            format!(
                "{method} needs the `{cap}` capability, which plugin {} was not granted",
                ctx.name
            ),
        )),
        _ => Ok(()),
    }
}

/// Run `f` on the plugin's KV store on a blocking thread: a write rewrites and syncs the file
/// (up to 16 MiB), which must not hold up the runtime.
async fn with_kv<T: Send + 'static>(
    ctx: &ConnCtx,
    f: impl FnOnce(&mut Kv) -> Result<T, KvError> + Send + 'static,
) -> Result<T, RpcError> {
    let (kv, dir) = (ctx.kv.clone(), ctx.plugin_dir.clone());
    tokio::task::spawn_blocking(move || {
        let mut slot = kv.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(Kv::open(&dir).map_err(kv_err)?);
        }
        f(slot.as_mut().expect("opened above")).map_err(kv_err)
    })
    .await
    .map_err(|e| err(codes::INTERNAL, e.to_string()))?
}

/// Answer one call (any method but `events.subscribe`, which needs the connection).
pub async fn handle(ctx: &ConnCtx, method: &str, p: Value) -> Result<Value, RpcError> {
    check_capability(ctx, method)?;
    let source = ctx.hub.source();
    match method {
        methods::HOST_INFO => ok(HostInfoResult {
            host: "pooltime".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            protocol: pooltime_plugin::PROTOCOL_VERSION,
            source: source.kind().into(),
            machine: source.machine(),
        }),
        methods::KV_GET => {
            let k: KeyParams = params(p)?;
            required(&k.key, "key")?;
            let value = with_kv(ctx, move |kv| Ok(kv.get(&k.key).cloned())).await?;
            ok(KvValue { value })
        }
        methods::KV_SET => {
            let k: KvSetParams = params(p)?;
            with_kv(ctx, move |kv| kv.set(&k.key, k.value)).await?;
            Ok(Value::Null)
        }
        methods::KV_DELETE => {
            let k: KeyParams = params(p)?;
            required(&k.key, "key")?;
            let deleted = with_kv(ctx, move |kv| kv.delete(&k.key)).await?;
            Ok(serde_json::json!({ "deleted": deleted }))
        }
        methods::KV_LIST => {
            let k: KvListParams = params(p)?;
            let keys = with_kv(ctx, move |kv| Ok(kv.list(k.prefix.as_deref()))).await?;
            ok(KvKeys { keys })
        }
        methods::SECRETS_GET => {
            let s: SecretParams = params(p)?;
            required(&s.name, "name")?;
            let Some(r) = ctx.secrets.get(&s.name).cloned() else {
                return Err(err(
                    codes::NOT_FOUND,
                    format!(
                        "no secret {:?} is configured for plugin {} ([plugins.{}.secrets])",
                        s.name, ctx.name, ctx.name
                    ),
                ));
            };
            let v = tokio::task::spawn_blocking(move || super::secrets::resolve(&r))
                .await
                .map_err(|e| err(codes::INTERNAL, e.to_string()))?
                .map_err(|e| {
                    err(
                        codes::INTERNAL,
                        format!("secret {:?} cannot be read: {e:#}", s.name),
                    )
                })?;
            ok(SecretValue {
                value: v.into_inner(),
            })
        }
        methods::SESSIONS_LIST => {
            let snap = ctx.hub.current().map_err(|e| err(codes::SOURCE, e))?;
            ok(SessionsResult {
                sessions: snap.sessions.clone(),
            })
        }
        methods::SESSIONS_GET => {
            let r: SessionRef = params(p)?;
            required(&r.session_id, "session_id")?;
            let snap = ctx.hub.current().map_err(|e| err(codes::SOURCE, e))?;
            let session = snap
                .session(&r.session_id)
                .cloned()
                .ok_or_else(|| err(codes::NOT_FOUND, format!("no session {}", r.session_id)))?;
            ok(SessionResult { session })
        }
        methods::MACHINES_LIST => {
            let snap = ctx.hub.current().map_err(|e| err(codes::SOURCE, e))?;
            ok(MachinesResult {
                machines: snap.machines.clone(),
            })
        }
        methods::REPOS_LIST => ok(ReposResult {
            repos: source.repos().await.map_err(source_err)?,
        }),
        methods::SESSIONS_PEEK => {
            let r: PeekParams = params(p)?;
            required(&r.session_id, "session_id")?;
            let tools = r.tools.map(|t| t.clamp(1, 50));
            ok(source
                .peek(&r.session_id, tools)
                .await
                .map_err(source_err)?)
        }
        methods::SESSIONS_REPLY => {
            let r: ReplyParams = params(p)?;
            required(&r.session_id, "session_id")?;
            required(&r.text, "text")?;
            action(source.reply(&r.session_id, &r.text).await)
        }
        methods::SESSIONS_STOP | methods::SESSIONS_REMOVE => {
            let r: SessionRef = params(p)?;
            required(&r.session_id, "session_id")?;
            action(if method == methods::SESSIONS_STOP {
                source.stop(&r.session_id).await
            } else {
                source.remove(&r.session_id).await
            })
        }
        methods::SESSIONS_PIN => {
            let r: PinParams = params(p)?;
            required(&r.session_id, "session_id")?;
            action(source.pin(&r.session_id, r.pinned).await)
        }
        methods::SESSIONS_RENAME => {
            let r: RenameParams = params(p)?;
            required(&r.session_id, "session_id")?;
            required(&r.name, "name")?;
            action(source.rename(&r.session_id, &r.name).await)
        }
        methods::SESSIONS_START => {
            let r: StartParams = params(p)?;
            required(&r.prompt, "prompt")?;
            required(&r.repo, "repo")?;
            ok(source.start(&r).await.map_err(source_err)?)
        }
        methods::FILES_READ => {
            let r: FileReadParams = params(p)?;
            required(&r.machine, "machine")?;
            required(&r.path, "path")?;
            let data = source
                .read_file(&r.machine, &r.path)
                .await
                .map_err(source_err)?;
            ok(FileReadResult {
                bytes: data.len() as u64,
                data: base64::engine::general_purpose::STANDARD.encode(data),
            })
        }
        methods::POOL_STATUS => ctx
            .services
            .pool_status()
            .await
            .map_err(|e| err(codes::SOURCE, format!("{e:#}"))),
        methods::HOST_PRESENCE => ok(PresenceResult {
            idle_secs: ctx.services.idle_secs().await,
        }),
        methods::HOST_PUSH => ok(source.push().await.map_err(source_err)?),
        _ => Err(err(
            codes::METHOD_NOT_FOUND,
            format!("unknown method {method}"),
        )),
    }
}

/// Which event types a subscription wants.
fn wants(filter: &[String], kind: &str) -> bool {
    filter.iter().any(|f| f == "*" || f == kind)
}

/// Forward hub events matching `filter` to the plugin; waiting events carry a peek when the
/// plugin may peek.
async fn forward(
    ctx: Arc<ConnCtx>,
    peer: Peer,
    filter: Vec<String>,
    mut rx: broadcast::Receiver<Arc<Event>>,
) {
    let peek = ctx.granted(pooltime_plugin::caps::SESSIONS_PEEK);
    // One log line per stall, not one per dropped event.
    let mut stalled = false;
    loop {
        let e = match rx.recv().await {
            Ok(e) => e,
            Err(broadcast::error::RecvError::Lagged(n)) => {
                ctx.log.write(
                    "host",
                    &format!("the plugin fell {n} events behind; they were dropped"),
                );
                continue;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        if !wants(&filter, &e.kind) {
            continue;
        }
        let mut e = (*e).clone();
        if peek && e.kind == events::SESSION_WAITING {
            if let Some(s) = &e.session {
                let got = tokio::time::timeout(
                    EVENT_PEEK_TIMEOUT,
                    ctx.hub.source().peek(&s.session_id, None),
                )
                .await;
                e.peek = Some(match got {
                    Ok(Ok(p)) => p,
                    _ => no_transcript(&s.session_id, &s.machine),
                });
            }
        }
        if !peer.is_open() {
            return;
        }
        let before = peer.dropped();
        peer.notify(methods::EVENT, &e);
        let dropped = peer.dropped() > before;
        if dropped && !stalled {
            ctx.log.write(
                "host",
                "the plugin is not reading its input; events are dropped until it catches up",
            );
        }
        stalled = dropped;
    }
}

/// Serve the plugin's calls until it closes its end. Dropping the future stops every task it
/// started.
pub async fn serve(ctx: Arc<ConnCtx>, peer: Peer, mut inbound: mpsc::Receiver<Inbound>) {
    let mut calls = JoinSet::new();
    // Aborted when replaced, and when this future ends or is dropped.
    let mut forwarder: Option<Task> = None;
    while let Some(msg) = inbound.recv().await {
        while calls.try_join_next().is_some() {}
        match msg {
            Inbound::Notification { method, params } if method == methods::LOG => {
                if let Ok(l) = serde_json::from_value::<LogParams>(params) {
                    let level = match l.level.as_str() {
                        "error" | "warn" | "info" | "debug" => l.level.as_str(),
                        _ => "info",
                    };
                    ctx.log.write(level, &l.message);
                }
            }
            Inbound::Notification { .. } => {}
            Inbound::Request { id, method, params } if method == methods::EVENTS_SUBSCRIBE => {
                let r = check_capability(&ctx, &method)
                    .and_then(|()| self::params::<SubscribeParams>(params))
                    .and_then(|s| {
                        let unknown: Vec<&String> = s
                            .events
                            .iter()
                            .filter(|e| *e != "*" && !events::ALL.contains(&e.as_str()))
                            .collect();
                        if s.events.is_empty() || !unknown.is_empty() {
                            return Err(err(
                                codes::INVALID_PARAMS,
                                format!(
                                    "`events` must list event types ({}) or \"*\"; unknown: {unknown:?}",
                                    events::ALL.join(", ")
                                ),
                            ));
                        }
                        Ok(s.events)
                    });
                match r {
                    Ok(filter) => {
                        drop(forwarder.take());
                        let (base, rx) = ctx.hub.subscribe();
                        let result = SubscribeResult {
                            sessions: base.sessions.clone(),
                            machines: base.machines.clone(),
                        };
                        peer.respond(id, ok(result));
                        let h = tokio::spawn(forward(ctx.clone(), peer.clone(), filter, rx));
                        forwarder = Some(Task(h));
                    }
                    Err(e) => peer.respond(id, Err(e)),
                }
            }
            Inbound::Request { id, .. } if calls.len() >= MAX_IN_FLIGHT => {
                peer.respond(
                    id,
                    Err(err(
                        codes::LIMIT,
                        format!("more than {MAX_IN_FLIGHT} requests in flight; wait for answers"),
                    )),
                );
            }
            Inbound::Request { id, method, params } => {
                let (ctx, peer) = (ctx.clone(), peer.clone());
                calls.spawn(async move {
                    let r = handle(&ctx, &method, params).await;
                    peer.respond(id, r);
                });
            }
        }
    }
    drop(forwarder);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::hub::tests::{session, FakeSource};
    use pooltime_plugin::caps;
    use serde_json::json;

    struct FakeServices;

    #[async_trait]
    impl Services for FakeServices {
        async fn pool_status(&self) -> anyhow::Result<Value> {
            Ok(json!({"accounts": []}))
        }
        async fn idle_secs(&self) -> Option<u64> {
            Some(42)
        }
    }

    struct Rig {
        _dir: tempfile::TempDir,
        src: Arc<FakeSource>,
        plugin: Peer,
        plugin_in: mpsc::Receiver<Inbound>,
        log: PathBuf,
        _serve: Task,
    }

    fn ctx(dir: &std::path::Path, src: Arc<FakeSource>, granted: &[&str]) -> ConnCtx {
        let secret = dir.join("key");
        std::fs::write(&secret, "value-FAKE\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
        ConnCtx::new(
            "demo".into(),
            Map::from_iter([("greeting".to_string(), json!("hi"))]),
            granted.iter().map(|g| g.to_string()).collect(),
            BTreeMap::from([(
                "api_key".to_string(),
                SecretRef::File(secret.to_string_lossy().into_owned()),
            )]),
            Hub::new(src),
            Arc::new(FakeServices),
            Arc::new(PluginLog::new(dir.join("plugin-demo.log"), false)),
            dir.join("plugins/demo"),
            dir.join("plugins/demo/data"),
        )
    }

    /// A connection serving a fake plugin end over an in-memory pipe.
    fn rig(granted: &[&str]) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let src = FakeSource::new();
        let ctx = Arc::new(ctx(dir.path(), src.clone(), granted));
        let (h_io, p_io) = tokio::io::duplex(1 << 20);
        let (hr, hw) = tokio::io::split(h_io);
        let (pr, pw) = tokio::io::split(p_io);
        let (host, host_in) = Peer::spawn(hr, hw);
        let (plugin, plugin_in) = Peer::spawn(pr, pw);
        let serve = tokio::spawn(serve(ctx, host, host_in));
        Rig {
            log: dir.path().join("plugin-demo.log"),
            _dir: dir,
            src,
            plugin,
            plugin_in,
            _serve: Task(serve),
        }
    }

    impl Rig {
        async fn call(&self, method: &str, p: Value) -> Result<Value, pooltime_plugin::Error> {
            self.plugin.call_raw(method, p).await
        }

        async fn code(&self, method: &str, p: Value) -> Option<i64> {
            self.call(method, p).await.err().and_then(|e| e.code())
        }

        async fn event(&mut self) -> Event {
            loop {
                let m = tokio::time::timeout(Duration::from_secs(5), self.plugin_in.recv())
                    .await
                    .expect("an event")
                    .expect("open");
                if let Inbound::Notification { method, params } = m {
                    if method == methods::EVENT {
                        return serde_json::from_value(params).unwrap();
                    }
                }
            }
        }
    }

    /// Each capability-gated method and a valid call of it.
    fn gated() -> Vec<(&'static str, Value)> {
        vec![
            (methods::EVENTS_SUBSCRIBE, json!({"events": ["*"]})),
            (methods::SESSIONS_LIST, Value::Null),
            (methods::SESSIONS_GET, json!({"session_id": "a"})),
            (methods::MACHINES_LIST, Value::Null),
            (methods::REPOS_LIST, Value::Null),
            (methods::SESSIONS_PEEK, json!({"session_id": "a"})),
            (
                methods::SESSIONS_REPLY,
                json!({"session_id": "a", "text": "yes"}),
            ),
            (methods::SESSIONS_STOP, json!({"session_id": "a"})),
            (methods::SESSIONS_REMOVE, json!({"session_id": "a"})),
            (
                methods::SESSIONS_PIN,
                json!({"session_id": "a", "pinned": true}),
            ),
            (
                methods::SESSIONS_RENAME,
                json!({"session_id": "a", "name": "n"}),
            ),
            (
                methods::SESSIONS_START,
                json!({"prompt": "go", "repo": "app"}),
            ),
            (
                methods::FILES_READ,
                json!({"machine": "mini-1", "path": "/tmp/a.png"}),
            ),
            (methods::POOL_STATUS, Value::Null),
            (methods::HOST_PRESENCE, Value::Null),
            (methods::HOST_PUSH, Value::Null),
        ]
    }

    #[tokio::test]
    async fn every_gated_method_is_refused_without_its_capability() {
        let r = rig(&[]);
        r.src.set(vec![session("a", "working")]);
        for (m, p) in gated() {
            let e = r.call(m, p).await.unwrap_err();
            let cap = methods::capability(m).unwrap();
            assert_eq!(e.code(), Some(codes::CAPABILITY), "{m}");
            assert!(e.to_string().contains(cap), "{m}: {e}");
        }
        assert!(r.src.calls().is_empty(), "nothing reached the source");
        // Methods every plugin may call.
        r.call(methods::HOST_INFO, Value::Null).await.unwrap();
        r.call(methods::KV_LIST, Value::Null).await.unwrap();
    }

    #[tokio::test]
    async fn a_grant_opens_exactly_its_methods() {
        let r = rig(&[caps::SESSIONS_CONTROL]);
        r.src.set(vec![session("a", "working")]);
        let v = r
            .call(methods::SESSIONS_STOP, json!({"session_id": "a"}))
            .await
            .unwrap();
        assert_eq!(v, json!({"machine": "mini-1"}));
        assert_eq!(
            r.code(
                methods::SESSIONS_REPLY,
                json!({"session_id": "a", "text": "x"})
            )
            .await,
            Some(codes::CAPABILITY)
        );
        assert_eq!(r.src.calls(), ["stop a"]);
    }

    #[tokio::test]
    async fn with_every_capability_each_method_answers() {
        let r = rig(caps::ALL);
        for (m, p) in gated() {
            if m == methods::SESSIONS_LIST {
                // Before the source answered: a source error, not an empty list.
                assert_eq!(r.code(m, p.clone()).await, Some(codes::SOURCE));
                r.src.set(vec![session("a", "blocked")]);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            r.call(m, p).await.unwrap_or_else(|e| panic!("{m}: {e}"));
        }
        let info: HostInfoResult =
            serde_json::from_value(r.call(methods::HOST_INFO, Value::Null).await.unwrap()).unwrap();
        assert_eq!((info.source.as_str(), info.protocol), ("local", 1));
        let v = r.call(methods::SESSIONS_LIST, Value::Null).await.unwrap();
        assert_eq!(v["sessions"][0]["session_id"], "a");
        let v = r
            .call(
                methods::FILES_READ,
                json!({"machine": "mini-1", "path": "/x"}),
            )
            .await
            .unwrap();
        assert_eq!(v, json!({"data": "cG5n", "bytes": 3}));
        let v = r.call(methods::HOST_PRESENCE, Value::Null).await.unwrap();
        assert_eq!(v, json!({"idle_secs": 42}));
        // No fleet behind the source: nothing pushes.
        let v = r.call(methods::HOST_PUSH, Value::Null).await.unwrap();
        assert_eq!(v, json!({"enabled": false, "events": [], "devices": 0}));
        let v = r
            .call(
                methods::SESSIONS_START,
                json!({"prompt": "go", "repo": "app"}),
            )
            .await
            .unwrap();
        assert_eq!(v["session_id"], "new");
    }

    #[tokio::test]
    async fn bad_params_unknown_methods_missing_sessions_and_source_failures() {
        let r = rig(caps::ALL);
        r.src.set(vec![session("a", "working")]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        for (m, p) in [
            (methods::SESSIONS_GET, json!({"session_id": 5})),
            (methods::SESSIONS_GET, Value::Null),
            (
                methods::SESSIONS_REPLY,
                json!({"session_id": "a", "text": " "}),
            ),
            (methods::SESSIONS_START, json!({"prompt": "go"})),
            (
                methods::EVENTS_SUBSCRIBE,
                json!({"events": ["session.exploded"]}),
            ),
            (methods::EVENTS_SUBSCRIBE, json!({"events": []})),
            (methods::KV_SET, json!({"key": "", "value": 1})),
        ] {
            assert_eq!(
                r.code(m, p.clone()).await,
                Some(codes::INVALID_PARAMS),
                "{m} {p}"
            );
        }
        assert_eq!(
            r.code("sessions.explode", Value::Null).await,
            Some(codes::METHOD_NOT_FOUND)
        );
        assert_eq!(
            r.code(methods::SESSIONS_GET, json!({"session_id": "zz"}))
                .await,
            Some(codes::NOT_FOUND)
        );
        assert_eq!(
            r.code(methods::SESSIONS_PEEK, json!({"session_id": "missing"}))
                .await,
            Some(codes::NOT_FOUND)
        );
        let e = r
            .call(methods::SESSIONS_STOP, json!({"session_id": "broken"}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some(codes::SOURCE));
        assert!(e.to_string().contains("offline"), "{e}");
    }

    #[tokio::test]
    async fn kv_round_trips_and_reports_limits() {
        let r = rig(&[]);
        r.call(
            methods::KV_SET,
            json!({"key": "card:a", "value": {"ts": "1"}}),
        )
        .await
        .unwrap();
        let v = r
            .call(methods::KV_GET, json!({"key": "card:a"}))
            .await
            .unwrap();
        assert_eq!(v, json!({"value": {"ts": "1"}}));
        let v = r
            .call(methods::KV_GET, json!({"key": "nope"}))
            .await
            .unwrap();
        assert_eq!(v["value"], Value::Null);
        let v = r
            .call(methods::KV_LIST, json!({"prefix": "card:"}))
            .await
            .unwrap();
        assert_eq!(v, json!({"keys": ["card:a"]}));
        let big = "x".repeat(super::super::kv::MAX_VALUE + 1);
        assert_eq!(
            r.code(methods::KV_SET, json!({"key": "big", "value": big}))
                .await,
            Some(codes::LIMIT)
        );
        r.call(methods::KV_DELETE, json!({"key": "card:a"}))
            .await
            .unwrap();
        let v = r.call(methods::KV_LIST, Value::Null).await.unwrap();
        assert_eq!(v, json!({"keys": []}));
    }

    #[tokio::test]
    async fn only_configured_secrets_are_handed_out() {
        let r = rig(&[]);
        let v = r
            .call(methods::SECRETS_GET, json!({"name": "api_key"}))
            .await
            .unwrap();
        assert_eq!(v, json!({"value": "value-FAKE"}));
        assert_eq!(
            r.code(methods::SECRETS_GET, json!({"name": "other"})).await,
            Some(codes::NOT_FOUND)
        );
    }

    #[tokio::test]
    async fn subscriptions_get_a_baseline_then_matching_events_with_peeks() {
        let mut r = rig(&[caps::SESSIONS_READ, caps::SESSIONS_PEEK]);
        r.src.set(vec![session("a", "working")]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let v = r
            .call(
                methods::EVENTS_SUBSCRIBE,
                json!({"events": ["session.waiting", "session.finished"]}),
            )
            .await
            .unwrap();
        let base: SubscribeResult = serde_json::from_value(v).unwrap();
        assert_eq!(base.sessions.len(), 1);
        assert_eq!(base.machines[0].name, "mini-1");
        r.src.set(vec![session("a", "blocked")]);
        let e = r.event().await;
        assert_eq!(e.kind, "session.waiting");
        let peek = e.peek.expect("a peek with sessions:peek");
        assert_eq!(peek.last_text.as_deref(), Some("which one?"));
        // `changed` was filtered out; the next event is the finish.
        r.src.set(vec![session("a", "done")]);
        assert_eq!(r.event().await.kind, "session.finished");
        // Subscribing again replaces the filter.
        r.call(methods::EVENTS_SUBSCRIBE, json!({"events": ["*"]}))
            .await
            .unwrap();
        r.src.set(vec![]);
        assert_eq!(r.event().await.kind, "session.removed");
    }

    #[tokio::test]
    async fn waiting_events_carry_no_peek_without_the_capability() {
        let mut r = rig(&[caps::SESSIONS_READ]);
        r.call(
            methods::EVENTS_SUBSCRIBE,
            json!({"events": ["session.waiting"]}),
        )
        .await
        .unwrap();
        r.src.set(vec![session("a", "blocked")]);
        let e = r.event().await;
        assert_eq!(e.kind, "session.waiting");
        assert!(e.peek.is_none());
    }

    #[tokio::test]
    async fn log_notifications_land_masked_in_the_plugin_log() {
        let r = rig(&[]);
        r.plugin.notify(
            methods::LOG,
            &LogParams {
                level: "warn".into(),
                message: "token=FAKE and xoxb-FAKE".into(),
            },
        );
        // A call after the notification: answered only once the log line was handled.
        r.call(methods::KV_LIST, Value::Null).await.unwrap();
        let text = std::fs::read_to_string(&r.log).unwrap();
        assert!(text.contains("warn: token=*** and xoxb-***"), "{text}");
    }

    #[tokio::test]
    async fn initialize_checks_the_answered_protocol() {
        for (answer, want) in [
            (json!({"protocol": 1, "name": "demo", "version": "1"}), None),
            (
                json!({"protocol": 2, "name": "demo", "version": "1"}),
                Some("protocol 2"),
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            let c = ctx(d.path(), FakeSource::new(), &[caps::SESSIONS_READ]);
            let (h_io, p_io) = tokio::io::duplex(1 << 16);
            let (hr, hw) = tokio::io::split(h_io);
            let (pr, pw) = tokio::io::split(p_io);
            let (host, _host_in) = Peer::spawn(hr, hw);
            let (plugin, mut plugin_in) = Peer::spawn(pr, pw);
            let a = answer.clone();
            tokio::spawn(async move {
                if let Some(Inbound::Request { id, method, params }) = plugin_in.recv().await {
                    assert_eq!(method, "initialize");
                    let p: InitializeParams = serde_json::from_value(params).unwrap();
                    assert_eq!(p.protocol_versions, [1]);
                    assert_eq!(p.plugin.name, "demo");
                    assert_eq!(p.config["greeting"], "hi");
                    assert_eq!(p.granted, ["sessions:read"]);
                    plugin.respond(id, Ok(a));
                }
            });
            let r = initialize(&host, &c, Duration::from_secs(5)).await;
            match want {
                None => assert_eq!(r.unwrap().protocol, 1),
                Some(w) => match r {
                    Err(InitError::Protocol(m)) => assert!(m.contains(w), "{m}"),
                    other => panic!("{other:?}"),
                },
            }
        }
        // No answer: a plain failure (retried), not a configuration error.
        let d = tempfile::tempdir().unwrap();
        let c = ctx(d.path(), FakeSource::new(), &[]);
        let (h_io, _p_io) = tokio::io::duplex(1 << 16);
        let (hr, hw) = tokio::io::split(h_io);
        let (host, _in) = Peer::spawn(hr, hw);
        let r = initialize(&host, &c, Duration::from_millis(100)).await;
        assert!(matches!(r, Err(InitError::Failed(_))), "{r:?}");
    }
}
