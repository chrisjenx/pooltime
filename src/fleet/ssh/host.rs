//! The agent's SSH server. It never listens on a socket: each connection is a websocket the
//! agent dialed out to the fleet server for one grant ([`Shells::open`]), and the SSH protocol
//! runs on that websocket ([`russh`]). It serves the user's login shell, commands (with or
//! without a PTY) and the `sftp` subsystem, as the agent's own user; nothing else (no port,
//! agent or X11 forwarding). Each connection is logged (who asked, each channel's kind and an
//! exec's program name with its command line's length and a short hash), never what goes
//! through.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use bytes::Bytes;
use russh::keys::PrivateKey;
use russh::server::{Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, ChannelMsg, ChannelWriteHalf, MethodKind, MethodSet, Sig};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};

use crate::fleet::agent::config::AgentConfig;
use crate::fleet::attach::host::{exit_code, signal_group, ChildGuard};
use crate::fleet::attach::pty;
use crate::fleet::tunnel::client::Dialer;

/// The `tracing` target every audit line uses.
pub const AUDIT: &str = "pooltime::ssh";
/// An exec's program name is cut to this many characters in the log.
pub const LOGGED_PROGRAM: usize = 64;
/// Channels one connection may have open at once (pending or running).
pub const MAX_CHANNELS: usize = 10;
/// Fake addresses for `SSH_CONNECTION` and `SSH_CLIENT`: scripts test them to know they run
/// over SSH, and there is no client address here (the connection came through the server).
const SSH_CONNECTION: &str = "127.0.0.1 0 127.0.0.1 0";
const SSH_CLIENT: &str = "127.0.0.1 0 0";
/// How long output still coming after a child has ended is waited for, not counting the time that the
/// client takes for it ([`Giving`]).
const DRAIN: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(2)
};
/// Bytes read from a child per write.
const CHUNK: usize = 32 << 10;
/// SSH keepalives to the client this often; four unanswered end the connection.
const KEEPALIVE: Duration = Duration::from_secs(30);
/// How long a client has from the connection to being signed in: its SSH id, the key exchange
/// and the (`none`) sign-in. One that stalls before that would otherwise hold a place among
/// `[shell] max_sessions` for as long as the transport lasts.
pub const HANDSHAKE: Duration = Duration::from_secs(15);
/// How often the idle timeout is checked.
const IDLE_TICK: Duration = Duration::from_secs(15);
/// The buffer between the websocket and the SSH server.
const DUPLEX: usize = 256 << 10;
/// Each channel's SSH window. russh tops a window up when data reaches its session loop, not when
/// the channel's reader takes it; the loop hands data to each channel through a buffer of 100
/// messages and, when one channel's buffer is full (its command doesn't read its input), waits
/// there, for every channel of the connection. What the client may still send then is what the
/// windows allow: at most this much per channel.
const WINDOW: u32 = 2 << 20;
/// What may wait between the websocket and a stalled session: every channel's whole window plus
/// a frame for SSH's own packets, so the websocket is still read (and its close seen) whatever a
/// well-behaved client sends.
const QUEUE: usize = MAX_CHANNELS * WINDOW as usize + crate::fleet::tunnel::client::FRAME_LIMIT;
/// The server pings every 20 s; silence for this long means it is gone.
const SERVER_SILENT: Duration = Duration::from_secs(60);
/// Where an `sftp-server` may be; the first found wins.
const SFTP_SERVERS: [&str; 5] = [
    "/usr/libexec/sftp-server",
    "/usr/lib/openssh/sftp-server",
    "/usr/libexec/openssh/sftp-server",
    "/usr/lib/ssh/sftp-server",
    "/usr/lib/sftp-server",
];

/// One of a counted number of places, given back when dropped.
pub struct Slot(Arc<AtomicUsize>);

impl Slot {
    /// A place in `count` when fewer than `max` are taken.
    pub fn take(count: &Arc<AtomicUsize>, max: usize) -> Option<Slot> {
        count
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < max).then_some(n + 1)
            })
            .ok()
            .map(|_| Slot(count.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A connection whose terminals nothing went through for this long isn't in use.
const IN_USE: Duration = Duration::from_secs(10 * 60);

/// The SSH connections this agent serves: at most `[shell] max_sessions` at once, read on
/// every open.
#[derive(Clone, Default)]
pub struct Shells {
    count: Arc<AtomicUsize>,
    live: Arc<Mutex<Vec<Weak<Activity>>>>,
}

/// One connection's place among [`Shells`], given back when dropped.
pub struct Place {
    _slot: Slot,
    activity: Arc<Activity>,
}

impl Shells {
    /// Connections open now.
    pub fn open_count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// Connections in use now, which the agent's own restart should wait for: running a command
    /// without a terminal (`rsync`, `scp`, `sftp`, a build), however quiet, or with something
    /// typed or shown in the last [`IN_USE`]. A terminal left open is not.
    pub fn in_use(&self) -> usize {
        self.in_use_within(IN_USE)
    }

    fn in_use_within(&self, quiet: Duration) -> usize {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|a| a.strong_count() > 0);
        live.iter()
            .filter_map(Weak::upgrade)
            .filter(|a| a.commands.load(Ordering::SeqCst) > 0 || a.idle_for() < quiet)
            .count()
    }

    /// A place when fewer than `max` are taken.
    pub(crate) fn place(&self, max: usize) -> Option<Place> {
        let slot = Slot::take(&self.count, max)?;
        let activity = Activity::new();
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|a| a.strong_count() > 0);
        live.push(Arc::downgrade(&activity));
        Some(Place {
            _slot: slot,
            activity,
        })
    }

    /// Whether `cfg` takes connection `id` from `from`, and a place for it.
    pub fn admit(&self, cfg: &AgentConfig, id: &str, from: &str) -> anyhow::Result<Place> {
        if !cfg.shell.enabled {
            bail!(
                "shells through the server are off on {} ([shell] enabled = false)",
                cfg.machine
            );
        }
        if !super::valid_grant_id(id) || !super::valid_from(from) {
            bail!("not a shell request this agent takes (a malformed id or asker)");
        }
        if !super::allows(&cfg.shell.allow_from, from) {
            tracing::warn!(target: AUDIT, ?from, "ssh refused: not in [shell] allow_from");
            bail!(
                "{} takes shells only from the machines in its [shell] allow_from",
                cfg.machine
            );
        }
        let max = cfg.shell.max_sessions.max(1);
        self.place(max as usize).ok_or_else(|| {
            anyhow::anyhow!(
                "{} already has {max} shells open through the server; close one and try again",
                cfg.machine
            )
        })
    }

    /// Open connection `id` for `from`: refuse when shells are off, `from` isn't allowed or
    /// all places are taken, dial the server's agent half, then serve it in a task of its
    /// own. Returns once the websocket is open.
    pub async fn open(
        &self,
        cfg: &AgentConfig,
        dialer: &Dialer,
        id: &str,
        from: &str,
    ) -> anyhow::Result<()> {
        let place = self.admit(cfg, id, from)?;
        let (key, _) = super::hostkey::load(cfg)?;
        let opts = Options::for_agent(cfg);
        let ws = match dialer.dial(&format!("/fleet/v1/ssh/{id}/agent")).await {
            Ok(ws) => ws,
            Err(e) => {
                tracing::warn!(target: AUDIT, ?from, "ssh connection not joined: {e:#}");
                bail!(crate::fleet::server::tunnel::NO_ANSWER);
            }
        };
        let from = from.to_owned();
        tokio::spawn(async move {
            let (ours, theirs) = tokio::io::duplex(DUPLEX);
            // `gone` ends with the websocket: whatever a channel waits on, its child is hung up.
            let (gone_tx, gone) = watch::channel(());
            let pump = tokio::spawn(async move {
                let stats = super::client::pipe_ws(theirs, ws, SERVER_SILENT, QUEUE).await;
                drop(gone_tx);
                stats
            });
            serve(ours, key, opts, &from, place, gone).await;
            pump.abort();
        });
        Ok(())
    }
}

/// How shells are run here.
#[derive(Clone, Debug)]
pub struct Options {
    /// The login shell.
    pub shell: PathBuf,
    /// The user's home: children start here and get it as `HOME`.
    pub home: PathBuf,
    pub user: String,
    /// `PATH` before the login shell extends it.
    pub path: String,
    /// Passed on unchanged when set (`TMPDIR`, `POOLTIME_HOME`).
    pub keep: Vec<(String, String)>,
    /// No channel data either way for this long closes the connection; `None`: never.
    pub idle: Option<Duration>,
    /// The `sftp-server` to run for the `sftp` subsystem.
    pub sftp_server: Option<PathBuf>,
    /// How long a client has from the connection to being signed in ([`HANDSHAKE`]).
    pub handshake: Duration,
}

impl Options {
    /// As the agent `cfg` runs: its `[shell]` settings, this process's user and environment.
    pub fn for_agent(cfg: &AgentConfig) -> Options {
        let (pw_user, pw_home, pw_shell) = passwd_entry();
        let shell = cfg
            .shell
            .login_shell
            .as_deref()
            .map(PathBuf::from)
            .or(pw_shell)
            .or_else(|| std::env::var_os("SHELL").map(PathBuf::from))
            .filter(|s| s.is_absolute())
            .unwrap_or_else(|| PathBuf::from("/bin/sh"));
        let home = crate::config::home_dir()
            .or(pw_home)
            .unwrap_or_else(|| PathBuf::from("/"));
        let user = pw_user
            .or_else(|| std::env::var("USER").ok())
            .unwrap_or_default();
        let mut keep: Vec<(String, String)> = ["TMPDIR", "POOLTIME_HOME"]
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
            .collect();
        // This agent's binary, for a moving session's source to make its inbox here
        // (`"$POOLTIME_BIN" agent move-inbox`) whatever the login shell's `PATH`.
        if let Ok(exe) = crate::fsutil::current_bin() {
            keep.push(("POOLTIME_BIN".into(), exe.to_string_lossy().into_owned()));
        }
        Options {
            shell,
            home,
            user,
            path: std::env::var("PATH")
                .unwrap_or_else(|_| "/usr/bin:/bin:/usr/sbin:/sbin".to_owned()),
            keep,
            idle: (cfg.shell.idle_minutes > 0)
                .then(|| Duration::from_secs(cfg.shell.idle_minutes.saturating_mul(60))),
            sftp_server: SFTP_SERVERS.iter().map(PathBuf::from).find(|p| p.is_file()),
            handshake: HANDSHAKE,
        }
    }
}

/// This user's name, home and shell from the password database.
pub(crate) fn passwd_entry() -> (Option<String>, Option<PathBuf>, Option<PathBuf>) {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: a zeroed passwd is a valid out-parameter for getpwuid_r.
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16 << 10];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: getpwuid_r writes into `pw` and `buf` (sized as given) and sets `out`.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pw,
            buf.as_mut_ptr(),
            buf.len(),
            &mut out,
        )
    };
    if rc != 0 || out.is_null() {
        return (None, None, None);
    }
    let field = |p: *const libc::c_char| {
        if p.is_null() {
            return None;
        }
        // SAFETY: getpwuid_r's strings are NUL-terminated and live in `buf`.
        let c = unsafe { CStr::from_ptr(p) };
        let s = std::ffi::OsStr::from_bytes(c.to_bytes()).to_owned();
        (!s.is_empty()).then_some(s)
    };
    (
        field(pw.pw_name).map(|s| s.to_string_lossy().into_owned()),
        field(pw.pw_dir).map(PathBuf::from),
        field(pw.pw_shell).map(PathBuf::from),
    )
}

/// When anything last went through a channel (ms since the connection started), and how much;
/// and the commands running without a terminal.
struct Activity {
    commands: Arc<AtomicUsize>,
    start: Instant,
    last: AtomicU64,
    up: AtomicU64,
    down: AtomicU64,
}

impl Activity {
    fn new() -> Arc<Activity> {
        Arc::new(Activity {
            commands: Arc::default(),
            start: Instant::now(),
            last: AtomicU64::new(0),
            up: AtomicU64::new(0),
            down: AtomicU64::new(0),
        })
    }

    fn now(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn touch(&self) {
        self.last.store(self.now(), Ordering::Relaxed);
    }

    fn idle_for(&self) -> Duration {
        Duration::from_millis(self.now().saturating_sub(self.last.load(Ordering::Relaxed)))
    }
}

/// Serve one SSH connection on `stream` until it ends, `gone` does (the transport under it
/// closed) or it is idle for too long, holding `place` meanwhile. Logs its open and close.
pub async fn serve<S>(
    stream: S,
    key: PrivateKey,
    opts: Options,
    from: &str,
    place: Place,
    gone: watch::Receiver<()>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let activity = place.activity.clone();
    let _place = place;
    let config = Arc::new(russh::server::Config {
        server_id: russh::SshId::Standard(
            concat!("SSH-2.0-pooltime_", env!("CARGO_PKG_VERSION")).into(),
        ),
        methods: MethodSet::from(&[MethodKind::None][..]),
        auth_rejection_time: Duration::from_millis(100),
        auth_rejection_time_initial: Some(Duration::ZERO),
        keys: vec![key],
        inactivity_timeout: None,
        keepalive_interval: Some(KEEPALIVE),
        keepalive_max: 4,
        window_size: WINDOW,
        ..Default::default()
    });
    let idle = opts.idle;
    let deadline = tokio::time::Instant::now() + opts.handshake;
    let signed_in = Arc::new(AtomicBool::new(false));
    // Dropped when this returns, however the connection ended: every channel's child is hung up
    // then, even one whose stdin is full and so no longer reads its channel.
    let (_ending, ending) = watch::channel(());
    let handler = Handler {
        opts: Arc::new(opts),
        from: from.to_owned(),
        channels: HashMap::new(),
        live: Arc::new(AtomicUsize::new(0)),
        activity: activity.clone(),
        gone: ending,
        signed_in: signed_in.clone(),
        next: 0,
    };
    let mut gone = gone;
    tracing::info!(target: AUDIT, ?from, "ssh connection open");
    let t0 = Instant::now();
    // The session is polled here, not spawned: when this returns, it and the stream are dropped,
    // so a session stuck delivering to a channel that isn't read can't outlive its place.
    let started = tokio::time::timeout_at(
        deadline,
        russh::server::start_stream(config, stream, handler),
    );
    let ended = match started.await {
        Err(_) => "no SSH id from the client in time".to_owned(),
        Ok(Err(e)) => format!("failed: {e:#}"),
        Ok(Ok((handle, session))) => {
            tokio::pin!(session);
            let handshake = async {
                tokio::time::sleep_until(deadline).await;
                if signed_in.load(Ordering::SeqCst) {
                    std::future::pending::<()>().await;
                }
            };
            let watch = async {
                let Some(idle) = idle else {
                    return std::future::pending::<()>().await;
                };
                loop {
                    tokio::time::sleep(IDLE_TICK.min(idle)).await;
                    if activity.idle_for() >= idle {
                        return;
                    }
                }
            };
            tokio::select! {
                r = &mut session => match r {
                    Ok(()) => "closed".to_owned(),
                    Err(e) => format!("ended: {e:#}"),
                },
                _ = gone.changed() => "the connection to the server closed".to_owned(),
                () = handshake => "not signed in in time".to_owned(),
                () = watch => {
                    let mins = idle.map_or(0, |d| d.as_secs() / 60);
                    // Say why, then let the session send it and end, for a moment at most: a
                    // session stuck on a channel nobody reads never gets to it.
                    let bye = async {
                        let _ = handle
                            .disconnect(
                                russh::Disconnect::ByApplication,
                                format!("idle for {mins} minutes"),
                                String::new(),
                            )
                            .await;
                        std::future::pending::<()>().await
                    };
                    let _ = tokio::time::timeout(DRAIN, async {
                        tokio::select! {
                            _ = &mut session => {}
                            () = bye => {}
                        }
                    })
                    .await;
                    format!("idle for {mins} minutes")
                }
            }
        }
    };
    tracing::info!(
        target: AUDIT,
        ?from,
        secs = t0.elapsed().as_secs(),
        bytes_in = activity.up.load(Ordering::Relaxed),
        bytes_out = activity.down.load(Ordering::Relaxed),
        end = %ended,
        "ssh connection closed"
    );
}

/// What a channel has been asked for before it runs something.
struct Pending {
    channel: Option<Channel<Msg>>,
    /// Its place among the connection's [`MAX_CHANNELS`], held until it ends.
    slot: Slot,
    pty: Option<PtyAsk>,
    env: Vec<(String, String)>,
    /// A number for the log, per connection.
    n: u32,
}

#[derive(Clone, Debug)]
struct PtyAsk {
    term: String,
    cols: u16,
    rows: u16,
}

struct Handler {
    opts: Arc<Options>,
    from: String,
    /// Channels opened and not yet running anything.
    channels: HashMap<ChannelId, Pending>,
    /// Channels open, pending or running: running ones count until their relay ends.
    live: Arc<AtomicUsize>,
    activity: Arc<Activity>,
    /// Changes when [`serve`] returns: the connection has ended, its children are hung up.
    gone: watch::Receiver<()>,
    /// Set once the client has signed in, within [`Options::handshake`].
    signed_in: Arc<AtomicBool>,
    next: u32,
}

/// What a channel runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Run {
    /// The login shell.
    Shell,
    /// `<shell> -l -c <command>`.
    Exec(String),
    /// The `sftp-server`.
    Sftp,
}

/// Environment a client may set (OpenSSH's default `AcceptEnv`, plus the terminal's).
pub fn accepted_env(name: &str) -> bool {
    name == "LANG" || name.starts_with("LC_") || name == "TERM" || name == "COLORTERM"
}

/// `s` cut to `max` characters, with `…` when it was longer.
pub fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// What the log keeps of an exec's command line: its program (the first word, cut short), its
/// length and a short hash, so the same command can be matched without the log holding its
/// arguments (which may carry secrets).
pub fn command_summary(command: &str) -> (String, usize, String) {
    use sha2::Digest;
    let program = command.split_whitespace().next().unwrap_or("");
    let hash = sha2::Sha256::digest(command.as_bytes());
    (
        cut(program, LOGGED_PROGRAM),
        command.len(),
        hex::encode(&hash[..6]),
    )
}

impl Handler {
    /// Start `run` on channel `id` (already accepted), in a task of its own.
    fn start(&mut self, id: ChannelId, run: Run, session: &mut Session) -> anyhow::Result<()> {
        let Some(mut p) = self.channels.remove(&id) else {
            session.channel_failure(id)?;
            return Ok(());
        };
        let Some(channel) = p.channel.take() else {
            session.channel_failure(id)?;
            return Ok(());
        };
        let from = self.from.clone();
        let n = p.n;
        if run == Run::Sftp && self.opts.sftp_server.is_none() {
            tracing::info!(target: AUDIT, ?from, n, "ssh sftp refused: no sftp-server here");
            session.channel_failure(id)?;
            tokio::spawn(async move {
                let mut w = channel.make_writer_ext(Some(1));
                let _ = w
                    .write_all(
                        b"this machine has no sftp-server: use scp -O (the legacy protocol) or rsync\r\n",
                    )
                    .await;
                let _ = channel.close().await;
            });
            return Ok(());
        }
        let pty = p.pty.is_some();
        match &run {
            Run::Shell => tracing::info!(target: AUDIT, ?from, n, pty, "ssh shell"),
            Run::Exec(c) => {
                let (program, len, hash) = command_summary(c);
                tracing::info!(target: AUDIT, ?from, n, pty, ?program, len, %hash, "ssh exec")
            }
            Run::Sftp => tracing::info!(target: AUDIT, ?from, n, "ssh sftp"),
        }
        let job = Job {
            opts: self.opts.clone(),
            from: from.clone(),
            run,
            pty: p.pty.take(),
            env: std::mem::take(&mut p.env),
            activity: self.activity.clone(),
        };
        let slot = p.slot;
        let gone = self.gone.clone();
        match job.spawn() {
            Ok(child) => {
                session.channel_success(id)?;
                let command = (!pty).then(|| Slot::take(&self.activity.commands, usize::MAX));
                tokio::spawn(async move {
                    let _command = command;
                    let code = child.relay(channel, gone).await;
                    drop(slot);
                    tracing::info!(target: AUDIT, ?from, n, code, "ssh channel ended");
                });
            }
            Err(e) => {
                drop(slot);
                tracing::warn!(target: AUDIT, ?from, n, "ssh channel not started: {e:#}");
                session.channel_failure(id)?;
                tokio::spawn(async move {
                    let _ = channel.close().await;
                });
            }
        }
        Ok(())
    }
}

impl russh::server::Handler for Handler {
    type Error = anyhow::Error;

    // Who may connect was decided before a byte reached this server: the grant, the asker's
    // token and the agent's own dial-out (see the design doc).
    async fn auth_none(&mut self, _user: &str) -> Result<Auth, Self::Error> {
        self.signed_in.store(true, Ordering::SeqCst);
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Some(slot) = Slot::take(&self.live, MAX_CHANNELS) else {
            reply
                .reject(russh::ChannelOpenFailure::ResourceShortage)
                .await;
            return Ok(());
        };
        self.next += 1;
        self.channels.insert(
            channel.id(),
            Pending {
                channel: Some(channel),
                slot,
                pty: None,
                env: Vec::new(),
                n: self.next,
            },
        );
        reply.accept().await;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn pty_request(
        &mut self,
        id: ChannelId,
        term: &str,
        cols: u32,
        rows: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        match self.channels.get_mut(&id) {
            Some(p) => {
                p.pty = Some(PtyAsk {
                    term: plain_term(term),
                    cols: clamp_size(cols, 80),
                    rows: clamp_size(rows, 24),
                });
                session.channel_success(id)?;
            }
            None => session.channel_failure(id)?,
        }
        Ok(())
    }

    async fn env_request(
        &mut self,
        id: ChannelId,
        name: &str,
        value: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        match self.channels.get_mut(&id) {
            Some(p) if accepted_env(name) && p.env.len() < 64 => {
                p.env.push((name.to_owned(), value.to_owned()));
                session.channel_success(id)?;
            }
            _ => session.channel_failure(id)?,
        }
        Ok(())
    }

    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.start(id, Run::Shell, session)
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        self.start(id, Run::Exec(command), session)
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp" {
            return self.start(id, Run::Sftp, session);
        }
        tracing::info!(target: AUDIT, from = ?self.from, subsystem = ?cut(name, LOGGED_PROGRAM), "ssh subsystem refused");
        self.channels.remove(&id);
        session.channel_failure(id)?;
        Ok(())
    }

    async fn channel_close(
        &mut self,
        id: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.remove(&id);
        Ok(())
    }

    async fn data(
        &mut self,
        _id: ChannelId,
        data: &[u8],
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.activity.touch();
        self.activity
            .up
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    // Everything else (port, agent and X11 forwarding) keeps russh's default: refused.
}

/// A terminal name made of plain characters (else `xterm-256color`).
fn plain_term(term: &str) -> String {
    let ok = !term.is_empty()
        && term.len() <= 64
        && term
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b));
    if ok {
        term.to_owned()
    } else {
        "xterm-256color".to_owned()
    }
}

fn clamp_size(n: u32, default: u16) -> u16 {
    if n == 0 {
        default
    } else {
        n.min(1000) as u16
    }
}

/// One channel's program, ready to start.
struct Job {
    opts: Arc<Options>,
    from: String,
    run: Run,
    pty: Option<PtyAsk>,
    env: Vec<(String, String)>,
    activity: Arc<Activity>,
}

/// The command a channel runs, with its environment and folder; no stdio yet. `tty` is the
/// PTY's device (`SSH_TTY`), when it has one.
pub fn command_for(
    opts: &Options,
    run: &Run,
    env: &[(String, String)],
    term: Option<&str>,
    tty: Option<&Path>,
    from: &str,
) -> Command {
    let mut cmd = match run {
        Run::Sftp => Command::new(
            opts.sftp_server
                .as_deref()
                .unwrap_or(Path::new("sftp-server")),
        ),
        Run::Shell => {
            let mut c = Command::new(&opts.shell);
            c.arg("-l");
            c
        }
        Run::Exec(command) => {
            let mut c = Command::new(&opts.shell);
            c.args(["-l", "-c", command]);
            c
        }
    };
    cmd.env_clear()
        .env("HOME", &opts.home)
        .env("USER", &opts.user)
        .env("LOGNAME", &opts.user)
        .env("SHELL", &opts.shell)
        .env("PATH", &opts.path)
        .env("POOLTIME_SSH_FROM", from)
        .env("SSH_CONNECTION", SSH_CONNECTION)
        .env("SSH_CLIENT", SSH_CLIENT)
        .current_dir(&opts.home);
    if let Some(t) = tty {
        cmd.env("SSH_TTY", t);
    }
    for (k, v) in &opts.keep {
        cmd.env(k, v);
    }
    for (k, v) in env {
        if accepted_env(k) && (term.is_none() || k != "TERM") {
            cmd.env(k, v);
        }
    }
    if let Some(t) = term {
        cmd.env("TERM", t);
    }
    cmd
}

/// A started child and what moves its bytes.
struct Started {
    guard: ChildGuard,
    exited: oneshot::Receiver<std::io::Result<ExitStatus>>,
    io: Io,
    activity: Arc<Activity>,
}

enum Io {
    Pipes {
        stdin: Option<std::process::ChildStdin>,
        stdout: std::process::ChildStdout,
        stderr: Option<std::process::ChildStderr>,
    },
    Pty {
        master: OwnedFd,
        /// Reads of the PTY, in order; ends when the PTY does.
        output: mpsc::Receiver<Vec<u8>>,
        /// Keys for the PTY; dropping it ends the writer.
        input: mpsc::Sender<Bytes>,
    },
}

impl Job {
    fn spawn(self) -> anyhow::Result<Started> {
        let term = self.pty.as_ref().map(|p| p.term.as_str());
        let (child, io) = match &self.pty {
            Some(p) => {
                let (master, slave) =
                    pty::open_pty(Some(pty::winsize(p.cols, p.rows))).context("opening a PTY")?;
                let tty = tty_name(&slave);
                let mut cmd = command_for(
                    &self.opts,
                    &self.run,
                    &self.env,
                    term,
                    tty.as_deref(),
                    &self.from,
                );
                let (reader, writer) = (master.try_clone()?, master.try_clone()?);
                let child = pty::spawn_in_pty(&mut cmd, slave).context("starting the shell")?;
                // `cmd` holds the slave as stdio: release it so the master sees the child's end.
                drop(cmd);
                let (out_tx, output) = mpsc::channel::<Vec<u8>>(16);
                std::thread::spawn(move || {
                    let mut f = std::fs::File::from(reader);
                    let mut buf = vec![0u8; CHUNK];
                    // The master reads EIO once no process holds the PTY's other end.
                    while let Ok(n) = f.read(&mut buf) {
                        if n == 0 || out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                });
                let (input, mut in_rx) = mpsc::channel::<Bytes>(64);
                std::thread::spawn(move || {
                    let mut f = std::fs::File::from(writer);
                    while let Some(b) = in_rx.blocking_recv() {
                        if f.write_all(&b).is_err() {
                            break;
                        }
                    }
                });
                (
                    child,
                    Io::Pty {
                        master,
                        output,
                        input,
                    },
                )
            }
            None => {
                use std::os::unix::process::CommandExt;
                let mut cmd = command_for(&self.opts, &self.run, &self.env, None, None, &self.from);
                cmd.stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .process_group(0);
                let mut child = pty::spawn_locked(&mut cmd, &[]).context("starting the command")?;
                let io = Io::Pipes {
                    stdin: child.stdin.take(),
                    stdout: child.stdout.take().context("no stdout")?,
                    stderr: child.stderr.take(),
                };
                (child, io)
            }
        };
        let pid = child.id() as libc::pid_t;
        let done = Arc::new(AtomicBool::new(false));
        let guard = ChildGuard::track(pid, done.clone());
        let (exit_tx, exited) = oneshot::channel();
        let mut child = child;
        std::thread::spawn(move || {
            let status = child.wait();
            done.store(true, Ordering::SeqCst);
            let _ = exit_tx.send(status);
        });
        Ok(Started {
            guard,
            exited,
            io,
            activity: self.activity,
        })
    }
}

/// The terminal device `fd` is (`/dev/ttys003`), if any.
fn tty_name(fd: &OwnedFd) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = [0 as libc::c_char; 128];
    // SAFETY: `buf` is valid for its length; ttyname_r writes a NUL-terminated name into it.
    let rc = unsafe { libc::ttyname_r(fd.as_raw_fd(), buf.as_mut_ptr(), buf.len()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: on success the name is NUL-terminated within `buf`.
    let name = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(name.to_bytes())))
}

/// How long after a child has ended its process group is still ended with it. Later the number may be
/// another group's.
const GROUP_IS_OURS: Duration = Duration::from_secs(10);

/// How many of a child's outputs have bytes that wait for the client to take them.
#[derive(Clone, Default)]
struct Giving(Arc<std::sync::atomic::AtomicUsize>);

impl Giving {
    async fn give(&self, to: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> std::io::Result<()> {
        self.0.fetch_add(1, Ordering::Relaxed);
        let given = to.write_all(bytes).await;
        self.0.fetch_sub(1, Ordering::Relaxed);
        given
    }

    /// Ends once nothing was given for [`DRAIN`] in all.
    async fn idle(&self) {
        let step = DRAIN / 20;
        let mut left = 20;
        while left > 0 {
            tokio::time::sleep(step).await;
            if self.0.load(Ordering::Relaxed) == 0 {
                left -= 1;
            }
        }
    }
}

/// Copy `from` (a child's output) to `to` (the channel) until it ends; bytes count as activity.
async fn copy_out<R, W>(mut from: R, mut to: W, activity: Arc<Activity>, giving: Giving)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if giving.give(&mut to, &buf[..n]).await.is_err() {
            break;
        }
        activity.touch();
        activity.down.fetch_add(n as u64, Ordering::Relaxed);
    }
    let _ = to.flush().await;
}

fn signal_number(sig: &Sig) -> Option<libc::c_int> {
    Some(match sig {
        Sig::ABRT => libc::SIGABRT,
        Sig::ALRM => libc::SIGALRM,
        Sig::FPE => libc::SIGFPE,
        Sig::HUP => libc::SIGHUP,
        Sig::ILL => libc::SIGILL,
        Sig::INT => libc::SIGINT,
        Sig::KILL => libc::SIGKILL,
        Sig::PIPE => libc::SIGPIPE,
        Sig::QUIT => libc::SIGQUIT,
        Sig::SEGV => libc::SIGSEGV,
        Sig::TERM => libc::SIGTERM,
        Sig::USR1 => libc::SIGUSR1,
        Sig::Custom(_) => return None,
    })
}

impl Started {
    /// Move bytes between the child and `channel` until the child ends (then what it still
    /// wrote, its exit status, EOF and close), or the channel or `gone` does (then the child is
    /// hung up). The exit code sent, if any.
    ///
    /// Input is handed to the child's stdin (or PTY) through a small queue. While the child
    /// doesn't take it, the channel isn't read (that is the backpressure), but the child's
    /// end and `gone` still are: a dropped connection always ends the child.
    async fn relay(self, channel: Channel<Msg>, mut gone: watch::Receiver<()>) -> Option<i32> {
        let Started {
            guard,
            mut exited,
            io,
            activity,
        } = self;
        let (mut rx, tx) = channel.split();
        let giving = Giving::default();
        // `input` feeds the child; `eof_closes`: the client's EOF closes it (pipes, not a PTY,
        // whose shell reads ^D, as sshd).
        let (mut outputs, mut input, master, eof_closes, feeder) = match io {
            Io::Pipes {
                stdin,
                stdout,
                stderr,
            } => {
                let mut outs = Vec::new();
                if let Ok(o) = tokio::process::ChildStdout::from_std(stdout) {
                    outs.push(tokio::spawn(copy_out(
                        o,
                        tx.make_writer(),
                        activity.clone(),
                        giving.clone(),
                    )));
                }
                if let Some(e) = stderr.and_then(|e| tokio::process::ChildStderr::from_std(e).ok())
                {
                    outs.push(tokio::spawn(copy_out(
                        e,
                        tx.make_writer_ext(Some(1)),
                        activity.clone(),
                        giving.clone(),
                    )));
                }
                let (feed, mut queue) = mpsc::channel::<Bytes>(4);
                let stdin = stdin.and_then(|s| tokio::process::ChildStdin::from_std(s).ok());
                let feeder = tokio::spawn(async move {
                    let Some(mut s) = stdin else { return };
                    while let Some(b) = queue.recv().await {
                        if s.write_all(&b).await.is_err() {
                            break;
                        }
                    }
                    // Dropping `s` closes the child's stdin.
                });
                (outs, Some(feed), None, true, Some(feeder))
            }
            Io::Pty {
                master,
                mut output,
                input,
            } => {
                let mut w = tx.make_writer();
                let (a, giving) = (activity.clone(), giving.clone());
                let out = tokio::spawn(async move {
                    while let Some(b) = output.recv().await {
                        if giving.give(&mut w, &b).await.is_err() {
                            break;
                        }
                        a.touch();
                        a.down.fetch_add(b.len() as u64, Ordering::Relaxed);
                    }
                    let _ = w.flush().await;
                });
                (vec![out], Some(input), Some(master), false, None)
            }
        };
        // Input read from the channel that the child hasn't taken yet.
        let mut held: Option<Bytes> = None;
        let status = loop {
            let feed = input.clone().filter(|_| held.is_some());
            tokio::select! {
                status = &mut exited => break Some(status),
                _ = gone.changed() => break None,
                permit = async move {
                    match feed {
                        Some(f) => f.reserve_owned().await,
                        None => std::future::pending().await,
                    }
                } => match (permit, held.take()) {
                    (Ok(p), Some(data)) => {
                        p.send(data);
                    }
                    // The child's input is gone: what comes is dropped.
                    _ => input = None,
                },
                msg = rx.wait(), if held.is_none() => match msg {
                    Some(ChannelMsg::Data { data }) => {
                        if input.is_some() {
                            held = Some(data);
                        }
                    }
                    Some(ChannelMsg::Eof) => {
                        if eof_closes {
                            input = None;
                        }
                    }
                    Some(ChannelMsg::WindowChange { col_width, row_height, .. }) => {
                        if let Some(m) = master.as_ref() {
                            pty::set_size(
                                m.as_raw_fd(),
                                clamp_size(col_width, 80),
                                clamp_size(row_height, 24),
                            );
                        }
                    }
                    Some(ChannelMsg::Signal { signal }) => {
                        if let Some(n) = signal_number(&signal) {
                            signal_group(guard.pid, &guard.done, n);
                        }
                    }
                    Some(ChannelMsg::Close) | None => break None,
                    Some(_) => {}
                },
            }
        };
        drop(input);
        let Some(status) = status else {
            // The channel or the connection is gone: hang up, as sshd does.
            guard.hang_up(exited).await;
            for o in outputs {
                o.abort();
            }
            if let Some(f) = feeder {
                f.abort();
            }
            return None;
        };
        // The child has ended: what it wrote last still goes out, as fast as the client takes it.
        let ended = std::time::Instant::now();
        let drain = async {
            for o in outputs.iter_mut() {
                let _ = o.await;
            }
        };
        let left = async {
            loop {
                if let Some(ChannelMsg::Close) | None = rx.wait().await {
                    break;
                }
            }
        };
        let all = tokio::select! {
            biased;
            () = drain => true,
            () = giving.idle() => false,
            // Nobody is there to take it.
            () = left => false,
            _ = gone.changed() => false,
        };
        if !all && ended.elapsed() < GROUP_IS_OURS {
            // Something it started still holds its output: end the rest of its group.
            // SAFETY: plain kill of the group the child led (it may live on in its members).
            unsafe { libc::kill(-guard.pid, libc::SIGKILL) };
        }
        for o in &outputs {
            o.abort();
        }
        if let Some(f) = feeder {
            f.abort();
        }
        let code = match status {
            Ok(Ok(st)) => exit_code(st),
            _ => 1,
        };
        finish(&tx, code).await;
        Some(code)
    }
}

/// Exit status, EOF and close, as a finished command's channel ends.
async fn finish(tx: &ChannelWriteHalf<Msg>, code: i32) {
    let _ = tx.exit_status(u32::try_from(code).unwrap_or(1)).await;
    let _ = tx.eof().await;
    let _ = tx.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_env_is_taken() {
        for ok in ["LANG", "LC_ALL", "LC_CTYPE", "TERM", "COLORTERM"] {
            assert!(accepted_env(ok), "{ok}");
        }
        for no in [
            "PATH",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "HOME",
            "BASH_ENV",
            "lang",
        ] {
            assert!(!accepted_env(no), "{no}");
        }
    }

    #[test]
    fn the_log_keeps_a_commands_program_length_and_hash_only() {
        assert_eq!(cut("ls -la", 64), "ls -la");
        let long = "é".repeat(300);
        let c = cut(&long, LOGGED_PROGRAM);
        assert_eq!(c.chars().count(), LOGGED_PROGRAM + 1);
        assert!(c.ends_with('…'));
        let (program, len, hash) = command_summary("curl -H 'Authorization: Bearer SECRET' x");
        assert_eq!(program, "curl");
        assert_eq!(len, 40);
        assert_eq!(hash.len(), 12);
        assert_eq!(
            command_summary("curl -H 'Authorization: Bearer SECRET' x").2,
            hash
        );
        assert_ne!(
            command_summary("curl -H 'Authorization: Bearer OTHER' x").2,
            hash
        );
        // A program with control characters is logged with Debug escaping.
        let (p, _, _) = command_summary("evil\u{1b}[2J rest");
        assert_eq!(format!("{p:?}"), "\"evil\\u{1b}[2J\"");
    }

    #[test]
    fn odd_terminal_names_become_xterm() {
        assert_eq!(plain_term("xterm-256color"), "xterm-256color");
        assert_eq!(plain_term("screen.xterm"), "screen.xterm");
        assert_eq!(plain_term("x;rm -rf"), "xterm-256color");
        assert_eq!(plain_term(""), "xterm-256color");
    }

    fn opts(home: &Path) -> Options {
        Options {
            shell: PathBuf::from("/bin/sh"),
            home: home.to_path_buf(),
            user: "me".into(),
            path: "/usr/bin:/bin".into(),
            keep: vec![("TMPDIR".into(), "/tmp/x".into())],
            idle: None,
            sftp_server: None,
            handshake: HANDSHAKE,
        }
    }

    #[test]
    fn commands_run_in_a_clean_login_environment() {
        let d = tempfile::tempdir().unwrap();
        let o = opts(d.path());
        let env = vec![
            ("LANG".to_owned(), "C.UTF-8".to_owned()),
            ("LD_PRELOAD".to_owned(), "/x.so".to_owned()),
            ("TERM".to_owned(), "dumb".to_owned()),
        ];
        let c = command_for(
            &o,
            &Run::Exec("echo hi".into()),
            &env,
            Some("xterm"),
            Some(Path::new("/dev/ttys009")),
            "machine mini",
        );
        let args: Vec<_> = c
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-l", "-c", "echo hi"]);
        assert_eq!(c.get_program(), "/bin/sh");
        let envs: HashMap<String, Option<String>> = c
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(envs["HOME"].as_deref(), d.path().to_str());
        assert_eq!(envs["LANG"].as_deref(), Some("C.UTF-8"));
        assert_eq!(envs["TERM"].as_deref(), Some("xterm"));
        assert_eq!(envs["TMPDIR"].as_deref(), Some("/tmp/x"));
        assert_eq!(envs["POOLTIME_SSH_FROM"].as_deref(), Some("machine mini"));
        assert!(!envs.contains_key("LD_PRELOAD"));
        assert_eq!(envs["SSH_TTY"].as_deref(), Some("/dev/ttys009"));
        assert!(envs["SSH_CONNECTION"].is_some() && envs["SSH_CLIENT"].is_some());
        assert_eq!(c.get_current_dir(), Some(d.path()));
        let shell = command_for(&o, &Run::Shell, &[], None, None, "view laptop");
        assert!(!shell.get_envs().any(|(k, _)| k == "SSH_TTY"));
        let args: Vec<_> = shell.get_args().collect();
        assert_eq!(args, ["-l"]);
    }

    /// A connection to [`serve`] over an in-memory pipe, as OpenSSH would make it, and the
    /// sender whose drop says the transport under it is gone.
    struct Client;

    impl russh::client::Handler for Client {
        type Error = russh::Error;

        async fn check_server_key(
            &mut self,
            _: &russh::keys::PublicKeyOrCertificate,
        ) -> Result<bool, Self::Error> {
            Ok(true)
        }
    }

    async fn connected(
        home: &Path,
    ) -> (
        russh::client::Handle<Client>,
        watch::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        connected_with(opts(home)).await
    }

    async fn connected_with(
        o: Options,
    ) -> (
        russh::client::Handle<Client>,
        watch::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let place = Shells::default().place(1).unwrap();
        connected_in(place, o).await
    }

    async fn connected_in(
        place: Place,
        o: Options,
    ) -> (
        russh::client::Handle<Client>,
        watch::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        connected_as(place, o, Default::default()).await
    }

    async fn connected_as(
        place: Place,
        o: Options,
        config: Arc<russh::client::Config>,
    ) -> (
        russh::client::Handle<Client>,
        watch::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        use russh::keys::ssh_key::private::Ed25519Keypair;
        let (theirs, ours) = tokio::io::duplex(DUPLEX);
        let key = PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]));
        let (gone_tx, gone) = watch::channel(());
        let server = tokio::spawn(async move {
            serve(ours, key, o, "machine laptop", place, gone).await;
        });
        let mut h = russh::client::connect_stream(config, theirs, Client)
            .await
            .unwrap();
        assert!(h.authenticate_none("me").await.unwrap().success());
        (h, gone_tx, server)
    }

    /// The first line `channel` sends.
    async fn first_line(channel: &mut Channel<russh::client::Msg>) -> String {
        let mut out = Vec::new();
        while !out.contains(&b'\n') {
            match channel.wait().await {
                Some(ChannelMsg::Data { data }) => out.extend_from_slice(&data),
                Some(_) => {}
                None => break,
            }
        }
        String::from_utf8_lossy(&out)
            .lines()
            .next()
            .unwrap_or("")
            .to_owned()
    }

    fn alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    fn the_agent_checks_who_asks_and_reads_its_limit_on_every_open() {
        let d = tempfile::tempdir().unwrap();
        let mut cfg = AgentConfig::new(
            "https://127.0.0.1:1".into(),
            "t".into(),
            "mini".into(),
            d.path().join("server.pem"),
        );
        let id = "0123456789abcdef0123456789abcdef";
        let shells = Shells::default();
        // Malformed ids and askers never get a place.
        assert!(shells.admit(&cfg, "../x", "machine laptop").is_err());
        assert!(shells.admit(&cfg, id, "laptop").is_err());
        assert!(shells.admit(&cfg, id, "machine a\nb").is_err());
        // allow_from is the agent's own check, whatever the server said.
        cfg.shell.allow_from = vec!["laptop".into(), "view:owner".into()];
        let e = shells.admit(&cfg, id, "machine mini-2").err().unwrap();
        assert!(e.to_string().contains("allow_from"), "{e}");
        let a = shells.admit(&cfg, id, "machine laptop").unwrap();
        let b = shells.admit(&cfg, id, "view owner").unwrap();
        assert_eq!(shells.open_count(), 2);
        // The limit is read on each open: lowered, the next is refused; raised, taken.
        cfg.shell.max_sessions = 2;
        assert!(shells.admit(&cfg, id, "machine laptop").is_err());
        cfg.shell.max_sessions = 3;
        let c = shells.admit(&cfg, id, "machine laptop").unwrap();
        drop((a, b, c));
        assert_eq!(shells.open_count(), 0);
        cfg.shell.enabled = false;
        assert!(shells.admit(&cfg, id, "machine laptop").is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn running_channels_count_toward_the_cap_until_they_end() {
        let d = tempfile::tempdir().unwrap();
        let (h, _gone, _server) = connected(d.path()).await;
        let mut sleepers = Vec::new();
        for _ in 0..MAX_CHANNELS - 1 {
            let c = h.channel_open_session().await.unwrap();
            c.exec(true, "exec sleep 30").await.unwrap();
            sleepers.push(c);
        }
        let mut quick = h.channel_open_session().await.unwrap();
        quick.exec(true, "exit 4").await.unwrap();
        let mut code = None;
        while let Some(m) = quick.wait().await {
            if let ChannelMsg::ExitStatus { exit_status } = m {
                code = Some(exit_status);
            }
        }
        assert_eq!(code, Some(4));
        // The ended one gave its place back; the running ones still hold theirs.
        let again = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(c) = h.channel_open_session().await {
                    return c;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("a place came back");
        assert!(h.channel_open_session().await.is_err(), "over the cap");
        drop(again);
        drop(sleepers);
    }

    /// A client that takes its time (`| less`, a slow line) gets all of it, however long the command has
    /// been over by then.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_slow_client_gets_all_of_what_a_command_printed() {
        let d = tempfile::tempdir().unwrap();
        // It takes little in advance.
        let config = russh::client::Config {
            window_size: 32 << 10,
            channel_buffer_size: 1,
            ..Default::default()
        };
        let place = Shells::default().place(1).unwrap();
        let (h, _gone, _server) = connected_as(place, opts(d.path()), Arc::new(config)).await;
        let mut c = h.channel_open_session().await.unwrap();
        let print = "head -c 400000 /dev/zero; touch over";
        c.exec(true, print).await.unwrap();
        let (mut got, mut code) = (0, None);
        while let Some(msg) = c.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    got += data.len();
                    // Slower than the command from the start, so that its end finds output still waiting.
                    let over = d.path().join("over").exists();
                    let wait = if over { DRAIN } else { DRAIN / 10 };
                    tokio::time::sleep(wait).await;
                }
                ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                _ => {}
            }
        }
        assert_eq!((got, code), (400_000, Some(0)));
    }

    /// What the command left running holds its output: the end of the command is the end all the same.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn what_a_command_left_running_holds_nothing_up() {
        let d = tempfile::tempdir().unwrap();
        let (h, _gone, _server) = connected(d.path()).await;
        let mut c = h.channel_open_session().await.unwrap();
        c.exec(true, "sleep 1000 & echo $!").await.unwrap();
        let pid: libc::pid_t = first_line(&mut c).await.trim().parse().unwrap();
        let code = tokio::time::timeout(Duration::from_secs(60), async {
            let mut code = None;
            while let Some(msg) = c.wait().await {
                if let ChannelMsg::ExitStatus { exit_status } = msg {
                    code = Some(exit_status);
                }
            }
            code
        });
        assert_eq!(code.await.expect("it hangs"), Some(0));
        let ended = tokio::time::timeout(Duration::from_secs(10), async {
            while alive(pid) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        assert!(ended.await.is_ok());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_dropped_connection_ends_a_child_that_never_reads_stdin() {
        let d = tempfile::tempdir().unwrap();
        let (h, gone, server) = connected(d.path()).await;
        let mut c = h.channel_open_session().await.unwrap();
        c.exec(true, "echo $$; exec sleep 1000").await.unwrap();
        let pid: libc::pid_t = first_line(&mut c).await.trim().parse().unwrap();
        assert!(alive(pid));
        // Far more input than the pipe, the queue and the SSH window hold: the sender stalls.
        let (_rx, tx) = c.split();
        let feeding = tokio::spawn(async move {
            let chunk = vec![b'x'; 64 << 10];
            for _ in 0..256 {
                if tx.data(&chunk[..]).await.is_err() {
                    break;
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(
            !feeding.is_finished(),
            "the child should have stopped taking input"
        );
        assert!(alive(pid));
        // The transport goes: the child is hung up even though its stdin is full.
        drop(gone);
        let ended = tokio::time::timeout(Duration::from_secs(10), async {
            while alive(pid) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(ended.is_ok(), "pid {pid} still runs");
        tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("the connection ends")
            .unwrap();
        feeding.abort();
        drop(h);
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_idle_connection_ends_even_when_a_child_stops_taking_input() {
        let d = tempfile::tempdir().unwrap();
        let o = Options {
            idle: Some(Duration::from_secs(1)),
            ..opts(d.path())
        };
        let (h, _gone, server) = connected_with(o).await;
        let mut c = h.channel_open_session().await.unwrap();
        c.exec(true, "echo $$; exec sleep 1000").await.unwrap();
        let pid: libc::pid_t = first_line(&mut c).await.trim().parse().unwrap();
        // Input the child never takes: the session stalls delivering it, so it can't take the
        // goodbye either, and nothing moves (idle).
        let (_rx, tx) = c.split();
        let feeding = tokio::spawn(async move {
            let chunk = vec![b'x'; 64 << 10];
            for _ in 0..256 {
                if tx.data(&chunk[..]).await.is_err() {
                    break;
                }
            }
        });
        tokio::time::timeout(Duration::from_secs(30), server)
            .await
            .expect("an idle connection ends though its session is stuck")
            .unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(10), async {
            while alive(pid) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(
            ended.is_ok(),
            "pid {pid} still runs after its connection ended"
        );
        feeding.abort();
        drop(h);
    }

    #[tokio::test]
    async fn a_client_that_never_signs_in_gives_its_place_back() {
        use russh::keys::ssh_key::private::Ed25519Keypair;
        use tokio::io::AsyncWriteExt;
        let d = tempfile::tempdir().unwrap();
        let places = Shells::default();
        // Silent from the start, and silent after its SSH id (in the key exchange).
        for hello in [&b""[..], b"SSH-2.0-OpenSSH_9.9\r\n"] {
            let (mut theirs, ours) = tokio::io::duplex(DUPLEX);
            theirs.write_all(hello).await.unwrap();
            let key = PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]));
            let o = Options {
                handshake: Duration::from_millis(300),
                ..opts(d.path())
            };
            let place = places.place(1).unwrap();
            let (_gone_tx, gone) = watch::channel(());
            let server = tokio::spawn(async move {
                serve(ours, key, o, "machine laptop", place, gone).await;
            });
            tokio::time::timeout(Duration::from_secs(10), server)
                .await
                .expect("the connection ends though the transport stays open")
                .unwrap();
            assert_eq!(places.open_count(), 0, "its place is free");
            drop(theirs);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_running_command_or_a_shell_just_used_counts_as_in_use() {
        let d = tempfile::tempdir().unwrap();
        let shells = Shells::default();
        let (h, gone, server) = connected_in(shells.place(2).unwrap(), opts(d.path())).await;
        let quiet = Duration::from_secs(1);
        assert_eq!(shells.in_use(), 1, "just opened");
        // A terminal left alone is not in use; typing in it is.
        let mut tty = h.channel_open_session().await.unwrap();
        tty.request_pty(true, "xterm", 80, 24, 0, 0, &[])
            .await
            .unwrap();
        tty.exec(true, "echo up; read x; echo got; sleep 1000")
            .await
            .unwrap();
        assert!(first_line(&mut tty).await.contains("up"));
        tokio::time::sleep(quiet * 3 / 2).await;
        assert_eq!(shells.in_use_within(quiet), 0, "idle");
        assert_eq!(shells.open_count(), 1);
        tty.data(&b"x\n"[..]).await.unwrap();
        tokio::time::sleep(quiet / 20).await;
        assert_eq!(shells.in_use_within(quiet), 1, "typed in");
        // A command without a terminal (rsync, scp, a build) is, however quiet, until it ends.
        let mut c = h.channel_open_session().await.unwrap();
        c.exec(true, "echo on; read x").await.unwrap();
        assert_eq!(first_line(&mut c).await.trim(), "on");
        tokio::time::sleep(quiet * 3 / 2).await;
        assert_eq!(shells.in_use_within(quiet), 1, "a command runs");
        c.data(&b"x\n"[..]).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while shells.in_use_within(quiet) > 0 {
                tokio::time::sleep(quiet / 20).await;
            }
        })
        .await
        .expect("the command ended");
        drop(gone);
        server.await.unwrap();
        assert_eq!(shells.open_count(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_signed_in_client_outlasts_the_handshake_limit() {
        let d = tempfile::tempdir().unwrap();
        let o = Options {
            handshake: Duration::from_millis(300),
            ..opts(d.path())
        };
        let (h, _gone, server) = connected_with(o).await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(!server.is_finished());
        let mut c = h.channel_open_session().await.unwrap();
        c.exec(true, "echo still").await.unwrap();
        assert_eq!(first_line(&mut c).await.trim(), "still");
        drop(h);
    }
}
