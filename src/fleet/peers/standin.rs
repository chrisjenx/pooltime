//! The stand-in process (`pooltime agent peer`): one per published remote session. It publishes
//! a Claude Code peer entry, forwards the lines other local sessions send to its socket up to the
//! agent (stdout), and on request writes a line into a local session's socket. It runs nothing
//! else: no network, no config, no tokens.

use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

use super::entry::{
    proc_start, remove_files, write_entry, write_files, EntryTemplate, LiveEntry, StandIn,
};
use crate::fleet::proto::PeerEntry;

/// Agent to child, one JSON object per line. `Init` is sent once per child, so its size
/// doesn't matter.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToChild {
    Init {
        machine: String,
        remote: PeerEntry,
        template: EntryTemplate,
        /// Whether the shown name ends in ` (<machine>)`; an agent that doesn't say means yes.
        #[serde(default = "yes")]
        suffix: bool,
        /// It stands for a sleeping session of this machine, under ids of its own
        /// ([`super::entry::alias_id`]).
        #[serde(default)]
        alias: bool,
    },
    Update {
        name: String,
        status: String,
        #[serde(default = "yes")]
        suffix: bool,
    },
    Deliver {
        id: u64,
        socket: PathBuf,
        line: String,
    },
    Stop {},
}

fn yes() -> bool {
    true
}

/// Child to agent, one JSON object per line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromChild {
    Ready {
        pid: u32,
        socket: PathBuf,
    },
    Inbound {
        line: String,
    },
    Delivered {
        id: u64,
        ok: bool,
        error: Option<String>,
    },
}

/// Longest inbound line (without its newline).
const MAX_LINE: usize = 1 << 20;
/// Concurrent connections on the socket.
const MAX_CONNECTIONS: usize = 16;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);
const DELIVER_TIMEOUT: Duration = Duration::from_secs(5);
/// Claude Code's own socket dir, used when a profile has no live session to copy it from.
pub const FALLBACK_SOCK_DIR: &str = "/tmp/cc-socks";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Removes the entry, key and socket however `run` ends.
struct Cleanup {
    sessions_dir: PathBuf,
    pid: u32,
    socket: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        remove_files(&self.sessions_dir, self.pid);
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Read one connection's line. `None` for a probe (nothing sent), a line over the limit, bad
/// UTF-8 or a client that stalls.
async fn read_inbound(stream: UnixStream) -> Option<String> {
    let mut reader = BufReader::new(stream.take(MAX_LINE as u64 + 2));
    let mut buf = Vec::new();
    let read = tokio::time::timeout(READ_TIMEOUT, reader.read_until(b'\n', &mut buf)).await;
    match read {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => {
            eprintln!("peer: reading a connection failed: {e}");
            return None;
        }
        Err(_) => {
            eprintln!("peer: a connection stalled; dropped");
            return None;
        }
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    if buf.len() > MAX_LINE {
        eprintln!("peer: dropped a line over {MAX_LINE} bytes");
        return None;
    }
    let line = String::from_utf8(buf).ok().or_else(|| {
        eprintln!("peer: dropped a line that is not UTF-8");
        None
    })?;
    (!line.trim().is_empty()).then_some(line)
}

/// Connect to a local session's socket, write `line` and a newline, close.
pub(crate) async fn deliver(socket: &Path, line: &str) -> anyhow::Result<()> {
    let work = async {
        let mut s = UnixStream::connect(socket).await?;
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        s.write_all(&bytes).await?;
        s.shutdown().await?;
        anyhow::Ok(())
    };
    tokio::time::timeout(DELIVER_TIMEOUT, work)
        .await
        .map_err(|_| anyhow::anyhow!("timed out"))?
}

async fn send_line<W: AsyncWrite + Unpin>(out: &mut W, msg: &FromChild) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    out.write_all(&bytes).await?;
    out.flush().await
}

/// The loop; generic over I/O so tests drive it in-process.
///
/// Output goes through its own task, so an agent that stops reading stdout can't keep this loop
/// from seeing SIGTERM, `stop` or EOF. (A stdin or stdout read/write already blocked in a
/// runtime thread can't be cancelled: the process entry point exits explicitly after `run`.)
pub async fn run<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin + Send + 'static>(
    sessions_dir: &Path,
    sock_dir: &Path,
    input: R,
    output: W,
) -> anyhow::Result<()> {
    run_as(std::process::id(), sessions_dir, sock_dir, input, output).await
}

/// [`run`] publishing as process `pid` (its entry, key and socket name). Only tests pass
/// another live process's pid, to run several stand-ins of one sessions dir in-process.
pub(crate) async fn run_as<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin + Send + 'static>(
    pid: u32,
    sessions_dir: &Path,
    sock_dir: &Path,
    mut input: R,
    output: W,
) -> anyhow::Result<()> {
    // The first non-blank line is `init`. EOF before it: nothing was published.
    let mut line = Vec::new();
    let (machine, remote, template, suffix, alias) = loop {
        line.clear();
        if input.read_until(b'\n', &mut line).await? == 0 {
            return Ok(());
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<ToChild>(&line).context("the first line must be init")? {
            ToChild::Init {
                machine,
                remote,
                template,
                suffix,
                alias,
            } => break (machine, remote, template, suffix, alias),
            ToChild::Stop {} => return Ok(()),
            _ => bail!("the first line must be init"),
        }
    };

    // Before anything is published, so a SIGTERM from here on is always a clean stop.
    let mut term = signal(SignalKind::terminate()).context("watch for SIGTERM")?;
    let proc_start = proc_start(pid)?;
    let socket = sock_dir.join(format!("{pid}.sock"));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).context("bind the peer socket")?;
    let _cleanup = Cleanup {
        sessions_dir: sessions_dir.to_path_buf(),
        pid,
        socket: socket.clone(),
    };
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
        .context("restrict the peer socket")?;

    let mut stand = StandIn {
        pid,
        proc_start,
        socket: socket.clone(),
        machine,
        remote,
        template,
        suffix,
        alias,
    };
    let now = now_ms();
    let (mut name_since, mut status_since) = (now, now);
    write_files(
        sessions_dir,
        &stand,
        &stand.entry_json(now, name_since, status_since),
    )?;
    let (tx, mut rx) = mpsc::channel::<FromChild>(64);
    let mut writer = tokio::spawn(async move {
        let mut output = output;
        while let Some(msg) = rx.recv().await {
            if send_line(&mut output, &msg).await.is_err() {
                break;
            }
        }
    });
    let _ = tx.send(FromChild::Ready { pid, socket }).await;

    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    // A connection slot is held before accepting, so excess connections wait in the backlog.
    let mut slot: Option<OwnedSemaphorePermit> = None;
    line.clear();
    loop {
        tokio::select! {
            read = input.read_until(b'\n', &mut line) => {
                // `line` keeps a partial line across wakeups; 0 new bytes is EOF.
                if read? == 0 {
                    break;
                }
                if line.last() != Some(&b'\n') {
                    continue;
                }
                let parsed = serde_json::from_slice::<ToChild>(&line);
                line.clear();
                match parsed {
                    Ok(ToChild::Stop {}) => break,
                    Ok(ToChild::Update { name, status, suffix }) => {
                        let now = now_ms();
                        let was = stand.display_name();
                        stand.remote.name = name;
                        stand.suffix = suffix;
                        if stand.display_name() != was {
                            name_since = now;
                        }
                        if stand.remote.status != status {
                            stand.remote.status = status;
                            status_since = now;
                        }
                        if let Err(e) = write_entry(
                            sessions_dir,
                            pid,
                            &stand.entry_json(now, name_since, status_since),
                        ) {
                            eprintln!("peer: could not update the entry: {e:#}");
                        }
                    }
                    Ok(ToChild::Deliver { id, socket, line }) => {
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            let r = deliver(&socket, &line).await;
                            let _ = tx
                                .send(FromChild::Delivered {
                                    id,
                                    ok: r.is_ok(),
                                    error: r.err().map(|e| format!("{e:#}")),
                                })
                                .await;
                        });
                    }
                    Ok(ToChild::Init { .. }) => eprintln!("peer: ignoring a second init"),
                    Err(e) => eprintln!("peer: ignoring an unreadable command: {e}"),
                }
            }
            got = slots.clone().acquire_owned(), if slot.is_none() => {
                slot = got.ok();
            }
            accepted = listener.accept(), if slot.is_some() => {
                let stream = match accepted {
                    Ok((stream, _)) => stream,
                    Err(e) => {
                        eprintln!("peer: accept failed: {e}");
                        tokio::time::sleep(ACCEPT_BACKOFF).await;
                        continue;
                    }
                };
                let held = slot.take();
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Some(line) = read_inbound(stream).await {
                        let _ = tx.send(FromChild::Inbound { line }).await;
                    }
                    drop(held);
                });
            }
            // The agent stopped reading or went away.
            _ = &mut writer => break,
            _ = term.recv() => break,
        }
    }
    writer.abort();
    Ok(())
}

/// The real local entries' socket dir, else /tmp/cc-socks (create 0700; refuse if not owned by
/// us or mode & 0o022 != 0).
pub fn sock_dir(live: &[LiveEntry]) -> anyhow::Result<PathBuf> {
    sock_dir_or(live, Path::new(FALLBACK_SOCK_DIR))
}

/// [`sock_dir`] with another fallback (tests, which must never touch /tmp/cc-socks).
pub fn sock_dir_or(live: &[LiveEntry], fallback: &Path) -> anyhow::Result<PathBuf> {
    match live.iter().find_map(|l| l.socket.parent()) {
        Some(dir) => ensure_dir(dir),
        None => ensure_dir(fallback),
    }
}

/// `dir` as a safe socket directory: created 0700 when missing; otherwise a real directory
/// (not a symlink) that is ours and not group/world writable.
fn ensure_dir(dir: &Path) -> anyhow::Result<PathBuf> {
    if std::fs::symlink_metadata(dir).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        // Someone else may create it first (two stand-ins starting together): then check it.
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("create {}", dir.display())),
        }
    }
    let meta =
        std::fs::symlink_metadata(dir).with_context(|| format!("inspect {}", dir.display()))?;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if !meta.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    if meta.uid() != me {
        bail!("{} is not owned by this user", dir.display());
    }
    if meta.mode() & 0o022 != 0 {
        bail!("{} is writable by others", dir.display());
    }
    Ok(dir.to_path_buf())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{
        duplex, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream,
    };
    use tokio::net::{UnixListener, UnixStream};
    use tokio::task::JoinHandle;

    /// `/tmp/ptp-<8 hex>` (the 104-byte socket path limit rules out the usual temp dirs).
    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Tmp {
            let p = PathBuf::from(format!("/tmp/ptp-{}", crate::util::random_hex(4)));
            std::fs::create_dir(&p).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
            Tmp(p)
        }
        fn sub(&self, name: &str) -> PathBuf {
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

    struct Harness {
        tmp: Tmp,
        sessions: PathBuf,
        socks: PathBuf,
        to_child: DuplexStream,
        from_child: BufReader<DuplexStream>,
        task: JoinHandle<anyhow::Result<()>>,
        ready_socket: PathBuf,
    }

    fn remote() -> PeerEntry {
        PeerEntry {
            profile: "default".into(),
            session_id: "0a1b2c3d-1111-2222-3333-444455556666".into(),
            job_id: "job12345".into(),
            name: "fix ci".into(),
            status: "idle".into(),
            kind: "interactive".into(),
            cwd: "/Users/me/proj".into(),
            started_at: Some(1_700_000_000_000),
        }
    }

    async fn send(w: &mut DuplexStream, m: &ToChild) {
        let mut line = serde_json::to_vec(m).unwrap();
        line.push(b'\n');
        w.write_all(&line).await.unwrap();
    }

    async fn recv(r: &mut BufReader<DuplexStream>) -> FromChild {
        let mut line = String::new();
        let n = tokio::time::timeout(std::time::Duration::from_secs(10), r.read_line(&mut line))
            .await
            .expect("timed out waiting for the child")
            .unwrap();
        assert!(n > 0, "child closed its output");
        serde_json::from_str(&line).unwrap()
    }

    async fn start() -> Harness {
        let tmp = Tmp::new();
        let sessions = tmp.sub("sessions");
        let socks = tmp.sub("socks");
        let (to_child, child_in) = duplex(4 << 20);
        let (child_out, from_child) = duplex(4 << 20);
        let (s, k) = (sessions.clone(), socks.clone());
        let task =
            tokio::spawn(async move { run(&s, &k, BufReader::new(child_in), child_out).await });
        let mut h = Harness {
            tmp,
            sessions,
            socks,
            to_child,
            from_child: BufReader::new(from_child),
            task,
            ready_socket: PathBuf::new(),
        };
        send(
            &mut h.to_child,
            &ToChild::Init {
                machine: "mini-1".into(),
                remote: remote(),
                template: EntryTemplate::default(),
                suffix: true,
                alias: false,
            },
        )
        .await;
        let FromChild::Ready { pid, socket } = recv(&mut h.from_child).await else {
            panic!("expected ready");
        };
        assert_eq!(pid, std::process::id());
        h.ready_socket = socket;
        h
    }

    impl Harness {
        fn entry(&self) -> Value {
            let p = self.sessions.join(format!("{}.json", std::process::id()));
            serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
        }
        async fn stop(mut self) {
            send(&mut self.to_child, &ToChild::Stop {}).await;
            self.task.await.unwrap().unwrap();
            drop(self.tmp);
        }
    }

    #[test]
    fn wire_format_matches_the_pipe_protocol() {
        let stop = serde_json::to_string(&ToChild::Stop {}).unwrap();
        assert_eq!(stop, r#"{"stop":{}}"#);
        let u: ToChild =
            serde_json::from_str(r#"{"update":{"name":"a","status":"busy"}}"#).unwrap();
        assert_eq!(
            u,
            ToChild::Update {
                name: "a".into(),
                status: "busy".into(),
                suffix: true,
            },
            "an agent that doesn't say keeps the machine in the name"
        );
        let d = serde_json::to_string(&FromChild::Delivered {
            id: 3,
            ok: false,
            error: Some("x".into()),
        })
        .unwrap();
        assert_eq!(d, r#"{"delivered":{"id":3,"ok":false,"error":"x"}}"#);
        let i = serde_json::to_string(&FromChild::Inbound { line: "l".into() }).unwrap();
        assert_eq!(i, r#"{"inbound":{"line":"l"}}"#);
    }

    #[tokio::test]
    async fn child_publishes_entry_and_reports_ready() {
        let h = start().await;
        let pid = std::process::id();
        assert_eq!(h.ready_socket, h.socks.join(format!("{pid}.sock")));
        let mode = std::fs::metadata(&h.ready_socket)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let e = h.entry();
        assert_eq!(e["pid"], pid);
        assert_eq!(e["name"], "fix ci (mini-1)");
        assert_eq!(e["status"], "idle");
        assert_eq!(e["sessionId"], remote().session_id);
        assert_eq!(
            e["messagingSocketPath"],
            h.ready_socket.to_string_lossy().as_ref()
        );
        assert_eq!(e["pooltimePeer"]["machine"], "mini-1");
        let procstart = super::super::entry::proc_start(pid).unwrap();
        assert_eq!(e["procStart"], procstart.as_str());
        let key = h
            .sessions
            .join(super::super::entry::key_file_name(pid, &procstart));
        assert!(key.exists());
        // The socket accepts connections.
        UnixStream::connect(&h.ready_socket).await.unwrap();
        h.stop().await;
    }

    #[tokio::test]
    async fn inbound_lines_are_forwarded_and_probes_ignored() {
        let mut h = start().await;
        // A probe: connect and close without a byte.
        drop(UnixStream::connect(&h.ready_socket).await.unwrap());
        // A bare newline is empty too.
        let mut c = UnixStream::connect(&h.ready_socket).await.unwrap();
        c.write_all(b"\n").await.unwrap();
        drop(c);
        let mut c = UnixStream::connect(&h.ready_socket).await.unwrap();
        c.write_all(b"{\"type\":\"user\",\"x\":1}\n").await.unwrap();
        drop(c);
        // The first thing the agent hears is the real line.
        assert_eq!(
            recv(&mut h.from_child).await,
            FromChild::Inbound {
                line: "{\"type\":\"user\",\"x\":1}".into()
            }
        );
        // And nothing else came before the next real one.
        let mut c = UnixStream::connect(&h.ready_socket).await.unwrap();
        c.write_all(b"end\n").await.unwrap();
        drop(c);
        assert_eq!(
            recv(&mut h.from_child).await,
            FromChild::Inbound { line: "end".into() }
        );
        h.stop().await;
    }

    #[tokio::test]
    async fn oversized_line_is_dropped() {
        let mut h = start().await;
        let mut c = UnixStream::connect(&h.ready_socket).await.unwrap();
        let mut big = vec![b'a'; (1 << 20) + 1];
        big.push(b'\n');
        // The child may close on us before the end: ignore write errors.
        let _ = c.write_all(&big).await;
        let _ = c.shutdown().await;
        let mut rest = Vec::new();
        let _ = c.read_to_end(&mut rest).await;
        // A line of exactly 1 MiB still goes through, and is the first thing forwarded.
        let mut ok = UnixStream::connect(&h.ready_socket).await.unwrap();
        let mut line = vec![b'b'; 1 << 20];
        line.push(b'\n');
        ok.write_all(&line).await.unwrap();
        drop(ok);
        let FromChild::Inbound { line } = recv(&mut h.from_child).await else {
            panic!("expected inbound");
        };
        assert_eq!(line.len(), 1 << 20);
        assert!(line.bytes().all(|b| b == b'b'));
        // The oversized line left nothing behind.
        let mut c = UnixStream::connect(&h.ready_socket).await.unwrap();
        c.write_all(b"end\n").await.unwrap();
        drop(c);
        assert_eq!(
            recv(&mut h.from_child).await,
            FromChild::Inbound { line: "end".into() }
        );
        h.stop().await;
    }

    #[tokio::test]
    async fn deliver_writes_one_line_to_the_target_socket() {
        let mut h = start().await;
        let target = h.socks.join("target.sock");
        let listener = UnixListener::bind(&target).unwrap();
        send(
            &mut h.to_child,
            &ToChild::Deliver {
                id: 7,
                socket: target.clone(),
                line: "{\"type\":\"user\"}".into(),
            },
        )
        .await;
        let (mut conn, _) = listener.accept().await.unwrap();
        let mut got = String::new();
        conn.read_to_string(&mut got).await.unwrap();
        assert_eq!(got, "{\"type\":\"user\"}\n");
        assert_eq!(
            recv(&mut h.from_child).await,
            FromChild::Delivered {
                id: 7,
                ok: true,
                error: None
            }
        );
        // A target that isn't there reports the failure.
        send(
            &mut h.to_child,
            &ToChild::Deliver {
                id: 8,
                socket: h.socks.join("gone.sock"),
                line: "x".into(),
            },
        )
        .await;
        let FromChild::Delivered { id, ok, error } = recv(&mut h.from_child).await else {
            panic!("expected delivered");
        };
        assert_eq!((id, ok), (8, false));
        assert!(error.is_some());
        h.stop().await;
    }

    #[tokio::test]
    async fn update_rewrites_name_and_status_and_bumps_since_fields() {
        let mut h = start().await;
        let key_path = std::fs::read_dir(&h.sessions)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "key"))
            .unwrap();
        let key_before = std::fs::read(&key_path).unwrap();
        let before = h.entry();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        // Status only: nameSince stays.
        send(
            &mut h.to_child,
            &ToChild::Update {
                name: "fix ci".into(),
                status: "busy".into(),
                suffix: true,
            },
        )
        .await;
        let mut after = before.clone();
        for _ in 0..200 {
            after = h.entry();
            if after["status"] == "busy" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(after["status"], "busy");
        assert_eq!(after["nameSince"], before["nameSince"]);
        assert!(after["statusUpdatedAt"].as_u64() > before["statusUpdatedAt"].as_u64());
        assert!(after["updatedAt"].as_u64() > before["updatedAt"].as_u64());

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        // Name only: statusUpdatedAt stays.
        send(
            &mut h.to_child,
            &ToChild::Update {
                name: "ship it".into(),
                status: "busy".into(),
                suffix: true,
            },
        )
        .await;
        let mut renamed = after.clone();
        for _ in 0..200 {
            renamed = h.entry();
            if renamed["name"] == "ship it (mini-1)" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(renamed["name"], "ship it (mini-1)");
        assert!(renamed["nameSince"].as_u64() > after["nameSince"].as_u64());
        assert_eq!(renamed["statusUpdatedAt"], after["statusUpdatedAt"]);
        // Everything else is unchanged, and the key (its token) was not rotated.
        assert_eq!(renamed["sessionId"], before["sessionId"]);
        assert_eq!(renamed["procStart"], before["procStart"]);
        assert_eq!(std::fs::read(&key_path).unwrap(), key_before);
        h.stop().await;
    }

    #[tokio::test]
    async fn eof_removes_files_and_socket() {
        let h = start().await;
        let Harness {
            tmp,
            sessions,
            socks,
            to_child,
            from_child: _from_child,
            task,
            ready_socket,
        } = h;
        assert!(ready_socket.exists());
        drop(to_child);
        task.await.unwrap().unwrap();
        assert!(!ready_socket.exists());
        assert_eq!(std::fs::read_dir(&sessions).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(&socks).unwrap().count(), 0);
        drop(tmp);
    }

    #[tokio::test]
    async fn stop_removes_files_and_socket() {
        let h = start().await;
        let (sessions, socks) = (h.sessions.clone(), h.socks.clone());
        h.stop().await;
        assert_eq!(
            std::fs::read_dir(&sessions).map(|d| d.count()).unwrap_or(0),
            0
        );
        assert_eq!(std::fs::read_dir(&socks).map(|d| d.count()).unwrap_or(0), 0);
    }

    fn live_in(socket: PathBuf) -> LiveEntry {
        LiveEntry {
            pid: 1,
            session_id: "s".into(),
            job_id: String::new(),
            name: String::new(),
            status: String::new(),
            kind: String::new(),
            cwd: String::new(),
            started_at: None,
            socket,
            peer_protocol: None,
            version: None,
            entrypoint: None,
            pid_domain: None,
        }
    }

    #[test]
    fn sock_dir_prefers_live_entries_dir_and_refuses_world_writable() {
        let tmp = Tmp::new();
        let d = tmp.sub("cc-socks");
        let live = [live_in(d.join("a.sock"))];
        assert_eq!(sock_dir(&live).unwrap(), d);

        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(sock_dir(&live).is_err());
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(sock_dir(&live).is_err());
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(sock_dir(&live).unwrap(), d);
    }

    #[test]
    fn ensure_dir_creates_0700_and_refuses_unsafe_dirs() {
        let tmp = Tmp::new();
        let d = tmp.0.join("cc-socks");
        assert_eq!(ensure_dir(&d).unwrap(), d);
        assert_eq!(
            std::fs::metadata(&d).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // Already there: fine again.
        ensure_dir(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o722)).unwrap();
        assert!(ensure_dir(&d).is_err());
        // A symlink (even to a safe dir) is refused.
        let safe = tmp.sub("real");
        let link = tmp.0.join("link");
        std::os::unix::fs::symlink(&safe, &link).unwrap();
        assert!(ensure_dir(&link).is_err());
        // A file is not a dir.
        let f = tmp.0.join("file");
        std::fs::write(&f, "").unwrap();
        assert!(ensure_dir(&f).is_err());
    }
}
