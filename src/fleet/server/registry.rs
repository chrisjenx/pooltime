//! The server's in-memory view of the fleet: each machine's last report, its command queue and the
//! commands awaiting a result. Nothing here is persisted; agents repopulate it within seconds.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, Notify};

use super::placement::{self, Candidate, PlacementError};
use crate::fleet::proto::{
    Command, CommandResult, FleetSession, MachineInfo, MachineReport, QueuedCommand, Snapshot,
};

struct Entry {
    report: MachineReport,
    last_seen: Instant,
    queue: VecDeque<QueuedCommand>,
    notify: Arc<Notify>,
}

struct Pending {
    machine: String,
    tx: oneshot::Sender<CommandResult>,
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
    next_id: u64,
    round_robin: usize,
    stale_after: Duration,
}

impl Registry {
    pub fn new(stale_after: Duration) -> Registry {
        Registry {
            machines: BTreeMap::new(),
            pending: HashMap::new(),
            next_id: 1,
            round_robin: 0,
            stale_after,
        }
    }

    fn online(&self, e: &Entry, now: Instant) -> bool {
        now.saturating_duration_since(e.last_seen) < self.stale_after
    }

    /// Record a report; the machine's name is the authenticated one, not the body's.
    pub fn report(&mut self, name: &str, mut report: MachineReport, now: Instant) {
        report.machine = name.to_string();
        // `FleetSession` sets `machine` beside the flattened info; a duplicate key breaks views.
        for s in &mut report.sessions {
            s.extra.remove("machine");
        }
        match self.machines.get_mut(name) {
            Some(e) => {
                e.report = report;
                e.last_seen = now;
            }
            None => {
                self.machines.insert(
                    name.to_string(),
                    Entry {
                        report,
                        last_seen: now,
                        queue: VecDeque::new(),
                        notify: Arc::new(Notify::new()),
                    },
                );
            }
        }
    }

    /// An agent polling for commands: counts as a heartbeat. `None` until it has reported.
    pub fn touch(&mut self, name: &str, now: Instant) -> Option<Arc<Notify>> {
        let e = self.machines.get_mut(name)?;
        e.last_seen = now;
        Some(e.notify.clone())
    }

    pub fn take_commands(&mut self, name: &str) -> Vec<QueuedCommand> {
        self.machines
            .get_mut(name)
            .map(|e| e.queue.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn snapshot(&self, now: Instant) -> Snapshot {
        let machines = self
            .machines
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
            })
            .collect();
        Snapshot {
            machines,
            sessions: self.sessions(now),
        }
    }

    /// Sessions of online machines keyed by session id; when two machines report one id, the
    /// one seen last holds it.
    fn sessions(&self, now: Instant) -> Vec<FleetSession> {
        let mut by_id: BTreeMap<&str, (Instant, FleetSession)> = BTreeMap::new();
        for (name, e) in self.machines.iter().filter(|(_, e)| self.online(e, now)) {
            for s in &e.report.sessions {
                let newer = by_id
                    .get(s.session_id.as_str())
                    .is_none_or(|(seen, _)| e.last_seen > *seen);
                if newer {
                    by_id.insert(
                        &s.session_id,
                        (
                            e.last_seen,
                            FleetSession {
                                machine: name.clone(),
                                info: s.clone(),
                            },
                        ),
                    );
                }
            }
        }
        let mut out: Vec<FleetSession> = by_id.into_values().map(|(_, s)| s).collect();
        out.sort_by(|a, b| (&a.machine, &a.info.session_id).cmp(&(&b.machine, &b.info.session_id)));
        out
    }

    pub fn holder(&self, session_id: &str, now: Instant) -> Option<String> {
        self.sessions(now)
            .into_iter()
            .find(|s| s.info.session_id == session_id)
            .map(|s| s.machine)
    }

    /// `machine`'s own name for `repo` (a name or a GitHub project).
    pub fn repo_name(&self, machine: &str, repo: &str) -> Option<String> {
        let e = self.machines.get(machine)?;
        placement::repo_name(&e.report, repo).map(str::to_owned)
    }

    /// Pick a machine for a new session in `repo`; one picked automatically must also list
    /// `needs` (a forced one that lacks it is refused when the command is queued).
    pub fn place(
        &mut self,
        repo: &str,
        requested: Option<&str>,
        needs: &str,
        now: Instant,
    ) -> Result<String, PlacementError> {
        let candidates: Vec<Candidate<'_>> = self
            .machines
            .iter()
            .filter(|(_, e)| {
                requested.is_some() || e.report.capabilities.iter().any(|c| c == needs)
            })
            .map(|(name, e)| Candidate {
                name,
                report: &e.report,
                online: self.online(e, now),
            })
            .collect();
        let chosen = placement::choose(&candidates, repo, requested, self.round_robin)?;
        self.round_robin = self.round_robin.wrapping_add(1);
        Ok(chosen)
    }

    /// Queue `command` for `machine` (online, with the capability the command needs) and wake
    /// its poll. The receiver gets the agent's result.
    pub fn enqueue(
        &mut self,
        machine: &str,
        command: Command,
        now: Instant,
    ) -> Result<(String, oneshot::Receiver<CommandResult>), EnqueueError> {
        let stale = self.stale_after;
        let e = self
            .machines
            .get_mut(machine)
            .filter(|e| now.saturating_duration_since(e.last_seen) < stale)
            .ok_or_else(|| EnqueueError::Offline(machine.to_string()))?;
        let needed = command
            .capability()
            .ok_or_else(|| EnqueueError::Unsupported(machine.to_string()))?;
        if !e.report.capabilities.iter().any(|c| c == needed) {
            return Err(EnqueueError::Unsupported(machine.to_string()));
        }
        let id = format!("c{}", self.next_id);
        self.next_id += 1;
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
            },
        );
        Ok((id, rx))
    }

    /// Deliver an agent's result; false when the command is unknown, already answered or
    /// belongs to another machine.
    pub fn complete(&mut self, machine: &str, id: &str, result: CommandResult) -> bool {
        match self.pending.get(id) {
            Some(p) if p.machine == machine => {}
            _ => return false,
        }
        if let Some(p) = self.pending.remove(id) {
            let _ = p.tx.send(result);
        }
        true
    }

    /// Forget a command nobody waits for any more (timeout), queued or not.
    pub fn cancel(&mut self, id: &str) {
        if let Some(p) = self.pending.remove(id) {
            if let Some(e) = self.machines.get_mut(&p.machine) {
                e.queue.retain(|q| q.id != id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{Repo, SessionInfo};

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
        r.touch("a", late);
        assert_eq!(r.holder("s1", late), Some("a".into()));
    }

    #[test]
    fn session_moving_machines_is_one_row_held_by_the_latest() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&["s1"]), t0);
        r.report("b", report(&["s1"]), t0 + Duration::from_secs(1));
        let s = r.snapshot(t0 + Duration::from_secs(2)).sessions;
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].machine, "b");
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
        assert!(!r.complete("b", &id, CommandResult::default()));
        assert!(r.complete(
            "a",
            &id,
            CommandResult {
                ok: true,
                ..Default::default()
            }
        ));
        assert!(rx.await.unwrap().ok);
        assert!(!r.complete("a", &id, CommandResult::default()));
    }

    #[test]
    fn cancel_removes_a_queued_command() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        r.report("a", report(&[]), t0);
        let (id, _rx) = r.enqueue("a", stop("s"), t0).unwrap();
        r.cancel(&id);
        assert!(r.take_commands("a").is_empty());
        assert!(!r.complete("a", &id, CommandResult::default()));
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
    fn report_uses_the_authenticated_name() {
        let t0 = Instant::now();
        let mut r = Registry::new(Duration::from_secs(15));
        let mut rep = report(&[]);
        rep.machine = "spoof".into();
        r.report("a", rep, t0);
        assert_eq!(r.snapshot(t0).machines[0].name, "a");
    }
}
