//! Running plugins: one supervisor task per plugin (lock, manifest, grant, spawn, handshake,
//! restart with backoff, status file), and the [`Host`] that starts, stops and restarts them as
//! `config.toml` changes.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use pooltime_plugin::{methods, Peer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncWrite, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::watch;

use super::builtin::{self, Builtin};
use super::config::PluginEntry;
use super::conn::{self, ConnCtx, InitError, Services};
use super::hub::Hub;
use super::logfile::PluginLog;
use super::manifest::Manifest;
use crate::config::Paths;
use crate::fsutil::FileLock;

/// Supervision timings (the spec's values by default; tests shorten them).
#[derive(Clone, Debug)]
pub struct Timing {
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// Running this long resets the backoff.
    pub healthy_after: Duration,
    /// How often a plugin whose lock is held elsewhere tries again.
    pub lock_retry: Duration,
    pub init_timeout: Duration,
    /// How long the plugin has to answer `shutdown`.
    pub shutdown_wait: Duration,
    /// After `SIGTERM`, how long before `SIGKILL`.
    pub term_wait: Duration,
    /// How often the host re-reads `config.toml`.
    pub reload_every: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(300),
            healthy_after: Duration::from_secs(120),
            lock_retry: Duration::from_secs(5),
            init_timeout: conn::INIT_TIMEOUT,
            shutdown_wait: Duration::from_secs(5),
            term_wait: Duration::from_secs(5),
            reload_every: Duration::from_secs(5),
        }
    }
}

/// What every supervised plugin shares.
pub struct HostEnv {
    pub paths: Paths,
    pub hub: Arc<Hub>,
    pub services: Arc<dyn Services>,
    pub timing: Timing,
    /// The pooltime binary built-ins run from.
    pub exe: PathBuf,
    pub builtins: &'static [Builtin],
    /// Also print plugin log lines to stderr (`pooltime plugin run`).
    pub echo: bool,
}

/// `run/plugin-<name>.status.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    /// `starting`, `running`, `backoff`, `failed`, `waiting` or `stopped`.
    pub state: String,
    pub pid: Option<u32>,
    pub restarts: u32,
    pub last_error: Option<String>,
    /// Unix milliseconds the state began.
    pub since: u64,
}

impl Status {
    pub fn read(paths: &Paths, name: &str) -> Option<Status> {
        let b = std::fs::read(super::status_path(paths, name)).ok()?;
        serde_json::from_slice(&b).ok()
    }
}

fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    pid > 0 && unsafe { libc::kill(pid as i32, 0) } == 0
}

struct Reporter {
    path: PathBuf,
    status: Status,
    log: Arc<PluginLog>,
}

impl Reporter {
    fn set(&mut self, state: &str, pid: Option<u32>, error: Option<String>) {
        if self.status.state != state {
            self.status.since = super::now_ms();
        }
        self.status.state = state.into();
        self.status.pid = pid;
        if error.is_some() {
            self.status.last_error = error;
        }
        self.write();
    }

    fn write(&self) {
        if let Some(dir) = self.path.parent() {
            let _ = crate::fsutil::create_private_dir(dir);
        }
        if let Ok(b) = serde_json::to_vec_pretty(&self.status) {
            let _ = crate::fsutil::atomic_write_relaxed(&self.path, &b, 0o600);
        }
    }

    /// `waiting` is written only when no live process holds the plugin (the status file
    /// belongs to the instance that runs it).
    fn waiting(&mut self) {
        let other = Status::read_path(&self.path);
        let busy = other.is_some_and(|o| {
            o.state != "stopped" && o.state != "waiting" && o.pid.is_some_and(pid_alive)
        });
        if !busy {
            self.set("waiting", None, None);
        }
    }

    fn note(&self, msg: &str) {
        self.log.write("host", msg);
    }
}

impl Status {
    fn read_path(p: &std::path::Path) -> Option<Status> {
        serde_json::from_slice(&std::fs::read(p).ok()?).ok()
    }
}

/// The plugin's stdin, which the host can close while the connection still holds it.
#[derive(Clone)]
struct Stdin(Arc<Mutex<Option<ChildStdin>>>);

impl Stdin {
    fn close(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

impl AsyncWrite for Stdin {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.0.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(s) => Pin::new(s).poll_write(cx, buf),
            None => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.0.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(s) => Pin::new(s).poll_flush(cx),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.0.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(s) => Pin::new(s).poll_shutdown(cx),
            None => Poll::Ready(Ok(())),
        }
    }
}

/// Wait `d`; true when stopped meanwhile.
async fn sleep_or_stop(d: Duration, stop: &mut watch::Receiver<bool>) -> bool {
    if *stop.borrow() {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(d) => {}
        _ = stopped(stop) => return true,
    }
    let s = *stop.borrow();
    s
}

/// Resolves once `stop` turns true (or its sender is gone).
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

/// The manifest of plugin `name`: its directory's `plugin.toml`, or the built-in's.
pub fn resolve_manifest(
    env: &HostEnv,
    name: &str,
    entry: &PluginEntry,
) -> anyhow::Result<Manifest> {
    match &entry.path {
        Some(dir) => {
            let dir = expand(dir);
            let m = Manifest::load(&dir)?;
            if m.name != name {
                anyhow::bail!(
                    "{} names the plugin {:?}, but config.toml has it as {name:?}",
                    dir.join(super::manifest::FILE).display(),
                    m.name
                );
            }
            Ok(m)
        }
        None => {
            let b = builtin::find(env.builtins, name).ok_or_else(|| {
                anyhow::anyhow!(
                    "no built-in plugin {name:?}: set `path` to its directory (`pooltime plugin install DIR`)"
                )
            })?;
            let dir = super::data_dir(&env.paths, name);
            crate::fsutil::create_private_dir(&dir)?;
            Ok(b.manifest(&env.exe, &dir))
        }
    }
}

fn expand(p: &std::path::Path) -> PathBuf {
    match (
        p.to_str().and_then(|s| s.strip_prefix("~/")),
        crate::config::home_dir(),
    ) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => p.to_path_buf(),
    }
}

/// How one run of the plugin ended.
enum Ended {
    Stopped,
    /// A configuration error: no restart until the entry changes.
    Config(String),
    /// It exited or failed to start; restarted after the backoff.
    Exited(String),
}

/// The environment a plugin gets: only these variables (never the daemon's own, which may hold
/// the pool's keys).
const ENV_PASSED: &[&str] = &["PATH", "HOME", "USER", "LANG", "LC_ALL", "TMPDIR"];

fn command(m: &Manifest, name: &str) -> Command {
    let mut cmd = Command::new(&m.command[0]);
    cmd.args(&m.command[1..])
        .current_dir(&m.dir)
        .env_clear()
        .env("TERM", "dumb")
        .env("POOLTIME_PLUGIN", name)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // Its own process group: the daemon's group signals (the supervisor's upgrade signal)
        // must not reach it, and stopping it reaches its children too.
        .process_group(0)
        .kill_on_drop(true);
    for k in ENV_PASSED {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    cmd
}

fn signal_group(child: &Child, sig: i32) {
    if let Some(pid) = child.id() {
        // SAFETY: signalling the process group this child leads (it was spawned with its own).
        unsafe {
            libc::kill(-(pid as i32), sig);
        }
    }
}

/// `shutdown` (bounded), close stdin, `SIGTERM`, then `SIGKILL`.
async fn stop_child(peer: &Peer, stdin: &Stdin, child: &mut Child, t: &Timing, log: &PluginLog) {
    let _ = tokio::time::timeout(
        t.shutdown_wait,
        peer.call_raw(methods::SHUTDOWN, Value::Null),
    )
    .await;
    stdin.close();
    let grace = t.term_wait.min(Duration::from_secs(1));
    if tokio::time::timeout(grace, child.wait()).await.is_ok() {
        return;
    }
    signal_group(child, libc::SIGTERM);
    if tokio::time::timeout(t.term_wait, child.wait())
        .await
        .is_ok()
    {
        return;
    }
    log.write("host", "did not stop after SIGTERM; killing it");
    signal_group(child, libc::SIGKILL);
    let _ = child.kill().await;
}

fn exit_text(s: std::io::Result<std::process::ExitStatus>) -> String {
    match s {
        Ok(s) => format!("exited ({s})"),
        Err(e) => format!("could not be waited for: {e}"),
    }
}

async fn run_once(
    env: &Arc<HostEnv>,
    name: &str,
    entry: &PluginEntry,
    m: &Manifest,
    rep: &mut Reporter,
    stop: &mut watch::Receiver<bool>,
) -> Ended {
    let mut child = match command(m, name).spawn() {
        Ok(c) => c,
        Err(e) => return Ended::Exited(format!("cannot start {}: {e}", m.command[0])),
    };
    let pid = child.id();
    // The plugin leads its own process group: whatever it started dies with it, also when this
    // future is dropped (the host aborted) rather than run to its end.
    let _group = GroupKill(pid);
    rep.set("starting", pid, None);
    let stderr = child.stderr.take().map(|err| {
        let log = rep.log.clone();
        tokio::spawn(async move {
            let mut r = BufReader::new(err);
            while let Ok(Some(l)) = read_capped_line(&mut r, MAX_STDERR_LINE).await {
                log.write("stderr", &l);
            }
        })
    });
    let ended = serve_child(env, name, entry, rep, stop, &mut child, pid).await;
    // What the plugin printed last (a goodbye, the reason it crashed) is in its log before its
    // state says it ended. A grandchild still holding stderr can't hold the host up for long.
    if let Some(task) = stderr {
        let _ = tokio::time::timeout(STDERR_DRAIN, task).await;
    }
    ended
}

/// The part of [`run_once`] after spawning: handshake, serve, and stop or notice the exit.
#[allow(clippy::too_many_arguments)]
async fn serve_child(
    env: &Arc<HostEnv>,
    name: &str,
    entry: &PluginEntry,
    rep: &mut Reporter,
    stop: &mut watch::Receiver<bool>,
    child: &mut Child,
    pid: Option<u32>,
) -> Ended {
    let t = &env.timing;
    let (Some(out), Some(inp)) = (child.stdout.take(), child.stdin.take()) else {
        return Ended::Exited("no stdio pipes".into());
    };
    let stdin = Stdin(Arc::new(Mutex::new(Some(inp))));
    let (peer, inbound) = Peer::spawn(out, stdin.clone());
    let ctx = Arc::new(ConnCtx::new(
        name.to_owned(),
        entry.settings_json(),
        entry.grant.clone(),
        entry.secrets.clone(),
        env.hub.clone(),
        env.services.clone(),
        rep.log.clone(),
        super::plugin_dir(&env.paths, name),
        super::data_dir(&env.paths, name),
    ));
    if let Err(e) = crate::fsutil::create_private_dir(&ctx.data_dir) {
        return Ended::Config(format!("cannot create {}: {e}", ctx.data_dir.display()));
    }
    let init = tokio::select! {
        r = conn::initialize(&peer, &ctx, t.init_timeout) => r,
        _ = stopped(stop) => {
            stop_child(&peer, &stdin, child, t, &rep.log).await;
            return Ended::Stopped;
        }
    };
    match init {
        Ok(r) => {
            rep.set("running", pid, None);
            rep.note(&format!(
                "started {} {} (protocol {}, pid {})",
                r.name,
                r.version,
                r.protocol,
                pid.unwrap_or(0)
            ));
        }
        Err(e) => {
            stdin.close();
            // A plugin that died before answering: say how it ended.
            let exited = tokio::time::timeout(Duration::from_millis(300), child.wait()).await;
            signal_group(child, libc::SIGKILL);
            let _ = child.kill().await;
            return match (e, exited) {
                (InitError::Protocol(m), _) => Ended::Config(m),
                (InitError::Failed(_), Ok(st)) => {
                    Ended::Exited(format!("{} before answering initialize", exit_text(st)))
                }
                (InitError::Failed(m), Err(_)) => Ended::Exited(m),
            };
        }
    }
    let serving = conn::serve(ctx, peer.clone(), inbound);
    tokio::pin!(serving);
    tokio::select! {
        st = child.wait() => Ended::Exited(exit_text(st)),
        _ = &mut serving => {
            // It closed stdout: give it a moment to exit, then make sure it has.
            match tokio::time::timeout(t.term_wait, child.wait()).await {
                Ok(st) => Ended::Exited(exit_text(st)),
                Err(_) => {
                    signal_group(child, libc::SIGKILL);
                    let _ = child.kill().await;
                    Ended::Exited("closed its stdout".into())
                }
            }
        }
        _ = stopped(stop) => {
            stop_child(&peer, &stdin, child, t, &rep.log).await;
            Ended::Stopped
        }
    }
}

/// Supervise plugin `name` until `stop` turns true.
pub async fn supervise(
    env: Arc<HostEnv>,
    name: String,
    entry: PluginEntry,
    mut stop: watch::Receiver<bool>,
) {
    let log = Arc::new(PluginLog::new(super::log_path(&env.paths, &name), env.echo));
    let mut rep = Reporter {
        path: super::status_path(&env.paths, &name),
        status: Status::default(),
        log,
    };
    let lock_path = super::lock_path(&env.paths, &name);
    let _ = crate::fsutil::create_private_dir(&env.paths.run);
    let mut noted = false;
    let _lock = loop {
        match FileLock::try_acquire(&lock_path) {
            Ok(Some(l)) => break l,
            Ok(None) => {
                if !noted {
                    rep.note("another instance runs this plugin; waiting for it to stop");
                    noted = true;
                }
                rep.waiting();
            }
            Err(e) => {
                if !noted {
                    rep.note(&format!("cannot take {}: {e}", lock_path.display()));
                    noted = true;
                }
            }
        }
        if sleep_or_stop(env.timing.lock_retry, &mut stop).await {
            return;
        }
    };
    if let Err(msg) = check(&env, &name, &entry).await {
        return failed(&mut rep, msg, &mut stop).await;
    }
    let manifest = match resolve_manifest(&env, &name, &entry) {
        Ok(m) => m,
        Err(e) => return failed(&mut rep, format!("{e:#}"), &mut stop).await,
    };
    let missing = manifest.missing_from(&entry.grant);
    if !missing.is_empty() {
        let msg = format!(
            "plugin {name} asks for {} but was not granted {}: review it and run `pooltime plugin enable {name}` (or `install` again) to grant",
            manifest.capabilities.join(", "),
            missing.join(", ")
        );
        return failed(&mut rep, msg, &mut stop).await;
    }
    let mut backoff = env.timing.backoff_min;
    loop {
        let started = Instant::now();
        match run_once(&env, &name, &entry, &manifest, &mut rep, &mut stop).await {
            Ended::Stopped => {
                rep.note("stopped");
                rep.set("stopped", None, None);
                return;
            }
            Ended::Config(msg) => return failed(&mut rep, msg, &mut stop).await,
            Ended::Exited(msg) => {
                rep.status.restarts += 1;
                if started.elapsed() >= env.timing.healthy_after {
                    backoff = env.timing.backoff_min;
                }
                rep.note(&format!("{msg}; restarting in {}", fmt_duration(backoff)));
                rep.set("backoff", None, Some(msg));
                if sleep_or_stop(backoff, &mut stop).await {
                    rep.set("stopped", None, None);
                    return;
                }
                backoff = (backoff * 2).min(env.timing.backoff_max);
            }
        }
    }
}

fn fmt_duration(d: Duration) -> String {
    let ms = d.as_millis();
    match ms {
        0..=999 => format!("{ms}ms"),
        1000..=59_999 => format!("{}s", d.as_secs()),
        _ => format!("{}m{}s", d.as_secs() / 60, d.as_secs() % 60),
    }
}

/// Configuration checks before the first start: every secret resolves.
async fn check(_env: &HostEnv, name: &str, entry: &PluginEntry) -> Result<(), String> {
    for (s, r) in &entry.secrets {
        // Blocking (a file, or `security` with its own timeout): off the runtime's threads.
        let r = r.clone();
        let resolved = tokio::task::spawn_blocking(move || super::secrets::resolve(&r).map(drop))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| format!("{e:#}")));
        if let Err(e) = resolved {
            return Err(format!("plugins.{name}.secrets.{s}: {e}"));
        }
    }
    Ok(())
}

async fn failed(rep: &mut Reporter, msg: String, stop: &mut watch::Receiver<bool>) {
    rep.note(&format!("not started: {msg}"));
    rep.set("failed", None, Some(msg));
    stopped(stop).await;
}

/// A supervised plugin.
pub struct Running {
    pub entry: PluginEntry,
    stop: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Running {
    pub fn spawn(env: Arc<HostEnv>, name: String, entry: PluginEntry) -> Running {
        let (stop, rx) = watch::channel(false);
        let task = tokio::spawn(supervise(env, name, entry.clone(), rx));
        Running {
            entry,
            stop,
            task: Some(task),
        }
    }

    /// Stop it cleanly (bounded by the shutdown timings, then aborted).
    pub async fn stop(mut self, t: &Timing) {
        let _ = self.stop.send(true);
        if let Some(mut task) = self.task.take() {
            let bound = t.shutdown_wait + t.term_wait * 2 + Duration::from_secs(1);
            if tokio::time::timeout(bound, &mut task).await.is_err() {
                task.abort();
            }
        }
    }

    pub fn finished(&self) -> bool {
        self.task.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

/// The supervised plugins of one host, kept in line with the configured entries.
pub struct Host {
    env: Arc<HostEnv>,
    running: BTreeMap<String, Running>,
}

impl Host {
    pub fn new(env: Arc<HostEnv>) -> Host {
        Host {
            env,
            running: BTreeMap::new(),
        }
    }

    pub fn names(&self) -> Vec<String> {
        self.running.keys().cloned().collect()
    }

    /// Stop plugins no longer wanted or whose entry changed, start the new ones.
    pub async fn reconcile(&mut self, wanted: &BTreeMap<String, PluginEntry>) {
        let stale: Vec<String> = self
            .running
            .iter()
            .filter(|(n, r)| wanted.get(*n) != Some(&r.entry))
            .map(|(n, _)| n.clone())
            .collect();
        let stops = stale
            .iter()
            .filter_map(|n| self.running.remove(n))
            .map(|r| {
                let t = self.env.timing.clone();
                async move { r.stop(&t).await }
            });
        futures_util::future::join_all(stops).await;
        for (name, entry) in wanted {
            if !self.running.contains_key(name) {
                tracing::info!(plugin = %name, "starting plugin");
                self.running.insert(
                    name.clone(),
                    Running::spawn(self.env.clone(), name.clone(), entry.clone()),
                );
            }
        }
    }

    /// Stop every plugin cleanly.
    pub async fn shutdown(&mut self) {
        self.reconcile(&BTreeMap::new()).await;
    }
}

/// The enabled entries of `config.toml`.
pub fn wanted(cfg: &crate::config::Config) -> BTreeMap<String, PluginEntry> {
    cfg.plugins
        .enabled()
        .map(|(n, e)| (n.clone(), e.clone()))
        .collect()
}

/// `SIGKILL`s a plugin's process group when dropped.
struct GroupKill(Option<u32>);

impl Drop for GroupKill {
    fn drop(&mut self) {
        if let Some(pid) = self.0.filter(|p| *p > 1) {
            // SAFETY: plain kill(2) on the group this host created for the plugin.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}

/// How long a stopped or exited plugin's last stderr lines may take to reach its log.
const STDERR_DRAIN: Duration = Duration::from_secs(1);

/// Longest stderr line kept in the plugin log; the rest of a longer line is dropped.
const MAX_STDERR_LINE: usize = 8 << 10;

/// The next line (lossy UTF-8, newline removed), keeping at most `max` bytes of it; `None` at EOF.
async fn read_capped_line<R: tokio::io::AsyncBufRead + Unpin>(
    r: &mut R,
    max: usize,
) -> std::io::Result<Option<String>> {
    use tokio::io::AsyncBufReadExt;
    let mut line = Vec::new();
    let mut cut = false;
    let mut any = false;
    loop {
        let buf = r.fill_buf().await?;
        if buf.is_empty() {
            break;
        }
        any = true;
        let (chunk, used, done) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (&buf[..i], i + 1, true),
            None => (buf, buf.len(), false),
        };
        let room = max.saturating_sub(line.len());
        cut |= chunk.len() > room;
        line.extend_from_slice(&chunk[..chunk.len().min(room)]);
        r.consume(used);
        if done {
            break;
        }
    }
    if !any {
        return Ok(None);
    }
    let mut s = String::from_utf8_lossy(&line).into_owned();
    if cut {
        s.push_str(" …(cut)");
    }
    Ok(Some(s))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::plugins::hub::tests::FakeSource;
    use async_trait::async_trait;
    use std::os::unix::fs::PermissionsExt;

    struct NoServices;

    #[async_trait]
    impl Services for NoServices {
        async fn pool_status(&self) -> anyhow::Result<Value> {
            anyhow::bail!("no pool")
        }
        async fn idle_secs(&self) -> Option<u64> {
            None
        }
    }

    pub(crate) fn timing() -> Timing {
        Timing {
            backoff_min: Duration::from_millis(50),
            backoff_max: Duration::from_millis(400),
            healthy_after: Duration::from_secs(60),
            lock_retry: Duration::from_millis(50),
            init_timeout: Duration::from_secs(5),
            shutdown_wait: Duration::from_secs(2),
            term_wait: Duration::from_secs(1),
            reload_every: Duration::from_millis(50),
        }
    }

    fn env(home: &std::path::Path) -> Arc<HostEnv> {
        let paths = Paths::under(home);
        paths.ensure().unwrap();
        Arc::new(HostEnv {
            paths,
            hub: Hub::new(FakeSource::new()),
            services: Arc::new(NoServices),
            timing: timing(),
            exe: PathBuf::from("/nonexistent/pooltime"),
            builtins: builtin::builtins(),
            echo: false,
        })
    }

    /// A plugin directory with `plugin.toml` and a `run` shell script.
    pub(crate) fn plugin(
        root: &std::path::Path,
        name: &str,
        caps: &[&str],
        script: &str,
    ) -> PluginEntry {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let caps: Vec<String> = caps.iter().map(|c| format!("{c:?}")).collect();
        std::fs::write(
            dir.join("plugin.toml"),
            format!(
                "name = {name:?}\nversion = \"0.1.0\"\nprotocol = 1\ncommand = [\"./run\"]\ncapabilities = [{}]\n",
                caps.join(", ")
            ),
        )
        .unwrap();
        let run = dir.join("run");
        std::fs::write(&run, format!("#!/bin/sh\n{script}")).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
        PluginEntry {
            enabled: true,
            path: Some(dir),
            grant: vec!["sessions:read".into()],
            ..PluginEntry::default()
        }
    }

    /// A shell plugin that answers `initialize` (and `shutdown`), logs its env, then waits.
    pub(crate) const GOOD: &str = r#"read line
id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
printf '{"jsonrpc":"2.0","id":%s,"result":{"protocol":1,"name":"good","version":"0.1.0"}}\n' "$id"
echo "env: POOLTIME_PLUGIN=$POOLTIME_PLUGIN TERM=$TERM LEAK=${CARGO_MANIFEST_DIR:-none}" >&2
while read line; do
  case "$line" in
    *'"shutdown"'*)
      id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
      printf '{"jsonrpc":"2.0","id":%s,"result":null}\n' "$id"
      echo "bye" >&2
      exit 0;;
  esac
done
"#;

    async fn until(what: &str, mut f: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn status(env: &HostEnv, name: &str) -> Status {
        Status::read(&env.paths, name).unwrap_or_default()
    }

    fn log(env: &HostEnv, name: &str) -> String {
        std::fs::read_to_string(super::super::log_path(&env.paths, name)).unwrap_or_default()
    }

    /// The documented example plugin (Python) end to end: the host runs it, it subscribes, a
    /// session starts waiting on the fake source, the plugin gets the event with a peek, uses its
    /// KV store and logs, and stops on `shutdown`.
    #[tokio::test]
    async fn the_example_python_plugin_sees_a_waiting_session() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: no python3");
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(&d.path().join("home"));
        paths.ensure().unwrap();
        let source = FakeSource::new();
        source.set(vec![crate::plugins::hub::tests::session("s1", "working")]);
        let env = Arc::new(HostEnv {
            paths,
            hub: Hub::new(source.clone()),
            services: Arc::new(NoServices),
            timing: timing(),
            exe: PathBuf::from("/nonexistent/pooltime"),
            builtins: builtin::builtins(),
            echo: false,
        });
        let example =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/plugins/session-log");
        let entry = PluginEntry {
            enabled: true,
            path: Some(example),
            grant: vec!["sessions:read".into(), "sessions:peek".into()],
            ..PluginEntry::default()
        };
        let r = Running::spawn(env.clone(), "session-log".into(), entry);
        until("running", || status(&env, "session-log").state == "running").await;
        until("subscribed", || {
            log(&env, "session-log").contains("watching 1 sessions")
        })
        .await;
        let mut waiting = crate::plugins::hub::tests::session("s1", "blocked");
        waiting.name = "fix-login".into();
        waiting.needs = Some("which file?".into());
        source.set(vec![waiting]);
        let events = super::super::data_dir(&env.paths, "session-log").join("events.jsonl");
        until("the event line", || {
            std::fs::read_to_string(&events).is_ok_and(|t| t.contains("session.waiting"))
        })
        .await;
        let line: Value = serde_json::from_str(
            std::fs::read_to_string(&events)
                .unwrap()
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(line["machine"], "mini-1");
        assert_eq!(line["session"], "fix-login");
        assert_eq!(
            line["asks"], "which file?",
            "no open question: falls back to needs"
        );
        assert_eq!(line["seen"], 1, "kept in its KV store");
        until("its log line", || {
            log(&env, "session-log").contains("session.waiting: mini-1/fix-login")
        })
        .await;
        r.stop(&env.timing).await;
        assert_eq!(status(&env, "session-log").state, "stopped");
    }

    #[tokio::test]
    async fn dropping_the_host_kills_what_the_plugin_started() {
        let d = tempfile::tempdir().unwrap();
        let env = env(&d.path().join("home"));
        let pidfile = d.path().join("grandchild.pid");
        let script = format!("sleep 300 &\necho $! > {}\n{GOOD}", pidfile.display());
        let entry = plugin(d.path(), "spawner", &["sessions:read"], &script);
        let r = Running::spawn(env.clone(), "spawner".into(), entry);
        until("running", || status(&env, "spawner").state == "running").await;
        let grandchild: u32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(pid_alive(grandchild));
        drop(r);
        until("the grandchild is gone", || !pid_alive(grandchild)).await;
    }

    #[tokio::test]
    async fn stderr_lines_are_capped() {
        let data = format!("short\n{}\nlast", "x".repeat(100));
        let mut r = tokio::io::BufReader::new(data.as_bytes());
        assert_eq!(
            read_capped_line(&mut r, 10).await.unwrap().unwrap(),
            "short"
        );
        assert_eq!(
            read_capped_line(&mut r, 10).await.unwrap().unwrap(),
            "xxxxxxxxxx …(cut)"
        );
        assert_eq!(read_capped_line(&mut r, 10).await.unwrap().unwrap(), "last");
        assert_eq!(read_capped_line(&mut r, 10).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_good_plugin_runs_with_a_clean_environment_and_stops_cleanly() {
        let d = tempfile::tempdir().unwrap();
        let env = env(&d.path().join("home"));
        let entry = plugin(d.path(), "good", &["sessions:read"], GOOD);
        let r = Running::spawn(env.clone(), "good".into(), entry);
        until("running", || status(&env, "good").state == "running").await;
        until("its stderr", || log(&env, "good").contains("env:")).await;
        let l = log(&env, "good");
        assert!(
            l.contains("POOLTIME_PLUGIN=good TERM=dumb LEAK=none"),
            "{l}"
        );
        let pid = status(&env, "good").pid.unwrap();
        r.stop(&env.timing).await;
        let st = status(&env, "good");
        assert_eq!(st.state, "stopped");
        assert!(log(&env, "good").contains("bye"), "answered shutdown");
        until("the plugin process is gone", || !pid_alive(pid)).await;
    }

    #[tokio::test]
    async fn a_plugin_that_exits_at_once_is_restarted_with_growing_backoff() {
        let d = tempfile::tempdir().unwrap();
        let env = env(&d.path().join("home"));
        let entry = plugin(d.path(), "crash", &[], "echo boom >&2\nexit 3\n");
        let started = Instant::now();
        let r = Running::spawn(env.clone(), "crash".into(), entry);
        until("four restarts", || status(&env, "crash").restarts >= 4).await;
        // 50 + 100 + 200 ms of backoff at least between the first and fourth exit.
        assert!(started.elapsed() >= Duration::from_millis(350));
        let st = status(&env, "crash");
        assert_eq!(st.state, "backoff");
        assert!(st.last_error.unwrap().contains("exit"), "exit status kept");
        let l = log(&env, "crash");
        assert!(l.contains("stderr: boom"), "{l}");
        assert!(l.contains("restarting in 50ms"), "{l}");
        assert!(l.contains("restarting in 100ms"), "{l}");
        assert!(l.contains("restarting in 200ms"), "{l}");
        r.stop(&env.timing).await;
        assert_eq!(status(&env, "crash").state, "stopped");
    }

    #[tokio::test]
    async fn a_manifest_asking_more_than_its_grant_fails_without_starting() {
        let d = tempfile::tempdir().unwrap();
        let env = env(&d.path().join("home"));
        let marker = d.path().join("ran");
        let entry = plugin(
            d.path(),
            "greedy",
            &["sessions:read", "sessions:control"],
            &format!("touch {}\n", marker.display()),
        );
        let r = Running::spawn(env.clone(), "greedy".into(), entry);
        until("failed", || status(&env, "greedy").state == "failed").await;
        let st = status(&env, "greedy");
        assert!(st.last_error.unwrap().contains("sessions:control"));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!marker.exists(), "never started");
        assert_eq!(status(&env, "greedy").restarts, 0);
        r.stop(&env.timing).await;
    }

    #[tokio::test]
    async fn protocol_mismatch_and_bad_manifests_are_configuration_errors() {
        let d = tempfile::tempdir().unwrap();
        let env = env(&d.path().join("home"));
        let wrong = GOOD.replace(r#""protocol":1"#, r#""protocol":9"#);
        let entry = plugin(d.path(), "old", &[], &wrong);
        let r = Running::spawn(env.clone(), "old".into(), entry);
        until("failed", || status(&env, "old").state == "failed").await;
        assert!(status(&env, "old")
            .last_error
            .unwrap()
            .contains("protocol 9"));
        r.stop(&env.timing).await;

        let mut entry = plugin(d.path(), "named", &[], GOOD);
        entry.path = Some(d.path().join("old"));
        let r = Running::spawn(env.clone(), "named".into(), entry);
        until("failed", || status(&env, "named").state == "failed").await;
        assert!(status(&env, "named")
            .last_error
            .unwrap()
            .contains("names the plugin"));
        r.stop(&env.timing).await;

        let entry = PluginEntry {
            enabled: true,
            ..PluginEntry::default()
        };
        let r = Running::spawn(env.clone(), "nobuiltin".into(), entry);
        until("failed", || status(&env, "nobuiltin").state == "failed").await;
        assert!(status(&env, "nobuiltin")
            .last_error
            .unwrap()
            .contains("no built-in"));
        r.stop(&env.timing).await;
    }

    #[tokio::test]
    async fn one_instance_per_plugin_the_second_waits_for_the_lock() {
        let d = tempfile::tempdir().unwrap();
        let env = env(&d.path().join("home"));
        let entry = plugin(d.path(), "solo", &[], GOOD);
        let first = Running::spawn(env.clone(), "solo".into(), entry.clone());
        until("running", || status(&env, "solo").state == "running").await;
        let pid = status(&env, "solo").pid;
        let second = Running::spawn(env.clone(), "solo".into(), entry);
        tokio::time::sleep(Duration::from_millis(300)).await;
        // The second did not start, and left the first one's status alone.
        assert_eq!(status(&env, "solo").pid, pid);
        assert_eq!(status(&env, "solo").state, "running");
        assert!(log(&env, "solo").contains("another instance runs this plugin"));
        first.stop(&env.timing).await;
        until("the second takes over", || {
            let s = status(&env, "solo");
            s.state == "running" && s.pid != pid
        })
        .await;
        second.stop(&env.timing).await;
    }

    #[tokio::test]
    async fn the_host_follows_the_configured_entries() {
        let d = tempfile::tempdir().unwrap();
        let env = env(&d.path().join("home"));
        let mut host = Host::new(env.clone());
        let a = plugin(d.path(), "a", &[], GOOD);
        let b = plugin(d.path(), "b", &[], GOOD);
        host.reconcile(&BTreeMap::from([
            ("a".into(), a.clone()),
            ("b".into(), b.clone()),
        ]))
        .await;
        until("both running", || {
            status(&env, "a").state == "running" && status(&env, "b").state == "running"
        })
        .await;
        let pid_a = status(&env, "a").pid;
        // b removed, a's settings changed: b stops, a restarts.
        let mut a2 = a.clone();
        a2.settings.insert("x".into(), toml::Value::Integer(1));
        host.reconcile(&BTreeMap::from([("a".into(), a2.clone())]))
            .await;
        assert_eq!(status(&env, "b").state, "stopped");
        until("a restarted", || {
            let s = status(&env, "a");
            s.state == "running" && s.pid != pid_a
        })
        .await;
        assert_eq!(host.names(), ["a"]);
        // Unchanged: left alone.
        let pid = status(&env, "a").pid;
        host.reconcile(&BTreeMap::from([("a".into(), a2)])).await;
        assert_eq!(status(&env, "a").pid, pid);
        host.shutdown().await;
        assert_eq!(status(&env, "a").state, "stopped");
    }
}
