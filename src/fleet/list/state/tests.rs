use serde_json::json;

use super::*;

const NOW: u64 = 1_800_000_000_000;
const MIN: u64 = 60 * 1000;

struct Rig {
    l: Whole,
    lives: HashMap<&'static str, Life>,
    told: HashMap<String, Told>,
    open: Vec<Open>,
    night: bool,
}

impl Rig {
    fn new() -> Rig {
        let mut l = Whole::default();
        l.about.stages = serde_json::from_value(json!([
            {"name": "asked", "group": "waiting"},
            {"name": "building", "group": "moving"},
            {"name": "live", "group": "done"},
            {"name": "you look", "group": "yours"},
        ]))
        .unwrap();
        Rig {
            l,
            lives: HashMap::new(),
            told: HashMap::new(),
            open: Vec::new(),
            night: false,
        }
    }

    fn add(&mut self, n: u64, more: Value) -> &mut Rig {
        let asked = NOW - 50 * HOUR;
        let mut r = json!({"title": format!("T{n}"), "words": "w", "asked_at": asked});
        r.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        self.l
            .requests
            .insert(n, serde_json::from_value(r).unwrap());
        self
    }

    fn is(&mut self, id: &'static str, life: Life) -> &mut Rig {
        self.lives.insert(id, life);
        self
    }

    fn told(&mut self, about: &str, at: u64) -> &mut Rig {
        let t = Told {
            which: "x".into(),
            at,
            times: 1,
        };
        self.told.insert(about.into(), t);
        self
    }

    fn states(&self) -> BTreeMap<u64, Stood> {
        let session = |w: &Who| Session {
            name: w.name.clone(),
            life: self
                .lives
                .get(w.id.as_str())
                .cloned()
                .unwrap_or(Life::Still(Why::Gone, None)),
            says: Some("runs the tests".into()),
        };
        self.l.states(&Look {
            now: NOW,
            night: self.night,
            open: &self.open,
            told: &self.told,
            session: &session,
        })
    }

    fn of(&self, n: u64) -> Stood {
        self.states().remove(&n).unwrap()
    }

    fn why(&self, n: u64) -> Option<(Why, Option<u64>, Option<u64>)> {
        let s = self.of(n);
        assert_eq!(s.state == Some(State::Stuck), s.stuck.is_some());
        s.stuck.map(|s| (s.why, s.at, s.told_at))
    }
}

fn on(id: &str) -> Value {
    json!({"who": [{"id": id, "name": id}], "begun_at": NOW - 40 * HOUR})
}

fn open(key: &str, request: Option<u64>, session: Option<&str>) -> Open {
    Open {
        key: key.into(),
        kind: Kind::Question,
        request,
        session: session.map(str::to_owned),
        stands_itself: false,
        text: "?".into(),
        at: None,
    }
}

/// What a session does decides, not that it exists.
#[test]
fn a_request_is_worked_on_only_while_its_session_gives_a_sign_of_life() {
    let long = NOW - 3 * HOUR;
    for (life, state) in [
        (Life::Works, State::Working),
        (Life::Lately(NOW - 5 * MIN), State::Working),
        (Life::Waits(None, None), State::Waiting),
        (Life::Asks, State::Waiting),
        (Life::Still(Why::Idle, Some(long)), State::Stuck),
        (Life::Still(Why::Ended, Some(long)), State::Stuck),
        (Life::Still(Why::Failed, Some(long)), State::Stuck),
        (Life::Still(Why::Gone, None), State::Stuck),
        (Life::Still(Why::Offline, Some(long)), State::Stuck),
    ] {
        let mut rig = Rig::new();
        rig.add(1, on("s1")).is("s1", life.clone());
        let s = rig.of(1);
        assert_eq!(s.state, Some(state), "{life:?}");
        match &life {
            Life::Still(why, at) => {
                assert_eq!(rig.why(1), Some((*why, *at, None)));
                assert_eq!(s.who.unwrap().active_at, *at);
            }
            Life::Works => assert_eq!(s.who.unwrap().active_at, None, "right now"),
            Life::Lately(at) => assert_eq!(s.who.unwrap().active_at, Some(*at)),
            _ => assert_eq!(s.who, None),
        }
    }
    // One of two at work is enough, and is the one that is named.
    let mut rig = Rig::new();
    let two = json!([{"id": "s1", "name": "s1"}, {"id": "s2", "name": "s2"}]);
    rig.add(1, json!({"who": two, "begun_at": 1}));
    rig.is("s1", Life::Still(Why::Idle, Some(long)))
        .is("s2", Life::Works);
    assert_eq!(rig.of(1).who.unwrap().id, "s2");
}

#[test]
fn what_waits_for_something_is_not_stuck_though_its_session_idles() {
    let mut rig = Rig::new();
    let idle = Life::Still(Why::Idle, Some(NOW - 3 * HOUR));
    let next = |look: u64, more: Value| {
        let mut v = on("s1");
        v["next"] = json!({"what": "then release it", "look": look, "said_at": NOW - 9 * HOUR});
        v["next"]
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        v
    };
    rig.is("s1", idle);
    rig.add(1, next(NOW + HOUR, json!({"for": "the checks of #7"})));
    let s = rig.of(1);
    assert_eq!(s.state, Some(State::Waiting));
    assert_eq!(
        (s.waits_for.as_deref(), s.look),
        (Some("the checks of #7"), Some(NOW + HOUR))
    );
    // One from before doesn't tell the two apart: nothing is made up.
    rig.add(1, next(NOW + HOUR, json!({})));
    assert_eq!(
        (rig.of(1).state, rig.of(1).waits_for),
        (Some(State::Waiting), None)
    );

    // Its time has come: the assistant has an hour for it, from when it was told.
    rig.add(1, next(NOW - 10 * MIN, json!({})));
    assert_eq!(rig.of(1).state, Some(State::Waiting));
    let at = NOW - 5 * HOUR;
    rig.add(1, next(at, json!({})));
    assert_eq!(rig.why(1), Some((Why::Overdue, Some(at), None)));
    rig.night = true;
    assert_eq!(
        rig.of(1).state,
        Some(State::Waiting),
        "it is told in the morning"
    );
    rig.night = false;
    rig.told("due:1", NOW - 10 * MIN);
    assert_eq!(rig.of(1).state, Some(State::Waiting));
    rig.told("due:1", NOW - 2 * HOUR);
    assert_eq!(
        rig.why(1),
        Some((Why::Overdue, Some(at), Some(NOW - 2 * HOUR)))
    );
    // What it waited for is over.
    rig.add(2, json!({"closed_at": NOW - 4 * HOUR}));
    rig.add(1, next(NOW + HOUR, json!({"after": ["R2"]})));
    rig.told.clear();
    assert_eq!(rig.why(1), Some((Why::Overdue, Some(NOW - 4 * HOUR), None)));
    // And whoever works on it meanwhile does.
    rig.is("s1", Life::Works);
    assert_eq!(rig.of(1).state, Some(State::Working));
}

#[test]
fn it_says_when_the_assistant_was_told_of_just_that() {
    let at = NOW - 3 * HOUR;
    let mut rig = Rig::new();
    rig.add(1, on("s1"))
        .is("s1", Life::Still(Why::Idle, Some(at)));
    rig.told("ended:s1", at - HOUR).told("ended:s2", NOW);
    assert_eq!(
        rig.why(1),
        Some((Why::Idle, Some(at), None)),
        "of an earlier rest"
    );
    rig.told("ended:s1", at + 20 * MIN);
    assert_eq!(rig.why(1).unwrap().2, Some(at + 20 * MIN));
    rig.told("due:1", NOW - HOUR);
    assert_eq!(rig.why(1).unwrap().2, Some(NOW - HOUR), "the last time");
}

#[test]
fn what_needs_the_owner_stands_with_its_request_and_once() {
    let mut rig = Rig::new();
    rig.add(1, on("s1")).add(2, on("s1")).add(3, json!({}));
    rig.is("s1", Life::Asks);
    rig.open = vec![
        open("dialog:s1:t", None, Some("s1")),
        open("Q1", Some(3), None),
        open("Q2", None, None),
    ];
    assert_eq!(rig.of(1).state, Some(State::Answer));
    assert_eq!(rig.of(1).asks, ["dialog:s1:t"]);
    let other = rig.of(2);
    assert_eq!((other.state, other.asks.len()), (Some(State::Waiting), 0));
    assert_eq!(
        (rig.of(3).state, rig.of(3).asks),
        (Some(State::Answer), vec!["Q1".to_owned()])
    );
    let counts = rig.l.counts(&rig.states(), &rig.open);
    assert_eq!(
        (counts.answer, counts.waiting),
        (3, 1),
        "things, not requests"
    );
}

#[test]
fn a_finished_request_is_theirs_to_close_or_the_assistants() {
    let passed = |at: u64| json!({"by": "session", "proof": "p", "at": at});
    let done = json!({"passed": {"building": passed(5), "live": passed(NOW - 9 * HOUR)},
        "live": {"text": "release 2.4", "at": 7}, "who": [{"id": "s1", "name": "s1"}]});
    let mut rig = Rig::new();
    rig.add(1, done.clone());
    let s = rig.of(1);
    assert_eq!(s.state, Some(State::Close), "whatever its session does");
    assert_eq!(s.press, Some(rig.l.press(1).unwrap().shown()));
    let live = Live {
        since: Some(NOW - 9 * HOUR),
        proof: Some("release 2.4".into()),
    };
    assert_eq!(s.live, Some(live.clone()));
    rig.l.about.stages.pop();
    let s = rig.of(1);
    assert_eq!(
        (s.state, s.press, s.live),
        (Some(State::Finished), None, Some(live.clone()))
    );
    rig.l.requests.get_mut(&1).unwrap().closed_at = Some(NOW);
    assert_eq!(
        (rig.of(1).state, rig.of(1).live),
        (Some(State::Closed), Some(live))
    );
}

#[test]
fn their_step_in_the_middle_is_theirs_once_they_know_where_to_look() {
    let passed = json!({"by": "session", "proof": "p", "at": NOW - 5 * HOUR});
    let mut rig = Rig::new();
    rig.l.about.stages.swap(2, 3);
    rig.add(
        1,
        json!({"passed": {"building": passed}, "who": [{"id": "s1", "name": "s1"}]}),
    );
    rig.is("s1", Life::Still(Why::Idle, Some(NOW - 4 * HOUR)));
    assert_eq!(rig.why(1).unwrap().0, Why::Ask);
    rig.is("s1", Life::Works);
    assert_eq!(rig.of(1).state, Some(State::Working));
    let live = json!({"text": "the pictures in #7", "at": 7});
    rig.l.requests.get_mut(&1).unwrap().live = serde_json::from_value(live).unwrap();
    assert_eq!(rig.of(1).state, Some(State::Pass));
}

/// A request with parts takes the state of its parts, and only it is counted.
#[test]
fn parts_are_counted_once() {
    let part = |id: &str| {
        let mut v = on(id);
        v["parent"] = json!(1);
        v
    };
    let mut rig = Rig::new();
    rig.add(1, json!({}));
    rig.add(2, json!({"parent": 1, "closed_at": 9}));
    rig.add(3, json!({"parent": 1}));
    let whole = |rig: &Rig| rig.of(1).state.unwrap();
    assert_eq!(whole(&rig), State::Queued);
    rig.add(4, part("s4"))
        .is("s4", Life::Waits(Some("x".into()), None));
    assert_eq!(whole(&rig), State::Waiting);
    rig.add(5, part("s5")).is("s5", Life::Works);
    assert_eq!(whole(&rig), State::Working);
    assert_eq!(rig.of(1).who.unwrap().id, "s5");
    rig.add(6, part("s6"))
        .is("s6", Life::Still(Why::Idle, Some(1)));
    assert_eq!(whole(&rig), State::Stuck);
    assert_eq!(rig.of(1).parts, Some(Parts { done: 1, of: 5 }));
    assert!(rig.of(6).part && !rig.of(1).part);
    rig.open = vec![open("dialog:s6:t", None, Some("s6"))];
    assert_eq!(whole(&rig), State::Answer);
    rig.open.clear();
    let counts = rig.l.counts(&rig.states(), &[]);
    let one = Counts {
        stuck: 1,
        ..Counts::default()
    };
    assert_eq!(counts, one);
}

#[test]
fn what_the_owner_just_said_gives_the_assistant_time() {
    let at = NOW - 3 * HOUR;
    let mut rig = Rig::new();
    rig.add(1, on("s1"))
        .is("s1", Life::Still(Why::Idle, Some(at)));
    let said = |at: u64| json!({"text": "t", "at": at, "source": "pressed", "about": 1});
    let message = |at| serde_json::from_value(said(at)).unwrap();
    rig.l.messages.insert(1, message(NOW - 10 * MIN));
    assert_eq!(rig.of(1).waits_for.as_deref(), Some(READS));
    rig.l.messages.insert(1, message(NOW - 2 * HOUR));
    assert_eq!(rig.of(1).state, Some(State::Stuck), "not for ever");
}

#[test]
fn nobody_is_on_it() {
    let begun = NOW - 6 * HOUR;
    let mut rig = Rig::new();
    rig.add(1, json!({"begun_at": begun})).add(2, json!({}));
    assert_eq!(rig.why(1), Some((Why::Nobody, Some(begun), None)));
    assert_eq!(rig.of(2).state, Some(State::Queued));
    // Without any stages, begun is begun.
    rig.l.about.stages.clear();
    assert_eq!(rig.why(1).unwrap().0, Why::Nobody);
    assert_eq!(rig.of(2).state, Some(State::Queued));
}

#[test]
fn a_view_reads_what_it_knows_of_a_newer_server() {
    let v =
        json!({"at": "stage", "line": "l", "state": "asleep", "stuck": {"why": "bored"}, "new": 1});
    let s = Stood::deserialize(&v).unwrap();
    assert_eq!(s.state, Some(State::Unknown));
    assert_eq!(s.stuck.unwrap().why, Why::Unknown);
    let old = Stood::deserialize(&json!({"at": "still", "line": "l", "since": 1})).unwrap();
    assert_eq!(old, Stood::default());
}
