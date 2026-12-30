//! Stops what sessions left running: an emulator whose session is done or gone, a filter waiting
//! for input that never comes (`docs/superpowers/specs/2026-12-19-fleet-cleanup-design.md`,
//! "Process reaping").
//!
//! Only what is known to come from a Claude Code session is considered: by its session id, or by
//! running in the shell of a session's command, or for a shell by the worktree it is in. Of that,
//! only kinds that serve nobody else ([`DISPOSABLE`]), and shells waiting for what can't come; a
//! build daemon, a server, a database or `tmux` stays, whoever started it.
//! Any doubt spares. A stop is SIGTERM to the process and what runs under it, the deepest first,
//! after a fresh look shows the same process; one that ignores it is left.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use super::log::{Action, Decision};
use crate::fleet::agent::usage::simulators::Users;
use crate::fleet::agent::usage::{attached, feeds_nobody, Proc, DISPOSABLE, SIMULATOR};

pub const ID: &str = "processes";

/// How often processes are looked over.
pub const EVERY: Duration = Duration::from_secs(60);
/// How long a session must have been gone before what it left is stopped.
pub const GONE_FOR: Duration = Duration::from_secs(30 * 60);
/// How long a session must have been done: its owner may still come back to it.
const DONE_FOR_MS: u64 = 60 * 60 * 1000;
/// How long a filter must have waited without using the processor at all.
const BLOCKED_FOR: Duration = Duration::from_secs(30 * 60);
/// How long a shell must have waited for a file that can't come any more, and in how many looks
/// it must have been seen to pause.
const LOST_FOR: Duration = Duration::from_secs(30 * 60);
const LOST_LOOKS: u32 = 15;
/// Looks further apart than this don't follow each other.
const LOOK_GAP: Duration = Duration::from_secs(3 * 60);
/// When a simulator that didn't shut down is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(60 * 60);
type Id = (u32, u64);

/// What the reaper needs to know of a listed session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionNow {
    /// When it finished; `None` while it has work or waits for someone.
    pub done_at_ms: Option<u64>,
    pub pinned: bool,
}

impl SessionNow {
    /// Finished long enough that its owner isn't likely back in a moment, and not pinned. The
    /// one test of a session being over, for what it started under its id and under others.
    pub fn over(&self, now_ms: u64) -> bool {
        !self.pinned
            && self
                .done_at_ms
                .is_some_and(|at| now_ms.saturating_sub(at) >= DONE_FOR_MS)
    }
}

/// The sessions as the last complete listing had them, terminal ones too.
#[derive(Clone, Debug, Default)]
pub struct Sessions {
    pub listed: HashMap<String, SessionNow>,
    /// Sessions of this machine's profiles missing from the listing for [`GONE_FOR`].
    pub gone: HashSet<String>,
    /// Who used each booted simulator, by device id.
    pub simulators: HashMap<String, Users>,
    /// The checkouts sessions that aren't over work in.
    pub busy: HashSet<String>,
}

/// One process to stop, with everything under it.
#[derive(Clone, Debug, PartialEq)]
pub struct Stop {
    pub id: Id,
    pub name: String,
    pub why: String,
    /// The deepest first, `id` last.
    pub tree: Vec<Id>,
    /// A simulator's device id: shut down as a whole, as its processes come back when stopped.
    pub device: Option<String>,
}

impl Stop {
    /// As the log names it.
    pub fn target(&self) -> String {
        format!("pid {} {}", self.id.0, self.name)
    }
}

/// What a look over the processes came to.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub stops: Vec<Stop>,
    /// What could have gone and stays, and why.
    pub spared: Vec<(Id, String, &'static str)>,
}

enum Verdict {
    Stop(&'static str),
    Spare(&'static str),
    /// Nothing this cleaner looks at.
    Other,
}

/// A shell waiting for a file that can't come, as the looks so far found it.
struct Lost {
    since: Instant,
    last: Instant,
    /// Looks that found it in one of its pauses.
    pauses: u32,
    /// What ran under it at the last look.
    under: Vec<Id>,
}

/// Finds what to stop. Kept between passes: whether a process made progress takes two looks.
pub struct Reaper {
    /// [`feeds_nobody`], but in tests with made-up processes.
    feeds_nobody: fn(u32) -> bool,
    /// Processor time each waiting filter had used, and since when that hasn't changed.
    still: HashMap<Id, (u64, Instant)>,
    /// The shells waiting for a file that can't come.
    lost: HashMap<Id, Lost>,
    /// Told to stop before: not again, and not logged again.
    asked: HashSet<Id>,
    /// Simulators that didn't shut down, and when.
    failed: HashMap<Id, Instant>,
}

impl Default for Reaper {
    fn default() -> Reaper {
        Reaper {
            feeds_nobody,
            still: HashMap::new(),
            lost: HashMap::new(),
            asked: HashSet::new(),
            failed: HashMap::new(),
        }
    }
}

impl Reaper {
    /// `stdin_id` names the socket a process reads as its input, so that two can be compared;
    /// `None` when it isn't a socket.
    pub fn plan(
        &mut self,
        procs: &[Proc],
        sessions: &Sessions,
        stdin_id: impl Fn(u32) -> Option<String>,
        now: Instant,
        now_ms: u64,
    ) -> Plan {
        // A look that failed: nothing to go by, and nothing to forget.
        if procs.is_empty() {
            return Plan::default();
        }
        let ids: HashSet<Id> = procs.iter().map(id).collect();
        self.still.retain(|i, _| ids.contains(i));
        self.lost.retain(|i, _| ids.contains(i));
        self.asked.retain(|i| ids.contains(i));
        self.failed
            .retain(|i, at| ids.contains(i) && now.duration_since(*at) < RETRY_AFTER);
        let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
        let mut out = Plan::default();
        let simulators = Simulated::of(procs);
        for (p, attached) in procs.iter().zip(attached(procs)) {
            if self.asked.contains(&id(p))
                || self.failed.contains_key(&id(p))
                || out.stops.iter().any(|s| s.tree.contains(&id(p)))
            {
                continue;
            }
            let verdict = match self.blocked(p, &by_pid, &stdin_id, now) {
                true => Verdict::Stop("waited 30 minutes for input that never comes"),
                false if self.lost(p, procs, &by_pid, now) => {
                    Verdict::Stop("waits for a file in a temporary folder that is gone")
                }
                false if p.what.kind == SIMULATOR => simulators.left(p, sessions, now_ms),
                false => left(p, attached, sessions, now_ms),
            };
            let name = match &p.what.detail {
                Some(d) => format!("{} {d}", p.what.kind),
                None => p.what.kind.clone(),
            };
            let why = match verdict {
                Verdict::Other => continue,
                Verdict::Spare(why) => {
                    out.spared.push((id(p), name, why));
                    continue;
                }
                Verdict::Stop(why) => why,
            };
            let Some(tree) = tree(p, procs) else {
                out.spared
                    .push((id(p), name, "something others use runs under it"));
                continue;
            };
            // One found first inside this one's tree goes with it.
            out.stops.retain(|s| !tree.contains(&s.id));
            out.stops.push(Stop {
                id: id(p),
                name,
                why: why.to_owned(),
                tree,
                device: p.what.device.clone(),
            });
        }
        // One simulator a pass: it takes seconds, in which another may find a user.
        let mut first = true;
        out.stops
            .retain(|s| s.device.is_none() || std::mem::take(&mut first));
        out
    }

    /// A filter of a session's command that reads the very input Claude Code gave the command's
    /// shell, which stays open and empty for as long as the command runs. One in a pipeline, or
    /// started by a program that feeds it, reads something else.
    fn blocked(
        &mut self,
        p: &Proc,
        by_pid: &HashMap<u32, &Proc>,
        stdin_id: &impl Fn(u32) -> Option<String>,
        now: Instant,
    ) -> bool {
        if !p.what.waits_for_input {
            return false;
        }
        let (cpu, since) = self.still.entry(id(p)).or_insert((p.cpu_ns, now));
        if *cpu != p.cpu_ns {
            (*cpu, *since) = (p.cpu_ns, now);
        }
        if now.duration_since(*since) < BLOCKED_FOR {
            return false;
        }
        let Some(shell) = command_shell(p, by_pid) else {
            return false;
        };
        stdin_id(p.pid).is_some_and(|i| stdin_id(shell.pid) == Some(i))
    }

    /// A shell a session's program left behind, looping until a file is there whose folder is gone
    /// ([`What::waits_in`]): what would have made the file is gone with it. Seen so for
    /// [`LOST_FOR`] without a break, with nothing staying under it from one look to the next.
    ///
    /// [`What::waits_in`]: crate::fleet::agent::usage::What::waits_in
    fn lost(
        &mut self,
        p: &Proc,
        procs: &[Proc],
        by_pid: &HashMap<u32, &Proc>,
        now: Instant,
    ) -> bool {
        let Some(folder) = &p.what.waits_in else {
            return false;
        };
        let parent = by_pid.get(&p.ppid);
        let orphan = p.ppid == 1 || parent.is_some_and(|q| q.what.kind == "systemd");
        // macOS doesn't show what is in the environment of its own shells: the folder tells then.
        let in_worktree = |c: &Path| c.to_string_lossy().contains("/.claude/worktrees/");
        let known = p.what.session.is_some() || p.cwd.as_deref().is_some_and(in_worktree);
        let under: Vec<&Proc> = procs.iter().filter(|q| q.ppid == p.pid).collect();
        // A look may find the next pause before it is `sleep`, still the shell's copy, or one that
        // is just ending.
        let brief = |q: &&Proc| {
            let kind = q.what.kind.as_str();
            matches!(kind, "sleep" | "sh" | "bash" | "zsh" | "dash" | "unnamed")
        };
        if !orphan || !known || p.what.wrapper || !under.iter().all(brief) || !gone(p.pid, folder) {
            self.lost.remove(&id(p));
            return false;
        }
        let pausing = under.iter().any(|q| q.what.kind == "sleep");
        let under: Vec<Id> = under.into_iter().map(id).collect();
        let new = || Lost {
            since: now,
            last: now,
            pauses: 0,
            under: Vec::new(),
        };
        let seen = self.lost.entry(id(p)).or_insert_with(new);
        let stayed = under.iter().any(|i| seen.under.contains(i));
        if stayed || now.duration_since(seen.last) > LOOK_GAP {
            *seen = new();
        }
        seen.last = now;
        seen.under = under;
        seen.pauses += u32::from(pausing);
        // Asked last, as it takes a moment: what reads its output would find that at an end.
        now.duration_since(seen.since) >= LOST_FOR
            && seen.pauses >= LOST_LOOKS
            && (self.feeds_nobody)(p.pid)
    }

    /// Notes that `stop` was carried out (or, in report mode, logged).
    pub fn done(&mut self, stop: &Stop) {
        self.asked.extend(stop.tree.iter().copied());
    }

    /// Notes that simulator `stop` didn't shut down: tried again after [`RETRY_AFTER`].
    pub fn failed(&mut self, stop: &Stop, now: Instant) {
        self.failed.insert(stop.id, now);
    }
}

/// Whether `folder`, as process `pid` sees it, was removed. The one it was in must be there: a
/// volume that is away proves nothing.
fn gone(pid: u32, folder: &Path) -> bool {
    // On Linux a process may have a `/tmp` of its own.
    let root = Path::new("/proc").join(pid.to_string()).join("root");
    let folder = match folder.strip_prefix("/") {
        Ok(f) if cfg!(target_os = "linux") && root.symlink_metadata().is_ok() => root.join(f),
        _ => folder.to_owned(),
    };
    let missing = |e: std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    folder.symlink_metadata().is_err_and(missing) && folder.parent().is_some_and(Path::is_dir)
}

/// The shell Claude Code runs the command in that `p` is part of, with only shells in between.
fn command_shell<'a>(p: &Proc, by_pid: &HashMap<u32, &'a Proc>) -> Option<&'a Proc> {
    let mut at = *by_pid.get(&p.ppid)?;
    for _ in 0..32 {
        if !matches!(at.what.kind.as_str(), "zsh" | "bash" | "sh") {
            return None;
        }
        let parent = *by_pid.get(&at.ppid)?;
        if at.what.wrapper && parent.what.kind == "claude" {
            return Some(at);
        }
        at = parent;
    }
    None
}

/// Whether `p` was left by a session that has no more use for it.
fn left(p: &Proc, attached: bool, sessions: &Sessions, now_ms: u64) -> Verdict {
    if !DISPOSABLE.contains(&p.what.kind.as_str()) {
        return Verdict::Other;
    }
    if p.what.kind == "emulator" && !p.what.windowless {
        return Verdict::Spare("it has a window someone may be looking at");
    }
    let Some(session) = &p.what.session else {
        return Verdict::Spare("no session known");
    };
    if attached {
        return Verdict::Spare("a session still runs it");
    }
    session_left(session, sessions, now_ms)
}

/// What a look says of the simulators.
struct Simulated {
    /// Simulator.app shows every booted one.
    window: bool,
    /// When the newest installed app in each was started, by the pid of its first process.
    newest_app: HashMap<u32, u64>,
}

impl Simulated {
    fn of(procs: &[Proc]) -> Simulated {
        let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
        let mut newest_app: HashMap<u32, u64> = HashMap::new();
        for p in procs.iter().filter(|p| p.what.installed_app) {
            let first = std::iter::successors(Some(p), |q| by_pid.get(&q.ppid).copied())
                .take(32)
                .find(|q| q.what.device.is_some());
            if let Some(first) = first {
                let at = newest_app.entry(first.pid).or_default();
                *at = p.started_ms.max(*at);
            }
        }
        Simulated {
            window: procs.iter().any(|p| p.what.kind == "Simulator"),
            newest_app,
        }
    }

    /// Whether every session that used simulator `p` has no more use for it. One whose boot
    /// says no session may be anybody's. A command too short to be seen leaves no link, so an
    /// app started lately counts as use too.
    fn left(&self, p: &Proc, sessions: &Sessions, now_ms: u64) -> Verdict {
        let Some(device) = &p.what.device else {
            return Verdict::Other;
        };
        if self.window {
            return Verdict::Spare("it has a window someone may be looking at");
        }
        let users = sessions.simulators.get(device);
        let Some((booted, users)) = users.and_then(|u| Some((u.booted.as_ref()?, u))) else {
            return Verdict::Spare("no session known");
        };
        if !users.unnamed.is_empty() {
            return Verdict::Spare("a session not known yet uses it");
        }
        let app = self.newest_app.get(&p.pid);
        if app.is_some_and(|at| now_ms.saturating_sub(*at) < DONE_FOR_MS) {
            return Verdict::Spare("an app was started in it less than an hour ago");
        }
        let mut all = std::iter::once(booted).chain(&users.others);
        let live = all.find_map(|id| match session_left(id, sessions, now_ms) {
            Verdict::Stop(_) => None,
            other => Some(other),
        });
        // One of the same project may share it with commands too short to be seen.
        if live.is_none() && users.folders.is_empty() {
            return Verdict::Spare("its project isn't known");
        }
        if live.is_none() && users.folders.iter().any(|f| sessions.busy.contains(f)) {
            return Verdict::Spare("a session of its project may use it");
        }
        match live {
            Some(spare) => spare,
            None if users.others.is_empty() => session_left(booted, sessions, now_ms),
            None => Verdict::Stop("every session that used it is gone or long finished"),
        }
    }
}

/// Whether `session` is over, and why.
fn session_left(session: &str, sessions: &Sessions, now_ms: u64) -> Verdict {
    match sessions.listed.get(session) {
        None if sessions.gone.contains(session) => Verdict::Stop("its session is gone"),
        None => Verdict::Spare("its session may still be here"),
        Some(s) if s.over(now_ms) => Verdict::Stop("its session finished over an hour ago"),
        Some(s) if s.done_at_ms.is_none() => Verdict::Spare("its session isn't finished"),
        Some(s) if s.pinned => Verdict::Spare("its session is pinned"),
        Some(_) => Verdict::Spare("its session finished less than an hour ago"),
    }
}

fn id(p: &Proc) -> Id {
    (p.pid, p.start_id)
}

/// `p` and what runs under it, the deepest first; `None` when that holds something that must
/// stay: Claude Code, pooltime (this agent included), or a process others may use.
fn tree(p: &Proc, procs: &[Proc]) -> Option<Vec<Id>> {
    let mut children: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for q in procs {
        children.entry(q.ppid).or_default().push(q);
    }
    let mut line = vec![p];
    let mut at = 0;
    while let Some(q) = line.get(at) {
        if q.pid <= 1 || q.pid == std::process::id() || STAYS.contains(&q.what.kind.as_str()) {
            return None;
        }
        for c in children.get(&q.pid).into_iter().flatten() {
            if !line.iter().any(|l| l.pid == c.pid) {
                line.push(c);
            }
        }
        at += 1;
    }
    Some(line.into_iter().rev().map(id).collect())
}

/// Kinds that keep the whole tree they run in.
const STAYS: [&str; 10] = [
    "claude",
    "pooltime",
    "adb",
    "gradle daemon",
    "kotlin daemon",
    "postgres",
    "redis-server",
    "tmux",
    "screen",
    "ssh",
];

/// Stops each of `stops` still there as `look` finds it, and says what came of it. In report
/// mode nothing is stopped.
pub fn carry_out(
    stops: &[Stop],
    report_only: bool,
    look: impl FnOnce() -> Vec<Proc>,
    kill: impl Fn(u32) -> std::io::Result<()>,
    shut_down: impl Fn(&str) -> std::io::Result<()>,
    now_ms: u64,
) -> Vec<Decision> {
    if stops.is_empty() {
        return Vec::new();
    }
    let there: HashSet<Id> = look().iter().map(id).collect();
    stops
        .iter()
        .filter(|s| there.contains(&s.id))
        .map(|s| {
            let mut why = vec![s.why.clone()];
            let action = if report_only {
                Action::WouldRemove
            } else {
                let mut failed = s.device.as_deref().and_then(|d| shut_down(d).err());
                let tree = s.tree.iter().filter(|_| s.device.is_none());
                for (pid, _) in tree.filter(|i| there.contains(i)) {
                    match kill(*pid) {
                        // Gone in between, as a child is once its parent stops.
                        Err(e) if e.raw_os_error() != Some(libc::ESRCH) => failed = Some(e),
                        _ => {}
                    }
                }
                match failed {
                    Some(e) => {
                        why.push(e.to_string());
                        Action::Failed
                    }
                    None => Action::Reaped,
                }
            };
            Decision {
                at: now_ms,
                cleaner: ID.to_owned(),
                target: s.target(),
                bytes: None,
                count: None,
                action,
                why,
            }
        })
        .collect()
}

/// What was spared, for the log beside what was stopped.
pub fn spared(plan: &Plan, now_ms: u64) -> Vec<Decision> {
    plan.spared
        .iter()
        .map(|((pid, _), name, why)| Decision {
            at: now_ms,
            cleaner: ID.to_owned(),
            target: format!("pid {pid} {name}"),
            bytes: None,
            count: None,
            action: Action::Spared,
            why: vec![(*why).to_owned()],
        })
        .collect()
}

/// SIGTERM.
pub fn terminate(pid: u32) -> std::io::Result<()> {
    let pid = libc::pid_t::try_from(pid).map_err(std::io::Error::other)?;
    if pid <= 1 {
        return Err(std::io::Error::other("not a process to stop"));
    }
    // SAFETY: only sends a signal to one process.
    match unsafe { libc::kill(pid, libc::SIGTERM) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(test)]
#[path = "processes/tests.rs"]
mod tests;
