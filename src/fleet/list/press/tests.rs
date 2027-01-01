use serde_json::json;

use super::super::work::Ask;
use super::super::Request;
use super::*;

/// With the owner's step at the end, or with more after it.
fn list(last: bool) -> Whole {
    let mut stages = vec![
        json!({"name": "asked", "group": "waiting"}),
        json!({"name": "building", "group": "moving"}),
        json!({"name": "live", "group": "done", "check": "in-release"}),
    ];
    let yours = json!({"name": "you look", "group": "yours", "area": "merge"});
    stages.insert(if last { 3 } else { 2 }, yours);
    let mut l = Whole::default();
    l.about.stages = serde_json::from_value(json!(stages)).unwrap();
    l.about.running = crate::fleet::list::Running::On;
    l
}

fn request(l: &mut Whole, n: u64, more: Value) {
    let mut r = json!({"title": format!("T{n}"), "words": "w", "asked_at": 1, "begun_at": 1});
    let o = r.as_object_mut().unwrap();
    o.extend(more.as_object().unwrap().clone());
    l.requests
        .insert(n, serde_json::from_value::<Request>(r).unwrap());
    l.last.request = l.last.request.max(n);
}

fn built(at: u64) -> Value {
    json!({"by": "session", "proof": "s1 says so", "at": at})
}

fn live(at: u64) -> Value {
    json!({"by": "check", "proof": "#7 in v2.4", "at": at})
}

fn finished() -> Value {
    json!({"passed": {"building": built(5), "live": live(9)}})
}

fn press(l: &mut Whole, n: u64, now: u64) -> bool {
    let shown = l.press(n).expect("it can be pressed").shown();
    l.say_fine(n, &shown, now)
}

#[test]
fn fine_closes_what_has_only_their_step_left_and_can_be_taken_back() {
    let mut l = list(true);
    request(&mut l, 1, finished());
    let was = l.clone();
    let p = l.press(1).unwrap();
    assert!(p.closes && p.passes(1, "you look"));
    assert_eq!((p.since, p.proof.as_deref()), (Some(9), Some("#7 in v2.4")));

    assert!(press(&mut l, 1, 20));
    let r = &l.requests[&1];
    assert_eq!((r.closed_at, r.dropped), (Some(20), false));
    assert_eq!(r.passed["you look"].by, By::Owner);
    assert_eq!(l.press(1), None, "once");

    l.unsay_fine(1).unwrap();
    assert_eq!(l, was);
    assert!(l.unsay_fine(1).is_err(), "nothing to take back");

    // Once its assistant was told, it may have cleaned up.
    assert!(press(&mut l, 1, 30));
    l.tell(30 + GRACE - 1);
    assert!(!l.told_fine(1));
    l.tell(30 + GRACE);
    assert!(l.unsay_fine(1).unwrap_err().contains("knows already"));
    assert!(l.requests[&1].closed_at.is_some());
}

#[test]
fn only_what_was_shown_is_fine() {
    let mut l = list(true);
    request(&mut l, 1, finished());
    let shown = l.press(1).unwrap().shown();
    let was = l.clone();
    for (key, other) in [
        ("title", json!("Other")),
        ("closes", json!(false)),
        ("proof", json!(null)),
        ("passes", json!([])),
        ("more", json!(1)),
    ] {
        let mut v = shown.clone();
        v[key] = other;
        assert!(!l.say_fine(1, &v, 20), "{key}");
    }
    assert!(!l.say_fine(1, &json!(null), 20));
    assert!(!l.say_fine(2, &shown, 20), "there is no R2");
    assert_eq!(l, was);
    // Its assistant says something else of it meanwhile.
    l.requests.get_mut(&1).unwrap().title = "Delete all".into();
    assert!(!l.say_fine(1, &shown, 20));
    l.requests.get_mut(&1).unwrap().title = "T1".into();
    assert!(l.say_fine(1, &shown, 20));
    let after = l.clone();
    assert!(l.say_fine(1, &shown, 25), "the same press, sent again");
    assert_eq!(l, after);
}

#[test]
fn nothing_can_be_pressed_before_all_else_has_passed() {
    let mut l = list(true);
    request(&mut l, 1, json!({"passed": {"building": built(5)}}));
    request(
        &mut l,
        2,
        json!({"passed": {"live": live(5)}, "closed_at": 6}),
    );
    request(&mut l, 3, finished());
    for n in [1, 2, 9] {
        assert_eq!(l.press(n), None, "R{n}");
    }
    // A question about it stands in its place.
    let ask: Ask = serde_json::from_value(json!({
        "text": "Also on phones?", "kind": "look", "request": "R3", "areas": {}
    }))
    .unwrap();
    l.ask(ask, 10).unwrap();
    assert_eq!(l.press(3), None);
}

#[test]
fn a_step_of_theirs_in_the_middle_passes_alone_and_only_where_they_know_where_to_look() {
    let mut l = list(false);
    request(&mut l, 1, json!({"passed": {"building": built(5)}}));
    assert_eq!(l.press(1), None, "nobody said where to look");
    let due = |l: &Whole| l.due(1, 10, |_| false).map(|d| d.why);
    assert_eq!(due(&l), Some(crate::fleet::list::steps::Why::Yours));
    let set = serde_json::from_value(json!({"live": "the pictures in #7"})).unwrap();
    l.set("R1", set, None, 7).unwrap();
    assert_ne!(due(&l), Some(crate::fleet::list::steps::Why::Yours));
    let p = l.press(1).unwrap();
    assert!(!p.closes);
    assert_eq!(p.proof.as_deref(), Some("the pictures in #7"));
    assert!(press(&mut l, 1, 20));
    assert_eq!(l.requests[&1].closed_at, None);
    assert_eq!(l.stage(1).unwrap().name, "live");
    l.unsay_fine(1).unwrap();
    assert_eq!(l.stage(1).unwrap().name, "you look");
}

#[test]
fn parts_go_with_the_whole() {
    let mut l = list(true);
    // No session was on the whole itself.
    request(&mut l, 1, json!({"begun_at": null}));
    let part = |more: Value| {
        let mut v = more;
        v["parent"] = json!(1);
        v
    };
    request(&mut l, 2, part(finished()));
    request(&mut l, 3, part(json!({"passed": {"building": built(5)}})));
    assert_eq!(l.press(1), None, "a part is still being done");
    assert_eq!(l.press(2), None, "a part has no press of its own");
    l.requests
        .get_mut(&3)
        .unwrap()
        .passed
        .insert("live".into(), serde_json::from_value(live(12)).unwrap());
    let was = l.clone();
    let p = l.press(1).unwrap();
    assert!(p.closes && p.passes(2, "you look") && p.passes(3, "you look"));
    assert_eq!(p.since, Some(12));
    assert!(press(&mut l, 1, 20));
    assert!(l.requests.values().all(|r| r.closed_at == Some(20)));
    assert!(l.unsay_fine(2).is_err(), "not a part alone");
    l.unsay_fine(1).unwrap();
    assert_eq!(l, was);
}

#[test]
fn what_is_missing_is_a_no_until_something_new_is_there() {
    let mut l = list(true);
    request(&mut l, 1, finished());
    let said = json!({"text": "no day on the phone", "at": 20, "source": "pressed", "about": 1});
    let (m, _) = l.hear(serde_json::from_value(said).unwrap());
    l.say_missing(1, m, 20);
    assert_eq!(l.press(1), None);
    assert!(l.still_no(1, "you look"));
    // Neither by what they wrote nor by its own decision does the assistant get past that.
    let decide = json!({"what": "Look", "why": "w", "areas": {"merge": "all"}, "request": "R1",
        "stage": "you look", "undo": "u"});
    l.about.moves = serde_json::from_value(json!([
        {"area": "merge", "from": "ask", "to": "all", "at": 1, "by": "owner"}
    ]))
    .unwrap();
    let no = l.decide(serde_json::from_value(decide).unwrap(), 21);
    assert!(no.unwrap_err().contains("missing"));
    assert!(l.pass("R1", "you look", "they said so", 21).is_err());

    let set = serde_json::from_value(json!({"live": "now on the phone too"})).unwrap();
    l.set("R1", set, None, 30).unwrap();
    assert_eq!(
        l.press(1).unwrap().proof.as_deref(),
        Some("now on the phone too")
    );
    assert!(press(&mut l, 1, 40));
    // Words about what is over change nothing.
    let was = l.clone();
    l.say_missing(1, m, 50);
    assert_eq!(l, was);
}

/// Nothing of it is the assistant's: what a session says, and a yes of its own, leaves the owner's step.
#[test]
fn no_tool_of_the_assistants_passes_their_step() {
    let mut l = list(true);
    request(&mut l, 1, finished());
    assert!(l.pass("R1", "you look", "fine, pressed", 10).is_err());
    let close = l.close("R1", "done", Some("nothing"), 10);
    assert!(close.unwrap_err().contains("you look"));
    assert_eq!(l.requests[&1].fine, None);
    let more = serde_json::from_value::<super::super::work::Set>(json!({"fine": {"at": 1}}));
    assert!(more.is_err());
}

#[test]
fn a_list_from_before_reads_and_is_written_back_the_same() {
    let old = json!({"title": "t", "words": "w", "asked_at": 1,
        "next": {"what": "wait for #7, then release", "look": 9}});
    let r: Request = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(
        r.next.as_ref().unwrap().waits_for,
        None,
        "nothing is guessed"
    );
    assert_eq!(serde_json::to_value(r).unwrap(), old);
    // And a closed one reads in the version before: what it doesn't know it keeps.
    let mut l = list(true);
    request(&mut l, 1, finished());
    press(&mut l, 1, 20);
    let v = serde_json::to_value(&l.requests[&1]).unwrap();
    assert_eq!(v["fine"]["passed"], json!(["you look"]));
    assert_eq!(v["passed"]["you look"]["by"], "owner");
}
