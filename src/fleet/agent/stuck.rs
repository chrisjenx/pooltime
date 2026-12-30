//! Notices commands of a session that never end (a poll whose condition never comes true, a
//! program waiting for something that won't happen) and tells the session, once each. Nothing is
//! stopped: from outside a long wait that is meant looks the same, and the session knows which
//! it is.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::usage::Proc;

/// How long a command must have done next to nothing. A polling loop does a little each round,
/// so it isn't asked to be quite still ([`BUSY`]).
pub const QUIET_FOR: Duration = Duration::from_secs(2 * 60 * 60);
/// How long after a message that didn't get through the next try waits.
const RETRY_AFTER: Duration = Duration::from_secs(30 * 60);
/// Programs named in a message.
const MAX_NAMED: usize = 5;
/// The share of one core from which a command counts as working.
const BUSY: f64 = 0.01;
/// Programs that wait for good reason: a tunnel or a shell on another machine.
const MEANT: [&str; 4] = ["ssh", "pooltime", "tmux", "screen"];

type Id = (u32, u64);

/// A session by its Claude Code process.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Running {
    pub session: String,
    pub profile: String,
    /// It waits for its owner: a message now would start a turn over the open question.
    pub asks: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stuck {
    pub id: Id,
    pub session: String,
    pub profile: String,
    /// The session's Claude Code process, which is found by it whatever id it goes by now.
    pub claude_pid: u32,
    pub age: Duration,
    /// What runs in it now, by program name.
    pub runs: Vec<String>,
    /// Every process of the command.
    pub pids: Vec<u32>,
}

impl Stuck {
    /// The words the session gets. Names and numbers only, so nothing needs escaping.
    pub fn text(&self) -> String {
        let more = match self.runs.len() > MAX_NAMED {
            true => ", …",
            false => "",
        };
        let named = self.runs[..self.runs.len().min(MAX_NAMED)].join(", ");
        let runs = match named.is_empty() {
            true => String::new(),
            false => format!(" It now runs: {named}{more}."),
        };
        let pid = self.id.0;
        format!(
            "A command this session started has run for {} and has done almost nothing for the \
             last 2 hours, so it may be stuck: process {pid}.{runs}\n\
             See what it is with `ps -o etime,command -p {pid}`. If it waits for something that \
             will not come, stop it and carry on without it; if a subagent started it, that \
             subagent may be stuck too. If it is meant to keep running, leave it. This is an \
             automatic notice from pooltime, sent once per command, not from your user. No reply \
             needed.",
            crate::util::human_duration(self.age)
        )
    }
}

/// Follows the commands of running sessions.
#[derive(Default)]
pub struct Watch {
    /// When each command was last seen working, and the processor time it had used by then.
    worked: HashMap<Id, (Instant, u64)>,
    told: HashSet<Id>,
    /// When a message that didn't get through is tried again.
    retry: HashMap<Id, Instant>,
    /// Keeps `told` over a restart: the agent updates itself more often than a command ends.
    file: Option<PathBuf>,
}

impl Watch {
    pub fn load(state_dir: &Path) -> Watch {
        let file = state_dir.join("told-commands.json");
        let told = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Watch {
            told,
            file: Some(file),
            ..Watch::default()
        }
    }

    /// The commands to tell about now. `sessions` by the pid of their Claude Code process.
    pub fn look(
        &mut self,
        procs: &[Proc],
        sessions: &HashMap<u32, Running>,
        now: Instant,
        now_ms: u64,
    ) -> Vec<Stuck> {
        // A look that failed says nothing, and must not make this forget what it told.
        if procs.is_empty() {
            return Vec::new();
        }
        let ids: HashSet<Id> = procs.iter().map(id).collect();
        self.retry.retain(|i, _| ids.contains(i));
        self.worked.retain(|i, _| ids.contains(i));
        self.told.retain(|i| ids.contains(i));
        let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
        let mut children: HashMap<u32, Vec<&Proc>> = HashMap::new();
        for p in procs {
            children.entry(p.ppid).or_default().push(p);
        }
        let mut out = Vec::new();
        for p in procs.iter().filter(|p| p.what.wrapper) {
            // A subshell shows its parent's command line: only the first counts.
            if by_pid.get(&p.ppid).is_some_and(|q| q.what.wrapper) {
                continue;
            }
            let owner = std::iter::successors(by_pid.get(&p.ppid), |q| by_pid.get(&q.ppid))
                .take(32)
                .find_map(|q| Some((q.pid, sessions.get(&q.pid)?)));
            let Some((claude_pid, owner)) = owner else {
                continue;
            };
            let under = under(p, &children);
            let cpu: u64 = under.iter().map(|q| q.cpu_ns + q.child_ns).sum();
            let (since, had) = self.worked.entry(id(p)).or_insert((now, cpu));
            let quiet = now.duration_since(*since);
            // Less than before: a child ended whose time its parent hasn't been given yet.
            if cpu.saturating_sub(*had) as f64 > quiet.as_nanos() as f64 * BUSY && cpu != *had {
                (*since, *had) = (now, cpu);
                continue;
            }
            let later = self.retry.get(&id(p)).is_some_and(|at| now < *at);
            if quiet < QUIET_FOR || owner.asks || later || self.told.contains(&id(p)) {
                continue;
            }
            let mut runs: Vec<String> = under[1..]
                .iter()
                .filter(|q| !q.what.wrapper)
                .map(|q| q.what.kind.clone())
                .collect();
            runs.sort_unstable();
            runs.dedup();
            if runs.iter().any(|r| MEANT.contains(&r.as_str())) {
                continue;
            }
            out.push(Stuck {
                id: id(p),
                session: owner.session.clone(),
                profile: owner.profile.clone(),
                claude_pid,
                age: Duration::from_millis(now_ms.saturating_sub(p.started_ms)),
                runs,
                pids: under.iter().map(|q| q.pid).collect(),
            });
        }
        out
    }

    /// A command that turned out to serve a port: looked at anew in [`QUIET_FOR`].
    pub fn serves(&mut self, id: Id, now: Instant) {
        if let Some((since, _)) = self.worked.get_mut(&id) {
            *since = now;
        }
    }

    /// Notes a command as told, before the message goes: one that may have arrived is never
    /// sent again. `false` when it was already.
    pub fn claim(&mut self, id: Id) -> bool {
        let new = self.told.insert(id);
        if new {
            self.save();
        }
        new
    }

    /// The message surely didn't arrive: tried again after [`RETRY_AFTER`].
    pub fn not_sent(&mut self, id: Id, now: Instant) {
        self.told.remove(&id);
        self.retry.insert(id, now + RETRY_AFTER);
        self.save();
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let saved = serde_json::to_vec(&self.told)
            .map_err(std::io::Error::other)
            .and_then(|b| crate::fsutil::atomic_write(file, &b, 0o600));
        if let Err(e) = saved {
            tracing::warn!("{}: {e}", file.display());
        }
    }
}

fn id(p: &Proc) -> Id {
    (p.pid, p.start_id)
}

/// `p` first, then everything under it.
fn under<'a>(p: &'a Proc, children: &HashMap<u32, Vec<&'a Proc>>) -> Vec<&'a Proc> {
    let mut line = vec![p];
    let mut at = 0;
    while let Some(q) = line.get(at) {
        for c in children.get(&q.pid).into_iter().flatten() {
            if !line.iter().any(|l| l.pid == c.pid) {
                line.push(c);
            }
        }
        at += 1;
    }
    line
}

#[cfg(test)]
#[path = "stuck/tests.rs"]
mod tests;
