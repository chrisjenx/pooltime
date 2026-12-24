//! Stops what sessions left running: an emulator whose session is done or gone, a command of a
//! session that died, a filter waiting for input that never comes
//! (`docs/superpowers/specs/2026-12-19-fleet-cleanup-design.md`, "Process reaping").
//!
//! Only what is known to come from a Claude Code session is ever considered, and of that only
//! kinds that serve nobody else ([`DISPOSABLE`]); a build daemon, a database or `tmux` stays,
//! whoever started it. A stop is SIGTERM to the process and what runs under it, the deepest
//! first, after a fresh look shows the same process; one that ignores it is logged and left.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::log::{Action, Decision};
use crate::fleet::agent::usage::{Proc, DISPOSABLE};

pub const ID: &str = "processes";

/// How often processes are looked over.
pub const EVERY: Duration = Duration::from_secs(60);
/// How long a session must have been gone before what it left is stopped.
pub const GONE_FOR: Duration = Duration::from_secs(30 * 60);
/// How long a session must have been done: its owner may still come back to it.
const DONE_FOR_MS: u64 = 60 * 60 * 1000;
/// How long a filter must have waited without using the processor at all.
const BLOCKED_FOR: Duration = Duration::from_secs(30 * 60);
/// How old a command must be whose Claude Code process died without stopping it.
const ORPHAN_AGE_MS: u64 = 24 * 60 * 60 * 1000;

type Id = (u32, u64);

/// What the reaper needs to know of a listed session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionNow {
    /// When it finished; `None` while it has work or waits for someone.
    pub done_at_ms: Option<u64>,
    pub pinned: bool,
}

/// The sessions as the last complete listing had them, terminal ones too.
#[derive(Clone, Debug, Default)]
pub struct Sessions {
    pub listed: HashMap<String, SessionNow>,
    /// Sessions of this machine's profiles missing from the listing for [`GONE_FOR`].
    pub gone: HashSet<String>,
}

/// One process to stop, with everything under it.
#[derive(Clone, Debug, PartialEq)]
pub struct Stop {
    pub id: Id,
    pub name: String,
    pub why: String,
    /// The deepest first, `id` last.
    pub tree: Vec<Id>,
}

/// Finds what to stop. Kept between passes: whether a process made progress takes two looks.
#[derive(Default)]
pub struct Reaper {
    /// Processor time each waiting filter had used, and since when that hasn't changed.
    still: HashMap<Id, (u64, Instant)>,
    /// Told to stop before: not again, and not logged again.
    asked: HashSet<Id>,
}

impl Reaper {
    /// `stdin_is_socket` asks whether a process reads Claude Code's own end of a command's
    /// input, which stays open and empty for as long as the command runs.
    pub fn plan(
        &mut self,
        procs: &[Proc],
        sessions: &Sessions,
        stdin_is_socket: impl Fn(u32) -> bool,
        now: Instant,
        now_ms: u64,
    ) -> Vec<Stop> {
        let ids: HashSet<Id> = procs.iter().map(id).collect();
        self.still.retain(|i, _| ids.contains(i));
        self.asked.retain(|i| ids.contains(i));
        let mut out: Vec<Stop> = Vec::new();
        for p in procs {
            if self.asked.contains(&id(p)) || out.iter().any(|s| s.tree.contains(&id(p))) {
                continue;
            }
            let Some(why) = self.why(p, sessions, &stdin_is_socket, now, now_ms) else {
                continue;
            };
            let Some(tree) = tree(p, procs) else { continue };
            let name = match &p.what.detail {
                Some(d) => format!("{} {d}", p.what.kind),
                None => p.what.kind.clone(),
            };
            // One found first inside this one's tree goes with it.
            out.retain(|s| !tree.contains(&s.id));
            out.push(Stop {
                id: id(p),
                name,
                why,
                tree,
            });
        }
        out
    }

    fn why(
        &mut self,
        p: &Proc,
        sessions: &Sessions,
        stdin_is_socket: &impl Fn(u32) -> bool,
        now: Instant,
        now_ms: u64,
    ) -> Option<String> {
        if p.what.waits_for_input {
            let (cpu, since) = self.still.entry(id(p)).or_insert((p.cpu_ns, now));
            if *cpu != p.cpu_ns {
                (*cpu, *since) = (p.cpu_ns, now);
            }
            if now.duration_since(*since) >= BLOCKED_FOR && stdin_is_socket(p.pid) {
                return Some("waited 30 minutes for input that never comes".to_owned());
            }
        }
        // A shell Claude Code started for a command, and Claude Code itself gone.
        if p.what.wrapper && p.ppid == 1 && now_ms.saturating_sub(p.started_ms) >= ORPHAN_AGE_MS {
            return Some("its session's process ended over a day ago".to_owned());
        }
        if !DISPOSABLE.contains(&p.what.kind.as_str()) {
            return None;
        }
        let session = p.what.session.as_ref()?;
        if sessions.gone.contains(session) {
            return Some("its session is gone".to_owned());
        }
        let s = sessions.listed.get(session)?;
        let done = s.done_at_ms?;
        (!s.pinned && now_ms.saturating_sub(done) >= DONE_FOR_MS)
            .then(|| "its session finished over an hour ago".to_owned())
    }

    /// Notes that `stop` was carried out (or, in report mode, logged).
    pub fn done(&mut self, stop: &Stop) {
        self.asked.extend(stop.tree.iter().copied());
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
                let mut failed = None;
                for (pid, _) in s.tree.iter().filter(|i| there.contains(i)) {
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
                target: format!("pid {} {}", s.id.0, s.name),
                bytes: None,
                count: None,
                action,
                why,
            }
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
