//! The agent's half of an attach stream: wait for the view's `start`, resolve the session from
//! this agent's own listing, run its profile's `claude attach <job>` in a PTY and relay it.
//! Each runs in a task of its own; the child is hung up when the link goes.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use super::frame::{plain_session_id, plain_term, plain_word, Control};
use super::pty;
use crate::fleet::agent::profiles::ProfileSet;
use crate::fleet::claude::{jobfiles, ClaudeCli};
use crate::fleet::tunnel::client::{Dialer, Ws};

/// Attach streams open at once on one agent: the server's per-machine limit.
pub const MAX_ATTACHES: usize = 32;
/// An idle stream (a view's spare) waits this long for its `start`.
const START_WAIT: Duration = Duration::from_secs(30 * 60);
/// The server pings every 5 s; silence for this long means the link is gone.
const SILENT: Duration = Duration::from_secs(15);
/// How long a hung-up child has before it is killed.
const HANGUP_GRACE: Duration = Duration::from_secs(2);
/// How long output still coming after the child has ended is waited for.
const DRAIN: Duration = Duration::from_secs(2);
/// Bytes read from the PTY per frame.
const CHUNK: usize = 16 << 10;

/// The view's terminal, as `claude attach` is told of it: nothing else from the view reaches
/// its environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewTerm {
    /// `TERM` (plain, [`plain_term`]).
    pub term: String,
    /// The view's terminal does 24-bit colour (its `COLORTERM` said so).
    pub truecolor: bool,
    /// Its `TERM_PROGRAM` and `TERM_PROGRAM_VERSION`, when plain ([`plain_word`]). Claude Code
    /// turns on the keyboard modes that tell Shift+Enter from Enter only in a terminal it
    /// knows by this name.
    pub program: Option<String>,
    pub program_version: Option<String>,
}

/// The command that attaches to job `job_id`: the profile's own Claude Code (`argv`, `env`)
/// plus `attach <job>`, in `cwd` (home when that folder is gone). No shell. Its terminal is the
/// view's (`view`): `TERM`, `COLORTERM=truecolor` when the view's says so, and `TERM_PROGRAM`
/// (with its version) when the view named one; never this agent's own.
pub fn attach_command(cli: &ClaudeCli, job_id: &str, cwd: &Path, view: &ViewTerm) -> Command {
    let (program, base) = cli
        .argv
        .split_first()
        .map_or(("claude", &[][..]), |(p, b)| (p.as_str(), b));
    let mut cmd = Command::new(program);
    cmd.args(base)
        .arg("attach")
        .arg(job_id)
        .envs(&cli.env)
        .env("TERM", &view.term);
    if view.truecolor {
        cmd.env("COLORTERM", "truecolor");
    } else {
        cmd.env_remove("COLORTERM");
    }
    match &view.program {
        Some(name) => cmd.env("TERM_PROGRAM", name),
        None => cmd.env_remove("TERM_PROGRAM"),
    };
    match view
        .program_version
        .as_ref()
        .filter(|_| view.program.is_some())
    {
        Some(version) => cmd.env("TERM_PROGRAM_VERSION", version),
        None => cmd.env_remove("TERM_PROGRAM_VERSION"),
    };
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    } else if let Some(home) = crate::config::home_dir() {
        cmd.current_dir(home);
    }
    cmd
}

/// Open attach stream `id`: dial the server's agent half, then run it in a task of its own
/// holding `place` (one of [`MAX_ATTACHES`]). Returns once the websocket is open.
pub async fn open(
    machine: &str,
    dialer: &Dialer,
    id: &str,
    profiles: Arc<ProfileSet>,
    place: OwnedSemaphorePermit,
) -> anyhow::Result<()> {
    // Failing to reach the server is no refusal: answered as the server says when nothing
    // came, the view tries again (it takes any other answer for the machine's "no" and ends).
    let ws = match dialer.dial(&format!("/fleet/v1/attach/{id}/agent")).await {
        Ok(ws) => ws,
        Err(e) => {
            tracing::warn!(%machine, "attach stream not joined: {e:#}");
            anyhow::bail!(crate::fleet::server::tunnel::NO_ANSWER);
        }
    };
    let machine = machine.to_owned();
    tracing::info!(%machine, "attach started");
    tokio::spawn(async move {
        let t0 = Instant::now();
        run(ws, profiles, place).await;
        tracing::info!(
            %machine,
            secs = t0.elapsed().as_secs(),
            "attach ended"
        );
    });
    Ok(())
}

/// One attach stream, start to end: everything it opened is closed and its child reaped
/// when this returns.
pub async fn run(ws: Ws, profiles: Arc<ProfileSet>, place: OwnedSemaphorePermit) {
    let _place = place;
    serve(ws, &profiles).await;
}

/// What a view's `start` asks for.
struct Start {
    session: String,
    cols: u16,
    rows: u16,
    view: ViewTerm,
}

async fn serve<S>(ws: WebSocketStream<S>, profiles: &ProfileSet)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut tx, mut rx) = ws.split();
    let Some(start) = wait_for_start(&mut rx).await else {
        let _ = tokio::time::timeout(SILENT, tx.close()).await;
        return;
    };
    let spawned = match spawn(profiles, &start).await {
        Ok(s) => s,
        Err(e) => {
            let msg = Control::Error {
                message: format!("{e:#}"),
            };
            let _ = tokio::time::timeout(SILENT, async {
                let _ = tx.send(Message::Text(msg.to_text().into())).await;
                let _ = tx.close().await;
            })
            .await;
            return;
        }
    };
    relay(spawned, &mut tx, &mut rx).await;
    let _ = tokio::time::timeout(SILENT, tx.close()).await;
}

/// The view's `start`: binary frames before it are dropped, other text ignored. `None` when
/// the link goes or nothing comes for [`START_WAIT`].
async fn wait_for_start<R, E>(rx: &mut R) -> Option<Start>
where
    R: futures_util::Stream<Item = Result<Message, E>> + Unpin,
{
    let deadline = tokio::time::Instant::now() + START_WAIT;
    loop {
        let wait = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(SILENT);
        if wait.is_zero() {
            return None;
        }
        match tokio::time::timeout(wait, rx.next()).await {
            Ok(Some(Ok(Message::Text(t)))) => {
                if let Some(Control::Start {
                    session,
                    cols,
                    rows,
                    term,
                    colorterm,
                    term_program,
                    term_program_version,
                }) = Control::parse(&t)
                {
                    let plain = |v: Option<String>| v.filter(|v| plain_word(v).is_some());
                    return Some(Start {
                        session,
                        cols,
                        rows,
                        view: ViewTerm {
                            term: plain_term(&term).to_owned(),
                            truecolor: colorterm.as_deref() == Some("truecolor"),
                            program: plain(term_program),
                            program_version: plain(term_program_version),
                        },
                    });
                }
            }
            Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) => return None,
            Ok(Some(Ok(_))) => {}
            // Silent for too long, or out of time.
            Err(_) => return None,
        }
    }
}

/// A child on a PTY, and the threads that move its bytes.
struct Spawned {
    master: OwnedFd,
    child: ChildGuard,
    /// The child's exit status, from the thread that reaps it.
    exited: oneshot::Receiver<std::io::Result<ExitStatus>>,
    /// Reads of the PTY, in order; ends when the PTY does.
    output: mpsc::Receiver<Vec<u8>>,
    /// Keys for the PTY, in order; dropping it ends the writer.
    input: mpsc::Sender<Bytes>,
    /// Hears of a move marking the session: the attach then closes.
    moving: crate::fleet::claude::lock::MovingWatch,
}

/// Refuse a session being moved away (by any of the ids given): an attach could start it again
/// here, or type into it while it winds down.
fn refuse_moving(ids: &[&str]) -> anyhow::Result<()> {
    if ids
        .iter()
        .any(|id| crate::fleet::claude::lock::moving_to(id).is_some())
    {
        anyhow::bail!("the session is moving");
    }
    Ok(())
}

/// Resolve `start`'s session and run its `claude attach` in a new PTY.
async fn spawn(profiles: &ProfileSet, start: &Start) -> anyhow::Result<Spawned> {
    if !plain_session_id(&start.session) {
        anyhow::bail!("that is not a session id");
    }
    let session = profiles.canonical(&start.session).await;
    // Whoever opens it is to see what it asks.
    profiles.prompts().let_go(&session, true);
    refuse_moving(&[&start.session, &session])?;
    let (info, p) = profiles.session(&session).await?;
    // A view may name it by its job; the move marks it by its session id.
    let moving = crate::fleet::claude::lock::MovingWatch::new(&[
        &start.session,
        &session,
        &info.session_id,
        &info.job_id,
    ]);
    refuse_moving(&[&info.session_id, &info.job_id])?;
    let mut cwd = PathBuf::from(&info.cwd);
    // Asleep: Claude Code starts it again only in a folder that is there.
    if info.pid.is_none() {
        let (dir, job) = (p.cli.resolved_config_dir(), info.job_id.clone());
        let left = tokio::task::spawn_blocking(move || jobfiles::leave_gone_folder(&dir, &job));
        if let Some(project) = left.await.context("looking for its folder")?? {
            tracing::info!(job = %info.job_id, "its worktree is gone; it opens in its project's folder");
            cwd = project;
        }
        // Opening it starts it.
        p.cli.before_start(&info.job_id).await?;
        // A move may have begun meanwhile.
        refuse_moving(&[&start.session, &session, &info.session_id, &info.job_id])?;
    }
    let mut cmd = attach_command(&p.cli, &info.job_id, &cwd, &start.view);
    let size = pty::winsize(start.cols, start.rows);
    // Every descriptor is made before the child is spawned: nothing after it can fail and
    // leave it running unguarded.
    let (master, reader, writer, child) = tokio::task::spawn_blocking(move || {
        let (master, slave) = pty::open_pty(Some(size))?;
        let (reader, writer) = (master.try_clone()?, master.try_clone()?);
        let child = pty::spawn_in_pty(&mut cmd, slave)?;
        // `cmd` holds the slave as stdio: release it so the master sees the child's end.
        drop(cmd);
        std::io::Result::Ok((master, reader, writer, child))
    })
    .await
    .context("starting claude attach")?
    .context("starting claude attach")?;
    let pid = child.id() as libc::pid_t;
    let done = Arc::new(AtomicBool::new(false));
    let guard = ChildGuard::track(pid, done.clone());
    let (exit_tx, exited) = oneshot::channel();
    {
        let done = done.clone();
        let mut child = child;
        std::thread::spawn(move || {
            let status = child.wait();
            done.store(true, Ordering::SeqCst);
            let _ = exit_tx.send(status);
        });
    }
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
    Ok(Spawned {
        master,
        child: guard,
        exited,
        output,
        input,
        moving,
    })
}

/// Move bytes between the child and the view until one of them ends: the child's end sends
/// what it still wrote, then `exit`; the link's end (closed, silent for [`SILENT`], or taking
/// nothing for as long) hangs the child up. So does a move marking the session (its `claude
/// attach` could wake it here, or type into it while it winds down), telling the view why.
/// A child this agent hung up itself ([`hang_up_children`], before it restarts) gets no
/// `exit`: the session goes on, and the view opens it again on the new agent, as after any
/// lost link. `exit` always means `claude attach` ended by itself (the session ended, or it
/// was left).
async fn relay<T, R, E>(mut s: Spawned, tx: &mut T, rx: &mut R)
where
    T: futures_util::Sink<Message> + Unpin,
    R: futures_util::Stream<Item = Result<Message, E>> + Unpin,
{
    let mut output_open = true;
    let mut heard = tokio::time::Instant::now();
    let status = loop {
        tokio::select! {
            status = &mut s.exited => break Some(status),
            chunk = s.output.recv(), if output_open => match chunk {
                Some(b) => {
                    let sent = tokio::time::timeout(SILENT, tx.send(Message::Binary(b.into())));
                    if !matches!(sent.await, Ok(Ok(()))) {
                        break None;
                    }
                }
                None => output_open = false,
            },
            msg = rx.next() => {
                heard = tokio::time::Instant::now();
                match msg {
                    Some(Ok(Message::Binary(b))) => {
                        // A child that takes no keys for this long is as good as gone.
                        let sent = tokio::time::timeout(SILENT, s.input.send(b));
                        if !matches!(sent.await, Ok(Ok(()))) {
                            break None;
                        }
                    }
                    Some(Ok(Message::Text(t))) => {
                        if let Some(Control::Size { cols, rows }) = Control::parse(&t) {
                            pty::set_size(s.master.as_raw_fd(), cols, rows);
                        }
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break None,
                    Some(Ok(_)) => {}
                }
            },
            _ = tokio::time::sleep_until(heard + SILENT) => break None,
            to = s.moving.wait() => {
                let msg = Control::Error {
                    message: format!("the session is moving to {to}"),
                };
                let _ = tokio::time::timeout(SILENT, tx.send(Message::Text(msg.to_text().into())))
                    .await;
                break None;
            }
        }
    };
    let Some(status) = status else {
        // The link is gone: hang up, as sshd does.
        s.child.hang_up(s.exited).await;
        return;
    };
    if s.child.hung.load(Ordering::SeqCst) {
        // Hung up for a restart: the link just closes.
        return;
    }
    // The child has ended: what it wrote last still goes out, for a little while.
    let stuck = output_open && {
        let drain = async {
            while let Some(b) = s.output.recv().await {
                if tx.send(Message::Binary(b.into())).await.is_err() {
                    break;
                }
            }
        };
        tokio::time::timeout(DRAIN, drain).await.is_err()
    };
    if stuck {
        // Something it started still holds the PTY: end the rest of its group. (One that left
        // the group with its own setsid is out of reach; its reader thread ends when it does.)
        // SAFETY: plain kill of the group the child led (it lives on in its other members).
        unsafe { libc::kill(-s.child.pid, libc::SIGKILL) };
    }
    let code = match status {
        Ok(Ok(st)) => exit_code(st),
        _ => 1,
    };
    let exit = Message::Text(Control::Exit { code }.to_text().into());
    let _ = tokio::time::timeout(SILENT, tx.send(exit)).await;
}

/// A child's exit status as a shell reports it: its code, or 128 + the signal that ended it.
pub(crate) fn exit_code(st: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    st.code()
        .or_else(|| st.signal().map(|s| 128 + s))
        .unwrap_or(1)
}

/// Signal the process group `pid` leads, unless it has been reaped (its pid may be someone
/// else's after that).
pub(crate) fn signal_group(pid: libc::pid_t, reaped: &AtomicBool, sig: libc::c_int) {
    if !reaped.load(Ordering::SeqCst) {
        // SAFETY: plain kill of the child's process group.
        unsafe { libc::kill(-pid, sig) };
    }
}

/// The `claude attach` children not yet reaped (each with its reaped flag), so all of them can
/// be hung up before the agent re-executes itself: their reapers are threads, which the exec
/// ends, and the new program never waits for children it didn't start.
#[derive(Default)]
pub struct Children(std::sync::Mutex<Vec<Kid>>);

/// A child not yet reaped: its pid, set once it is reaped (`done`), set once
/// [`Children::hang_up_all`] hung it up (`hung`).
struct Kid {
    pid: libc::pid_t,
    done: Arc<AtomicBool>,
    hung: Arc<AtomicBool>,
}

static CHILDREN: Children = Children(std::sync::Mutex::new(Vec::new()));

impl Children {
    fn add(&self, pid: libc::pid_t, done: Arc<AtomicBool>, hung: Arc<AtomicBool>) {
        let mut live = self.0.lock().unwrap_or_else(|e| e.into_inner());
        live.retain(|k| !k.done.load(Ordering::SeqCst));
        live.push(Kid { pid, done, hung });
    }

    /// Hang up every child not yet reaped: SIGHUP, SIGKILL to those still there after
    /// `grace`, then wait up to `grace` again for them to be reaped. How many there were.
    pub fn hang_up_all(&self, grace: Duration) -> usize {
        self.hang_up(grace, |_| true)
    }

    /// [`Children::hang_up_all`] for the children whose pid is `which`.
    fn hang_up(&self, grace: Duration, which: impl Fn(libc::pid_t) -> bool) -> usize {
        let live: Vec<Kid> = {
            let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let (take, keep): (Vec<Kid>, Vec<Kid>) = g
                .drain(..)
                .filter(|k| !k.done.load(Ordering::SeqCst))
                .partition(|k| which(k.pid));
            *g = keep;
            take
        };
        let reaped = |grace: Duration| {
            let t0 = Instant::now();
            while t0.elapsed() < grace && !live.iter().all(|k| k.done.load(Ordering::SeqCst)) {
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        for k in &live {
            // Before the signal: whoever waits for the child knows its end is ours.
            k.hung.store(true, Ordering::SeqCst);
            signal_group(k.pid, &k.done, libc::SIGHUP);
        }
        reaped(grace);
        for k in &live {
            signal_group(k.pid, &k.done, libc::SIGKILL);
        }
        reaped(grace);
        live.len()
    }
}

/// Hang up and reap every `claude attach` this agent runs (it is about to re-execute itself);
/// how many there were. Their views get no `exit` ([`relay`]) and reconnect to the new agent
/// as after any lost link.
pub fn hang_up_children() -> usize {
    CHILDREN.hang_up_all(HANGUP_GRACE)
}

/// The child (leading its own session and process group). Dropped before it has been reaped
/// (the task cancelled), it is hung up and then killed from a thread of its own.
pub(crate) struct ChildGuard {
    pub(crate) pid: libc::pid_t,
    /// Set once the child has been reaped.
    pub(crate) done: Arc<AtomicBool>,
    /// Set once [`hang_up_children`] hung it up: its end is the agent's doing, not its own.
    pub(crate) hung: Arc<AtomicBool>,
}

impl ChildGuard {
    /// Guard `pid` (reaped once `done` is set), and hang it up with the rest before the agent
    /// re-executes itself ([`hang_up_children`]). Used by the SSH server's children too.
    pub(crate) fn track(pid: libc::pid_t, done: Arc<AtomicBool>) -> ChildGuard {
        let hung = Arc::new(AtomicBool::new(false));
        CHILDREN.add(pid, done.clone(), hung.clone());
        ChildGuard { pid, done, hung }
    }

    /// SIGHUP, then SIGKILL after [`HANGUP_GRACE`]; returns once it is reaped.
    pub(crate) async fn hang_up(&self, mut exited: oneshot::Receiver<std::io::Result<ExitStatus>>) {
        signal_group(self.pid, &self.done, libc::SIGHUP);
        if tokio::time::timeout(HANGUP_GRACE, &mut exited)
            .await
            .is_err()
        {
            signal_group(self.pid, &self.done, libc::SIGKILL);
            let _ = exited.await;
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.done.load(Ordering::SeqCst) {
            return;
        }
        let (pid, done) = (self.pid, self.done.clone());
        std::thread::spawn(move || {
            signal_group(pid, &done, libc::SIGHUP);
            let t0 = Instant::now();
            while t0.elapsed() < HANGUP_GRACE && !done.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(50));
            }
            signal_group(pid, &done, libc::SIGKILL);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::agent::profiles::fake::FakeProfiles;

    /// A child of its own process group, reaped by a thread of its own as the agent's are.
    fn watched(children: &Children, script: &str) -> Arc<AtomicBool> {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        // SAFETY: setsid only, between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();
        let done = Arc::new(AtomicBool::new(false));
        children.add(
            child.id() as libc::pid_t,
            done.clone(),
            Arc::new(AtomicBool::new(false)),
        );
        let d = done.clone();
        std::thread::spawn(move || {
            let _ = child.wait();
            d.store(true, Ordering::SeqCst);
        });
        done
    }

    /// Before the agent re-executes itself every `claude attach` it runs is hung up (killed if
    /// it ignores that) and reaped: after the exec nothing would reap it.
    #[test]
    fn every_child_is_hung_up_and_reaped_before_a_re_exec() {
        let children = Children::default();
        let quits = watched(&children, "exec sleep 30");
        let stays = watched(&children, "trap '' HUP; sleep 30 & wait");
        let t0 = Instant::now();
        assert_eq!(children.hang_up_all(Duration::from_millis(300)), 2);
        assert!(quits.load(Ordering::SeqCst) && stays.load(Ordering::SeqCst));
        assert!(t0.elapsed() < Duration::from_secs(5));
        // Nothing left to hang up.
        assert_eq!(children.hang_up_all(Duration::from_millis(300)), 0);
    }

    /// A dial-back that fails on the way (the server unreachable, say) is answered as "the
    /// machine didn't answer": the view tries again, as it would after any lost link, instead
    /// of taking it for the machine's refusal.
    #[tokio::test]
    async fn a_failed_dial_back_is_not_a_refusal() {
        let port = crate::test_ports::reserve();
        let dialer = Dialer::new(
            &format!("https://127.0.0.1:{port}"),
            crate::fleet::tls::Trust::System,
            Path::new("/nonexistent/cert.pem"),
            "token",
        )
        .unwrap();
        let fp = FakeProfiles::new(&[".claude-a"]);
        let place = Arc::new(tokio::sync::Semaphore::new(1))
            .acquire_owned()
            .await
            .unwrap();
        let err = open("mini-1", &dialer, "abcd", Arc::new(fp.set()), place)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), crate::fleet::server::tunnel::NO_ANSWER);
    }

    #[test]
    fn attach_command_has_no_shell_and_its_profile_env() {
        let fp = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let set = fp.set();
        let p = set.get("claude-b").unwrap();
        let work = tempfile::tempdir().unwrap();
        let view = |term: &str| ViewTerm {
            term: term.into(),
            ..ViewTerm::default()
        };
        let cmd = attach_command(&p.cli, "aaaa1111", work.path(), &view("screen-256color"));
        assert_eq!(cmd.get_program(), fp.argv()[0].as_str());
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["attach", "aaaa1111"]);
        let env: std::collections::HashMap<_, _> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v?.to_str()?.to_owned())))
            .collect();
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some(fp.dir(1).to_str().unwrap())
        );
        assert_eq!(env.get("TERM").map(String::as_str), Some("screen-256color"));
        assert_eq!(cmd.get_current_dir(), Some(work.path()));
        // A folder that is gone: home instead.
        let cmd = attach_command(
            &p.cli,
            "aaaa1111",
            Path::new("/nonexistent/app"),
            &view("xterm"),
        );
        assert_eq!(cmd.get_current_dir(), crate::config::home_dir().as_deref());
    }

    /// `var` of `cmd`: `None` unset, `Some(None)` removed, `Some(Some(v))` set.
    fn env_of(cmd: &Command, var: &str) -> Option<Option<String>> {
        cmd.get_envs()
            .find(|(k, _)| *k == var)
            .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn attach_command_sets_colorterm_only_for_truecolor() {
        let fp = FakeProfiles::new(&[".claude-a"]);
        let set = fp.set();
        let p = set.get("claude-a").unwrap();
        let work = tempfile::tempdir().unwrap();
        let mut view = ViewTerm {
            term: "xterm".into(),
            truecolor: true,
            ..ViewTerm::default()
        };
        let cmd = attach_command(&p.cli, "aaaa1111", work.path(), &view);
        assert_eq!(env_of(&cmd, "COLORTERM"), Some(Some("truecolor".into())));
        // Not the view's: whatever this agent was started with doesn't reach the child either.
        view.truecolor = false;
        let cmd = attach_command(&p.cli, "aaaa1111", work.path(), &view);
        assert_eq!(env_of(&cmd, "COLORTERM"), Some(None));
    }

    #[test]
    fn attach_command_names_the_views_terminal_program_and_never_its_own() {
        let fp = FakeProfiles::new(&[".claude-a"]);
        let set = fp.set();
        let p = set.get("claude-a").unwrap();
        let work = tempfile::tempdir().unwrap();
        let mut view = ViewTerm {
            term: "xterm".into(),
            program: Some("iTerm.app".into()),
            program_version: Some("3.7.9".into()),
            ..ViewTerm::default()
        };
        let cmd = attach_command(&p.cli, "aaaa1111", work.path(), &view);
        assert_eq!(env_of(&cmd, "TERM_PROGRAM"), Some(Some("iTerm.app".into())));
        assert_eq!(
            env_of(&cmd, "TERM_PROGRAM_VERSION"),
            Some(Some("3.7.9".into()))
        );
        // A version without a name is not passed on.
        view.program = None;
        let cmd = attach_command(&p.cli, "aaaa1111", work.path(), &view);
        assert_eq!(env_of(&cmd, "TERM_PROGRAM"), Some(None));
        assert_eq!(env_of(&cmd, "TERM_PROGRAM_VERSION"), Some(None));
        // None named: whatever this agent was started with is removed, not inherited.
        let cmd = attach_command(&p.cli, "aaaa1111", work.path(), &ViewTerm::default());
        assert_eq!(env_of(&cmd, "TERM_PROGRAM"), Some(None));
        assert_eq!(env_of(&cmd, "TERM_PROGRAM_VERSION"), Some(None));
    }

    #[tokio::test]
    async fn session_lookup_refuses_bad_job_ids() {
        let fp = FakeProfiles::new(&[".claude-a"]);
        let cwd = fp.root().to_string_lossy().into_owned();
        fp.sessions(
            0,
            &[
                ("a;b", "bbbb2222-0000-0000-0000-000000000002", &cwd),
                ("aaaa1111", "aaaa1111-0000-0000-0000-000000000001", &cwd),
            ],
        );
        let set = fp.set();
        let e = set
            .session("bbbb2222-0000-0000-0000-000000000002")
            .await
            .unwrap_err();
        assert!(e.to_string().contains("job"), "{e}");
        let (info, p) = set
            .session("aaaa1111-0000-0000-0000-000000000001")
            .await
            .unwrap();
        assert_eq!(info.job_id, "aaaa1111");
        assert_eq!(p.id, "claude-a");
        let e = set.session("cccc3333").await.unwrap_err();
        assert!(e.to_string().contains("unknown session"), "{e}");
    }

    /// Whoever opens the session is to see what a subagent of it asks, which a hook hides. One that it
    /// shows anyway stays answerable from a view.
    #[tokio::test]
    async fn a_view_that_opens_a_session_gets_its_hidden_prompts() {
        let fp = FakeProfiles::new(&[".claude-a"]);
        let cwd = fp.root().to_string_lossy().into_owned();
        let sid = "a77ac411-0000-0000-0000-000000000001";
        fp.sessions(0, &[("a77ac411", sid, &cwd)]);
        let set = fp.set();
        for (session, unseen) in [(sid, true), (sid, false), ("another", true)] {
            set.prompts().hold(session, unseen);
        }
        let start = Start {
            session: sid.into(),
            cols: 80,
            rows: 24,
            view: ViewTerm {
                term: "xterm".into(),
                ..ViewTerm::default()
            },
        };
        let open = spawn(&set, &start).await;
        assert!(open.is_ok(), "{:?}", open.err());
        assert_eq!(set.prompts().list(sid).len(), 1);
        assert_eq!(set.prompts().list("another").len(), 1);
    }

    /// Claude Code doesn't start a session again whose folder is gone: a removed worktree gives way
    /// to its project, and any other folder is told of instead of trying.
    #[tokio::test]
    async fn a_session_whose_folder_is_gone_opens_in_its_project_or_says_why() {
        let fp = FakeProfiles::new(&[".claude-a"]);
        let app = fp.root().join("app");
        std::fs::create_dir_all(&app).unwrap();
        let gone = app.join(".claude/worktrees/gone").display().to_string();
        let lost = fp.root().join("lost").display().to_string();
        let sid = |job: &str| format!("{job}-0000-0000-0000-000000000001");
        let jobs = [("60e10001", &gone), ("60e10002", &lost)];
        for (job, cwd) in jobs {
            let dir = fp.dir(0).join("jobs").join(job);
            std::fs::create_dir_all(&dir).unwrap();
            let state = serde_json::json!({"sessionId": sid(job), "state": "done", "cwd": cwd});
            std::fs::write(dir.join("state.json"), state.to_string()).unwrap();
        }
        let sids = jobs.map(|(job, _)| sid(job));
        fp.sessions(
            0,
            &[("60e10001", &sids[0], &gone), ("60e10002", &sids[1], &lost)],
        );
        let set = fp.set();
        let start = |session: &str| Start {
            session: session.into(),
            cols: 80,
            rows: 24,
            view: ViewTerm {
                term: "xterm".into(),
                ..ViewTerm::default()
            },
        };
        let opened = spawn(&set, &start(&sids[0]))
            .await
            .map_err(|e| e.to_string());
        let mut opened = opened.unwrap();
        // What the fake answers doesn't matter, only that it ran to its end.
        (&mut opened.exited).await.unwrap().unwrap();
        let calls = std::fs::read_to_string(fp.root().join("calls.log")).unwrap();
        let attached = format!("|{}|attach 60e10001", app.display());
        assert!(calls.contains(&attached), "{calls}");
        let why = spawn(&set, &start(&sids[1])).await.map(drop).unwrap_err();
        assert!(why.to_string().starts_with("its folder is gone. "), "{why}");
        let calls = std::fs::read_to_string(fp.root().join("calls.log")).unwrap();
        assert!(!calls.contains("attach 60e10002"), "{calls}");
    }

    #[tokio::test]
    async fn attach_is_refused_while_the_session_is_moving() {
        let fp = FakeProfiles::new(&[".claude-a"]);
        let cwd = fp.root().to_string_lossy().into_owned();
        let sid = "a77ac400-0000-0000-0000-000000000001";
        fp.sessions(0, &[("a77ac400", sid, &cwd)]);
        let set = fp.set();
        let start = |session: &str| Start {
            session: session.into(),
            cols: 80,
            rows: 24,
            view: ViewTerm {
                term: "xterm".into(),
                ..ViewTerm::default()
            },
        };
        crate::fleet::claude::lock::set_moving(sid, "mini-1");
        let e = spawn(&set, &start(sid)).await.err().unwrap();
        assert_eq!(e.to_string(), "the session is moving");
        crate::fleet::claude::lock::clear_moving(sid);
        // Marked by its job id only (as an older record might): refused too.
        crate::fleet::claude::lock::set_moving("a77ac400", "mini-1");
        let e = spawn(&set, &start(sid)).await.err().unwrap();
        assert_eq!(e.to_string(), "the session is moving");
        crate::fleet::claude::lock::clear_moving("a77ac400");
    }

    #[tokio::test]
    async fn an_open_attach_closes_when_its_session_starts_moving() {
        use tokio_tungstenite::tungstenite::protocol::Role;
        let fp = FakeProfiles::new(&[".claude-a"]);
        // The fake `claude attach` says "attached", then stays up until it is hung up.
        std::fs::write(fp.dir(0).join("attach-wait"), "").unwrap();
        let cwd = fp.root().to_string_lossy().into_owned();
        let sid = "a77ac401-0000-0000-0000-000000000001";
        fp.sessions(0, &[("a77ac401", sid, &cwd)]);
        let set = fp.set();
        let (a, b) = tokio::io::duplex(1 << 16);
        let agent = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
        let mut view = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
        let served = tokio::spawn(async move { serve(agent, &set).await });
        let start = Control::Start {
            session: sid.into(),
            cols: 80,
            rows: 24,
            term: "xterm".into(),
            colorterm: None,
            term_program: None,
            term_program_version: None,
        };
        view.send(Message::Text(start.to_text().into()))
            .await
            .unwrap();
        // Marked moving only once the attach is up (its output arrives): marked earlier, the
        // start itself would be refused, with another message.
        tokio::time::timeout(Duration::from_secs(20), async {
            let mut out = Vec::new();
            while !out.windows(8).any(|w| w == b"attached") {
                match view.next().await {
                    Some(Ok(Message::Binary(b))) => out.extend_from_slice(&b),
                    Some(Ok(_)) => {}
                    other => panic!("the stream ended before the attach was up: {other:?}"),
                }
            }
        })
        .await
        .expect("the attach is up");
        assert!(!served.is_finished(), "the attach is open");
        crate::fleet::claude::lock::set_moving(sid, "mini-1");
        let message = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match view.next().await {
                    Some(Ok(Message::Text(t))) => {
                        if let Some(Control::Error { message }) = Control::parse(&t) {
                            break message;
                        }
                    }
                    Some(Ok(_)) => {}
                    other => panic!("the stream ended without a reason: {other:?}"),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(message, "the session is moving to mini-1");
        tokio::time::timeout(Duration::from_secs(10), served)
            .await
            .unwrap()
            .unwrap();
        crate::fleet::claude::lock::clear_moving(sid);
    }

    /// Before the agent restarts it hangs up every `claude attach`: those ends are its own
    /// doing, so the view gets no `exit` (which it would take for the session's end) and the
    /// link just closes, as any lost link does.
    #[tokio::test]
    async fn a_child_hung_up_for_a_restart_sends_no_exit() {
        use tokio_tungstenite::tungstenite::protocol::Role;
        let fp = FakeProfiles::new(&[".claude-a"]);
        std::fs::write(fp.dir(0).join("attach-wait"), "").unwrap();
        let cwd = fp.root().to_string_lossy().into_owned();
        let sid = "a77ac403-0000-0000-0000-000000000001";
        fp.sessions(0, &[("a77ac403", sid, &cwd)]);
        let set = fp.set();
        let (a, b) = tokio::io::duplex(1 << 16);
        let agent = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
        let mut view = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
        let served = tokio::spawn(async move { serve(agent, &set).await });
        let start = Control::Start {
            session: sid.into(),
            cols: 80,
            rows: 24,
            term: "xterm".into(),
            colorterm: None,
            term_program: None,
            term_program_version: None,
        };
        view.send(Message::Text(start.to_text().into()))
            .await
            .unwrap();
        // The fake says `attached <its pid>.` once it is up.
        let pid: libc::pid_t = tokio::time::timeout(Duration::from_secs(20), async {
            let mut out = Vec::new();
            loop {
                match view.next().await {
                    Some(Ok(Message::Binary(b))) => out.extend_from_slice(&b),
                    Some(Ok(_)) => {}
                    other => panic!("the stream ended before the attach was up: {other:?}"),
                }
                let text = String::from_utf8_lossy(&out);
                if let Some((pid, _)) = text
                    .split("attached ")
                    .nth(1)
                    .and_then(|t| t.split_once('.'))
                {
                    break pid.trim().parse().unwrap();
                }
            }
        })
        .await
        .expect("the attach is up");
        // Only this test's child: the others in this process are other tests'.
        let hung = tokio::task::spawn_blocking(move || {
            CHILDREN.hang_up(Duration::from_secs(2), |p| p == pid)
        })
        .await
        .unwrap();
        assert_eq!(hung, 1);
        let said = tokio::time::timeout(Duration::from_secs(10), async {
            let mut said = Vec::new();
            loop {
                match view.next().await {
                    Some(Ok(Message::Text(t))) => said.push(t.to_string()),
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break said,
                    Some(Ok(_)) => {}
                }
            }
        })
        .await
        .expect("the link closes");
        assert!(said.is_empty(), "{said:?}");
        tokio::time::timeout(Duration::from_secs(10), served)
            .await
            .unwrap()
            .unwrap();
    }

    /// What the fake `claude attach` reports of its `TERM_PROGRAM` when opened with `start`
    /// (a `start` frame as a view sends it).
    async fn attach_env_for(start: &str) -> String {
        use tokio_tungstenite::tungstenite::protocol::Role;
        let fp = FakeProfiles::new(&[".claude-a"]);
        std::fs::write(fp.dir(0).join("attach-env"), "").unwrap();
        let cwd = fp.root().to_string_lossy().into_owned();
        let sid = "a77ac402-0000-0000-0000-000000000001";
        fp.sessions(0, &[("a77ac402", sid, &cwd)]);
        let set = fp.set();
        let (a, b) = tokio::io::duplex(1 << 16);
        let agent = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
        let mut view = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
        let served = tokio::spawn(async move { serve(agent, &set).await });
        let start = start.replace("SID", sid);
        view.send(Message::Text(start.into())).await.unwrap();
        let out = tokio::time::timeout(Duration::from_secs(20), async {
            let mut out = Vec::new();
            loop {
                match view.next().await {
                    Some(Ok(Message::Binary(b))) => out.extend_from_slice(&b),
                    Some(Ok(_)) => {}
                    _ => break,
                }
                let text = String::from_utf8_lossy(&out);
                if let Some(line) = text.split("env ").nth(1).and_then(|l| l.split_once('|')) {
                    return line.0.to_owned();
                }
            }
            panic!("no env line: {:?}", String::from_utf8_lossy(&out));
        })
        .await
        .expect("the attach printed its env");
        let _ = tokio::time::timeout(Duration::from_secs(10), served).await;
        out
    }

    /// Claude Code turns on the keyboard modes that tell Shift+Enter from Enter (kitty keyboard
    /// flags, modifyOtherKeys) only in a terminal it recognises by `TERM_PROGRAM`: the view's
    /// goes on to `claude attach`, and an agent's own never does.
    #[tokio::test]
    async fn the_views_terminal_program_reaches_claude_attach() {
        let iterm = r#"{"t":"start","session":"SID","cols":80,"rows":24,"term":"xterm-256color","term_program":"iTerm.app","term_program_version":"9.9.9-test"}"#;
        assert_eq!(
            attach_env_for(iterm).await,
            "TERM_PROGRAM=iTerm.app TERM_PROGRAM_VERSION=9.9.9-test"
        );
        let unset = "TERM_PROGRAM=<unset> TERM_PROGRAM_VERSION=<unset>";
        let plain = r#"{"t":"start","session":"SID","cols":80,"rows":24,"term":"xterm-256color"}"#;
        assert_eq!(attach_env_for(plain).await, unset);
        // Only a plain name goes on, and a version only with a name.
        let odd = r#"{"t":"start","session":"SID","cols":80,"rows":24,"term":"xterm","term_program":"x;rm -rf","term_program_version":"1.0"}"#;
        assert_eq!(attach_env_for(odd).await, unset);
    }

    #[tokio::test]
    async fn session_lookup_refuses_a_session_in_two_profiles() {
        let fp = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let cwd = fp.root().to_string_lossy().into_owned();
        let row = [(
            "aaaa1111",
            "aaaa1111-0000-0000-0000-000000000001",
            cwd.as_str(),
        )];
        fp.sessions(0, &row);
        fp.sessions(1, &row);
        let set = fp.set();
        let e = set
            .session("aaaa1111-0000-0000-0000-000000000001")
            .await
            .unwrap_err();
        assert!(e.to_string().contains("more than one profile"), "{e}");
    }
}
