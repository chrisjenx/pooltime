use super::*;
use crate::fleet::proto::{Activity, Automated, PrInfo, SessionInfo, With};

const NOW: u64 = 1_800_000_000_000;
const MIN: u64 = 60 * 1000;

fn session(change: impl FnOnce(&mut FleetSession)) -> FleetSession {
    let mut s = FleetSession {
        machine: "mini".into(),
        info: SessionInfo {
            session_id: "s1".into(),
            state: SessionState::Working,
            status: Some(SessionStatus::Idle),
            ..SessionInfo::default()
        },
        placement: None,
        offline_since: None,
    };
    change(&mut s);
    s
}

fn at(kind: ActivityKind, ago: u64) -> Option<Activity> {
    Some(Activity {
        kind,
        since: Some(NOW - ago),
        ..Activity::default()
    })
}

/// Each way a session can be, by what its machine reports: only a sign of life counts as work.
#[test]
fn what_a_session_is_at() {
    use ActivityKind::*;
    let idle = |ago| session(|s| s.info.activity = at(Idle, ago));
    let long = 3 * 60 * MIN;
    let still = |why| Life::Still(why, Some(NOW - long));
    let waits = |what: &str| Life::Waits(Some(what.into()), None);
    // As its machine sends it: without any time.
    let in_text = || {
        session(|s| {
            s.info.state = SessionState::Blocked;
            s.info.needs = Some("Shall I do the footer too?".into());
            s.info.status = None;
            s.info.alerts_with = Some(Default::default());
        })
    };
    let cases = [
        (
            "active",
            session(|s| s.info.activity = at(Active, 0)),
            Life::Works,
        ),
        (
            "subagents",
            session(|s| s.info.activity = at(Background, long)),
            Life::Works,
        ),
        ("just now", idle(19 * MIN), Life::Lately(NOW - 19 * MIN)),
        (
            "idle",
            idle(20 * MIN),
            Life::Still(Why::Idle, Some(NOW - 20 * MIN)),
        ),
        (
            "no answer from the model",
            session(|s| s.info.activity = at(Stalled, long)),
            still(Why::Idle),
        ),
        (
            "asleep",
            session(|s| {
                s.info.status = None;
                s.info.activity = at(Idle, long);
            }),
            still(Why::Idle),
        ),
        (
            "failed",
            session(|s| {
                s.info.state = SessionState::Failed;
                s.info.finished_at = Some(NOW - long);
            }),
            still(Why::Failed),
        ),
        (
            "done",
            session(|s| {
                s.info.state = SessionState::Done;
                s.info.finished_at = Some(NOW - long);
            }),
            still(Why::Ended),
        ),
        (
            "at a dialog nobody can answer",
            session(|s| {
                s.info.state = SessionState::Blocked;
                s.info.status = None;
                s.info.dialog_ended = true;
                s.info.activity = at(Idle, long);
            }),
            still(Why::Ended),
        ),
        (
            "asks",
            session(|s| s.info.state = SessionState::Blocked),
            Life::Asks,
        ),
        (
            "asks in its text, and no assistant looks after it",
            FleetSession {
                info: SessionInfo {
                    alerts_with: None,
                    ..in_text().info
                },
                ..in_text()
            },
            Life::Asks,
        ),
        (
            "another asks for it",
            session(|s| {
                s.info.state = SessionState::Blocked;
                s.info.with = Some(With::default());
            }),
            waits("an answer that another session gets"),
        ),
        (
            "named what it waits for",
            session(|s| {
                s.info.activity = at(Idle, long);
                s.info.automated = Some(Automated {
                    waiting_on: Some("Slack".into()),
                    ..Automated::default()
                });
            }),
            waits("an answer from Slack"),
        ),
        (
            "a run to come",
            session(|s| {
                s.info.activity = at(Scheduled, long);
                s.info.runs_at = Some(NOW + MIN);
            }),
            Life::Waits(Some("the next run on its schedule".into()), Some(NOW + MIN)),
        ),
        (
            "checks run",
            session(|s| {
                s.info.activity = at(Idle, long);
                s.info.prs = vec![PrInfo {
                    number: 7,
                    state: "open".into(),
                    checks_pending: 2,
                    ..PrInfo::default()
                }];
            }),
            waits("the checks of #7"),
        ),
        (
            "away",
            session(|s| {
                s.offline_since = Some(NOW - long);
                s.info.activity = at(Active, 0);
            }),
            waits("its machine, mini, which is offline"),
        ),
        (
            "away for days",
            session(|s| s.offline_since = Some(NOW - 30 * 60 * MIN)),
            Life::Still(Why::Offline, Some(NOW - 30 * 60 * MIN)),
        ),
        ("an older agent", session(|_| {}), Life::Works),
    ];
    for (name, s, want) in cases {
        assert_eq!(life(&s, None, NOW), want, "{name}");
    }
    for (since, want) in [
        (None, waits("an answer from the assistant")),
        (Some(NOW - 19 * MIN), waits("an answer from the assistant")),
        (
            Some(NOW - 20 * MIN),
            Life::Still(Why::Idle, Some(NOW - 20 * MIN)),
        ),
    ] {
        assert_eq!(life(&in_text(), since, NOW), want, "{since:?}");
    }
}

/// With what a machine really sends of a session that ended its turn with a question: no time at all.
#[test]
fn a_question_that_its_assistant_leaves_is_stuck_in_the_end() {
    use crate::fleet::list::state::State;
    use crate::fleet::proto::{AlertsWith, MachineReport};
    use crate::fleet::server::{auth::FleetAuth, Settings};
    let dir = tempfile::tempdir().unwrap();
    let report = || MachineReport {
        machine: "mini".into(),
        sessions: vec![SessionInfo {
            session_id: "s1".into(),
            profile: Some("p".into()),
            project: "o/shop".into(),
            state: SessionState::Blocked,
            needs: Some("Shall I do the footer too?".into()),
            ..SessionInfo::default()
        }],
        ..MachineReport::default()
    };
    let server = || {
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let state = FleetState::new(auth, Settings::default());
        let mut reg = state.registry();
        reg.report("mini", report(), Instant::now());
        let alerts = HashMap::from([("s1".to_owned(), AlertsWith::default())]);
        reg.set_alerts(alerts, HashSet::new(), |_| true);
        drop(reg);
        state
    };
    let head = Head {
        id: "l".into(),
        profile: "p".into(),
        project: "o/shop".into(),
        machine: None,
        rev: 1,
        made_at: 1,
    };
    let list: Whole = {
        let r = serde_json::json!({"title": "a", "words": "b", "asked_at": 1, "begun_at": 1,
            "who": [{"id": "s1", "name": "s1"}]});
        let mut l = Whole::default();
        l.requests.insert(1, serde_json::from_value(r).unwrap());
        l
    };
    let at = |state: &FleetState, told: Option<u64>, now: u64| {
        let told = told.map(|at| {
            let (which, times) = (String::new(), 1);
            ("waits:s1".to_owned(), Told { which, at, times })
        });
        let known = Known {
            told: told.into_iter().collect(),
            last_on: HashMap::new(),
        };
        let snap = state.registry().snapshot(Instant::now());
        let all = standing(state, &snap, &head, &list, &known, now, false);
        assert!(all.open.is_empty(), "it is not for the user to answer");
        all.states[&1].state
    };
    let state = server();
    let now = crate::util::now_ms();
    assert_eq!(at(&state, None, now), Some(State::Waiting));
    // The same question, reported again and again.
    state.registry().report("mini", report(), Instant::now());
    assert_eq!(at(&state, None, now + 19 * MIN), Some(State::Waiting));
    assert_eq!(at(&state, None, now + 21 * MIN), Some(State::Stuck));
    // Another question than the one it was told of before.
    let idle = || {
        let mut r = report();
        r.sessions[0].state = SessionState::Working;
        r
    };
    state.registry().report("mini", idle(), Instant::now());
    state.registry().report("mini", report(), Instant::now());
    let before = Some(now - 90 * MIN);
    assert_eq!(at(&state, before, now), Some(State::Waiting));
    // A server that just started knows when the assistant was told.
    drop(state);
    let state = server();
    assert_eq!(at(&state, None, now + 2 * MIN), Some(State::Waiting));
    assert_eq!(at(&state, Some(now - 21 * MIN), now), Some(State::Stuck));
}
