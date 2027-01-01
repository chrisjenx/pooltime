//! The peer manager: keeps one stand-in child (`pooltime agent peer`) per remote session the
//! server's `Peers` snapshot lists, in the profile it belongs to, and one per sleeping session of
//! this machine ([`sleeping`]), which Claude Code itself lists no more. A message to a sleeping
//! session wakes it. See the design specs: fleet-peers' "Agent: peer manager" and
//! wake-sleeping-sessions.

use std::collections::VecDeque;
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{bail, Context};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, Mutex, Notify};
use tokio::time::Instant;

pub use crate::fleet::claude::actions::Woken;
use crate::fleet::peers::entry::LiveEntry;
use crate::fleet::peers::entry::{
    display_name, marked_entries, proc_start, read_live, read_live_any_socket, remove_files,
    socket_under_cc_socks, template_from, EntryTemplate, MIN_CLAUDE_VERSION, PEER_PROTOCOL,
};
use crate::fleet::peers::line;
use crate::fleet::peers::standin::{sock_dir_or, FromChild, ToChild, FALLBACK_SOCK_DIR};
use crate::fleet::proto::{Command, PeerEntry, RemotePeer, SessionInfo, FOLDER_GONE, PEER_ASLEEP};

/// `(profile, machine, session_id)` of a session that has a stand-in here: a remote one, or a
/// sleeping one of this machine.
pub type StandInKey = (String, String, String);

/// Spawns stand-in children; the real one runs `<current_exe> agent peer …` with piped stdio,
/// process_group(0); tests use a fake that runs `standin::run` on in-memory pipes.
#[async_trait]
pub trait Spawner: Send + Sync {
    /// Start a child, send it `init` and wait for its `ready`.
    async fn spawn(
        &self,
        sessions_dir: &Path,
        sock_dir: &Path,
        init: ToChild,
    ) -> anyhow::Result<ChildHandle>;
}

/// Starts a sleeping session of this machine again, for a message to it.
#[async_trait]
pub trait Waker: Send + Sync {
    /// The session, starting unless it runs already: keep it until the message is written.
    /// `None` when there is nothing here to wake (no such session, or a move has it stopped).
    /// With `unless_stopped` it fails for one that somebody stopped.
    async fn wake(
        &self,
        profile: &str,
        session_id: &str,
        unless_stopped: bool,
    ) -> anyhow::Result<Option<Woken>>;
}

/// A started child: its pid and socket (from `ready`), commands in, events out. Dropping `tx`
/// closes the child's stdin, which stops it; `events` closes when the child is gone.
pub struct ChildHandle {
    pub pid: u32,
    pub socket: PathBuf,
    pub tx: mpsc::Sender<ToChild>,
    pub events: mpsc::Receiver<FromChild>,
}

/// Stand-ins per profile, at most.
pub const MAX_PER_PROFILE: usize = 64;
/// How long a stand-in outlives its session's absence from the snapshot: a restarting remote
/// session briefly loses its entry but keeps its session id, and so keeps its stand-in.
pub const REMOVAL_GRACE: Duration = Duration::from_secs(15);
/// How long a new child has to say `ready`.
const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// Per-child command and event queues.
const CHILD_QUEUE: usize = 64;
/// How long a stopped child has to go before it gets SIGTERM.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// Spawns run at most this many at a time.
const SPAWN_CONCURRENCY: usize = 8;
/// A key whose spawn failed waits this long before the next try, doubling up to the max.
const SPAWN_BACKOFF: Duration = Duration::from_secs(30);
const SPAWN_BACKOFF_MAX: Duration = Duration::from_secs(300);
/// A child that dies sooner than this after it was ready counts as a failed spawn.
const CRASH_WINDOW: Duration = Duration::from_secs(10);
/// The manager-wide event queue `next_event` reads.
const EVENT_QUEUE: usize = 256;
/// The route answers within 75 s; past this, a send counts as unconfirmed.
const RELAY_TIMEOUT: Duration = Duration::from_secs(80);
/// After "unknown sender": ask for a report, wait this long, retry once.
const UNKNOWN_SENDER_RETRY: Duration = Duration::from_secs(3);
/// After "unknown target" or "unreachable": wait this long before each retry (the target
/// dedupes on msg_id, so a retry never delivers twice). A timeout is never retried.
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(15)];
/// At most one failure notice per (sender session, stand-in, kind of failure) this often; the
/// next one counts the failures in between.
pub const NOTICE_WINDOW: Duration = Duration::from_secs(30);
/// How long an idle notice record (and its count of unreported failures) is kept.
const NOTICE_KEEP: Duration = Duration::from_secs(600);
/// How long a `PeerDeliver` waits for its target to have a live entry (a restarting session).
pub const TARGET_WAIT: Duration = Duration::from_secs(20);
const TARGET_POLL: Duration = Duration::from_millis(500);
/// How long a delivery to a sleeping target may take until the target is up. A message from
/// another machine: with the sender's stand-in ([`READY_TIMEOUT`]) and the write
/// ([`DELIVER_WAIT`]) after it, still inside the 75 s the server waits for an answer.
const WAKE_WAIT: Duration = Duration::from_secs(45);
/// One from this machine: nobody waits for an answer, so a slow start gets its time.
const WAKE_WAIT_HERE: Duration = Duration::from_secs(150);
/// How a delivery error says that trying again may work: the server answers 404 to it, which the
/// sender's machine retries.
const NOT_RUNNING: &str = "session is not running";
const STILL_STARTING: &str = "session is not running yet (it is still starting)";
/// The sender [`PeerManager::tell`]'s messages go out as; no session has this id.
const NOTICES: &str = "pooltime-notices";
/// Delivered msg_ids remembered, at most this many for at most this long.
const SEEN_MAX: usize = 1024;
const SEEN_TTL: Duration = Duration::from_secs(600);
/// How long a stand-in has to answer a `deliver` (it gives up on the socket after 5 s).
const DELIVER_WAIT: Duration = Duration::from_secs(10);

async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, m: &ToChild) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(m).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    w.write_all(&bytes).await?;
    w.flush().await
}

/// The child's stdout, one `FromChild` per line, into `tx` until EOF.
async fn read_events<R: AsyncBufRead + Unpin>(mut r: R, tx: mpsc::Sender<FromChild>) {
    let mut line = Vec::new();
    loop {
        line.clear();
        match r.read_until(b'\n', &mut line).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                tracing::debug!("peer manager: reading a stand-in's output failed: {e}");
                break;
            }
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<FromChild>(&line) {
            Ok(m) => {
                if tx.send(m).await.is_err() {
                    break;
                }
            }
            Err(e) => tracing::warn!("peer manager: unreadable stand-in output: {e}"),
        }
    }
}

/// Send `init`, wait for `ready`, then pump commands to `stdin` and events from `stdout`.
/// Shared by the real spawner and the tests' in-process one.
pub(crate) async fn attach<W, R>(stdin: W, stdout: R, init: &ToChild) -> anyhow::Result<ChildHandle>
where
    W: AsyncWrite + Unpin + Send + 'static,
    R: AsyncBufRead + Unpin + Send + 'static,
{
    let mut stdin = stdin;
    write_msg(&mut stdin, init)
        .await
        .context("send init to the stand-in")?;
    let (ev_tx, mut events) = mpsc::channel(CHILD_QUEUE);
    tokio::spawn(read_events(stdout, ev_tx));
    let (pid, socket) = match tokio::time::timeout(READY_TIMEOUT, events.recv()).await {
        Ok(Some(FromChild::Ready { pid, socket })) => (pid, socket),
        Ok(Some(_)) => bail!("the stand-in spoke before it was ready"),
        Ok(None) => bail!("the stand-in exited before it was ready"),
        Err(_) => bail!(
            "the stand-in was not ready within {} s",
            READY_TIMEOUT.as_secs()
        ),
    };
    let (tx, mut rx) = mpsc::channel::<ToChild>(CHILD_QUEUE);
    tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if let Err(e) = write_msg(&mut stdin, &m).await {
                tracing::debug!("peer manager: writing to stand-in {pid} failed: {e}");
                break;
            }
        }
        // Dropping stdin closes it, which stops the child.
    });
    Ok(ChildHandle {
        pid,
        socket,
        tx,
        events,
    })
}

/// The real spawner: `<current_exe> agent peer --sessions-dir D --sock-dir S`.
pub struct ProcessSpawner {
    exe: PathBuf,
}

/// The `pooltime` whose `agent peer` stand-ins run, in a process that isn't it.
static EXE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

impl ProcessSpawner {
    pub fn new() -> anyhow::Result<Self> {
        let exe = match EXE.get() {
            Some(exe) => exe.clone(),
            None => std::env::current_exe().context("find the pooltime binary")?,
        };
        Ok(ProcessSpawner { exe })
    }

    /// Run stand-ins with `exe`: for the integration tests, whose agents run in the test's process.
    #[doc(hidden)]
    pub fn run_with(exe: PathBuf) {
        let _ = EXE.set(exe);
    }
}

#[async_trait]
impl Spawner for ProcessSpawner {
    async fn spawn(
        &self,
        sessions_dir: &Path,
        sock_dir: &Path,
        init: ToChild,
    ) -> anyhow::Result<ChildHandle> {
        let mut child = tokio::process::Command::new(&self.exe)
            .arg("agent")
            .arg("peer")
            .arg("--sessions-dir")
            .arg(sessions_dir)
            .arg("--sock-dir")
            .arg(sock_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own process group, so signals for the agent's group don't reach it. Not
            // kill_on_drop: it stops when its stdin closes (the agent exiting included) and
            // cleans up after itself.
            .process_group(0)
            .spawn()
            .context("start a stand-in")?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.start_kill();
            bail!("the stand-in's pipes are missing");
        };
        let os_pid = child.id().unwrap_or(0);
        // Drained so the child never blocks on a full stderr pipe.
        tokio::spawn(async move {
            let mut r = BufReader::new(stderr);
            let mut line = Vec::new();
            loop {
                line.clear();
                match r.read_until(b'\n', &mut line).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let text = String::from_utf8_lossy(&line);
                        let text = text.trim_end();
                        if !text.is_empty() {
                            tracing::warn!("stand-in {os_pid}: {text}");
                        }
                    }
                }
            }
        });
        let attached = attach(stdin, BufReader::new(stdout), &init).await;
        if attached.is_err() {
            let _ = child.start_kill();
        }
        // Reap it whenever it exits.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        attached
    }
}

/// One served profile with peers on.
#[derive(Clone, Debug)]
pub struct PeerProfile {
    pub id: String,
    pub sessions_dir: PathBuf,
}

struct Child {
    pid: u32,
    socket: PathBuf,
    sessions_dir: PathBuf,
    tx: mpsc::Sender<ToChild>,
    remote: RemotePeer,
    /// Whether its shown name ends in ` (<machine>)`: its session has no name, or [`collided`].
    suffix: bool,
    /// Its name clashed with another session's here at some point. Stays set for the child's
    /// life (a name that changes back and forth would confuse the sessions addressing it).
    collided: bool,
    /// When the snapshot first lacked this session (reset when it's back).
    missing_since: Option<Instant>,
    /// When it said `ready` (real time).
    started: Instant,
    /// Set by its forwarder once its events closed (it is gone), before `child_gone` runs.
    exited: Arc<AtomicBool>,
    /// Unique per spawned child (pids repeat): events carry it, so a replaced child's late
    /// events are told apart.
    serial: u64,
    /// `deliver` requests waiting for the child's `delivered`, completed by its forwarder.
    pending: Pending,
}

/// Serialises deliveries to one target.
type TargetLock = Arc<Mutex<()>>;

type Pending = Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<(), String>>>>>;

/// What a message needs of a registered child, cloned out of the registry.
#[derive(Clone)]
struct ChildRef {
    socket: PathBuf,
    /// Its shown name ([`display_name`]).
    name: String,
    /// The session it stands for as notices name it: `"<remote name> on <machine>"`.
    target: String,
    tx: mpsc::Sender<ToChild>,
    pending: Pending,
    exited: Arc<AtomicBool>,
}

impl Child {
    fn handle(&self) -> ChildRef {
        ChildRef {
            socket: self.socket.clone(),
            name: display_name(&self.remote.entry, &self.remote.machine, self.suffix),
            target: target_label(&self.remote),
            tx: self.tx.clone(),
            pending: self.pending.clone(),
            exited: self.exited.clone(),
        }
    }
}

/// `"<remote name> on <machine>"`, how a failure notice names a target (always with its
/// machine, whatever the stand-in's shown name).
fn target_label(p: &RemotePeer) -> String {
    format!(
        "{} on {}",
        display_name(&p.entry, &p.machine, false),
        p.machine
    )
}

/// A session name as names are compared (trimmed, any case); None when it has none.
fn name_key(name: &str) -> Option<String> {
    let n = name.trim();
    (!n.is_empty()).then(|| n.to_lowercase())
}

/// How many stand-ins in the profile show a name: those of live sessions, and all of them.
#[derive(Default)]
struct Shown {
    live: HashMap<String, usize>,
    all: HashMap<String, usize>,
}

impl Shown {
    fn count<'a>(entries: impl Iterator<Item = &'a PeerEntry>) -> Shown {
        let mut out = Shown::default();
        for e in entries {
            let Some(n) = name_key(&e.name) else { continue };
            if !is_asleep(e) {
                *out.live.entry(n.clone()).or_default() += 1;
            }
            *out.all.entry(n).or_default() += 1;
        }
        out
    }
}

fn is_asleep(e: &PeerEntry) -> bool {
    e.status == PEER_ASLEEP
}

/// Whether `e`'s name clashes: it is also a live local session's (`local`) or is shown by
/// more than one stand-in in the profile (`e` is counted in `shown`). A sleeping session never
/// takes a live one's name from it: only the sleeping one clashes. A nameless session never
/// clashes (it shows its machine anyway).
fn collides(e: &PeerEntry, local: &HashSet<String>, shown: &Shown) -> bool {
    let shown = if is_asleep(e) {
        &shown.all
    } else {
        &shown.live
    };
    name_key(&e.name).is_some_and(|n| local.contains(&n) || shown.get(&n).copied().unwrap_or(0) > 1)
}

/// Whether a stand-in for `e` shows its machine: its session has no name, or its name clashed
/// (now or, `collided`, earlier in the stand-in's life).
fn shows_machine(e: &PeerEntry, collided: bool) -> bool {
    collided || name_key(&e.name).is_none()
}

/// (profile, to_session, msg_id) of a delivered message.
type SeenKey = (String, String, String);

/// Delivered msg_ids: LRU of [`SEEN_MAX`], each kept [`SEEN_TTL`].
#[derive(Default)]
struct Seen {
    order: VecDeque<(SeenKey, Instant)>,
    set: HashSet<SeenKey>,
}

impl Seen {
    fn prune(&mut self, now: Instant) {
        while let Some((k, at)) = self.order.front() {
            if self.order.len() > SEEN_MAX || now.saturating_duration_since(*at) >= SEEN_TTL {
                self.set.remove(k);
                self.order.pop_front();
            } else {
                break;
            }
        }
    }

    fn contains(&mut self, k: &SeenKey, now: Instant) -> bool {
        self.prune(now);
        self.set.contains(k)
    }

    fn insert(&mut self, k: SeenKey, now: Instant) {
        if self.set.insert(k.clone()) {
            self.order.push_back((k, now));
        }
        self.prune(now);
    }
}

/// Ask `child` to stop: `stop`, then its stdin closes (`tx` dropped); it removes its own files.
/// Its pid stays recorded until its events close; one still running after [`STOP_TIMEOUT`]
/// gets SIGTERM.
fn stop_child(shared: &Arc<Shared>, reg: &mut Registry, child: Child) {
    let _ = child.tx.try_send(ToChild::Stop {});
    let id = (child.sessions_dir, child.pid);
    reg.stopping.insert(id.clone());
    let shared = Arc::downgrade(shared);
    tokio::spawn(async move {
        tokio::time::sleep(STOP_TIMEOUT).await;
        let Some(shared) = shared.upgrade() else {
            return;
        };
        if !shared.registry.lock().await.stopping.contains(&id) {
            return;
        }
        let pid = id.1;
        let command = if signallable(pid) {
            tokio::task::spawn_blocking(move || command_of(pid))
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        if command.as_deref().is_some_and(is_peer_command) {
            tracing::warn!("peer manager: stand-in {pid} ignored stop; sending SIGTERM");
            sigterm(pid);
        } else {
            // Not running (or not ours any more): nothing will report it gone.
            let mut reg = shared.registry.lock().await;
            if reg.stopping.remove(&id) {
                shared.sync_pids(&reg, false);
            }
        }
    });
}

/// When a key whose spawn failed may be tried again.
struct Backoff {
    retry_at: Instant,
    delay: Duration,
}

#[derive(Default)]
struct Registry {
    children: HashMap<StandInKey, Child>,
    /// Stopped children not gone yet: (sessions dir, pid).
    stopping: HashSet<(PathBuf, u32)>,
    failures: HashMap<StandInKey, Backoff>,
    /// The last snapshot, re-applied by `tick`.
    last: Option<Vec<RemotePeer>>,
    /// Session ids that get no stand-in until then (a moved session about to start here).
    held_off: HashMap<String, Instant>,
}

impl Registry {
    fn pids(&self) -> HashSet<u32> {
        self.children
            .values()
            .map(|c| c.pid)
            .chain(self.stopping.iter().map(|s| s.1))
            .collect()
    }

    fn count(&self, profile: &str) -> usize {
        self.children.keys().filter(|k| k.0 == profile).count()
    }

    fn failed(&mut self, key: &StandInKey, now: Instant) {
        let delay = self
            .failures
            .get(key)
            .map_or(SPAWN_BACKOFF, |b| (b.delay * 2).min(SPAWN_BACKOFF_MAX));
        self.failures.insert(
            key.clone(),
            Backoff {
                retry_at: now + delay,
                delay,
            },
        );
    }

    fn backing_off(&self, key: &StandInKey, now: Instant) -> bool {
        self.failures.get(key).is_some_and(|b| now < b.retry_at)
    }
}

/// A spawn planned under the registry lock and run outside it.
struct SpawnWork {
    key: StandInKey,
    profile: PeerProfile,
    sock_dir: PathBuf,
    peer: RemotePeer,
    template: EntryTemplate,
    /// Its name clashes ([`collides`]).
    collided: bool,
}

struct Shared {
    state_file: PathBuf,
    registry: Mutex<Registry>,
    /// Mirror of the registry's pids, for the synchronous readers.
    pids: StdMutex<HashSet<u32>>,
    rev: StdMutex<Option<String>>,
}

impl Shared {
    /// Bring the pid mirror and the state file in step with the registry.
    fn sync_pids(&self, reg: &Registry, force_write: bool) {
        let now = reg.pids();
        let mut mirror = self.pids.lock().unwrap_or_else(|e| e.into_inner());
        if force_write || *mirror != now {
            if let Err(e) = write_state(&self.state_file, &now) {
                tracing::warn!("peer manager: could not write the peers state file: {e:#}");
            }
        }
        *mirror = now;
    }

    /// A child's events closed: it is gone. Drop it from the registry if it is still the one
    /// there, and remove whatever files and socket it left that no live child uses.
    async fn child_gone(&self, key: &StandInKey, pid: u32, sessions_dir: &Path, socket: &Path) {
        let mut reg = self.registry.lock().await;
        if reg.children.get(key).is_some_and(|c| c.pid == pid) {
            tracing::warn!(
                "peer manager: stand-in {pid} for a session on {} exited; it will be respawned",
                key.1
            );
            if let Some(child) = reg.children.remove(key) {
                if child.started.elapsed() < CRASH_WINDOW {
                    reg.failed(key, Instant::now());
                } else {
                    reg.failures.remove(key);
                }
            }
        }
        reg.stopping.remove(&(sessions_dir.to_path_buf(), pid));
        self.sync_pids(&reg, false);
        if !reg
            .children
            .values()
            .any(|c| c.pid == pid && c.sessions_dir == sessions_dir)
        {
            remove_files(sessions_dir, pid);
        }
        if !reg.children.values().any(|c| c.socket == socket) {
            remove_socket(socket);
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct StateFile {
    #[serde(default)]
    pids: Vec<u32>,
}

fn write_state(path: &Path, pids: &HashSet<u32>) -> anyhow::Result<()> {
    let mut pids: Vec<u32> = pids.iter().copied().collect();
    pids.sort_unstable();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).context("create the fleet dir")?;
    }
    let bytes = serde_json::to_vec(&StateFile { pids })?;
    crate::fsutil::atomic_write_relaxed(path, &bytes, 0o600).context("write peers.json")?;
    Ok(())
}

fn read_state(path: &Path) -> HashSet<u32> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<StateFile>(&b).ok())
        .map(|s| s.pids.into_iter().collect())
        .unwrap_or_default()
}

/// Remove `path` if it is a socket. Best effort.
fn remove_socket(path: &Path) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
        let _ = std::fs::remove_file(path);
    }
}

/// `ps -o command= -p PID`; None when it isn't running.
fn command_of(pid: u32) -> Option<String> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// A pid worth signalling: a real process id, not us.
fn signallable(pid: u32) -> bool {
    pid > 1 && pid <= i32::MAX as u32 && pid != std::process::id()
}

/// `ps -o command=` of a stand-in: `…/pooltime agent peer …`, split on whitespace (a binary
/// path with spaces is not recognised).
fn is_peer_command(command: &str) -> bool {
    let argv: Vec<&str> = command.split_whitespace().collect();
    argv.len() >= 3
        && argv[0].rsplit('/').next() == Some("pooltime")
        && argv[1] == "agent"
        && argv[2] == "peer"
}

fn sigterm(pid: u32) {
    // SAFETY: plain kill(2) on a single positive pid (checked by `signallable`).
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
}

fn key_of(p: &RemotePeer) -> StandInKey {
    (
        p.entry.profile.clone(),
        p.machine.clone(),
        p.entry.session_id.clone(),
    )
}

fn local_proc_start(pid: u32) -> Option<String> {
    proc_start(pid).ok()
}

/// The stand-ins a running agent recorded in its `peers.json` that are still alive (for
/// `agent doctor`, from another process).
pub fn running_standins(state_file: &Path) -> HashSet<u32> {
    read_state(state_file)
        .into_iter()
        .filter(|&p| signallable(p) && command_of(p).as_deref().is_some_and(is_peer_command))
        .collect()
}

/// The live real entries of a sessions dir as the version gate sees them (any socket dir),
/// leaving out `standins` (for `agent doctor`).
pub fn gate_entries(sessions_dir: &Path, standins: &HashSet<u32>) -> Vec<LiveEntry> {
    read_live_any_socket(sessions_dir, standins, &local_proc_start)
}

/// Whether a profile may have peers: its Claude Code is at least 2.1.353 and every live real
/// entry (if any) speaks `peerProtocol` 1 with its socket in a `cc-socks` dir. Err says why not.
pub fn peers_gate(profile_cc_version: Option<&str>, live: &[LiveEntry]) -> Result<(), String> {
    use crate::version::Version;
    let Some(v) = profile_cc_version else {
        return Err("Claude Code's version is unknown".into());
    };
    let (Some(have), Some(min)) = (Version::parse(v), Version::parse(MIN_CLAUDE_VERSION)) else {
        return Err(format!("Claude Code version {v} is not understood"));
    };
    if have < min {
        return Err(format!(
            "Claude Code {v} is older than {MIN_CLAUDE_VERSION}"
        ));
    }
    if let Some(l) = live.iter().find(|l| l.peer_protocol != Some(PEER_PROTOCOL)) {
        return Err(match l.peer_protocol {
            Some(p) => format!("a live session speaks peer protocol {p}, not {PEER_PROTOCOL}"),
            None => "a live session has no peer protocol".into(),
        });
    }
    if live.iter().any(|l| !socket_under_cc_socks(&l.socket)) {
        return Err("a live session's socket is not in a cc-socks dir".into());
    }
    Ok(())
}

/// Keeps the stand-in children in step with the server's `Peers` snapshots. All state is behind
/// internal locks: share it as `Arc<PeerManager>`.
///
/// Child events (everything after `ready`) come out of [`PeerManager::next_event`], which the
/// agent must keep reading: a full queue stalls the children's output.
pub struct PeerManager {
    profiles: Vec<PeerProfile>,
    spawner: Arc<dyn Spawner>,
    grace: Duration,
    fallback_sock_dir: PathBuf,
    shared: Arc<Shared>,
    events_tx: mpsc::Sender<(StandInKey, u64, FromChild)>,
    events_rx: Mutex<mpsc::Receiver<(StandInKey, u64, FromChild)>>,
    /// One apply, tick or on-demand spawn at a time: no key spawned twice, `rev` never goes
    /// backwards.
    reconciling: Mutex<()>,
    next_serial: AtomicU64,
    next_deliver_id: AtomicU64,
    /// Failure notices per (sender session, stand-in key, kind of failure).
    notices: StdMutex<HashMap<NoticeKey, NoticeState>>,
    /// Waits before each retry of an "unknown target" or "unreachable" relay.
    retry_delays: Vec<Duration>,
    unknown_sender_retry: Duration,
    seen: StdMutex<Seen>,
    /// One delivery at a time per (profile, to_session), in arrival order (tokio's mutex is
    /// fair).
    targets: StdMutex<HashMap<(String, String), TargetLock>>,
    report_wanted: Arc<Notify>,
    /// Profiles that passed the version gate last ([`PeerManager::refresh_gate`]); None until
    /// it first runs, when no profile is on.
    active: StdMutex<Option<HashSet<String>>>,
    /// This machine's name; empty in a manager without [`PeerManager::with_waker`].
    machine: String,
    waker: Option<Arc<dyn Waker>>,
    /// This machine's sleeping sessions as of the last report ([`PeerManager::gate_and_export`]).
    asleep: StdMutex<Vec<PeerEntry>>,
}

impl PeerManager {
    /// `state_file` is `<fleet dir>/peers.json`.
    pub fn new(profiles: Vec<PeerProfile>, spawner: Arc<dyn Spawner>, state_file: PathBuf) -> Self {
        let (events_tx, events_rx) = mpsc::channel(EVENT_QUEUE);
        PeerManager {
            profiles,
            spawner,
            grace: REMOVAL_GRACE,
            fallback_sock_dir: PathBuf::from(FALLBACK_SOCK_DIR),
            shared: Arc::new(Shared {
                state_file,
                registry: Mutex::new(Registry::default()),
                pids: StdMutex::new(HashSet::new()),
                rev: StdMutex::new(None),
            }),
            events_tx,
            events_rx: Mutex::new(events_rx),
            reconciling: Mutex::new(()),
            next_serial: AtomicU64::new(1),
            next_deliver_id: AtomicU64::new(1),
            notices: StdMutex::new(HashMap::new()),
            retry_delays: RETRY_DELAYS.to_vec(),
            unknown_sender_retry: UNKNOWN_SENDER_RETRY,
            seen: StdMutex::new(Seen::default()),
            targets: StdMutex::new(HashMap::new()),
            report_wanted: Arc::new(Notify::new()),
            active: StdMutex::new(None),
            machine: String::new(),
            waker: None,
            asleep: StdMutex::new(Vec::new()),
        }
    }

    /// Sleeping sessions of this machine (`machine`) get stand-ins here and are woken by a
    /// message, through `waker`.
    pub fn with_waker(mut self, machine: &str, waker: Arc<dyn Waker>) -> Self {
        self.machine = machine.to_owned();
        self.waker = Some(waker);
        self
    }

    /// Whether `machine` (of a stand-in's key) is this one: the stand-in is a sleeping session's.
    fn is_here(&self, machine: &str) -> bool {
        !self.machine.is_empty() && self.machine == machine
    }

    /// The snapshot's `peers` and this machine's sleeping sessions.
    fn with_asleep(&self, peers: &[RemotePeer]) -> Vec<RemotePeer> {
        let mut all = peers.to_vec();
        if !self.machine.is_empty() {
            let asleep = self.asleep.lock().unwrap_or_else(|e| e.into_inner());
            all.extend(asleep.iter().map(|e| RemotePeer {
                machine: self.machine.clone(),
                entry: e.clone(),
            }));
        }
        all
    }

    /// Where stand-in sockets go in a profile with no live real session (default
    /// `/tmp/cc-socks`, as Claude Code's own).
    pub fn with_fallback_sock_dir(mut self, dir: PathBuf) -> Self {
        self.fallback_sock_dir = dir;
        self
    }

    /// Other waits between relay retries ([`RETRY_DELAYS`] and the unknown-sender retry), for
    /// tests.
    #[cfg(test)]
    pub(crate) fn with_retry_delays(
        mut self,
        delays: Vec<Duration>,
        unknown_sender: Duration,
    ) -> Self {
        self.retry_delays = delays;
        self.unknown_sender_retry = unknown_sender;
        self
    }

    /// Every profile it was made with (gated off or not).
    pub fn profiles(&self) -> &[PeerProfile] {
        &self.profiles
    }

    fn is_active(&self, id: &str) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|a| a.contains(id))
    }

    /// Every profile on, as if each had passed the gate (tests that are not about the gate).
    #[cfg(test)]
    pub(crate) fn with_gate_open(self) -> Self {
        let all = self.profiles.iter().map(|p| p.id.clone()).collect();
        *self.active.lock().unwrap_or_else(|e| e.into_inner()) = Some(all);
        self
    }

    /// Whether the version gate has run at least once.
    pub fn gate_ran(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// Whether profile `id` passed the version gate at its last run (false before it first
    /// runs): what writing into the profile waits for.
    pub fn gate_passed(&self, id: &str) -> bool {
        self.is_active(id)
    }

    /// The profiles that passed the gate last (none before it first runs).
    fn active_profiles(&self) -> Vec<&PeerProfile> {
        self.profiles
            .iter()
            .filter(|p| self.is_active(&p.id))
            .collect()
    }

    /// Whether any profile passed the gate last.
    pub fn any_active(&self) -> bool {
        !self.active_profiles().is_empty()
    }

    /// Run [`peers_gate`] for each profile with its Claude Code version (`versions` by profile
    /// id; a missing one is unknown) and its live real entries, and keep only the passing
    /// profiles on: a gated-off profile's stand-ins stop at the next apply or tick, it exports
    /// nothing and takes no messages. Runs `ps`: call it off the async threads.
    pub fn refresh_gate(
        &self,
        versions: &HashMap<String, Option<String>>,
    ) -> Vec<(String, Result<(), String>)> {
        self.gate(versions)
            .into_iter()
            .map(|(p, r, _)| (p.id.clone(), r))
            .collect()
    }

    /// [`PeerManager::refresh_gate`], then the passing profiles' live sessions (what
    /// [`PeerManager::export`] gives), reading each profile's entries once, and the sleeping ones
    /// among `rows` (the machine's listing), which get stand-ins here at the next tick. None when
    /// no profile passes. Runs `ps`: call it off the async threads.
    pub fn gate_and_export(
        &self,
        versions: &HashMap<String, Option<String>>,
        rows: &[SessionInfo],
    ) -> Option<Vec<PeerEntry>> {
        let mut any = false;
        let mut out = Vec::new();
        let mut asleep = Vec::new();
        let before = self
            .asleep
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for (p, r, live) in self.gate(versions) {
            if r.is_ok() {
                any = true;
                // Without a waker a message to one would go nowhere.
                if self.waker.is_some() {
                    asleep.extend(sleeping(p, rows, &live, &before));
                }
                // Passing means every socket is in a cc-socks dir: `live` is what `read_live`
                // would give.
                out.extend(live.into_iter().map(|l| peer_entry(&p.id, l)));
            }
        }
        out.extend(asleep.iter().cloned());
        *self.asleep.lock().unwrap_or_else(|e| e.into_inner()) = asleep;
        any.then_some(out)
    }

    fn gate(
        &self,
        versions: &HashMap<String, Option<String>>,
    ) -> Vec<(&PeerProfile, Result<(), String>, Vec<LiveEntry>)> {
        let skip = self.standin_pids();
        let results: Vec<(&PeerProfile, Result<(), String>, Vec<LiveEntry>)> = self
            .profiles
            .iter()
            .map(|p| {
                let live = read_live_any_socket(&p.sessions_dir, &skip, &local_proc_start);
                let version = versions.get(&p.id).cloned().flatten();
                (p, peers_gate(version.as_deref(), &live), live)
            })
            .collect();
        let on: HashSet<String> = results
            .iter()
            .filter(|(_, r, _)| r.is_ok())
            .map(|(p, _, _)| p.id.clone())
            .collect();
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        for (p, r, _) in &results {
            let id = &p.id;
            // Before the first run a profile is neither: say which way it went.
            let was = active.as_ref().map(|a| a.contains(id));
            match r {
                Err(why) if was != Some(false) => {
                    tracing::info!("peers off for profile {id}: {why}")
                }
                Ok(()) if was != Some(true) => tracing::info!("peers on for profile {id}"),
                _ => {}
            }
        }
        *active = Some(on);
        results
    }

    /// Before anything spawns: SIGTERM leftover `pooltime agent peer` processes (pids from the
    /// state file or marked entries, checked with `ps -o command=`), then remove their entries,
    /// keys and sockets. An unmarked entry whose recorded pid is now some other live process is
    /// left alone (pid reuse). Returns how many entries were removed.
    pub async fn cleanup_on_start(&self) -> anyhow::Result<usize> {
        let reg = self.shared.registry.lock().await;
        let live_children = reg.pids();
        let recorded = read_state(&self.shared.state_file);
        let mut handled: HashSet<u32> = HashSet::new();
        let mut removed = 0;
        for profile in &self.profiles {
            let dir = &profile.sessions_dir;
            let mut targets: Vec<(u32, PathBuf, bool)> = marked_entries(dir)
                .into_iter()
                .map(|(pid, path)| (pid, path, true))
                .collect();
            for &pid in &recorded {
                let path = dir.join(format!("{pid}.json"));
                if path.exists() && !targets.iter().any(|t| t.0 == pid) {
                    targets.push((pid, path, false));
                }
            }
            for (pid, path, marked) in targets {
                if live_children.contains(&pid) {
                    continue;
                }
                let command = if signallable(pid) {
                    command_of(pid)
                } else {
                    None
                };
                let ours = command.as_deref().is_some_and(is_peer_command);
                if !marked && command.is_some() && !ours {
                    continue;
                }
                if ours {
                    sigterm(pid);
                }
                handled.insert(pid);
                let socket = std::fs::read(&path)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .and_then(|v| {
                        v.get("messagingSocketPath")
                            .and_then(Value::as_str)
                            .map(PathBuf::from)
                    });
                remove_files(dir, pid);
                if let Some(socket) = socket {
                    remove_socket(&socket);
                }
                removed += 1;
            }
        }
        // Recorded children whose entry is already gone.
        for pid in recorded {
            if handled.contains(&pid) || live_children.contains(&pid) || !signallable(pid) {
                continue;
            }
            if command_of(pid).as_deref().is_some_and(is_peer_command) {
                sigterm(pid);
            }
        }
        self.shared.sync_pids(&reg, true);
        Ok(removed)
    }

    /// Apply a `Peers` snapshot at `now`: spawn missing (cap 64/profile, newest `started_at`
    /// first, skipping ids that are live local sessions), Update changed name/status, stop ones
    /// missing for ≥ 15 s. A stand-in whose session id turns up as a live local session stops at
    /// once. Always returns Ok: spawn failures are logged and the key backs off (30 s doubling
    /// to 5 min); [`PeerManager::tick`] retries it. Spawns run outside the registry lock.
    pub async fn apply(&self, rev: &str, peers: &[RemotePeer], now: Instant) -> anyhow::Result<()> {
        let _one = self.reconciling.lock().await;
        self.shared.registry.lock().await.last = Some(peers.to_vec());
        self.reconcile(peers, now).await;
        *self.shared.rev.lock().unwrap_or_else(|e| e.into_inner()) = Some(rev.to_string());
        Ok(())
    }

    /// Re-apply the last snapshot at `now`: runs out removal graces, respawns children that
    /// died or failed to start (after their backoff), and stops stand-ins of sessions that are
    /// now local. Call it every few seconds. Before the first `apply` (the server not reached
    /// yet, or with nothing to say) only this machine's sleeping sessions have stand-ins.
    pub async fn tick(&self, now: Instant) {
        let _one = self.reconciling.lock().await;
        let peers = {
            let reg = self.shared.registry.lock().await;
            match &reg.last {
                Some(p) => p.clone(),
                None if reg.children.is_empty() && self.with_asleep(&[]).is_empty() => return,
                None => Vec::new(),
            }
        };
        self.reconcile(&peers, now).await;
    }

    /// Read the served profiles' live sessions off the async threads (it runs `ps`) and without
    /// the registry lock, plan under the lock, spawn outside it (a few at a time), then insert
    /// what is still wanted.
    async fn reconcile(&self, peers: &[RemotePeer], now: Instant) {
        let Some(lives) = self.read_lives().await else {
            return;
        };
        let peers = self.with_asleep(peers);
        let work = {
            let mut reg = self.shared.registry.lock().await;
            self.plan(&mut reg, &peers, now, &lives)
        };
        if work.is_empty() {
            return;
        }
        // Each child is settled as soon as its spawn ends, so one that dies right away is seen.
        let mut spawns = futures_util::stream::iter(work)
            .map(|w| async move {
                let r = self.spawn_child(&w).await;
                (w, r)
            })
            .buffer_unordered(SPAWN_CONCURRENCY);
        while let Some((w, r)) = spawns.next().await {
            let mut reg = self.shared.registry.lock().await;
            match r {
                Ok(child) if child.exited.load(Ordering::SeqCst) => {
                    // Gone before it was registered: `child_gone` cleans up its files.
                    tracing::warn!(
                        "peer manager: stand-in {} for a session on {} exited at once",
                        child.pid,
                        w.key.1
                    );
                    reg.failed(&w.key, Instant::now());
                }
                Ok(child) => {
                    let wanted = peers.iter().any(|p| key_of(p) == w.key);
                    if wanted
                        && !reg.children.contains_key(&w.key)
                        && reg.count(&w.profile.id) < MAX_PER_PROFILE
                    {
                        // Backoff resets only once it outlives the crash window.
                        reg.children.insert(w.key, child);
                    } else {
                        stop_child(&self.shared, &mut reg, child);
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "peer manager: could not start a stand-in for a session on {}: {e:#}",
                        w.key.1
                    );
                    reg.failed(&w.key, now);
                }
            }
            self.shared.sync_pids(&reg, false);
        }
    }

    /// The profiles that passed the gate, each with its live real sessions (leaving out the
    /// stand-ins, which are also marked). Runs `ps` on a blocking thread; None if that failed.
    async fn read_lives(&self) -> Option<Vec<(PeerProfile, Vec<LiveEntry>)>> {
        let active: Vec<PeerProfile> = self.active_profiles().into_iter().cloned().collect();
        let skip = self.standin_pids();
        tokio::task::spawn_blocking(move || {
            active
                .into_iter()
                .map(|p| {
                    let live = read_live(&p.sessions_dir, &skip, &local_proc_start);
                    (p, live)
                })
                .collect()
        })
        .await
        .inspect_err(|e| tracing::warn!("peer manager: could not read live sessions: {e}"))
        .ok()
    }

    /// Stops and updates now; returns the spawns to run. `lives` is [`PeerManager::read_lives`].
    fn plan(
        &self,
        reg: &mut Registry,
        peers: &[RemotePeer],
        now: Instant,
        lives: &[(PeerProfile, Vec<LiveEntry>)],
    ) -> Vec<SpawnWork> {
        let mut work = Vec::new();
        let listed: HashSet<StandInKey> = peers.iter().map(key_of).collect();
        reg.failures.retain(|k, _| listed.contains(k));
        let wall = Instant::now();
        reg.held_off.retain(|_, until| wall < *until);
        let held_off: HashSet<String> = reg.held_off.keys().cloned().collect();
        for (profile, live) in lives {
            let local: HashSet<&str> = live.iter().map(|l| l.session_id.as_str()).collect();
            // A session of this machine that woke since the last report, whatever id it runs
            // under now.
            let woke = |p: &RemotePeer| {
                self.is_here(&p.machine)
                    && !p.entry.job_id.is_empty()
                    && live.iter().any(|l| l.job_id == p.entry.job_id)
            };

            let mut wanted: Vec<&RemotePeer> = peers
                .iter()
                .filter(|p| {
                    p.entry.profile == profile.id
                        && !p.entry.session_id.is_empty()
                        && !local.contains(p.entry.session_id.as_str())
                        && !woke(p)
                        && !held_off.contains(&p.entry.session_id)
                })
                .collect();
            // Sleeping sessions last: they give way when there are too many.
            wanted.sort_by(|a, b| {
                is_asleep(&a.entry)
                    .cmp(&is_asleep(&b.entry))
                    .then_with(|| b.entry.started_at.cmp(&a.entry.started_at))
                    .then_with(|| a.entry.session_id.cmp(&b.entry.session_id))
                    .then_with(|| a.machine.cmp(&b.machine))
            });
            // One per session: the snapshot can list a moved session on both machines until
            // the one it left reports again. The newest start wins.
            let mut seen = HashSet::new();
            wanted.retain(|p| seen.insert(p.entry.session_id.clone()));
            wanted.truncate(MAX_PER_PROFILE);
            let by_key: HashMap<StandInKey, &RemotePeer> =
                wanted.iter().map(|p| (key_of(p), *p)).collect();
            // A stand-in whose session is now wanted under another key (it moved machines) is the
            // same session: it never clashes with its successor's name, and it goes at once when
            // the other key's entry started later (one session, one entry). An older or equal
            // one (a stale listing) waits out the removal grace as usual.
            let by_id: HashMap<&str, &RemotePeer> = wanted
                .iter()
                .map(|p| (p.entry.session_id.as_str(), *p))
                .collect();
            let elsewhere =
                |k: &StandInKey| !by_key.contains_key(k) && by_id.contains_key(k.2.as_str());
            // Names this profile's sessions will see: live local sessions', and the stand-ins'
            // (the wanted ones and any still in their removal grace).
            let local_names: HashSet<String> =
                live.iter().filter_map(|l| name_key(&l.name)).collect();
            let lingering = reg.children.iter().filter(|(k, _)| {
                k.0 == profile.id
                    && !by_key.contains_key(*k)
                    && !elsewhere(k)
                    && !local.contains(k.2.as_str())
                    && !held_off.contains(&k.2)
            });
            let shown = Shown::count(
                wanted
                    .iter()
                    .map(|p| &p.entry)
                    .chain(lingering.map(|(_, c)| &c.remote.entry)),
            );
            let clashes = |e: &PeerEntry| collides(e, &local_names, &shown);

            let existing: Vec<StandInKey> = reg
                .children
                .keys()
                .filter(|k| k.0 == profile.id)
                .cloned()
                .collect();
            for key in existing {
                let stop = {
                    let Some(child) = reg.children.get_mut(&key) else {
                        continue;
                    };
                    let moved = elsewhere(&key)
                        && by_id
                            .get(key.2.as_str())
                            .is_some_and(|p| p.entry.started_at > child.remote.entry.started_at);
                    if local.contains(key.2.as_str())
                        || woke(&child.remote)
                        || held_off.contains(&key.2)
                        || moved
                        // Still listed, but a live session needs its place now.
                        || (is_asleep(&child.remote.entry)
                            && wanted.len() >= MAX_PER_PROFILE
                            && !by_key.contains_key(&key))
                    {
                        true
                    } else if let Some(p) = by_key.get(&key) {
                        child.missing_since = None;
                        let collided = child.collided || clashes(&p.entry);
                        let suffix = shows_machine(&p.entry, collided);
                        let (was, now) = (&child.remote.entry, &p.entry);
                        if was.name != now.name
                            || was.status != now.status
                            || suffix != child.suffix
                        {
                            let update = ToChild::Update {
                                name: now.name.clone(),
                                status: now.status.clone(),
                                suffix,
                            };
                            match child.tx.try_send(update) {
                                Ok(()) => {
                                    child.remote = (*p).clone();
                                    child.suffix = suffix;
                                    child.collided = collided;
                                }
                                Err(e) => tracing::warn!(
                                    "peer manager: could not update stand-in {}: {e}",
                                    child.pid
                                ),
                            }
                        }
                        false
                    } else {
                        let since = *child.missing_since.get_or_insert(now);
                        now.saturating_duration_since(since) >= self.grace
                    }
                };
                if stop {
                    if let Some(child) = reg.children.remove(&key) {
                        stop_child(&self.shared, reg, child);
                    }
                }
            }

            let mut count = reg.count(&profile.id);
            let mut sock_dir: Option<PathBuf> = None;
            let template = template_from(live);
            for p in &wanted {
                if count >= MAX_PER_PROFILE {
                    break;
                }
                let key = key_of(p);
                if reg.children.contains_key(&key) || reg.backing_off(&key, now) {
                    continue;
                }
                let dir = match &sock_dir {
                    Some(d) => d.clone(),
                    None => match sock_dir_or(live, &self.fallback_sock_dir) {
                        Ok(d) => sock_dir.insert(d).clone(),
                        Err(e) => {
                            tracing::warn!(
                                "peer manager: no socket dir for profile {}: {e:#}",
                                profile.id
                            );
                            break;
                        }
                    },
                };
                work.push(SpawnWork {
                    key,
                    profile: profile.clone(),
                    sock_dir: dir,
                    peer: (*p).clone(),
                    template: template.clone(),
                    collided: clashes(&p.entry),
                });
                count += 1;
            }
        }
        // Children of profiles no longer served or gated off.
        let served: HashSet<&str> = lives.iter().map(|(p, _)| p.id.as_str()).collect();
        let stray: Vec<StandInKey> = reg
            .children
            .keys()
            .filter(|k| !served.contains(k.0.as_str()))
            .cloned()
            .collect();
        for key in stray {
            if let Some(child) = reg.children.remove(&key) {
                stop_child(&self.shared, reg, child);
            }
        }
        self.shared.sync_pids(reg, false);
        work
    }

    async fn spawn_child(&self, w: &SpawnWork) -> anyhow::Result<Child> {
        let (profile, key, p) = (&w.profile, &w.key, &w.peer);
        let init = ToChild::Init {
            machine: p.machine.clone(),
            remote: p.entry.clone(),
            template: w.template.clone(),
            suffix: shows_machine(&p.entry, w.collided),
            alias: self.is_here(&p.machine),
        };
        let ChildHandle {
            pid,
            socket,
            tx,
            mut events,
        } = self
            .spawner
            .spawn(&profile.sessions_dir, &w.sock_dir, init)
            .await?;
        let forward = self.events_tx.clone();
        let shared = Arc::downgrade(&self.shared);
        let (k, dir, sock) = (key.clone(), profile.sessions_dir.clone(), socket.clone());
        let exited = Arc::new(AtomicBool::new(false));
        let flag = exited.clone();
        let serial = self.next_serial.fetch_add(1, Ordering::SeqCst);
        let pending: Pending = Arc::default();
        let waiting = pending.clone();
        tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                match ev {
                    // Answers go straight to the waiting `deliver`, never through the event
                    // queue (whose reader may be that `deliver`'s caller).
                    FromChild::Delivered { id, ok, error } => {
                        let waiter = waiting
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&id);
                        if let Some(w) = waiter {
                            let _ = w.send(if ok {
                                Ok(())
                            } else {
                                Err(error.unwrap_or_else(|| "delivery failed".into()))
                            });
                        }
                    }
                    FromChild::Ready { .. } => {}
                    // Never blocks: a stalled reader must not hold up `delivered` answers.
                    ev @ FromChild::Inbound { .. } => {
                        match forward.try_send((k.clone(), serial, ev)) {
                            Ok(()) => {}
                            Err(mpsc::error::TrySendError::Full(_)) => tracing::warn!(
                                "peer manager: event queue full; dropped a line for a session on {}",
                                k.1
                            ),
                            Err(mpsc::error::TrySendError::Closed(_)) => return,
                        }
                    }
                }
            }
            flag.store(true, Ordering::SeqCst);
            // Waiting `deliver`s see the stand-in gone.
            waiting.lock().unwrap_or_else(|e| e.into_inner()).clear();
            if let Some(shared) = shared.upgrade() {
                shared.child_gone(&k, pid, &dir, &sock).await;
            }
        });
        Ok(Child {
            pid,
            socket,
            sessions_dir: profile.sessions_dir.clone(),
            tx,
            remote: p.clone(),
            suffix: shows_machine(&p.entry, w.collided),
            collided: w.collided,
            missing_since: None,
            started: Instant::now(),
            exited,
            serial,
            pending,
        })
    }

    /// The `rev` of the last applied snapshot; None until the first (so the first report after
    /// a start asks for one).
    pub fn applied_rev(&self) -> Option<String> {
        self.shared
            .rev
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Make sure no stand-in here stands for `session_id` (a session moved here, about to be
    /// resumed: Claude Code must not see another live entry with its id): stop any, make none
    /// for `hold`, and wait up to `wait` for the stopped ones to go; entry files they leave are
    /// removed. How many were stopped.
    pub async fn release_session(&self, session_id: &str, hold: Duration, wait: Duration) -> usize {
        let stopped: Vec<(PathBuf, u32)> = {
            let _one = self.reconciling.lock().await;
            let mut reg = self.shared.registry.lock().await;
            reg.held_off
                .insert(session_id.to_owned(), Instant::now() + hold);
            let keys: Vec<StandInKey> = reg
                .children
                .keys()
                .filter(|k| k.2 == session_id)
                .cloned()
                .collect();
            let mut out = Vec::new();
            for key in keys {
                if let Some(child) = reg.children.remove(&key) {
                    out.push((child.sessions_dir.clone(), child.pid));
                    stop_child(&self.shared, &mut reg, child);
                }
            }
            self.shared.sync_pids(&reg, false);
            out
        };
        if stopped.is_empty() {
            return 0;
        }
        let deadline = Instant::now() + wait;
        loop {
            let gone = {
                let reg = self.shared.registry.lock().await;
                !stopped.iter().any(|s| reg.stopping.contains(s))
            };
            if gone || Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let reg = self.shared.registry.lock().await;
        for (dir, pid) in &stopped {
            if !reg
                .children
                .values()
                .any(|c| c.pid == *pid && c.sessions_dir == *dir)
            {
                remove_files(dir, *pid);
            }
        }
        stopped.len()
    }

    /// End a [`PeerManager::release_session`] hold early: the session moved away from here, so
    /// a stand-in for it on its new machine is wanted at once.
    pub async fn unhold(&self, session_id: &str) {
        let mut reg = self.shared.registry.lock().await;
        reg.held_off.remove(session_id);
        // A stand-in that died meanwhile (its job removed under it, say) waits no backoff.
        reg.failures.retain(|k, _| k.2 != session_id);
    }

    /// Pids of the running stand-ins.
    pub fn standin_pids(&self) -> HashSet<u32> {
        self.shared
            .pids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Keys of the running stand-ins, sorted.
    pub async fn standins(&self) -> Vec<StandInKey> {
        let reg = self.shared.registry.lock().await;
        let mut keys: Vec<StandInKey> = reg.children.keys().cloned().collect();
        keys.sort();
        keys
    }

    /// The next `inbound` from a child, with its stand-in's key. Only the child currently
    /// registered for the key counts: a stopped or replaced child's late lines are dropped
    /// (as are lines a child got in the moment between its `ready` and its registration), except
    /// those for a sleeping session of this machine: its stand-in goes as soon as it woke, and
    /// what still came in is for it.
    /// `delivered` answers never come out here. One reader at a time; children that exit are
    /// cleaned up without the reader's help.
    pub async fn next_event(&self) -> Option<(StandInKey, FromChild)> {
        let mut rx = self.events_rx.lock().await;
        loop {
            let (key, serial, ev) = rx.recv().await?;
            let current = self
                .shared
                .registry
                .lock()
                .await
                .children
                .get(&key)
                .is_some_and(|c| c.serial == serial);
            if current || self.is_here(&key.1) {
                return Some((key, ev));
            }
            tracing::debug!(
                "peer manager: dropped a line from a stand-in that is no longer registered"
            );
        }
    }

    /// Live real entries per profile, minus stand-ins (for the report).
    pub fn export(&self) -> Vec<PeerEntry> {
        let skip = self.standin_pids();
        self.active_profiles()
            .into_iter()
            .flat_map(|p| {
                read_live(&p.sessions_dir, &skip, &local_proc_start)
                    .into_iter()
                    .map(|l| peer_entry(&p.id, l))
            })
            .collect()
    }
}

/// So long a session that was started may say `failed` from before.
const FAILED_FOR: Duration = Duration::from_secs(5);

/// Why job `job`, started again at `since_ms` or later, failed since then; `None` when it didn't.
fn start_failure(p: &PeerProfile, job: &str, since_ms: u64) -> Option<String> {
    let config_dir = p.sessions_dir.parent()?;
    let j = crate::fleet::claude::state::read(config_dir, job)?;
    (j.state.as_deref() == Some("failed") && j.updated_at.is_some_and(|at| at >= since_ms)).then(
        || {
            let why = j.detail.unwrap_or_default();
            let why: String = why.trim().chars().take(200).collect();
            if why.is_empty() {
                "it gave no reason".into()
            } else {
                why
            }
        },
    )
}

/// A background session listed without a process counts as asleep only this long after it
/// started: one just started, or just restarted, is listed before its process is.
const STARTING_MS: u64 = 15_000;

/// The sleeping sessions of profile `p` among `rows` (this machine's listing), as peers: the
/// background ones with no process, which a message can wake. Not one that runs after all
/// (`live`), nor one being moved away. One that is being started stays listed until it is up if it
/// slept at the last report (`before`): its senders still need its stand-ins. Otherwise it ran a
/// moment ago, and is about to again.
fn sleeping(
    p: &PeerProfile,
    rows: &[SessionInfo],
    live: &[LiveEntry],
    before: &[PeerEntry],
) -> Vec<PeerEntry> {
    use crate::fleet::claude::lock;
    let config_dir = p.sessions_dir.parent().unwrap_or(&p.sessions_dir);
    let now = crate::util::now_ms();
    rows.iter()
        .filter(|s| s.profile.as_deref() == Some(p.id.as_str()))
        // Without its job file Claude Code can't start it again.
        .filter(|s| !s.job_id.is_empty() && !s.degraded)
        .filter(|s| {
            let ids = || std::iter::once(&s.session_id).chain(&s.other_ids);
            let up = live
                .iter()
                .any(|l| l.job_id == s.job_id || ids().any(|id| *id == l.session_id));
            if up || ids().any(|id| lock::moving_to(id).is_some()) {
                return false;
            }
            let slept = before
                .iter()
                .any(|b| b.profile == p.id && b.job_id == s.job_id);
            let started = s
                .started_at
                .is_some_and(|at| now.saturating_sub(at) < STARTING_MS);
            if ids().any(|id| lock::is_restarting(id)) {
                // Its process shows before its entry does.
                return slept;
            }
            s.pid.is_none() && (slept || !started)
        })
        .map(|s| {
            // The id it ran under, as its live entry had (and will have): its stand-ins keep
            // their key, and so their name, when it falls asleep or wakes.
            let ran_as = crate::fleet::claude::state::read(config_dir, &s.job_id)
                .and_then(|j| j.resume_session_id)
                .unwrap_or_else(|| s.session_id.clone());
            PeerEntry {
                profile: p.id.clone(),
                session_id: ran_as,
                job_id: s.job_id.clone(),
                name: s.name.clone(),
                status: PEER_ASLEEP.to_owned(),
                kind: "bg".to_owned(),
                cwd: s.cwd.clone(),
                started_at: s.started_at,
            }
        })
        .collect()
}

/// A live entry as the report exports it (never its socket).
fn peer_entry(profile: &str, l: LiveEntry) -> PeerEntry {
    PeerEntry {
        profile: profile.to_string(),
        session_id: l.session_id,
        job_id: l.job_id,
        name: l.name,
        status: l.status,
        kind: l.kind,
        cwd: l.cwd,
        started_at: l.started_at,
    }
}

/// `POST /fleet/v1/peers/send` body: a line a local session sent to a stand-in, for the session
/// it stands in for. Field names are the route's wire format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendRequest {
    pub profile: String,
    pub to_machine: String,
    pub to_session: String,
    pub from_session: String,
    pub line: String,
}

/// Why the server did not confirm a [`SendRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayError {
    /// The server doesn't know the sending session (yet): report, then retry once.
    UnknownSender,
    /// The server hasn't seen the target session lately on any machine it could deliver to
    /// (it may be restarting or moving): retried.
    UnknownTarget,
    /// The server or the target machine refused it; the text is for the sender.
    Refused(String),
    /// No confirmation (the server's 504: no answer within 75 s, or the target machine's
    /// stand-in didn't confirm); the message may still arrive. Never retried.
    Timeout,
    /// The server could not be reached, or answered 500 or 503, or a 502 without a JSON error
    /// (a proxy while it restarts): retried. A 502 with an error (an older server's delivery
    /// failure) is not this. The text says what went wrong.
    Unreachable(String),
}

impl RelayError {
    /// Its kind, for the notice rate limit.
    fn class(&self) -> &'static str {
        match self {
            RelayError::UnknownSender => "unknown sender",
            RelayError::UnknownTarget => "unknown target",
            RelayError::Refused(_) => "refused",
            RelayError::Timeout => "timeout",
            RelayError::Unreachable(_) => "unreachable",
        }
    }
}

impl std::fmt::Display for RelayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RelayError::UnknownSender => f.write_str("unknown sender"),
            RelayError::UnknownTarget => f.write_str("unknown target"),
            // The target's own words may say it already.
            RelayError::Refused(e) => {
                write!(f, "refused: {}", e.strip_prefix("refused: ").unwrap_or(e))
            }
            RelayError::Timeout => f.write_str("timed out"),
            RelayError::Unreachable(e) => write!(f, "unreachable: {e}"),
        }
    }
}

/// Posts inbound lines to the fleet server.
#[async_trait]
pub trait Relay: Send + Sync {
    /// POST /fleet/v1/peers/send; Ok(()) delivered, Err(RelayError).
    async fn send(&self, req: SendRequest) -> Result<(), RelayError>;
}

/// What became of an inbound line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InboundOutcome {
    /// The server confirmed delivery.
    Sent,
    /// Not relayed (loop guard, unknown sender, unreadable line, …).
    Dropped(&'static str),
    /// Relayed but not delivered; `notice_sent` says whether the sender was told.
    Failed { notice_sent: bool },
}

/// The fields of [`Command::PeerDeliver`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerDeliverArgs {
    pub profile: String,
    pub to_session: String,
    pub from_machine: String,
    pub from_session: String,
    pub from_name: String,
    pub hop: u32,
    pub line: String,
    pub wakes: bool,
}

impl PeerDeliverArgs {
    /// None for any other command.
    pub fn from_command(c: &Command) -> Option<Self> {
        match c {
            Command::PeerDeliver {
                profile,
                to_session,
                from_machine,
                from_session,
                from_name,
                hop,
                line,
                wakes,
            } => Some(PeerDeliverArgs {
                profile: profile.clone(),
                to_session: to_session.clone(),
                from_machine: from_machine.clone(),
                from_session: from_session.clone(),
                from_name: from_name.clone(),
                hop: *hop,
                line: line.clone(),
                wakes: *wakes,
            }),
            _ => None,
        }
    }
}

/// What to tell a sender whose message failed.
fn failure_reason(e: &RelayError) -> String {
    match e {
        RelayError::UnknownSender => {
            "this session is not known to the fleet yet; try again in a few seconds".into()
        }
        RelayError::Refused(why) => {
            let why = why.trim().trim_end_matches('.');
            if why.is_empty() {
                "refused".into()
            } else {
                why.to_string()
            }
        }
        RelayError::UnknownTarget => "that session is not running any more (it may have ended \
             or moved to another machine); list agents again before resending"
            .into(),
        RelayError::Timeout => {
            "its delivery was not confirmed; it may still arrive, don't resend".into()
        }
        RelayError::Unreachable(why) => {
            let why = why.trim().trim_end_matches('.');
            if why.is_empty() {
                "the fleet server could not be reached".into()
            } else {
                format!("the fleet server could not be reached or failed ({why})")
            }
        }
    }
}

/// How [`PeerManager::deliver`]'s error begins when the line may have been written all the same.
const UNCONFIRMED: &str = "delivery unconfirmed";

/// Why [`PeerManager::tell`] can't say the message arrived.
#[derive(Debug, PartialEq)]
pub enum TellError {
    /// It didn't, so it can be sent again.
    NotSent(String),
    /// It may have: never send it again.
    MayHaveArrived(String),
}

/// Why a stand-in's `deliver` didn't succeed.
#[derive(Debug)]
enum DeliverError {
    /// The line was not written (the stand-in said so, or never got it).
    NotWritten(String),
    /// The stand-in got the line but no answer came: it may have been written.
    Unconfirmed(&'static str),
}

impl std::fmt::Display for DeliverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeliverError::NotWritten(e) => f.write_str(e),
            DeliverError::Unconfirmed(e) => f.write_str(e),
        }
    }
}

/// (sender session, stand-in key, [`RelayError::class`] or another kind of failure).
type NoticeKey = (String, StandInKey, &'static str);

/// One [`NoticeKey`]'s notices.
struct NoticeState {
    /// When the last notice was written (or is being written).
    at: Option<Instant>,
    /// Failures since then that got no notice.
    suppressed: u32,
    /// Last use, for forgetting it after [`NOTICE_KEEP`].
    touched: Instant,
}

/// Why the sender gets a notice.
struct Failure {
    class: &'static str,
    reason: String,
}

impl From<&RelayError> for Failure {
    fn from(e: &RelayError) -> Failure {
        Failure {
            class: e.class(),
            reason: failure_reason(e),
        }
    }
}

/// A notice written by another session's stand-in (the target's is gone): says so, and where
/// a reply would go.
fn fallback_notice_text(notice: &str, through: &str) -> String {
    let body = notice
        .strip_prefix("[pooltime] ")
        .unwrap_or(notice)
        .trim_end_matches(" This is an automatic notice, don't reply.");
    format!(
        "[pooltime] This automatic notice is from pooltime, not from {through}: {body} It comes \
         through {through}'s stand-in because the target's is gone, so a reply would go to \
         {through}; don't reply."
    )
}

/// The failure notice's text.
fn notice_text(target: &str, reason: &str, suppressed: u32) -> String {
    let earlier = match suppressed {
        0 => String::new(),
        1 => " 1 earlier message to it failed the same way without a notice.".into(),
        n => format!(" {n} earlier messages to it failed the same way without a notice."),
    };
    format!(
        "[pooltime] message to {target} not delivered: {reason}.{earlier} This is an automatic \
         notice, don't reply."
    )
}

impl PeerManager {
    fn profile(&self, id: &str) -> Option<&PeerProfile> {
        self.profiles
            .iter()
            .find(|p| p.id == id && self.is_active(&p.id))
    }

    async fn child_ref(&self, key: &StandInKey) -> Option<ChildRef> {
        self.shared
            .registry
            .lock()
            .await
            .children
            .get(key)
            .map(Child::handle)
    }

    /// Notified (one stored permit) when an inbound line's sender was unknown to the server:
    /// the agent should post a report now; the line is retried 3 s later.
    pub fn report_wanted(&self) -> Arc<Notify> {
        self.report_wanted.clone()
    }

    /// Any live stand-in of `profile`, one of a session on `machine` first (then the first by
    /// key): what writes a notice for a target whose own stand-in is gone.
    async fn any_child_ref(&self, profile: &str, machine: &str) -> Option<ChildRef> {
        let reg = self.shared.registry.lock().await;
        reg.children
            .iter()
            .filter(|(k, c)| k.0 == profile && !c.exited.load(Ordering::SeqCst))
            .min_by_key(|(k, _)| (k.1 != machine, (*k).clone()))
            .map(|(_, c)| c.handle())
    }

    /// How a notice names the session of `key` when it has no stand-in: its name from the
    /// last snapshot (else its short id) and its machine.
    async fn target_of(&self, key: &StandInKey) -> String {
        let last = self.shared.registry.lock().await.last.clone();
        let listed = self
            .with_asleep(&last.unwrap_or_default())
            .into_iter()
            .find(|p| key_of(p) == *key);
        match listed {
            Some(p) => target_label(&p),
            None => format!("{} on {}", key.2.chars().take(8).collect::<String>(), key.1),
        }
    }

    /// A line a stand-in got. Sender must be a real live local session of the stand-in's
    /// profile whose socket == line.from; else drop (log). UnknownSender → asks for a report
    /// ([`PeerManager::report_wanted`]) and retries once after 3 s; UnknownTarget and
    /// Unreachable are retried after 5 s and again after 15 s more; a timeout is never retried.
    /// Any failure that remains writes a notice back to the sender, through the stand-in (or,
    /// when it is gone, another stand-in of the profile): at most one per (sender, stand-in,
    /// kind of failure) per 30 s, the next one counting those in between. A line whose stand-in
    /// went away before it was handled gets a notice too. Takes minutes at worst: run it in
    /// its own task.
    pub async fn on_inbound(
        &self,
        standin_key: &(String, String, String),
        line: &str,
        relay: &dyn Relay,
    ) -> InboundOutcome {
        let dropped = |why: &'static str| {
            tracing::info!(
                "peer manager: dropped a line for a session on {}: {why}",
                standin_key.1
            );
            InboundOutcome::Dropped(why)
        };
        if standin_key.2 == NOTICES {
            return dropped("an answer to one of pooltime's own notices");
        }
        let Some(profile) = self.profile(&standin_key.0) else {
            return dropped("profile not served");
        };
        let (standin, standin_sockets, skip) = {
            let reg = self.shared.registry.lock().await;
            let sockets: HashSet<PathBuf> =
                reg.children.values().map(|c| c.socket.clone()).collect();
            (
                reg.children.get(standin_key).map(Child::handle),
                sockets,
                reg.pids(),
            )
        };
        let Ok(parsed) = line::parse(line) else {
            return dropped("not a peer message line");
        };
        let Some(from_sock) = line::socket_of(&parsed.from) else {
            return dropped("sender is not a socket address");
        };
        // Loop guard: a stand-in never sends on.
        if standin_sockets.contains(&from_sock) {
            return dropped("sent from a stand-in");
        }
        let live = read_live(&profile.sessions_dir, &skip, &local_proc_start);
        let Some(sender) = live.into_iter().find(|l| l.socket == from_sock) else {
            return dropped("sender is not a live local session");
        };
        let mode = parsed.from_mode.as_deref();
        if self.is_here(&standin_key.1) {
            return self
                .wake_and_write(profile, standin_key, &parsed, line, &sender)
                .await;
        }
        let Some(standin) = standin else {
            // Stopped while its line waited (its session ended or moved): say so.
            let target = self.target_of(standin_key).await;
            let failure = Failure {
                class: "no stand-in",
                reason: "that session is gone from here (it may have ended or moved to another \
                         machine); list agents again before resending"
                    .into(),
            };
            let notice_sent = self
                .notify_sender(standin_key, &target, &sender, mode, &failure)
                .await;
            tracing::info!(
                "peer manager: dropped a line for a session on {}: no stand-in for that session",
                standin_key.1
            );
            return InboundOutcome::Failed { notice_sent };
        };
        let req = SendRequest {
            profile: standin_key.0.clone(),
            to_machine: standin_key.1.clone(),
            to_session: standin_key.2.clone(),
            from_session: sender.session_id.clone(),
            line: line.to_string(),
        };
        let mut retries = self.retry_delays.iter();
        let mut asked_report = false;
        let result = loop {
            let result = relay_once(relay, req.clone()).await;
            let wait = match &result {
                Err(RelayError::UnknownSender) if !asked_report => {
                    asked_report = true;
                    self.report_wanted.notify_one();
                    Some(self.unknown_sender_retry)
                }
                Err(RelayError::UnknownTarget | RelayError::Unreachable(_)) => {
                    retries.next().copied()
                }
                _ => None,
            };
            match wait {
                Some(d) => {
                    tracing::debug!(
                        "peer manager: a message to a session on {} failed ({}); retrying",
                        standin_key.1,
                        result
                            .as_ref()
                            .err()
                            .map(ToString::to_string)
                            .unwrap_or_default()
                    );
                    tokio::time::sleep(d).await;
                }
                None => break result,
            }
        };
        let Err(e) = result else {
            return InboundOutcome::Sent;
        };
        tracing::warn!(
            "peer manager: a message to a session on {} was not delivered: {e}",
            standin_key.1
        );
        let notice_sent = self
            .notify_sender(standin_key, &standin.target, &sender, mode, &(&e).into())
            .await;
        InboundOutcome::Failed { notice_sent }
    }

    /// `line` from the local session `sender` for the sleeping session of this machine that the
    /// stand-in `key` stands for: wakes it and writes the line to it as it is (the sender's
    /// address in it is one it can answer).
    async fn wake_and_write(
        &self,
        profile: &PeerProfile,
        key: &StandInKey,
        parsed: &line::PeerLine,
        line: &str,
        sender: &LiveEntry,
    ) -> InboundOutcome {
        let target = self.target_of(key).await;
        let r = self
            .one_at_a_time(&key.0, &key.2, None, async {
                let seen: SeenKey = (key.0.clone(), key.2.clone(), parsed.msg_id.clone());
                if self.was_seen(&seen) {
                    return Ok(());
                }
                let find = || {
                    self.target_socket(
                        profile,
                        &key.2,
                        Some(Instant::now() + WAKE_WAIT_HERE),
                        false,
                    )
                };
                let (socket, _woken) = match find().await {
                    // As the sender's machine does for one elsewhere: what had the session (a
                    // rewind, say) may have left it asleep.
                    Err(e) if format!("{e:#}") == NOT_RUNNING => find().await?,
                    r => r?,
                };
                crate::fleet::peers::standin::deliver(&socket, line)
                    .await
                    .context("the message could not be written to it")?;
                self.note_seen(seen);
                anyhow::Ok(())
            })
            .await;
        match r {
            Ok(()) => {
                // It is listed itself now: two of its name would make the name ambiguous.
                let mut reg = self.shared.registry.lock().await;
                if let Some(child) = reg.children.remove(key) {
                    stop_child(&self.shared, &mut reg, child);
                }
                self.shared.sync_pids(&reg, false);
                InboundOutcome::Sent
            }
            Err(e) => {
                tracing::warn!("peer manager: a message to a sleeping session failed: {e:#}");
                let failure = Failure {
                    class: "asleep",
                    reason: format!("{e:#}").trim_end_matches('.').to_owned(),
                };
                let mode = parsed.from_mode.as_deref();
                let notice_sent = self
                    .notify_sender(key, &target, sender, mode, &failure)
                    .await;
                InboundOutcome::Failed { notice_sent }
            }
        }
    }

    fn was_seen(&self, k: &SeenKey) -> bool {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(k, Instant::now())
    }

    fn note_seen(&self, k: SeenKey) {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(k, Instant::now());
    }

    /// Runs `work`, a delivery to `session` in `profile`, once the earlier ones to it are done;
    /// an error, and no `work`, when they aren't by `until`.
    async fn one_at_a_time(
        &self,
        profile: &str,
        session: &str,
        until: Option<Instant>,
        work: impl std::future::Future<Output = anyhow::Result<()>>,
    ) -> anyhow::Result<()> {
        let target = (profile.to_owned(), session.to_owned());
        let lock = self
            .targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(target.clone())
            .or_default()
            .clone();
        let turn = lock.clone().lock_owned();
        let guard = match until {
            None => turn.await,
            Some(u) => match tokio::time::timeout_at(u, turn).await {
                Ok(g) => g,
                // The one whose turn it is forgets the lock.
                Err(_) => bail!("{STILL_STARTING}"),
            },
        };
        let r = work.await;
        drop(guard);
        drop(lock);
        let mut targets = self.targets.lock().unwrap_or_else(|e| e.into_inner());
        // Only the map holds it: nobody is waiting.
        if targets
            .get(&target)
            .is_some_and(|l| Arc::strong_count(l) == 1)
        {
            targets.remove(&target);
        }
        r
    }

    /// Tell `sender` that its message to `target` (the session of `key`) failed, through that
    /// stand-in or, when it is gone, another live one of the profile. Rate-capped per (sender,
    /// key, kind of failure); the cap's clock starts only once a notice is written. True if a
    /// stand-in wrote it.
    async fn notify_sender(
        &self,
        key: &StandInKey,
        target: &str,
        sender: &LiveEntry,
        mode: Option<&str>,
        failure: &Failure,
    ) -> bool {
        let now = Instant::now();
        let k: NoticeKey = (sender.session_id.clone(), key.clone(), failure.class);
        // Held as written while the notice goes out, so a failure meanwhile counts as one more
        // unreported; put back if it isn't written.
        let (prev, suppressed) = {
            let mut notices = self.notices.lock().unwrap_or_else(|e| e.into_inner());
            notices.retain(|_, n| now.saturating_duration_since(n.touched) < NOTICE_KEEP);
            let n = notices.entry(k.clone()).or_insert(NoticeState {
                at: None,
                suppressed: 0,
                touched: now,
            });
            n.touched = now;
            if n.at
                .is_some_and(|at| now.saturating_duration_since(at) < NOTICE_WINDOW)
            {
                n.suppressed += 1;
                return false;
            }
            (n.at.replace(now), n.suppressed)
        };
        // Looked up again: it may have been replaced or stopped while the relay ran.
        let (standin, fallback) = match self.child_ref(key).await {
            Some(c) => (Some(c), false),
            None => (self.any_child_ref(&key.0, &key.1).await, true),
        };
        let written = match &standin {
            None => {
                tracing::info!(
                    "peer manager: no stand-in left in profile {} to write a failure notice",
                    key.0
                );
                false
            }
            Some(standin) => {
                let mut text = notice_text(target, &failure.reason, suppressed);
                if fallback {
                    text = fallback_notice_text(&text, &standin.name);
                }
                let notice = line::notice(
                    &standin.socket,
                    &standin.name,
                    mode.unwrap_or("bypass"),
                    &text,
                );
                match self.deliver_via(standin, &sender.socket, notice).await {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("peer manager: could not write a failure notice: {e}");
                        false
                    }
                }
            }
        };
        let mut notices = self.notices.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = notices.get_mut(&k) {
            if written {
                n.suppressed = n.suppressed.saturating_sub(suppressed);
            } else {
                n.at = prev;
                n.suppressed += 1;
            }
        }
        written
    }

    /// Have `standin` write `line` to `socket`; its answer arrives through its forwarder.
    async fn deliver_via(
        &self,
        standin: &ChildRef,
        socket: &Path,
        line: String,
    ) -> Result<(), DeliverError> {
        let id = self.next_deliver_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        let forget = || {
            standin
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
        };
        standin
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        if standin.exited.load(Ordering::SeqCst) {
            forget();
            return Err(DeliverError::NotWritten("the stand-in was gone".into()));
        }
        let msg = ToChild::Deliver {
            id,
            socket: socket.to_path_buf(),
            line,
        };
        let work = async {
            standin
                .tx
                .send(msg)
                .await
                .map_err(|_| DeliverError::NotWritten("the stand-in was gone".into()))?;
            // Past here the stand-in has the line: it may have written it.
            rx.await
                .map_err(|_| DeliverError::Unconfirmed("the stand-in exited"))?
                .map_err(DeliverError::NotWritten)
        };
        match tokio::time::timeout(DELIVER_WAIT, work).await {
            Ok(r) => {
                if r.is_err() {
                    forget();
                }
                r
            }
            Err(_) => {
                forget();
                Err(DeliverError::Unconfirmed("the stand-in did not answer"))
            }
        }
    }

    /// Handle `Command::PeerDeliver`: hop == 1, profile peered, msg_id dedup, target live (wait
    /// ≤ 20 s, polling the sessions dir every 500 ms), stand-in for the sender (spawn on
    /// demand), rewrite, deliver through it; serialised per (profile, to_session). Never
    /// relays onward: the target must be a real local session. A msg_id already delivered to
    /// that target is Ok without a second write.
    /// One of pooltime's own notices, from the server, goes by the rules of [`PeerManager::tell`].
    pub async fn deliver(&self, cmd: &PeerDeliverArgs) -> anyhow::Result<()> {
        let notice = cmd.from_session == NOTICES;
        if let Some(p) = self.profile(&cmd.profile).filter(|_| notice) {
            let settings = p.sessions_dir.with_file_name("settings.json");
            if !super::peer_settings::accepts(&settings) {
                bail!("refused: that profile holds messages for its owner to accept");
            }
        }
        self.deliver_to(cmd, !notice || cmd.wakes).await
    }

    /// [`PeerManager::deliver`], waking the target when it sleeps only if `wake`.
    async fn deliver_to(&self, cmd: &PeerDeliverArgs, wake: bool) -> anyhow::Result<()> {
        if cmd.hop != 1 {
            bail!(
                "refused: hop {} (only direct messages are delivered)",
                cmd.hop
            );
        }
        let Some(profile) = self.profile(&cmd.profile) else {
            bail!("refused: that profile is not served with peers on here");
        };
        let parsed = match line::parse(&cmd.line) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("peer manager: refused a peer message: unknown format: {e:#}");
                bail!("refused: unknown format");
            }
        };
        // From here, so that waiting for an earlier message's turn counts: the server waits for
        // the answer.
        let until = Instant::now() + WAKE_WAIT;
        self.one_at_a_time(
            &cmd.profile,
            &cmd.to_session,
            Some(until),
            self.deliver_locked(profile, cmd, &parsed, wake.then_some(until)),
        )
        .await
    }

    /// Writes `text` to the local session whose Claude Code process is `pid`, as a message from
    /// pooltime itself: marked as one from another session, so it neither speaks for the user nor
    /// notifies them. By the process, as a session's id changes with `/clear`.
    pub async fn tell(
        &self,
        profile: &str,
        pid: u32,
        machine: &str,
        text: &str,
    ) -> Result<(), TellError> {
        let not_sent = |e: &str| TellError::NotSent(e.to_owned());
        let Some(p) = self.profile(profile) else {
            return Err(not_sent("that profile is not served with peers on here"));
        };
        let settings = p.sessions_dir.with_file_name("settings.json");
        if !super::peer_settings::accepts(&settings) {
            return Err(not_sent(
                "that profile holds messages for its owner to accept",
            ));
        }
        let live = read_live(&p.sessions_dir, &self.standin_pids(), &local_proc_start);
        let Some(target) = live.into_iter().find(|l| l.pid == pid) else {
            return Err(not_sent("session is not running"));
        };
        let args = PeerDeliverArgs {
            profile: profile.to_owned(),
            to_session: target.session_id,
            from_machine: machine.to_owned(),
            from_session: NOTICES.to_owned(),
            from_name: "pooltime".to_owned(),
            hop: 1,
            // The stand-in it goes through fills in its own socket.
            line: line::notice(Path::new("/pooltime"), "pooltime", "bypass", text),
            wakes: false,
        };
        // Only to a running one: a notice never wakes a session.
        self.deliver_to(&args, false).await.map_err(|e| {
            let e = format!("{e:#}");
            match e.starts_with(UNCONFIRMED) {
                true => TellError::MayHaveArrived(e),
                false => TellError::NotSent(e),
            }
        })
    }

    async fn deliver_locked(
        &self,
        profile: &PeerProfile,
        cmd: &PeerDeliverArgs,
        parsed: &line::PeerLine,
        wake_until: Option<Instant>,
    ) -> anyhow::Result<()> {
        let seen: SeenKey = (
            cmd.profile.clone(),
            cmd.to_session.clone(),
            parsed.msg_id.clone(),
        );
        if self.was_seen(&seen) {
            tracing::debug!("peer manager: dropped a duplicate peer message");
            return Ok(());
        }
        // Kept until the line is written: nothing stops or removes it before.
        let (target, _woken) = self
            .target_socket(
                profile,
                &cmd.to_session,
                wake_until,
                cmd.from_session == NOTICES,
            )
            .await?;
        let standin = self.sender_standin(profile, cmd).await?;
        let rewritten = line::rewrite(parsed, &standin.socket, &standin.name).map_err(|e| {
            tracing::warn!("peer manager: refused a peer message: unknown format: {e:#}");
            anyhow::anyhow!("refused: unknown format")
        })?;
        match self.deliver_via(&standin, &target, rewritten).await {
            Ok(()) => {}
            Err(DeliverError::NotWritten(e)) => bail!("delivery failed: {e}"),
            Err(DeliverError::Unconfirmed(e)) => {
                // It may have been written: a resend of this msg_id must not write it again.
                self.note_seen(seen);
                bail!("{UNCONFIRMED}: {e}; it may still arrive");
            }
        }
        self.note_seen(seen);
        Ok(())
    }

    /// The socket of the local session `session_id`, waiting up to 20 s for it to have one (it may
    /// be restarting). With `wake_until`, one that sleeps is woken, and one that is starting gets
    /// until then; the [`Woken`] is to be kept until the message is written. With `unless_stopped`
    /// one that somebody stopped is not woken.
    async fn target_socket(
        &self,
        profile: &PeerProfile,
        session_id: &str,
        wake_until: Option<Instant>,
        unless_stopped: bool,
    ) -> anyhow::Result<(PathBuf, Option<Woken>)> {
        if let Some(s) = self.live_socket(profile, session_id, None).await {
            return Ok((s, None));
        }
        let not_started = |why: &str| {
            // What to do about it is its user's to read: making an empty folder helps no session.
            let why = match why.starts_with(FOLDER_GONE) {
                true => FOLDER_GONE,
                false => why,
            };
            anyhow::anyhow!("that session is asleep and did not start: {why}")
        };
        let asked_ms = crate::util::now_ms();
        let mut woken = match (&self.waker, wake_until) {
            (Some(w), Some(until)) => {
                let up = w.wake(&profile.id, session_id, unless_stopped);
                match tokio::time::timeout_at(until, up).await {
                    Ok(r) => r.map_err(|e| not_started(&format!("{e:#}")))?,
                    Err(_) => bail!("{STILL_STARTING}"),
                }
            }
            _ => None,
        };
        // Since when nothing is starting it (any more).
        let (mut settled, mut settled_ms) = (Instant::now(), asked_ms);
        loop {
            let job = woken.as_ref().map(|w| w.job_id.clone());
            if let Some(s) = self.live_socket(profile, session_id, job.as_deref()).await {
                // One that just started publishes its entry before it listens. Connecting and
                // sending nothing is how Claude Code itself probes a peer.
                if woken.is_none() || tokio::net::UnixStream::connect(&s).await.is_ok() {
                    return Ok((s, woken));
                }
            }
            if let Some(w) = woken.as_mut() {
                if let Some(r) = w.restart.take_if(|r| r.is_finished()) {
                    r.await?.map_err(|e| not_started(&format!("{e:#}")))?;
                    (settled, settled_ms) = (Instant::now(), crate::util::now_ms());
                }
                if w.starting() {
                    (settled, settled_ms) = (Instant::now(), crate::util::now_ms());
                } else {
                    // `claude respawn` answers before the session is up: it may fail after that.
                    // When it starts Claude Code's service too, that first calls every session
                    // `failed` whose process is gone, this one as well: so what was written before it
                    // answered counts only once the session had its time to come up.
                    let since = match settled.elapsed() < FAILED_FOR {
                        true => settled_ms,
                        false => asked_ms,
                    };
                    if let Some(why) = start_failure(profile, &w.job_id, since) {
                        return Err(not_started(&why));
                    }
                }
            }
            if settled.elapsed() >= TARGET_WAIT {
                bail!("{NOT_RUNNING}");
            }
            if woken.is_some() && wake_until.is_some_and(|u| Instant::now() >= u) {
                bail!("{STILL_STARTING}");
            }
            tokio::time::sleep(TARGET_POLL).await;
        }
    }

    /// The socket of the real live local session `session_id`, or of job `job` whatever id it
    /// runs under.
    async fn live_socket(
        &self,
        profile: &PeerProfile,
        session_id: &str,
        job: Option<&str>,
    ) -> Option<PathBuf> {
        let (skip, standin_sockets) = {
            let reg = self.shared.registry.lock().await;
            let sockets: HashSet<PathBuf> =
                reg.children.values().map(|c| c.socket.clone()).collect();
            (reg.pids(), sockets)
        };
        read_live(&profile.sessions_dir, &skip, &local_proc_start)
            .into_iter()
            .find(|l| {
                (l.session_id == session_id || job.is_some_and(|j| l.job_id == j))
                    && !standin_sockets.contains(&l.socket)
            })
            .map(|l| l.socket)
    }

    /// The stand-in for the sender, spawned now if the snapshot hasn't brought one (cap and
    /// backoff apply; it goes again after the removal grace unless a snapshot lists it).
    async fn sender_standin(
        &self,
        profile: &PeerProfile,
        cmd: &PeerDeliverArgs,
    ) -> anyhow::Result<ChildRef> {
        const NONE: &str = "no stand-in for the sender";
        let key: StandInKey = (
            cmd.profile.clone(),
            cmd.from_machine.clone(),
            cmd.from_session.clone(),
        );
        if let Some(c) = self.child_ref(&key).await {
            return Ok(c);
        }
        if cmd.from_machine.is_empty() || cmd.from_session.is_empty() {
            bail!("{NONE}");
        }
        let _one = self.reconciling.lock().await;
        let work = {
            let mut reg = self.shared.registry.lock().await;
            if let Some(c) = reg.children.get(&key) {
                return Ok(c.handle());
            }
            let now = Instant::now();
            // Held off while its session moves (its job is about to go, or not yet running):
            // a stand-in started now would die young.
            if reg.held_off.get(&key.2).is_some_and(|until| now < *until) {
                bail!("{NONE} (that session is moving; try again shortly)");
            }
            if reg.backing_off(&key, now) {
                bail!("{NONE} (its last start failed)");
            }
            let live = read_live(&profile.sessions_dir, &reg.pids(), &local_proc_start);
            if live.iter().any(|l| l.session_id == cmd.from_session) {
                bail!("{NONE} (that session id is a local session)");
            }
            let sock_dir = sock_dir_or(&live, &self.fallback_sock_dir)
                .map_err(|e| anyhow::anyhow!("{NONE}: {e:#}"))?;
            if reg.count(&profile.id) >= MAX_PER_PROFILE {
                // The oldest sleeping session gives way.
                let oldest = reg
                    .children
                    .iter()
                    .filter(|(k, c)| k.0 == profile.id && is_asleep(&c.remote.entry))
                    .min_by_key(|(k, c)| (c.remote.entry.started_at, (*k).clone()))
                    .map(|(k, _)| k.clone());
                let Some(child) = oldest.and_then(|k| reg.children.remove(&k)) else {
                    bail!("{NONE} (too many stand-ins)");
                };
                stop_child(&self.shared, &mut reg, child);
            }
            let local_names: HashSet<String> =
                live.iter().filter_map(|l| name_key(&l.name)).collect();
            // The server sends a nameless session's first 8 id chars as its name: nameless here,
            // as the snapshot will list it.
            let short: String = cmd.from_session.chars().take(8).collect();
            let from_name = if cmd.from_name.trim() == short {
                String::new()
            } else {
                cmd.from_name.clone()
            };
            let entry = PeerEntry {
                profile: cmd.profile.clone(),
                session_id: cmd.from_session.clone(),
                name: from_name,
                status: "idle".into(),
                ..PeerEntry::default()
            };
            let others = reg
                .children
                .iter()
                // A child of the sender's own session (on the machine it left) is not a clash.
                .filter(|(k, _)| k.0 == profile.id && k.2 != cmd.from_session)
                .map(|(_, c)| &c.remote.entry);
            let shown = Shown::count(others.chain([&entry]));
            SpawnWork {
                key: key.clone(),
                profile: profile.clone(),
                sock_dir,
                collided: collides(&entry, &local_names, &shown),
                peer: RemotePeer {
                    machine: cmd.from_machine.clone(),
                    entry,
                },
                template: template_from(&live),
            }
        };
        let spawned = self.spawn_child(&work).await;
        let mut reg = self.shared.registry.lock().await;
        let r = match spawned {
            Ok(child) if child.exited.load(Ordering::SeqCst) => {
                reg.failed(&key, Instant::now());
                Err(anyhow::anyhow!("{NONE} (it exited at once)"))
            }
            Ok(child) => {
                let c = child.handle();
                reg.children.insert(key, child);
                Ok(c)
            }
            Err(e) => {
                tracing::warn!(
                    "peer manager: could not start a stand-in for a session on {}: {e:#}",
                    cmd.from_machine
                );
                reg.failed(&key, Instant::now());
                Err(anyhow::anyhow!("{NONE}"))
            }
        };
        self.shared.sync_pids(&reg, false);
        r
    }
}

/// One send, bounded by [`RELAY_TIMEOUT`].
async fn relay_once(relay: &dyn Relay, req: SendRequest) -> Result<(), RelayError> {
    tokio::time::timeout(RELAY_TIMEOUT, relay.send(req))
        .await
        .unwrap_or(Err(RelayError::Timeout))
}

#[cfg(all(test, unix))]
#[path = "peers_fleet_tests.rs"]
mod fleet_tests;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::fleet::peers::entry::{self, EntryTemplate, StandIn};
    use crate::fleet::peers::standin;
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};
    use tokio::io::{duplex, AsyncWriteExt, BufReader};
    use tokio::sync::Notify;

    /// `/tmp/ptp-<8 hex>` (the 104-byte socket path limit rules out the usual temp dirs).
    pub(super) struct Tmp(pub(super) PathBuf);
    impl Tmp {
        pub(super) fn new() -> Tmp {
            let p = PathBuf::from(format!("/tmp/ptp-{}", crate::util::random_hex(4)));
            std::fs::create_dir(&p).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
            Tmp(p)
        }
        pub(super) fn sub(&self, name: &str) -> PathBuf {
            let p = self.0.join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
            p
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        /// `standin::run` in this process (its pid is ours: one per sessions dir at most).
        InProcess,
        /// A task that writes the entry files itself under a made-up pid.
        Emulated,
    }

    struct Fake {
        mode: Mode,
        socks: PathBuf,
        n: AtomicU32,
        /// Pids the emulated children use before made-up ones.
        pids: StdMutex<Vec<u32>>,
        /// Emulated children write entries without the marker.
        unmarked: bool,
        kills: StdMutex<Vec<Arc<Notify>>>,
        /// Session ids whose emulated child exits right after it is ready.
        dies: Vec<String>,
        /// Session ids whose spawn takes a while.
        slow: Vec<String>,
        /// Emulated children take `deliver`s (and record them) without answering.
        mute: Arc<AtomicBool>,
        sock_dirs: StdMutex<Vec<PathBuf>>,
        /// What emulated children were asked to deliver: (socket, line).
        delivered: Arc<StdMutex<Vec<(PathBuf, String)>>>,
        /// Emulated children's event senders (weak: a child still goes when it stops).
        evs: StdMutex<Vec<(u32, mpsc::WeakSender<FromChild>)>>,
    }

    impl Fake {
        fn new(mode: Mode, socks: PathBuf) -> Arc<Fake> {
            Arc::new(Fake {
                mode,
                socks,
                n: AtomicU32::new(0),
                pids: StdMutex::new(Vec::new()),
                unmarked: false,
                kills: StdMutex::new(Vec::new()),
                dies: Vec::new(),
                slow: Vec::new(),
                mute: Arc::default(),
                sock_dirs: StdMutex::new(Vec::new()),
                delivered: Arc::new(StdMutex::new(Vec::new())),
                evs: StdMutex::new(Vec::new()),
            })
        }
        fn spawned(&self) -> u32 {
            self.n.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl Spawner for Fake {
        async fn spawn(
            &self,
            sessions_dir: &Path,
            sock_dir: &Path,
            init: ToChild,
        ) -> anyhow::Result<ChildHandle> {
            let n = self.n.fetch_add(1, Ordering::SeqCst);
            if let ToChild::Init { remote, .. } = &init {
                if self.slow.contains(&remote.session_id) {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            }
            self.sock_dirs.lock().unwrap().push(sock_dir.to_path_buf());
            match self.mode {
                Mode::InProcess => {
                    let own = self.socks.join(format!("c{n}"));
                    std::fs::create_dir_all(&own).unwrap();
                    std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o700)).unwrap();
                    let (to_child, child_in) = duplex(4 << 20);
                    let (child_out, from_child) = duplex(4 << 20);
                    let s = sessions_dir.to_path_buf();
                    tokio::spawn(async move {
                        if let Err(e) =
                            standin::run(&s, &own, BufReader::new(child_in), child_out).await
                        {
                            eprintln!("fake child: {e:#}");
                        }
                    });
                    attach(to_child, BufReader::new(from_child), &init).await
                }
                Mode::Emulated => {
                    let pid = self.pids.lock().unwrap().pop().unwrap_or(3_000_000 + n);
                    let ToChild::Init {
                        machine,
                        remote,
                        template,
                        suffix,
                        alias,
                    } = init
                    else {
                        anyhow::bail!("expected init");
                    };
                    let proc_start = entry::proc_start(pid).unwrap_or_else(|_| "x".into());
                    let mut stand = StandIn {
                        pid,
                        proc_start,
                        socket: sock_dir.join(format!("{pid}.sock")),
                        machine,
                        remote,
                        template,
                        suffix,
                        alias,
                    };
                    let unmarked = self.unmarked;
                    let entry_of = move |s: &StandIn| {
                        let mut v = s.entry_json(1, 1, 1);
                        if unmarked {
                            v.as_object_mut().unwrap().remove("pooltimePeer");
                        }
                        v
                    };
                    let dir = sessions_dir.to_path_buf();
                    entry::write_files(&dir, &stand, &entry_of(&stand))?;
                    let (tx, mut rx) = mpsc::channel::<ToChild>(64);
                    let (ev_tx, events) = mpsc::channel::<FromChild>(64);
                    let kill = Arc::new(Notify::new());
                    self.kills.lock().unwrap().push(kill.clone());
                    if self.dies.contains(&stand.remote.session_id) {
                        kill.notify_one();
                    }
                    let socket = stand.socket.clone();
                    self.evs.lock().unwrap().push((pid, ev_tx.downgrade()));
                    let delivered = self.delivered.clone();
                    let mute = self.mute.clone();
                    tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                m = rx.recv() => match m {
                                    Some(ToChild::Update { name, status, suffix }) => {
                                        stand.remote.name = name;
                                        stand.suffix = suffix;
                                        stand.remote.status = status;
                                        entry::write_entry(&dir, pid, &entry_of(&stand)).unwrap();
                                    }
                                    Some(ToChild::Deliver { id, socket, line }) => {
                                        delivered.lock().unwrap().push((socket, line));
                                        if mute.load(Ordering::SeqCst) {
                                            continue;
                                        }
                                        let _ = ev_tx
                                            .send(FromChild::Delivered { id, ok: true, error: None })
                                            .await;
                                    }
                                    Some(ToChild::Stop {}) | None => break,
                                    Some(_) => {}
                                },
                                _ = kill.notified() => break,
                            }
                        }
                        entry::remove_files(&dir, pid);
                    });
                    Ok(ChildHandle {
                        pid,
                        socket,
                        tx,
                        events,
                    })
                }
            }
        }
    }

    fn peer(profile: &str, machine: &str, sid: &str, started: u64) -> RemotePeer {
        RemotePeer {
            machine: machine.into(),
            entry: PeerEntry {
                profile: profile.into(),
                session_id: sid.into(),
                job_id: String::new(),
                name: format!("task {sid}"),
                status: "idle".into(),
                kind: "interactive".into(),
                cwd: "/Users/me/proj".into(),
                started_at: Some(started),
            },
        }
    }

    fn manager(tmp: &Tmp, profiles: &[&str], spawner: Arc<Fake>) -> PeerManager {
        gated_manager(tmp, profiles, spawner).with_gate_open()
    }

    /// [`manager`] with the gate as a fresh agent has it: closed until it first runs.
    fn gated_manager(tmp: &Tmp, profiles: &[&str], spawner: Arc<Fake>) -> PeerManager {
        let profiles = profiles
            .iter()
            .map(|id| PeerProfile {
                id: id.to_string(),
                sessions_dir: tmp.sub(&format!("{id}/sessions")),
            })
            .collect();
        PeerManager::new(profiles, spawner, tmp.0.join("fleet/peers.json"))
            .with_fallback_sock_dir(tmp.sub("socks"))
    }

    fn read_json(p: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    /// Every `<pid>.json` in `dir`, parsed.
    pub(super) fn entries(dir: &Path) -> Vec<Value> {
        let mut out: Vec<Value> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                n.ends_with(".json")
                    && n.trim_end_matches(".json")
                        .bytes()
                        .all(|b| b.is_ascii_digit())
            })
            .map(|e| read_json(&e.path()))
            .collect();
        out.sort_by_key(|v| v["sessionId"].as_str().unwrap_or("").to_string());
        out
    }

    pub(super) async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
        for _ in 0..500 {
            if ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    fn state_pids(tmp: &Tmp) -> Vec<u64> {
        let v = read_json(&tmp.0.join("fleet/peers.json"));
        let mut p: Vec<u64> = v["pids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_u64().unwrap())
            .collect();
        p.sort();
        p
    }

    /// A real (unmarked) live entry for `pid`, its socket under `<tmp>/cc-socks`.
    fn put_real_entry(dir: &Path, tmp: &Tmp, pid: u32, sid: &str) {
        let socks = tmp.sub("cc-socks");
        let v = json!({
            "pid": pid, "sessionId": sid, "cwd": "/Users/me/p", "startedAt": 5,
            "procStart": entry::proc_start(pid).unwrap(), "version": "2.1.400",
            "peerProtocol": 1, "kind": "interactive", "entrypoint": "cli", "pidDomain": "darwin",
            "messagingSocketPath": socks.join(format!("{pid}.sock")).to_string_lossy(),
            "name": "local", "jobId": "j", "status": "busy",
        });
        std::fs::write(dir.join(format!("{pid}.json")), v.to_string()).unwrap();
    }

    fn gate_entry(socket: &str, protocol: Option<u64>) -> LiveEntry {
        LiveEntry {
            pid: 1,
            session_id: "s".into(),
            job_id: String::new(),
            name: String::new(),
            status: String::new(),
            kind: String::new(),
            cwd: String::new(),
            started_at: None,
            socket: PathBuf::from(socket),
            peer_protocol: protocol,
            version: None,
            entrypoint: None,
            pid_domain: None,
        }
    }

    #[test]
    fn gate_refuses_old_claude_and_other_protocols() {
        let ok = gate_entry("/tmp/cc-socks/1.sock", Some(1));
        assert!(peers_gate(Some("2.1.352"), &[]).is_err());
        assert!(peers_gate(None, &[]).is_err());
        assert!(peers_gate(Some("not a version"), &[]).is_err());
        assert_eq!(peers_gate(Some("2.1.353"), &[]), Ok(()));
        assert_eq!(peers_gate(Some("2.2.0"), std::slice::from_ref(&ok)), Ok(()));
        let other = gate_entry("/tmp/cc-socks/2.sock", Some(2));
        assert!(peers_gate(Some("2.1.353"), &[ok.clone(), other]).is_err());
        let none = gate_entry("/tmp/cc-socks/3.sock", None);
        assert!(peers_gate(Some("2.1.353"), &[none]).is_err());
        let elsewhere = gate_entry("/var/run/x/4.sock", Some(1));
        let err = peers_gate(Some("2.1.353"), &[ok, elsewhere]).unwrap_err();
        assert!(err.contains("cc-socks"), "{err}");
    }

    #[tokio::test]
    async fn a_profile_failing_the_gate_spawns_and_exports_nothing() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = gated_manager(&tmp, &["default", "work"], fake.clone());
        let versions = HashMap::from([
            ("default".to_string(), Some("2.1.352".to_string())),
            ("work".to_string(), Some("2.1.353".to_string())),
        ]);
        assert!(!m.gate_ran() && !m.gate_passed("work"));
        let gate = m.refresh_gate(&versions);
        assert!(m.gate_ran() && m.gate_passed("work") && !m.gate_passed("default"));
        assert!(gate.iter().any(|(id, r)| id == "default" && r.is_err()));
        assert!(gate.iter().any(|(id, r)| id == "work" && r.is_ok()));
        assert!(m.any_active());
        let peers = [
            peer("default", "mini-1", "aaaa1111-0000", 10),
            peer("work", "mini-2", "bbbb2222-0000", 20),
        ];
        m.apply("r1", &peers, Instant::now()).await.unwrap();
        assert_eq!(fake.spawned(), 1);
        assert_eq!(
            m.standins().await,
            vec![("work".into(), "mini-2".into(), "bbbb2222-0000".into())]
        );
        put_real_entry(
            &tmp.0.join("default/sessions"),
            &tmp,
            std::process::id(),
            "l-1",
        );
        assert!(m.export().is_empty(), "a gated-off profile exports nothing");
        assert_eq!(m.gate_and_export(&versions, &[]), Some(vec![]));
        let both = HashMap::from([
            ("default".to_string(), Some("2.1.353".to_string())),
            ("work".to_string(), Some("2.1.353".to_string())),
        ]);
        let exported = m.gate_and_export(&both, &[]).unwrap();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].session_id, "l-1");
        assert_eq!(m.export(), exported);

        // Both off: the running stand-in goes, and nothing is on.
        let off = HashMap::from([("work".to_string(), None)]);
        assert_eq!(m.gate_and_export(&off, &[]), None);
        assert!(!m.any_active());
        m.tick(Instant::now()).await;
        assert!(m.standins().await.is_empty());
    }

    #[tokio::test]
    async fn nothing_spawns_before_the_gate_first_runs_and_tick_catches_up() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = gated_manager(&tmp, &["work"], fake.clone());
        assert!(!m.any_active(), "the gate starts closed");
        let peers = [peer("work", "mini-2", "bbbb2222-0000", 20)];
        m.apply("r1", &peers, Instant::now()).await.unwrap();
        assert_eq!(fake.spawned(), 0);
        assert!(m.standins().await.is_empty());
        assert!(m.export().is_empty());

        let versions = HashMap::from([("work".to_string(), Some("2.1.353".to_string()))]);
        m.refresh_gate(&versions);
        m.tick(Instant::now()).await;
        assert_eq!(fake.spawned(), 1);
        assert_eq!(
            m.standins().await,
            vec![("work".into(), "mini-2".into(), "bbbb2222-0000".into())]
        );
    }

    #[tokio::test]
    async fn applied_rev_is_none_until_first_apply() {
        let tmp = Tmp::new();
        let m = manager(&tmp, &["default"], Fake::new(Mode::Emulated, tmp.sub("s")));
        assert_eq!(m.applied_rev(), None);
        m.apply("r1", &[], Instant::now()).await.unwrap();
        assert_eq!(m.applied_rev().as_deref(), Some("r1"));
        m.apply("r2", &[], Instant::now()).await.unwrap();
        assert_eq!(m.applied_rev().as_deref(), Some("r2"));
    }

    #[tokio::test]
    async fn apply_spawns_one_child_per_remote_peer_in_its_profile() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::InProcess, tmp.sub("s"));
        let m = manager(&tmp, &["default", "work"], fake.clone());
        let peers = [
            peer("default", "mini-1", "aaaa1111-0000", 10),
            peer("work", "mini-2", "bbbb2222-0000", 20),
            peer("other", "mini-1", "cccc3333-0000", 30),
        ];
        m.apply("r1", &peers, Instant::now()).await.unwrap();
        assert_eq!(fake.spawned(), 2);

        let d = entries(&tmp.0.join("default/sessions"));
        let w = entries(&tmp.0.join("work/sessions"));
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(d[0]["sessionId"], "aaaa1111-0000");
        assert_eq!(
            d[0]["name"], "task aaaa1111-0000",
            "a unique name shows plain"
        );
        assert_eq!(d[0]["pooltimePeer"]["machine"], "mini-1");
        assert_eq!(w[0]["sessionId"], "bbbb2222-0000");
        assert_eq!(w[0]["pooltimePeer"]["machine"], "mini-2");

        let mut keys = m.standins().await;
        keys.sort();
        assert_eq!(
            keys,
            vec![
                ("default".into(), "mini-1".into(), "aaaa1111-0000".into()),
                ("work".into(), "mini-2".into(), "bbbb2222-0000".into()),
            ]
        );
        // No live local entries: the fallback socket dir.
        assert!(fake
            .sock_dirs
            .lock()
            .unwrap()
            .iter()
            .all(|d| d == &tmp.0.join("socks")));
        assert_eq!(m.standin_pids(), HashSet::from([std::process::id()]));
        assert_eq!(state_pids(&tmp), vec![u64::from(std::process::id())]);

        // A second identical snapshot spawns nothing more.
        m.apply("r1", &peers, Instant::now()).await.unwrap();
        assert_eq!(fake.spawned(), 2);
    }

    #[tokio::test]
    async fn inbound_lines_come_out_of_next_event_with_their_key() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::InProcess, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake);
        m.apply(
            "r1",
            &[peer("default", "mini-1", "aaaa1111", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        let e = &entries(&tmp.0.join("default/sessions"))[0];
        let sock = PathBuf::from(e["messagingSocketPath"].as_str().unwrap());
        let mut c = tokio::net::UnixStream::connect(&sock).await.unwrap();
        c.write_all(b"{\"hello\":1}\n").await.unwrap();
        drop(c);
        let got = tokio::time::timeout(Duration::from_secs(10), m.next_event())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            got,
            (
                ("default".into(), "mini-1".into(), "aaaa1111".into()),
                FromChild::Inbound {
                    line: "{\"hello\":1}".into()
                }
            )
        );
    }

    #[tokio::test]
    async fn standins_show_the_machine_only_when_a_name_is_shared_or_missing() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        // A live local session named "local".
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        let named = |machine: &str, sid: &str, name: &str| {
            let mut p = peer("default", machine, sid, 1);
            p.entry.name = name.into();
            p
        };
        let names = || -> HashMap<String, String> {
            entries(&dir)
                .into_iter()
                .filter(|e| e["pooltimePeer"].is_object())
                .map(|e| {
                    let sid = e["sessionId"].as_str().unwrap().to_string();
                    (sid, e["name"].as_str().unwrap().to_string())
                })
                .collect()
        };
        let mut peers = vec![
            named("mini-1", "solo1111", "solo"),
            named("mini-1", "loca1111", "Local"),
            named("mini-1", "apia1111", "api"),
            named("mini-2", "apib2222", "api"),
            named("mini-2", "dddd2222-x", "  "),
        ];
        m.apply("r1", &peers, Instant::now()).await.unwrap();
        let want: HashMap<String, String> = [
            ("solo1111", "solo"),
            ("loca1111", "Local (mini-1)"),
            ("apia1111", "api (mini-1)"),
            ("apib2222", "api (mini-2)"),
            ("dddd2222-x", "dddd2222 (mini-2)"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        assert_eq!(
            names(),
            want,
            "unique plain; shared, local or missing names suffixed"
        );
        let pids: Vec<Value> = entries(&dir).iter().map(|e| e["pid"].clone()).collect();

        // Sticky: the collision goes (one "api" renamed), the suffixes stay.
        peers[3] = named("mini-2", "apib2222", "web");
        // Late collision: a second "solo" turns up; the first is renamed in place.
        peers.push(named("mini-2", "solo2222", "solo"));
        m.apply("r2", &peers, Instant::now()).await.unwrap();
        eventually("the renames", || {
            let n = names();
            n.get("apib2222").map(String::as_str) == Some("web (mini-2)")
                && n.get("solo1111").map(String::as_str) == Some("solo (mini-1)")
        })
        .await;
        let n = names();
        assert_eq!(n["apia1111"], "api (mini-1)");
        assert_eq!(n["solo2222"], "solo (mini-2)");
        let now: Vec<Value> = entries(&dir)
            .iter()
            .filter(|e| e["sessionId"] != "solo2222")
            .map(|e| e["pid"].clone())
            .collect();
        assert_eq!(now, pids, "renamed in place, not respawned");
        assert_eq!(fake.spawned(), 6);

        // What a message or notice from a plain stand-in says.
        let c = m
            .child_ref(&key("default", "mini-1", "apia1111"))
            .await
            .unwrap();
        assert_eq!(c.target, "api on mini-1");

        // Only a clash sticks: a nameless session that gets a unique name drops the machine.
        peers[4] = named("mini-2", "dddd2222-x", "docs");
        m.apply("r3", &peers, Instant::now()).await.unwrap();
        eventually("the named session", || {
            names().get("dddd2222-x").map(String::as_str) == Some("docs")
        })
        .await;
    }

    #[tokio::test]
    async fn a_session_that_moves_machines_keeps_its_plain_name() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        let mut p = peer("default", "mini-1", "aaaa1111", 1);
        p.entry.name = "api".into();
        m.apply("r1", std::slice::from_ref(&p), Instant::now())
            .await
            .unwrap();
        assert_eq!(entries(&dir)[0]["name"], "api");
        // Listed on mini-2 with the same start (not known to be newer): the old stand-in
        // waits out the grace, but the new one doesn't clash with it.
        let mut same = p.clone();
        same.machine = "mini-2".into();
        m.apply("r2", std::slice::from_ref(&same), Instant::now())
            .await
            .unwrap();
        assert_eq!(m.standins().await.len(), 2);
        let n = entries(&dir);
        assert!(n.iter().all(|e| e["name"] == "api"), "{n:?}");
        m.release_session("aaaa1111", Duration::ZERO, Duration::from_secs(1))
            .await;
        m.unhold("aaaa1111").await;
        // It moves to mini-2 (started there later): the old stand-in goes at once (no grace),
        // and the new one doesn't clash with it.
        m.apply("r3", std::slice::from_ref(&p), Instant::now())
            .await
            .unwrap();
        p.machine = "mini-2".into();
        p.entry.started_at = Some(2);
        m.apply("r4", std::slice::from_ref(&p), Instant::now())
            .await
            .unwrap();
        assert_eq!(
            m.standins().await,
            vec![key("default", "mini-2", "aaaa1111")]
        );
        eventually("one entry for the session", || entries(&dir).len() == 1).await;
        let e = &entries(&dir)[0];
        assert_eq!(e["name"], "api");
        assert_eq!(e["pooltimePeer"]["machine"], "mini-2");
    }

    #[tokio::test]
    async fn a_session_listed_on_two_machines_gets_one_plain_standin() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        let mut old = peer("default", "mini-1", "aaaa1111", 1);
        old.entry.name = "api".into();
        m.apply("r1", std::slice::from_ref(&old), Instant::now())
            .await
            .unwrap();
        // Moved to mini-2 (started later there), still listed on mini-1 until it reports.
        let mut new = old.clone();
        new.machine = "mini-2".into();
        new.entry.started_at = Some(2);
        let both = [old.clone(), new.clone()];
        m.apply("r2", &both, Instant::now()).await.unwrap();
        assert_eq!(
            m.standins().await,
            vec![key("default", "mini-2", "aaaa1111")]
        );
        eventually("one entry", || entries(&dir).len() == 1).await;
        assert_eq!(entries(&dir)[0]["name"], "api", "no clash with itself");
        // Once mini-1 stops listing it, the name stays plain (nothing stuck).
        m.apply("r3", std::slice::from_ref(&new), Instant::now())
            .await
            .unwrap();
        assert_eq!(entries(&dir)[0]["name"], "api");
        assert_eq!(fake.spawned(), 2);
    }

    #[tokio::test]
    async fn a_stale_listing_elsewhere_does_not_stop_a_newer_standin_at_once() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let mut current = peer("default", "mini-2", "aaaa1111", 2);
        current.entry.name = "api".into();
        let t0 = Instant::now();
        m.apply("r1", std::slice::from_ref(&current), t0)
            .await
            .unwrap();
        // mini-2 blips out of the snapshot while a stale, older listing on mini-1 shows up.
        let mut stale = current.clone();
        stale.machine = "mini-1".into();
        stale.entry.started_at = Some(1);
        m.apply("r2", std::slice::from_ref(&stale), t0)
            .await
            .unwrap();
        let k = key("default", "mini-2", "aaaa1111");
        assert!(m.standins().await.contains(&k), "kept within the grace");
        // Back before the grace runs out: the same stand-in.
        m.apply(
            "r3",
            std::slice::from_ref(&current),
            t0 + Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(m.standins().await, vec![k]);
        assert_eq!(
            fake.spawned(),
            2,
            "only the stale listing's own stand-in was added"
        );
    }

    #[tokio::test]
    async fn apply_updates_name_and_status_in_place() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::InProcess, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let mut p = peer("default", "mini-1", "aaaa1111", 1);
        m.apply("r1", std::slice::from_ref(&p), Instant::now())
            .await
            .unwrap();
        let dir = tmp.0.join("default/sessions");
        assert_eq!(entries(&dir)[0]["status"], "idle");
        p.entry.name = "renamed".into();
        p.entry.status = "busy".into();
        m.apply("r2", std::slice::from_ref(&p), Instant::now())
            .await
            .unwrap();
        eventually("the update", || {
            let e = &entries(&dir)[0];
            e["name"] == "renamed" && e["status"] == "busy"
        })
        .await;
        assert_eq!(fake.spawned(), 1);
        assert_eq!(entries(&dir).len(), 1);
    }

    #[tokio::test]
    async fn removed_peer_survives_the_grace_then_stops() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let t0 = Instant::now();
        m.apply("r1", &[peer("default", "mini-1", "aaaa1111", 1)], t0)
            .await
            .unwrap();
        let dir = tmp.0.join("default/sessions");
        assert_eq!(entries(&dir).len(), 1);
        m.apply("r2", &[], t0).await.unwrap();
        m.apply("r2", &[], t0 + Duration::from_secs(14))
            .await
            .unwrap();
        assert_eq!(m.standins().await.len(), 1);
        assert_eq!(entries(&dir).len(), 1);
        // The grace also runs out on a tick, without a new snapshot.
        m.tick(t0 + Duration::from_secs(16)).await;
        assert!(m.standins().await.is_empty());
        // Its pid stays recorded until the child is really gone.
        eventually("the child to clean up", || {
            entries(&dir).is_empty() && m.standin_pids().is_empty() && state_pids(&tmp).is_empty()
        })
        .await;

        // Coming back within the grace keeps the same child.
        m.apply("r3", &[peer("default", "mini-1", "bbbb2222", 1)], t0)
            .await
            .unwrap();
        m.apply("r4", &[], t0 + Duration::from_secs(1))
            .await
            .unwrap();
        m.apply(
            "r5",
            &[peer("default", "mini-1", "bbbb2222", 1)],
            t0 + Duration::from_secs(10),
        )
        .await
        .unwrap();
        m.apply("r6", &[], t0 + Duration::from_secs(20))
            .await
            .unwrap();
        m.apply("r6", &[], t0 + Duration::from_secs(34))
            .await
            .unwrap();
        assert_eq!(m.standins().await.len(), 1);
        assert_eq!(fake.spawned(), 2);
    }

    #[tokio::test]
    async fn a_released_session_loses_its_standin_and_gets_none() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let t0 = Instant::now();
        let snapshot = [
            peer("default", "laptop", "aaaa1111", 1),
            peer("default", "laptop", "bbbb2222", 2),
        ];
        m.apply("r1", &snapshot, t0).await.unwrap();
        let dir = tmp.0.join("default/sessions");
        assert_eq!(entries(&dir).len(), 2);
        let n = m
            .release_session("aaaa1111", Duration::from_secs(60), Duration::from_secs(5))
            .await;
        assert_eq!(n, 1);
        // Its entry is gone at once (not after the removal grace); the other stays.
        let left = entries(&dir);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0]["sessionId"], "bbbb2222");
        // The same snapshot again (the source's export not caught up yet) makes no new one.
        m.apply("r1", &snapshot, t0 + Duration::from_secs(1))
            .await
            .unwrap();
        m.tick(t0 + Duration::from_secs(2)).await;
        assert_eq!(fake.spawned(), 2);
        assert_eq!(m.standins().await.len(), 1);
        // Nothing to release: nothing waits.
        assert_eq!(
            m.release_session("cccc3333", Duration::ZERO, Duration::from_secs(5))
                .await,
            0
        );
    }

    #[tokio::test]
    async fn an_unheld_session_gets_its_standin_back_at_once() {
        // A session moved here holds its stand-in off; when it moves away again before the
        // hold ends, the machine must stand in for it on its new machine straight away.
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let t0 = Instant::now();
        let snapshot = [peer("default", "laptop", "aaaa1111", 1)];
        m.apply("r1", &snapshot, t0).await.unwrap();
        m.release_session("aaaa1111", Duration::from_secs(600), Duration::from_secs(5))
            .await;
        assert_eq!(m.standins().await.len(), 0);
        // Its stand-in died young meanwhile (the move's cleanup removed its job under it): no
        // backoff once the hold ends.
        {
            let mut reg = m.shared.registry.lock().await;
            let key = (
                "default".to_owned(),
                "laptop".to_owned(),
                "aaaa1111".to_owned(),
            );
            reg.failed(&key, t0);
            reg.failed(&key, t0);
        }
        m.unhold("aaaa1111").await;
        m.apply("r2", &snapshot, t0 + Duration::from_secs(1))
            .await
            .unwrap();
        m.tick(t0 + Duration::from_secs(2)).await;
        assert_eq!(m.standins().await.len(), 1);
    }

    #[tokio::test]
    async fn cap_keeps_the_64_newest() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default", "work"], fake.clone());
        let mut peers: Vec<RemotePeer> = (1..=70u64)
            .map(|i| peer("default", "mini-1", &format!("s{i:03}"), i * 1000))
            .collect();
        peers.push(peer("work", "mini-1", "w001", 1));
        m.apply("r1", &peers, Instant::now()).await.unwrap();
        let keys = m.standins().await;
        let default: HashSet<String> = keys
            .iter()
            .filter(|k| k.0 == "default")
            .map(|k| k.2.clone())
            .collect();
        let want: HashSet<String> = (7..=70).map(|i| format!("s{i:03}")).collect();
        assert_eq!(default, want);
        // The cap is per profile.
        assert!(keys.iter().any(|k| k.0 == "work"));
        assert_eq!(entries(&tmp.0.join("default/sessions")).len(), 64);
        assert_eq!(m.standin_pids().len(), 65);
    }

    #[tokio::test]
    async fn never_publishes_a_live_local_session_id() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        m.apply(
            "r1",
            &[
                peer("default", "mini-1", "local-1", 2),
                peer("default", "mini-1", "remote-1", 1),
            ],
            Instant::now(),
        )
        .await
        .unwrap();
        let ids: Vec<String> = m.standins().await.into_iter().map(|k| k.2).collect();
        assert_eq!(ids, vec!["remote-1".to_string()]);
        // Stand-in sockets go beside the real sessions' sockets.
        assert_eq!(fake.sock_dirs.lock().unwrap()[0], tmp.0.join("cc-socks"));

        // A session that moves here: its stand-in goes at once, no grace.
        let sleeper = Guard(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        put_real_entry(&dir, &tmp, sleeper.0.id(), "remote-1");
        m.apply(
            "r2",
            &[peer("default", "mini-1", "remote-1", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        assert!(m.standins().await.is_empty());
        drop(sleeper);
    }

    /// Kills the child when dropped.
    pub(super) struct Guard(pub(super) std::process::Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[tokio::test]
    async fn export_skips_own_standins() {
        let tmp = Tmp::new();
        let sleeper = Guard(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        let mut fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        {
            let f = Arc::get_mut(&mut fake).unwrap();
            f.unmarked = true;
            f.pids.lock().unwrap().push(sleeper.0.id());
        }
        let m = manager(&tmp, &["default"], fake);
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        m.apply(
            "r1",
            &[peer("default", "mini-1", "remote-1", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        // The stand-in's entry looks real (live pid, its own procStart, a cc-socks socket and,
        // here, no marker): only the registry keeps it out.
        assert_eq!(entries(&dir).len(), 2);
        let out = m.export();
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].profile, "default");
        assert_eq!(out[0].session_id, "local-1");
        assert_eq!(out[0].name, "local");
        assert_eq!(out[0].status, "busy");
    }

    #[tokio::test]
    async fn child_that_dies_is_removed_and_respawned_on_next_apply() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let peers = [peer("default", "mini-1", "aaaa1111", 1)];
        let t0 = Instant::now();
        m.apply("r1", &peers, t0).await.unwrap();
        let dir = tmp.0.join("default/sessions");
        fake.kills.lock().unwrap()[0].notify_one();
        eventually("the dead child to leave the registry", || {
            m.standin_pids().is_empty()
        })
        .await;
        assert!(m.standins().await.is_empty());
        assert!(entries(&dir).is_empty());
        // It died within 10 s of starting: a crash, so it backs off like a failed spawn.
        m.apply("r1", &peers, t0).await.unwrap();
        assert_eq!(fake.spawned(), 1);
        m.tick(Instant::now() + Duration::from_secs(31)).await;
        assert_eq!(fake.spawned(), 2);
        assert_eq!(m.standins().await.len(), 1);
    }

    #[tokio::test]
    async fn child_dying_before_insert_is_not_registered() {
        let tmp = Tmp::new();
        let mut fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        {
            let f = Arc::get_mut(&mut fake).unwrap();
            f.dies.push("dies".into());
            f.slow.push("slow".into());
        }
        let m = manager(&tmp, &["default"], fake.clone());
        let peers = [
            peer("default", "mini-1", "dies", 2),
            peer("default", "mini-1", "slow", 1),
        ];
        let t0 = Instant::now();
        m.apply("r1", &peers, t0).await.unwrap();
        let slow = (
            "default".to_string(),
            "mini-1".to_string(),
            "slow".to_string(),
        );
        // Whenever the dead one's exit is noticed, it doesn't stay registered.
        for _ in 0..100 {
            if m.standins().await == vec![slow.clone()] {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(m.standins().await, vec![slow.clone()]);
        eventually("only the slow child's pid", || m.standin_pids().len() == 1).await;
        assert_eq!(fake.spawned(), 2);
        // A crash backs off, then a tick respawns it.
        m.tick(t0 + Duration::from_secs(5)).await;
        assert_eq!(fake.spawned(), 2);
        m.tick(Instant::now() + Duration::from_secs(31)).await;
        assert_eq!(fake.spawned(), 3);
    }

    fn command_of(pid: u32) -> String {
        let out = std::process::Command::new("/bin/ps")
            .args(["-o", "command=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[tokio::test]
    async fn cleanup_removes_marked_entries_and_sockets() {
        let tmp = Tmp::new();
        let m = manager(&tmp, &["default"], Fake::new(Mode::Emulated, tmp.sub("s")));
        let dir = tmp.0.join("default/sessions");
        let socks = tmp.sub("cc-socks");
        let marked = |pid: u32, sock: &Path| {
            let s = StandIn {
                pid,
                proc_start: "x".into(),
                socket: sock.to_path_buf(),
                machine: "mini-1".into(),
                remote: peer("default", "mini-1", &format!("s{pid}"), 1).entry,
                template: EntryTemplate::default(),
                suffix: true,
                alias: false,
            };
            entry::write_files(&dir, &s, &s.entry_json(1, 1, 1)).unwrap();
        };
        let bind = |p: &Path| std::os::unix::net::UnixListener::bind(p).unwrap();

        // 1. A leftover stand-in process of ours: killed.
        let mut ours = Guard(
            std::process::Command::new("/bin/bash")
                .args(["-c", "exec -a 'pooltime agent peer' /bin/sleep 30"])
                .spawn()
                .unwrap(),
        );
        let p1 = ours.0.id();
        let start = std::time::Instant::now();
        while !command_of(p1).contains("agent peer") {
            assert!(start.elapsed() < Duration::from_secs(5), "exec -a");
            std::thread::sleep(Duration::from_millis(10));
        }
        let s1 = socks.join("1.sock");
        let _l1 = bind(&s1);
        marked(p1, &s1);
        // 2. A marked entry whose pid is someone else's process now: not signalled, files go.
        let other = Guard(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        let p2 = other.0.id();
        let s2 = socks.join("2.sock");
        let _l2 = bind(&s2);
        marked(p2, &s2);
        // 3. A dead pid recorded in peers.json, entry without the marker.
        let p3 = 2_000_000_001u32;
        let s3 = socks.join("3.sock");
        let _l3 = bind(&s3);
        std::fs::write(
            dir.join(format!("{p3}.json")),
            json!({"pid": p3, "messagingSocketPath": s3.to_string_lossy()}).to_string(),
        )
        .unwrap();
        std::fs::write(dir.join(format!("{p3}.abc.key")), "{}").unwrap();
        // 4. A real session of the owner: untouched (its pid is not recorded, no marker).
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        // 5. A recorded pid that is alive but not a stand-in (pid reuse): left alone.
        let reused = Guard(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        let p5 = reused.0.id();
        std::fs::write(
            dir.join(format!("{p5}.json")),
            json!({"pid": p5, "sessionId": "real"}).to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(tmp.0.join("fleet")).unwrap();
        std::fs::write(
            tmp.0.join("fleet/peers.json"),
            json!({"pids": [p3, p5]}).to_string(),
        )
        .unwrap();

        let n = m.cleanup_on_start().await.unwrap();
        assert_eq!(n, 3);

        // The stand-in process got SIGTERM.
        let status = {
            let start = std::time::Instant::now();
            loop {
                if let Some(s) = ours.0.try_wait().unwrap() {
                    break s;
                }
                assert!(start.elapsed() < Duration::from_secs(5), "not terminated");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGTERM));
        // The other process lives on.
        assert!(command_of(p2).contains("sleep"));

        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let mut want = vec![format!("{}.json", std::process::id()), format!("{p5}.json")];
        want.sort();
        assert_eq!(left, want);
        assert!(!s1.exists() && !s2.exists() && !s3.exists());
        assert!(state_pids(&tmp).is_empty());
        drop((other, reused));
    }

    /// Fails every spawn; the first one hangs until released.
    struct Flaky {
        calls: AtomicU32,
        entered: Notify,
        release: Notify,
        hang_first: bool,
    }

    #[async_trait]
    impl Spawner for Flaky {
        async fn spawn(&self, _: &Path, _: &Path, _: ToChild) -> anyhow::Result<ChildHandle> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 && self.hang_first {
                self.entered.notify_one();
                self.release.notified().await;
            }
            anyhow::bail!("broken binary")
        }
    }

    #[tokio::test]
    async fn failing_spawner_backs_off_and_does_not_block_the_registry() {
        let tmp = Tmp::new();
        let flaky = Arc::new(Flaky {
            calls: AtomicU32::new(0),
            entered: Notify::new(),
            release: Notify::new(),
            hang_first: true,
        });
        let m = Arc::new(
            PeerManager::new(
                vec![PeerProfile {
                    id: "default".into(),
                    sessions_dir: tmp.sub("default/sessions"),
                }],
                flaky.clone(),
                tmp.0.join("fleet/peers.json"),
            )
            .with_fallback_sock_dir(tmp.sub("socks"))
            .with_gate_open(),
        );
        let t0 = Instant::now();
        let peers = vec![peer("default", "mini-1", "aaaa1111", 1)];
        let applying = {
            let (m, peers) = (m.clone(), peers.clone());
            tokio::spawn(async move { m.apply("r1", &peers, t0).await })
        };
        flaky.entered.notified().await;
        // The spawn hangs; the registry stays available.
        let keys = tokio::time::timeout(Duration::from_secs(1), m.standins())
            .await
            .expect("standins() blocked behind a spawn");
        assert!(keys.is_empty());
        flaky.release.notify_one();
        applying.await.unwrap().unwrap();
        assert_eq!(flaky.calls.load(Ordering::SeqCst), 1);

        // Backoff: 30 s, then 60 s.
        let at = |s: u64| t0 + Duration::from_secs(s);
        m.tick(at(10)).await;
        m.apply("r2", &peers, at(29)).await.unwrap();
        assert_eq!(flaky.calls.load(Ordering::SeqCst), 1);
        m.tick(at(31)).await;
        assert_eq!(flaky.calls.load(Ordering::SeqCst), 2);
        m.tick(at(31 + 59)).await;
        assert_eq!(flaky.calls.load(Ordering::SeqCst), 2);
        m.tick(at(31 + 61)).await;
        assert_eq!(flaky.calls.load(Ordering::SeqCst), 3);
        assert!(m.standins().await.is_empty());
    }

    #[test]
    fn peer_command_is_pooltime_agent_peer() {
        assert!(is_peer_command(
            "/usr/local/bin/pooltime agent peer --sessions-dir /x --sock-dir /y"
        ));
        // Paths with spaces are not supported (argv is split on whitespace).
        assert!(!is_peer_command("/Users/me/My Apps/pooltime agent peer"));
        assert!(!is_peer_command("/usr/local/bin/pooltime agent"));
        assert!(is_peer_command("pooltime agent peer 30"));
        assert!(!is_peer_command("/usr/bin/other agent peer"));
        assert!(!is_peer_command("/bin/sleep 30 agent peer"));
        assert!(!is_peer_command("pooltime agent run"));
        assert!(!is_peer_command("notpooltime agent peer"));
    }

    // ---- messaging ----

    /// Answers from a script (Ok once it runs out) and records every request.
    #[derive(Default)]
    struct FakeRelay {
        sent: StdMutex<Vec<SendRequest>>,
        answers: StdMutex<std::collections::VecDeque<Result<(), RelayError>>>,
        /// Answer this to everything once the script runs out (default Ok).
        always: Option<RelayError>,
    }

    impl FakeRelay {
        fn answering(answers: Vec<Result<(), RelayError>>) -> FakeRelay {
            FakeRelay {
                answers: StdMutex::new(answers.into()),
                ..FakeRelay::default()
            }
        }
        fn failing(e: RelayError) -> FakeRelay {
            FakeRelay {
                always: Some(e),
                ..FakeRelay::default()
            }
        }
        fn sent(&self) -> Vec<SendRequest> {
            self.sent.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Relay for FakeRelay {
        async fn send(&self, req: SendRequest) -> Result<(), RelayError> {
            self.sent.lock().unwrap().push(req);
            if let Some(a) = self.answers.lock().unwrap().pop_front() {
                return a;
            }
            match &self.always {
                Some(e) => Err(e.clone()),
                None => Ok(()),
            }
        }
    }

    /// A line as Claude Code writes it, from `from_sock`.
    pub(super) fn peer_line(
        from_sock: &Path,
        msg_id: &str,
        body: &str,
        mode: Option<&str>,
    ) -> String {
        let from = format!("uds:{}", from_sock.display());
        let mode = mode.map_or(String::new(), |m| format!(" from-mode=\"{m}\""));
        json!({
            "msgV": 1, "msg_id": msg_id, "type": "user",
            "message": {"role": "user", "content": format!(
                "<cross-session-message from=\"{from}\" hop-chain=\"abc123\" from-name=\"local\"{mode}>\n{body}\n</cross-session-message>"
            )},
            "priority": "next", "from": from, "config_dir_id": "cfg1",
        })
        .to_string()
    }

    fn key(profile: &str, machine: &str, sid: &str) -> StandInKey {
        (profile.into(), machine.into(), sid.into())
    }

    pub(super) fn content_of(line: &str) -> String {
        let v: Value = serde_json::from_str(line).unwrap();
        v["message"]["content"].as_str().unwrap().to_string()
    }

    /// The socket of the stand-in entry for `sid` in `dir`.
    pub(super) fn standin_sock(dir: &Path, sid: &str) -> PathBuf {
        let e = entries(dir)
            .into_iter()
            .find(|e| e["sessionId"] == sid)
            .expect("stand-in entry");
        PathBuf::from(e["messagingSocketPath"].as_str().unwrap())
    }

    fn real_sock(tmp: &Tmp, pid: u32) -> PathBuf {
        tmp.0.join("cc-socks").join(format!("{pid}.sock"))
    }

    fn args(to: &str, from_machine: &str, from: &str, line: &str) -> PeerDeliverArgs {
        PeerDeliverArgs {
            profile: "default".into(),
            to_session: to.into(),
            from_machine: from_machine.into(),
            from_session: from.into(),
            from_name: format!("task {from}"),
            hop: 1,
            line: line.into(),
            wakes: false,
        }
    }

    const REMOTE_SOCK: &str = "/tmp/cc-socks/10001.sock";

    #[test]
    fn send_request_wire_format() {
        let r = SendRequest {
            profile: "p".into(),
            to_machine: "m".into(),
            to_session: "t".into(),
            from_session: "f".into(),
            line: "l".into(),
        };
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            json!({"profile": "p", "to_machine": "m", "to_session": "t", "from_session": "f", "line": "l"})
        );
        let c = Command::PeerDeliver {
            profile: "p".into(),
            to_session: "t".into(),
            from_machine: "m".into(),
            from_session: "f".into(),
            from_name: "n".into(),
            hop: 1,
            line: "l".into(),
            wakes: false,
        };
        let a = PeerDeliverArgs::from_command(&c).unwrap();
        assert_eq!(
            (a.profile.as_str(), a.hop, a.from_name.as_str()),
            ("p", 1, "n")
        );
    }

    #[tokio::test]
    async fn inbound_from_a_real_session_is_relayed_with_its_session_id() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake);
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        m.apply(
            "r1",
            &[peer("default", "mini-1", "aaaa1111", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        let line = peer_line(
            &real_sock(&tmp, std::process::id()),
            "m1",
            "hi",
            Some("plan"),
        );
        let relay = FakeRelay::default();
        let out = m
            .on_inbound(&key("default", "mini-1", "aaaa1111"), &line, &relay)
            .await;
        assert_eq!(out, InboundOutcome::Sent);
        assert_eq!(
            relay.sent(),
            vec![SendRequest {
                profile: "default".into(),
                to_machine: "mini-1".into(),
                to_session: "aaaa1111".into(),
                from_session: "local-1".into(),
                line,
            }]
        );
    }

    #[tokio::test]
    async fn inbound_from_a_standin_socket_is_dropped() {
        let tmp = Tmp::new();
        let sleeper = Guard(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        let mut fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        {
            // The second stand-in's entry looks real: live pid, no marker, a cc-socks socket.
            let f = Arc::get_mut(&mut fake).unwrap();
            f.unmarked = true;
            f.pids.lock().unwrap().push(sleeper.0.id());
        }
        let m = manager(&tmp, &["default"], fake);
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        m.apply(
            "r1",
            &[
                peer("default", "mini-1", "aaaa1111", 2),
                peer("default", "mini-2", "bbbb2222", 1),
            ],
            Instant::now(),
        )
        .await
        .unwrap();
        let from = standin_sock(&dir, "bbbb2222");
        assert!(from.starts_with(tmp.0.join("cc-socks")));
        let relay = FakeRelay::default();
        let out = m
            .on_inbound(
                &key("default", "mini-1", "aaaa1111"),
                &peer_line(&from, "m1", "loop", None),
                &relay,
            )
            .await;
        assert!(matches!(out, InboundOutcome::Dropped(_)), "{out:?}");
        assert!(relay.sent().is_empty());
    }

    #[tokio::test]
    async fn inbound_from_unknown_socket_is_dropped() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake);
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        m.apply(
            "r1",
            &[peer("default", "mini-1", "aaaa1111", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        let relay = FakeRelay::default();
        let k = key("default", "mini-1", "aaaa1111");
        let unknown = tmp.0.join("cc-socks/999.sock");
        let good = peer_line(&real_sock(&tmp, std::process::id()), "m1", "hi", None);
        for (k, line) in [
            (k.clone(), peer_line(&unknown, "m1", "hi", None)),
            (k.clone(), "not a peer line".to_string()),
            (key("other", "mini-1", "aaaa1111"), good),
        ] {
            let out = m.on_inbound(&k, &line, &relay).await;
            assert!(matches!(out, InboundOutcome::Dropped(_)), "{out:?}");
        }
        assert!(relay.sent().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn failed_relay_notices_are_capped_per_kind_and_count_the_rest() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        m.apply(
            "r1",
            &[
                peer("default", "mini-1", "aaaa1111", 2),
                peer("default", "mini-2", "bbbb2222", 1),
            ],
            Instant::now(),
        )
        .await
        .unwrap();
        let sender = real_sock(&tmp, std::process::id());
        let line = peer_line(&sender, "m1", "hi", Some("plan"));
        let k = key("default", "mini-1", "aaaa1111");
        let relay = FakeRelay::failing(RelayError::Refused("session is not running".into()));

        let out = m.on_inbound(&k, &line, &relay).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        let got = fake.delivered.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, sender);
        let notice = crate::fleet::peers::line::parse(&got[0].1).unwrap();
        assert_eq!(
            notice.from,
            format!("uds:{}", standin_sock(&dir, "aaaa1111").display())
        );
        assert_eq!(notice.from_mode.as_deref(), Some("plan"));
        let c = content_of(&got[0].1);
        assert!(c.contains("from-name=\"task aaaa1111\""), "{c}");
        assert!(
            c.contains(
                "[pooltime] message to task aaaa1111 on mini-1 not delivered: session is not \
                 running. This is an automatic notice, don't reply."
            ),
            "{c}"
        );

        // Within 30 s: no second notice of that kind, but other kinds get theirs.
        tokio::time::advance(Duration::from_secs(10)).await;
        for _ in 0..2 {
            let out = m.on_inbound(&k, &line, &relay).await;
            assert_eq!(out, InboundOutcome::Failed { notice_sent: false });
        }
        assert_eq!(fake.delivered.lock().unwrap().len(), 1);
        let timeout = FakeRelay::failing(RelayError::Timeout);
        let out = m.on_inbound(&k, &line, &timeout).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        assert_eq!(fake.delivered.lock().unwrap().len(), 2);

        // After it: one more, counting the two in between.
        tokio::time::advance(Duration::from_secs(21)).await;
        let out = m.on_inbound(&k, &line, &relay).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        let last = fake.delivered.lock().unwrap().last().unwrap().1.clone();
        assert!(
            content_of(&last).contains(
                "not delivered: session is not running. 2 earlier messages to it failed the \
                 same way without a notice. This is an automatic notice, don't reply."
            ),
            "{}",
            content_of(&last)
        );
        // The count starts again.
        tokio::time::advance(Duration::from_secs(31)).await;
        m.on_inbound(&k, &line, &relay).await;
        let last = fake.delivered.lock().unwrap().last().unwrap().1.clone();
        assert!(
            !content_of(&last).contains("earlier"),
            "{}",
            content_of(&last)
        );

        // The cap is per target; a timeout says it may still arrive; mode defaults to bypass.
        let out = m
            .on_inbound(
                &key("default", "mini-2", "bbbb2222"),
                &peer_line(&sender, "m2", "hi", None),
                &timeout,
            )
            .await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        let last = fake.delivered.lock().unwrap().last().unwrap().1.clone();
        let notice = crate::fleet::peers::line::parse(&last).unwrap();
        assert_eq!(notice.from_mode.as_deref(), Some("bypass"));
        assert!(content_of(&last).contains(
            "message to task bbbb2222 on mini-2 not delivered: its delivery was not confirmed; it \
             may still arrive, don't resend. This is an automatic notice, don't reply."
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_notice_that_could_not_be_written_does_not_start_the_cap() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        let k = key("default", "mini-1", "aaaa1111");
        let line = peer_line(&real_sock(&tmp, std::process::id()), "m1", "hi", None);
        let relay = FakeRelay::failing(RelayError::Refused("nope".into()));
        let notices = || m.notices.lock().unwrap().len();
        m.apply(
            "r1",
            &[peer("default", "mini-1", "aaaa1111", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        // Its stand-in can't write (its pipe is gone, as when it exits mid-relay).
        let standin = m.child_ref(&k).await.unwrap();
        standin.exited.store(true, Ordering::SeqCst);
        let out = m.on_inbound(&k, &line, &relay).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: false });
        assert_eq!(notices(), 1);
        standin.exited.store(false, Ordering::SeqCst);
        // So the next failure, at once, is reported, counting the one that wasn't.
        let out = m.on_inbound(&k, &line, &relay).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        let last = fake.delivered.lock().unwrap().last().unwrap().1.clone();
        assert!(
            content_of(&last).contains("1 earlier message to it failed the same way"),
            "{}",
            content_of(&last)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_line_whose_standin_is_gone_still_gets_a_notice() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        m.apply(
            "r1",
            &[
                peer("default", "mini-1", "aaaa1111", 2),
                peer("default", "mini-0", "0000aaaa", 1),
                peer("default", "mini-1", "cccc1111", 1),
            ],
            Instant::now(),
        )
        .await
        .unwrap();
        let sender = real_sock(&tmp, std::process::id());
        let line = peer_line(&sender, "m1", "hi", None);
        let relay = FakeRelay::default();
        let gone = key("default", "mini-1", "aaaa1111");
        // Its stand-in stops (its session moved here) before the line is handled.
        m.release_session("aaaa1111", Duration::from_secs(60), Duration::from_secs(1))
            .await;
        assert!(m.child_ref(&gone).await.is_none());

        let out = m.on_inbound(&gone, &line, &relay).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        assert!(relay.sent().is_empty(), "nothing relayed");
        let got = fake.delivered.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, sender);
        // Written by another stand-in, one of the target's machine first, saying plainly who
        // it comes from and where a reply would go.
        let notice = crate::fleet::peers::line::parse(&got[0].1).unwrap();
        assert_eq!(
            notice.from,
            format!("uds:{}", standin_sock(&dir, "cccc1111").display())
        );
        let c = content_of(&got[0].1);
        assert!(
            c.contains(
                "[pooltime] This automatic notice is from pooltime, not from task cccc1111: \
                 message to task aaaa1111 on mini-1 not delivered: that session is gone from here"
            ),
            "{c}"
        );
        assert!(
            c.contains(
                "It comes through task cccc1111's stand-in because the target's is gone, so a \
                 reply would go to task cccc1111; don't reply."
            ),
            "{c}"
        );

        // Unknown to the snapshot too: its short id and machine.
        let out = m
            .on_inbound(&key("default", "mini-9", "zzzz9999-1"), &line, &relay)
            .await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        let last = fake.delivered.lock().unwrap().last().unwrap().1.clone();
        assert!(content_of(&last).contains("message to zzzz9999 on mini-9 not delivered"));
        // No stand-in of mini-9: the first by key.
        let notice = crate::fleet::peers::line::parse(&last).unwrap();
        assert_eq!(
            notice.from,
            format!("uds:{}", standin_sock(&dir, "0000aaaa").display())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unknown_target_and_unreachable_are_retried_on_a_schedule() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        m.apply(
            "r1",
            &[peer("default", "mini-1", "aaaa1111", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        let k = key("default", "mini-1", "aaaa1111");
        let line = peer_line(&real_sock(&tmp, std::process::id()), "m1", "hi", None);

        // Fails twice (the target restarting or moving), then goes through: ~5 s + 15 s.
        let relay = FakeRelay::answering(vec![
            Err(RelayError::UnknownTarget),
            Err(RelayError::Unreachable("the server answered 502".into())),
        ]);
        let t0 = Instant::now();
        assert_eq!(m.on_inbound(&k, &line, &relay).await, InboundOutcome::Sent);
        assert_eq!(t0.elapsed(), RETRY_DELAYS[0] + RETRY_DELAYS[1]);
        assert_eq!(relay.sent().len(), 3);
        assert!(fake.delivered.lock().unwrap().is_empty(), "no notice");

        // Still failing after both retries: a notice that says to list again.
        let relay = FakeRelay::failing(RelayError::UnknownTarget);
        let out = m.on_inbound(&k, &line, &relay).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        assert_eq!(relay.sent().len(), 3);
        let last = fake.delivered.lock().unwrap().last().unwrap().1.clone();
        assert!(
            content_of(&last).contains("list agents again before resending"),
            "{}",
            content_of(&last)
        );

        // A timeout is never retried (the message may still arrive), nor is a refusal.
        for e in [RelayError::Timeout, RelayError::Refused("no".into())] {
            let relay = FakeRelay::failing(e);
            let t0 = Instant::now();
            m.on_inbound(&k, &line, &relay).await;
            assert_eq!(relay.sent().len(), 1);
            assert!(t0.elapsed() < Duration::from_secs(1));
        }

        // An unknown sender is retried once after its report, then on the schedule.
        let m = manager(&tmp, &["default"], fake.clone())
            .with_retry_delays(vec![Duration::from_millis(7)], Duration::from_millis(3));
        m.apply(
            "r1",
            &[peer("default", "mini-1", "aaaa1111", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        let relay = FakeRelay::answering(vec![
            Err(RelayError::UnknownSender),
            Err(RelayError::UnknownTarget),
            Err(RelayError::UnknownTarget),
        ]);
        let t0 = Instant::now();
        let out = m.on_inbound(&k, &line, &relay).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        assert_eq!(relay.sent().len(), 3);
        assert_eq!(t0.elapsed(), Duration::from_millis(10));
    }

    #[tokio::test(start_paused = true)]
    async fn unknown_sender_asks_for_a_report_and_retries_once() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "local-1");
        m.apply(
            "r1",
            &[peer("default", "mini-1", "aaaa1111", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        let k = key("default", "mini-1", "aaaa1111");
        let line = peer_line(&real_sock(&tmp, std::process::id()), "m1", "hi", None);
        let wanted = m.report_wanted();

        let relay = FakeRelay::answering(vec![Err(RelayError::UnknownSender)]);
        let t0 = Instant::now();
        assert_eq!(m.on_inbound(&k, &line, &relay).await, InboundOutcome::Sent);
        assert!(t0.elapsed() >= Duration::from_secs(3));
        assert_eq!(relay.sent().len(), 2);
        tokio::time::timeout(Duration::from_millis(1), wanted.notified())
            .await
            .expect("a report was asked for");

        let relay = FakeRelay::failing(RelayError::UnknownSender);
        let out = m.on_inbound(&k, &line, &relay).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        assert_eq!(relay.sent().len(), 2);
    }

    #[tokio::test]
    async fn deliver_rewrites_from_to_the_sender_standin() {
        let tmp = Tmp::new();
        let target = Guard(
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap(),
        );
        let fake = Fake::new(Mode::InProcess, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, target.0.id(), "target-1");
        let listener = tokio::net::UnixListener::bind(real_sock(&tmp, target.0.id())).unwrap();
        m.apply(
            "r1",
            &[peer("default", "mini-1", "sender-1", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        let line = peer_line(Path::new(REMOTE_SOCK), "m1", "hello there", Some("plan"));
        m.deliver(&args("target-1", "mini-1", "sender-1", &line))
            .await
            .unwrap();
        assert_eq!(fake.spawned(), 1);

        let (mut conn, _) = listener.accept().await.unwrap();
        let mut got = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut conn, &mut got)
            .await
            .unwrap();
        let got = got.trim_end_matches('\n');
        let s_prime = standin_sock(&dir, "sender-1");
        let p = crate::fleet::peers::line::parse(got).unwrap();
        assert_eq!(p.from, format!("uds:{}", s_prime.display()));
        assert_eq!(p.msg_id, "m1");
        assert_eq!(p.from_mode.as_deref(), Some("plan"));
        let v: Value = serde_json::from_str(got).unwrap();
        assert_eq!(v["config_dir_id"], "cfg1");
        let c = content_of(got);
        assert_eq!(
            c,
            format!(
                "<cross-session-message from=\"uds:{}\" hop-chain=\"abc123\" from-name=\"task sender-1\" from-mode=\"plan\">\nhello there\n</cross-session-message>",
                s_prime.display()
            )
        );
    }

    #[tokio::test]
    async fn deliver_spawns_sender_standin_on_demand() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "target-1");
        let line = peer_line(Path::new(REMOTE_SOCK), "m1", "hi", None);
        let mut a = args("target-1", "mini-1", "abcdef0123", &line);
        a.from_name = String::new();
        m.deliver(&a).await.unwrap();
        assert_eq!(fake.spawned(), 1);
        assert_eq!(
            m.standins().await,
            vec![key("default", "mini-1", "abcdef0123")]
        );
        let got = fake.delivered.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, real_sock(&tmp, std::process::id()));
        let p = crate::fleet::peers::line::parse(&got[0].1).unwrap();
        assert_eq!(
            p.from,
            format!("uds:{}", standin_sock(&dir, "abcdef0123").display())
        );
        assert!(content_of(&got[0].1).contains("from-name=\"abcdef01 (mini-1)\""));
        // A second message reuses it.
        m.deliver(&args(
            "target-1",
            "mini-1",
            "abcdef0123",
            &peer_line(Path::new(REMOTE_SOCK), "m2", "hi", None),
        ))
        .await
        .unwrap();
        assert_eq!(fake.spawned(), 1);
    }

    #[tokio::test]
    async fn deliver_without_a_sender_standin_errors() {
        let tmp = Tmp::new();
        let flaky = Arc::new(Flaky {
            calls: AtomicU32::new(0),
            entered: Notify::new(),
            release: Notify::new(),
            hang_first: false,
        });
        let dir = tmp.sub("default/sessions");
        let m = PeerManager::new(
            vec![PeerProfile {
                id: "default".into(),
                sessions_dir: dir.clone(),
            }],
            flaky.clone(),
            tmp.0.join("fleet/peers.json"),
        )
        .with_fallback_sock_dir(tmp.sub("socks"))
        .with_gate_open();
        put_real_entry(&dir, &tmp, std::process::id(), "target-1");
        let line = peer_line(Path::new(REMOTE_SOCK), "m1", "hi", None);
        let a = args("target-1", "mini-1", "sender-1", &line);
        let e = m.deliver(&a).await.unwrap_err().to_string();
        assert!(e.contains("no stand-in for the sender"), "{e}");
        // The failed spawn backs off like any other.
        let e = m.deliver(&a).await.unwrap_err().to_string();
        assert!(e.contains("no stand-in for the sender"), "{e}");
        assert_eq!(flaky.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn deliver_refuses_hop_2_and_unknown_profile() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "target-1");
        let line = peer_line(Path::new(REMOTE_SOCK), "m1", "hi", None);
        let mut a = args("target-1", "mini-1", "sender-1", &line);
        a.hop = 2;
        let e = m.deliver(&a).await.unwrap_err().to_string();
        assert!(e.contains("hop"), "{e}");
        let mut a = args("target-1", "mini-1", "sender-1", &line);
        a.profile = "work".into();
        let e = m.deliver(&a).await.unwrap_err().to_string();
        assert!(e.contains("profile"), "{e}");
        let a = args("target-1", "mini-1", "sender-1", "{\"msgV\":1}");
        let e = m.deliver(&a).await.unwrap_err().to_string();
        assert!(e.contains("unknown format"), "{e}");
        assert_eq!(fake.spawned(), 0);
        assert!(fake.delivered.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn deliver_to_a_standin_session_id_is_refused() {
        let tmp = Tmp::new();
        let sleeper = Guard(
            std::process::Command::new("/bin/sleep")
                .arg("60")
                .spawn()
                .unwrap(),
        );
        let mut fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        {
            // The stand-in's entry looks real: only the registry tells it apart.
            let f = Arc::get_mut(&mut fake).unwrap();
            f.unmarked = true;
            f.pids.lock().unwrap().push(sleeper.0.id());
        }
        let m = manager(&tmp, &["default"], fake.clone());
        // A real session too, so the stand-in's socket sits in the same cc-socks dir.
        put_real_entry(
            &tmp.0.join("default/sessions"),
            &tmp,
            std::process::id(),
            "other-1",
        );
        m.apply(
            "r1",
            &[peer("default", "mini-2", "standin-x", 1)],
            Instant::now(),
        )
        .await
        .unwrap();
        let line = peer_line(Path::new(REMOTE_SOCK), "m1", "hi", None);
        let t0 = Instant::now();
        let e = m
            .deliver(&args("standin-x", "mini-1", "sender-1", &line))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("session is not running"), "{e}");
        assert!(t0.elapsed() >= Duration::from_secs(20));
        assert!(fake.delivered.lock().unwrap().is_empty());
        // Nothing spawned for the sender either.
        assert_eq!(fake.spawned(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn deliver_waits_for_a_restarting_target_then_errors_not_running() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = Arc::new(manager(&tmp, &["default"], fake.clone()));
        let dir = tmp.0.join("default/sessions");

        // Back within the wait: delivered.
        let t0 = Instant::now();
        let task = {
            let m = m.clone();
            let line = peer_line(Path::new(REMOTE_SOCK), "m1", "hi", None);
            tokio::spawn(async move {
                m.deliver(&args("target-1", "mini-1", "sender-1", &line))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!task.is_finished());
        put_real_entry(&dir, &tmp, std::process::id(), "target-1");
        task.await.unwrap().unwrap();
        assert!(t0.elapsed() < Duration::from_secs(6));
        assert_eq!(fake.delivered.lock().unwrap().len(), 1);

        // Not back within 20 s: an error.
        std::fs::remove_file(dir.join(format!("{}.json", std::process::id()))).unwrap();
        let t0 = Instant::now();
        let line = peer_line(Path::new(REMOTE_SOCK), "m2", "hi", None);
        let e = m
            .deliver(&args("target-1", "mini-1", "sender-1", &line))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("session is not running"), "{e}");
        let waited = t0.elapsed();
        assert!(
            waited >= Duration::from_secs(20) && waited < Duration::from_secs(21),
            "{waited:?}"
        );
        assert_eq!(fake.delivered.lock().unwrap().len(), 1);
    }

    const ASLEEP_JOB: &str = "aaaabbbb";
    const ASLEEP_SID: &str = "aaaabbbb-0000-4000-8000-000000000001";

    /// A process for a session's entry to name; it goes with the test.
    fn some_process() -> Guard {
        Guard(
            std::process::Command::new("/bin/sleep")
                .arg("60")
                .spawn()
                .unwrap(),
        )
    }

    /// Starts the session as `claude respawn` does: a live entry for `pid` with the job's id
    /// (running under `runs_as`), listening on its socket; what it got is in `got`.
    struct FakeWaker {
        dir: PathBuf,
        socks: PathBuf,
        pid: u32,
        runs_as: String,
        fails: bool,
        sid: String,
        /// `claude respawn` takes this long (and then starts the session, unless it `fails`).
        slow: Option<Duration>,
        /// The session is up only this long after `claude respawn` answered.
        up_after: Option<Duration>,
        /// Something else starts the session: this only waits for it.
        another: bool,
        /// Its own per test: restarts are marked for the whole process.
        lock_key: String,
        wakes: AtomicU32,
        /// How many of them not if it was stopped.
        notices: AtomicU32,
        got: Arc<StdMutex<Vec<String>>>,
    }

    impl FakeWaker {
        fn new(tmp: &Tmp, pid: u32, runs_as: &str, fails: bool) -> Arc<FakeWaker> {
            Arc::new(FakeWaker {
                dir: tmp.sub("default/sessions"),
                socks: tmp.sub("cc-socks"),
                pid,
                runs_as: runs_as.into(),
                fails,
                sid: ASLEEP_SID.into(),
                slow: None,
                up_after: None,
                another: false,
                lock_key: tmp.0.display().to_string(),
                wakes: AtomicU32::new(0),
                notices: AtomicU32::new(0),
                got: Arc::default(),
            })
        }
    }

    #[async_trait]
    impl Waker for FakeWaker {
        async fn wake(
            &self,
            profile: &str,
            sid: &str,
            unless_stopped: bool,
        ) -> anyhow::Result<Option<Woken>> {
            assert_eq!(profile, "default");
            self.notices
                .fetch_add(unless_stopped.into(), Ordering::SeqCst);
            if sid != self.sid {
                return Ok(None);
            }
            // As the real one: a session that runs already is left alone.
            if self.dir.join(format!("{}.json", self.pid)).exists() {
                return Ok(Some(Woken::new(ASLEEP_JOB, &self.lock_key)));
            }
            self.wakes.fetch_add(1, Ordering::SeqCst);
            let mut woken = Woken::new(ASLEEP_JOB, &self.lock_key);
            if self.another {
                return Ok(Some(woken));
            }
            let up = self.start();
            let (slow, fails) = (self.slow.unwrap_or_default(), self.fails);
            let up_after = self.up_after;
            woken.restart = Some(tokio::spawn(async move {
                tokio::time::sleep(slow).await;
                if fails {
                    bail!("its folder is gone. Make it again, then try again: mkdir -p '/r/app'");
                }
                match up_after {
                    None => up(),
                    Some(t) => drop(tokio::spawn(async move {
                        tokio::time::sleep(t).await;
                        up();
                    })),
                }
                Ok(())
            }));
            Ok(Some(woken))
        }
    }

    impl FakeWaker {
        /// Puts the session up, once run (in the runtime).
        fn start(&self) -> impl FnOnce() + Send + 'static {
            let (dir, pid, runs_as) = (self.dir.clone(), self.pid, self.runs_as.clone());
            let sock = self.socks.join(format!("{pid}.sock"));
            let got = self.got.clone();
            move || {
                let listener = tokio::net::UnixListener::bind(&sock).unwrap();
                tokio::spawn(async move {
                    while let Ok((c, _)) = listener.accept().await {
                        let mut line = String::new();
                        let _ = BufReader::new(c).read_line(&mut line).await;
                        if !line.is_empty() {
                            got.lock().unwrap().push(line.trim_end().to_owned());
                        }
                    }
                });
                let v = json!({
                    "pid": pid, "sessionId": runs_as, "cwd": "/w", "startedAt": 9,
                    "procStart": entry::proc_start(pid).unwrap(), "version": "2.1.400",
                    "peerProtocol": 1, "kind": "bg", "entrypoint": "cli", "pidDomain": "darwin",
                    "messagingSocketPath": sock.to_string_lossy(),
                    "name": "watcher item", "jobId": ASLEEP_JOB, "status": "idle",
                });
                std::fs::write(dir.join(format!("{pid}.json")), v.to_string()).unwrap();
            }
        }
    }

    /// The listing's row of a session with no process.
    fn asleep_row(sid: &str, job: &str, name: &str) -> SessionInfo {
        SessionInfo {
            session_id: sid.into(),
            job_id: job.into(),
            name: name.into(),
            cwd: "/w".into(),
            kind: "background".into(),
            started_at: Some(7),
            profile: Some("default".into()),
            ..SessionInfo::default()
        }
    }

    fn on_versions() -> HashMap<String, Option<String>> {
        HashMap::from([("default".to_string(), Some("2.1.353".to_string()))])
    }

    /// A manager on `mini-1` whose listing has one sleeping session, with our own process as a
    /// live session (`local-1`) that can write to it, after a report and a tick.
    async fn with_a_sleeper(tmp: &Tmp, waker: Arc<FakeWaker>) -> (Arc<PeerManager>, Arc<Fake>) {
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let waker_sid = waker.sid.clone();
        let m = gated_manager(tmp, &["default"], fake.clone()).with_waker("mini-1", waker);
        put_real_entry(
            &tmp.sub("default/sessions"),
            tmp,
            std::process::id(),
            "local-1",
        );
        let sid = waker_sid;
        let row = asleep_row(&sid, ASLEEP_JOB, "watcher item");
        let out = m.gate_and_export(&on_versions(), &[row]).unwrap();
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(
            (out[1].status.as_str(), out[1].session_id.as_str()),
            (PEER_ASLEEP, sid.as_str())
        );
        // No snapshot from the server yet: its own sleeping sessions show all the same.
        m.tick(Instant::now()).await;
        (Arc::new(m), fake)
    }

    #[tokio::test]
    async fn a_sleeping_session_here_is_listed_under_ids_of_its_own() {
        let tmp = Tmp::new();
        let waker = FakeWaker::new(&tmp, 1, ASLEEP_SID, false);
        let (m, _) = with_a_sleeper(&tmp, waker).await;
        let dir = tmp.0.join("default/sessions");
        assert_eq!(m.standins().await, [key("default", "mini-1", ASLEEP_SID)]);
        let all = entries(&dir);
        let e = all
            .iter()
            .find(|e| e["pooltimePeer"]["machine"] == "mini-1")
            .unwrap();
        assert_eq!(e["name"], "watcher item");
        assert_eq!(e["status"], "asleep");
        // Under the session's own ids Claude Code would take it for the session.
        assert_ne!(e["sessionId"], ASLEEP_SID);
        assert_ne!(e["jobId"], ASLEEP_JOB);

        // Removed from the listing: gone after the grace.
        m.gate_and_export(&on_versions(), &[]).unwrap();
        let t = Instant::now();
        m.tick(t).await;
        m.tick(t + REMOVAL_GRACE).await;
        assert!(m.standins().await.is_empty());
    }

    #[tokio::test]
    async fn a_message_wakes_a_sleeping_session_here_once_and_reaches_it_as_it_is() {
        let tmp = Tmp::new();
        let p = some_process();
        // It wakes under another id than the one it was listed by.
        let waker = FakeWaker::new(&tmp, p.0.id(), "another-id", false);
        let (m, _) = with_a_sleeper(&tmp, waker.clone()).await;
        let sender = real_sock(&tmp, std::process::id());
        let k = key("default", "mini-1", ASLEEP_SID);
        let relay = FakeRelay::default();
        let lines = ["m1", "m2"].map(|id| peer_line(&sender, id, "they answered", None));
        let (a, b) = tokio::join!(
            m.on_inbound(&k, &lines[0], &relay),
            m.on_inbound(&k, &lines[1], &relay)
        );
        assert_eq!((a, b), (InboundOutcome::Sent, InboundOutcome::Sent));
        eventually("both lines", || waker.got.lock().unwrap().len() == 2).await;
        let mut got = waker.got.lock().unwrap().clone();
        got.sort();
        assert_eq!(got, lines, "unchanged: the sender is here to answer");
        assert!(relay.sent().is_empty(), "never through the server");
        assert!(
            m.standins().await.is_empty(),
            "the session is listed itself now"
        );
        // Nor does a stale listing bring the stand-in back.
        m.tick(Instant::now()).await;
        assert!(m.standins().await.is_empty());
        assert_eq!(waker.wakes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_sleeping_session_that_does_not_start_is_told_to_the_sender() {
        let tmp = Tmp::new();
        let waker = FakeWaker::new(&tmp, 1, ASLEEP_SID, true);
        let (m, fake) = with_a_sleeper(&tmp, waker).await;
        let sender = real_sock(&tmp, std::process::id());
        let line = peer_line(&sender, "m1", "hi", None);
        let k = key("default", "mini-1", ASLEEP_SID);
        let out = m.on_inbound(&k, &line, &FakeRelay::default()).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        let got = fake.delivered.lock().unwrap().clone();
        assert_eq!(got[0].0, sender);
        let c = content_of(&got[0].1);
        assert!(
            c.contains(
                "message to watcher item on mini-1 not delivered: that session is asleep and \
                 did not start: its folder is gone."
            ),
            "{c}"
        );
        assert!(!c.contains("mkdir"), "that is its user's to do: {c}");
        assert_eq!(m.standins().await.len(), 1, "it still sleeps");
    }

    #[test]
    fn a_start_that_failed_after_it_was_asked_for_says_why() {
        let tmp = Tmp::new();
        let p = PeerProfile {
            id: "default".into(),
            sessions_dir: tmp.sub("default/sessions"),
        };
        let job = tmp.sub("default/jobs/aaaabbbb");
        let write = |state: &str| {
            let v = format!(
                r#"{{"state":"{state}","detail":"No folder.","updatedAt":"1970-01-01T00:00:05Z"}}"#
            );
            std::fs::write(job.join("state.json"), v).unwrap();
        };
        write("failed");
        let why = |since| start_failure(&p, ASLEEP_JOB, since);
        assert_eq!(why(5000).as_deref(), Some("No folder."));
        assert_eq!(why(5001), None, "an older failure");
        write("done");
        assert_eq!(why(5000), None);
    }

    /// Wake a killed session that Claude Code's service calls `failed` before `claude respawn` answers,
    /// and that is up `up_after` that.
    async fn wake_a_killed_one(up_after: Duration) -> anyhow::Result<()> {
        let tmp = Tmp::new();
        let p = some_process();
        let mut waker = FakeWaker::new(&tmp, p.0.id(), ASLEEP_SID, false);
        let f = Arc::get_mut(&mut waker).unwrap();
        (f.slow, f.up_after) = (Some(Duration::from_millis(300)), Some(up_after));
        let (m, _) = with_a_sleeper(&tmp, waker.clone()).await;
        let job = tmp.sub(&format!("default/jobs/{ASLEEP_JOB}"));
        let line = peer_line(Path::new(REMOTE_SOCK), "m1", "hi", None);
        let a = args(ASLEEP_SID, "laptop", "sender-1", &line);
        let killed = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let now = time::OffsetDateTime::now_utc();
            let at = now.format(&time::format_description::well_known::Rfc3339);
            let v = json!({"sessionId": ASLEEP_SID, "state": "failed", "detail": "ok", "updatedAt": at.unwrap()});
            std::fs::write(job.join("state.json"), v.to_string()).unwrap();
        };
        let (sent, ()) = tokio::join!(m.deliver(&a), killed);
        assert_eq!(waker.wakes.load(Ordering::SeqCst), 1);
        sent.map(drop)
    }

    /// Claude Code's service, started with the session, first calls every one `failed` that was killed.
    #[tokio::test]
    async fn a_killed_session_called_failed_while_it_starts_gets_its_message() {
        let sent = wake_a_killed_one(Duration::from_millis(1200)).await;
        sent.unwrap();
    }

    #[tokio::test]
    async fn one_called_failed_that_does_not_come_up_did_not_start() {
        let sent = wake_a_killed_one(Duration::from_secs(60)).await;
        let why = sent.unwrap_err().to_string();
        assert!(why.contains("did not start: ok"), "{why}");
    }

    /// A slow waker, its session under an id of its own (its restart mark is the whole
    /// process's), and the reports and ticks of a running agent beside `work`.
    async fn beside_reports<T>(
        m: &Arc<PeerManager>,
        sid: &str,
        work: impl std::future::Future<Output = T>,
    ) -> T {
        let agent = async {
            loop {
                let (m2, row) = (m.clone(), asleep_row(sid, ASLEEP_JOB, "watcher item"));
                tokio::task::spawn_blocking(move || m2.gate_and_export(&on_versions(), &[row]))
                    .await
                    .unwrap();
                m.tick(Instant::now()).await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        };
        tokio::select! {
            r = work => r,
            () = agent => unreachable!(),
        }
    }

    fn slow_waker(tmp: &Tmp, pid: u32, sid: &str, secs: u64, fails: bool) -> Arc<FakeWaker> {
        let mut w = FakeWaker::new(tmp, pid, sid, fails);
        let f = Arc::get_mut(&mut w).unwrap();
        (f.sid, f.lock_key) = (sid.into(), sid.into());
        f.slow = Some(Duration::from_secs(secs));
        w
    }

    #[tokio::test(start_paused = true)]
    async fn a_start_that_fails_after_a_long_while_still_reaches_the_sender() {
        let tmp = Tmp::new();
        let sid = "slow-fails-1";
        let (m, fake) = with_a_sleeper(&tmp, slow_waker(&tmp, 1, sid, 40, true)).await;
        let line = peer_line(&real_sock(&tmp, std::process::id()), "m1", "hi", None);
        let (k, relay) = (key("default", "mini-1", sid), FakeRelay::default());
        let out = beside_reports(&m, sid, m.on_inbound(&k, &line, &relay)).await;
        assert_eq!(out, InboundOutcome::Failed { notice_sent: true });
        let got = fake.delivered.lock().unwrap().clone();
        assert!(content_of(&got[0].1).contains("did not start: its folder is gone."));
        assert_eq!(m.standins().await, [k], "listed all along");
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_start_gets_its_message_and_one_from_elsewhere_is_to_be_retried() {
        let tmp = Tmp::new();
        let sid = "slow-starts-1";
        let p = some_process();
        let waker = slow_waker(&tmp, p.0.id(), sid, 60, false);
        let (m, _) = with_a_sleeper(&tmp, waker.clone()).await;
        let line = peer_line(&real_sock(&tmp, std::process::id()), "m1", "hi", None);
        let far = peer_line(Path::new(REMOTE_SOCK), "m2", "hi", None);
        let (k, relay) = (key("default", "mini-1", sid), FakeRelay::default());
        let far_args = args(sid, "laptop", "sender-1", &far);
        let (here, elsewhere) = beside_reports(&m, sid, async {
            tokio::join!(m.on_inbound(&k, &line, &relay), async {
                let t = Instant::now();
                let e = m.deliver(&far_args).await.unwrap_err().to_string();
                (e, t.elapsed())
            })
        })
        .await;
        assert_eq!(here, InboundOutcome::Sent);
        // Inside the server's wait, though it never got its turn; its words are what is retried.
        let (e, took) = elsewhere;
        assert!(e.contains("session is not running"), "{e}");
        assert!(took >= WAKE_WAIT && took < WAKE_WAIT + Duration::from_secs(2));
        assert_eq!(waker.wakes.load(Ordering::SeqCst), 1);
        eventually("the line", || waker.got.lock().unwrap().len() == 1).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_something_else_is_starting_gets_its_message_when_it_is_up() {
        let tmp = Tmp::new();
        let sid = "another-starts-1";
        let p = some_process();
        let mut waker = slow_waker(&tmp, p.0.id(), sid, 0, false);
        Arc::get_mut(&mut waker).unwrap().another = true;
        let (m, _) = with_a_sleeper(&tmp, waker.clone()).await;
        let line = peer_line(&real_sock(&tmp, std::process::id()), "m1", "hi", None);
        let (k, relay) = (key("default", "mini-1", sid), FakeRelay::default());
        // A reply from the view, say, whose restart takes a minute.
        let reply = async {
            let _marked = crate::fleet::claude::lock::restarting(sid);
            tokio::time::sleep(Duration::from_secs(60)).await;
            waker.start()();
        };
        let work = async { tokio::join!(reply, m.on_inbound(&k, &line, &relay)).1 };
        let out = beside_reports(&m, sid, work).await;
        assert_eq!(out, InboundOutcome::Sent);
    }

    #[tokio::test]
    async fn a_message_from_another_machine_wakes_a_sleeping_session() {
        let tmp = Tmp::new();
        let p = some_process();
        let waker = FakeWaker::new(&tmp, p.0.id(), ASLEEP_SID, false);
        let (m, fake) = with_a_sleeper(&tmp, waker.clone()).await;
        let line = peer_line(Path::new(REMOTE_SOCK), "m1", "they answered", None);
        m.deliver(&args(ASLEEP_SID, "laptop", "sender-1", &line))
            .await
            .unwrap();
        assert_eq!(waker.wakes.load(Ordering::SeqCst), 1);
        let got = fake.delivered.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, real_sock(&tmp, p.0.id()));
        let e = m
            .deliver(&args(ASLEEP_SID, "laptop", "sender-1", &line))
            .await;
        assert!(e.is_ok() && waker.wakes.load(Ordering::SeqCst) == 1);
    }

    #[tokio::test]
    async fn sleeping_sessions_give_way_to_live_ones_at_the_cap() {
        let tmp = Tmp::new();
        let waker = FakeWaker::new(&tmp, 1, ASLEEP_SID, false);
        let (m, _) = with_a_sleeper(&tmp, waker).await;
        let k = key("default", "mini-1", ASLEEP_SID);
        // Older than the sleeping one, but alive.
        let live: Vec<RemotePeer> = (0..MAX_PER_PROFILE)
            .map(|i| peer("default", "laptop", &format!("live-{i:03}"), 1))
            .collect();
        let t = Instant::now();
        m.apply("r1", &live, t).await.unwrap();
        let got = m.standins().await;
        assert_eq!(got.len(), MAX_PER_PROFILE, "at once, not after a grace");
        assert!(!got.contains(&k));
    }

    #[tokio::test]
    async fn a_sender_without_a_standin_gets_the_place_of_a_sleeping_session_at_the_cap() {
        let tmp = Tmp::new();
        let waker = FakeWaker::new(&tmp, 1, ASLEEP_SID, false);
        let (m, fake) = with_a_sleeper(&tmp, waker).await;
        let mut live: Vec<RemotePeer> = (2..MAX_PER_PROFILE)
            .map(|i| peer("default", "laptop", &format!("live-{i:03}"), 1))
            .collect();
        // Another sleeping one, started later: it stays.
        let mut later = peer("default", "laptop", "later-asleep", 8);
        later.entry.status = PEER_ASLEEP.into();
        live.push(later);
        m.apply("r1", &live, Instant::now()).await.unwrap();
        let k = key("default", "mini-1", ASLEEP_SID);
        assert_eq!(m.standins().await.len(), MAX_PER_PROFILE);
        let line = peer_line(Path::new(REMOTE_SOCK), "m1", "hi", None);
        m.deliver(&args("local-1", "mini-9", "just-started", &line))
            .await
            .unwrap();
        assert_eq!(fake.delivered.lock().unwrap().len(), 1);
        let got = m.standins().await;
        assert!(got.len() == MAX_PER_PROFILE && !got.contains(&k));
        assert!(got.contains(&key("default", "laptop", "later-asleep")));
    }

    #[tokio::test]
    async fn a_sleeping_session_never_changes_a_live_ones_name() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake);
        let mut live = peer("default", "mini-2", "live-1", 1);
        let mut old = peer("default", "mini-2", "old-1", 2);
        live.entry.name = "watcher".into();
        old.entry.name = "Watcher".into();
        old.entry.status = PEER_ASLEEP.into();
        m.apply("r1", &[old, live], Instant::now()).await.unwrap();
        let names: Vec<String> = entries(&tmp.0.join("default/sessions"))
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["watcher", "Watcher (mini-2)"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_notice_never_wakes_a_session_and_an_answer_to_one_goes_nowhere() {
        let tmp = Tmp::new();
        let waker = FakeWaker::new(&tmp, 1, ASLEEP_SID, false);
        let (m, _) = with_a_sleeper(&tmp, waker.clone()).await;
        let sender = real_sock(&tmp, std::process::id());
        let line = peer_line(&sender, "m1", "thanks", None);
        let t = Instant::now();
        let out = m
            .on_inbound(
                &key("default", "mini-1", NOTICES),
                &line,
                &FakeRelay::default(),
            )
            .await;
        assert!(matches!(out, InboundOutcome::Dropped(_)), "{out:?}");
        assert_eq!(t.elapsed(), Duration::ZERO);
        let a = args(ASLEEP_SID, "mini-1", NOTICES, &line);
        let e = m.deliver_to(&a, false).await.unwrap_err().to_string();
        assert!(e.contains("session is not running"), "{e}");
        // One from the server neither, and only where the profile takes messages at once.
        let e = m.deliver(&a).await.unwrap_err().to_string();
        assert!(e.contains("holds messages for its owner"), "{e}");
        let settings = tmp.0.join("default/settings.json");
        std::fs::write(settings, r#"{"crossSessionInbound":"accept"}"#).unwrap();
        let e = m.deliver(&a).await.unwrap_err().to_string();
        assert!(e.contains("session is not running"), "{e}");
        assert_eq!(waker.wakes.load(Ordering::SeqCst), 0);
        // But one that asks something of it.
        let _ = m.deliver(&PeerDeliverArgs { wakes: true, ..a }).await;
        assert_eq!(waker.wakes.load(Ordering::SeqCst), 1);
        // And none that was stopped: that is asked for with it.
        assert_eq!(waker.notices.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn only_sessions_a_message_can_wake_are_asleep() {
        let tmp = Tmp::new();
        let p = PeerProfile {
            id: "default".into(),
            sessions_dir: tmp.sub("default/sessions"),
        };
        // It last ran under another id than its first.
        std::fs::create_dir_all(tmp.0.join("default/jobs/cccc0001")).unwrap();
        std::fs::write(
            tmp.0.join("default/jobs/cccc0001/state.json"),
            r#"{"sessionId":"cccc0001-a","resumeSessionId":"cccc0001-b"}"#,
        )
        .unwrap();
        let row = |job: &str| asleep_row(&format!("{job}-a"), job, job);
        let mut rows: Vec<SessionInfo> = (1..=7).map(|i| row(&format!("cccc000{i}"))).collect();
        rows[1].pid = Some(1);
        rows[2].profile = Some("work".into());
        rows[3].degraded = true;
        rows[4].other_ids = vec!["cccc0005-moving".into()];
        let mut starting = row("cccc0008");
        starting.started_at = Some(crate::util::now_ms());
        rows.push(starting);
        rows.push(row("cccc0009"));
        let restarting = crate::fleet::claude::lock::restarting("cccc0009-a");
        crate::fleet::claude::lock::set_moving("cccc0005-moving", "laptop");
        let mut live = gate_entry("/tmp/cc-socks/1.sock", Some(1));
        live.job_id = "cccc0006".into();
        let got = sleeping(&p, &rows, std::slice::from_ref(&live), &[]);
        // One that slept at the last report is listed until it is up.
        let before = PeerEntry {
            profile: "default".into(),
            job_id: "cccc0009".into(),
            ..PeerEntry::default()
        };
        let waking = |rows: &[SessionInfo]| {
            let got = sleeping(
                &p,
                rows,
                std::slice::from_ref(&live),
                std::slice::from_ref(&before),
            );
            got.iter().any(|e| e.job_id == "cccc0009")
        };
        assert!(waking(&rows));
        rows.last_mut().unwrap().pid = Some(1);
        assert!(waking(&rows), "its process is there, its entry not yet");
        crate::fleet::claude::lock::clear_moving("cccc0005-moving");
        drop(restarting);
        let ids: Vec<&str> = got.iter().map(|e| e.session_id.as_str()).collect();
        assert_eq!(ids, ["cccc0001-b", "cccc0007-a"]);
    }

    #[tokio::test]
    async fn duplicate_msg_id_is_delivered_once() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "target-1");
        let line = peer_line(Path::new(REMOTE_SOCK), "m1", "hi", None);
        let a = args("target-1", "mini-1", "sender-1", &line);
        m.deliver(&a).await.unwrap();
        m.deliver(&a).await.unwrap();
        assert_eq!(fake.delivered.lock().unwrap().len(), 1);
        // `delivered` answers never surface as events.
        assert!(
            tokio::time::timeout(Duration::from_millis(200), m.next_event())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_nameless_sender_standin_shows_its_machine_from_the_start() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "target-1");
        // As the server sends a nameless sender: its first 8 id chars as its name.
        let mut nameless = args(
            "target-1",
            "mini-2",
            "fedcba9876",
            &peer_line(Path::new(REMOTE_SOCK), "m9", "hi", None),
        );
        nameless.from_name = "fedcba98".into();
        m.deliver(&nameless).await.unwrap();
        let last = fake.delivered.lock().unwrap().last().unwrap().1.clone();
        assert!(
            content_of(&last).contains("from-name=\"fedcba98 (mini-2)\""),
            "nameless from the start, not renamed later: {}",
            content_of(&last)
        );
        let e = entries(&dir)
            .into_iter()
            .find(|e| e["sessionId"] == "fedcba9876")
            .unwrap();
        assert_eq!(e["name"], "fedcba98 (mini-2)");
    }

    #[tokio::test]
    async fn a_moved_sender_does_not_clash_with_its_old_standin() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "target-1");
        let mut old = peer("default", "mini-1", "sender-1", 1);
        old.entry.name = "api".into();
        m.apply("r1", std::slice::from_ref(&old), Instant::now())
            .await
            .unwrap();
        // The session now on mini-2 messages before the snapshot follows it.
        let mut a = args(
            "target-1",
            "mini-2",
            "sender-1",
            &peer_line(Path::new(REMOTE_SOCK), "m1", "hi", None),
        );
        a.from_name = "api".into();
        m.deliver(&a).await.unwrap();
        let last = fake.delivered.lock().unwrap().last().unwrap().1.clone();
        assert!(
            content_of(&last).contains("from-name=\"api\""),
            "{}",
            content_of(&last)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_unconfirmed_delivery_is_never_written_twice() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let dir = tmp.0.join("default/sessions");
        put_real_entry(&dir, &tmp, std::process::id(), "target-1");
        let line = peer_line(Path::new(REMOTE_SOCK), "m1", "hi", None);
        let a = args("target-1", "mini-1", "sender-1", &line);
        // The stand-in takes the line but never answers: it may have written it.
        fake.mute.store(true, Ordering::SeqCst);
        let err = m.deliver(&a).await.unwrap_err().to_string();
        assert!(err.starts_with("delivery unconfirmed"), "{err}");
        assert_eq!(
            crate::fleet::server::peers::deliver_failure(&err).0,
            504,
            "the server answers it as a timeout, which is never retried"
        );
        // A resend of that msg_id (an older agent's retry) is not written again.
        fake.mute.store(false, Ordering::SeqCst);
        m.deliver(&a).await.unwrap();
        assert_eq!(fake.delivered.lock().unwrap().len(), 1);
        // Another message goes through as usual.
        let b = args(
            "target-1",
            "mini-1",
            "sender-1",
            &peer_line(Path::new(REMOTE_SOCK), "m2", "hi", None),
        );
        m.deliver(&b).await.unwrap();
        assert_eq!(fake.delivered.lock().unwrap().len(), 2);
    }

    /// A message from pooltime finds the session by its process, whatever id it goes by, and
    /// says whether it may be sent again.
    #[tokio::test(start_paused = true)]
    async fn pooltime_tells_a_session_by_its_process() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let me = std::process::id();
        put_real_entry(&tmp.0.join("default/sessions"), &tmp, me, "id-after-clear");
        let tell = |pid| m.tell("default", pid, "mini-1", "a command seems stuck");
        // The profile would hold it for its owner to accept.
        assert!(matches!(tell(me).await, Err(TellError::NotSent(_))));
        let settings = tmp.0.join("default/settings.json");
        std::fs::write(settings, r#"{"crossSessionInbound":"accept"}"#).unwrap();
        assert_eq!(tell(me).await, Ok(()));
        let sent = fake.delivered.lock().unwrap().last().unwrap().1.clone();
        let content = content_of(&sent);
        assert!(content.contains("a command seems stuck"), "{content}");
        assert!(content.contains("pooltime"), "{content}");
        assert!(matches!(tell(1).await, Err(TellError::NotSent(_))));
        fake.mute.store(true, Ordering::SeqCst);
        assert!(matches!(tell(me).await, Err(TellError::MayHaveArrived(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn two_messages_to_one_target_keep_order() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = Arc::new(manager(&tmp, &["default"], fake.clone()));
        let dir = tmp.0.join("default/sessions");
        let send = |id: &str| {
            let m = m.clone();
            let line = peer_line(Path::new(REMOTE_SOCK), id, id, None);
            tokio::spawn(async move {
                m.deliver(&args("target-1", "mini-1", "sender-1", &line))
                    .await
            })
        };
        // The target is restarting: both wait, the first polls on the second, the second
        // 100 ms later; it comes back just before the second's poll.
        let first = send("first");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let second = send("second");
        tokio::time::sleep(Duration::from_millis(950)).await;
        put_real_entry(&dir, &tmp, std::process::id(), "target-1");
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        let ids: Vec<String> = fake
            .delivered
            .lock()
            .unwrap()
            .iter()
            .map(|(_, l)| crate::fleet::peers::line::parse(l).unwrap().msg_id)
            .collect();
        assert_eq!(ids, vec!["first".to_string(), "second".to_string()]);
    }

    #[tokio::test]
    async fn events_from_a_replaced_child_are_dropped() {
        let tmp = Tmp::new();
        let fake = Fake::new(Mode::Emulated, tmp.sub("s"));
        let m = manager(&tmp, &["default"], fake.clone());
        let peers = [peer("default", "mini-1", "aaaa1111", 1)];
        let t0 = Instant::now();
        m.apply("r1", &peers, t0).await.unwrap();
        let old = fake.evs.lock().unwrap()[0].1.upgrade().unwrap();
        // It leaves the snapshot and is stopped; then the session comes back: a new child.
        m.apply("r2", &[], t0).await.unwrap();
        m.tick(t0 + Duration::from_secs(16)).await;
        assert!(m.standins().await.is_empty());
        m.apply("r3", &peers, t0 + Duration::from_secs(17))
            .await
            .unwrap();
        assert_eq!(fake.spawned(), 2);
        let new = fake.evs.lock().unwrap()[1].1.upgrade().unwrap();

        let inbound = |s: &str| FromChild::Inbound { line: s.into() };
        old.send(inbound("stale")).await.unwrap();
        new.send(inbound("fresh")).await.unwrap();
        let got = tokio::time::timeout(Duration::from_secs(5), m.next_event())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            got,
            (key("default", "mini-1", "aaaa1111"), inbound("fresh"))
        );
        drop(old);
    }
}
