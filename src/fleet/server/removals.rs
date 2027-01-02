//! Removing a session that can't be reached: its machine is offline, or a move of it has not
//! started it on its new machine yet. It leaves the list at once; the server keeps the owner's
//! word in a file and removes it there once that machine reports it again. What changed meanwhile
//! wins: a session that went on, or that `claude rm` refuses (commits on no remote), is listed
//! again instead.

use super::registry::{Registry, Whereabouts};
use super::{CallError, FleetState};
use crate::fleet::proto::{Command, CommandResult, SessionInfo, SessionState};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const FILE: &str = "removals.json";

/// A machine not back by then: the session is listed again should it ever return.
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long after a removal was sent it is sent again, when the session is still listed.
const RETRY: Duration = Duration::from_secs(60);

/// A session the owner removed while it could not be reached.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Removal {
    /// The machine it was on, or on its way to.
    machine: String,
    /// Unix milliseconds.
    asked_at: u64,
    /// [`SessionInfo::finished_at`] as the owner saw it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished_at: Option<u64>,
    /// Its state then.
    state: SessionState,
    /// It was on its way there: what it did before says nothing of it now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    moving: bool,
}

impl Removal {
    /// Whether the session, now `info` on `machine`, is as the owner saw it. One that a move
    /// brought there (`moved_to`) since had been stopped for that and started again.
    fn holds(&self, machine: &str, info: &SessionInfo, moved_to: Option<&str>) -> bool {
        if self.moving || machine != self.machine {
            return moved_to == Some(machine);
        }
        (self.finished_at, self.state) == (info.finished_at, info.state)
    }
}

/// The removals not done yet, by session id, in `removals.json`.
pub struct RemovalStore {
    path: Option<PathBuf>,
    all: BTreeMap<String, Removal>,
    /// When each was last sent.
    sent: HashMap<String, Instant>,
}

impl RemovalStore {
    /// The store under `dir` (`None`: kept in memory only).
    pub fn open(dir: Option<&Path>) -> RemovalStore {
        let path = dir.map(|d| d.join(FILE));
        let read = |p: &Path| match std::fs::read(p) {
            Ok(b) => serde_json::from_slice(&b).map_err(anyhow::Error::from),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.into()),
        };
        let all = path.as_deref().map(read).transpose();
        let all = all.unwrap_or_else(|e| {
            tracing::warn!("the removals still to do can't be read: {e:#}");
            None
        });
        RemovalStore {
            path,
            all: all.unwrap_or_default(),
            sent: HashMap::new(),
        }
    }

    pub fn ids(&self) -> HashSet<String> {
        self.all.keys().cloned().collect()
    }

    /// Machine `old` is `new` now: what is to be removed there still is. Written each time, so a
    /// run after one that couldn't write does.
    pub fn rename_machine(&mut self, old: &str, new: &str) -> anyhow::Result<()> {
        for r in self.all.values_mut().filter(|r| r.machine == old) {
            r.machine = new.to_owned();
        }
        self.write(&self.all)
    }

    fn write(&self, all: &BTreeMap<String, Removal>) -> anyhow::Result<()> {
        if let Some(path) = &self.path {
            if let Some(dir) = path.parent() {
                crate::fleet::tls::create_private_dir(dir)?;
            }
            crate::fsutil::atomic_write(path, &serde_json::to_vec_pretty(all)?, 0o600)?;
        }
        Ok(())
    }

    /// Set (or with `None` forget) `id`'s removal, written down before it counts.
    fn set(&mut self, id: &str, r: Option<Removal>) -> anyhow::Result<()> {
        let mut next = self.all.clone();
        match r {
            Some(r) => next.insert(id.to_owned(), r),
            None => next.remove(id),
        };
        self.write(&next)?;
        self.all = next;
        self.sent.remove(id);
        Ok(())
    }
}

impl FleetState {
    fn set_removal(&self, id: &str, r: Option<Removal>) -> anyhow::Result<()> {
        {
            let mut store = self.removals();
            store.set(id, r)?;
            let ids = store.ids();
            self.registry().set_removed(ids);
        }
        self.bump();
        Ok(())
    }

    /// Remove `id` for the owner although it can't be reached now; the machine it is on and what
    /// becomes of it there. `None` when it can be reached, or nobody has it.
    pub(super) fn remove_unreachable(
        &self,
        id: &str,
        now: Instant,
    ) -> Option<anyhow::Result<(String, String)>> {
        let (machine, info, moving) = self.registry().unreachable(id, now)?;
        let sid = info.session_id;
        let removal = Removal {
            machine: machine.clone(),
            asked_at: crate::util::now_ms(),
            finished_at: info.finished_at,
            state: info.state,
            moving,
        };
        let why = match moving {
            true => format!("it hasn't started on {machine} yet"),
            false => format!("{machine} can't be reached now"),
        };
        let note = format!("off the list: {why}, so it is removed there as soon as it can be");
        Some(self.set_removal(&sid, Some(removal)).map(|()| {
            tracing::info!(session = %sid, machine = %machine, moving, "a session that can't be reached was removed by the owner");
            (machine, note)
        }))
    }

    /// Go on with the removals after `machine`'s report: send those whose session it lists, and
    /// forget those whose session is gone. Only by its own report: what others are known to list
    /// may be from before they were away.
    pub(super) fn settle_removals(self: &Arc<Self>, machine: &str, now: Instant) {
        let (mut send, mut forget) = (Vec::new(), Vec::new());
        {
            let mut store = self.removals();
            if store.all.is_empty() {
                return;
            }
            let RemovalStore { all, sent, .. } = &mut *store;
            let reg = self.registry();
            for (id, r) in all.iter() {
                // While it is being removed, it is stopped first: no sign that it went on.
                let going =
                    (sent.get(id)).is_some_and(|t| now.saturating_duration_since(*t) < RETRY);
                match look(&reg, machine, id, r, now) {
                    Next::Forget(why) => forget.push((id.clone(), why)),
                    Next::Wait => {}
                    Next::Send | Next::WentOn if going => {}
                    Next::WentOn => forget.push((id.clone(), "it went on meanwhile")),
                    Next::Send => {
                        sent.insert(id.clone(), now);
                        send.push(id.clone());
                    }
                }
            }
        }
        for (id, why) in forget {
            tracing::info!(session = %id, "a removal that waited is over: {why}");
            self.end_removal(&id);
        }
        for id in send {
            let (state, machine) = (self.clone(), machine.to_owned());
            tokio::spawn(async move { state.send_removal(&id, &machine).await });
        }
    }

    fn end_removal(&self, id: &str) {
        if let Err(e) = self.set_removal(id, None) {
            tracing::warn!(session = %id, "a removal that is over: {e:#}");
        }
    }

    /// Remove `id` on `machine`. Once it did, the removal stays until a report lacks the session,
    /// so its row never shows in between; when the session may not go, it is listed again.
    async fn send_removal(&self, id: &str, machine: &str) {
        let command = Command::Remove {
            session_id: id.to_owned(),
        };
        let wait = self.settings.command_wait;
        let r: CommandResult = match self.call(machine, command, wait).await {
            Ok(r) => r,
            Err(CallError::Enqueue(super::registry::EnqueueError::Unsupported(_))) => {
                CommandResult::err("its agent can't")
            }
            // Away again, or slow: tried again with a later report.
            Err(_) => return,
        };
        if r.ok {
            tracing::info!(session = %id, machine = %machine, "removed a session the owner had removed while it couldn't be reached");
            return;
        }
        let why = r.error.unwrap_or_default();
        tracing::info!(session = %id, machine = %machine, "a session removed while it couldn't be reached is listed again: {why}");
        self.end_removal(id);
    }
}

#[derive(Debug, PartialEq)]
enum Next {
    Send,
    Wait,
    /// It is not as the owner saw it: listed again.
    WentOn,
    Forget(&'static str),
}

/// What to do about removal `r` of `id` after `reporter`'s report.
fn look(reg: &Registry, reporter: &str, id: &str, r: &Removal, now: Instant) -> Next {
    let age = crate::util::now_ms().saturating_sub(r.asked_at);
    if age > KEEP.as_millis() as u64 {
        return Next::Forget("its machine was away for too long");
    }
    match reg.whereabouts(id, &r.machine, now) {
        Whereabouts::On(machine, _) if machine != reporter => Next::Wait,
        Whereabouts::On(machine, info) if r.holds(machine, info, reg.moved_to(id)) => Next::Send,
        Whereabouts::On(..) => Next::WentOn,
        Whereabouts::Away => Next::Wait,
        Whereabouts::Gone => Next::Forget("the session is gone"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::registry::{Arrival, MoveOverlay};
    use super::*;
    use crate::fleet::proto::MachineReport;

    fn removal(moving: bool) -> Removal {
        Removal {
            machine: "mini-1".into(),
            asked_at: crate::util::now_ms(),
            finished_at: None,
            state: SessionState::Working,
            moving,
        }
    }

    #[test]
    fn removals_outlast_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let mut store = RemovalStore::open(Some(d.path()));
        store.set("s1", Some(removal(false))).unwrap();
        store.set("s2", Some(removal(true))).unwrap();
        store.set("s1", None).unwrap();
        let again = RemovalStore::open(Some(d.path()));
        assert_eq!(again.all, store.all);
        assert_eq!(again.ids(), HashSet::from(["s2".to_string()]));
    }

    fn report(ids: &[&str], state: SessionState) -> MachineReport {
        let one = |id: &&str| SessionInfo {
            session_id: id.to_string(),
            state,
            ..Default::default()
        };
        MachineReport {
            sessions: ids.iter().map(one).collect(),
            ..Default::default()
        }
    }

    fn moved(arrival: Arrival) -> HashMap<String, MoveOverlay> {
        let m = MoveOverlay {
            holder: Some("mini-1".into()),
            arrival,
            ..Default::default()
        };
        HashMap::from([("s1".to_string(), m)])
    }

    const W: SessionState = SessionState::Working;

    #[test]
    fn a_session_whose_move_never_started_it_can_be_removed() {
        let t0 = Instant::now();
        let mut reg = Registry::new(Duration::from_secs(15));
        reg.report("laptop", report(&["s1", "s2"], W), t0);
        reg.report("mini-1", report(&[], W), t0);
        assert!(reg.unreachable("s1", t0).is_none(), "on the laptop");
        reg.set_moves(moved(Arrival::Awaited));
        let (machine, _, moving) = reg.unreachable("s1", t0).unwrap();
        assert_eq!((machine.as_str(), moving), ("mini-1", true));
        assert!(reg.unreachable("s2", t0).is_none());
        reg.set_removed(HashSet::from(["s1".to_string()]));
        assert_eq!(reg.snapshot(t0).sessions.len(), 1, "only s2");
        // Nothing is sent, nor given up, until it runs there, or while its first report there is
        // still to come.
        let r = removal(true);
        assert_eq!(look(&reg, "mini-1", "s1", &r, t0), Next::Wait);
        reg.report("laptop", report(&[], W), t0);
        reg.set_moves(moved(Arrival::Arriving));
        assert_eq!(look(&reg, "mini-1", "s1", &r, t0), Next::Wait);
        reg.report("mini-1", report(&["s1"], W), t0);
        assert_eq!(look(&reg, "mini-1", "s1", &r, t0), Next::Send);
        // Its old copy on the laptop is no reason to go on.
        reg.report("laptop", report(&["s1"], W), t0);
        reg.report("mini-1", report(&[], W), t0);
        assert!(matches!(
            look(&reg, "mini-1", "s1", &r, t0),
            Next::Forget(_)
        ));
    }

    #[test]
    fn a_session_on_its_way_from_a_machine_that_is_away_is_removed_where_it_goes() {
        let t0 = Instant::now();
        let away = t0 + Duration::from_secs(20);
        let mut reg = Registry::new(Duration::from_secs(15));
        reg.report("laptop", report(&["s1"], SessionState::Stopped), t0);
        reg.set_moves(moved(Arrival::Awaited));
        reg.report("mini-1", report(&[], W), away);
        let (machine, _, moving) = reg.unreachable("s1", away).unwrap();
        assert_eq!((machine.as_str(), moving), ("mini-1", true));
        // Its move committed only after the owner removed it.
        let r = Removal {
            machine: "laptop".into(),
            state: SessionState::Stopped,
            ..removal(false)
        };
        reg.report("mini-1", report(&["s1"], W), away);
        assert_eq!(look(&reg, "mini-1", "s1", &r, away), Next::Send);
        // Without a move, somebody went on with it there.
        reg.set_moves(HashMap::new());
        assert_eq!(look(&reg, "mini-1", "s1", &r, away), Next::WentOn);
    }

    #[test]
    fn only_a_machines_own_new_report_removes_its_session() {
        let t0 = Instant::now();
        let back = t0 + Duration::from_secs(20);
        let mut reg = Registry::new(Duration::from_secs(15));
        reg.report("mini-1", report(&["s1"], W), t0);
        let r = removal(false);
        // It polls again before it reports, and another machine reports meanwhile.
        reg.touch("mini-1", back);
        reg.report("laptop", report(&[], W), back);
        assert_eq!(look(&reg, "laptop", "s1", &r, back), Next::Wait);
        // Its poll says nothing of what it has now.
        assert_eq!(look(&reg, "mini-1", "s1", &r, back), Next::Wait);
        reg.report("mini-1", report(&["s1"], W), back);
        assert_eq!(look(&reg, "mini-1", "s1", &r, back), Next::Send);
        reg.report("mini-1", report(&["s1"], SessionState::Blocked), back);
        assert_eq!(look(&reg, "mini-1", "s1", &r, back), Next::WentOn);
    }

    #[test]
    fn a_removal_waits_for_its_machine_but_not_for_ever() {
        let t0 = Instant::now();
        // The machine was away for so long that a server started since doesn't know it.
        let mut reg = Registry::new(Duration::from_secs(15));
        reg.report("laptop", report(&[], W), t0);
        let r = removal(false);
        assert_eq!(look(&reg, "laptop", "s1", &r, t0), Next::Wait);
        let old = Removal { asked_at: 0, ..r };
        assert!(matches!(
            look(&reg, "laptop", "s1", &old, t0),
            Next::Forget(_)
        ));
        reg.report("mini-1", report(&["s1"], W), t0);
        assert!(matches!(
            look(&reg, "mini-1", "s1", &old, t0),
            Next::Forget(_)
        ));
    }
}
