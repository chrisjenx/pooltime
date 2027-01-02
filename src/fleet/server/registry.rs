//! The server's in-memory view of the fleet: each machine's last report, its command queue and the
//! commands awaiting a result. Agents repopulate it within seconds; only the machines' last known
//! sessions are kept across restarts ([`Known`]), so a machine that is offline then is still listed
//! with them.
//!
//! A machine that goes offline keeps its sessions listed in [`Snapshot::offline_sessions`] for
//! [`OFFLINE_KEEP`], until its next report: a poll for commands brings none back
//! ([`Registry::touch`]). Once it is back, those it does not list again stay there (reconnecting) for
//! [`RECONNECT_GRACE`] while its agent restores them, then go.
//!
//! Delivery to an agent that acks ([`Registry::deliver`]) is at least once: a command handed out
//! stays in flight, and every later poll hands it out again until the agent acks it, answers it,
//! or it has gone out [`MAX_DELIVERIES`] times. The agent drops ids it has already seen, so a
//! command still runs once. An agent that does not ack ([`Registry::take_commands`]) gets each
//! command once.
//!
//! A dispatch's answer carries the new session's row; it is listed at once, before the machine's
//! next report, for up to [`PROVISIONAL_FOR`] or until a report lists it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, Notify};

use super::covers;
use super::needs_you::AGENTS;
use super::peers::Recent;
use super::placement::{self, Candidate, PlacementError, Weights};
use super::push::watch::info_busy;
use super::told_news::{Doing, Told};
use crate::fleet::list::listed::Listed;
use crate::fleet::proto::{
    capability, server_capability, ActivityKind, AlertsWith, Automated, Command, CommandResult,
    FlagSource, FleetSession, Job, MachineInfo, MachineReport, Moving, NeedsYou, PeerEntry,
    Placement, QueuedCommand, SessionInfo, ShellWait, Snapshot, StartOn, With,
};

/// Times one command is handed out to an agent that never acks it before the server stops
/// trying (its caller then times out). An agent acks on its next poll, so a working one needs
/// two at most; the cap only keeps a broken one from polling in a tight loop.
pub const MAX_DELIVERIES: u32 = 5;

/// How long a new session from a dispatch's answer is listed without the machine's report
/// listing it. Reports follow within a second or two; one that still lacks it after this (the
/// session ended and was removed at once) has the last word. No longer than a view hides a
/// removed session (20 s), so a removal never shows the row again.
pub const PROVISIONAL_FOR: Duration = Duration::from_secs(20);

/// Placement reasons kept for sessions' rows (the newest).
const MAX_PLACEMENTS: usize = 500;

/// How long the sessions of a machine that went offline stay listed (and kept across server
/// restarts): a week, so a machine off over a long weekend comes back to its rows.
pub const OFFLINE_KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Once a machine is back, how long a session it had before going offline, and has not listed
/// again, stays listed as reconnecting: its agent restores sessions over its first reports.
pub const RECONNECT_GRACE: Duration = Duration::from_secs(120);

struct InFlight {
    command: QueuedCommand,
    deliveries: u32,
}

struct Entry {
    report: MachineReport,
    /// When it sent `report`. A poll for commands says nothing of its sessions.
    reported_at: Instant,
    /// When it last reported, or polled while online.
    last_seen: Instant,
    queue: VecDeque<QueuedCommand>,
    /// Handed out to an acking agent, not yet acked or answered.
    in_flight: Vec<InFlight>,
    notify: Arc<Notify>,
    /// When this machine began its current unbroken run of reporting each session id; a run
    /// breaks when the id leaves its report or the machine goes offline.
    claimed: HashMap<String, Instant>,
    /// New sessions from dispatch answers that no report has listed yet, with when they came.
    provisional: Vec<(SessionInfo, Instant)>,
    /// Sessions dispatched here that no report has listed yet: placement counts their weight,
    /// so a burst of dispatches spreads out. Each goes when a report lists the session its
    /// dispatch started, the dispatch fails, or [`PROVISIONAL_FOR`] after its answer (one that
    /// clones a repo first takes minutes to answer).
    placed: Vec<Placed>,
    /// The rev of the last [`Command::Peers`] queued for this machine since it came online, and
    /// when.
    peers_sent: Option<(String, Instant)>,
    /// When it was last heard from (Unix ms), for "offline since".
    seen_ms: u64,
    /// Offline time before `last_seen` could count it: a machine restored from [`Known`] was
    /// last heard from this long before the server started.
    unheard_before: Duration,
    /// Restored from [`Known`] and not heard from since: offline whatever `last_seen` says.
    restored: bool,
    /// Sessions it had before it last went offline that it has not listed again since it came
    /// back, and when it was last heard from before that (Unix ms).
    carry: Vec<SessionInfo>,
    carry_since_ms: u64,
    /// When it came back from offline, for [`RECONNECT_GRACE`].
    back_at: Option<Instant>,
}

/// A dispatch [`Registry::enqueue_placed`] queued, until its session shows up in a report.
#[derive(Debug)]
struct Placed {
    /// The dispatch command's id.
    command: String,
    /// The session its result named, once it answered.
    session: Option<String>,
    weight: f64,
    at: Instant,
}

impl Entry {
    fn new(report: MachineReport, now: Instant) -> Entry {
        Entry {
            report,
            reported_at: now,
            last_seen: now,
            queue: VecDeque::new(),
            in_flight: Vec::new(),
            notify: Arc::new(Notify::new()),
            claimed: HashMap::new(),
            provisional: Vec::new(),
            placed: Vec::new(),
            peers_sent: None,
            seen_ms: crate::util::unix_ms(std::time::SystemTime::now()),
            unheard_before: Duration::ZERO,
            restored: false,
            carry: Vec::new(),
            carry_since_ms: 0,
            back_at: None,
        }
    }

    /// How long since it was last heard from.
    fn unheard(&self, now: Instant) -> Duration {
        self.unheard_before + now.saturating_duration_since(self.last_seen)
    }

    /// Back from offline: what it listed before is carried until a report lists it again or
    /// [`RECONNECT_GRACE`] passes (shown as reconnecting once a report leaves it out).
    fn came_back(&mut self, now: Instant) {
        for s in &self.report.sessions {
            if !self.carry.iter().any(|c| c.session_id == s.session_id) {
                self.carry.push(s.clone());
            }
        }
        self.carry_since_ms = self.seen_ms;
        self.back_at = Some(now);
        self.restored = false;
        self.unheard_before = Duration::ZERO;
    }

    /// The carried sessions still shown at `now`: until the grace is over.
    fn carrying(&self, now: Instant) -> bool {
        !self.carry.is_empty()
            && self
                .back_at
                .is_some_and(|t| now.saturating_duration_since(t) < RECONNECT_GRACE)
    }

    /// Carry over each still-reported id's claim time; new ids (all of them after an offline gap)
    /// are claimed `now`.
    fn reclaim(&mut self, fresh: bool, now: Instant) {
        let old = if fresh {
            HashMap::new()
        } else {
            std::mem::take(&mut self.claimed)
        };
        self.claimed = self
            .report
            .sessions
            .iter()
            .map(|s| {
                let at = old.get(&s.session_id).copied().unwrap_or(now);
                (s.session_id.clone(), at)
            })
            .collect();
    }
}

struct Pending {
    machine: String,
    tx: oneshot::Sender<CommandResult>,
    /// A dispatch, whose answer may list the new session.
    starts: bool,
    /// The session a stop or remove ends: done, its row from a dispatch's answer goes.
    ends: Option<String>,
    /// That session, for a remove.
    removes: Option<String>,
}

/// Why a tunnel to a machine's port is refused.
#[derive(Debug, PartialEq, Eq)]
pub enum TunnelRefusal {
    UnknownMachine(String),
    Offline(String),
    /// The machine's agent doesn't open tunnels (older, or `[tunnel] enabled = false`).
    NoTunnels(String),
    /// The machine's agent doesn't open attach streams (older, or `[attach] enabled = false`).
    NoAttach(String),
    /// `any_port` asked of a machine that doesn't allow it.
    NoAnyPort(String),
    /// No session on the machine lists the port.
    NotOwned(String, u16),
    /// The machine's agent doesn't take shells (older, or `[shell] enabled = false`).
    NoShell(String),
    /// The machine asking for a shell doesn't list `ssh` itself.
    AskerNoShell(String),
    /// The machine's `[shell] allow_from` doesn't name the asker.
    ShellNotAllowed(String, String),
}

impl std::fmt::Display for TunnelRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TunnelRefusal::UnknownMachine(m) => write!(f, "no machine {m}"),
            TunnelRefusal::Offline(m) => write!(f, "machine {m} is offline"),
            TunnelRefusal::NoTunnels(m) => write!(f, "machine {m} does not open port tunnels"),
            TunnelRefusal::NoAttach(m) => write!(f, "machine {m} does not open sessions"),
            TunnelRefusal::NoAnyPort(m) => write!(
                f,
                "machine {m} only opens ports its sessions listen on ([tunnel] any_port is off)"
            ),
            TunnelRefusal::NotOwned(m, p) => {
                write!(f, "no session on {m} listens on port {p}")
            }
            TunnelRefusal::NoShell(m) => write!(
                f,
                "machine {m} does not take shells through the fleet server (its pooltime is \
                 older, or [shell] enabled = false there)"
            ),
            TunnelRefusal::AskerNoShell(m) => write!(
                f,
                "this machine ({m}) does not list ssh (its agent is older or not running, or \
                 [shell] enabled = false here)"
            ),
            TunnelRefusal::ShellNotAllowed(m, from) => write!(
                f,
                "machine {m} takes shells only from the machines in its [shell] allow_from, \
                 and {from} is not one"
            ),
        }
    }
}

/// What a session's rows show of its moves ([`super::moves::MoveStore::overlay`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MoveOverlay {
    /// The machine that holds the session since a committed move, whatever others report.
    pub holder: Option<String>,
    /// The move under way.
    pub moving: Option<Moving>,
    /// Where its last committed move came from, for the holder's row.
    pub moved_from: Option<String>,
    /// Whether the holder has it yet.
    pub arrival: Arrival,
}

/// Where a session the owner removed while it couldn't be reached is now.
#[derive(Debug, PartialEq)]
pub enum Whereabouts<'a> {
    /// Listed by the online machine that holds it.
    On(&'a str, &'a SessionInfo),
    /// Its machine is away, or a move has not started it on its new one.
    Away,
    /// Its machine is there and doesn't list it.
    Gone,
}

/// Whether a moved session is on the machine it moved to. Until it is, the copy another machine
/// still lists stands in for its row; after that such a copy (kept there because its cleanup gave
/// up) never does, or a session removed where it lives would come back as a row nobody can open
/// or remove.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Arrival {
    /// It doesn't run there yet.
    #[default]
    Awaited,
    /// It ran there a moment ago ([`super::moves::ARRIVING`]): that machine's next report lists it.
    Arriving,
    /// It ran there: it is listed, or gone.
    Arrived,
}

#[derive(Debug, PartialEq, Eq)]
pub enum EnqueueError {
    Offline(String),
    Unsupported(String),
}

impl std::fmt::Display for EnqueueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnqueueError::Offline(m) => write!(f, "machine {m} is offline"),
            EnqueueError::Unsupported(m) => {
                write!(f, "machine {m}'s agent does not support this command")
            }
        }
    }
}

pub struct Registry {
    machines: BTreeMap<String, Entry>,
    pending: HashMap<String, Pending>,
    /// Random per start, in every command id, so an agent that remembers ids from before a
    /// restart never mistakes a new command for one it has run.
    boot: String,
    next_id: u64,
    round_robin: usize,
    stale_after: Duration,
    /// Bumped by every change a snapshot can show (a report or a heartbeat).
    version: u64,
    cached: Option<CachedSnapshot>,
    /// What this server can do, for [`Snapshot::server_capabilities`].
    server_capabilities: Vec<String>,
    /// Project weights placement uses (`[fleet.weights]`).
    weights: Weights,
    /// Where a session that names no machine goes (`[fleet] start_on`).
    start_on: StartOn,
    /// Why each session the server started lately went where it did, by session id.
    placements: HashMap<String, (Placement, Instant)>,
    /// The sessions tagged automated, by session id.
    automated: HashMap<String, Automated>,
    /// The sessions of assistants that are paused, by session id ([`Registry::set_paused`]).
    paused: HashSet<String>,
    /// Whose alert tells of what a session waits for, by session id ([`Registry::set_alerts`]).
    alerts: HashMap<String, AlertsWith>,
    /// The sessions of assistants that were stopped ([`Registry::set_alerts`]).
    let_go: HashSet<String>,
    /// What sessions need that stands on an assistant's list, and whose that is ([`Registry::set_listed`]).
    listed: HashMap<String, Vec<(Listed, With)>>,
    /// The flags agents raised for their sessions, by session id.
    needs_you: HashMap<String, NeedsYou>,
    /// What the sessions told their owner, by session id.
    news: HashMap<String, Told>,
    /// When words that are not their owner's last went to the sessions as if typed there
    /// ([`Registry::passed_on`]).
    passed_on: HashMap<String, u64>,
    /// What sessions are for, by their ids ([`SessionInfo::job`]).
    jobs: HashMap<String, Job>,
    /// Those whose news is another than was last written down ([`Registry::news_changed`]).
    news_changed: HashSet<String>,
    /// The shells whose flags the owner dismissed, by session id.
    dismissed_shells: HashMap<String, HashSet<String>>,
    /// The flags the owner was told of, by session id: shell ids, and [`AGENTS`].
    told_flags: HashMap<String, HashSet<String>>,
    /// The shells whose flags are not pushed before a moment, by session id
    /// ([`NeedsYou::not_before`]). Not kept over a restart: they go a little early then.
    delayed_shells: HashMap<String, (HashSet<String>, Instant)>,
    /// The shell whose flag a session showed at its machine's last report, by session id: only
    /// that one's goes on showing once the shell has ended.
    shown_shells: HashMap<String, String>,
    /// The dialogs open in sessions, by session id.
    dialogs: HashMap<String, OpenDialog>,
    /// What sessions wait for an answer to, by session id.
    asking: HashMap<String, Asked>,
    /// The fleet's order of pinned sessions ([`super::pin_order`]).
    pin_order: Vec<String>,
    /// Sessions' moves, by session id.
    moves: HashMap<String, MoveOverlay>,
    /// The moved sessions their holders have listed since they ran there.
    arrived: HashSet<String>,
    /// The sessions the owner removed while they couldn't be reached ([`super::removals`]): not
    /// listed any more.
    removed: HashSet<String>,
    /// Sessions seen lately in machines' `peers`.
    recent: Recent,
    /// SSH connections relayed now, by pairing id.
    ssh_sessions: std::collections::BTreeMap<String, crate::fleet::proto::SshSessionInfo>,
    /// The online peers-capable machines at the last peers sync, to notice one going offline.
    peers_online: Vec<String>,
}

/// A dialog a session is at, and when it came up; `None` for one that was there at its machine's
/// first report since the server started or the machine was away: it may be old.
struct OpenDialog {
    id: Option<String>,
    needs: Option<String>,
    since: Option<Instant>,
}

/// What a session waits for an answer to, and since when (Unix ms) where that was seen.
struct Asked {
    what: (covers::Wait, Option<String>),
    at: Option<u64>,
    /// When this server first saw it.
    seen: u64,
}

/// A session's row in the report of an online machine.
struct Row<'a> {
    /// The machine that holds the session.
    machine: &'a str,
    info: &'a SessionInfo,
    /// Another machine reports it, and `machine`, where it moved to, doesn't list it yet.
    handed: bool,
}

/// A machine's boards count this long after its last report, which comes every few seconds
/// ([`crate::fleet::agent::report::HEARTBEAT`]): without one nobody knows whether they are live.
const BOARDS_REPORTED: Duration = Duration::from_secs(2 * 60);

/// The last snapshot as JSON, valid while `version`, each machine's [`Registry::phase`],
/// [`Registry::new_dialogs`] and the number of [`Registry::fresh`] machines hold.
struct CachedSnapshot {
    version: u64,
    online: Vec<u8>,
    new_dialogs: usize,
    fresh: usize,
    json: Arc<str>,
}

/// The machines' last known sessions, kept across server restarts ([`Registry::known`]).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Known {
    pub machines: Vec<KnownMachine>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct KnownMachine {
    pub name: String,
    /// When it was last heard from (Unix ms).
    pub seen_ms: u64,
    /// Its last report, with the sessions it was carrying back from offline.
    pub report: MachineReport,
}

/// How long after words were passed on to a session they may land there, as it may have to start first; and
/// how far the clock of its machine may be behind for them to be known.
const PASSED_LANDS: u64 = 2 * 60 * 1000;
const PASSED_CLOCKS: u64 = 10 * 1000;

/// The one of `rows` that `id` names, by its id or another one it goes by
/// ([`SessionInfo::other_ids`]): `$CLAUDE_CODE_SESSION_ID` is the conversation it runs, not
/// always the id it is reported under. A session's own id wins, also that of one of `offline`
/// (then none is named, never another session in its place); one two sessions go by names
/// neither.
pub fn named<'a>(
    rows: &'a [FleetSession],
    offline: &[FleetSession],
    id: &str,
) -> Option<&'a FleetSession> {
    if id.is_empty() {
        return None;
    }
    rows.iter().find(|s| s.info.session_id == id).or_else(|| {
        if offline.iter().any(|s| s.info.session_id == id) {
            return None;
        }
        let mut other = rows.iter().filter(|s| s.info.is(id));
        other.next().filter(|_| other.next().is_none())
    })
}

/// Whether `s` waits for an answer from its owner, to a question of its own or on its board.
fn asks_owner(s: &SessionInfo) -> bool {
    covers::asks(s) || (s.board.as_ref()).is_some_and(|b| b.live && b.waiting > 0)
}

impl Registry {
    pub fn new(stale_after: Duration) -> Registry {
        Registry {
            machines: BTreeMap::new(),
            pending: HashMap::new(),
            boot: format!("{:08x}", rand::random::<u32>()),
            next_id: 1,
            round_robin: 0,
            stale_after,
            version: 0,
            cached: None,
            server_capabilities: [
                server_capability::AUTOMATED,
                server_capability::PIN_ORDER,
                server_capability::PROFILES,
                server_capability::QUESTION_PICTURES,
                server_capability::TRANSCRIPT_AT,
                server_capability::TUNNEL,
                server_capability::WEIGHTS,
                server_capability::ATTACH,
                server_capability::HOME_FOLDER,
                server_capability::SESSION_MODEL,
                server_capability::RESPAWN,
                server_capability::SSH,
                server_capability::REPLY_ONCE,
                server_capability::REPLY_AS_SHOWN,
                server_capability::REPLY_AFTER,
                server_capability::PEEK_WROTE,
                server_capability::REMOVE_AWAY,
            ]
            .map(String::from)
            .to_vec(),
            weights: Weights::new(),
            start_on: StartOn::default(),
            placements: HashMap::new(),
            automated: HashMap::new(),
            paused: HashSet::new(),
            alerts: HashMap::new(),
            let_go: HashSet::new(),
            listed: HashMap::new(),
            needs_you: HashMap::new(),
            news: HashMap::new(),
            passed_on: HashMap::new(),
            jobs: HashMap::new(),
            news_changed: HashSet::new(),
            dismissed_shells: HashMap::new(),
            told_flags: HashMap::new(),
            delayed_shells: HashMap::new(),
            shown_shells: HashMap::new(),
            dialogs: HashMap::new(),
            asking: HashMap::new(),
            pin_order: Vec::new(),
            moves: HashMap::new(),
            arrived: HashSet::new(),
            removed: HashSet::new(),
            recent: Recent::default(),
            peers_online: Vec::new(),
            ssh_sessions: std::collections::BTreeMap::new(),
        }
    }

    /// Show sessions' moves (and who holds a moved session) from now on.
    pub fn set_moves(&mut self, moves: HashMap<String, MoveOverlay>) {
        if self.moves != moves {
            self.moves = moves;
            self.note_arrivals();
            self.version = self.version.wrapping_add(1);
        }
    }

    /// List none of `removed` from now on.
    pub fn set_removed(&mut self, removed: HashSet<String>) {
        if self.removed != removed {
            self.removed = removed;
            self.version = self.version.wrapping_add(1);
        }
    }

    /// The listed session `id` names when it can't be reached, as its machine reported it: the
    /// machine it is on or, when a move has not started it there yet (`true`), on its way to.
    pub fn unreachable(&self, id: &str, now: Instant) -> Option<(String, SessionInfo, bool)> {
        let row = self.listed(id, now)?;
        let sid = row.info.session_id.as_str();
        if (self.rows(now).iter()).any(|r| !r.handed && r.info.session_id == sid) {
            return None;
        }
        let reported = |e: &Entry| {
            let mut all = e.report.sessions.iter().chain(&e.carry);
            all.find(|s| s.session_id == sid).cloned()
        };
        let on_its_way = (self.moves.get(sid))
            .and_then(|m| m.holder.clone())
            .filter(|_| self.stood_in_for(sid));
        if let Some(holder) = on_its_way {
            return Some((holder, row.info, true));
        }
        let info = self.machines.get(&row.machine).and_then(reported);
        Some((row.machine, info?, false))
    }

    /// The machine a committed move gave `id` to.
    pub fn moved_to(&self, id: &str) -> Option<&str> {
        self.moves.get(id)?.holder.as_deref()
    }

    /// Where `id` is, which was on `machine` or on its way there.
    pub fn whereabouts(&self, id: &str, machine: &str, now: Instant) -> Whereabouts<'_> {
        let there = (self.rows(now).into_iter()).find(|r| !r.handed && r.info.session_id == id);
        if let Some(r) = there {
            return Whereabouts::On(r.machine, r.info);
        }
        let holder = self.moves.get(id).and_then(|m| m.holder.as_deref());
        let on_its_way = holder.is_some() && self.stood_in_for(id);
        // One this server doesn't know may still come: it was away for long when this started.
        let away =
            (self.machines.get(holder.unwrap_or(machine))).is_none_or(|e| self.phase(e, now) != 0);
        match on_its_way || away {
            true => Whereabouts::Away,
            false => Whereabouts::Gone,
        }
    }

    /// Note which sessions that run on the machine they moved to are in its last report.
    fn note_arrivals(&mut self) {
        let (moves, machines) = (&self.moves, &self.machines);
        let there = |id: &str| moves.get(id).filter(|m| m.arrival != Arrival::Awaited);
        self.arrived.retain(|id| there(id).is_some());
        for (id, m) in moves {
            let listed = (there(id).and(m.holder.as_ref()))
                .and_then(|h| machines.get(h))
                .is_some_and(|e| e.report.sessions.iter().any(|s| s.session_id == *id));
            if listed {
                self.arrived.insert(id.clone());
            }
        }
    }

    /// Whether another machine's copy of `id` may stand in for its row on the machine that holds
    /// it: only until it is there.
    fn stood_in_for(&self, id: &str) -> bool {
        match self.moves.get(id).map(|m| m.arrival) {
            Some(Arrival::Arriving) => !self.arrived.contains(id),
            Some(Arrival::Arrived) => false,
            Some(Arrival::Awaited) | None => true,
        }
    }

    /// The machine a committed move gave `id` to, when it is another than `machine`.
    fn held_elsewhere(&self, id: &str, machine: &str) -> Option<&str> {
        let holder = self.moves.get(id)?.holder.as_deref()?;
        (holder != machine).then_some(holder)
    }

    /// How long since `machine` was last heard from (counting the time before a restart for one
    /// restored from [`Known`]); `None` when it is not known.
    pub fn unheard_for(&self, machine: &str, now: Instant) -> Option<Duration> {
        self.machines.get(machine).map(|e| e.unheard(now))
    }

    /// Use these project weights for placements from now on.
    pub fn set_weights(&mut self, weights: Weights) {
        self.weights = weights;
    }

    pub fn weights(&self) -> &Weights {
        &self.weights
    }

    /// `machine`'s last report.
    pub fn report_of(&self, machine: &str) -> Option<&MachineReport> {
        self.machines.get(machine).map(|e| &e.report)
    }

    /// The machines' last reports, online ones only.
    pub fn online_reports(&self, now: Instant) -> Vec<&MachineReport> {
        self.machines
            .values()
            .filter(|e| self.online(e, now))
            .map(|e| &e.report)
            .collect()
    }

    /// Remember why `session_id` went where it did, for its row.
    pub fn note_placement(&mut self, session_id: &str, placement: Placement, now: Instant) {
        if session_id.is_empty() {
            return;
        }
        if self.placements.len() >= MAX_PLACEMENTS {
            if let Some(oldest) = self
                .placements
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(id, _)| id.clone())
            {
                self.placements.remove(&oldest);
            }
        }
        self.placements
            .insert(session_id.to_owned(), (placement, now));
        self.version = self.version.wrapping_add(1);
    }

    /// Tag `session_id` automated, or (`None`) untag it.
    pub fn set_automated(&mut self, session_id: &str, tag: Option<Automated>) {
        match tag {
            Some(t) => self.automated.insert(session_id.to_owned(), t),
            None => self.automated.remove(session_id),
        };
        self.version = self.version.wrapping_add(1);
    }

    /// `ids` are the sessions of assistants that are paused: nobody but the owner answers them, so as
    /// long as one waits it is listed as theirs, without its tag. Whether that changed.
    pub fn set_paused(&mut self, ids: HashSet<String>) -> bool {
        let changed = self.paused != ids;
        if changed {
            self.paused = ids;
            self.version = self.version.wrapping_add(1);
        }
        changed
    }

    /// `alerts`: the sessions whose waits an assistant's alert tells of. `let_go`: those that none does any
    /// more, as their assistant was stopped. They stay so while they are `asking`: whoever pushes may look
    /// later than that. Whether that changed.
    pub fn set_alerts(
        &mut self,
        alerts: HashMap<String, AlertsWith>,
        mut let_go: HashSet<String>,
        asking: impl Fn(&str) -> bool,
    ) -> bool {
        let still = self.let_go.iter().filter(|id| asking(id));
        let_go.extend(still.filter(|id| !alerts.contains_key(*id)).cloned());
        let changed = (&self.alerts, &self.let_go) != (&alerts, &let_go);
        if changed {
            (self.alerts, self.let_go) = (alerts, let_go);
            self.version = self.version.wrapping_add(1);
        }
        changed
    }

    /// What sessions need that their assistant asks on its list: it stands there. Whether that changed.
    pub fn set_listed(&mut self, listed: HashMap<String, Vec<(Listed, With)>>) -> bool {
        let changed = self.listed != listed;
        if changed {
            self.listed = listed;
            self.version = self.version.wrapping_add(1);
        }
        changed
    }

    /// The sessions whose waits the alerts of `which` lists tell of.
    pub fn alerts_of(&self, which: impl Fn(&str) -> bool) -> Vec<String> {
        let its = self.alerts.iter().filter(|(_, a)| which(&a.list));
        its.map(|(id, _)| id.clone()).collect()
    }

    /// Whose alert tells of what `session_id` waits for, where it is a session that an assistant looks
    /// after: not the assistant itself.
    pub fn looked_after(&self, session_id: &str) -> Option<&AlertsWith> {
        (self.alerts.get(session_id)).filter(|a| a.session != session_id)
    }

    /// `session_id`'s agent needs the owner, or (`None`) no longer does.
    pub fn set_needs_you(&mut self, session_id: &str, flag: Option<NeedsYou>) {
        match flag {
            Some(f) => {
                // In the same words it is the same flag: nothing newer.
                if self.needs_you.get(session_id).map(|o| &o.what) != Some(&f.what) {
                    self.outdate_news(session_id);
                }
                self.needs_you.insert(session_id.to_owned(), f)
            }
            None => self.needs_you.remove(session_id),
        };
        self.version = self.version.wrapping_add(1);
    }

    /// What the sessions on assistants' lists are for. Whether that is another thing than before.
    pub fn set_jobs(&mut self, jobs: HashMap<String, Job>) -> bool {
        let new = jobs != self.jobs;
        if new {
            self.jobs = jobs;
            self.version = self.version.wrapping_add(1);
        }
        new
    }

    /// What the sessions had told when the server stopped.
    pub fn set_news(&mut self, news: HashMap<String, Told>) {
        self.news = news;
    }

    /// `session_id` tells its owner `text`. When.
    pub fn tell_news(&mut self, session_id: &str, text: &str) -> u64 {
        let row = self.session_named(session_id, Instant::now());
        let asks = row.is_some_and(|s| asks_owner(&s.info));
        let told = Told::new(self.news.get(session_id), text, asks);
        let at = told.at();
        self.news.insert(session_id.to_owned(), told);
        self.note_news(session_id);
        at
    }

    /// The owner saw the news of `session_id` up to that of `at`. Whether that changes anything.
    pub fn see_news(&mut self, session_id: &str, at: u64) -> bool {
        let seen = self.news.get_mut(session_id).is_some_and(|t| t.see(at));
        if seen {
            self.note_news(session_id);
        }
        seen
    }

    /// When `session_id` told what it told last.
    pub fn news_at(&self, session_id: &str) -> Option<u64> {
        self.news.get(session_id).map(Told::at)
    }

    /// Whether the owner has still to see the news `session_id` told at `at`.
    pub fn news_unseen(&self, session_id: &str, at: u64) -> bool {
        self.news.get(session_id).is_some_and(|t| t.has_unseen(at))
    }

    /// `session_id` has something newer to show than its news.
    pub fn outdate_news(&mut self, session_id: &str) {
        if self.news.get_mut(session_id).is_some_and(Told::outdate) {
            self.note_news(session_id);
        }
    }

    /// The news of `session_id` changed: the views hear of it, and it is to be written down.
    fn note_news(&mut self, session_id: &str) {
        if self.news.get(session_id).is_some_and(Told::is_done) {
            self.news.remove(session_id);
        }
        self.news_changed.insert(session_id.to_owned());
        self.version = self.version.wrapping_add(1);
    }

    /// The news that changed since this was last asked; `None`: nothing of it shows any more.
    pub fn news_changed(&mut self) -> Vec<(String, Option<Told>)> {
        let ids = std::mem::take(&mut self.news_changed);
        let with = |id: String| (id.clone(), self.news.get(&id).cloned());
        ids.into_iter().map(with).collect()
    }

    /// Go by `machine`'s report what the sessions it holds have to show that is newer than their
    /// news.
    fn follow_news(&mut self, machine: &str, now: Instant) {
        let held = |r: &Row| r.machine == machine && !r.handed;
        let rows: Vec<_> = (self.rows(now).into_iter())
            .filter(|r| held(r) && self.news.contains_key(&r.info.session_id))
            .map(|r| {
                let text = r.info.detail.as_deref().unwrap_or_default();
                let has_text = !text.trim().is_empty();
                let id = r.info.session_id.clone();
                let kind = r.info.activity.as_ref().map(|a| a.kind);
                // Claude Code may go on saying that it works after its turn.
                let rests = matches!(kind, Some(ActivityKind::Idle | ActivityKind::Scheduled));
                let busy = info_busy(r.info) && !rests;
                let doing = Doing {
                    busy,
                    turn: busy && kind != Some(ActivityKind::Background),
                    asks: asks_owner(r.info),
                    has_text,
                };
                (id, doing)
            })
            .collect();
        for (id, doing) in rows {
            let told = self.news.get_mut(&id);
            if told.is_some_and(|t| t.reported(doing)) {
                self.note_news(&id);
            }
        }
    }

    /// The sessions with a flag of their agent's (or pooltime's own), and what each says.
    pub fn flags(&self) -> impl Iterator<Item = (&str, &str)> {
        let all = self.needs_you.iter();
        all.map(|(id, f)| (id.as_str(), f.what.as_str()))
    }

    /// The flag `session_id`'s agent raised.
    pub fn needs_you(&self, session_id: &str) -> Option<&NeedsYou> {
        self.needs_you.get(session_id)
    }

    /// Words of pooltime's, a command's or another session's go to `session_id` at `now_ms`. Its transcript
    /// has them as typed by its owner.
    pub fn passed_on(&mut self, session_id: &str, now_ms: u64) {
        self.passed_on.insert(session_id.to_owned(), now_ms);
    }

    /// When the owner of `s` last wrote to it, as far as its machine and this server know: not what was
    /// passed on right before then.
    pub fn owner_wrote_at(&self, s: &SessionInfo) -> Option<u64> {
        let passed = self.passed_on.get(&s.session_id);
        let its = |at: &u64| {
            passed.is_some_and(|p| {
                let (from, to) = (p.saturating_sub(PASSED_CLOCKS), p + PASSED_LANDS);
                (from..to).contains(at)
            })
        };
        s.user_wrote_at.filter(|at| !its(at))
    }

    /// Show no flag for this shell of `session_id` any more.
    pub fn dismiss_shell(&mut self, session_id: &str, shell_id: &str) {
        self.dismissed_shells
            .entry(session_id.to_owned())
            .or_default()
            .insert(shell_id.to_owned());
        self.version = self.version.wrapping_add(1);
    }

    /// The owner was told of these flags of `session_id`: its shells', or [`AGENTS`].
    pub fn tell_flags(&mut self, session_id: &str, flags: &[String]) {
        if !flags.is_empty() {
            let told = self.told_flags.entry(session_id.to_owned()).or_default();
            told.extend(flags.iter().cloned());
        }
    }

    /// `session_id`'s agent has another flag, or none.
    pub fn untell_agents(&mut self, session_id: &str) {
        if let Some(told) = self.told_flags.get_mut(session_id) {
            told.remove(AGENTS);
        }
    }

    /// Whether the owner was told of this flag of `session_id`.
    pub fn told_of(&self, session_id: &str, flag: &str) -> bool {
        self.told_flags
            .get(session_id)
            .is_some_and(|t| t.contains(flag))
    }

    /// The shell waits last reported of `session_id`.
    fn waits_of(&self, session_id: &str) -> impl Iterator<Item = &ShellWait> {
        let id = session_id.to_owned();
        self.machines
            .values()
            .flat_map(|e| e.report.sessions.iter().chain(&e.carry))
            .filter(move |s| s.session_id == id)
            .flat_map(|s| &s.shell_waits)
    }

    /// The shells of `session_id` that wait on the owner, whether their flags show or not, and
    /// those that did and have just ended; `ended`: only these.
    pub fn waiting_shells(&self, session_id: &str, ended: bool) -> Vec<String> {
        let waits = self.waits_of(session_id).filter(|w| w.ended || !ended);
        waits.map(|w| w.shell_id.clone()).collect()
    }

    /// Push nothing of these shells' flags of `session_id` before `until`.
    pub fn delay_shells(&mut self, session_id: &str, shells: &[String], until: Instant) {
        let now = Instant::now();
        // One whose moment is just over is still to be seen as one that had to wait.
        self.delayed_shells
            .retain(|_, (_, at)| *at + Duration::from_secs(60) > now);
        if !shells.is_empty() {
            let shells = shells.iter().cloned().collect();
            self.delayed_shells
                .insert(session_id.to_owned(), (shells, until));
        }
    }

    /// The shells of [`Registry::waiting_shells`] that wait for `what`, in these very words.
    pub fn shells_saying(&self, session_id: &str, what: &str) -> Vec<String> {
        let says = |w: &&ShellWait| super::needs_you::one_line(&w.what).as_deref() == Some(what);
        let waits = self.waits_of(session_id).filter(says);
        waits.map(|w| w.shell_id.clone()).collect()
    }

    /// The flags of `session_id` that say `what`, of which the owner was not told yet.
    pub fn untold(&self, session_id: &str, what: &str) -> Vec<String> {
        let agents = self.needs_you(session_id).filter(|f| f.what == what);
        let mut flags = self.shells_saying(session_id, what);
        flags.extend(agents.map(|_| AGENTS.to_owned()));
        flags.retain(|f| !self.told_of(session_id, f));
        flags
    }

    /// `session_id` was removed: its flag and its dismissed shells go. So do the shell waits
    /// last reported of it, or a dismissed one would show until the next report.
    pub fn forget_needs_you(&mut self, session_id: &str) {
        self.needs_you.remove(session_id);
        self.news.remove(session_id);
        self.news_changed.remove(session_id);
        self.passed_on.remove(session_id);
        self.dismissed_shells.remove(session_id);
        self.told_flags.remove(session_id);
        self.shown_shells.remove(session_id);
        self.delayed_shells.remove(session_id);
        for e in self.machines.values_mut() {
            for s in e.report.sessions.iter_mut().chain(&mut e.carry) {
                if s.session_id == session_id {
                    s.shell_waits.clear();
                }
            }
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Make a reported session the one views see: with the server's tag and flag and who has what
    /// it waits for on its board (of `boards`), and without what those are made of.
    /// `fresh`: whether its machine reported lately ([`Registry::fresh`]); without that nobody knows
    /// whether its own board is live.
    fn mark(&self, info: &mut SessionInfo, boards: &[covers::Board], fresh: bool, now: Instant) {
        if let Some(b) = &mut info.board {
            b.live &= fresh;
        }
        let waits = std::mem::take(&mut info.shell_waits);
        let (flag, has_flag) = self.flag(info, &waits, boards);
        info.needs_you = flag;
        info.alerts_with = self.alerts.get(&info.session_id).cloned();
        info.with = match covers::asks(info) {
            true => covers::question(info, boards, self.dialog_age(&info.session_id, now))
                .or_else(|| self.text_listed(info)),
            false => has_flag,
        };
        info.guessed = covers::guessed(info);
        if let Some(b) = &mut info.board {
            b.manages = Vec::new();
            b.covers = Vec::new();
        }
        let for_owner = (covers::asks(info) && info.with.is_none()) || info.needs_you.is_some();
        let is_theirs = for_owner && self.paused.contains(&info.session_id);
        let tag = self.automated(&info.session_id);
        info.handed_over = is_theirs && tag.is_some();
        info.automated = tag.filter(|_| !is_theirs).cloned();
        info.own_again = is_theirs || (for_owner && self.let_go.contains(&info.session_id));
        // What the assistant itself only wrote is its owner's to answer.
        let itself = |a: &AlertsWith| a.session == info.session_id;
        let settles = covers::only_for_owner(info)
            || (for_owner && info.alerts_with.as_ref().is_some_and(itself));
        // What it stands at comes before its flag, and that before what it only wrote.
        let since = match covers::asks(info) && !covers::read_in_text(info) {
            true => self.asking.get(&info.session_id).and_then(|a| a.at),
            false => info.needs_you.as_ref().map(|f| f.since),
        };
        if let Some(a) = info.alerts_with.as_mut().filter(|_| settles) {
            a.waits = true;
            a.since = since;
        }
        info.job = self.jobs.get(&info.session_id).cloned();
        let told = self.news.get(&info.session_id);
        info.news = told.filter(|_| tag.is_none()).and_then(Told::shown);
        // The agent's flag blocks the session too once all that runs is a shell that waits on the
        // owner, or any one shell: nobody may have looked yet what that does.
        let only = |w: &ShellWait| w.only_work && !w.ended;
        let alone = std::mem::take(&mut info.only_shell) || waits.iter().any(only);
        let agents = info.needs_you.as_mut().filter(|f| f.shell_id.is_none());
        if let Some(f) = agents {
            f.blocked |= alone;
        }
    }

    /// Whose list has what `s` only wrote. Not for one whose assistant answers that anyway: how long it waits
    /// for that is counted ([`covers::for_assistant`]).
    fn text_listed(&self, s: &SessionInfo) -> Option<With> {
        let all = self.listed.get(&s.session_id)?;
        let Some(covers::Wait::Text(line)) = covers::wait(s) else {
            return None;
        };
        if !covers::read_in_text(s) || covers::for_assistant(s) {
            return None;
        }
        let began = self.asking.get(&s.session_id).and_then(|a| a.at);
        let its = all.iter().find(|(l, _)| l.is_text(&line, began));
        its.map(|(_, with)| with.clone())
    }

    /// Since when this server sees session `id` wait for the answer that it waits for (Unix ms), and
    /// whether it saw that begin.
    pub fn asks_since(&self, id: &str) -> Option<(u64, bool)> {
        self.asking.get(id).map(|a| (a.seen, a.at.is_some()))
    }

    /// The flag `s` shows with these shell waits: its agent's, or else its shells'. One of its
    /// agent that another session has on its board (of `boards`) doesn't show: whose that is.
    fn flag(
        &self,
        s: &SessionInfo,
        waits: &[ShellWait],
        boards: &[covers::Board],
    ) -> (Option<NeedsYou>, Option<With>) {
        let raised = self.agents_flag(&s.session_id);
        let on_list = |f: &NeedsYou| {
            let mut all = self.listed.get(&s.session_id)?.iter();
            all.find(|(l, _)| l.need.is_flag(f))
                .map(|(_, with)| with.clone())
        };
        let with =
            (raised.as_ref()).and_then(|f| covers::flag(s, f, boards).or_else(|| on_list(f)));
        let shows = raised
            .filter(|_| with.is_none())
            .or_else(|| self.shells_flag(&s.session_id, waits));
        (shows, with)
    }

    fn agents_flag(&self, session_id: &str) -> Option<NeedsYou> {
        let flag = self.needs_you(session_id)?;
        Some(NeedsYou {
            told: self.told_of(session_id, AGENTS),
            ..flag.clone()
        })
    }

    /// The oldest of these shell waits of `session_id` that the owner didn't dismiss. One whose
    /// shell has ended doesn't come up now, but stays if it showed. It says that it ended only once
    /// no other of these still runs: the session waits until then, and this is the flag it shows.
    fn shells_flag(&self, session_id: &str, waits: &[ShellWait]) -> Option<NeedsYou> {
        let dismissed = self.dismissed_shells.get(session_id);
        let shown = self.shown_shells.get(session_id);
        let delayed = self.delayed_shells.get(session_id);
        let open = |w: &&ShellWait| !dismissed.is_some_and(|d| d.contains(&w.shell_id));
        let says = |w: &&ShellWait| super::needs_you::one_line(&w.what).is_some();
        let runs = waits.iter().filter(open).filter(says).any(|w| !w.ended);
        waits
            .iter()
            .filter(open)
            .filter(|w| !w.ended || shown == Some(&w.shell_id))
            .filter_map(|w| {
                Some(NeedsYou {
                    what: super::needs_you::one_line(&w.what)?,
                    blocked: w.only_work,
                    source: FlagSource::Shell,
                    shell_id: Some(w.shell_id.clone()),
                    since: w.since,
                    ended: w.ended && !runs,
                    told: self.told_of(session_id, &w.shell_id),
                    not_before: delayed
                        .filter(|(shells, _)| shells.contains(&w.shell_id))
                        .map(|(_, until)| *until),
                })
            })
            .min_by(|a, b| (a.since, &a.shell_id).cmp(&(b.since, &b.shell_id)))
    }

    /// Note which shells' flags the sessions show. Those of every machine: a report may bring the
    /// board that takes another flag from before a shell's.
    fn note_shown(&mut self, now: Instant) {
        let boards = self.boards(now);
        let shown: Vec<(String, Option<(String, u64)>)> = (self.rows(now).into_iter())
            .map(|r| r.info)
            .filter(|s| !s.shell_waits.is_empty() || self.shown_shells.contains_key(&s.session_id))
            .map(|s| {
                let (flag, _) = self.flag(s, &s.shell_waits, &boards);
                let shell = flag.and_then(|f| Some((f.shell_id?, f.since)));
                (s.session_id.clone(), shell)
            })
            .collect();
        for (id, shell) in shown {
            match shell {
                Some((shell, since)) => {
                    // After a restart one that is older than the news shows as if it were new.
                    let told = self.news.get(&id).map(Told::at);
                    let newer = told.is_some_and(|at| since.saturating_mul(1000) > at);
                    if newer && self.shown_shells.get(&id) != Some(&shell) {
                        self.outdate_news(&id);
                    }
                    self.shown_shells.insert(id, shell)
                }
                None => self.shown_shells.remove(&id),
            };
        }
    }

    /// The fleet's order of pinned sessions.
    pub fn pin_order(&self) -> &[String] {
        &self.pin_order
    }

    pub fn set_pin_order(&mut self, order: Vec<String>) {
        self.pin_order = order;
        self.version = self.version.wrapping_add(1);
    }

    pub fn automated(&self, session_id: &str) -> Option<&Automated> {
        self.automated.get(session_id)
    }

    /// Whether `s` (as its machine reported it) needs little of its machine: it is tagged
    /// automated, or an assistant, whose live board names the sessions it looks after.
    pub fn is_light(&self, s: &SessionInfo) -> bool {
        let assistant = |b: &crate::fleet::proto::SessionBoard| b.live && !b.manages.is_empty();
        self.automated.contains_key(&s.session_id) || s.board.as_ref().is_some_and(assistant)
    }

    /// The sessions tagged automated that `machine` reported last.
    pub fn automated_on(&self, machine: &str) -> Vec<String> {
        let sessions = self.report_of(machine).map_or(&[][..], |r| &r.sessions);
        let ids = sessions.iter().map(|s| &s.session_id);
        ids.filter(|id| self.automated.contains_key(*id))
            .cloned()
            .collect()
    }

    pub fn start_on(&self) -> StartOn {
        self.start_on
    }

    /// Where a session that names no machine goes.
    pub fn default_target(&self) -> placement::Target<'static> {
        placement::default_target(
            self.start_on,
            self.machines
                .values()
                .map(|e| crate::fleet::proto::effective_location(&e.report)),
        )
    }

    pub fn set_start_on(&mut self, on: StartOn) {
        self.start_on = on;
        self.version = self.version.wrapping_add(1);
    }

    /// List `cap` in [`Snapshot::server_capabilities`] (a feature turned on at start-up).
    pub fn advertise(&mut self, cap: &str) {
        if !self.server_capabilities.iter().any(|c| c == cap) {
            self.server_capabilities.push(cap.to_owned());
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Whether `machine` has reported and lists `cap`.
    pub fn has_capability(&self, machine: &str, cap: &str) -> bool {
        self.machines
            .get(machine)
            .is_some_and(|e| e.report.capabilities.iter().any(|c| c == cap))
    }

    /// Drop every machine `keep` says no to (its token was revoked): it leaves the snapshot
    /// rather than staying listed offline. Returns whether any went.
    pub fn retain_machines(&mut self, keep: impl Fn(&str) -> bool) -> bool {
        let before = self.machines.len();
        self.machines.retain(|name, _| keep(name));
        let gone = self.machines.len() != before;
        if gone {
            self.version = self.version.wrapping_add(1);
            self.sweep_peers(Instant::now());
        }
        gone
    }

    /// Machine `old` is `new` now: its sessions, queue and what waits for its answers go on.
    pub fn rename_machine(&mut self, old: &str, new: &str) {
        let renamed = |name: &mut String| {
            if name == old {
                *name = new.to_owned();
            }
        };
        if let Some(mut e) = self.machines.remove(old) {
            e.report.machine = new.to_owned();
            self.machines.insert(new.to_owned(), e);
        }
        for p in self.pending.values_mut() {
            renamed(&mut p.machine);
        }
        for (p, _) in self.placements.values_mut() {
            renamed(&mut p.machine);
        }
        let label = crate::fleet::ssh::machine_label;
        for s in self.ssh_sessions.values_mut() {
            renamed(&mut s.machine);
            if s.from == label(old) {
                s.from = label(new);
            }
        }
        self.recent.rename_machine(old, new);
        self.version = self.version.wrapping_add(1);
    }

    /// The machines whose `[shell] allow_from` names machine `name`.
    pub fn shells_only_from(&self, name: &str) -> Vec<String> {
        self.machines
            .iter()
            .filter(|(_, e)| e.report.ssh_allow_from.iter().any(|a| a == name))
            .map(|(m, _)| m.clone())
            .collect()
    }

    /// Bumped by every change a snapshot can show.
    pub fn version(&self) -> u64 {
        self.version
    }

    fn online(&self, e: &Entry, now: Instant) -> bool {
        !e.restored && now.saturating_duration_since(e.last_seen) < self.stale_after
    }

    /// Record a report; the machine's name is the authenticated one, not the body's.
    pub fn report(&mut self, name: &str, mut report: MachineReport, now: Instant) {
        report.machine = name.to_string();
        // A host key goes into clients' known_hosts: exactly one Ed25519 key, or none.
        report.ssh_host_key = report
            .ssh_host_key
            .as_deref()
            .and_then(crate::fleet::ssh::hostkey::valid_public);
        self.version = self.version.wrapping_add(1);
        // `FleetSession` sets `machine` beside the flattened info; a duplicate key breaks views.
        for s in &mut report.sessions {
            s.extra.remove("machine");
            plain_ref(s);
        }
        let stale = self.stale_after;
        let known = (self.machines.get(name))
            .is_some_and(|e| !e.restored && now.saturating_duration_since(e.last_seen) < stale);
        match self.machines.get_mut(name) {
            Some(e) => {
                let was_offline = e.restored || now.saturating_duration_since(e.last_seen) >= stale;
                if was_offline {
                    e.came_back(now);
                }
                // A placement goes once a report lists the session its dispatch started.
                e.placed.retain(|p| {
                    (now.saturating_duration_since(p.at) < PROVISIONAL_FOR
                        || self.pending.contains_key(&p.command))
                        && !p
                            .session
                            .as_ref()
                            .is_some_and(|id| report.sessions.iter().any(|s| &s.session_id == id))
                });
                e.report = report;
                e.reported_at = now;
                e.last_seen = now;
                e.seen_ms = crate::util::unix_ms(std::time::SystemTime::now());
                let listed = &e.report.sessions;
                e.carry
                    .retain(|c| !listed.iter().any(|s| s.session_id == c.session_id));
                if !e.carrying(now) {
                    e.carry.clear();
                }
                e.reclaim(was_offline, now);
                if was_offline {
                    // Back from offline: what was queued then says nothing of what it has.
                    e.peers_sent = None;
                }
                let listed = &e.report.sessions;
                e.provisional.retain(|(s, at)| {
                    now.saturating_duration_since(*at) < PROVISIONAL_FOR
                        && !listed.iter().any(|r| r.session_id == s.session_id)
                });
            }
            None => {
                let mut e = Entry::new(report, now);
                e.reclaim(true, now);
                self.machines.insert(name.to_string(), e);
            }
        }
        self.note_arrivals();
        self.note_dialogs(name, known.then_some(now), now);
        self.note_shown(now);
        self.follow_news(name, now);
        let machines = &self.machines;
        let listed = |id: &String| {
            let mut all = machines.values().flat_map(|e| &e.report.sessions);
            all.any(|s| s.session_id == *id)
        };
        self.dialogs.retain(|id, _| listed(id));
        self.asking.retain(|id, _| listed(id));
        if let Some(e) = self.machines.get(name) {
            self.recent.note(name, &e.report.peers, now);
        }
        self.peers_online = super::peers::sync(self, Some(name), now);
    }

    /// Note which of the sessions `machine` holds are at a dialog by the report it just sent, and
    /// since when: `since`, or (`None`) nobody knows. Another machine that lists one of them too has
    /// no say.
    fn note_dialogs(&mut self, machine: &str, since: Option<Instant>, now: Instant) {
        let mine = |r: &Row| r.machine == machine && !r.handed;
        let seen: Vec<_> = (self.rows(now).into_iter())
            .filter(mine)
            .map(|r| {
                let wait = covers::wait(r.info);
                (r.info.session_id.clone(), wait, r.info.needs.clone())
            })
            .collect();
        for (session, wait, needs) in seen {
            match &wait {
                None => drop(self.asking.remove(&session)),
                Some(w) => {
                    let what = (w.clone(), needs.clone());
                    if self.asking.get(&session).is_none_or(|a| a.what != what) {
                        let seen = crate::util::now_ms();
                        let at = since.map(|_| seen);
                        let asked = Asked { what, at, seen };
                        self.asking.insert(session.clone(), asked);
                    }
                }
            }
            let Some(covers::Wait::Dialog(id)) = wait else {
                self.dialogs.remove(&session);
                continue;
            };
            let same = |d: &&mut OpenDialog| match (&d.id, &id) {
                (Some(a), Some(b)) => a == b,
                // Its id shows a little after the dialog does.
                _ => d.needs == needs,
            };
            match self.dialogs.get_mut(&session).filter(same) {
                Some(d) => d.id = id.or(d.id.take()),
                None => {
                    self.dialogs
                        .insert(session, OpenDialog { id, needs, since });
                }
            }
        }
    }

    /// How long ago the dialog of `session_id` came up, where that was seen.
    fn dialog_age(&self, session_id: &str, now: Instant) -> Option<Duration> {
        let since = self.dialogs.get(session_id)?.since?;
        Some(now.saturating_duration_since(since))
    }

    /// How many dialogs came up less than [`covers::GRACE`] ago: time alone changes what a
    /// snapshot shows of them.
    fn new_dialogs(&self, now: Instant) -> usize {
        let new = |id: &&String| self.dialog_age(id, now).is_some_and(|d| d < covers::GRACE);
        self.dialogs.keys().filter(new).count()
    }

    /// The live boards of the sessions there now, by the word of the machine that holds each. Not
    /// those of automated sessions: nobody looks at them.
    fn boards(&self, now: Instant) -> Vec<covers::Board<'_>> {
        (self.rows(now).into_iter())
            .filter(|r| !r.handed && self.fresh(r.machine, now))
            .filter(|r| self.automated(&r.info.session_id).is_none())
            .filter_map(|r| covers::Board::of(r.info))
            .collect()
    }

    /// The one session whose live board looks after sessions that are `of` something; `None` when
    /// there is none, or more than one. Only here: a snapshot leaves out whom a board looks after.
    pub fn looks_after(&self, of: impl Fn(&SessionInfo) -> bool, now: Instant) -> Option<String> {
        let rows = self.rows(now);
        let theirs: Vec<&SessionInfo> = rows.iter().map(|r| r.info).filter(|s| of(s)).collect();
        let boards = self.boards(now);
        let mut found = (boards.iter()).filter(|b| theirs.iter().any(|s| b.manages(s)));
        let first = found.next()?.keeper().to_owned();
        found.next().is_none().then_some(first)
    }

    /// The process of `s` on `machine`, as it says itself.
    fn peer(&self, machine: &str, s: &SessionInfo) -> Option<&PeerEntry> {
        let its = |p: &&PeerEntry| {
            let same = match s.job_id.is_empty() || p.job_id.is_empty() {
                true => s.is(&p.session_id),
                false => s.job_id == p.job_id,
            };
            same && s.profile.as_ref() == Some(&p.profile)
        };
        let peers = &self.machines.get(machine)?.report.peers;
        peers.iter().find(its).filter(|_| s.status.is_some())
    }

    /// The turn of `s` on `machine` is over and only a command it left in the background runs. What
    /// `claude agents` lists calls that `busy`, as it does a turn; the process itself says `shell`.
    pub fn only_waits(&self, machine: &str, s: &SessionInfo) -> bool {
        self.peer(machine, s).is_some_and(|p| p.status == "shell")
    }

    /// The id that `s` on `machine` takes messages under: the one its process runs with, which a
    /// `/clear` or a move changes. A sleeping one is started by its own id. `None` when another
    /// session goes by that id: it would get what is meant for `s`.
    pub fn runs_as(&self, machine: &str, s: &SessionInfo) -> Option<String> {
        let report = &self.machines.get(machine)?.report;
        let peer = self.peer(machine, s);
        let id = peer.map_or(&s.session_id, |p| &p.session_id);
        let others = |o: &&SessionInfo| o.session_id != s.session_id && o.profile == s.profile;
        let taken = (report.sessions.iter().filter(others)).any(|o| o.session_id == *id)
            // Or another job runs on this one's conversation.
            || (report.peers.iter()).any(|p| {
                p.session_id == *id
                    && s.profile.as_ref() == Some(&p.profile)
                    && !p.job_id.is_empty()
                    && !s.job_id.is_empty()
                    && p.job_id != s.job_id
            });
        (!taken).then(|| id.clone())
    }

    /// Whether `machine` reported within [`BOARDS_REPORTED`]: a poll is no report.
    fn fresh(&self, machine: &str, now: Instant) -> bool {
        let at = self.machines.get(machine).map(|e| e.reported_at);
        at.is_some_and(|at| now.saturating_duration_since(at) < BOARDS_REPORTED)
    }

    /// An agent polling for commands: keeps an online machine online. `None` until it has
    /// reported.
    ///
    /// It brings none back: what a machine that went offline (or was restored from [`Known`])
    /// listed before may be long out of date, and a session of it may have asked a question
    /// since. It stays offline, its sessions too, until its next report. Its poll is still woken
    /// and handed what was queued for it.
    pub fn touch(&mut self, name: &str, now: Instant) -> Option<Arc<Notify>> {
        let stale = self.stale_after;
        let e = self.machines.get_mut(name)?;
        if !e.restored && now.saturating_duration_since(e.last_seen) < stale {
            e.last_seen = now;
            e.seen_ms = crate::util::unix_ms(std::time::SystemTime::now());
            self.version = self.version.wrapping_add(1);
        }
        Some(e.notify.clone())
    }

    /// Hand out every command for an agent that does not ack (an older one): each goes once,
    /// including any still in flight from acked polls before it.
    pub fn take_commands(&mut self, name: &str) -> Vec<QueuedCommand> {
        self.machines
            .get_mut(name)
            .map(|e| {
                e.in_flight
                    .drain(..)
                    .map(|f| f.command)
                    .chain(e.queue.drain(..))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// An acking agent has received these commands: stop handing them out. Ids of other
    /// machines' commands are ignored.
    pub fn ack(&mut self, name: &str, ids: &[String]) {
        if let Some(e) = self.machines.get_mut(name) {
            e.in_flight.retain(|f| !ids.contains(&f.command.id));
        }
    }

    /// Commands for an acking agent: those in flight and not yet acked (handed out again), then
    /// the newly queued ones, which go in flight.
    pub fn deliver(&mut self, name: &str) -> Vec<QueuedCommand> {
        let Some(e) = self.machines.get_mut(name) else {
            return Vec::new();
        };
        e.in_flight.retain(|f| f.deliveries < MAX_DELIVERIES);
        e.in_flight
            .extend(e.queue.drain(..).map(|command| InFlight {
                command,
                deliveries: 0,
            }));
        e.in_flight
            .iter_mut()
            .map(|f| {
                f.deliveries += 1;
                f.command.clone()
            })
            .collect()
    }

    pub fn snapshot(&self, now: Instant) -> Snapshot {
        Snapshot {
            machines: self.machine_infos(now),
            sessions: self.sessions(now),
            server_capabilities: self.server_capabilities.clone(),
            offline_sessions: self.offline_sessions(now),
            owner_active: false,
            ssh_sessions: self.ssh_sessions.values().cloned().collect(),
            start_on: Some(self.start_on),
            update_problem: None,
        }
    }

    /// Every machine as a view sees it (offline ones included).
    pub fn machine_infos(&self, now: Instant) -> Vec<MachineInfo> {
        self.machines
            .iter()
            .map(|(name, e)| MachineInfo {
                name: name.clone(),
                host: e.report.host.clone(),
                user: e.report.user.clone(),
                ssh: e.report.ssh.clone(),
                claude_cmd: e.report.claude_cmd.clone(),
                cc_version: e.report.cc_version.clone(),
                online: self.online(e, now),
                repos: e.report.repos.clone(),
                load: e.report.load.clone(),
                capabilities: e.report.capabilities.clone(),
                resources: e.report.resources.clone(),
                pooltime_version: e.report.pooltime_version.clone(),
                profiles: e.report.profiles.clone(),
                role: e.report.role,
                location: e.report.location,
                capacity: e.report.capacity.or(e.report.max_sessions),
                update: e.report.update.clone(),
                ssh_open: e.report.ssh_open,
                restart: e.report.restart.clone(),
            })
            .collect()
    }

    /// How many sessions of each machine are in the middle of a turn.
    pub fn running_turns(&self, now: Instant) -> std::collections::BTreeMap<String, usize> {
        let mut n = std::collections::BTreeMap::new();
        for s in self.sessions(now) {
            if crate::fleet::agent::update::turn_running(&s.info) {
                *n.entry(s.machine).or_default() += 1;
            }
        }
        n
    }

    /// [`Registry::snapshot`] serialized, shared by every caller until the registry changes or a
    /// machine goes on- or offline.
    pub fn snapshot_json(&mut self, now: Instant) -> Arc<str> {
        let online: Vec<u8> = self.machines.values().map(|e| self.phase(e, now)).collect();
        let new_dialogs = self.new_dialogs(now);
        let fresh = (self.machines.keys())
            .filter(|m| self.fresh(m, now))
            .count();
        if let Some(c) = &self.cached {
            let timed = (c.new_dialogs, c.fresh) == (new_dialogs, fresh);
            if c.version == self.version && c.online == online && timed {
                return c.json.clone();
            }
        }
        let json: Arc<str> = serde_json::to_string(&self.snapshot(now))
            .unwrap_or_default()
            .into();
        self.cached = Some(CachedSnapshot {
            version: self.version,
            online,
            new_dialogs,
            fresh,
            json: json.clone(),
        });
        json
    }

    /// What a snapshot shows of `e` that time alone changes: online, carrying sessions back from
    /// offline, offline with its sessions kept, or offline past [`OFFLINE_KEEP`].
    fn phase(&self, e: &Entry, now: Instant) -> u8 {
        match (self.online(e, now), e.carrying(now)) {
            (true, false) => 0,
            (true, true) => 1,
            (false, _) if e.unheard(now) < OFFLINE_KEEP => 2,
            (false, _) => 3,
        }
    }

    /// The sessions [`Snapshot::offline_sessions`] lists: those of each machine offline for less
    /// than [`OFFLINE_KEEP`], as it last reported them, and those a machine back online has not
    /// listed again within [`RECONNECT_GRACE`]. A session some machine holds now is left out.
    fn offline_sessions(&self, now: Instant) -> Vec<FleetSession> {
        let live = self.sessions(now);
        let held = |id: &str| live.iter().any(|s| s.info.session_id == id);
        let boards = self.boards(now);
        let mut out: Vec<FleetSession> = Vec::new();
        for (name, e) in &self.machines {
            let (rows, since): (Vec<&SessionInfo>, u64) = match self.phase(e, now) {
                1 => (e.carry.iter().collect(), e.carry_since_ms),
                2 => (
                    e.report.sessions.iter().chain(&e.carry).collect(),
                    e.seen_ms,
                ),
                _ => continue,
            };
            for s in rows {
                let left = self.held_elsewhere(&s.session_id, name).is_some()
                    && !self.stood_in_for(&s.session_id);
                let gone = left || self.removed.contains(&s.session_id);
                if gone
                    || held(&s.session_id)
                    || out.iter().any(|o| o.info.session_id == s.session_id)
                {
                    continue;
                }
                let mut info = s.clone();
                self.mark(&mut info, &boards, self.fresh(name, now), now);
                out.push(FleetSession {
                    machine: name.clone(),
                    info,
                    placement: None,
                    offline_since: Some(since),
                });
            }
        }
        super::pin_order::rank(&self.pin_order, &mut out);
        out.sort_by(|a, b| (&a.machine, &a.info.session_id).cmp(&(&b.machine, &b.info.session_id)));
        out
    }

    /// The machine a session no machine holds now was last seen on, while it is listed offline
    /// ([`Snapshot::offline_sessions`]): why a command for it can't go now.
    pub fn offline_holder(&self, session_id: &str, now: Instant) -> Option<String> {
        self.offline_sessions(now)
            .into_iter()
            .find(|s| s.info.is(session_id))
            .map(|s| s.machine)
    }

    /// What every machine offline for less than [`OFFLINE_KEEP`] (or carrying sessions back) last
    /// reported, to keep across a restart ([`Registry::restore`]).
    pub fn known(&self, now: Instant) -> Known {
        let machines = self
            .machines
            .iter()
            .filter(|(_, e)| self.phase(e, now) != 3)
            .map(|(name, e)| {
                // Only what an offline row needs: not the load and resources, which change on
                // every report.
                let mut sessions = e.report.sessions.clone();
                for c in &e.carry {
                    if !sessions.iter().any(|s| s.session_id == c.session_id) {
                        sessions.push(c.clone());
                    }
                }
                KnownMachine {
                    name: name.clone(),
                    seen_ms: e.seen_ms - e.seen_ms % 60_000,
                    report: MachineReport {
                        machine: name.clone(),
                        capabilities: e.report.capabilities.clone(),
                        sessions,
                        profiles: e.report.profiles.clone(),
                        role: e.report.role,
                        location: e.report.location,
                        utc_offset: e.report.utc_offset,
                        ..MachineReport::default()
                    },
                }
            })
            .collect();
        Known { machines }
    }

    /// Changes when what [`Registry::known`] saves changes in a way worth writing at once: a
    /// machine's sessions (by id), profiles or capabilities, or it going offline or coming back.
    /// Cheap: nothing is cloned.
    pub fn known_key(&self, now: Instant) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for (name, e) in &self.machines {
            let phase = self.phase(e, now);
            if phase == 3 {
                continue;
            }
            (name, phase).hash(&mut h);
            for s in e.report.sessions.iter().chain(&e.carry) {
                s.session_id.hash(&mut h);
            }
            for p in &e.report.profiles {
                p.id.hash(&mut h);
            }
            e.report.capabilities.hash(&mut h);
            e.report.utc_offset.hash(&mut h);
        }
        h.finish()
    }

    /// List the machines `known` kept, offline (with their sessions) until each is heard from.
    /// Machines already heard from since this server started are left as they are.
    pub fn restore(&mut self, known: Known, now: Instant) {
        let wall = crate::util::unix_ms(std::time::SystemTime::now());
        for k in known.machines {
            if self.machines.contains_key(&k.name) {
                continue;
            }
            let mut e = Entry::new(k.report, now);
            e.report.machine = k.name.clone();
            e.seen_ms = k.seen_ms;
            e.unheard_before = Duration::from_millis(wall.saturating_sub(k.seen_ms));
            e.restored = true;
            self.machines.insert(k.name, e);
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Sessions of online machines keyed by session id. When two machines report one id, the one
    /// that claimed it first holds it (and receives its commands) until it stops reporting the id
    /// or goes offline, so a later reporter can't take over a live session. Ties go to the
    /// machine whose name sorts first.
    ///
    /// A session moved by a committed move is held by its target, whatever else reports it:
    /// until it runs there ([`Arrival`]), the row another machine reports is shown on the target
    /// (and not at all while the target is offline).
    fn sessions(&self, now: Instant) -> Vec<FleetSession> {
        let mut out = self.reported_sessions(now);
        out.retain(|s| !self.removed.contains(&s.info.session_id));
        super::pin_order::rank(&self.pin_order, &mut out);
        out
    }

    /// The rows of [`Self::sessions`] as reported, by session id.
    fn rows(&self, now: Instant) -> Vec<Row<'_>> {
        let mut by_id: BTreeMap<&str, (Instant, Row)> = BTreeMap::new();
        let mut handed: Vec<(&str, &SessionInfo)> = Vec::new();
        for (name, e) in self.machines.iter().filter(|(_, e)| self.online(e, now)) {
            let reported = e
                .report
                .sessions
                .iter()
                .map(|s| (s, e.claimed.get(&s.session_id).copied().unwrap_or(now)));
            let provisional = e
                .provisional
                .iter()
                .filter(|(s, at)| {
                    now.saturating_duration_since(*at) < PROVISIONAL_FOR
                        && !e
                            .report
                            .sessions
                            .iter()
                            .any(|r| r.session_id == s.session_id)
                })
                .map(|(s, at)| (s, *at));
            for (info, claimed) in reported.chain(provisional) {
                if let Some(holder) = self.held_elsewhere(&info.session_id, name) {
                    if self.stood_in_for(&info.session_id) {
                        handed.push((holder, info));
                    }
                    continue;
                }
                let earlier = by_id
                    .get(info.session_id.as_str())
                    .is_none_or(|(at, _)| claimed < *at);
                if earlier {
                    let row = Row {
                        machine: name,
                        info,
                        handed: false,
                    };
                    by_id.insert(&info.session_id, (claimed, row));
                }
            }
        }
        for (machine, info) in handed {
            if !by_id.contains_key(info.session_id.as_str()) && self.is_online(machine, now) {
                let row = Row {
                    machine,
                    info,
                    handed: true,
                };
                by_id.insert(&info.session_id, (now, row));
            }
        }
        by_id.into_values().map(|(_, r)| r).collect()
    }

    /// [`Self::sessions`] with each pin's place in its own machine's list.
    pub fn reported_sessions(&self, now: Instant) -> Vec<FleetSession> {
        let row = |r: Row| FleetSession {
            machine: r.machine.to_owned(),
            info: r.info.clone(),
            offline_since: None,
            placement: (self.placements.get(&r.info.session_id))
                .filter(|(p, _)| !r.handed && p.machine == r.machine)
                .map(|(p, _)| p.clone()),
        };
        let mut out: Vec<FleetSession> = self.rows(now).into_iter().map(row).collect();
        let boards = self.boards(now);
        for row in &mut out {
            let fresh = self.fresh(&row.machine, now);
            self.mark(&mut row.info, &boards, fresh, now);
            let Some(m) = self.moves.get(&row.info.session_id) else {
                continue;
            };
            if m.moving.is_some() {
                row.info.moving = m.moving.clone();
            }
            if row.info.moved_from.is_none() && m.holder.as_deref() == Some(row.machine.as_str()) {
                row.info.moved_from = m.moved_from.clone();
            }
        }
        out.sort_by(|a, b| (&a.machine, &a.info.session_id).cmp(&(&b.machine, &b.info.session_id)));
        out
    }

    pub fn holder(&self, session_id: &str, now: Instant) -> Option<String> {
        self.session(session_id, now).map(|s| s.machine)
    }

    /// When another machine than `machine` holds `session_id` now: whether it lists the session
    /// itself (`false`: a move has only just given it to it). Copies no row, unlike
    /// [`Self::holder`]: it is asked for every batch a view is sent.
    pub fn held_away_from(&self, session_id: &str, machine: &str, now: Instant) -> Option<bool> {
        (self.rows(now).iter())
            .find(|r| r.info.session_id == session_id && r.machine != machine)
            .map(|r| !r.handed)
    }

    /// `session_id`'s row as views see it, with the machine holding it.
    pub fn session(&self, session_id: &str, now: Instant) -> Option<FleetSession> {
        self.sessions(now)
            .into_iter()
            .find(|s| s.info.session_id == session_id)
    }

    /// The session `id` names ([`named`]).
    pub fn session_named(&self, id: &str, now: Instant) -> Option<FleetSession> {
        named(&self.sessions(now), &self.offline_sessions(now), id).cloned()
    }

    /// The session `id` names among those listed, offline ones too.
    pub fn listed(&self, id: &str, now: Instant) -> Option<FleetSession> {
        self.session_named(id, now)
            .or_else(|| named(&self.offline_sessions(now), &[], id).cloned())
    }

    /// The sessions of the machines that are there.
    pub fn there(&self, now: Instant) -> Vec<FleetSession> {
        self.sessions(now)
    }

    /// An SSH connection `id` is open (shown in snapshots until [`Registry::ssh_closed`]).
    pub fn ssh_opened(&mut self, id: &str, info: crate::fleet::proto::SshSessionInfo) {
        self.ssh_sessions.insert(id.to_owned(), info);
        self.version = self.version.wrapping_add(1);
    }

    pub fn ssh_closed(&mut self, id: &str) {
        if self.ssh_sessions.remove(id).is_some() {
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Whether a shell may be opened on `machine` (online, its agent lists `ssh` and reports a
    /// host key, its `allow_from` names `from`), asked by machine `asker` (which must list `ssh`
    /// too) or by the admin's view (`None`). `from` is the asker's label (`machine NAME`).
    pub fn ssh_allowed(
        &self,
        machine: &str,
        asker: Option<&str>,
        from: &str,
        now: Instant,
    ) -> Result<(), TunnelRefusal> {
        let e = self
            .machines
            .get(machine)
            .ok_or_else(|| TunnelRefusal::UnknownMachine(machine.into()))?;
        if !self.online(e, now) {
            return Err(TunnelRefusal::Offline(machine.into()));
        }
        let takes = |e: &Entry| {
            e.report.capabilities.iter().any(|c| c == capability::SSH)
                && e.report.ssh_host_key.is_some()
        };
        if !takes(e) {
            return Err(TunnelRefusal::NoShell(machine.into()));
        }
        if !crate::fleet::ssh::allows(&e.report.ssh_allow_from, from) {
            return Err(TunnelRefusal::ShellNotAllowed(machine.into(), from.into()));
        }
        if let Some(a) = asker {
            if !self.machines.get(a).is_some_and(takes) {
                return Err(TunnelRefusal::AskerNoShell(a.into()));
            }
        }
        Ok(())
    }

    /// Every machine that takes shells, with its host key, but `except` (the asker).
    pub fn ssh_hosts(
        &self,
        except: Option<&str>,
        now: Instant,
    ) -> Vec<crate::fleet::proto::SshHost> {
        self.machines
            .iter()
            .filter(|(name, _)| except != Some(name.as_str()))
            .filter(|(_, e)| e.report.capabilities.iter().any(|c| c == capability::SSH))
            .filter_map(|(name, e)| {
                Some(crate::fleet::proto::SshHost {
                    name: name.clone(),
                    host_key: e
                        .report
                        .ssh_host_key
                        .as_deref()
                        .and_then(crate::fleet::ssh::hostkey::valid_public)?,
                    online: self.online(e, now),
                    location: e.report.location,
                })
            })
            .collect()
    }

    /// `machine`'s location, as its agent last reported it.
    pub fn location(&self, machine: &str) -> Option<crate::fleet::proto::MachineLocation> {
        self.machines.get(machine).and_then(|e| e.report.location)
    }

    /// How far the owner's time is from UTC, in seconds, by the machine they work at (`local`): the one
    /// heard from last, also while it is away. `None`: none has said.
    pub fn owner_offset(&self) -> Option<i32> {
        let local = Some(crate::fleet::proto::MachineLocation::Local);
        let theirs = self
            .machines
            .values()
            .filter(|e| e.report.location == local);
        let said = theirs.filter_map(|e| Some((e.seen_ms, e.report.utc_offset?)));
        said.max_by_key(|(at, _)| *at).map(|(_, o)| o)
    }

    /// Whether a view may open an attach stream to `machine`: it is online and its agent opens
    /// them.
    pub fn attach_allowed(&self, machine: &str, now: Instant) -> Result<(), TunnelRefusal> {
        let e = self
            .machines
            .get(machine)
            .ok_or_else(|| TunnelRefusal::UnknownMachine(machine.into()))?;
        if !self.online(e, now) {
            return Err(TunnelRefusal::Offline(machine.into()));
        }
        if !e
            .report
            .capabilities
            .iter()
            .any(|x| x == capability::ATTACH)
        {
            return Err(TunnelRefusal::NoAttach(machine.into()));
        }
        Ok(())
    }

    /// Whether a view may open a tunnel to `port` on `machine`: the machine is online, opens
    /// tunnels, and one of its sessions lists the port (or `any_port` is asked and allowed).
    pub fn tunnel_allowed(
        &self,
        machine: &str,
        port: u16,
        any_port: bool,
        now: Instant,
    ) -> Result<(), TunnelRefusal> {
        let e = self
            .machines
            .get(machine)
            .ok_or_else(|| TunnelRefusal::UnknownMachine(machine.into()))?;
        if !self.online(e, now) {
            return Err(TunnelRefusal::Offline(machine.into()));
        }
        let has = |c: &str| e.report.capabilities.iter().any(|x| x == c);
        if !has(capability::TUNNEL) {
            return Err(TunnelRefusal::NoTunnels(machine.into()));
        }
        if any_port {
            return if has(capability::TUNNEL_ANY_PORT) {
                Ok(())
            } else {
                Err(TunnelRefusal::NoAnyPort(machine.into()))
            };
        }
        let owned = e
            .report
            .sessions
            .iter()
            .any(|s| s.ports.iter().any(|p| p.port == port));
        if owned {
            Ok(())
        } else {
            Err(TunnelRefusal::NotOwned(machine.into(), port))
        }
    }

    /// `machine`'s own name for `repo` (a name or a GitHub project).
    pub fn repo_name(&self, machine: &str, repo: &str) -> Option<String> {
        let e = self.machines.get(machine)?;
        placement::repo_name(&e.report, repo).map(str::to_owned)
    }

    /// Whether any machine, online or not, reports a copy of `repo`.
    pub fn knows_repo(&self, repo: &str) -> bool {
        self.machines
            .values()
            .any(|e| placement::has_repo(&e.report, repo))
    }

    /// What `machine` clones to start in `repo` (a name or a GitHub project): none when it has
    /// a copy, else the GitHub project another machine's copy comes from (or `repo` itself).
    pub fn clone_for(&self, machine: &str, repo: &str) -> Option<String> {
        self.repo_name(machine, repo)
            .is_none()
            .then(|| {
                let candidates: Vec<Candidate<'_>> = self
                    .machines
                    .iter()
                    .map(|(name, e)| Candidate {
                        name,
                        report: &e.report,
                        online: true,
                        pending: 0.0,
                    })
                    .collect();
                placement::clone_source(&candidates, repo)
            })
            .flatten()
    }

    /// Pick a machine for a new session in `repo`, and say why; one picked automatically (or
    /// by location) must also list `needs` (a forced one that lacks it is refused when the command is queued).
    /// Queue the dispatch with [`Registry::enqueue_placed`] (under the same lock) so its weight
    /// counts on the machine.
    pub fn place(
        &mut self,
        repo: &str,
        requested: placement::Target<'_>,
        needs: &str,
        now: Instant,
    ) -> Result<Placement, PlacementError> {
        self.place_among(
            repo,
            requested,
            placement::Work::ByProject,
            &[needs],
            now,
            &|_| true,
        )
    }

    /// [`Registry::place`] among the machines `allowed` passes only (a forced one too: one it
    /// refuses is unknown here), needing every capability in `needs`.
    pub fn place_among(
        &mut self,
        repo: &str,
        requested: placement::Target<'_>,
        work: placement::Work,
        needs: &[&str],
        now: Instant,
        allowed: &dyn Fn(&MachineReport) -> bool,
    ) -> Result<Placement, PlacementError> {
        let candidates: Vec<Candidate<'_>> = self
            .machines
            .iter()
            .filter(|(_, e)| allowed(&e.report))
            .filter(|(_, e)| {
                matches!(requested, placement::Target::Machine(_))
                    || needs
                        .iter()
                        .all(|n| e.report.capabilities.iter().any(|c| c == n))
            })
            .map(|(name, e)| Candidate {
                name,
                report: &e.report,
                online: self.online(e, now),
                pending: e
                    .placed
                    .iter()
                    .filter(|p| {
                        now.saturating_duration_since(p.at) < PROVISIONAL_FOR
                            || self.pending.contains_key(&p.command)
                    })
                    .map(|p| p.weight)
                    .sum(),
            })
            .collect();
        let chosen = placement::choose(
            &candidates,
            &placement::Request {
                repo,
                requested,
                weights: &self.weights,
                work,
                is_light: &|s| self.is_light(s),
                round_robin: self.round_robin,
            },
        )?;
        self.round_robin = self.round_robin.wrapping_add(1);
        Ok(chosen)
    }

    /// [`Registry::enqueue`] a dispatch on the machine `placed` chose; its weight counts there
    /// until a report lists the session it started, it fails, or [`PROVISIONAL_FOR`] passes with
    /// no answer awaited.
    pub fn enqueue_placed(
        &mut self,
        placed: &Placement,
        command: Command,
        now: Instant,
    ) -> Result<(String, oneshot::Receiver<CommandResult>), EnqueueError> {
        let (id, rx) = self.enqueue(&placed.machine, command, now)?;
        if let Some(e) = self.machines.get_mut(&placed.machine) {
            e.placed.push(Placed {
                command: id.clone(),
                session: None,
                weight: placed.weight,
                at: now,
            });
        }
        Ok((id, rx))
    }

    /// Queue `command` for `machine` (online, with the capability the command needs) and wake
    /// its poll. The receiver gets the agent's result.
    pub fn enqueue(
        &mut self,
        machine: &str,
        command: Command,
        now: Instant,
    ) -> Result<(String, oneshot::Receiver<CommandResult>), EnqueueError> {
        if !self
            .machines
            .get(machine)
            .is_some_and(|e| self.online(e, now))
        {
            return Err(EnqueueError::Offline(machine.to_string()));
        }
        let e = self
            .machines
            .get_mut(machine)
            .ok_or_else(|| EnqueueError::Offline(machine.to_string()))?;
        let needed = command
            .capability()
            .ok_or_else(|| EnqueueError::Unsupported(machine.to_string()))?;
        if !e.report.capabilities.iter().any(|c| c == needed) {
            return Err(EnqueueError::Unsupported(machine.to_string()));
        }
        let id = format!("c{}-{}", self.boot, self.next_id);
        self.next_id += 1;
        let starts = matches!(command, Command::Dispatch { .. });
        let ends = match &command {
            Command::Stop { session_id }
            | Command::Remove { session_id }
            | Command::RemoveFinished { session_id, .. } => Some(session_id.clone()),
            _ => None,
        };
        let removes = match &command {
            Command::Stop { .. } => None,
            _ => ends.clone(),
        };
        e.queue.push_back(QueuedCommand {
            id: id.clone(),
            command,
        });
        e.notify.notify_one();
        let (tx, rx) = oneshot::channel();
        self.pending.insert(
            id.clone(),
            Pending {
                machine: machine.to_string(),
                tx,
                starts,
                ends,
                removes,
            },
        );
        Ok((id, rx))
    }

    /// The session the command `id` removes from `machine`, which nobody has answered yet. `None`
    /// for one a move handed to another machine: only its old copy goes.
    pub fn removing(&self, machine: &str, id: &str) -> Option<String> {
        let p = self.pending.get(id).filter(|p| p.machine == machine)?;
        let session = p.removes.as_ref()?;
        let holder = self.moves.get(session).and_then(|m| m.holder.as_deref());
        holder.is_none_or(|h| h == machine).then(|| session.clone())
    }

    /// Deliver an agent's result; false when the command is unknown, already answered or
    /// belongs to another machine. A new session in it is listed from `now` on.
    pub fn complete(
        &mut self,
        machine: &str,
        id: &str,
        result: CommandResult,
        now: Instant,
    ) -> bool {
        let (starts, ends) = match self.pending.get(id) {
            Some(p) if p.machine == machine => (p.starts, p.ends.clone()),
            _ => return false,
        };
        // A dispatch that failed started nothing: its placement no longer counts. One that
        // worked counts until a report lists its session.
        if let (true, Some(e)) = (starts, self.machines.get_mut(machine)) {
            let session = result
                .session
                .as_ref()
                .map(|s| s.session_id.clone())
                .or_else(|| result.session_id.clone());
            match (result.ok, session) {
                (true, Some(sid)) => {
                    if let Some(p) = e.placed.iter_mut().find(|p| p.command == id) {
                        p.session = Some(sid);
                        p.at = now;
                    }
                }
                (true, None) => {}
                (false, _) => e.placed.retain(|p| p.command != id),
            }
        }
        if let (true, Some(gone), Some(e)) = (result.ok, ends, self.machines.get_mut(machine)) {
            let before = e.provisional.len();
            e.provisional.retain(|(s, _)| s.session_id != gone);
            if e.provisional.len() != before {
                self.version = self.version.wrapping_add(1);
            }
        }
        // A session another online machine reports is that machine's: no row for it here.
        let elsewhere = result.session.as_ref().is_some_and(|new| {
            self.machines.iter().any(|(name, e)| {
                name != machine
                    && self.online(e, now)
                    && e.report
                        .sessions
                        .iter()
                        .any(|s| s.session_id == new.session_id)
            })
        });
        if let (true, true, false, Some(new), Some(e)) = (
            starts,
            result.ok,
            elsewhere,
            result.session.as_ref(),
            self.machines.get_mut(machine),
        ) {
            let known = e
                .report
                .sessions
                .iter()
                .chain(e.provisional.iter().map(|(s, _)| s))
                .any(|s| s.session_id == new.session_id);
            if !known && !new.session_id.is_empty() {
                let mut new = new.clone();
                new.extra.remove("machine");
                plain_ref(&mut new);
                e.provisional.push((new, now));
                self.version = self.version.wrapping_add(1);
            }
        }
        if let Some(p) = self.pending.remove(id) {
            let _ = p.tx.send(result);
        }
        self.ack(machine, &[id.to_string()]);
        true
    }

    /// Forget a command nobody waits for any more (timeout), queued or not. Whether it was still
    /// queued: its machine never got it.
    pub fn cancel(&mut self, id: &str) -> bool {
        let Some(p) = self.pending.remove(id) else {
            return false;
        };
        let Some(e) = self.machines.get_mut(&p.machine) else {
            return false;
        };
        let queued = e.queue.len();
        e.queue.retain(|q| q.id != id);
        e.in_flight.retain(|f| f.command.id != id);
        e.queue.len() < queued
    }

    /// Forget command `id` if its machine hasn't fetched it. Else it isn't handed out again, should
    /// that have been lost on its way, and the answer of a machine that has it still comes.
    pub fn take_back(&mut self, id: &str) -> bool {
        let its = self.pending.get(id).map(|p| &p.machine);
        let Some(e) = its.and_then(|m| self.machines.get_mut(m)) else {
            return false;
        };
        if e.queue.iter().any(|q| q.id == id) {
            return self.cancel(id);
        }
        e.in_flight.retain(|f| f.command.id != id);
        false
    }
}

impl Registry {
    /// Every machine's name, offline ones included.
    pub fn machine_names(&self) -> impl Iterator<Item = &String> {
        self.machines.keys()
    }

    /// Whether `machine` has reported and is online at `now`.
    pub fn is_online(&self, machine: &str, now: Instant) -> bool {
        self.machines
            .get(machine)
            .is_some_and(|e| self.online(e, now))
    }

    /// Sessions seen lately in machines' `peers`.
    pub fn recent(&self) -> &Recent {
        &self.recent
    }

    /// The rev of the last `Peers` queued for `machine` since it came online.
    pub fn peers_sent(&self, machine: &str) -> Option<&str> {
        self.machines
            .get(machine)?
            .peers_sent
            .as_ref()
            .map(|(r, _)| r.as_str())
    }

    /// When the last `Peers` for `machine` was queued ([`Registry::peers_sent`]).
    pub fn peers_sent_at(&self, machine: &str) -> Option<Instant> {
        self.machines
            .get(machine)?
            .peers_sent
            .as_ref()
            .map(|(_, at)| *at)
    }

    /// Queue `Peers { rev, peers }` for `machine`, dropping any queued or in-flight `Peers` for
    /// it first (only the newest matters; nobody waits for its answer).
    pub fn enqueue_peers(
        &mut self,
        machine: &str,
        rev: String,
        peers: Vec<crate::fleet::proto::RemotePeer>,
        now: Instant,
    ) {
        let Some(e) = self.machines.get_mut(machine) else {
            return;
        };
        let is_peers = |c: &QueuedCommand| matches!(c.command, Command::Peers { .. });
        let mut dropped: Vec<String> = e
            .queue
            .iter()
            .filter(|q| is_peers(q))
            .map(|q| q.id.clone())
            .collect();
        dropped.extend(
            e.in_flight
                .iter()
                .filter(|f| is_peers(&f.command))
                .map(|f| f.command.id.clone()),
        );
        e.queue.retain(|q| !is_peers(q));
        e.in_flight.retain(|f| !is_peers(&f.command));
        for id in &dropped {
            self.pending.remove(id);
        }
        let command = Command::Peers {
            rev: rev.clone(),
            peers,
        };
        // Nobody waits for the answer: the agent's next report carries the rev it applied.
        if self.enqueue(machine, command, now).is_ok() {
            if let Some(e) = self.machines.get_mut(machine) {
                e.peers_sent = Some((rev, now));
            }
        }
    }

    /// Re-push snapshots when a peers-capable machine went on- or offline since the last sync.
    pub fn sweep_peers(&mut self, now: Instant) {
        let online: Vec<String> = self
            .machines
            .iter()
            .filter(|(_, e)| {
                self.online(e, now) && e.report.capabilities.iter().any(|c| c == capability::PEERS)
            })
            .map(|(name, _)| name.clone())
            .collect();
        if online != self.peers_online {
            self.peers_online = super::peers::sync(self, None, now);
        }
    }
}

/// Drop a `client_ref` an agent sent that a view could not have (views match on it).
fn plain_ref(s: &mut SessionInfo) {
    if s.client_ref
        .as_deref()
        .is_some_and(|r| !crate::fleet::proto::valid_client_ref(r))
    {
        s.client_ref = None;
    }
}

#[cfg(test)]
mod tests {
    use super::placement::Target;
    use super::*;
    use crate::fleet::proto::{Automated, Cover, Repo, SessionBoard, SessionInfo};

    fn report(sessions: &[&str]) -> MachineReport {
        MachineReport {
            capabilities: vec!["dispatch".into(), "stop".into()],
            repos: vec![Repo {
                name: "app".into(),
                path: "/app".into(),
                project: None,
            }],
            sessions: sessions
                .iter()
                .map(|id| SessionInfo {
                    session_id: id.to_string(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn stop(id: &str) -> Command {
        Command::Stop {
            session_id: id.into(),
        }
    }

    #[test]
    fn stale_machine_drops_its_sessions_but_stays_listed_offline() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1"]), t0);
        assert_eq!(r.snapshot(t0).sessions.len(), 1);
        let late = t0 + Duration::from_secs(16);
        let s = r.snapshot(late);
        assert!(s.sessions.is_empty());
        assert_eq!(s.machines.len(), 1);
        assert!(!s.machines[0].online);
        assert_eq!(r.holder("s1", late), None);
        r.report("a", report(&["s1"]), late);
        assert_eq!(r.holder("s1", late), Some("a".into()));
    }

    fn rows(rows: &[FleetSession]) -> Vec<(&str, &str)> {
        rows.iter()
            .map(|s| (s.machine.as_str(), s.info.session_id.as_str()))
            .collect()
    }

    #[test]
    fn a_session_is_found_by_its_other_ids_but_never_for_an_offline_ones_own() {
        let mut r = Registry::new(Duration::from_secs(10));
        let t0 = Instant::now();
        let mut a = report(&["s1"]);
        a.sessions[0].other_ids = vec!["s2".into(), "s1-now".into()];
        r.report("a", a.clone(), t0);
        r.report("b", report(&["s2"]), t0);
        let found = |r: &Registry, id: &str, at| r.session_named(id, at).map(|s| s.info.session_id);
        assert_eq!(found(&r, "s1-now", t0).as_deref(), Some("s1"));
        assert_eq!(
            found(&r, "s2", t0).as_deref(),
            Some("s2"),
            "its own id wins"
        );
        // b goes offline: s2 is still b's, not the session that also goes by it.
        let later = t0 + Duration::from_secs(11);
        r.report("a", a, later);
        assert_eq!(found(&r, "s2", later), None);
        assert_eq!(r.offline_holder("s2", later), Some("b".into()));
        assert_eq!(found(&r, "s1-now", later).as_deref(), Some("s1"));
    }

    #[test]
    fn an_offline_machines_sessions_stay_listed_offline_until_kept_too_long() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1", "s2"]), t0);
        r.report("b", report(&["s3"]), t0);
        assert!(r.snapshot(t0).offline_sessions.is_empty());
        let late = t0 + Duration::from_secs(16);
        r.report("b", report(&["s3"]), late);
        let snap = r.snapshot(late);
        assert_eq!(rows(&snap.sessions), [("b", "s3")]);
        assert_eq!(rows(&snap.offline_sessions), [("a", "s1"), ("a", "s2")]);
        assert!(snap
            .offline_sessions
            .iter()
            .all(|s| s.offline_since.is_some()));
        assert!(snap.sessions.iter().all(|s| s.offline_since.is_none()));
        // Nothing goes to an offline session; it says where it was.
        assert_eq!(r.holder("s1", late), None);
        assert_eq!(r.offline_holder("s1", late), Some("a".into()));
        assert_eq!(r.offline_holder("s3", late), None);
        let week = t0 + OFFLINE_KEEP + Duration::from_secs(1);
        r.report("b", report(&["s3"]), week);
        assert!(r.snapshot(week).offline_sessions.is_empty());
        assert_eq!(
            r.snapshot(week).machines.len(),
            2,
            "the machine stays listed"
        );
    }

    #[test]
    fn a_machine_back_lists_its_sessions_live_and_the_missing_ones_reconnecting_for_a_while() {
        // Heard from often enough through the grace: a long staleness window here.
        let stale = RECONNECT_GRACE * 2;
        let t0 = Instant::now();
        let mut r = Registry::new(stale);
        r.report("a", report(&["s1", "s2", "s3"]), t0);
        let back = t0 + stale + Duration::from_secs(1);
        // Its agent restored s1 first; s2 follows in a later report; s3 never comes back.
        r.report("a", report(&["s1"]), back);
        let snap = r.snapshot(back);
        assert_eq!(rows(&snap.sessions), [("a", "s1")]);
        assert_eq!(rows(&snap.offline_sessions), [("a", "s2"), ("a", "s3")]);
        let later = back + Duration::from_secs(5);
        r.report("a", report(&["s1", "s2"]), later);
        assert_eq!(rows(&r.snapshot(later).offline_sessions), [("a", "s3")]);
        let before_end = r.snapshot_json(later);
        let done = back + RECONNECT_GRACE;
        assert!(
            r.snapshot(done).offline_sessions.is_empty(),
            "gone after the grace"
        );
        assert_ne!(
            before_end,
            r.snapshot_json(done),
            "the grace ending changes the snapshot"
        );
        r.report("a", report(&["s1", "s2"]), done);
        assert!(r.snapshot(done).offline_sessions.is_empty());
    }

    #[test]
    fn a_heartbeat_keeps_a_machine_online_but_brings_none_back() {
        let t0 = Instant::now();
        let at = |secs| t0 + Duration::from_secs(secs);
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1", "s2"]), t0);
        // Reports may be slow: polls carry it.
        for secs in [10, 20, 30] {
            r.touch("a", at(secs));
        }
        assert_eq!(
            rows(&r.snapshot(at(30)).sessions),
            [("a", "s1"), ("a", "s2")]
        );
        // Silent, then polling again.
        assert!(r.touch("a", at(60)).is_some(), "its poll is still woken");
        let snap = r.snapshot(at(60));
        assert!(!snap.machines[0].online);
        assert!(snap.sessions.is_empty());
        assert_eq!(rows(&snap.offline_sessions), [("a", "s1"), ("a", "s2")]);
        let stop = Command::Stop {
            session_id: "s1".into(),
        };
        assert!(matches!(
            r.enqueue("a", stop, at(60)),
            Err(EnqueueError::Offline(_))
        ));
        assert_eq!(
            r.unheard_for("a", at(60)),
            Some(Duration::from_secs(30)),
            "since the last that counted"
        );
        r.report("a", report(&["s1"]), at(61));
        let snap = r.snapshot(at(61));
        assert_eq!(rows(&snap.sessions), [("a", "s1")]);
        assert_eq!(rows(&snap.offline_sessions), [("a", "s2")], "reconnecting");
    }

    #[test]
    fn a_session_another_machine_holds_is_not_listed_offline() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1"]), t0);
        let late = t0 + Duration::from_secs(16);
        r.report("b", report(&["s1"]), late);
        let snap = r.snapshot(late);
        assert_eq!(rows(&snap.sessions), [("b", "s1")]);
        assert!(snap.offline_sessions.is_empty());
    }

    #[test]
    fn known_sessions_survive_a_restart_offline_until_the_machine_is_heard_from() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1", "s2"]), t0);
        let known = r.known(t0);
        let json = serde_json::to_string(&known).unwrap();
        let mut fresh = Registry::new(Duration::from_secs(15));
        fresh.restore(serde_json::from_str(&json).unwrap(), t0);
        let snap = fresh.snapshot(t0);
        assert!(snap.sessions.is_empty());
        assert_eq!(snap.machines.len(), 1);
        assert!(!snap.machines[0].online, "offline until heard from");
        assert_eq!(rows(&snap.offline_sessions), [("a", "s1"), ("a", "s2")]);
        // Back: what it lists is live, the rest reconnecting.
        fresh.report("a", report(&["s2"]), t0);
        let snap = fresh.snapshot(t0);
        assert_eq!(rows(&snap.sessions), [("a", "s2")]);
        assert_eq!(rows(&snap.offline_sessions), [("a", "s1")]);
    }

    #[test]
    fn known_keeps_what_an_offline_row_needs_and_its_key_ignores_load() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut rep = report(&["s1"]);
        rep.load.load1 = Some(1.5);
        rep.resources.disk_free_bytes = Some(1 << 30);
        r.report("a", rep.clone(), t0);
        let k = r.known(t0);
        let saved = &k.machines[0];
        assert_eq!(saved.seen_ms % 60_000, 0, "rounded to the minute");
        assert_eq!(saved.report.load, Default::default());
        assert_eq!(saved.report.resources, Default::default());
        assert!(saved.report.repos.is_empty());
        assert_eq!(saved.report.capabilities, rep.capabilities);
        assert_eq!(saved.report.sessions.len(), 1);
        let key = r.known_key(t0);
        // A heartbeat report with other numbers: nothing worth saving changed.
        let mut busier = rep.clone();
        busier.load.load1 = Some(7.0);
        busier.resources.disk_free_bytes = Some(1 << 20);
        let t1 = t0 + Duration::from_secs(1);
        r.report("a", busier, t1);
        assert_eq!(r.known_key(t1), key);
        let t2 = t0 + Duration::from_secs(2);
        r.report("a", report(&["s1", "s2"]), t2);
        let listed = r.known_key(t2);
        assert_ne!(listed, key, "a new session");
        let off = t2 + Duration::from_secs(16);
        assert_ne!(r.known_key(off), listed, "going offline");
    }

    #[test]
    fn a_restored_machine_takes_no_commands_and_a_heartbeat_alone_does_not_make_it_live() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1"]), t0);
        let known = r.known(t0);
        let mut fresh = Registry::new(Duration::from_secs(15));
        fresh.restore(known, t0);
        let stop = || Command::Stop {
            session_id: "s1".into(),
        };
        assert!(matches!(
            fresh.enqueue("a", stop(), t0),
            Err(EnqueueError::Offline(_))
        ));
        assert!(fresh.touch("a", t0).is_some(), "its poll is still woken");
        let snap = fresh.snapshot(t0);
        assert!(snap.sessions.is_empty(), "the saved sessions are not live");
        assert!(!snap.machines[0].online);
        assert_eq!(rows(&snap.offline_sessions), [("a", "s1")]);
        assert!(matches!(
            fresh.enqueue("a", stop(), t0),
            Err(EnqueueError::Offline(_))
        ));
        assert!(
            fresh
                .unheard_for("a", t0)
                .is_some_and(|d| d >= r.unheard_for("a", t0).unwrap()),
            "the time before the restart counts"
        );
        // Its first real report makes it live.
        fresh.report("a", report(&["s1"]), t0);
        assert_eq!(rows(&fresh.snapshot(t0).sessions), [("a", "s1")]);
        assert!(fresh.enqueue("a", stop(), t0).is_ok());
    }

    #[test]
    fn a_machine_kept_too_long_is_neither_restored_with_sessions_nor_saved() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let old = crate::util::unix_ms(std::time::SystemTime::now())
            - u64::try_from((OFFLINE_KEEP + Duration::from_secs(60)).as_millis()).unwrap();
        r.restore(
            Known {
                machines: vec![KnownMachine {
                    name: "a".into(),
                    seen_ms: old,
                    report: report(&["s1"]),
                }],
            },
            t0,
        );
        assert!(r.snapshot(t0).offline_sessions.is_empty());
        assert!(r.known(t0).machines.is_empty());
    }

    #[test]
    fn a_machines_profiles_and_session_profiles_reach_views() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut rep = report(&["s1"]);
        rep.sessions[0].profile = Some("claude-work".into());
        rep.sessions[0].profile_label = Some("Work".into());
        rep.profiles = vec![crate::fleet::proto::ProfileInfo {
            id: "claude-work".into(),
            label: "Work".into(),
            default: true,
            ..Default::default()
        }];
        r.report("a", rep, t0);
        let snap = r.snapshot(t0);
        assert_eq!(snap.machines[0].profiles[0].id, "claude-work");
        assert_eq!(
            snap.sessions[0].info.profile.as_deref(),
            Some("claude-work")
        );
        let v = serde_json::to_value(&snap).unwrap();
        assert_eq!(v["sessions"][0]["profile_label"], "Work");
        // A machine without profiles looks as before.
        r.report("b", report(&[]), t0);
        let v = serde_json::to_value(r.snapshot(t0)).unwrap();
        let b = v["machines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "b")
            .unwrap();
        assert!(b.get("profiles").is_none());
    }

    #[test]
    fn the_snapshot_says_this_server_forwards_profiles_and_pairs_tunnels() {
        let t0 = Instant::now();
        let r = Registry::new(Duration::from_secs(15));
        let snap = r.snapshot(t0);
        assert_eq!(
            snap.server_capabilities,
            [
                "automated",
                "pin_order",
                "profiles",
                "question_pictures",
                "transcript_at",
                "tunnel",
                "weights",
                "attach",
                "home_folder",
                "session_model",
                "respawn",
                "ssh",
                "reply_once",
                "reply_as_shown",
                "reply_after",
                "peek_wrote",
                "remove_away",
            ]
        );
        let v = serde_json::to_value(&snap).unwrap();
        assert_eq!(
            v["server_capabilities"],
            serde_json::json!([
                "automated",
                "pin_order",
                "profiles",
                "question_pictures",
                "transcript_at",
                "tunnel",
                "weights",
                "attach",
                "home_folder",
                "session_model",
                "respawn",
                "ssh",
                "reply_once",
                "reply_as_shown",
                "reply_after",
                "peek_wrote",
                "remove_away"
            ])
        );
        // An older server's snapshot has none: views offer no profile choice through it.
        let old: Snapshot =
            serde_json::from_value(serde_json::json!({"machines": [], "sessions": []})).unwrap();
        assert!(old.server_capabilities.is_empty());
    }

    #[test]
    fn session_moving_machines_is_one_row_held_by_the_first_claimant() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("b", report(&["s1"]), s(0));
        r.report("a", report(&["s1"]), s(1));
        r.report("b", report(&["s1"]), s(2));
        let rows = r.snapshot(s(3)).sessions;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].machine, "b");
        assert_eq!(r.holder("s1", s(3)), Some("b".into()));
        // b lets go of it: a holds it, and b reporting it again doesn't take it back.
        r.report("b", report(&[]), s(4));
        assert_eq!(r.holder("s1", s(4)), Some("a".into()));
        r.report("b", report(&["s1"]), s(5));
        assert_eq!(r.holder("s1", s(5)), Some("a".into()));
    }

    #[test]
    fn a_committed_move_hands_the_session_to_its_target() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("laptop", report(&["s1"]), s(0));
        r.report("mini-1", report(&[]), s(0));
        let v = r.version();
        r.set_moves(HashMap::from([(
            "s1".to_string(),
            MoveOverlay {
                holder: Some("mini-1".into()),
                moving: None,
                moved_from: Some("laptop".into()),
                arrival: Arrival::Awaited,
            },
        )]));
        assert_ne!(r.version(), v, "views see it");
        // The target doesn't list it yet: the laptop's row shows on the target.
        let rows = r.snapshot(s(1)).sessions;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].machine, "mini-1");
        assert_eq!(rows[0].info.moved_from.as_deref(), Some("laptop"));
        assert_eq!(r.holder("s1", s(1)), Some("mini-1".into()));
        // It does: its own row, whoever claimed the id first.
        r.report("mini-1", report(&["s1"]), s(2));
        assert_eq!(r.snapshot(s(2)).sessions.len(), 1);
        assert_eq!(r.holder("s1", s(2)), Some("mini-1".into()));
        // The target offline: no row, and nothing goes to the laptop.
        r.report("laptop", report(&["s1"]), s(20));
        assert!(r.snapshot(s(20)).sessions.is_empty());
        assert_eq!(r.holder("s1", s(20)), None);
    }

    #[test]
    fn an_old_copy_never_brings_a_removed_session_back() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        let to = |arrival| {
            let m = MoveOverlay {
                holder: Some("mini-1".into()),
                moving: None,
                moved_from: Some("laptop".into()),
                arrival,
            };
            HashMap::from([("s1".to_string(), m)])
        };
        let rows = |r: &Registry, at| r.snapshot(at).sessions.len();
        let mut r = Registry::new(Duration::from_secs(15));
        // The laptop's cleanup gave up: it lists its old copy for good.
        r.report("laptop", report(&["s1"]), s(0));
        r.report("mini-1", report(&[]), s(0));
        r.set_moves(to(Arrival::Awaited));
        assert_eq!(rows(&r, s(1)), 1, "stands in until it runs there");
        r.set_moves(to(Arrival::Arriving));
        assert_eq!(rows(&r, s(1)), 1, "and until it is listed there");
        r.report("mini-1", report(&["s1"]), s(2));
        assert_eq!(rows(&r, s(2)), 1);
        // Removed there, however soon.
        r.report("mini-1", report(&[]), s(3));
        assert_eq!(rows(&r, s(3)), 0);
        assert_eq!(r.holder("s1", s(3)), None);
        r.set_moves(to(Arrival::Arrived));
        assert_eq!(rows(&r, s(4)), 0);
        // Nor when the machine with the old copy goes offline.
        r.report("mini-1", report(&[]), s(20));
        let snap = r.snapshot(s(21));
        assert!(snap.sessions.is_empty() && snap.offline_sessions.is_empty());
        // A server that has just started knows it from the move alone.
        let mut r = Registry::new(Duration::from_secs(15));
        r.set_moves(to(Arrival::Arrived));
        r.report("laptop", report(&["s1"]), s(0));
        r.report("mini-1", report(&[]), s(0));
        assert_eq!(rows(&r, s(1)), 0);
    }

    #[test]
    fn a_holder_back_from_offline_claims_afresh() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1"]), s(0));
        r.report("b", report(&["s1"]), s(1));
        r.report("b", report(&["s1"]), s(14));
        assert_eq!(r.holder("s1", s(20)), Some("b".into()));
        r.report("a", report(&["s1"]), s(20));
        assert_eq!(r.holder("s1", s(21)), Some("b".into()));
    }

    #[test]
    fn enqueue_needs_online_and_capability() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        assert!(matches!(
            r.enqueue("a", stop("s"), t0),
            Err(EnqueueError::Offline(_))
        ));
        r.report("a", report(&[]), t0);
        assert!(matches!(
            r.enqueue(
                "a",
                Command::Remove {
                    session_id: "s".into()
                },
                t0
            ),
            Err(EnqueueError::Unsupported(_))
        ));
        assert!(matches!(
            r.enqueue("a", Command::Unsupported, t0),
            Err(EnqueueError::Unsupported(_))
        ));
        assert!(matches!(
            r.enqueue("a", stop("s"), t0 + Duration::from_secs(20)),
            Err(EnqueueError::Offline(_))
        ));
        let (id, _rx) = r.enqueue("a", stop("s"), t0).unwrap();
        let cmds = r.take_commands("a");
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].id, id);
        assert!(r.take_commands("a").is_empty());
    }

    #[tokio::test]
    async fn results_reach_the_waiter_only_from_the_owning_machine() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&[]), t0);
        r.report("b", report(&[]), t0);
        let (id, rx) = r.enqueue("a", stop("s"), t0).unwrap();
        assert!(!r.complete("b", &id, CommandResult::default(), t0));
        assert!(r.complete(
            "a",
            &id,
            CommandResult {
                ok: true,
                ..Default::default()
            },
            t0
        ));
        assert!(rx.await.unwrap().ok);
        assert!(!r.complete("a", &id, CommandResult::default(), t0));
    }

    #[test]
    fn cancel_removes_a_queued_command() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&[]), t0);
        let (id, _rx) = r.enqueue("a", stop("s"), t0).unwrap();
        assert!(r.cancel(&id), "never handed out");
        assert!(r.take_commands("a").is_empty());
        assert!(!r.complete("a", &id, CommandResult::default(), t0));
        for acks in [true, false] {
            let (id, _rx) = r.enqueue("a", stop("s"), t0).unwrap();
            let got = if acks {
                r.deliver("a")
            } else {
                r.take_commands("a")
            };
            assert_eq!(got.len(), 1);
            assert!(!r.cancel(&id), "its machine has it");
        }
    }

    #[test]
    fn a_command_taken_back_goes_out_no_more_and_whoever_has_it_may_answer() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&[]), t0);
        let (id, _rx) = r.enqueue("a", stop("s"), t0).unwrap();
        assert!(r.take_back(&id));
        assert!(r.deliver("a").is_empty());
        let (id, _rx) = r.enqueue("a", stop("s"), t0).unwrap();
        assert_eq!(r.deliver("a").len(), 1);
        assert!(!r.take_back(&id), "its machine may have it");
        assert!(r.deliver("a").is_empty(), "not again");
        assert!(r.complete("a", &id, CommandResult::default(), t0));
    }

    #[test]
    fn session_machine_key_is_dropped_so_snapshot_round_trips() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut rep = report(&["s1"]);
        rep.sessions[0]
            .extra
            .insert("machine".into(), serde_json::json!("spoof"));
        r.report("a", rep, t0);
        let text = serde_json::to_string(&r.snapshot(t0)).unwrap();
        let back: Snapshot = serde_json::from_str(&text).unwrap();
        assert_eq!(back.sessions[0].machine, "a");
    }

    #[test]
    fn snapshot_json_is_shared_until_something_changes() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1"]), t0);
        let first = r.snapshot_json(t0);
        assert_eq!(*first, serde_json::to_string(&r.snapshot(t0)).unwrap());
        assert!(Arc::ptr_eq(
            &first,
            &r.snapshot_json(t0 + Duration::from_secs(1))
        ));
        let late = t0 + Duration::from_secs(16);
        let offline = r.snapshot_json(late);
        assert_eq!(*offline, serde_json::to_string(&r.snapshot(late)).unwrap());
        assert_ne!(first, offline, "going offline is a change");
        r.report("a", report(&["s1", "s2"]), late);
        let more = r.snapshot_json(late);
        assert_eq!(*more, serde_json::to_string(&r.snapshot(late)).unwrap());
        assert_ne!(offline, more);
    }

    #[test]
    fn the_servers_automated_tag_is_the_one_listed() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut rep = report(&["s1"]);
        rep.sessions[0].automated = Some(Automated::default());
        r.report("a", rep, t0);
        assert_eq!(r.snapshot(t0).sessions[0].info.automated, None);
        let tag = Automated {
            waiting_on: Some("chat".into()),
            ..Default::default()
        };
        r.set_automated("s1", Some(tag.clone()));
        assert_eq!(r.automated("s1"), Some(&tag));
        assert_eq!(r.snapshot(t0).sessions[0].info.automated, Some(tag.clone()));
        let late = t0 + Duration::from_secs(16);
        assert_eq!(
            r.snapshot(late).offline_sessions[0].info.automated,
            Some(tag)
        );
    }

    #[test]
    fn automated_sessions_and_assistants_are_light() {
        let mut r = Registry::new(Duration::from_secs(15));
        let board = |live, manages: &[&str]| SessionInfo {
            session_id: "s1".into(),
            board: Some(crate::fleet::proto::SessionBoard {
                live,
                manages: manages.iter().map(|m| (*m).to_owned()).collect(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(r.is_light(&board(true, &["s2"])));
        assert!(!r.is_light(&board(false, &["s2"])), "nobody keeps it now");
        assert!(!r.is_light(&board(true, &[])), "it looks after nobody");
        r.set_automated("s1", Some(Automated::default()));
        assert!(r.is_light(&board(false, &[])));
    }

    #[test]
    fn running_light_sessions_take_little_of_a_light_machine() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut m = report(&["s1", "s2", "s3"]);
        m.role = Some(crate::fleet::proto::MachineRole::Light);
        for s in &mut m.sessions {
            s.state = crate::fleet::proto::SessionState::Working;
        }
        r.report("light", m, t0);
        let busy = |r: &mut Registry| {
            let (at, light) = (Target::Machine("light"), placement::Work::Light);
            let p = r.place_among("app", at, light, &["dispatch"], t0, &|_| true);
            p.unwrap().busy
        };
        assert_eq!(busy(&mut r), 7.0, "three medium ones and the new one");
        r.set_automated("s1", Some(Automated::default()));
        r.set_automated("s2", Some(Automated::default()));
        assert_eq!(busy(&mut r), 5.0);
    }

    #[test]
    fn automated_tagging_changes_the_snapshot_json() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1"]), t0);
        let before = r.snapshot_json(t0);
        assert!(!before.contains(r#""automated":"#), "omitted when untagged");
        r.set_automated("s1", Some(Automated::default()));
        let tagged = r.snapshot_json(t0);
        assert!(tagged.contains(r#""automated":{}"#), "{tagged}");
        r.set_automated("s1", None);
        assert_eq!(*r.snapshot_json(t0), *before);
    }

    /// `s1` on `a`, at the dialog `d1`.
    fn at_dialog(id: Option<&str>) -> MachineReport {
        let mut rep = report(&["s1"]);
        let s = &mut rep.sessions[0];
        s.profile = Some("default".into());
        s.state = crate::fleet::proto::SessionState::Blocked;
        s.needs = Some("answer: Which one?".into());
        s.dialog = id.map(str::to_owned);
        rep
    }

    /// What a session that an assistant looks after waits for, and since when: where that was seen.
    #[test]
    fn whose_alert_tells_of_a_session_says_whether_it_waits() {
        let t0 = Instant::now();
        let now = crate::util::now_ms();
        let mut r = Registry::new(Duration::from_secs(1000));
        let with = AlertsWith {
            list: "shop".into(),
            session: "lead".into(),
            ..AlertsWith::default()
        };
        let set = |r: &mut Registry, on: bool, let_go: bool| {
            let alerts = on.then(|| ("s1".to_owned(), with.clone()));
            let let_go = let_go.then(|| "s1".to_owned()).into_iter().collect();
            r.set_alerts(alerts.into_iter().collect(), let_go, |_| true)
        };
        let s1 = |r: &Registry| r.snapshot(t0).sessions[0].info.clone();
        r.report("a", at_dialog(Some("d1")), t0);
        assert!(set(&mut r, true, false) && !set(&mut r, true, false));
        let a = s1(&r).alerts_with.unwrap();
        assert!(
            a.waits && a.since.is_none(),
            "it was there before the server"
        );
        r.report("a", report(&["s1"]), t0);
        assert_eq!(s1(&r).alerts_with, Some(with.clone()));
        r.report("a", at_dialog(None), t0);
        let a = s1(&r).alerts_with.unwrap();
        assert!(a.waits && a.since.is_some_and(|at| at >= now));
        assert!(r.looked_after("s1").is_some() && !s1(&r).own_again);
        // Nobody else tells of it: that holds as long as it asks, and no longer once it is looked after.
        set(&mut r, false, true);
        set(&mut r, false, false);
        assert!(s1(&r).own_again && s1(&r).alerts_with.is_none());
        // It has no tag to take off: the view would offer that.
        assert!(!s1(&r).handed_over);
        set(&mut r, true, false);
        set(&mut r, false, false);
        assert!(!s1(&r).own_again);
    }

    /// `lead` on `b`, with a live board that looks after `s1` and has these waits.
    fn lead(covers: Vec<Cover>) -> MachineReport {
        let mut rep = report(&["lead"]);
        let s = &mut rep.sessions[0];
        s.name = "shop lead".into();
        s.profile = Some("default".into());
        s.board = Some(SessionBoard {
            waiting: 1,
            live: true,
            manages: vec!["s1".into()],
            covers,
            ..Default::default()
        });
        rep
    }

    fn covers_dialog(id: &str) -> Vec<Cover> {
        vec![Cover {
            session: "s1".into(),
            dialog: Some(id.into()),
            ..Default::default()
        }]
    }

    fn with(r: &Registry, now: Instant) -> Option<With> {
        let snap = r.snapshot(now);
        let mut all = snap.sessions.iter().chain(&snap.offline_sessions);
        all.find(|s| s.info.session_id == "s1")
            .unwrap()
            .info
            .with
            .clone()
    }

    #[test]
    fn a_wait_on_another_sessions_board_says_whose() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", at_dialog(Some("d1")), t0);
        assert_eq!(with(&r, t0), None);
        // It has some of its questions, and doesn't look after it.
        let lead = |covers| {
            let mut rep = lead(covers);
            rep.sessions[0].board.as_mut().unwrap().manages.clear();
            rep
        };
        r.report("b", lead(covers_dialog("d1")), t0);
        let on = With {
            name: "shop lead".into(),
            session: "lead".into(),
            pending: false,
        };
        assert_eq!(with(&r, t0), Some(on.clone()));
        // What it is made of stays here, and what an agent says of it itself counts for nothing.
        let json = r.snapshot_json(t0);
        assert!(
            !json.contains("covers") && !json.contains("manages"),
            "{json}"
        );
        let mut own = at_dialog(Some("d2"));
        own.sessions[0].with = Some(on.clone());
        r.report("a", own, t0);
        assert_eq!(with(&r, t0), None, "the next dialog is another wait");
        r.report("a", at_dialog(Some("d1")), t0);
        assert_eq!(with(&r, t0), Some(on));
        // The board's machine goes offline, its session ends, or its board goes stale.
        let late = t0 + Duration::from_secs(16);
        r.report("a", at_dialog(Some("d1")), late);
        assert_eq!(with(&r, late), None, "offline");
        r.report("b", lead(covers_dialog("d1")), late);
        assert!(with(&r, late).is_some());
        r.report("b", report(&[]), late);
        assert_eq!(with(&r, late), None, "gone");
        let mut stale = lead(vec![]);
        stale.sessions[0].board.as_mut().unwrap().live = false;
        r.report("b", stale, late);
        assert_eq!(with(&r, late), None, "stale");
    }

    /// Its machine polls on, but its reports don't come through: nobody knows whether the board
    /// is still kept.
    #[test]
    fn a_board_is_live_only_while_its_machine_reports() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut r = Registry::new(Duration::from_secs(1000));
        let mut rep = lead(vec![]);
        rep.sessions[0].state = crate::fleet::proto::SessionState::Blocked;
        rep.sessions[0].needs = Some("answer the question in that session".into());
        r.report("b", rep.clone(), t0);
        let shown = |r: &Registry, now| {
            let s = r.snapshot(now).sessions[0].info.clone();
            (s.board.unwrap().live, s.guessed)
        };
        r.touch("b", at(119));
        assert_eq!(shown(&r, at(119)), (true, true));
        let early = r.snapshot_json(at(119));
        r.touch("b", at(121));
        assert_eq!(shown(&r, at(121)), (false, false));
        assert_ne!(early, r.snapshot_json(at(121)), "time alone changes it");
        r.report("b", rep, at(130));
        assert_eq!(shown(&r, at(130)), (true, true));
    }

    #[test]
    fn views_are_told_of_a_wait_that_is_only_guessed() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut guessed = |live: bool, needs: &str| {
            let mut rep = lead(vec![]);
            let s = &mut rep.sessions[0];
            s.state = crate::fleet::proto::SessionState::Blocked;
            s.needs = Some(needs.into());
            // By the server's word alone.
            s.guessed = !live;
            s.board.as_mut().unwrap().live = live;
            r.report("b", rep, t0);
            r.snapshot(t0).sessions[0].info.guessed
        };
        assert!(guessed(true, "answer the question in that session"));
        assert!(!guessed(false, "answer the question in that session"));
        assert!(!guessed(true, "answer: Which one? (A / B)"));
    }

    #[test]
    fn a_new_dialog_waits_a_while_for_the_board_of_who_looks_after_it() {
        let at = |s| Duration::from_secs(s);
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(1000));
        r.report("b", lead(vec![]), t0);
        // One that was there at its machine's first report may be old.
        r.report("a", at_dialog(Some("d0")), t0);
        assert_eq!(with(&r, t0), None);
        let pending = |r: &Registry, t| with(r, t).map(|w| w.pending);
        // Its id shows a little later; that is no other dialog.
        r.report("a", report(&["s1"]), t0 + at(10));
        r.report("a", at_dialog(None), t0 + at(20));
        assert_eq!(pending(&r, t0 + at(20)), Some(true));
        r.report("a", at_dialog(Some("d1")), t0 + at(60));
        r.report("b", lead(vec![]), t0 + at(100));
        let early = r.snapshot_json(t0 + at(199));
        assert_eq!(pending(&r, t0 + at(199)), Some(true));
        assert_eq!(pending(&r, t0 + at(200)), None, "over");
        // Time alone changes the shared snapshot.
        assert_ne!(early, r.snapshot_json(t0 + at(200)));
        // The next one has its own.
        r.report("b", lead(vec![]), t0 + at(300));
        r.report("a", at_dialog(Some("d2")), t0 + at(300));
        assert_eq!(pending(&r, t0 + at(300)), Some(true));
        r.report("b", lead(covers_dialog("d2")), t0 + at(310));
        assert_eq!(pending(&r, t0 + at(310)), Some(false));
        r.report("a", report(&[]), t0 + at(320));
        assert!(r.dialogs.is_empty());
    }

    #[test]
    fn a_covered_flag_goes_and_any_other_shows() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut cover = Cover {
            session: "s1".into(),
            flag: Some("Look at the mock".into()),
            ..Default::default()
        };
        let mut rep = waiting(vec![wait("b1", 10)]);
        rep.sessions[0].profile = Some("default".into());
        r.report("a", rep.clone(), t0);
        r.report("b", lead(vec![cover.clone()]), t0);
        let raised = |what: &str| NeedsYou {
            what: what.into(),
            source: FlagSource::Agent,
            ..Default::default()
        };
        r.set_needs_you("s1", Some(raised("Look at the mock")));
        // Its shell's comes out from behind it, which no board has.
        assert_eq!(flag(&r, t0).unwrap().shell_id.as_deref(), Some("b1"));
        rep.sessions[0].shell_waits.clear();
        r.report("a", rep.clone(), t0);
        assert_eq!(flag(&r, t0), None);
        assert_eq!(with(&r, t0).unwrap().session, "lead");
        r.set_needs_you("s1", Some(raised("Unlock the phone")));
        assert_eq!(flag(&r, t0).unwrap().what, "Unlock the phone");
        assert_eq!(with(&r, t0), None);
        // At a question the board doesn't have, it is the owner's, whatever became of its flag.
        r.set_needs_you("s1", Some(raised("Look at the mock")));
        let mut asks = at_dialog(Some("d1"));
        asks.sessions[0].status = None;
        r.report("a", asks.clone(), t0);
        cover.session = "s1".into();
        r.report(
            "b",
            {
                let mut b = lead(vec![cover]);
                b.sessions[0].board.as_mut().unwrap().manages.clear();
                b
            },
            t0,
        );
        assert_eq!((flag(&r, t0), with(&r, t0)), (None, None));
    }

    /// Session `id` moved to machine `on`.
    fn moved(id: &str, on: &str) -> HashMap<String, MoveOverlay> {
        let to = MoveOverlay {
            holder: Some(on.into()),
            moving: None,
            moved_from: None,
            arrival: Arrival::Awaited,
        };
        HashMap::from([(id.to_string(), to)])
    }

    #[test]
    fn a_board_counts_by_the_word_of_the_machine_that_holds_its_session() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        let mut r = Registry::new(Duration::from_secs(1000));
        r.report("a", at_dialog(Some("d1")), t0);
        r.report("b", lead(covers_dialog("d1")), t0);
        assert!(with(&r, t0).is_some());
        // It moved, and its new machine lists it without a board: what the old one says is old.
        r.report("c", report(&["lead"]), s(1));
        assert!(with(&r, s(1)).is_some(), "the first to list it holds it");
        r.set_moves(moved("lead", "c"));
        assert_eq!(with(&r, s(1)), None);
        // Nor does it count while only the old one lists it.
        r.report("c", report(&[]), s(2));
        assert_eq!(with(&r, s(2)), None);
    }

    #[test]
    fn an_automated_sessions_board_has_nothing() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(1000));
        r.report("b", lead(covers_dialog("d1")), t0);
        r.report("a", report(&["s1"]), t0);
        for dialog in ["d1", "d2"] {
            r.set_automated("lead", None);
            r.report("a", at_dialog(Some(dialog)), t0);
            assert!(with(&r, t0).is_some(), "{dialog}");
            r.set_automated("lead", Some(Automated::default()));
            assert_eq!(with(&r, t0), None, "nobody looks at it: {dialog}");
        }
    }

    #[test]
    fn a_board_is_over_when_its_machine_only_polls() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        let mut r = Registry::new(Duration::from_secs(1000));
        r.report("a", at_dialog(Some("d1")), t0);
        r.report("b", lead(covers_dialog("d1")), t0);
        r.touch("b", s(119));
        let last = r.snapshot_json(s(119));
        assert!(with(&r, s(119)).is_some());
        assert_eq!(with(&r, s(120)), None);
        assert_ne!(last, r.snapshot_json(s(120)), "time alone changes it");
        r.touch("b", s(121));
        assert_eq!(with(&r, s(121)), None);
        r.report("b", lead(covers_dialog("d1")), s(122));
        assert!(with(&r, s(122)).is_some());
    }

    #[test]
    fn only_the_machine_that_holds_a_session_says_when_its_dialog_came_up() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        for by_a_move in [false, true] {
            let mut r = Registry::new(Duration::from_secs(1000));
            r.report("b", lead(vec![]), t0);
            r.report("a", report(&["s1"]), t0);
            r.report("c", report(&["s1"]), s(1));
            // Machine `a` had it first; `c` has it once it moved there.
            let (holds, other) = match by_a_move {
                true => ("c", "a"),
                false => ("a", "c"),
            };
            if by_a_move {
                r.set_moves(moved("s1", "c"));
            }
            r.report(holds, at_dialog(Some("d1")), s(10));
            for n in 1..20 {
                let old = match n % 2 {
                    0 => at_dialog(Some("d0")),
                    _ => report(&["s1"]),
                };
                r.report("b", lead(vec![]), s(10 + n * 10));
                r.report(other, old, s(10 + n * 10));
                r.report(holds, at_dialog(Some("d1")), s(11 + n * 10));
                let pending = with(&r, s(11 + n * 10)).is_some();
                assert_eq!(pending, n < 18, "{n}, moved: {by_a_move}");
            }
        }
    }

    #[test]
    fn the_old_row_of_a_moved_session_does_not_end_its_dialog() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        let mut r = Registry::new(Duration::from_secs(1000));
        r.report("a", report(&["s1"]), t0);
        r.report("c", report(&["s1"]), t0);
        r.set_moves(moved("s1", "c"));
        r.report("c", at_dialog(Some("d1")), s(10));
        // Not listed for a moment, so the old machine's row stands in.
        r.report("c", report(&[]), s(20));
        r.report("c", at_dialog(Some("d1")), s(30));
        r.report("b", lead(vec![]), s(180));
        assert!(with(&r, s(189)).is_some());
        assert_eq!(with(&r, s(190)), None);
    }

    #[test]
    fn a_shells_flag_behind_a_covered_one_stays_when_its_shell_ends() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut rep = waiting(vec![wait("b1", 10)]);
        rep.sessions[0].profile = Some("default".into());
        let raised = NeedsYou {
            what: "Look at the mock".into(),
            source: FlagSource::Agent,
            ..Default::default()
        };
        r.set_needs_you("s1", Some(raised));
        r.report("a", rep.clone(), t0);
        let cover = Cover {
            session: "s1".into(),
            flag: Some("Look at the mock".into()),
            ..Default::default()
        };
        r.report("b", lead(vec![cover]), t0);
        assert_eq!(flag(&r, t0).unwrap().shell_id.as_deref(), Some("b1"));
        rep.sessions[0].shell_waits[0].ended = true;
        r.report("a", rep, t0);
        let f = flag(&r, t0).unwrap();
        assert_eq!((f.shell_id.as_deref(), f.ended), (Some("b1"), true));
    }

    fn wait(shell_id: &str, since: u64) -> ShellWait {
        ShellWait {
            shell_id: shell_id.into(),
            what: format!("Look at {shell_id}"),
            since,
            ..Default::default()
        }
    }

    /// `s1` on `a`, with these shells waiting.
    fn waiting(shells: Vec<ShellWait>) -> MachineReport {
        let mut rep = report(&["s1"]);
        rep.sessions[0].shell_waits = shells;
        rep
    }

    fn flag(r: &Registry, now: Instant) -> Option<NeedsYou> {
        r.snapshot(now).sessions[0].info.needs_you.clone()
    }

    #[test]
    fn a_shell_wait_is_listed_and_goes_when_the_report_drops_it() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        // The oldest shows, whatever the order.
        r.report("a", waiting(vec![wait("b2", 20), wait("b1", 10)]), t0);
        let first = NeedsYou {
            what: "Look at b1".into(),
            blocked: false,
            source: FlagSource::Shell,
            shell_id: Some("b1".into()),
            since: 10,
            ..Default::default()
        };
        assert_eq!(flag(&r, t0), Some(first.clone()));
        let json = r.snapshot_json(t0);
        assert!(!json.contains("shell_waits"), "{json}");
        let late = t0 + Duration::from_secs(16);
        let off = r.snapshot(late).offline_sessions[0].info.clone();
        assert_eq!((off.needs_you, off.shell_waits), (Some(first), vec![]));
        r.report("a", waiting(vec![wait("b2", 20)]), t0);
        assert_eq!(flag(&r, t0).unwrap().shell_id.as_deref(), Some("b2"));
        r.report("a", waiting(vec![]), t0);
        assert_eq!(flag(&r, t0), None);
        assert!(!r.snapshot_json(t0).contains("needs_you"));
    }

    #[test]
    fn a_shell_wait_blocks_when_it_is_the_only_work_and_says_so_in_one_line() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let blank = ShellWait {
            what: " \n".into(),
            ..wait("b0", 1)
        };
        let alone = ShellWait {
            what: format!("Look\n at {}", "x".repeat(200)),
            only_work: true,
            ..wait("b1", 10)
        };
        r.report("a", waiting(vec![blank, alone]), t0);
        let f = flag(&r, t0).unwrap();
        assert!(f.blocked);
        assert!(f.what.starts_with("Look at"), "{}", f.what);
        assert!(f.what.chars().count() <= 120);
    }

    #[test]
    fn the_agents_flag_shows_before_a_shells() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", waiting(vec![wait("b1", 10)]), t0);
        let own = NeedsYou {
            what: "Add the key".into(),
            source: FlagSource::Agent,
            since: 50,
            ..Default::default()
        };
        r.set_needs_you("s1", Some(own.clone()));
        assert_eq!(flag(&r, t0), Some(own));
        r.set_needs_you("s1", None);
        assert_eq!(flag(&r, t0).unwrap().source, FlagSource::Shell);
    }

    #[test]
    fn the_agents_flag_blocks_once_only_a_shell_runs() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let own = NeedsYou {
            what: "Add the key".into(),
            source: FlagSource::Agent,
            ..Default::default()
        };
        r.set_needs_you("s1", Some(own.clone()));
        let alone = ShellWait {
            only_work: true,
            ..wait("b1", 10)
        };
        for (only_shell, waits, blocks) in [
            (false, vec![], false),
            (false, vec![wait("b1", 10)], false),
            (false, vec![wait("b0", 5), alone.clone()], true),
            // It is no wait on the owner, or nobody knows yet.
            (true, vec![], true),
        ] {
            let mut rep = waiting(waits);
            rep.sessions[0].only_shell = only_shell;
            r.report("a", rep, t0);
            let f = flag(&r, t0).unwrap();
            assert_eq!((f.source, f.blocked), (FlagSource::Agent, blocks));
            assert!(!r.snapshot_json(t0).contains("only_shell"));
        }
        // The owner dismissed the shell's: it is still all that runs.
        r.dismiss_shell("s1", "b1");
        r.report("a", waiting(vec![alone]), t0);
        assert!(flag(&r, t0).unwrap().blocked);
        // Without a flag it says nothing.
        r.set_needs_you("s1", None);
        assert_eq!(flag(&r, t0), None);
        assert!(!r.needs_you("s1").is_some_and(|f| f.blocked), "not kept");
    }

    fn over(w: ShellWait) -> ShellWait {
        ShellWait { ended: true, ..w }
    }

    #[test]
    fn an_ended_shell_s_flag_stays_but_does_not_come_up() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let shown = |r: &Registry| flag(r, t0).map(|f| (f.shell_id.unwrap_or_default(), f.ended));
        let b1 = |ended| Some(("b1".to_owned(), ended));
        // It ended before it was ever listed.
        r.report("a", waiting(vec![over(wait("b1", 10))]), t0);
        assert_eq!(shown(&r), None);
        // Started again, ended, and again: one flag all along.
        for ended in [false, true, true, false, true] {
            let w = wait("b1", 10);
            let w = if ended { over(w) } else { w };
            r.report("a", waiting(vec![w, over(wait("b0", 5))]), t0);
            assert_eq!(shown(&r), b1(ended));
        }
        // Behind the agent's it stood there unseen, and ended so.
        r.set_needs_you("s1", Some(NeedsYou::default()));
        r.report("a", waiting(vec![wait("b1", 10)]), t0);
        r.set_needs_you("s1", None);
        assert_eq!(shown(&r), b1(false), "it still runs");
        r.report("a", waiting(vec![over(wait("b1", 10))]), t0);
        assert_eq!(shown(&r), None);
    }

    #[test]
    fn views_are_told_that_a_flag_s_shell_ended() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let sent = |r: &mut Registry| {
            let v: serde_json::Value = serde_json::from_str(&r.snapshot_json(t0)).unwrap();
            v["sessions"][0]["needs_you"].clone()
        };
        r.report("a", waiting(vec![wait("b1", 10)]), t0);
        assert_eq!(sent(&mut r).get("ended"), None, "{}", sent(&mut r));
        r.report("a", waiting(vec![over(wait("b1", 10))]), t0);
        assert_eq!(sent(&mut r)["ended"], true, "{}", sent(&mut r));
    }

    #[test]
    fn a_flag_is_not_ended_while_another_shell_of_its_session_waits() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let shown = |r: &Registry| flag(r, t0).map(|f| (f.shell_id.unwrap_or_default(), f.ended));
        let b1 = |ended| Some(("b1".to_owned(), ended));
        r.report("a", waiting(vec![wait("b1", 10), wait("b2", 20)]), t0);
        assert_eq!(shown(&r), b1(false));
        // The same flag goes on, so that no reminder or push starts over as one script is
        // started again, and it counts: the session still waits.
        r.report("a", waiting(vec![over(wait("b1", 10)), wait("b2", 20)]), t0);
        assert_eq!(shown(&r), b1(false));
        let both = vec![over(wait("b1", 10)), over(wait("b2", 20))];
        r.report("a", waiting(both), t0);
        assert_eq!(shown(&r), b1(true));
        // One the owner dismissed waits for nothing.
        r.dismiss_shell("s1", "b2");
        r.report("a", waiting(vec![over(wait("b1", 10)), wait("b2", 20)]), t0);
        assert_eq!(shown(&r), b1(true));
    }

    #[test]
    fn what_an_agent_reports_as_needs_you_is_ignored() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut rep = report(&["s1"]);
        rep.sessions[0].needs_you = Some(NeedsYou::default());
        r.report("a", rep, t0);
        assert_eq!(flag(&r, t0), None);
        let late = t0 + Duration::from_secs(16);
        assert_eq!(r.snapshot(late).offline_sessions[0].info.needs_you, None);
    }

    #[test]
    fn report_uses_the_authenticated_name() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut rep = report(&[]);
        rep.machine = "spoof".into();
        r.report("a", rep, t0);
        assert_eq!(r.snapshot(t0).machines[0].name, "a");
    }

    fn ids(cmds: &[QueuedCommand]) -> Vec<String> {
        cmds.iter().map(|c| c.id.clone()).collect()
    }

    #[test]
    fn unacked_commands_are_handed_out_again_until_acked() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&[]), t0);
        let (c1, _rx1) = r.enqueue("a", stop("s1"), t0).unwrap();
        assert_eq!(ids(&r.deliver("a")), vec![c1.clone()]);
        // The answer was lost: the next poll acks nothing and gets it again.
        r.ack("a", &[]);
        let (c2, _rx2) = r.enqueue("a", stop("s2"), t0).unwrap();
        assert_eq!(ids(&r.deliver("a")), vec![c1.clone(), c2.clone()]);
        r.ack("a", std::slice::from_ref(&c1));
        assert_eq!(ids(&r.deliver("a")), vec![c2.clone()]);
        r.ack("a", &[c2]);
        assert!(r.deliver("a").is_empty());
    }

    #[test]
    fn a_result_counts_as_an_ack_and_cancel_withdraws_in_flight() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&[]), t0);
        let (c1, _rx1) = r.enqueue("a", stop("s1"), t0).unwrap();
        let (c2, _rx2) = r.enqueue("a", stop("s2"), t0).unwrap();
        assert_eq!(r.deliver("a").len(), 2);
        assert!(r.complete("a", &c1, CommandResult::default(), t0));
        r.cancel(&c2);
        assert!(r.deliver("a").is_empty());
    }

    #[test]
    fn acks_only_touch_the_acking_machines_commands() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&[]), t0);
        r.report("b", report(&[]), t0);
        let (c1, _rx1) = r.enqueue("a", stop("s1"), t0).unwrap();
        assert_eq!(r.deliver("a").len(), 1);
        r.ack("b", std::slice::from_ref(&c1));
        assert_eq!(ids(&r.deliver("a")), vec![c1]);
    }

    #[test]
    fn a_command_never_acked_is_given_up_after_a_few_deliveries() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&[]), t0);
        let (_c1, _rx1) = r.enqueue("a", stop("s1"), t0).unwrap();
        for _ in 0..MAX_DELIVERIES {
            assert_eq!(r.deliver("a").len(), 1);
        }
        assert!(r.deliver("a").is_empty());
    }

    #[test]
    fn an_old_agents_poll_drains_queued_and_in_flight_commands() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&[]), t0);
        let (c1, _rx1) = r.enqueue("a", stop("s1"), t0).unwrap();
        assert_eq!(r.deliver("a").len(), 1);
        let (c2, _rx2) = r.enqueue("a", stop("s2"), t0).unwrap();
        assert_eq!(ids(&r.take_commands("a")), vec![c1, c2]);
        assert!(r.take_commands("a").is_empty());
        assert!(r.deliver("a").is_empty());
    }

    #[test]
    fn ids_differ_across_server_restarts() {
        let t0 = Instant::now();
        let mut a = Registry::new(Duration::from_secs(15));
        let mut b = Registry::new(Duration::from_secs(15));
        a.report("m", report(&[]), t0);
        b.report("m", report(&[]), t0);
        let (x, _rx) = a.enqueue("m", stop("s"), t0).unwrap();
        let (y, _ry) = b.enqueue("m", stop("s"), t0).unwrap();
        assert_ne!(
            x, y,
            "a restarted server must not reuse an id an agent remembers"
        );
        assert!(x.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'));
    }

    fn dispatch() -> Command {
        Command::Dispatch {
            repo: "app".into(),
            name: "n".into(),
            prompt: "p".into(),
            attach: false,
            subdir: None,
            images: vec![],
            model: None,
            client_ref: None,
            profile: None,
            clone: None,
            folder: false,
            effort: None,
            read_only: false,
            prepare: None,
        }
    }

    fn started(id: &str) -> CommandResult {
        CommandResult {
            ok: true,
            job_id: Some("job".into()),
            session_id: Some(id.into()),
            session: Some(SessionInfo {
                session_id: id.into(),
                job_id: "job".into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn listed(r: &Registry, now: Instant) -> Vec<String> {
        r.snapshot(now)
            .sessions
            .into_iter()
            .map(|s| s.info.session_id)
            .collect()
    }

    #[test]
    fn a_dispatched_session_is_listed_from_the_answer_until_a_report_lists_it() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1"]), t0);
        let (id, _rx) = r.enqueue("a", dispatch(), t0).unwrap();
        let before = r.snapshot_json(t0);
        assert!(r.complete("a", &id, started("new"), t0));
        assert_eq!(listed(&r, t0), ["new", "s1"]);
        assert_ne!(
            before,
            r.snapshot_json(t0),
            "the cached snapshot is refreshed"
        );
        assert_eq!(r.holder("new", t0), Some("a".into()));
        // A report built before the session started does not drop it.
        r.report("a", report(&["s1"]), s(1));
        assert_eq!(listed(&r, s(1)), ["new", "s1"]);
        // Once a report lists it, that row is the only one; leaving the report later ends it.
        r.report("a", report(&["s1", "new"]), s(2));
        assert_eq!(listed(&r, s(2)), ["new", "s1"]);
        r.report("a", report(&["s1"]), s(3));
        assert_eq!(listed(&r, s(3)), ["s1"]);
    }

    #[test]
    fn an_answer_cannot_list_another_machines_session_or_an_odd_ref() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(60));
        r.report("a", report(&[]), t0);
        r.report("b", report(&["theirs"]), t0);
        let (id, _rx) = r.enqueue("a", dispatch(), t0).unwrap();
        assert!(r.complete("a", &id, started("theirs"), t0));
        assert_eq!(r.holder("theirs", t0), Some("b".into()));
        assert!(r.machines["a"].provisional.is_empty());
        let (id, _rx) = r.enqueue("a", dispatch(), t0).unwrap();
        let mut odd = started("new");
        odd.session.as_mut().unwrap().client_ref = Some("a b\u{1b}".into());
        assert!(r.complete("a", &id, odd, t0));
        let mut rep = report(&["mine"]);
        rep.sessions[0].client_ref = Some("../x".into());
        r.report("b", rep, t0);
        let snap = r.snapshot(t0);
        assert!(snap.sessions.iter().all(|s| s.info.client_ref.is_none()));
        assert!(snap.sessions.iter().any(|s| s.info.session_id == "new"));
    }

    #[test]
    fn stopping_or_removing_a_session_drops_its_row_from_the_answer() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(60));
        let mut rep = report(&[]);
        rep.capabilities.push("remove".into());
        r.report("a", rep, t0);
        let remove = Command::Remove {
            session_id: "y".into(),
        };
        for (n, end) in [("x", stop("x")), ("y", remove)] {
            let (id, _rx) = r.enqueue("a", dispatch(), t0).unwrap();
            assert!(r.complete("a", &id, started(n), t0));
            assert_eq!(listed(&r, t0), [n]);
            let (id, _rx) = r.enqueue("a", end, t0).unwrap();
            let v = r.version();
            let ok = CommandResult {
                ok: true,
                ..Default::default()
            };
            assert!(r.complete("a", &id, ok, t0));
            assert!(listed(&r, t0).is_empty(), "{n}");
            assert_ne!(r.version(), v, "views are woken");
        }
    }

    #[test]
    fn a_dispatched_session_no_report_lists_leaves_after_a_while() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(60));
        r.report("a", report(&[]), t0);
        let (id, _rx) = r.enqueue("a", dispatch(), t0).unwrap();
        assert!(r.complete("a", &id, started("new"), t0));
        let late = t0 + PROVISIONAL_FOR + Duration::from_secs(1);
        assert!(listed(&r, late).is_empty());
        r.report("a", report(&[]), late);
        assert!(r.machines["a"].provisional.is_empty());
    }

    #[test]
    fn an_answer_for_a_session_already_reported_or_failed_adds_no_row() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["new"]), t0);
        let (id, _rx) = r.enqueue("a", dispatch(), t0).unwrap();
        assert!(r.complete("a", &id, started("new"), t0));
        assert_eq!(listed(&r, t0), ["new"]);
        assert!(r.machines["a"].provisional.is_empty());
        let (id, _rx) = r.enqueue("a", dispatch(), t0).unwrap();
        let mut failed = started("other");
        failed.ok = false;
        assert!(r.complete("a", &id, failed, t0));
        // Only a dispatch's answer lists a session.
        let (id, _rx) = r.enqueue("a", stop("new"), t0).unwrap();
        assert!(r.complete("a", &id, started("odd"), t0));
        // Another machine cannot answer for it either.
        r.report("b", report(&[]), t0);
        let (id, _rx) = r.enqueue("a", dispatch(), t0).unwrap();
        assert!(!r.complete("b", &id, started("spoof"), t0));
        assert_eq!(listed(&r, t0), ["new"]);
    }

    fn ok_dispatch(id: &str) -> CommandResult {
        CommandResult {
            ok: true,
            session_id: Some(id.into()),
            ..CommandResult::default()
        }
    }

    fn dispatch_cmd() -> Command {
        Command::Dispatch {
            repo: "app".into(),
            name: "n".into(),
            prompt: "p".into(),
            attach: false,
            subdir: None,
            images: vec![],
            model: None,
            client_ref: None,
            profile: None,
            clone: None,
            folder: false,
            effort: None,
            read_only: false,
            prepare: None,
        }
    }

    /// Place a session in `app` and queue its dispatch, as the dispatch route does.
    fn place_and_queue(
        r: &mut Registry,
        machine: Option<&str>,
        now: Instant,
    ) -> (Placement, String) {
        let p = r
            .place("app", placement::parse_target(machine), "dispatch", now)
            .unwrap();
        let (id, _rx) = r.enqueue_placed(&p, dispatch_cmd(), now).unwrap();
        (p, id)
    }

    #[test]
    fn a_start_still_cloning_keeps_its_weight() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(3600));
        r.report("a", report(&[]), t0);
        let p = r.place("app", Target::Auto, "dispatch", t0).unwrap();
        let (id, _rx) = r.enqueue_placed(&p, dispatch_cmd(), t0).unwrap();
        let busy =
            |r: &mut Registry, at| r.place("app", Target::Auto, "dispatch", at).unwrap().busy;
        let minutes = t0 + PROVISIONAL_FOR * 6;
        r.report("a", report(&[]), minutes);
        assert_eq!(busy(&mut r, minutes), 2.0 * p.weight);
        // Answered: until a report lists it, or the window passes.
        assert!(r.complete("a", &id, started("new"), minutes));
        assert_eq!(busy(&mut r, minutes), 2.0 * p.weight);
        assert_eq!(busy(&mut r, minutes + PROVISIONAL_FOR), p.weight);
    }

    #[test]
    fn a_machine_without_the_repo_clones_it_from_where_another_machine_got_it() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut has = report(&[]);
        has.repos[0].project = Some("acme/app".into());
        r.report("has", has, t0);
        let mut mini = report(&[]);
        mini.repos.clear();
        mini.capabilities.push(capability::CLONE.into());
        r.report("mini", mini, t0);
        assert_eq!(r.clone_for("has", "app"), None, "it has a copy");
        assert_eq!(r.clone_for("mini", "app").as_deref(), Some("acme/app"));
        assert_eq!(r.clone_for("mini", "acme/app").as_deref(), Some("acme/app"));
        let p = r
            .place("acme/app", Target::Machine("mini"), "dispatch", t0)
            .unwrap();
        assert_eq!(p.machine, "mini");
        // The dispatch carrying it goes only to an agent that clones.
        let mut cmd = dispatch_cmd();
        if let Command::Dispatch { clone, .. } = &mut cmd {
            *clone = Some("acme/app".into());
        }
        assert!(r.enqueue("mini", cmd.clone(), t0).is_ok());
        assert!(r.enqueue("has", cmd, t0).is_err());
    }

    #[test]
    fn a_burst_of_placements_spreads_until_reports_list_the_sessions() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.set_weights(Weights::from([("app".into(), 3.0)]));
        let mut rep = report(&[]);
        rep.capacity = Some(12);
        r.report("a", rep.clone(), t0);
        r.report("b", rep.clone(), t0);
        let picks: Vec<(String, String)> = (0..4)
            .map(|_| {
                let (p, id) = place_and_queue(&mut r, None, t0);
                (p.machine, id)
            })
            .collect();
        // Round robin alone would also alternate; check the weight is what counts.
        let machines: Vec<&str> = picks.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(machines, ["a", "b", "a", "b"]);
        let p = r
            .place("app", Target::Machine("a"), "dispatch", t0)
            .unwrap();
        assert_eq!(p.busy, 9.0, "two placed on it, plus this one");

        // A report listing a session nobody dispatched retires nothing.
        let working = |ids: &[&str]| {
            let mut rep = report(ids);
            rep.capacity = Some(12);
            for s in &mut rep.sessions {
                s.state = crate::fleet::proto::SessionState::Working;
                s.project = "app".into();
            }
            rep
        };
        let t1 = t0 + Duration::from_secs(1);
        r.report("a", working(&["other"]), t1);
        // other (3) + two placed (6) + this one (3).
        assert_eq!(
            r.place("app", Target::Machine("a"), "dispatch", t1)
                .unwrap()
                .busy,
            12.0
        );

        // The first dispatch on a answers with s1; a report listing s1 retires just that one.
        assert!(r.complete("a", &picks[0].1, ok_dispatch("s1"), t1));
        r.report("a", working(&["other", "s1"]), t1);
        // other (3) + s1 (3) + one still placed (3) + this one (3).
        assert_eq!(
            r.place("app", Target::Machine("a"), "dispatch", t1)
                .unwrap()
                .busy,
            12.0
        );

        // After the window only the one still awaited counts, until the server gives up on it.
        let late = t0 + PROVISIONAL_FOR + Duration::from_secs(1);
        let mut still = report(&["s1"]);
        still.capacity = Some(12);
        r.report("a", still.clone(), late);
        r.report("b", still, late);
        let z = r
            .place("app", Target::Machine("a"), "dispatch", late)
            .unwrap();
        assert_eq!(z.busy, 6.0, "s1 is not working; one start is unanswered");
        r.cancel(&picks[2].1);
        let z = r
            .place("app", Target::Machine("a"), "dispatch", late)
            .unwrap();
        assert_eq!(z.busy, 3.0, "nothing placed lately");
    }

    #[test]
    fn a_location_target_picks_among_tagged_machines_that_list_the_need() {
        use crate::fleet::proto::MachineLocation;
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut laptop = report(&[]);
        laptop.location = Some(MachineLocation::Local);
        r.report("laptop", laptop, t0);
        r.report("mini-1", report(&[]), t0);
        let remote = Target::Location(MachineLocation::Remote);
        let p = r.place("app", remote, "dispatch", t0).unwrap();
        assert_eq!(
            (p.machine.as_str(), p.rule.as_str()),
            ("mini-1", "location")
        );
        // A remote machine whose agent lacks the capability is not a candidate.
        assert!(matches!(
            r.place("app", remote, "images", t0),
            Err(PlacementError::NoLocation { .. })
        ));
    }

    #[test]
    fn a_failed_dispatch_stops_counting_and_a_placed_session_carries_its_reason() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&[]), t0);
        let (p, id) = place_and_queue(&mut r, None, t0);
        assert_eq!(p.busy, 2.0);
        assert_eq!(
            r.place("app", Target::Auto, "dispatch", t0).unwrap().busy,
            4.0
        );
        let failed = CommandResult {
            ok: false,
            ..CommandResult::default()
        };
        assert!(r.complete("a", &id, failed, t0));
        assert_eq!(
            r.place("app", Target::Auto, "dispatch", t0).unwrap().busy,
            2.0
        );

        let (id, _rx) = r.enqueue("a", dispatch_cmd(), t0).unwrap();
        assert!(r.complete("a", &id, ok_dispatch("s9"), t0));
        r.note_placement("s9", p.clone(), t0);
        r.report("a", report(&["s9"]), t0);
        let snap = r.snapshot(t0);
        let row = snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == "s9")
            .unwrap();
        assert_eq!(row.placement.as_ref().unwrap().machine, "a");
        let v = serde_json::to_value(&snap).unwrap();
        assert_eq!(v["sessions"][0]["placement"]["rule"], "only_choice");
        assert!(v["sessions"][0]["placement"]["summary"]
            .as_str()
            .unwrap()
            .starts_with("a: "));
        // A session the server didn't place has none on the wire.
        r.report("a", report(&["s9", "s7"]), t0);
        let v = serde_json::to_value(r.snapshot(t0)).unwrap();
        assert_eq!(v["sessions"][0]["session_id"], "s7");
        assert!(v["sessions"][0].get("placement").is_none());
        assert!(v["sessions"][1].get("placement").is_some());
    }
}
