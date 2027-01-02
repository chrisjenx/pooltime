//! `pooltime serve --supervise`: worker generations on one listening socket. A restart (`SIGHUP`)
//! must let the new generation take new connections while the old one finishes its streams,
//! with no refused connection and no 503 in between; a crashed worker is replaced while
//! clients wait in the backlog. Real child processes, a loopback fake upstream, temp homes.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::support::procs::{self, free_port};
use crate::support::{self, FakeAnthropic, Reply, MESSAGES};

const BUDGET: Duration = Duration::from_secs(20);

fn ev(name: &str, data: Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

fn stream_frames(text: &str, pause: Duration) -> Vec<(Duration, String)> {
    vec![
        (
            Duration::ZERO,
            ev(
                "message_start",
                json!({"type": "message_start", "message": {
                    "id": "msg_s", "type": "message", "role": "assistant", "content": [],
                    "usage": {"input_tokens": 3, "output_tokens": 1}}}),
            ),
        ),
        (
            pause,
            ev(
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": text}}),
            ),
        ),
        (
            Duration::ZERO,
            ev(
                "message_delta",
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                       "usage": {"output_tokens": 2}}),
            ),
        ),
        (
            Duration::ZERO,
            ev("message_stop", json!({"type": "message_stop"})),
        ),
    ]
}

/// A temp home whose config points the pool at `upstream`, with one signed-in account.
struct Home {
    dir: tempfile::TempDir,
    port: u16,
}

impl Home {
    fn new(upstream: &str) -> Home {
        let h = Home {
            dir: tempfile::tempdir().unwrap(),
            port: free_port(),
        };
        let paths = pooltime::config::Paths::under(&h.pt());
        paths.ensure().unwrap();
        std::fs::write(
            &paths.config,
            format!(
                "port = {port}\n\n[anthropic]\napi_base = \"{upstream}\"\n\
                 token_url = \"{upstream}/v1/oauth/token\"\nusage_refresh = false\n",
                port = h.port
            ),
        )
        .unwrap();
        let reg = pooltime::accounts::Registry::load(&paths).unwrap();
        let meta = pooltime::accounts::AccountMeta::new(
            "work".parse().unwrap(),
            pooltime::providers::ProviderId::Anthropic,
        );
        reg.upsert(meta.clone()).unwrap();
        reg.write_creds(&meta.id, &support::creds("sup-access-SECRET", 3600))
            .unwrap();
        h
    }

    fn pt(&self) -> PathBuf {
        self.dir.path().join("pt")
    }

    fn addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.port))
    }

    fn supervise(&self) -> Supervised {
        let log = std::fs::File::create(self.dir.path().join("daemon.err")).unwrap();
        let child = procs::spawn(
            Command::new(env!("CARGO_BIN_EXE_pooltime"))
                .args(["serve", "--supervise", "--old-pool-stopped"])
                .env_clear()
                .envs(crate::support::procs::light())
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("TMPDIR", std::env::temp_dir())
                .env("HOME", self.dir.path())
                .env("POOLTIME_HOME", self.pt())
                .env("POOLTIME_ALERTS_NOTIFY", "false")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(log),
        );
        let s = Supervised {
            child,
            state: self.pt().join("run/supervisor.json"),
        };
        let start = Instant::now();
        loop {
            if let Some((200, _)) = request(self.addr(), "GET", "/health", None) {
                return s;
            }
            assert!(
                start.elapsed() < BUDGET,
                "supervisor did not come up: {}",
                self.stderr()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn state(&self) -> Option<Value> {
        let raw = std::fs::read(self.pt().join("run/supervisor.json")).ok()?;
        serde_json::from_slice(&raw).ok()
    }

    fn stderr(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("daemon.err")).unwrap_or_default()
    }

    fn health_pid(&self) -> u64 {
        let (status, body) = request(self.addr(), "GET", "/health", None).expect("health");
        assert_eq!(status, 200, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["pid"]
            .as_u64()
            .unwrap()
    }
}

/// The supervisor child. On drop it is killed, and so are the workers its state file names (they
/// share the test's process group, so the group cannot be signalled; orphaned workers would
/// drain and exit on their own, but a test should not leave them behind).
struct Supervised {
    child: Child,
    state: PathBuf,
}

impl Supervised {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn wait_exit(&mut self) -> std::process::ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st;
            }
            assert!(start.elapsed() < BUDGET, "supervisor did not exit");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Supervised {
    fn drop(&mut self) {
        let workers: Vec<u64> = std::fs::read(&self.state)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .map(|st| {
                let mut pids: Vec<u64> = st["draining"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_u64)
                    .collect();
                pids.extend(st["worker_pid"].as_u64());
                pids
            })
            .unwrap_or_default();
        if self.child.try_wait().ok().flatten().is_none() {
            kill("-KILL", self.child.id());
            let _ = self.child.wait();
        }
        for pid in workers {
            if alive(pid) {
                kill("-KILL", pid);
            }
        }
    }
}

fn kill(sig: &str, pid: impl std::fmt::Display) {
    let _ = procs::spawn(
        Command::new("kill")
            .args([sig, &pid.to_string()])
            .stderr(Stdio::null()),
    )
    .wait();
}

fn alive(pid: u64) -> bool {
    // SAFETY: signal 0 only checks for existence.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// How one exchange went (the texts show in failure messages).
#[allow(dead_code)]
#[derive(Debug)]
enum Answer {
    /// Status and raw body.
    Http(u16, String),
    /// The connection was not accepted at all.
    Refused(String),
    /// Accepted, then reset, cut or timed out.
    Broken(String),
}

/// One HTTP/1.1 exchange on a fresh connection (`Connection: close`).
fn exchange(addr: SocketAddr, method: &str, path: &str, body: Option<&Value>) -> Answer {
    let mut s = match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
        Ok(s) => s,
        Err(e) => return Answer::Refused(e.to_string()),
    };
    let body = body.map(Value::to_string).unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\
         content-type: application/json\r\nanthropic-version: 2023-06-01\r\n\
         content-length: {len}\r\n\r\n{body}",
        port = addr.port(),
        len = body.len()
    );
    let mut raw = Vec::new();
    let io = s
        .set_read_timeout(Some(Duration::from_secs(15)))
        .and_then(|()| s.write_all(req.as_bytes()))
        .and_then(|()| s.read_to_end(&mut raw));
    if let Err(e) = io {
        return Answer::Broken(e.to_string());
    }
    let raw = String::from_utf8_lossy(&raw).into_owned();
    // A chunked body without its terminating chunk was cut mid-stream (e.g. its worker was
    // killed after the headers went out): that is a broken exchange, not an answer.
    if let Some((head, body)) = raw.split_once("\r\n\r\n") {
        let chunked = head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked");
        if chunked && !body.ends_with("0\r\n\r\n") {
            return Answer::Broken(format!("truncated chunked body: {raw:?}"));
        }
    }
    let parsed = raw
        .split_whitespace()
        .nth(1)
        .and_then(|st| st.parse().ok())
        .zip(raw.split_once("\r\n\r\n").map(|(_, b)| b.to_string()));
    match parsed {
        Some((status, body)) => Answer::Http(status, body),
        None => Answer::Broken(format!("unparsable answer: {raw:?}")),
    }
}

/// [`exchange`], status and body only.
fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Option<(u16, String)> {
    match exchange(addr, method, path, body) {
        Answer::Http(status, body) => Some((status, body)),
        _ => None,
    }
}

fn stream_body() -> Value {
    json!({"model": "claude-sonnet-5", "max_tokens": 8, "stream": true,
           "messages": [{"role": "user", "content": "hi"}]})
}

/// What the hammer saw.
#[derive(Default)]
struct Seen {
    /// `/health` answers: when the request started, and the pid that answered.
    answers: Vec<(Instant, u64)>,
    /// Every exchange that was not a complete 200.
    failures: Vec<Answer>,
}

/// Fresh connections to `/health` (and every tenth an inference request) until stopped.
struct Hammer {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Seen>>,
    join: std::thread::JoinHandle<()>,
}

impl Hammer {
    fn start(addr: SocketAddr) -> Hammer {
        let stop = Arc::new(AtomicBool::new(false));
        let seen: Arc<Mutex<Seen>> = Arc::default();
        let join = std::thread::spawn({
            let (stop, seen) = (stop.clone(), seen.clone());
            move || {
                let mut n = 0u32;
                while !stop.load(Ordering::SeqCst) {
                    n += 1;
                    let at = Instant::now();
                    if n.is_multiple_of(10) {
                        match exchange(addr, "POST", MESSAGES, Some(&stream_body())) {
                            Answer::Http(200, b) if b.contains("message_stop") => {}
                            other => seen.lock().unwrap().failures.push(other),
                        }
                        continue;
                    }
                    match exchange(addr, "GET", "/health", None) {
                        Answer::Http(200, b) => {
                            let pid = serde_json::from_str::<Value>(&b).unwrap()["pid"]
                                .as_u64()
                                .unwrap();
                            seen.lock().unwrap().answers.push((at, pid));
                        }
                        other => seen.lock().unwrap().failures.push(other),
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });
        Hammer { stop, seen, join }
    }

    fn finish(self) -> Seen {
        self.stop.store(true, Ordering::SeqCst);
        self.join.join().unwrap();
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < BUDGET, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_gone(pid: u64) {
    wait_for("the old generation to exit", || !alive(pid));
}

fn assert_intact(answer: Option<(u16, String)>, text: &str) {
    let (status, body) = answer.expect("the stream was cut");
    assert_eq!(status, 200, "{body}");
    for part in ["message_start", text, "message_delta", "message_stop"] {
        assert!(
            body.contains(part),
            "{part} missing from the stream: {body}"
        );
    }
}

/// A slow first stream (`pause` between its first and second event), quick ones after.
async fn upstream(pause: Duration) -> FakeAnthropic {
    let fake = FakeAnthropic::start().await;
    fake.route(MESSAGES, move |_, i| {
        if i == 0 {
            Reply::sse(stream_frames("from-generation-one", pause))
        } else {
            Reply::sse(stream_frames("quick", Duration::ZERO))
        }
    });
    fake
}

/// Start the slow stream and wait until the upstream has it.
fn slow_stream(h: &Home, fake: &FakeAnthropic) -> std::thread::JoinHandle<Option<(u16, String)>> {
    let addr = h.addr();
    let slow = std::thread::spawn(move || request(addr, "POST", MESSAGES, Some(&stream_body())));
    wait_for("the upstream to see the stream", || {
        !fake.requests_to(MESSAGES).is_empty()
    });
    slow
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_hands_over_mid_stream_without_refusing_anyone() {
    let fake = upstream(Duration::from_secs(5)).await;
    let h = Home::new(&fake.url());
    tokio::task::block_in_place(|| {
        let mut sup = h.supervise();
        let gen1 = h.health_pid();
        wait_for("generation 1 to become active", || {
            h.state().is_some_and(|s| s["generation"] == 1)
        });

        // A long stream on generation 1.
        let slow = slow_stream(&h, &fake);
        let hammer = Hammer::start(h.addr());
        std::thread::sleep(Duration::from_millis(200));
        kill("-HUP", sup.pid());

        // From the moment the supervisor records the handoff, generation 1 accepts nothing new.
        wait_for("the handoff", || {
            h.state().is_some_and(|s| s["draining"] == json!([gen1]))
        });
        let handed_off = Instant::now();
        wait_for("the supervisor to record the restart", || {
            h.state().is_some_and(|s| s["restarts"] == 1)
        });
        let st = h.state().unwrap();
        assert_eq!(st["generation"], 2, "{st}");
        assert_eq!(st["last_restart"]["ok"], true, "{st}");
        assert_eq!(st["restarting"], false, "{st}");
        let gen2 = st["worker_pid"].as_u64().unwrap();
        assert_ne!(gen2, gen1);
        assert!(alive(gen1), "generation 1 is still finishing its stream");

        // The stream that started on generation 1 completes intact.
        assert_intact(slow.join().unwrap(), "from-generation-one");
        wait_gone(gen1);

        let seen = hammer.finish();
        assert!(
            seen.failures.is_empty(),
            "requests failed during the handoff: {:?}\n{}",
            seen.failures,
            h.stderr()
        );
        // gen1 answered before the handoff (and possibly once more in the overlap, for a
        // connection it had already accepted), gen2 from then on.
        assert!(seen.answers.iter().all(|(_, p)| *p == gen1 || *p == gen2));
        assert_eq!(seen.answers.first().map(|a| a.1), Some(gen1));
        assert_eq!(seen.answers.last().map(|a| a.1), Some(gen2));
        let late: Vec<_> = seen
            .answers
            .iter()
            .filter(|(at, p)| *p == gen1 && *at > handed_off)
            .collect();
        assert!(
            late.is_empty(),
            "gen1 took new connections after the handoff"
        );

        // New work after the handoff runs on generation 2.
        let (status, body) = request(h.addr(), "POST", MESSAGES, Some(&stream_body())).unwrap();
        assert_eq!(status, 200);
        assert!(body.contains("quick"), "{body}");
        assert_eq!(h.health_pid(), gen2);

        // Stop: the supervisor tells the worker, exits 0 and removes its state file.
        kill("-TERM", sup.pid());
        let code = sup.wait_exit();
        assert_eq!(code.code(), Some(0), "{}", h.stderr());
        assert!(h.state().is_none(), "run/supervisor.json removed at exit");
        wait_gone(gen2);
        assert!(
            matches!(
                exchange(h.addr(), "GET", "/health", None),
                Answer::Refused(_)
            ),
            "port released"
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_to_the_whole_group_drains_instead_of_forcing() {
    // `pkill pooltime`, or a service manager signalling the process group: the worker gets the
    // SIGTERM directly *and* the supervisor's stop. Counted twice, it would force exit and cut
    // the stream.
    let fake = upstream(Duration::from_secs(3)).await;
    let h = Home::new(&fake.url());
    tokio::task::block_in_place(|| {
        let mut sup = h.supervise();
        let gen1 = h.health_pid();
        let slow = slow_stream(&h, &fake);
        kill("-TERM", gen1);
        kill("-TERM", sup.pid());
        assert_intact(slow.join().unwrap(), "from-generation-one");
        assert_eq!(sup.wait_exit().code(), Some(0), "{}", h.stderr());
        wait_gone(gen1);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_orphaned_worker_drains_and_its_second_sigterm_forces() {
    // The supervisor is killed outright: its worker hands off (stops accepting) and drains on
    // its own. SIGTERMs count from then on, including during the 2 s handoff grace: the first
    // changes nothing, the second forces exit.
    let fake = upstream(Duration::from_secs(30)).await;
    let h = Home::new(&fake.url());
    tokio::task::block_in_place(|| {
        let mut sup = h.supervise();
        let gen1 = h.health_pid();
        let slow = slow_stream(&h, &fake);
        kill("-KILL", sup.pid());
        sup.wait_exit();
        std::thread::sleep(Duration::from_millis(500));
        kill("-TERM", gen1);
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            alive(gen1),
            "one SIGTERM does not force: the stream is still running"
        );
        kill("-TERM", gen1);
        let start = Instant::now();
        while alive(gen1) {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "the second SIGTERM did not force exit\n{}",
                h.stderr()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        // Forced: the 30 s stream was cut, not finished.
        let cut = slow.join().unwrap();
        assert!(
            cut.as_ref()
                .is_none_or(|(_, b)| !b.contains("message_stop")),
            "{cut:?}"
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_restart_keeps_the_old_generation_serving() {
    let fake = upstream(Duration::ZERO).await;
    let h = Home::new(&fake.url());
    tokio::task::block_in_place(|| {
        let sup = h.supervise();
        let gen1 = h.health_pid();
        wait_for("generation 1 to become active", || {
            h.state().is_some_and(|s| s["generation"] == 1)
        });
        // The next generation cannot open the database (generation 1 keeps its open file). The
        // header check in `Store::open` makes this deterministic: SQLite alone would open the junk
        // through generation 1's live `-wal` whenever that holds page 1.
        let junk = h.pt().join("junk.db");
        std::fs::write(&junk, vec![0x5a; 8192]).unwrap();
        std::fs::rename(&junk, h.pt().join("pooltime.db")).unwrap();
        let hammer = Hammer::start(h.addr());
        kill("-HUP", sup.pid());
        wait_for("the failed restart to be recorded", || {
            h.state().is_some_and(|s| s["restarts"] == 1)
        });
        let st = h.state().unwrap();
        assert_eq!(st["last_restart"]["ok"], false, "{st}");
        let why = st["last_restart"]["error"].as_str().unwrap();
        assert!(why.contains("exited before it was ready"), "{why}");
        assert_eq!(st["generation"], 1, "{st}");
        assert_eq!(st["worker_pid"].as_u64(), Some(gen1), "{st}");
        assert!(st["draining"].as_array().unwrap().is_empty(), "{st}");
        std::thread::sleep(Duration::from_millis(200));
        let seen = hammer.finish();
        assert!(seen.failures.is_empty(), "{:?}", seen.failures);
        assert!(seen.answers.iter().all(|(_, p)| *p == gen1));
        assert_eq!(h.health_pid(), gen1);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigusr2_replaces_the_supervisor_in_place_mid_stream() {
    // `pooltime update`: the supervisor execs the binary at its own path in its own process (the
    // pid launchd / systemd track stays), keeps the port and its workers, then hands off to a
    // worker from the new binary. Nothing is refused or cut on the way.
    let fake = upstream(Duration::from_secs(5)).await;
    let h = Home::new(&fake.url());
    tokio::task::block_in_place(|| {
        let mut sup = h.supervise();
        let gen1 = h.health_pid();
        wait_for("generation 1 to become active", || {
            h.state()
                .is_some_and(|s| s["generation"] == 1 && s["can_upgrade"] == true)
        });

        // A stray SIGUSR2 to a worker (`pkill -USR2 pooltime`) is ignored.
        kill("-USR2", gen1);
        std::thread::sleep(Duration::from_millis(200));
        assert!(alive(gen1), "a worker ignores SIGUSR2");
        assert_eq!(h.health_pid(), gen1);

        let slow = slow_stream(&h, &fake);
        let hammer = Hammer::start(h.addr());
        std::thread::sleep(Duration::from_millis(200));
        kill("-USR2", sup.pid());
        wait_for("the supervisor to record the upgrade", || {
            h.state().is_some_and(|s| s["upgrades"] == 1)
        });
        let st = h.state().unwrap();
        assert_eq!(st["last_upgrade"]["ok"], true, "{st}\n{}", h.stderr());
        assert_eq!(st["pid"].as_u64(), Some(u64::from(sup.pid())), "same pid");
        assert!(
            sup.child.try_wait().unwrap().is_none(),
            "the service manager's process never exited"
        );
        assert_eq!(st["generation"], 2, "{st}");
        assert_eq!(
            st["restarts"], 1,
            "the upgrade's handoff counts as a restart"
        );
        assert_eq!(st["upgrading"], false, "{st}");
        let gen2 = st["worker_pid"].as_u64().unwrap();
        assert_ne!(gen2, gen1);

        // The stream that started before the upgrade completes on the adopted generation 1.
        assert_intact(slow.join().unwrap(), "from-generation-one");
        wait_gone(gen1);
        let seen = hammer.finish();
        assert!(
            seen.failures.is_empty(),
            "requests failed during the upgrade: {:?}\n{}",
            seen.failures,
            h.stderr()
        );
        assert_eq!(h.health_pid(), gen2);

        // The re-executed supervisor still restarts on SIGHUP, and stops cleanly.
        kill("-HUP", sup.pid());
        wait_for("a restart after the upgrade", || {
            h.state().is_some_and(|s| s["restarts"] == 2)
        });
        let st = h.state().unwrap();
        assert_eq!(st["last_restart"]["ok"], true, "{st}");
        let gen3 = st["worker_pid"].as_u64().unwrap();
        wait_gone(gen2);
        kill("-TERM", sup.pid());
        assert_eq!(sup.wait_exit().code(), Some(0), "{}", h.stderr());
        assert!(h.state().is_none(), "run/supervisor.json removed at exit");
        wait_gone(gen3);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_right_after_an_upgrade_signal_is_never_lost() {
    // Whether SIGTERM lands during the probe, the moment before the exec or across it, the
    // supervisor stops cleanly (exit 0, workers gone), never hangs or dies by the signal.
    let fake = upstream(Duration::ZERO).await;
    for delay in [0u64, 60, 250] {
        let h = Home::new(&fake.url());
        tokio::task::block_in_place(|| {
            let mut sup = h.supervise();
            let gen1 = h.health_pid();
            wait_for("generation 1 to become active", || {
                h.state().is_some_and(|s| s["generation"] == 1)
            });
            kill("-USR2", sup.pid());
            std::thread::sleep(Duration::from_millis(delay));
            kill("-TERM", sup.pid());
            assert_eq!(
                sup.wait_exit().code(),
                Some(0),
                "delay {delay} ms\n{}",
                h.stderr()
            );
            wait_gone(gen1);
        });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upgrade_the_new_binary_refuses_keeps_everything_serving() {
    // The new binary checks config.toml before it takes over: broken since the supervisor
    // started, so it refuses, and the old supervisor and worker keep going.
    let fake = upstream(Duration::ZERO).await;
    let h = Home::new(&fake.url());
    tokio::task::block_in_place(|| {
        let sup = h.supervise();
        let gen1 = h.health_pid();
        wait_for("generation 1 to become active", || {
            h.state().is_some_and(|s| s["generation"] == 1)
        });
        std::fs::write(h.pt().join("config.toml"), "port = \"not a number\"\n").unwrap();
        let hammer = Hammer::start(h.addr());
        kill("-USR2", sup.pid());
        wait_for("the failed upgrade to be recorded", || {
            h.state().is_some_and(|s| s["upgrades"] == 1)
        });
        let st = h.state().unwrap();
        assert_eq!(st["last_upgrade"]["ok"], false, "{st}");
        let why = st["last_upgrade"]["error"].as_str().unwrap();
        assert!(why.contains("config.toml"), "{why}");
        assert!(
            !why.contains("not a number"),
            "config text never quoted: {why}"
        );
        assert_eq!(st["generation"], 1, "{st}");
        assert_eq!(st["restarts"], 0, "{st}");

        // Config fixed, but the log directory cannot be written: refused too.
        let cfg = std::fs::read_to_string(h.pt().join("config.toml")).unwrap();
        assert!(cfg.contains("not a number"));
        std::fs::write(h.pt().join("config.toml"), format!("port = {}\n", h.port)).unwrap();
        let logs = h.pt().join("logs");
        let mode = |m| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(m)).unwrap();
            for f in std::fs::read_dir(&logs).unwrap() {
                std::fs::set_permissions(
                    f.unwrap().path(),
                    std::fs::Permissions::from_mode(if m == 0o700 { 0o600 } else { 0o400 }),
                )
                .unwrap();
            }
        };
        mode(0o500);
        kill("-USR2", sup.pid());
        wait_for("the second failed upgrade", || {
            h.state().is_some_and(|s| s["upgrades"] == 2)
        });
        mode(0o700);
        let st = h.state().unwrap();
        assert_eq!(st["last_upgrade"]["ok"], false, "{st}");
        let why = st["last_upgrade"]["error"].as_str().unwrap();
        assert!(why.contains("log directory"), "{why}");
        assert_eq!(st["generation"], 1, "{st}");
        std::thread::sleep(Duration::from_millis(200));
        let seen = hammer.finish();
        assert!(seen.failures.is_empty(), "{:?}", seen.failures);
        assert_eq!(h.health_pid(), gen1);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crashed_worker_is_replaced_while_clients_wait() {
    let fake = upstream(Duration::ZERO).await;
    let h = Home::new(&fake.url());
    tokio::task::block_in_place(|| {
        let _sup = h.supervise();
        let gen1 = h.health_pid();
        let hammer = Hammer::start(h.addr());
        std::thread::sleep(Duration::from_millis(100));
        kill("-KILL", gen1);
        wait_for("a replacement worker", || {
            h.state()
                .is_some_and(|s| s["generation"] == 2 && s["worker_pid"].as_u64() != Some(gen1))
        });
        wait_for("the replacement to answer", || h.health_pid() != gen1);
        std::thread::sleep(Duration::from_millis(200));
        let seen = hammer.finish();
        // The port never closes, so no connection is refused and nothing answers 5xx: clients
        // wait in the backlog for the replacement. The one exception is unavoidable: an exchange
        // the killed worker had already accepted dies with it (a reset, never a refusal; the
        // hammer has at most one in flight).
        let mut broken = 0;
        for f in &seen.failures {
            match f {
                Answer::Broken(_) => broken += 1,
                other => panic!(
                    "{other:?} while the worker was replaced: {:?}",
                    seen.failures
                ),
            }
        }
        assert!(broken <= 1, "{:?}", seen.failures);
    });
}

#[test]
fn a_worker_that_cannot_start_stops_the_supervisor() {
    // The supervisor binds fine, but its first worker refuses to boot: exit 1, so the service
    // manager's restart policy (and its throttle) takes over and the port is released.
    let dir = tempfile::tempdir().unwrap();
    let pt = dir.path().join("pt");
    std::fs::create_dir_all(&pt).unwrap();
    let port = free_port();
    std::fs::write(pt.join("config.toml"), format!("port = {port}\n")).unwrap();
    // A database that is not one: the supervisor never opens it, the worker cannot.
    std::fs::write(pt.join("pooltime.db"), vec![0x5a; 8192]).unwrap();
    let mut sup = Supervised {
        state: pt.join("run/supervisor.json"),
        child: procs::spawn(
            Command::new(env!("CARGO_BIN_EXE_pooltime"))
                .args(["serve", "--supervise", "--old-pool-stopped"])
                .env_clear()
                .envs(crate::support::procs::light())
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", dir.path())
                .env("POOLTIME_HOME", &pt)
                .env("POOLTIME_ALERTS_NOTIFY", "false")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        ),
    };
    assert_eq!(sup.wait_exit().code(), Some(1));
    assert!(!Path::new(&pt.join("run/supervisor.json")).exists());
}

// ---- The pool's fleet server: connections it relays outlast a restart ----

type Ws = pooltime::fleet::tunnel::client::Ws;

/// A supervised pool that runs a fleet server too.
struct FleetHome {
    h: Home,
    base: String,
}

impl FleetHome {
    fn new(upstream: &str) -> FleetHome {
        let h = Home::new(upstream);
        let port = free_port();
        let config = h.pt().join("config.toml");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(&format!(
            "\n[fleet]\nenabled = true\nbind = \"127.0.0.1\"\nport = {port}\n"
        ));
        std::fs::write(&config, text).unwrap();
        FleetHome {
            h,
            base: format!("https://127.0.0.1:{port}"),
        }
    }

    fn fleet_dir(&self) -> PathBuf {
        self.h.pt().join("fleet")
    }

    fn cert(&self) -> PathBuf {
        self.fleet_dir().join("tls/cert.pem")
    }

    fn tls(&self) -> pooltime::fleet::tls::TlsMaterial {
        pooltime::fleet::tls::load_or_create(&self.fleet_dir().join("tls"), None).unwrap()
    }

    fn auth(&self) -> pooltime::fleet::server::auth::FleetAuth {
        pooltime::fleet::server::auth::FleetAuth::open(&self.fleet_dir().join("fleet.db")).unwrap()
    }

    /// One call to the fleet server, tried again while it can't be reached (a restart's gap).
    async fn call(&self, method: &str, path: &str, token: Option<&str>, body: Value) -> Value {
        use pooltime::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
        // A client per call: never a kept connection to a generation that handed off.
        let http = pooltime::fleet::tls::pinned_client(&self.tls().cert_pem).unwrap();
        let start = Instant::now();
        loop {
            let mut r = http
                .request(method.parse().unwrap(), format!("{}{path}", self.base))
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .json(&body);
            if let Some(t) = token {
                r = r.bearer_auth(t);
            }
            match r.send().await {
                Ok(r) => {
                    let status = r.status();
                    let v = r.json().await.unwrap_or(Value::Null);
                    assert!(status.is_success(), "{method} {path}: {status} {v}");
                    return v;
                }
                Err(e) => assert!(start.elapsed() < BUDGET, "{method} {path}: {e}"),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Join machine `name` and report it as one that takes shells. Its token.
    async fn machine(&self, name: &str) -> String {
        use pooltime::fleet::server::auth::{CodeTrust, JoinCode, Role};
        let fp = self.tls().fingerprint;
        let code = self
            .auth()
            .create_join_code(
                Role::Machine,
                name,
                Duration::from_secs(60),
                &self.base,
                CodeTrust::Pinned(&fp),
            )
            .unwrap();
        let code = JoinCode::decode(&code).unwrap().code;
        let v = self
            .call("POST", "/fleet/v1/join", None, json!({ "code": code }))
            .await;
        let token = v["token"].as_str().unwrap().to_owned();
        self.report(&token, name).await;
        token
    }

    async fn report(&self, token: &str, name: &str) {
        let mut m = crate::fleet_server::machine(name, &[], 0);
        m.capabilities.push("ssh".into());
        m.ssh_host_key = Some(pooltime::fleet::ssh::hostkey::public_from_bytes([1; 32]));
        self.call(
            "POST",
            "/fleet/v1/report",
            Some(token),
            serde_json::to_value(m).unwrap(),
        )
        .await;
    }

    /// An open SSH connection from `laptop` to `mini` through the server: the two ends' sockets.
    async fn ssh(&self, laptop: &str, mini: &str) -> (Ws, Ws) {
        use pooltime::fleet::tls::Trust;
        use pooltime::fleet::tunnel::client::Dialer;
        // A server that just started knows a machine once it reports.
        self.report(laptop, "laptop").await;
        self.report(mini, "mini").await;
        let grant = self
            .call(
                "POST",
                "/fleet/v1/ssh",
                Some(laptop),
                json!({ "machine": "mini" }),
            )
            .await;
        let id = grant["id"].as_str().unwrap().to_owned();
        let dialer =
            |token: &str| Dialer::new(&self.base, Trust::Pinned, &self.cert(), token).unwrap();
        let client = dialer(laptop)
            .dial(&format!("/fleet/v1/ssh/{id}/client"))
            .await
            .unwrap();
        let agent = dialer(mini)
            .dial(&format!("/fleet/v1/ssh/{id}/agent"))
            .await
            .unwrap();
        (client, agent)
    }
}

/// The next message with bytes in it; `None` once the socket ended.
async fn received(ws: &mut Ws) -> Option<Vec<u8>> {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    let next = async {
        loop {
            match ws.next().await? {
                Ok(Message::Binary(b)) => return Some(b.to_vec()),
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    };
    tokio::time::timeout(BUDGET, next)
        .await
        .expect("neither bytes nor an end")
}

async fn sends(from: &mut Ws, to: &mut Ws, what: &str) {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    let sent = from
        .send(Message::Binary(what.as_bytes().to_vec().into()))
        .await;
    assert!(sent.is_ok(), "{what}: {sent:?}");
    let got = received(to).await;
    assert_eq!(got.as_deref(), Some(what.as_bytes()), "{what}");
}

/// Bytes sent into `a` come out of `b`, and the other way.
async fn carries(a: &mut Ws, b: &mut Ws, what: &str) {
    sends(a, b, what).await;
    sends(b, a, what).await;
}

/// Restart the service with `signal` and wait until it is done; the generation that served.
fn restarted(h: &Home, sup: &Supervised, signal: &str, count: u64) -> u64 {
    let old = h.health_pid();
    kill(signal, sup.pid());
    wait_for("the restart", || {
        h.state()
            .is_some_and(|s| s["restarts"] == count && s["restarting"] == false)
    });
    assert_ne!(h.health_pid(), old);
    old
}

/// Wait until exactly the generations `pids` stay for their connections alone.
fn lingers(h: &Home, pids: &[u64]) {
    tokio::task::block_in_place(|| {
        wait_for("the old generations to linger", || {
            h.state().is_some_and(|s| s["lingering"] == json!(pids))
        })
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ssh_connection_through_the_fleet_server_outlasts_restarts() {
    let fake = upstream(Duration::from_millis(100)).await;
    let f = FleetHome::new(&fake.url());
    let sup = tokio::task::block_in_place(|| f.h.supervise());
    let (laptop, mini) = (f.machine("laptop").await, f.machine("mini").await);
    let (mut a, mut b) = f.ssh(&laptop, &mini).await;
    carries(&mut a, &mut b, "before").await;

    let gen1 = tokio::task::block_in_place(|| restarted(&f.h, &sup, "-HUP", 1));
    // Past the handoff's grace, when generation 1 has nothing else left to do.
    lingers(&f.h, &[gen1]);
    carries(&mut a, &mut b, "after the restart").await;

    // The fleet server itself is the new generation's: new connections go there.
    let (mut c, mut d) = f.ssh(&laptop, &mini).await;
    carries(&mut c, &mut d, "new").await;

    // The supervisor replaced in place (`pooltime update`) keeps both generations' connections.
    let gen2 = tokio::task::block_in_place(|| restarted(&f.h, &sup, "-USR2", 2));
    lingers(&f.h, &[gen1, gen2]);
    carries(&mut a, &mut b, "after the upgrade").await;
    carries(&mut c, &mut d, "after the upgrade").await;

    // Its connection over, a generation exits; the other's goes on.
    drop((a, b));
    tokio::task::block_in_place(|| wait_gone(gen1));
    carries(&mut c, &mut d, "still").await;

    // A token revoked meanwhile still ends what a lingering generation carries.
    f.auth().revoke("laptop").unwrap();
    assert_eq!(received(&mut d).await, None);
    tokio::task::block_in_place(|| wait_gone(gen2));
}

/// An agent's command poll that waits at the old generation: its exit used to cut it (a 500 through
/// a proxy). It is answered with nothing, and not before the agent's next one finds somebody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_answers_the_command_polls_that_wait() {
    use pooltime::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
    let fake = upstream(Duration::from_millis(100)).await;
    let f = FleetHome::new(&fake.url());
    let sup = tokio::task::block_in_place(|| f.h.supervise());
    let mini = f.machine("mini").await;
    let poll = |wait: u64| {
        let http = pooltime::fleet::tls::pinned_client(&f.tls().cert_pem).unwrap();
        http.get(format!("{}/fleet/v1/commands?wait={wait}&ack=", f.base))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&mini)
            .send()
    };
    let (waiting, next) = (poll(60), poll(0));
    let waiting = tokio::spawn(async move {
        let r = waiting.await.expect("not cut");
        let status = r.status();
        (status, r.text().await.unwrap(), next.await.map(|_| ()))
    });
    let gen1 = tokio::task::block_in_place(|| restarted(&f.h, &sup, "-HUP", 1));
    tokio::task::block_in_place(|| wait_gone(gen1));
    let (status, text, next) = waiting.await.unwrap();
    assert_eq!((status.as_u16(), text.as_str()), (200, "[]"));
    next.expect("the newer generation listens by then");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_the_service_doesnt_wait_for_ssh_connections() {
    let fake = upstream(Duration::from_millis(100)).await;
    let f = FleetHome::new(&fake.url());
    let mut sup = tokio::task::block_in_place(|| f.h.supervise());
    let (laptop, mini) = (f.machine("laptop").await, f.machine("mini").await);
    let (mut a, mut b) = f.ssh(&laptop, &mini).await;
    let gen1 = tokio::task::block_in_place(|| restarted(&f.h, &sup, "-HUP", 1));
    lingers(&f.h, &[gen1]);
    carries(&mut a, &mut b, "after the restart").await;
    let code = tokio::task::block_in_place(|| {
        kill("-TERM", sup.pid());
        sup.wait_exit()
    });
    assert_eq!(code.code(), Some(0), "{}", f.h.stderr());
    assert_eq!(received(&mut b).await, None);
}

/// Follow the stream at `path` as `token`'s view: what came so far, and whether it ended. The task
/// returns how it ended: `true` for a clean end, which a client takes as "open it again".
async fn follows(
    f: &FleetHome,
    token: &str,
    path: &str,
) -> (Arc<Mutex<String>>, tokio::task::JoinHandle<bool>) {
    use futures_util::StreamExt;
    use pooltime::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
    let r = pooltime::fleet::tls::pinned_client(&f.tls().cert_pem)
        .unwrap()
        .get(format!("{}{path}", f.base))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200, "{path}");
    let seen = Arc::new(Mutex::new(String::new()));
    let (kept, mut body) = (seen.clone(), r.bytes_stream());
    let task = tokio::spawn(async move {
        while let Some(chunk) = body.next().await {
            let Ok(chunk) = chunk else { return false };
            (kept.lock().unwrap()).push_str(&String::from_utf8_lossy(&chunk));
        }
        true
    });
    (seen, task)
}

/// Wait until `what` came on a followed stream.
async fn came(seen: &Mutex<String>, what: &str) {
    let start = Instant::now();
    while !seen.lock().unwrap().contains(what) {
        assert!(start.elapsed() < BUDGET, "no {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// What the fake agent saw.
#[derive(Default)]
struct Agent {
    /// It asked for commands again after it had the conversation's watch: a wait is open.
    waiting: AtomicBool,
    /// The waits the server ended with no command.
    emptied: AtomicUsize,
}

/// Machine `mini` with session `s1`, as its agent would serve it: it reports, waits for commands
/// for as long as the server lets it, and answers them. A task of its own: the test's restart
/// blocks the one it runs in.
async fn agent(base: String, cert: String, token: String, saw: Arc<Agent>) {
    use pooltime::fleet::proto::{SessionInfo, PROTOCOL_VERSION, VERSION_HEADER};
    let mut m = crate::fleet_server::machine("mini", &[], 0);
    m.capabilities.push("transcript".into());
    m.sessions = vec![SessionInfo {
        session_id: "s1".into(),
        name: "a session".into(),
        ..Default::default()
    }];
    let m = serde_json::to_value(m).unwrap();
    // A client per call, as `FleetHome::call` has it. A call that fails is the restart's gap.
    let call = |method: reqwest::Method, path: String| {
        pooltime::fleet::tls::pinned_client(&cert)
            .unwrap()
            .request(method, format!("{base}{path}"))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&token)
    };
    let reports = async {
        loop {
            let report = call(reqwest::Method::POST, "/fleet/v1/report".into());
            let _ = report.json(&m).send().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let commands = async {
        let mut watched = false;
        loop {
            let poll = call(reqwest::Method::GET, "/fleet/v1/commands?wait=60".into()).send();
            saw.waiting.fetch_or(watched, Ordering::SeqCst);
            let cmds = match poll.await {
                Ok(r) if r.status().is_success() => r.json::<Vec<Value>>().await.unwrap(),
                // Nobody listens, or a server that hasn't heard from this machine yet.
                _ => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            if cmds.is_empty() {
                saw.emptied.fetch_add(1, Ordering::SeqCst);
            }
            for cmd in cmds {
                watched |= cmd["command"]["kind"] == "transcript_watch";
                let page = json!({"ok": true, "transcript": {"entries": [], "after": 100}});
                let path = format!("/fleet/v1/commands/{}/result", cmd["id"].as_str().unwrap());
                // A command of the old server is unknown to the new one: no matter.
                let _ = call(reqwest::Method::POST, path).json(&page).send().await;
            }
        }
    };
    tokio::join!(reports, commands);
}

/// What a phone or a view follows ends when a newer generation serves, so that it connects to that:
/// the old one hears of no machine any more, and may have requests of the pool to finish for minutes.
/// Those it finishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_followed_list_goes_on_after_a_restart_while_an_answer_is_in_flight() {
    use pooltime::fleet::server::auth::{CodeTrust, JoinCode, Role};
    let fake = upstream(Duration::from_secs(30)).await;
    let f = FleetHome::new(&fake.url());
    let sup = tokio::task::block_in_place(|| f.h.supervise());
    let mini = f.machine("mini").await;
    let fp = f.tls().fingerprint;
    let minute = Duration::from_secs(60);
    let trust = CodeTrust::Pinned(&fp);
    let code = (f.auth())
        .create_join_code(Role::View, "phone", minute, &f.base, trust)
        .unwrap();
    let code = json!({ "code": JoinCode::decode(&code).unwrap().code });
    let joined = f.call("POST", "/fleet/v1/join", None, code).await;
    let phone = joined["token"].as_str().unwrap();
    let saw: Arc<Agent> = Arc::default();
    let cert = f.tls().cert_pem;
    let agent = tokio::spawn(agent(f.base.clone(), cert, mini, saw.clone()));
    let (list, list_ends) = follows(&f, phone, "/fleet/v1/events").await;
    came(&list, "a session").await;
    let conversation = "/fleet/v1/sessions/s1/transcript";
    let (talk, talk_ends) = follows(&f, phone, conversation).await;
    came(&talk, "event: history").await;
    let start = Instant::now();
    while !saw.waiting.load(Ordering::SeqCst) {
        assert!(
            start.elapsed() < BUDGET,
            "the machine doesn't wait for commands"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // An answer of the pool that takes its time, as those of working sessions do.
    // Not `slow_stream`: its client gives up on a pause as long as this one.
    let answer = reqwest::Client::new()
        .post(format!("http://{}{MESSAGES}", f.h.addr()))
        .header("content-type", "application/json")
        .body(stream_body().to_string())
        .send();
    let answer = tokio::spawn(async move {
        let r = answer.await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    });
    tokio::task::block_in_place(|| {
        wait_for("the upstream to see it", || {
            !fake.requests_to(MESSAGES).is_empty()
        });
    });
    let gen1 = tokio::task::block_in_place(|| restarted(&f.h, &sup, "-HUP", 1));

    let ended = tokio::time::timeout(BUDGET, async { tokio::join!(list_ends, talk_ends) });
    let (list_ends, talk_ends) = ended.await.expect("the old server still feeds the phone");
    assert!(list_ends.unwrap() && talk_ends.unwrap(), "cut, not ended");
    assert!(
        saw.emptied.load(Ordering::SeqCst) >= 1,
        "the machine's wait for commands stayed with the old server"
    );
    assert!(!answer.is_finished(), "the answer was still in flight");

    // What the phone gets on connecting again, at once: the machine there and its session.
    let (list, _) = follows(&f, phone, "/fleet/v1/events").await;
    came(&list, "\n\n").await;
    let first = list.lock().unwrap().clone();
    let first = first.split("\n\n").next().unwrap();
    assert!(first.contains("a session"), "{first}");
    assert!(!first.contains(r#""online":false"#), "{first}");
    let (talk, _) = follows(&f, phone, &format!("{conversation}?after=100")).await;
    came(&talk, "event: history").await;

    let (status, text) = answer.await.expect("never cut");
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("message_stop"), "{text}");
    tokio::task::block_in_place(|| wait_gone(gen1));
    agent.abort();
}
