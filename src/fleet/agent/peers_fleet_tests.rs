//! Several machines' peer managers against one server registry (design spec, "Tests": A→B→A,
//! A↔B↔C). Each machine is a `PeerManager` with its own temp profile dirs; its stand-ins run the
//! real `standin::run_as` in-process, each under its own `sleep` process's pid; its "real
//! sessions" are test listeners with unmarked entries. The server is a `Registry` fed with each
//! manager's `export()`, snapshots come from `snapshot_for`, and sends go through
//! `route_send` to the target manager's `deliver`, as the route does.

use std::sync::atomic::AtomicUsize;

use serde_json::json;
use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use super::tests::{content_of, entries, eventually, peer_line, standin_sock, Guard, Tmp};
use super::*;
use crate::fleet::peers::{entry, standin};
use crate::fleet::proto::{capability, MachineReport, ProfileInfo};
use crate::fleet::server::peers::{
    deliver_failure, rev_of, route_send, scrub, sender_name, snapshot_for, SendBody, SendRefusal,
};
use crate::fleet::server::registry::Registry as ServerRegistry;

const PERSONAL: &str = "claude-personal";
const WORK: &str = "claude-work";
/// The relay retries' waits here (short, so the tests stay quick).
const RETRIES: [Duration; 2] = [Duration::from_millis(10), Duration::from_millis(30)];
/// A machine silent this long is offline to the server.
const STALE: Duration = Duration::from_secs(60);

fn sleeper() -> Guard {
    Guard(
        std::process::Command::new("/bin/sleep")
            .arg("300")
            .spawn()
            .unwrap(),
    )
}

/// Runs the real stand-in loop in-process, each child under its own live `sleep` pid, so one
/// sessions dir holds several stand-ins (as it does with real children).
#[derive(Default)]
struct SleeperSpawner {
    procs: StdMutex<Vec<Guard>>,
    spawned: AtomicUsize,
}

#[async_trait]
impl Spawner for SleeperSpawner {
    async fn spawn(
        &self,
        sessions_dir: &Path,
        sock_dir: &Path,
        init: ToChild,
    ) -> anyhow::Result<ChildHandle> {
        let proc = sleeper();
        let pid = proc.0.id();
        self.procs.lock().unwrap().push(proc);
        self.spawned.fetch_add(1, Ordering::SeqCst);
        let (to_child, child_in) = duplex(4 << 20);
        let (child_out, from_child) = duplex(4 << 20);
        let (s, d) = (sessions_dir.to_path_buf(), sock_dir.to_path_buf());
        tokio::spawn(async move {
            if let Err(e) = standin::run_as(pid, &s, &d, BufReader::new(child_in), child_out).await
            {
                eprintln!("stand-in {pid}: {e:#}");
            }
        });
        attach(to_child, BufReader::new(from_child), &init).await
    }
}

/// A fake real Claude Code session: a live pid, an unmarked entry and a listening socket.
struct Session {
    sid: String,
    dir: PathBuf,
    socket: PathBuf,
    listener: UnixListener,
    proc: Guard,
}

fn write_real_entry(dir: &Path, pid: u32, sid: &str, name: &str, status: &str, socket: &Path) {
    let v = json!({
        "pid": pid, "sessionId": sid, "cwd": "/Users/me/proj", "startedAt": 5,
        "procStart": entry::proc_start(pid).unwrap(), "version": "2.1.400",
        "peerProtocol": 1, "kind": "interactive", "entrypoint": "cli", "pidDomain": "darwin",
        "messagingSocketPath": socket.to_string_lossy(),
        "name": name, "jobId": "", "status": status,
    });
    std::fs::write(dir.join(format!("{pid}.json")), v.to_string()).unwrap();
}

impl Session {
    fn pid(&self) -> u32 {
        self.proc.0.id()
    }

    fn rename(&self, name: &str, status: &str) {
        write_real_entry(&self.dir, self.pid(), &self.sid, name, status, &self.socket);
    }

    /// The next line written to its socket.
    async fn recv(&self) -> String {
        let (mut conn, _) = tokio::time::timeout(Duration::from_secs(10), self.listener.accept())
            .await
            .expect("a line in time")
            .unwrap();
        let mut got = String::new();
        conn.read_to_string(&mut got).await.unwrap();
        got.trim_end_matches('\n').to_string()
    }

    /// Nothing more arrives for a while.
    async fn nothing_more(&self) {
        let more = tokio::time::timeout(Duration::from_millis(300), self.listener.accept()).await;
        assert!(more.is_err(), "{} got another line", self.sid);
    }

    /// Write `line` to `socket` as Claude Code's SendMessage does.
    async fn send_to(&self, socket: &Path, msg_id: &str, body: &str) {
        let line = peer_line(&self.socket, msg_id, body, Some("bypass"));
        let mut c = UnixStream::connect(socket).await.unwrap();
        c.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        c.shutdown().await.unwrap();
    }

    /// The session exits: its entry and socket go.
    fn stop(self) {
        let _ = std::fs::remove_file(self.dir.join(format!("{}.json", self.pid())));
        let _ = std::fs::remove_file(&self.socket);
    }
}

struct Machine {
    name: String,
    tmp: Tmp,
    profiles: Vec<String>,
    mgr: Arc<PeerManager>,
    spawner: Arc<SleeperSpawner>,
    outcomes: Arc<StdMutex<Vec<InboundOutcome>>>,
}

impl Machine {
    fn sessions_dir(&self, profile: &str) -> PathBuf {
        self.tmp.0.join(profile).join("sessions")
    }

    fn start(&self, profile: &str, sid: &str, name: &str) -> Session {
        let proc = sleeper();
        let pid = proc.0.id();
        let dir = self.sessions_dir(profile);
        let socket = self.tmp.sub("cc-socks").join(format!("{pid}.sock"));
        let listener = UnixListener::bind(&socket).unwrap();
        write_real_entry(&dir, pid, sid, name, "idle", &socket);
        Session {
            sid: sid.into(),
            dir,
            socket,
            listener,
            proc,
        }
    }

    /// The socket of this machine's stand-in for remote session `sid`.
    fn standin(&self, profile: &str, sid: &str) -> PathBuf {
        standin_sock(&self.sessions_dir(profile), sid)
    }

    fn spawned(&self) -> usize {
        self.spawner.spawned.load(Ordering::SeqCst)
    }

    fn outcomes(&self) -> Vec<InboundOutcome> {
        self.outcomes.lock().unwrap().clone()
    }
}

/// The server: a registry, its clock, and the route's relay to each machine's manager.
struct Server {
    reg: StdMutex<ServerRegistry>,
    now: StdMutex<std::time::Instant>,
    managers: StdMutex<HashMap<String, Arc<PeerManager>>>,
    /// Every send that reached the route: (caller, request).
    sends: StdMutex<Vec<(String, SendRequest)>>,
    /// Every delivery a target machine confirmed: (machine, to_session, msg_id).
    delivered: StdMutex<Vec<(String, String, String)>>,
}

impl Server {
    fn now(&self) -> std::time::Instant {
        *self.now.lock().unwrap()
    }

    /// `POST /fleet/v1/peers/send` from `caller`, mapped to the agent's errors as its relay does.
    async fn send(&self, caller: &str, req: SendRequest) -> Result<(), RelayError> {
        self.sends
            .lock()
            .unwrap()
            .push((caller.to_string(), req.clone()));
        let body = SendBody {
            profile: req.profile.clone(),
            to_machine: req.to_machine.clone(),
            to_session: req.to_session.clone(),
            from_session: req.from_session.clone(),
            line: req.line.clone(),
        };
        let (to_machine, target, from_name) = {
            let reg = self.reg.lock().unwrap();
            let to = match route_send(&reg, reg.recent(), caller, &body, self.now()) {
                Ok(to) => to,
                Err(SendRefusal::UnknownSender) => return Err(RelayError::UnknownSender),
                Err(SendRefusal::UnknownTarget) => return Err(RelayError::UnknownTarget),
                Err(r) => return Err(RelayError::Refused(r.to_string())),
            };
            let target = self.managers.lock().unwrap().get(&to).cloned();
            (to, target, sender_name(&reg, caller, &body))
        };
        let target = target.ok_or(RelayError::UnknownTarget)?;
        let args = PeerDeliverArgs {
            profile: req.profile,
            to_session: req.to_session.clone(),
            from_machine: caller.to_string(),
            from_session: req.from_session,
            from_name,
            hop: 1,
            line: req.line.clone(),
            wakes: false,
        };
        match target.deliver(&args).await {
            Ok(()) => {
                let msg_id = crate::fleet::peers::line::parse(&req.line).unwrap().msg_id;
                self.delivered
                    .lock()
                    .unwrap()
                    .push((to_machine, req.to_session, msg_id));
                Ok(())
            }
            // Answered as the route does, read as the relay does.
            Err(e) => Err(match deliver_failure(&scrub(&format!("{e:#}"))) {
                (404, _) => RelayError::UnknownTarget,
                (504, _) => RelayError::Timeout,
                (_, why) => RelayError::Refused(why),
            }),
        }
    }

    fn delivered(&self) -> Vec<(String, String, String)> {
        self.delivered.lock().unwrap().clone()
    }

    fn sends(&self) -> usize {
        self.sends.lock().unwrap().len()
    }
}

struct ServerRelay {
    server: Arc<Server>,
    caller: String,
}

#[async_trait]
impl Relay for ServerRelay {
    async fn send(&self, req: SendRequest) -> Result<(), RelayError> {
        self.server.send(&self.caller, req).await
    }
}

struct Fleet {
    server: Arc<Server>,
    machines: Vec<Machine>,
}

impl Fleet {
    /// Machines `(name, profiles)`; each pumps its stand-ins' inbound lines into `on_inbound`
    /// as the agent does.
    fn new(machines: &[(&str, &[&str])]) -> Fleet {
        let server = Arc::new(Server {
            reg: StdMutex::new(ServerRegistry::new(STALE)),
            now: StdMutex::new(std::time::Instant::now()),
            managers: StdMutex::new(HashMap::new()),
            sends: StdMutex::new(Vec::new()),
            delivered: StdMutex::new(Vec::new()),
        });
        let machines = machines
            .iter()
            .map(|(name, profiles)| {
                let tmp = Tmp::new();
                let spawner = Arc::new(SleeperSpawner::default());
                let peer_profiles = profiles
                    .iter()
                    .map(|id| PeerProfile {
                        id: id.to_string(),
                        sessions_dir: tmp.sub(&format!("{id}/sessions")),
                    })
                    .collect();
                let mgr = Arc::new(
                    PeerManager::new(
                        peer_profiles,
                        spawner.clone(),
                        tmp.0.join("fleet/peers.json"),
                    )
                    .with_fallback_sock_dir(tmp.sub("socks"))
                    .with_retry_delays(RETRIES.to_vec(), Duration::from_millis(10))
                    .with_gate_open(),
                );
                server
                    .managers
                    .lock()
                    .unwrap()
                    .insert(name.to_string(), mgr.clone());
                let outcomes: Arc<StdMutex<Vec<InboundOutcome>>> = Arc::default();
                let relay = Arc::new(ServerRelay {
                    server: server.clone(),
                    caller: name.to_string(),
                });
                let (m, o) = (mgr.clone(), outcomes.clone());
                tokio::spawn(async move {
                    while let Some((key, ev)) = m.next_event().await {
                        let FromChild::Inbound { line } = ev else {
                            continue;
                        };
                        let (m, o, relay) = (m.clone(), o.clone(), relay.clone());
                        tokio::spawn(async move {
                            let out = m.on_inbound(&key, &line, relay.as_ref()).await;
                            o.lock().unwrap().push(out);
                        });
                    }
                });
                Machine {
                    name: name.to_string(),
                    tmp,
                    profiles: profiles.iter().map(|p| p.to_string()).collect(),
                    mgr,
                    spawner,
                    outcomes,
                }
            })
            .collect();
        Fleet { server, machines }
    }

    fn m(&self, name: &str) -> &Machine {
        self.machines.iter().find(|m| m.name == name).unwrap()
    }

    fn advance(&self, d: Duration) {
        *self.server.now.lock().unwrap() += d;
    }

    /// `name` reports its exported sessions and applied rev.
    fn report(&self, name: &str) {
        let m = self.m(name);
        let report = MachineReport {
            capabilities: vec![capability::PEERS.into(), capability::PEERS_INBOUND.into()],
            profiles: m
                .profiles
                .iter()
                .map(|id| ProfileInfo {
                    id: id.clone(),
                    ..ProfileInfo::default()
                })
                .collect(),
            peers: m.mgr.export(),
            peers_rev: m.mgr.applied_rev(),
            ..MachineReport::default()
        };
        let now = self.server.now();
        self.server.reg.lock().unwrap().report(name, report, now);
    }

    /// `name` applies its current snapshot at `now`.
    async fn sync(&self, name: &str, now: Instant) {
        let snap = snapshot_for(&self.server.reg.lock().unwrap(), name, self.server.now());
        self.m(name)
            .mgr
            .apply(&rev_of(&snap), &snap, now)
            .await
            .unwrap();
    }

    /// Every machine reports, then every machine applies its snapshot.
    async fn step(&self, now: Instant) {
        for m in &self.machines {
            self.report(&m.name);
        }
        for m in &self.machines {
            self.sync(&m.name, now).await;
        }
    }

    fn snapshot(&self, name: &str) -> Vec<(String, String, String)> {
        snapshot_for(&self.server.reg.lock().unwrap(), name, self.server.now())
            .into_iter()
            .map(|p| (p.machine, p.entry.profile, p.entry.session_id))
            .collect()
    }
}

fn key(profile: &str, machine: &str, sid: &str) -> StandInKey {
    (profile.into(), machine.into(), sid.into())
}

fn from_of(line: &str) -> String {
    crate::fleet::peers::line::parse(line).unwrap().from
}

fn uds(p: &Path) -> String {
    format!("uds:{}", p.display())
}

#[tokio::test]
async fn a_to_b_and_reply_back_to_a() {
    let fleet = Fleet::new(&[("a", &[PERSONAL]), ("b", &[PERSONAL])]);
    let (a, b) = (fleet.m("a"), fleet.m("b"));
    let s = a.start(PERSONAL, "aaaa0001-s", "sender");
    let r = b.start(PERSONAL, "bbbb0001-r", "receiver");
    fleet.step(Instant::now()).await;
    assert_eq!(a.mgr.standins().await, vec![key(PERSONAL, "b", &r.sid)]);
    assert_eq!(b.mgr.standins().await, vec![key(PERSONAL, "a", &s.sid)]);

    // S@a → R'@a → server → S'@b → R@b.
    let r_prime = a.standin(PERSONAL, &r.sid);
    let s_prime = b.standin(PERSONAL, &s.sid);
    s.send_to(&r_prime, "m1", "ping").await;
    let got = r.recv().await;
    assert_eq!(from_of(&got), uds(&s_prime));
    let c = content_of(&got);
    assert!(c.contains("from-name=\"sender\""), "{c}");
    assert!(
        c.contains("hop-chain=\"abc123\"") && c.contains("\nping\n"),
        "{c}"
    );

    // R replies to S' → server → R'@a → S@a.
    r.send_to(&s_prime, "m2", "pong").await;
    let got = s.recv().await;
    assert_eq!(from_of(&got), uds(&r_prime));
    let c = content_of(&got);
    assert!(c.contains("from-name=\"receiver\""), "{c}");
    assert!(c.contains("\npong\n"), "{c}");

    // Exactly two deliveries, no third hop anywhere.
    eventually("both sends to settle", || {
        a.outcomes().len() == 1 && b.outcomes().len() == 1
    })
    .await;
    s.nothing_more().await;
    r.nothing_more().await;
    assert_eq!(a.outcomes(), vec![InboundOutcome::Sent]);
    assert_eq!(b.outcomes(), vec![InboundOutcome::Sent]);
    assert_eq!(
        fleet.server.delivered(),
        vec![
            ("b".into(), r.sid.clone(), "m1".into()),
            ("a".into(), s.sid.clone(), "m2".into()),
        ]
    );
    assert_eq!(fleet.server.sends(), 2);
}

#[tokio::test]
async fn three_machines_never_forward() {
    let fleet = Fleet::new(&[("a", &[PERSONAL]), ("b", &[PERSONAL]), ("c", &[PERSONAL])]);
    let (a, b, c) = (fleet.m("a"), fleet.m("b"), fleet.m("c"));
    let sa = a.start(PERSONAL, "aaaa0001", "on a");
    let sb = b.start(PERSONAL, "bbbb0001", "on b");
    let sc = c.start(PERSONAL, "cccc0001", "on c");
    let t0 = Instant::now();
    fleet.step(t0).await;
    // Twice: the second round's reports come from machines that now run stand-ins.
    fleet.step(t0).await;

    assert_eq!(
        b.mgr.standins().await,
        vec![key(PERSONAL, "a", &sa.sid), key(PERSONAL, "c", &sc.sid)]
    );
    // b exports only its own session, never its stand-ins of a's and c's.
    let exported: Vec<String> = b.mgr.export().into_iter().map(|e| e.session_id).collect();
    assert_eq!(exported, vec![sb.sid.clone()]);
    assert_eq!(
        fleet.snapshot("a"),
        vec![
            ("b".into(), PERSONAL.into(), sb.sid.clone()),
            ("c".into(), PERSONAL.into(), sc.sid.clone()),
        ]
    );
    for m in &fleet.machines {
        assert_eq!(m.spawned(), 2, "{} spawned only its two stand-ins", m.name);
    }

    // a→b, b→c, c→a, a→c: each arrives once, at its target only.
    sa.send_to(&a.standin(PERSONAL, &sb.sid), "m1", "a to b")
        .await;
    assert_eq!(
        from_of(&sb.recv().await),
        uds(&b.standin(PERSONAL, &sa.sid))
    );
    sb.send_to(&b.standin(PERSONAL, &sc.sid), "m2", "b to c")
        .await;
    assert_eq!(
        from_of(&sc.recv().await),
        uds(&c.standin(PERSONAL, &sb.sid))
    );
    sc.send_to(&c.standin(PERSONAL, &sa.sid), "m3", "c to a")
        .await;
    assert_eq!(
        from_of(&sa.recv().await),
        uds(&a.standin(PERSONAL, &sc.sid))
    );
    sa.send_to(&a.standin(PERSONAL, &sc.sid), "m4", "a to c")
        .await;
    assert_eq!(
        from_of(&sc.recv().await),
        uds(&c.standin(PERSONAL, &sa.sid))
    );
    eventually("four sends to settle", || {
        a.outcomes().len() + b.outcomes().len() + c.outcomes().len() == 4
    })
    .await;
    for s in [&sa, &sb, &sc] {
        s.nothing_more().await;
    }
    assert_eq!(fleet.server.sends(), 4);
    assert_eq!(fleet.server.delivered().len(), 4, "deliveries = sends");

    // A line on b from b's stand-in of c to its stand-in of a is not relayed on.
    let c_prime_on_b = b.standin(PERSONAL, &sc.sid);
    let line = peer_line(&c_prime_on_b, "m5", "loop", None);
    let mut conn = UnixStream::connect(b.standin(PERSONAL, &sa.sid))
        .await
        .unwrap();
    conn.write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
    conn.shutdown().await.unwrap();
    eventually("the stand-in's line to be handled", || {
        b.outcomes().len() == 2
    })
    .await;
    assert_eq!(
        b.outcomes()[1],
        InboundOutcome::Dropped("sent from a stand-in")
    );
    assert_eq!(fleet.server.sends(), 4);
    sa.nothing_more().await;

    // A send to b for c's session (b never listed it) goes to c, the one machine that does
    // (as after a move), never through b.
    let req = SendRequest {
        profile: PERSONAL.into(),
        to_machine: "b".into(),
        to_session: sc.sid.clone(),
        from_session: sa.sid.clone(),
        line: peer_line(&sa.socket, "m6", "via b", None),
    };
    assert_eq!(fleet.server.send("a", req).await, Ok(()));
    let got = sc.recv().await;
    assert_eq!(from_of(&got), uds(&c.standin(PERSONAL, &sa.sid)));
    assert!(content_of(&got).contains("via b"));
    assert_eq!(
        fleet.server.delivered()[4],
        ("c".into(), sc.sid.clone(), "m6".into())
    );
    // And b itself refuses a PeerDeliver for it (its only local copy is a stand-in): it waits
    // the 20 s for a real session, then errors.
    tokio::time::pause();
    let mut args = PeerDeliverArgs {
        profile: PERSONAL.into(),
        to_session: sc.sid.clone(),
        from_machine: "a".into(),
        from_session: sa.sid.clone(),
        from_name: "on a".into(),
        hop: 1,
        line: peer_line(Path::new("/tmp/cc-socks/1.sock"), "m7", "via b", None),
        wakes: false,
    };
    let err = b.mgr.deliver(&args).await.unwrap_err().to_string();
    assert!(err.contains("not running"), "{err}");
    tokio::time::resume();
    sc.nothing_more().await;
    // A hop-2 PeerDeliver for b's own live session is refused outright, never written.
    args.to_session = sb.sid.clone();
    args.hop = 2;
    args.line = peer_line(Path::new("/tmp/cc-socks/1.sock"), "m8", "hop two", None);
    let err = b.mgr.deliver(&args).await.unwrap_err().to_string();
    assert!(err.contains("hop 2"), "{err}");
    sb.nothing_more().await;
    assert_eq!(fleet.server.delivered().len(), 5);
}

#[tokio::test]
async fn profiles_never_cross() {
    let fleet = Fleet::new(&[("a", &[PERSONAL, WORK]), ("b", &[PERSONAL])]);
    let (a, b) = (fleet.m("a"), fleet.m("b"));
    let ap = a.start(PERSONAL, "aaaa0001-p", "personal on a");
    let aw = a.start(WORK, "aaaa0002-w", "work on a");
    let bp = b.start(PERSONAL, "bbbb0001-p", "personal on b");
    fleet.step(Instant::now()).await;

    // a's work profile gets no stand-ins; b gets none of a's work sessions.
    assert_eq!(a.mgr.standins().await, vec![key(PERSONAL, "b", &bp.sid)]);
    assert_eq!(b.mgr.standins().await, vec![key(PERSONAL, "a", &ap.sid)]);
    let work = entries(&a.sessions_dir(WORK));
    assert_eq!(work.len(), 1, "{work:?}");
    assert_eq!(work[0]["sessionId"], aw.sid.as_str());
    assert!(fleet.snapshot("b").iter().all(|(_, p, _)| p == PERSONAL));
    assert!(fleet.snapshot("a").iter().all(|(_, p, _)| p == PERSONAL));

    // A send naming the work profile to b is refused at the server, and by b itself.
    let line = peer_line(&aw.socket, "w1", "work to b", None);
    let req = SendRequest {
        profile: WORK.into(),
        to_machine: "b".into(),
        to_session: bp.sid.clone(),
        from_session: aw.sid.clone(),
        line: line.clone(),
    };
    assert_eq!(
        fleet.server.send("a", req).await,
        Err(RelayError::Refused(SendRefusal::Profile.to_string()))
    );
    let args = PeerDeliverArgs {
        profile: WORK.into(),
        to_session: bp.sid.clone(),
        from_machine: "a".into(),
        from_session: aw.sid.clone(),
        from_name: "work on a".into(),
        hop: 1,
        line,
        wakes: false,
    };
    let err = b.mgr.deliver(&args).await.unwrap_err().to_string();
    assert!(err.contains("not served"), "{err}");
    bp.nothing_more().await;
    assert!(fleet.server.delivered().is_empty());
    assert!(b.mgr.standins().await.iter().all(|k| k.0 == PERSONAL));
}

#[tokio::test]
async fn restart_of_remote_session_keeps_standin() {
    let fleet = Fleet::new(&[("a", &[PERSONAL]), ("b", &[PERSONAL])]);
    let (a, b) = (fleet.m("a"), fleet.m("b"));
    let s = a.start(PERSONAL, "aaaa0001", "sender");
    let r = b.start(PERSONAL, "bbbb0001", "receiver");
    let t0 = Instant::now();
    fleet.step(t0).await;
    let r_prime = a.standin(PERSONAL, &r.sid);
    let standins = a.mgr.standins().await;
    let pids = a.mgr.standin_pids();
    assert_eq!(a.spawned(), 1);

    // R exits: its entry is gone from b's report and a's snapshot for 10 s.
    let (sid, old_socket) = (r.sid.clone(), r.socket.clone());
    r.stop();
    fleet.step(t0).await;
    assert!(fleet.snapshot("a").is_empty());
    a.mgr.tick(t0 + Duration::from_secs(10)).await;
    assert_eq!(a.mgr.standins().await, standins, "kept within the grace");

    // Back 10 s later under a new pid and socket, same session id.
    fleet.advance(Duration::from_secs(10));
    let r2 = b.start(PERSONAL, &sid, "receiver");
    assert_ne!(r2.socket, old_socket);
    fleet.step(t0 + Duration::from_secs(10)).await;
    // Long past the first absence: it is listed again, so it stays.
    a.mgr.tick(t0 + Duration::from_secs(30)).await;
    assert_eq!(a.mgr.standins().await, standins);
    assert_eq!(a.mgr.standin_pids(), pids, "the same stand-in");
    assert_eq!(a.spawned(), 1);
    assert_eq!(a.standin(PERSONAL, &sid), r_prime);

    // A message to it reaches the new socket.
    s.send_to(&r_prime, "m1", "still there?").await;
    let got = r2.recv().await;
    assert_eq!(from_of(&got), uds(&b.standin(PERSONAL, &s.sid)));
    assert!(content_of(&got).contains("still there?"));
    eventually("the send to settle", || a.outcomes().len() == 1).await;
    assert_eq!(a.outcomes(), vec![InboundOutcome::Sent]);
    assert_eq!(fleet.server.delivered().len(), 1);
}

#[tokio::test]
async fn machine_offline_removes_its_standins() {
    let fleet = Fleet::new(&[("a", &[PERSONAL]), ("b", &[PERSONAL]), ("c", &[PERSONAL])]);
    let (a, b, c) = (fleet.m("a"), fleet.m("b"), fleet.m("c"));
    let sa = a.start(PERSONAL, "aaaa0001", "on a");
    let sb = b.start(PERSONAL, "bbbb0001", "on b");
    let sc = c.start(PERSONAL, "cccc0001", "on c");
    let t0 = Instant::now();
    fleet.step(t0).await;
    assert_eq!(
        a.mgr.standins().await,
        vec![key(PERSONAL, "b", &sb.sid), key(PERSONAL, "c", &sc.sid)]
    );

    // b stops reporting: past the server's staleness it drops out of a's and c's snapshots.
    fleet.advance(STALE + Duration::from_secs(1));
    fleet.report("a");
    fleet.report("c");
    fleet.sync("a", t0).await;
    fleet.sync("c", t0).await;
    assert_eq!(
        fleet.snapshot("a"),
        vec![("c".into(), PERSONAL.into(), sc.sid.clone())]
    );
    // Its stand-ins outlive the removal grace, then go with their entries.
    a.mgr.tick(t0 + Duration::from_secs(14)).await;
    assert_eq!(a.mgr.standins().await.len(), 2);
    a.mgr.tick(t0 + REMOVAL_GRACE).await;
    c.mgr.tick(t0 + REMOVAL_GRACE).await;
    assert_eq!(a.mgr.standins().await, vec![key(PERSONAL, "c", &sc.sid)]);
    assert_eq!(c.mgr.standins().await, vec![key(PERSONAL, "a", &sa.sid)]);
    for m in [a, c] {
        let dir = m.sessions_dir(PERSONAL);
        eventually("b's stand-in entry to go", || {
            entries(&dir)
                .iter()
                .all(|e| e["sessionId"] != sb.sid.as_str())
        })
        .await;
    }

    // Sends to it are refused at the server.
    let req = SendRequest {
        profile: PERSONAL.into(),
        to_machine: "b".into(),
        to_session: sb.sid.clone(),
        from_session: sa.sid.clone(),
        line: peer_line(&sa.socket, "m1", "hello?", None),
    };
    assert_eq!(
        fleet.server.send("a", req).await,
        Err(RelayError::UnknownTarget)
    );
}

#[tokio::test]
async fn rename_reaches_the_standin_entry() {
    let fleet = Fleet::new(&[("a", &[PERSONAL]), ("b", &[PERSONAL])]);
    let (a, b) = (fleet.m("a"), fleet.m("b"));
    let _s = a.start(PERSONAL, "aaaa0001", "sender");
    let r = b.start(PERSONAL, "bbbb0001", "worker");
    fleet.step(Instant::now()).await;
    let dir = a.sessions_dir(PERSONAL);
    let standin_entry = |e: &Vec<Value>| {
        e.iter()
            .find(|e| e["sessionId"] == r.sid.as_str())
            .cloned()
            .unwrap()
    };
    let before = standin_entry(&entries(&dir));
    assert_eq!(before["name"], "worker", "a unique name shows plain");
    assert_eq!(before["status"], "idle");

    r.rename("reviewer", "busy");
    fleet.step(Instant::now()).await;
    eventually("the rename on a", || {
        let e = standin_entry(&entries(&dir));
        e["name"] == "reviewer" && e["status"] == "busy"
    })
    .await;
    let after = standin_entry(&entries(&dir));
    assert_eq!(after["pid"], before["pid"], "updated in place");
    assert_eq!(a.spawned(), 1);
}
