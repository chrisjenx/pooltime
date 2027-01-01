//! The assistants whose lists can ask their owner something, and which sessions each looks after: what
//! those wait for the owner hears of in the assistant's alert ([`crate::fleet::server::push`]), and not
//! from each of them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use super::news::{on_lists, stopped, AWAY_FOR_GOOD, LOOK_EVERY};
use super::Head;
use crate::fleet::list::listed::Listed;
use crate::fleet::list::{Running, Whole};
use crate::fleet::proto::{AlertsWith, FleetSession, SessionInfo, With};
use crate::fleet::server::{covers, FleetState};
use crate::util::now_ms;

/// A list that is on or paused, with its assistant.
#[derive(Clone)]
pub struct Asking {
    pub head: Head,
    pub whole: Whole,
}

impl Asking {
    /// Whether it is on: a paused one tells its owner nothing.
    pub fn is_on(&self) -> bool {
        self.whole.about.running == Running::On
    }

    /// The id its assistant's session had when the list got it.
    pub fn assistant(&self) -> &str {
        self.whole.about.assistant.as_deref().unwrap_or_default()
    }

    /// Whether `s` is its assistant.
    pub fn is_its(&self, s: &SessionInfo) -> bool {
        self.may_have(s) && s.is(self.assistant())
    }

    /// The id that its assistant's session goes by in `sessions`.
    pub fn goes_by<'a>(&self, sessions: impl Iterator<Item = &'a FleetSession>) -> String {
        let its = sessions.map(|s| &s.info).find(|i| self.is_its(i));
        its.map_or(self.assistant(), |i| &i.session_id).to_owned()
    }

    fn may_have(&self, s: &SessionInfo) -> bool {
        s.profile.as_ref().is_none_or(|p| *p == self.head.profile)
    }

    /// Whether `s` is on a request that is still open.
    fn has_job(&self, s: &SessionInfo) -> bool {
        let open = (self.whole.requests.values()).filter(|r| r.closed_at.is_none());
        self.may_have(s) && open.flat_map(|r| &r.who).any(|w| s.is(&w.id))
    }
}

/// The lists as they were last read.
#[derive(Default)]
pub struct Known(Mutex<(Vec<Mark>, Arc<Vec<Asking>>)>);

/// What a list is read again for when it differs: its id, revision and whether it is on.
type Mark = (String, u64, Running);

/// Read the lists that changed, and tell the registry whose alert speaks for which session.
pub(in crate::fleet::server) async fn see(state: &FleetState) -> Arc<Vec<Asking>> {
    let (was, all) = state
        .asking
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let read = on_lists(state, move |l| {
        let heads = l.all()?;
        let now: Vec<_> = (heads.iter().map(|(h, a)| (h.id.clone(), h.rev, a.running))).collect();
        if now == was {
            return Ok(None);
        }
        let on = (heads.into_iter())
            .filter(|(_, a)| {
                matches!(a.running, Running::On | Running::Paused) && a.assistant.is_some()
            })
            // One that this build can't read hides no other.
            .filter_map(|(h, _)| l.read(&h.id).ok())
            .map(|(head, whole)| Asking { head, whole });
        Ok(Some((now, Arc::new(on.collect::<Vec<_>>()))))
    });
    let all = match read.await {
        Some(Some(new)) => {
            let all = new.1.clone();
            *state.asking.0.lock().unwrap_or_else(|e| e.into_inner()) = new;
            all
        }
        // Nothing new, or they can't be read now.
        _ => all,
    };
    let changed = {
        let mut reg = state.registry();
        let snap = reg.snapshot(Instant::now());
        let (alerts, mut let_go) = sorted(
            &all,
            snap.sessions.iter().chain(&snap.offline_sessions),
            |id| reg.automated(id).is_some(),
            now_ms(),
        );
        // Those of a list that is not on any more.
        let gone = reg.alerts_of(|list| !all.iter().any(|a| a.is_on() && a.head.id == list));
        let_go.extend(gone.into_iter().filter(|id| !alerts.contains_key(id)));
        let asking: HashSet<&str> = (snap.sessions.iter().chain(&snap.offline_sessions))
            .filter(|s| covers::asks(&s.info))
            .map(|s| s.info.session_id.as_str())
            .collect();
        let listed = listed(&all, snap.sessions.iter().chain(&snap.offline_sessions));
        reg.set_listed(listed) | reg.set_alerts(alerts, let_go, |id| asking.contains(id))
    };
    if changed {
        state.bump();
    }
    all
}

/// What `sessions` need that stands on a list, and whose that is.
fn listed<'a>(
    all: &[Asking],
    sessions: impl Iterator<Item = &'a FleetSession> + Clone,
) -> HashMap<String, (Listed, With)> {
    let mut out = HashMap::new();
    for a in all {
        let me = sessions.clone().map(|s| &s.info).find(|i| a.is_its(i));
        let Some(me) = me else { continue };
        let with = With {
            name: me.name.clone(),
            session: me.session_id.clone(),
            pending: false,
        };
        for s in sessions.clone().map(|s| &s.info) {
            let its = a.whole.listed(s);
            if a.may_have(s) && !a.is_its(s) && its != Listed::default() {
                out.entry(s.session_id.clone())
                    .or_insert((its, with.clone()));
            }
        }
    }
    out
}

/// Whose alert speaks for which of `sessions`, and which are to speak for themselves, as their assistant
/// was stopped.
///
/// A session tagged automated never alerts by itself, so its assistant's alert speaks for it as long as
/// the list is on. One that its owner started is theirs again while nobody hears what it asks.
fn sorted<'a>(
    all: &[Asking],
    sessions: impl Iterator<Item = &'a FleetSession> + Clone,
    automated: impl Fn(&str) -> bool,
    now: u64,
) -> (HashMap<String, AlertsWith>, HashSet<String>) {
    let (mut alerts, mut let_go) = (HashMap::new(), HashSet::new());
    for a in all.iter().filter(|a| a.is_on()) {
        let me = sessions.clone().find(|s| a.is_its(&s.info));
        let works = me.is_some_and(|s| {
            let gone = |at: u64| now.saturating_sub(at) >= AWAY_FOR_GOOD;
            !stopped(&s.info) && !s.offline_since.is_some_and(gone)
        });
        let with = AlertsWith {
            list: a.head.id.clone(),
            session: a.goes_by(sessions.clone()),
            ..AlertsWith::default()
        };
        let its = a.whole.its_sessions();
        for s in sessions.clone().map(|s| &s.info) {
            let id = &s.session_id;
            let own = a.is_its(s);
            let tagged = automated(id);
            let started = tagged && a.may_have(s) && its.iter().any(|i| s.is(i));
            if !own && !started && !a.has_job(s) {
                continue;
            }
            if works || (tagged && !own) {
                let waits = own && a.whole.questions.values().any(|q| q.open());
                let with = AlertsWith {
                    waits,
                    ..with.clone()
                };
                alerts.entry(id.clone()).or_insert(with);
            } else {
                let_go.insert(id.clone());
            }
        }
    }
    let_go.retain(|id| !alerts.contains_key(id));
    (alerts, let_go)
}

/// Keep the registry told where no push loop does ([`see`]): the phone app goes by it too.
pub(super) fn spawn(state: &Arc<FleetState>) {
    if state.lists.is_none() || state.push.active() {
        return;
    }
    let weak: Weak<FleetState> = Arc::downgrade(state);
    tokio::spawn(async move {
        while let Some(state) = weak.upgrade() {
            see(&state).await;
            drop(state);
            tokio::time::sleep(LOOK_EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::fleet::proto::{SessionState, SessionStatus};

    const NOW: u64 = 1_800_000_000_000;

    fn asking() -> Asking {
        let mut whole = Whole::default();
        whole.about.assistant = Some("lead".into());
        whole.about.running = Running::On;
        whole.about.setup = Some(
            serde_json::from_value(json!({"started_at": 1, "started": ["tagged", "taken"]}))
                .unwrap(),
        );
        for (n, who, closed) in [(1, "theirs", None), (2, "over", Some(5))] {
            let r = json!({
                "title": "Cart", "words": "", "kind": "feature", "asked_at": 1,
                "who": [{"id": who, "name": who}], "closed_at": closed,
            });
            whole.requests.insert(n, serde_json::from_value(r).unwrap());
        }
        let head = Head {
            id: "shop".into(),
            profile: "claude".into(),
            project: "o/shop".into(),
            machine: None,
            rev: 1,
            made_at: 1,
        };
        Asking { head, whole }
    }

    fn session(id: &str) -> FleetSession {
        FleetSession {
            machine: "mini-1".into(),
            info: SessionInfo {
                session_id: id.into(),
                profile: Some("claude".into()),
                project: "o/shop".into(),
                state: SessionState::Working,
                status: Some(SessionStatus::Busy),
                ..SessionInfo::default()
            },
            offline_since: None,
            placement: None,
        }
    }

    fn look(lead: FleetSession) -> (Vec<String>, Vec<String>) {
        let others = ["tagged", "taken", "theirs", "over", "other"].map(session);
        let mut elsewhere = session("theirs-too");
        elsewhere.info.other_ids = vec!["theirs".into()];
        elsewhere.info.profile = Some("claude-other".into());
        let all: Vec<_> = [lead, elsewhere].into_iter().chain(others).collect();
        let (alerts, let_go) = sorted(&[asking()], all.iter(), |id| id == "tagged", NOW);
        assert!(alerts
            .values()
            .all(|a| (a.list.as_str(), a.session.as_str()) == ("shop", "lead")));
        let mut alerts: Vec<_> = alerts.into_keys().collect();
        let mut let_go: Vec<_> = let_go.into_iter().collect();
        alerts.sort();
        let_go.sort();
        (alerts, let_go)
    }

    /// On an open request, or started by it and still its own; not one that the owner took, whose request
    /// is closed, that is on none, or that is another profile's.
    #[test]
    fn an_assistant_speaks_for_the_sessions_it_looks_after() {
        let none: Vec<String> = Vec::new();
        assert_eq!(
            look(session("lead")),
            (["lead", "tagged", "theirs"].map(String::from).into(), none)
        );
    }

    #[test]
    fn a_stopped_assistant_speaks_only_for_those_that_never_alert_themselves() {
        let stopped = || {
            let mut s = session("lead");
            (s.info.state, s.info.status) = (SessionState::Stopped, None);
            s
        };
        let away = |ago| FleetSession {
            offline_since: Some(NOW - ago),
            ..session("lead")
        };
        let expect = (
            vec!["tagged".to_owned()],
            ["lead", "theirs"].map(String::from).to_vec(),
        );
        assert_eq!(look(stopped()), expect);
        assert_eq!(look(away(AWAY_FOR_GOOD)), expect);
        // A machine that is back in a moment changes nothing.
        assert_eq!(look(away(1000)).0, ["lead", "tagged", "theirs"]);
        // Asleep is not stopped.
        let mut asleep = session("lead");
        (asleep.info.state, asleep.info.status) = (SessionState::Done, None);
        assert_eq!(look(asleep).0, ["lead", "tagged", "theirs"]);
        // Gone for good: nobody hears them.
        let (alerts, let_go) = look(session("somebody"));
        assert_eq!(
            (alerts, let_go),
            (vec!["tagged".into()], vec!["theirs".into()])
        );
    }
}
