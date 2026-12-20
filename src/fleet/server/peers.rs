//! Fleet peers on the server: each peers-capable machine gets a snapshot of the other machines'
//! live sessions in the profiles it serves ([`snapshot_for`], pushed as [`Command::Peers`] when its
//! [`rev_of`] differs from what the machine applied), and `POST /fleet/v1/peers/send` relays one
//! session's message to a session on another machine ([`validate_send`], [`RateLimit`]).
//!
//! None of this touches the assistant, push notifications or transcripts.

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::Digest;

use super::registry::Registry;
use crate::fleet::proto::{capability, MachineReport, PeerEntry, RemotePeer, SessionState};

/// How long the server remembers a session it saw in a machine's `peers` (a target restarting
/// between reports, a sender started moments ago).
pub const RECENT_FOR: Duration = Duration::from_secs(30);
/// A machine still reporting an older rev this long after its snapshot was queued gets it again.
pub const RESEND_MISSED: Duration = Duration::from_secs(30);
/// A restarted agent (no rev) is sent the snapshot again only this long after the last time.
pub const RESEND_RESTARTED: Duration = Duration::from_secs(5);
/// The longest message line the server relays.
pub const MAX_LINE: usize = 1 << 20;
/// The send route's body limit.
pub const SEND_LIMIT: usize = 2 << 20;
/// How long the send route waits for the target machine's answer.
pub const SEND_WAIT: Duration = Duration::from_secs(75);
/// Messages one machine may send in a burst, and the refill per second after it.
pub const SEND_BURST: u32 = 30;
pub const SEND_PER_SEC: f64 = 2.0;

/// `POST /fleet/v1/peers/send`'s body (the agent's `SendRequest`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SendBody {
    pub profile: String,
    pub to_machine: String,
    pub to_session: String,
    pub from_session: String,
    pub line: String,
}

/// The profiles `report`'s machine serves: its profile ids, or (an older report without them)
/// the profiles of the sessions it exports.
fn served(report: &MachineReport) -> BTreeSet<&str> {
    if report.profiles.is_empty() {
        report.peers.iter().map(|p| p.profile.as_str()).collect()
    } else {
        report.profiles.iter().map(|p| p.id.as_str()).collect()
    }
}

/// Whether `report`'s machine serves `profile` ([`served`]).
pub fn serves(report: &MachineReport, profile: &str) -> bool {
    !profile.is_empty() && served(report).contains(profile)
}

fn lists(report: &MachineReport, cap: &str) -> bool {
    report.capabilities.iter().any(|c| c == cap)
}

/// For machine `m`: the other online peers-capable machines' entries in profiles both serve,
/// never `m`'s own, sorted by machine, profile and session.
pub fn snapshot_for(reg: &Registry, m: &str, now: Instant) -> Vec<RemotePeer> {
    let Some(me) = reg.report_of(m) else {
        return Vec::new();
    };
    let mine = served(me);
    let mut out: Vec<RemotePeer> = reg
        .machine_names()
        .filter(|name| name.as_str() != m && reg.is_online(name, now))
        .filter_map(|name| reg.report_of(name).map(|r| (name, r)))
        .filter(|(_, r)| lists(r, capability::PEERS))
        .flat_map(|(name, r)| {
            r.peers
                .iter()
                .filter(|e| !e.session_id.is_empty() && mine.contains(e.profile.as_str()))
                .filter(|e| served(r).contains(e.profile.as_str()))
                .map(move |e| RemotePeer {
                    machine: name.clone(),
                    entry: e.clone(),
                })
        })
        .collect();
    sort(&mut out);
    out
}

fn sort(peers: &mut [RemotePeer]) {
    peers.sort_by(|a, b| {
        (&a.machine, &a.entry.profile, &a.entry.session_id).cmp(&(
            &b.machine,
            &b.entry.profile,
            &b.entry.session_id,
        ))
    });
}

/// The snapshot's revision: the first 16 hex chars of the SHA-256 of its canonical JSON
/// (sorted), so the same content has the same rev in any order and across server restarts.
pub fn rev_of(peers: &[RemotePeer]) -> String {
    let mut sorted = peers.to_vec();
    sort(&mut sorted);
    let json = serde_json::to_vec(&sorted).unwrap_or_default();
    let mut hex = hex::encode(sha2::Sha256::digest(&json));
    hex.truncate(16);
    hex
}

/// Push each online peers-capable machine its snapshot when its rev differs from the one it
/// applied and from the one last queued for it. `reporter` (the machine whose report this
/// follows) gets a non-empty snapshot whenever it reports no rev (its agent just started).
/// Returns the online peers-capable machines.
pub(super) fn sync(reg: &mut Registry, reporter: Option<&str>, now: Instant) -> Vec<String> {
    let targets: Vec<String> = reg
        .machine_names()
        .filter(|name| reg.is_online(name, now))
        .filter(|name| {
            reg.report_of(name)
                .is_some_and(|r| lists(r, capability::PEERS))
        })
        .cloned()
        .collect();
    let mut due = Vec::new();
    for m in &targets {
        let snap = snapshot_for(reg, m, now);
        let rev = rev_of(&snap);
        let applied = reg.report_of(m).and_then(|r| r.peers_rev.clone());
        let sent = reg.peers_sent(m);
        let same = sent == Some(rev.as_str());
        let reporting = reporter == Some(m.as_str());
        // How long ago this very snapshot was queued for `m`.
        let since = reg
            .peers_sent_at(m)
            .filter(|_| same)
            .map(|at| now.saturating_duration_since(at));
        let send = match applied.as_deref() {
            Some(a) if a == rev => false,
            // Its agent just started: again, unless it was queued moments ago.
            None if reporting && !snap.is_empty() => since.is_none_or(|d| d >= RESEND_RESTARTED),
            // A fresh agent has no stand-ins: an empty snapshot only goes to replace one sent.
            None if sent.is_none() => !snap.is_empty(),
            // Still on an older one well after this was queued: it was lost (given up after
            // too many deliveries, or refused); send it again.
            _ if reporting && since.is_some_and(|d| d >= RESEND_MISSED) => true,
            _ => !same,
        };
        if send {
            due.push((m.clone(), rev, snap));
        }
    }
    for (m, rev, snap) in due {
        reg.enqueue_peers(&m, rev, snap, now);
    }
    targets
}

/// Sessions seen lately in machines' `peers`: (machine, profile, session) → when last seen.
#[derive(Debug, Default)]
pub struct Recent {
    seen: HashMap<(String, String, String), Instant>,
}

impl Recent {
    /// `machine` reports `peers` at `now`; entries older than [`RECENT_FOR`] are forgotten.
    pub fn note(&mut self, machine: &str, peers: &[PeerEntry], now: Instant) {
        self.seen
            .retain(|_, at| now.saturating_duration_since(*at) < RECENT_FOR);
        for p in peers {
            self.seen.insert(
                (machine.to_owned(), p.profile.clone(), p.session_id.clone()),
                now,
            );
        }
    }

    /// Whether `machine` listed `session` in `profile` within [`RECENT_FOR`] of `now`.
    pub fn seen(&self, machine: &str, profile: &str, session: &str, now: Instant) -> bool {
        if session.is_empty() {
            return false;
        }
        self.seen
            .get(&(machine.to_owned(), profile.to_owned(), session.to_owned()))
            .is_some_and(|at| now.saturating_duration_since(*at) < RECENT_FOR)
    }
}

/// A token bucket per key (the sending machine).
#[derive(Debug)]
pub struct RateLimit {
    burst: f64,
    per_sec: f64,
    buckets: HashMap<String, (f64, Instant)>,
}

impl Default for RateLimit {
    fn default() -> Self {
        RateLimit::new(SEND_BURST, SEND_PER_SEC)
    }
}

impl RateLimit {
    pub fn new(burst: u32, per_sec: f64) -> RateLimit {
        RateLimit {
            burst: f64::from(burst),
            per_sec,
            buckets: HashMap::new(),
        }
    }

    /// Take one token for `key` at `now`, or `Err(wait)` until one is there.
    pub fn take(&mut self, key: &str, now: Instant) -> Result<(), Duration> {
        let (burst, per_sec) = (self.burst, self.per_sec);
        // Full buckets carry nothing: forget them so the map stays small.
        self.buckets.retain(|_, (tokens, at)| {
            *tokens + now.saturating_duration_since(*at).as_secs_f64() * per_sec < burst
        });
        let (tokens, at) = self.buckets.entry(key.to_owned()).or_insert((burst, now));
        *tokens = (*tokens + now.saturating_duration_since(*at).as_secs_f64() * per_sec).min(burst);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - *tokens) / per_sec))
        }
    }
}

/// `fleet_start` calls one machine may make per minute, and per hour.
pub const STARTS_PER_MINUTE: usize = 3;
pub const STARTS_PER_HOUR: usize = 20;
/// Sessions started through `fleet_start` that may run fleet-wide at once.
pub const MAX_RUNNING_STARTS: usize = 8;
/// A session started through `fleet_start` counts as running this long even before a report
/// lists it.
pub const START_GRACE: Duration = Duration::from_secs(120);

/// A start still in flight after this long lost its request; its slot goes (a backstop to
/// the request's own release; the longest start wait is the clone's).
pub const PENDING_FOR: Duration = Duration::from_secs(360);

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
const PENDING: &str = "pending:";

/// Why the server refuses a `fleet_start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartRefusal {
    /// The calling machine started too many lately; try again after this long.
    Rate(Duration),
    /// [`MAX_RUNNING_STARTS`] sessions started this way are running.
    Running,
}

impl std::fmt::Display for StartRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartRefusal::Rate(wait) => write!(
                f,
                "too many fleet_start calls from this machine (at most {STARTS_PER_MINUTE} a minute and {STARTS_PER_HOUR} an hour): try again in {} s",
                wait.as_secs_f64().ceil().max(1.0) as u64
            ),
            StartRefusal::Running => write!(
                f,
                "{MAX_RUNNING_STARTS} sessions started through fleet_start are already running in the fleet: wait for one to finish (or stop one), then try again"
            ),
        }
    }
}

/// `fleet_start`'s bounds: each calling machine's recent starts, and the sessions started this
/// way that still run (a start in flight holds a `pending:` slot until its session id is known).
#[derive(Debug, Default)]
pub struct Starts {
    by_machine: HashMap<String, std::collections::VecDeque<Instant>>,
    running: HashMap<String, Instant>,
    next: u64,
}

impl Starts {
    /// Let `caller` start one session at `now`, or say why not. The returned key holds a
    /// running slot until [`Starts::started`].
    pub fn admit(
        &mut self,
        reg: &Registry,
        caller: &str,
        now: Instant,
    ) -> Result<String, StartRefusal> {
        self.prune(reg, now);
        self.by_machine.retain(|_, q| {
            q.back()
                .is_some_and(|t| now.saturating_duration_since(*t) < HOUR)
        });
        let q = self.by_machine.entry(caller.to_owned()).or_default();
        while q
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= HOUR)
        {
            q.pop_front();
        }
        let in_minute: Vec<Instant> = q
            .iter()
            .copied()
            .filter(|t| now.saturating_duration_since(*t) < MINUTE)
            .collect();
        if in_minute.len() >= STARTS_PER_MINUTE {
            let oldest = in_minute[in_minute.len() - STARTS_PER_MINUTE];
            return Err(StartRefusal::Rate(
                (oldest + MINUTE).saturating_duration_since(now),
            ));
        }
        if q.len() >= STARTS_PER_HOUR {
            let oldest = q[q.len() - STARTS_PER_HOUR];
            return Err(StartRefusal::Rate(
                (oldest + HOUR).saturating_duration_since(now),
            ));
        }
        if self.running.len() >= MAX_RUNNING_STARTS {
            return Err(StartRefusal::Running);
        }
        q.push_back(now);
        let key = format!("{PENDING}{}", self.next);
        self.next = self.next.wrapping_add(1);
        self.running.insert(key.clone(), now);
        Ok(key)
    }

    /// The start holding `key` ended: its session (when it started one) counts as running.
    pub fn started(&mut self, key: &str, session: Option<&str>, now: Instant) {
        self.running.remove(key);
        if let Some(id) = session.filter(|s| !s.is_empty() && !s.starts_with(PENDING)) {
            self.running.insert(id.to_owned(), now);
        }
    }

    /// Forget sessions no online machine reports as running, once past [`START_GRACE`], and
    /// starts still pending after [`PENDING_FOR`].
    fn prune(&mut self, reg: &Registry, now: Instant) {
        let live: BTreeSet<&str> = reg
            .machine_names()
            .filter(|m| reg.is_online(m, now))
            .filter_map(|m| reg.report_of(m))
            .flat_map(|r| &r.sessions)
            .filter(|s| matches!(s.state, SessionState::Working | SessionState::Blocked))
            .map(|s| s.session_id.as_str())
            .collect();
        self.running.retain(|id, at| {
            let age = now.saturating_duration_since(*at);
            (id.starts_with(PENDING) && age < PENDING_FOR)
                || age < START_GRACE
                || live.contains(id.as_str())
        });
    }

    /// Sessions counted as running.
    pub fn running(&self) -> usize {
        self.running.len()
    }
}

/// Why the server refuses to relay a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendRefusal {
    /// The target is on the sender's own machine.
    SelfTarget,
    /// One of the two machines doesn't serve the profile (or share sessions at all).
    Profile,
    /// The target machine takes no messages from other machines' sessions.
    Inbound,
    /// The target machine is offline or hasn't listed the session lately.
    UnknownTarget,
    /// The server hasn't seen the sending session in the caller's `peers` lately.
    UnknownSender,
    /// The line is over [`MAX_LINE`].
    TooBig,
    /// The line is not one JSON line with `msgV: 1`.
    BadLine,
}

impl SendRefusal {
    /// The HTTP status the send route answers with.
    pub fn status(self) -> u16 {
        match self {
            SendRefusal::SelfTarget | SendRefusal::Profile | SendRefusal::Inbound => 403,
            SendRefusal::UnknownTarget => 404,
            SendRefusal::UnknownSender => 409,
            SendRefusal::TooBig => 413,
            SendRefusal::BadLine => 400,
        }
    }
}

/// Shown to the sending session: no machine's hostname or socket path.
impl std::fmt::Display for SendRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SendRefusal::SelfTarget => {
                "that session is on this machine: message it directly, not through the fleet"
            }
            SendRefusal::Profile => {
                "the two machines do not both share sessions in this Claude Code profile"
            }
            SendRefusal::Inbound => {
                "the target machine does not take messages from other machines' sessions"
            }
            SendRefusal::UnknownTarget => {
                "the target session is not running (or its machine is offline)"
            }
            SendRefusal::UnknownSender => {
                "unknown sender: the fleet server has not seen the sending session yet"
            }
            SendRefusal::TooBig => "the message is too big (the limit is 1 MiB)",
            SendRefusal::BadLine => "the message is not a valid cross-session message",
        })
    }
}

/// Whether `caller` may send `req` at `now`.
pub fn validate_send(
    reg: &Registry,
    recent: &Recent,
    caller: &str,
    req: &SendBody,
    now: Instant,
) -> Result<(), SendRefusal> {
    if req.line.len() > MAX_LINE {
        return Err(SendRefusal::TooBig);
    }
    let one_line = !req.line.contains(['\n', '\r']);
    let msg_v = serde_json::from_str::<serde_json::Value>(&req.line)
        .ok()
        .and_then(|v| v.get("msgV").and_then(serde_json::Value::as_u64));
    if !one_line || msg_v != Some(1) {
        return Err(SendRefusal::BadLine);
    }
    if req.to_machine == caller {
        return Err(SendRefusal::SelfTarget);
    }
    let target = reg
        .report_of(&req.to_machine)
        .filter(|_| reg.is_online(&req.to_machine, now))
        .ok_or(SendRefusal::UnknownTarget)?;
    let from = reg
        .report_of(caller)
        .filter(|r| lists(r, capability::PEERS))
        .ok_or(SendRefusal::Profile)?;
    if !lists(target, capability::PEERS) || !lists(target, capability::PEERS_INBOUND) {
        return Err(SendRefusal::Inbound);
    }
    if !served(target).contains(req.profile.as_str())
        || !served(from).contains(req.profile.as_str())
    {
        return Err(SendRefusal::Profile);
    }
    if !recent.seen(&req.to_machine, &req.profile, &req.to_session, now) {
        return Err(SendRefusal::UnknownTarget);
    }
    if !recent.seen(caller, &req.profile, &req.from_session, now) {
        return Err(SendRefusal::UnknownSender);
    }
    Ok(())
}

/// Where `caller`'s `req` goes: `req.to_machine` when [`validate_send`] passes. When the
/// only refusal is that the target isn't seen there (offline, or not listing the session
/// lately), the session may have moved: if exactly one other online machine (not the caller's)
/// lists it lately and would pass every check, it goes there instead. Otherwise the refusal.
pub fn route_send(
    reg: &Registry,
    recent: &Recent,
    caller: &str,
    req: &SendBody,
    now: Instant,
) -> Result<String, SendRefusal> {
    match validate_send(reg, recent, caller, req, now) {
        Ok(()) => return Ok(req.to_machine.clone()),
        Err(SendRefusal::UnknownTarget) => {}
        Err(r) => return Err(r),
    }
    let mut moved = reg.machine_names().filter(|m| {
        m.as_str() != caller
            && m.as_str() != req.to_machine
            && recent.seen(m, &req.profile, &req.to_session, now)
            && reg.is_online(m, now)
    });
    let (Some(to), None) = (moved.next(), moved.next()) else {
        return Err(SendRefusal::UnknownTarget);
    };
    let rerouted = SendBody {
        to_machine: to.clone(),
        ..req.clone()
    };
    validate_send(reg, recent, caller, &rerouted, now)?;
    Ok(to.clone())
}

/// How the send route answers a target machine's delivery error (already [`scrub`]bed): the
/// status and the text for the sending session. The agent retries only the transient answers
/// (404 here), never a 504 (it may have been written: a retry could deliver twice) and never a
/// refusal (422: the same message fails the same way again).
pub fn deliver_failure(error: &str) -> (u16, String) {
    let e = error.trim();
    if e.contains("session is not running") {
        return (404, SendRefusal::UnknownTarget.to_string());
    }
    // "delivery unconfirmed", or an older agent's "the stand-in did not answer" or "the
    // stand-in exited" after it had the line.
    if e.contains("delivery unconfirmed")
        || e.contains("stand-in did not answer")
        || e.contains("stand-in exited")
    {
        return (
            504,
            "the target machine could not confirm the delivery; the message may still arrive"
                .into(),
        );
    }
    if e.is_empty() {
        return (
            422,
            "the target machine could not deliver the message".into(),
        );
    }
    (422, e.to_owned())
}

/// The sending session's name as `caller` reports it, else the first 8 chars of its id.
pub fn sender_name(reg: &Registry, caller: &str, req: &SendBody) -> String {
    reg.report_of(caller)
        .and_then(|r| {
            r.peers
                .iter()
                .find(|p| p.profile == req.profile && p.session_id == req.from_session)
        })
        .map(|p| p.name.trim())
        .filter(|n| !n.is_empty())
        .map_or_else(|| req.from_session.chars().take(8).collect(), str::to_owned)
}

/// An agent's delivery error as the sending session may see it: paths and socket addresses
/// replaced, at most 300 chars.
pub fn scrub(error: &str) -> String {
    let words: Vec<String> = error
        .split(' ')
        .map(|w| {
            if w.contains('/') || w.starts_with("uds:") {
                "<path>".to_owned()
            } else {
                w.to_owned()
            }
        })
        .collect();
    words.join(" ").chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{Command, ProfileInfo, QueuedCommand};

    const STALE: Duration = Duration::from_secs(15);
    const LINE: &str = r#"{"msgV":1,"type":"user"}"#;

    fn entry(profile: &str, session: &str, name: &str) -> PeerEntry {
        PeerEntry {
            profile: profile.into(),
            session_id: session.into(),
            name: name.into(),
            status: "idle".into(),
            ..PeerEntry::default()
        }
    }

    fn profiles(ids: &[&str]) -> Vec<ProfileInfo> {
        ids.iter()
            .map(|id| ProfileInfo {
                id: (*id).into(),
                ..ProfileInfo::default()
            })
            .collect()
    }

    fn machine(caps: &[&str], served: &[&str], peers: Vec<PeerEntry>) -> MachineReport {
        MachineReport {
            capabilities: caps.iter().map(|c| (*c).into()).collect(),
            profiles: profiles(served),
            peers,
            ..MachineReport::default()
        }
    }

    const BOTH: &[&str] = &[capability::PEERS, capability::PEERS_INBOUND];

    fn peers_cmds(cmds: &[QueuedCommand]) -> Vec<String> {
        cmds.iter()
            .filter_map(|q| match &q.command {
                Command::Peers { rev, .. } => Some(rev.clone()),
                _ => None,
            })
            .collect()
    }

    fn remote(machine: &str, profile: &str, session: &str) -> RemotePeer {
        RemotePeer {
            machine: machine.into(),
            entry: entry(profile, session, "x"),
        }
    }

    #[test]
    fn a_pending_start_expires_after_the_longest_start_wait() {
        let mut reg = Registry::new(Duration::from_secs(3 * 3600));
        let t0 = Instant::now();
        let mut s = Starts::default();
        for i in 0..MAX_RUNNING_STARTS {
            let m = format!("m{i}");
            reg.report(&m, machine(&[], &["p"], vec![]), t0);
            s.admit(&reg, &m, t0).unwrap();
        }
        reg.report("m9", machine(&[], &["p"], vec![]), t0);
        let before = t0 + PENDING_FOR - Duration::from_secs(1);
        assert_eq!(s.admit(&reg, "m9", before), Err(StartRefusal::Running));
        assert!(PENDING_FOR > crate::fleet::server::routes::CLONE_WAIT);
        let after = t0 + PENDING_FOR + Duration::from_secs(1);
        assert!(
            s.admit(&reg, "m9", after).is_ok(),
            "lost pending slots expire"
        );
        assert_eq!(s.running(), 1);
    }

    #[test]
    fn fleet_start_rate_and_running_caps() {
        use crate::fleet::proto::{SessionInfo, SessionState};
        let mut reg = Registry::new(Duration::from_secs(3 * 3600));
        let t0 = Instant::now();
        reg.report("laptop", machine(&[], &["p"], vec![]), t0);
        let mut s = Starts::default();
        // 3 a minute.
        for _ in 0..STARTS_PER_MINUTE {
            let k = s.admit(&reg, "laptop", t0).unwrap();
            s.started(&k, None, t0);
        }
        match s.admit(&reg, "laptop", t0 + Duration::from_secs(10)) {
            Err(StartRefusal::Rate(w)) => assert_eq!(w, Duration::from_secs(50)),
            other => panic!("{other:?}"),
        }
        assert!(s.admit(&reg, "mini-1", t0).is_ok(), "per machine");
        // 20 an hour: 3 more each minute until 20.
        let mut t = t0;
        let mut n = STARTS_PER_MINUTE;
        while n < STARTS_PER_HOUR {
            t += Duration::from_secs(61);
            let k = s.admit(&reg, "laptop", t).unwrap();
            s.started(&k, None, t);
            n += 1;
        }
        let late = t + Duration::from_secs(61);
        match s.admit(&reg, "laptop", late) {
            Err(StartRefusal::Rate(w)) => {
                assert_eq!(
                    w,
                    HOUR - late.duration_since(t0),
                    "until the oldest leaves the hour"
                )
            }
            other => panic!("{other:?}"),
        }
        assert!(s.admit(&reg, "laptop", t0 + HOUR).is_ok());

        // At most 8 running fleet-wide, counted from reports; finished ones free a slot.
        let mut reg = Registry::new(Duration::from_secs(3 * 3600));
        let mut s = Starts::default();
        let mut sessions = Vec::new();
        for i in 0..MAX_RUNNING_STARTS {
            let caller = format!("m{i}");
            reg.report(&caller, machine(&[], &["p"], vec![]), t0);
            let k = s.admit(&reg, &caller, t0).unwrap();
            let id = format!("s{i}");
            s.started(&k, Some(&id), t0);
            sessions.push(SessionInfo {
                session_id: id,
                state: SessionState::Working,
                ..SessionInfo::default()
            });
        }
        reg.report("m9", machine(&[], &["p"], vec![]), t0);
        assert_eq!(s.admit(&reg, "m9", t0), Err(StartRefusal::Running));
        // In flight: a pending start holds its slot.
        let mut held = Starts::default();
        let mut keys = Vec::new();
        for i in 0..MAX_RUNNING_STARTS {
            keys.push(held.admit(&reg, &format!("m{i}"), t0).unwrap());
        }
        assert_eq!(held.admit(&reg, "m9", t0), Err(StartRefusal::Running));
        held.started(&keys[0], None, t0);
        assert!(
            held.admit(&reg, "m9", t0).is_ok(),
            "a failed start frees its slot"
        );
        // Past the grace, only sessions a report lists as running count.
        let later = t0 + START_GRACE + Duration::from_secs(1);
        let mut rep = machine(&[], &["p"], vec![]);
        rep.sessions = sessions.clone();
        rep.sessions[0].state = SessionState::Done;
        reg.report("m0", rep, later);
        for i in 1..=MAX_RUNNING_STARTS {
            reg.report(&format!("m{i}"), machine(&[], &["p"], vec![]), later);
        }
        assert!(s.admit(&reg, "m9", later).is_ok(), "s0 is done: 7 running");
        assert_eq!(s.running(), MAX_RUNNING_STARTS);
        assert_eq!(s.admit(&reg, "m8", later), Err(StartRefusal::Running));
    }

    #[test]
    fn snapshot_excludes_own_machine_other_profiles_and_offline() {
        let mut reg = Registry::new(STALE);
        let t0 = Instant::now();
        reg.report(
            "mini-2",
            machine(BOTH, &["personal"], vec![entry("personal", "s-old", "old")]),
            t0,
        );
        let t1 = t0 + Duration::from_secs(20);
        reg.report(
            "laptop",
            machine(
                BOTH,
                &["personal"],
                vec![entry("personal", "s-mine", "mine")],
            ),
            t1,
        );
        reg.report(
            "mini-1",
            machine(
                BOTH,
                &["personal", "work"],
                vec![
                    entry("personal", "s-a", "api"),
                    entry("work", "s-w", "work"),
                    entry("other", "s-o", "other"),
                ],
            ),
            t1,
        );
        // A machine without the capability is never in a snapshot.
        reg.report(
            "mini-3",
            machine(&[], &["personal"], vec![entry("personal", "s-x", "x")]),
            t1,
        );
        let snap = snapshot_for(&reg, "laptop", t1);
        let ids: Vec<(&str, &str)> = snap
            .iter()
            .map(|p| (p.machine.as_str(), p.entry.session_id.as_str()))
            .collect();
        assert_eq!(
            ids,
            [("mini-1", "s-a")],
            "not own, not work/other, not offline"
        );
        let theirs = snapshot_for(&reg, "mini-1", t1);
        assert_eq!(theirs.len(), 1);
        assert_eq!(theirs[0].machine, "laptop");
        assert_eq!(theirs[0].entry.name, "mine");
    }

    #[test]
    fn rev_is_stable_across_order_and_server_restart() {
        let a = vec![remote("mini-1", "p", "s1"), remote("laptop", "p", "s2")];
        let b = vec![remote("laptop", "p", "s2"), remote("mini-1", "p", "s1")];
        assert_eq!(rev_of(&a), rev_of(&b));
        assert_eq!(rev_of(&a).len(), 16);
        assert!(rev_of(&a).chars().all(|c| c.is_ascii_hexdigit()));
        // Content only: a fixed value, the same in every process.
        assert_eq!(rev_of(&[]), rev_of(&[]));
        let fixed = rev_of(&[remote("mini-1", "p", "s1")]);
        assert_eq!(fixed, {
            let json = serde_json::to_vec(&vec![remote("mini-1", "p", "s1")]).unwrap();
            hex::encode(sha2::Sha256::digest(&json))[..16].to_owned()
        });
        let mut c = a.clone();
        c[0].entry.status = "busy".into();
        assert_ne!(rev_of(&a), rev_of(&c), "a status change is a new rev");
    }

    #[test]
    fn peers_is_coalesced_in_queue_and_in_flight() {
        let mut reg = Registry::new(STALE);
        let now = Instant::now();
        reg.report("mini-1", machine(BOTH, &["p"], vec![]), now);
        reg.enqueue_peers("mini-1", "r1".into(), vec![], now);
        assert_eq!(peers_cmds(&reg.deliver("mini-1")), ["r1"], "r1 in flight");
        reg.enqueue_peers("mini-1", "r2".into(), vec![], now);
        assert_eq!(
            peers_cmds(&reg.deliver("mini-1")),
            ["r2"],
            "the in-flight r1 is not handed out again"
        );
        reg.enqueue_peers("mini-1", "r3".into(), vec![], now);
        reg.enqueue_peers("mini-1", "r4".into(), vec![], now);
        assert_eq!(
            peers_cmds(&reg.deliver("mini-1")),
            ["r4"],
            "only the newest"
        );
        assert_eq!(reg.peers_sent("mini-1"), Some("r4"));
    }

    #[test]
    fn a_report_pushes_the_other_machines_their_new_snapshot_once() {
        let mut reg = Registry::new(STALE);
        let now = Instant::now();
        reg.report("laptop", machine(BOTH, &["p"], vec![]), now);
        assert!(reg.deliver("laptop").is_empty(), "nothing to show yet");
        reg.report(
            "mini-1",
            machine(BOTH, &["p"], vec![entry("p", "s1", "a")]),
            now,
        );
        let sent = reg.deliver("laptop");
        let rev = rev_of(&[RemotePeer {
            machine: "mini-1".into(),
            entry: entry("p", "s1", "a"),
        }]);
        assert_eq!(peers_cmds(&sent), vec![rev.clone()]);
        reg.ack("laptop", &[sent[0].id.clone()]);
        // Another report before the laptop applied it: not queued again.
        reg.report(
            "mini-1",
            machine(BOTH, &["p"], vec![entry("p", "s1", "a")]),
            now,
        );
        assert!(reg.deliver("laptop").is_empty());
        // The laptop applied it: nothing either.
        let mut applied = machine(BOTH, &["p"], vec![]);
        applied.peers_rev = Some(rev);
        reg.report("laptop", applied, now);
        assert!(reg.deliver("laptop").is_empty());
        // mini-1 sees nothing of the laptop's (which exports nothing): nothing to send.
        assert!(peers_cmds(&reg.deliver("mini-1")).is_empty());
    }

    #[test]
    fn report_with_stale_rev_gets_peers_again() {
        let mut reg = Registry::new(STALE);
        let now = Instant::now();
        reg.report(
            "mini-1",
            machine(BOTH, &["p"], vec![entry("p", "s1", "a")]),
            now,
        );
        reg.report("laptop", machine(BOTH, &["p"], vec![]), now);
        let sent = reg.deliver("laptop");
        let rev = peers_cmds(&sent)[0].clone();
        reg.ack("laptop", &[sent[0].id.clone()]);
        let mut applied = machine(BOTH, &["p"], vec![]);
        applied.peers_rev = Some(rev.clone());
        reg.report("laptop", applied, now);
        assert!(reg.deliver("laptop").is_empty());
        // The agent restarted: no rev applied. It gets the snapshot again, every time (at
        // most once per RESEND_RESTARTED).
        let now = now + RESEND_RESTARTED;
        reg.report("laptop", machine(BOTH, &["p"], vec![]), now);
        assert_eq!(peers_cmds(&reg.deliver("laptop")), vec![rev.clone()]);
        let now = now + RESEND_RESTARTED;
        reg.report("laptop", machine(BOTH, &["p"], vec![]), now);
        assert_eq!(peers_cmds(&reg.deliver("laptop")), vec![rev.clone()]);
        // A report with an old rev (not the one last queued) gets it again too.
        reg.report("mini-1", machine(BOTH, &["p"], vec![]), now);
        let empty = rev_of(&[]);
        assert_eq!(peers_cmds(&reg.deliver("laptop")), vec![empty.clone()]);
        reg.report(
            "mini-1",
            machine(BOTH, &["p"], vec![entry("p", "s1", "a")]),
            now,
        );
        assert_eq!(peers_cmds(&reg.deliver("laptop")), [rev]);
    }

    #[test]
    fn a_machine_going_offline_leaves_the_others_snapshots() {
        let mut reg = Registry::new(STALE);
        let t0 = Instant::now();
        reg.report(
            "mini-1",
            machine(BOTH, &["p"], vec![entry("p", "s1", "a")]),
            t0,
        );
        let t1 = t0 + Duration::from_secs(10);
        reg.report("laptop", machine(BOTH, &["p"], vec![]), t1);
        let sent = reg.deliver("laptop");
        assert_eq!(peers_cmds(&sent).len(), 1);
        reg.ack("laptop", &[sent[0].id.clone()]);
        reg.sweep_peers(t1);
        assert!(reg.deliver("laptop").is_empty(), "nothing changed");
        let t2 = t0 + Duration::from_secs(16);
        reg.touch("laptop", t2);
        reg.sweep_peers(t2);
        assert_eq!(peers_cmds(&reg.deliver("laptop")), [rev_of(&[])]);
    }

    #[test]
    fn a_snapshot_an_agent_missed_is_sent_again_after_30s_not_before() {
        let mut reg = Registry::new(Duration::from_secs(3600));
        let t0 = Instant::now();
        reg.report(
            "mini-1",
            machine(BOTH, &["p"], vec![entry("p", "s1", "a")]),
            t0,
        );
        let mut old = machine(BOTH, &["p"], vec![]);
        old.peers_rev = Some("old".into());
        reg.report("laptop", old.clone(), t0);
        let rev = peers_cmds(&reg.deliver("laptop"))[0].clone();
        // Handed out until given up, never acked or applied.
        for _ in 1..crate::fleet::server::registry::MAX_DELIVERIES {
            reg.deliver("laptop");
        }
        assert!(reg.deliver("laptop").is_empty(), "given up");
        reg.report("laptop", old.clone(), t0 + Duration::from_secs(29));
        assert!(reg.deliver("laptop").is_empty(), "not before 30 s");
        reg.report("laptop", old.clone(), t0 + Duration::from_secs(30));
        assert_eq!(peers_cmds(&reg.deliver("laptop")), vec![rev.clone()]);
        // Another machine's report doesn't re-send it: only the stale machine's own does.
        reg.report(
            "mini-1",
            machine(BOTH, &["p"], vec![entry("p", "s1", "a")]),
            t0 + Duration::from_secs(70),
        );
        let again = reg.deliver("laptop");
        assert_eq!(
            peers_cmds(&again),
            vec![rev],
            "the in-flight copy, handed out again"
        );
    }

    #[test]
    fn a_restarted_agent_is_not_sent_the_same_snapshot_twice_within_5s() {
        let mut reg = Registry::new(Duration::from_secs(3600));
        let t0 = Instant::now();
        reg.report(
            "mini-1",
            machine(BOTH, &["p"], vec![entry("p", "s1", "a")]),
            t0,
        );
        reg.report("laptop", machine(BOTH, &["p"], vec![]), t0);
        let first = reg.deliver("laptop");
        assert_eq!(peers_cmds(&first).len(), 1);
        reg.ack("laptop", &[first[0].id.clone()]);
        reg.report(
            "laptop",
            machine(BOTH, &["p"], vec![]),
            t0 + Duration::from_secs(4),
        );
        assert!(reg.deliver("laptop").is_empty(), "damped");
        reg.report(
            "laptop",
            machine(BOTH, &["p"], vec![]),
            t0 + Duration::from_secs(5),
        );
        assert_eq!(peers_cmds(&reg.deliver("laptop")).len(), 1);
    }

    #[test]
    fn a_snapshot_leaves_out_entries_in_profiles_their_machine_does_not_serve() {
        let mut reg = Registry::new(STALE);
        let now = Instant::now();
        reg.report("laptop", machine(BOTH, &["p", "q"], vec![]), now);
        reg.report(
            "mini-1",
            machine(
                BOTH,
                &["p"],
                vec![entry("p", "s1", "a"), entry("q", "s2", "b")],
            ),
            now,
        );
        let snap = snapshot_for(&reg, "laptop", now);
        let ids: Vec<&str> = snap.iter().map(|p| p.entry.session_id.as_str()).collect();
        assert_eq!(ids, ["s1"]);
    }

    fn send_body(to: &str, to_session: &str, from_session: &str) -> SendBody {
        SendBody {
            profile: "p".into(),
            to_machine: to.into(),
            to_session: to_session.into(),
            from_session: from_session.into(),
            line: LINE.into(),
        }
    }

    #[test]
    fn send_refusals() {
        let mut reg = Registry::new(STALE);
        let now = Instant::now();
        reg.report(
            "laptop",
            machine(BOTH, &["p"], vec![entry("p", "s-me", "me")]),
            now,
        );
        reg.report(
            "mini-1",
            machine(BOTH, &["p"], vec![entry("p", "s-t", "t")]),
            now,
        );
        reg.report(
            "mini-2",
            machine(&[capability::PEERS], &["p"], vec![entry("p", "s-2", "t")]),
            now,
        );
        reg.report(
            "mini-3",
            machine(BOTH, &["q"], vec![entry("q", "s-3", "t")]),
            now,
        );
        let check =
            |reg: &Registry, b: &SendBody| validate_send(reg, reg.recent(), "laptop", b, now);
        let ok = send_body("mini-1", "s-t", "s-me");
        assert_eq!(check(&reg, &ok), Ok(()));
        assert_eq!(
            check(&reg, &send_body("laptop", "s-me", "s-me")),
            Err(SendRefusal::SelfTarget)
        );
        let mut other = send_body("mini-3", "s-3", "s-me");
        assert_eq!(check(&reg, &other), Err(SendRefusal::Profile));
        other.profile = "q".into();
        assert_eq!(
            check(&reg, &other),
            Err(SendRefusal::Profile),
            "laptop lacks q"
        );
        assert_eq!(
            check(&reg, &send_body("mini-2", "s-2", "s-me")),
            Err(SendRefusal::Inbound)
        );
        assert_eq!(
            check(&reg, &send_body("mini-1", "s-gone", "s-me")),
            Err(SendRefusal::UnknownTarget)
        );
        assert_eq!(
            check(&reg, &send_body("mini-9", "s-t", "s-me")),
            Err(SendRefusal::UnknownTarget)
        );
        assert_eq!(
            check(&reg, &send_body("mini-1", "s-t", "s-new")),
            Err(SendRefusal::UnknownSender)
        );
        let mut big = ok.clone();
        big.line = format!(r#"{{"msgV":1,"pad":"{}"}}"#, "x".repeat(MAX_LINE));
        assert_eq!(check(&reg, &big), Err(SendRefusal::TooBig));
        for line in [
            "not json",
            r#"{"msgV":2}"#,
            "{\"msgV\":1,\n\"type\":\"user\"}",
        ] {
            let mut bad = ok.clone();
            bad.line = line.into();
            assert_eq!(check(&reg, &bad), Err(SendRefusal::BadLine), "{line}");
        }
        // Statuses and texts as the agent reads them.
        assert_eq!(SendRefusal::UnknownSender.status(), 409);
        assert!(SendRefusal::UnknownSender
            .to_string()
            .contains("unknown sender"));
        for r in [
            SendRefusal::SelfTarget,
            SendRefusal::Profile,
            SendRefusal::Inbound,
        ] {
            assert_eq!(r.status(), 403);
        }
        assert_eq!(SendRefusal::UnknownTarget.status(), 404);
        assert_eq!(SendRefusal::TooBig.status(), 413);
        assert_eq!(SendRefusal::BadLine.status(), 400);
    }

    #[test]
    fn a_send_follows_a_moved_session_to_its_one_new_machine() {
        let mut reg = Registry::new(STALE);
        let t0 = Instant::now();
        reg.report(
            "laptop",
            machine(BOTH, &["p"], vec![entry("p", "s-me", "me")]),
            t0,
        );
        reg.report(
            "mini-1",
            machine(BOTH, &["p"], vec![entry("p", "s-t", "t")]),
            t0,
        );
        reg.report("mini-2", machine(BOTH, &["p"], vec![]), t0);
        let route =
            |reg: &Registry, b: &SendBody, now| route_send(reg, reg.recent(), "laptop", b, now);
        let b = send_body("mini-1", "s-t", "s-me");
        assert_eq!(route(&reg, &b, t0), Ok("mini-1".into()));

        // s-t moves to mini-2; mini-1 stops listing it and the server forgets it there.
        let t1 = t0 + RECENT_FOR + Duration::from_secs(1);
        reg.report(
            "laptop",
            machine(BOTH, &["p"], vec![entry("p", "s-me", "me")]),
            t1,
        );
        reg.report("mini-1", machine(BOTH, &["p"], vec![]), t1);
        reg.report(
            "mini-2",
            machine(BOTH, &["p"], vec![entry("p", "s-t", "t")]),
            t1,
        );
        assert_eq!(route(&reg, &b, t1), Ok("mini-2".into()), "followed");
        // Also when the machine it was on is gone.
        let gone = send_body("mini-9", "s-t", "s-me");
        assert_eq!(route(&reg, &gone, t1), Ok("mini-2".into()));
        // Other refusals stay: a send to the sender's own machine, an unknown sender.
        assert_eq!(
            route(&reg, &send_body("laptop", "s-t", "s-me"), t1),
            Err(SendRefusal::SelfTarget)
        );
        assert_eq!(
            route(&reg, &send_body("mini-1", "s-t", "s-new"), t1),
            Err(SendRefusal::UnknownSender)
        );

        // Seen on two other machines: ambiguous, refused.
        reg.report(
            "mini-3",
            machine(BOTH, &["p"], vec![entry("p", "s-t", "t")]),
            t1,
        );
        assert_eq!(route(&reg, &b, t1), Err(SendRefusal::UnknownTarget));
        reg.report("mini-3", machine(BOTH, &["p"], vec![]), t1);
        let t2 = t1 + RECENT_FOR + Duration::from_secs(1);
        for m in ["mini-1", "mini-3"] {
            reg.report(m, machine(BOTH, &["p"], vec![]), t2);
        }
        reg.report(
            "laptop",
            machine(BOTH, &["p"], vec![entry("p", "s-me", "me")]),
            t2,
        );

        // The new machine takes no inbound messages: refused, not delivered there.
        reg.report(
            "mini-2",
            machine(&[capability::PEERS], &["p"], vec![entry("p", "s-t", "t")]),
            t2,
        );
        assert_eq!(route(&reg, &b, t2), Err(SendRefusal::Inbound));
        // Or doesn't serve the profile.
        reg.report(
            "mini-2",
            machine(BOTH, &["q"], vec![entry("p", "s-t", "t")]),
            t2,
        );
        assert_eq!(route(&reg, &b, t2), Err(SendRefusal::Profile));
        // Moved to the sender's own machine: never re-routed there.
        let t3 = t2 + RECENT_FOR + Duration::from_secs(1);
        reg.report("mini-2", machine(BOTH, &["p"], vec![]), t3);
        reg.report(
            "laptop",
            machine(
                BOTH,
                &["p"],
                vec![entry("p", "s-me", "me"), entry("p", "s-t", "t")],
            ),
            t3,
        );
        assert_eq!(route(&reg, &b, t3), Err(SendRefusal::UnknownTarget));
    }

    #[test]
    fn delivery_errors_answer_retry_only_when_transient() {
        assert_eq!(
            deliver_failure("session is not running"),
            (404, SendRefusal::UnknownTarget.to_string())
        );
        for ambiguous in [
            "delivery unconfirmed: the stand-in did not answer; it may still arrive",
            "delivery failed: the stand-in did not answer",
            "delivery failed: the stand-in exited",
        ] {
            assert_eq!(deliver_failure(ambiguous).0, 504, "{ambiguous}");
        }
        for refusal in [
            "refused: hop 2 (only direct messages are delivered)",
            "refused: that profile is not served with peers on here",
            "refused: unknown format",
            "no stand-in for the sender (too many stand-ins)",
            "no stand-in for the sender (that session id is a local session)",
            "delivery failed: connect <path> refused",
            "delivery failed: the stand-in was gone",
        ] {
            assert_eq!(deliver_failure(refusal), (422, refusal.to_owned()));
        }
        assert_eq!(deliver_failure(" ").0, 422);
    }

    #[test]
    fn a_report_without_profiles_serves_its_peers_profiles() {
        let mut reg = Registry::new(STALE);
        let now = Instant::now();
        reg.report(
            "laptop",
            machine(BOTH, &[], vec![entry("p", "s-me", "me")]),
            now,
        );
        reg.report(
            "mini-1",
            machine(BOTH, &[], vec![entry("p", "s-t", "t")]),
            now,
        );
        let b = send_body("mini-1", "s-t", "s-me");
        assert_eq!(validate_send(&reg, reg.recent(), "laptop", &b, now), Ok(()));
        assert_eq!(snapshot_for(&reg, "laptop", now).len(), 1);
    }

    #[test]
    fn recent_memory_accepts_a_target_gone_for_29s_not_31s() {
        let mut recent = Recent::default();
        let t0 = Instant::now();
        recent.note("mini-1", &[entry("p", "s1", "a")], t0);
        let t1 = t0 + Duration::from_secs(5);
        recent.note("mini-1", &[], t1);
        assert!(recent.seen("mini-1", "p", "s1", t0 + Duration::from_secs(29)));
        assert!(!recent.seen("mini-1", "p", "s1", t0 + Duration::from_secs(31)));
        assert!(!recent.seen("mini-1", "q", "s1", t1), "per profile");
        assert!(!recent.seen("laptop", "p", "s1", t1), "per machine");
    }

    #[test]
    fn rate_limit_allows_a_burst_then_refills() {
        let mut rl = RateLimit::default();
        let now = Instant::now();
        for _ in 0..SEND_BURST {
            assert_eq!(rl.take("laptop", now), Ok(()));
        }
        let wait = rl.take("laptop", now).unwrap_err();
        assert!(wait > Duration::ZERO && wait <= Duration::from_millis(500));
        assert_eq!(rl.take("mini-1", now), Ok(()), "per machine");
        assert_eq!(rl.take("laptop", now + Duration::from_millis(500)), Ok(()));
        assert!(rl.take("laptop", now + Duration::from_millis(500)).is_err());
    }

    #[test]
    fn the_sender_name_falls_back_to_the_id_and_errors_lose_paths() {
        let mut reg = Registry::new(STALE);
        let now = Instant::now();
        reg.report(
            "laptop",
            machine(
                BOTH,
                &["p"],
                vec![entry("p", "s-named", "api"), entry("p", "0123456789ab", "")],
            ),
            now,
        );
        let mut b = send_body("mini-1", "s-t", "s-named");
        assert_eq!(sender_name(&reg, "laptop", &b), "api");
        b.from_session = "0123456789ab".into();
        assert_eq!(sender_name(&reg, "laptop", &b), "01234567");
        assert_eq!(
            scrub("delivery failed: connect /tmp/cc-socks/1.sock refused"),
            "delivery failed: connect <path> refused"
        );
    }
}
