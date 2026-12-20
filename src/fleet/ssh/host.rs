//! The agent's SSH server. It never listens on a socket: each connection is a websocket the
//! agent dialed out to the fleet server for one grant ([`Shells::open`]), and the SSH protocol
//! runs on that websocket ([`russh`]). It serves the user's login shell, commands (with or
//! without a PTY) and the `sftp` subsystem, as the agent's own user; nothing else (no port,
//! agent or X11 forwarding). Each connection is logged (who asked, each channel's kind and an
//! exec's command line, cut short), never what goes through.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use bytes::Bytes;
use russh::keys::PrivateKey;
use russh::server::{Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, ChannelMsg, ChannelWriteHalf, MethodKind, MethodSet, Sig};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore};

use crate::fleet::agent::config::AgentConfig;
use crate::fleet::attach::host::{exit_code, signal_group, ChildGuard};
use crate::fleet::attach::pty;
use crate::fleet::tunnel::client::Dialer;

/// The `tracing` target every audit line uses.
pub const AUDIT: &str = "pooltime::ssh";
/// An exec's command line is cut to this many characters in the log.
pub const LOGGED_COMMAND: usize = 200;
/// Channels one connection may have open at once.
const MAX_CHANNELS: usize = 10;
/// How long output still coming after a child has ended is waited for.
const DRAIN: Duration = Duration::from_secs(2);
/// Bytes read from a child per write.
const CHUNK: usize = 32 << 10;
/// SSH keepalives to the client this often; four unanswered end the connection.
const KEEPALIVE: Duration = Duration::from_secs(30);
/// How often the idle timeout is checked.
const IDLE_TICK: Duration = Duration::from_secs(15);
/// The buffer between the websocket and the SSH server.
const DUPLEX: usize = 256 << 10;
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

/// The SSH connections this agent serves: at most `[shell] max_sessions` at once.
#[derive(Clone, Default)]
pub struct Shells(Arc<OnceLock<Arc<Semaphore>>>);

impl Shells {
    fn places(&self, max: u32) -> Arc<Semaphore> {
        self.0
            .get_or_init(|| Arc::new(Semaphore::new(max.max(1) as usize)))
            .clone()
    }

    /// Open connection `id` for `from`: refuse when shells are off or all places are taken,
    /// dial the server's agent half, then serve it in a task of its own. Returns once the
    /// websocket is open.
    pub async fn open(
        &self,
        cfg: &AgentConfig,
        dialer: &Dialer,
        id: &str,
        from: &str,
    ) -> anyhow::Result<()> {
        if !cfg.shell.enabled {
            bail!(
                "shells through the server are off on {} ([shell] enabled = false)",
                cfg.machine
            );
        }
        let max = cfg.shell.max_sessions.max(1);
        let place = self.places(max).try_acquire_owned().map_err(|_| {
            anyhow::anyhow!(
                "{} already has {max} shells open through the server; close one and try again",
                cfg.machine
            )
        })?;
        let key = super::hostkey::load_or_create(&super::hostkey::path_for(cfg))?;
        let opts = Options::for_agent(cfg);
        let ws = match dialer.dial(&format!("/fleet/v1/ssh/{id}/agent")).await {
            Ok(ws) => ws,
            Err(e) => {
                tracing::warn!(target: AUDIT, from, "ssh connection not joined: {e:#}");
                bail!(crate::fleet::server::tunnel::NO_ANSWER);
            }
        };
        let from = from.to_owned();
        tokio::spawn(async move {
            let (ours, theirs) = tokio::io::duplex(DUPLEX);
            let pump = tokio::spawn(super::client::pipe_ws(theirs, ws, SERVER_SILENT));
            serve(ours, key, opts, &from, place).await;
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
        let keep = ["TMPDIR", "POOLTIME_HOME"]
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
            .collect();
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
        }
    }
}

/// This user's name, home and shell from the password database.
fn passwd_entry() -> (Option<String>, Option<PathBuf>, Option<PathBuf>) {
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

/// When anything last went through a channel (ms since the connection started), and how much.
struct Activity {
    start: Instant,
    last: AtomicU64,
    up: AtomicU64,
    down: AtomicU64,
}

impl Activity {
    fn new() -> Arc<Activity> {
        Arc::new(Activity {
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

/// Serve one SSH connection on `stream` until it ends or is idle for too long, holding `place`
/// meanwhile. Logs its open and close.
pub async fn serve<S>(
    stream: S,
    key: PrivateKey,
    opts: Options,
    from: &str,
    place: OwnedSemaphorePermit,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let _place = place;
    let activity = Activity::new();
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
        ..Default::default()
    });
    let idle = opts.idle;
    let handler = Handler {
        opts: Arc::new(opts),
        from: from.to_owned(),
        channels: HashMap::new(),
        activity: activity.clone(),
        next: 0,
    };
    tracing::info!(target: AUDIT, from, "ssh connection open");
    let t0 = Instant::now();
    let ended = match russh::server::run_stream(config, stream, handler).await {
        Err(e) => format!("failed: {e:#}"),
        Ok(running) => {
            let handle = running.handle();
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
                r = running => match r {
                    Ok(()) => "closed".to_owned(),
                    Err(e) => format!("ended: {e:#}"),
                },
                () = watch => {
                    let mins = idle.map_or(0, |d| d.as_secs() / 60);
                    let _ = handle
                        .disconnect(
                            russh::Disconnect::ByApplication,
                            format!("idle for {mins} minutes"),
                            String::new(),
                        )
                        .await;
                    format!("idle for {mins} minutes")
                }
            }
        }
    };
    tracing::info!(
        target: AUDIT,
        from,
        secs = t0.elapsed().as_secs(),
        bytes_in = activity.up.load(Ordering::Relaxed),
        bytes_out = activity.down.load(Ordering::Relaxed),
        end = %ended,
        "ssh connection closed"
    );
}

/// What a channel has been asked for before it runs something.
#[derive(Default)]
struct Pending {
    channel: Option<Channel<Msg>>,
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
    channels: HashMap<ChannelId, Pending>,
    activity: Arc<Activity>,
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

/// `s` cut to [`LOGGED_COMMAND`] characters, with `…` when it was longer.
pub fn cut(s: &str) -> String {
    match s.char_indices().nth(LOGGED_COMMAND) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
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
            tracing::info!(target: AUDIT, %from, n, "ssh sftp refused: no sftp-server here");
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
            Run::Shell => tracing::info!(target: AUDIT, %from, n, pty, "ssh shell"),
            Run::Exec(c) => {
                tracing::info!(target: AUDIT, %from, n, pty, command = %cut(c), "ssh exec")
            }
            Run::Sftp => tracing::info!(target: AUDIT, %from, n, "ssh sftp"),
        }
        let job = Job {
            opts: self.opts.clone(),
            from: from.clone(),
            run,
            pty: p.pty.take(),
            env: std::mem::take(&mut p.env),
            activity: self.activity.clone(),
        };
        match job.spawn() {
            Ok(child) => {
                session.channel_success(id)?;
                tokio::spawn(async move {
                    let code = child.relay(channel).await;
                    tracing::info!(target: AUDIT, %from, n, code, "ssh channel ended");
                });
            }
            Err(e) => {
                tracing::warn!(target: AUDIT, %from, n, "ssh channel not started: {e:#}");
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
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.channels.len() >= MAX_CHANNELS {
            reply
                .reject(russh::ChannelOpenFailure::ResourceShortage)
                .await;
            return Ok(());
        }
        self.next += 1;
        self.channels.insert(
            channel.id(),
            Pending {
                channel: Some(channel),
                n: self.next,
                ..Default::default()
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
        tracing::info!(target: AUDIT, from = %self.from, subsystem = %cut(name), "ssh subsystem refused");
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

/// The command a channel runs, with its environment and folder; no stdio yet.
pub fn command_for(
    opts: &Options,
    run: &Run,
    env: &[(String, String)],
    term: Option<&str>,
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
        .current_dir(&opts.home);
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
        let mut cmd = command_for(&self.opts, &self.run, &self.env, term, &self.from);
        let (child, io) = match &self.pty {
            Some(p) => {
                let (master, slave) =
                    pty::open_pty(Some(pty::winsize(p.cols, p.rows))).context("opening a PTY")?;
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

/// Copy `from` (a child's output) to `to` (the channel) until it ends; bytes count as activity.
async fn copy_out<R, W>(mut from: R, mut to: W, activity: Arc<Activity>)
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
        if to.write_all(&buf[..n]).await.is_err() {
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
    /// wrote, its exit status, EOF and close) or the channel does (then the child is hung up).
    /// The exit code sent, if any.
    async fn relay(self, channel: Channel<Msg>) -> Option<i32> {
        let Started {
            guard,
            mut exited,
            io,
            activity,
        } = self;
        let (mut rx, tx) = channel.split();
        let (mut outputs, mut stdin, master, mut input) = match io {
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
                    )));
                }
                if let Some(e) = stderr.and_then(|e| tokio::process::ChildStderr::from_std(e).ok())
                {
                    outs.push(tokio::spawn(copy_out(
                        e,
                        tx.make_writer_ext(Some(1)),
                        activity.clone(),
                    )));
                }
                let stdin = stdin.and_then(|s| tokio::process::ChildStdin::from_std(s).ok());
                (outs, stdin, None, None)
            }
            Io::Pty {
                master,
                mut output,
                input,
            } => {
                let mut w = tx.make_writer();
                let a = activity.clone();
                let out = tokio::spawn(async move {
                    while let Some(b) = output.recv().await {
                        if w.write_all(&b).await.is_err() {
                            break;
                        }
                        a.touch();
                        a.down.fetch_add(b.len() as u64, Ordering::Relaxed);
                    }
                    let _ = w.flush().await;
                });
                (vec![out], None, Some(master), Some(input))
            }
        };
        let status = loop {
            tokio::select! {
                status = &mut exited => break Some(status),
                msg = rx.wait() => match msg {
                    Some(ChannelMsg::Data { data }) => {
                        if let Some(s) = stdin.as_mut() {
                            if s.write_all(&data).await.is_err() {
                                stdin = None;
                            }
                        } else if let Some(i) = input.as_ref() {
                            if i.send(data).await.is_err() {
                                input = None;
                            }
                        }
                    }
                    // Closes the command's stdin; a PTY gets none (its shell reads ^D), as sshd.
                    Some(ChannelMsg::Eof) => stdin = None,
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
        drop(stdin);
        drop(input);
        let Some(status) = status else {
            // The channel or the connection is gone: hang up, as sshd does.
            guard.hang_up(exited).await;
            for o in outputs {
                o.abort();
            }
            return None;
        };
        // The child has ended: what it wrote last still goes out, for a little while.
        let drain = async {
            for o in outputs.iter_mut() {
                let _ = o.await;
            }
        };
        if tokio::time::timeout(DRAIN, drain).await.is_err() {
            // Something it started still holds its output: end the rest of its group.
            // SAFETY: plain kill of the group the child led (it may live on in its members).
            unsafe { libc::kill(-guard.pid, libc::SIGKILL) };
            for o in &outputs {
                o.abort();
            }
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
    fn long_commands_are_cut_for_the_log() {
        assert_eq!(cut("ls -la"), "ls -la");
        let long = "é".repeat(300);
        let c = cut(&long);
        assert_eq!(c.chars().count(), LOGGED_COMMAND + 1);
        assert!(c.ends_with('…'));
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
        assert_eq!(c.get_current_dir(), Some(d.path()));
        let shell = command_for(&o, &Run::Shell, &[], None, "view laptop");
        let args: Vec<_> = shell.get_args().collect();
        assert_eq!(args, ["-l"]);
    }
}
