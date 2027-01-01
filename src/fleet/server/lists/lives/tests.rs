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
    let in_text = |ago| {
        session(|s| {
            s.info.state = SessionState::Blocked;
            s.info.needs = Some("Shall I do the footer too?".into());
            s.info.activity = at(Idle, ago);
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
            "asks the assistant in its text, lately",
            in_text(5 * MIN),
            waits("an answer from the assistant"),
        ),
        (
            "asks the assistant in its text",
            in_text(long),
            still(Why::Idle),
        ),
        (
            "asks in its text, and no assistant looks after it",
            FleetSession {
                info: SessionInfo {
                    alerts_with: None,
                    ..in_text(long).info
                },
                ..in_text(long)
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
        assert_eq!(life(&s, NOW), want, "{name}");
    }
}
