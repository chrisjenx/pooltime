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
    assert_eq!(p.live(), (Some(9), Some("#7 in v2.4")));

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
    assert_eq!(p.live().1, Some("the pictures in #7"));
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
    assert_eq!(p.live().0, Some(12));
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
    assert_eq!(l.press(1).unwrap().live().1, Some("now on the phone too"));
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

fn says_missing(l: &mut Whole, n: u64, at: u64) -> u64 {
    let said = json!({"text": "no day on the phone", "at": at, "source": "pressed", "about": n});
    let (m, _) = l.hear(serde_json::from_value(said).unwrap());
    l.say_missing(n, m, at);
    m
}

fn set(l: &mut Whole, n: u64, more: Value, now: u64) -> Done<u64> {
    l.set(
        &format!("R{n}"),
        serde_json::from_value(more).unwrap(),
        None,
        now,
    )
}

/// A whole that only its parts were worked on, both finished.
fn with_parts() -> Whole {
    let mut l = list(true);
    request(&mut l, 1, json!({"begun_at": null}));
    for n in [2, 3] {
        let mut part = finished();
        part["parent"] = json!(1);
        request(&mut l, n, part);
    }
    l
}

#[test]
fn another_kind_or_place_gets_no_request_past_what_is_missing() {
    let mut l = list(true);
    l.about.stages[3].kinds = vec!["screen".into()];
    l.about.stages[1].kinds = vec!["screen".into(), "code".into()];
    request(&mut l, 1, finished());
    says_missing(&mut l, 1, 20);
    let no = set(&mut l, 1, json!({"kind": "code"}), 21).unwrap_err();
    assert!(no.contains("the owner's"), "{no}");
    assert!(l.close("R1", "done", Some("nothing"), 22).is_err());

    let mut l = with_parts();
    says_missing(&mut l, 1, 20);
    assert!(
        set(&mut l, 2, json!({"part_of": ""}), 21).is_err(),
        "out of the whole"
    );
    l.about.stages[3].kinds = vec!["screen".into()];
    l.about.stages[1].kinds = vec!["screen".into(), "code".into()];
    assert!(set(&mut l, 2, json!({"kind": "code"}), 21).is_err());
}

#[test]
fn what_is_missing_of_the_whole_is_over_once_any_of_it_is_new() {
    for (n, more) in [
        (1, json!({"live": "in 2.5"})),
        (2, json!({"live": "in 2.5"})),
    ] {
        let mut l = with_parts();
        says_missing(&mut l, 1, 20);
        assert_eq!(l.press(1), None);
        set(&mut l, n, more, 30).unwrap();
        assert!(l.press(1).is_some_and(|p| p.closes), "R{n}");
    }
}

#[test]
fn a_press_is_to_each_thing_that_it_passes() {
    let mut l = with_parts();
    let shown = l.press(1).unwrap().shown();
    for n in [1, 2, 3] {
        let was = l.clone();
        set(&mut l, n, json!({"live": "somewhere else"}), 20).unwrap();
        assert!(!l.say_fine(1, &shown, 21), "R{n} says something else");
        l = was.clone();
        set(&mut l, n, json!({"title": "Delete all"}), 20).unwrap();
        assert!(!l.say_fine(1, &shown, 21), "R{n} is called something else");
        l = was;
    }

    // In the middle one after the other, each with its own proof.
    let mut l = list(false);
    request(&mut l, 1, json!({"begun_at": null}));
    for n in [2, 3] {
        request(
            &mut l,
            n,
            json!({"parent": 1, "passed": {"building": built(5)}}),
        );
        set(&mut l, n, json!({"live": format!("pictures of {n}")}), 7).unwrap();
    }
    for n in [2, 3] {
        // The one that waits its turn is to be asked about no less.
        assert_eq!(l.step_to_ask(3, 30), Some("you look"));
        let due = l.due(3, 10, |_| true).map(|d| d.why);
        assert_eq!(due, Some(crate::fleet::list::steps::Why::Step));
        let p = l.press(1).unwrap();
        assert_eq!(p.live().1, Some(&*format!("pictures of {n}")));
        assert_eq!((p.items[0].request, p.items.len()), (n, 1));
        let shown = p.shown();
        assert!(l.say_fine(1, &shown, 20 + n));
        assert!(l.say_fine(1, &shown, 20 + n), "sent again");
    }
    assert_eq!(l.press(1), None);
    // Each is taken back by itself, and told by itself.
    l.unsay_fine(2).unwrap();
    assert_eq!(l.press(1).unwrap().items[0].request, 2);
    assert!(l.requests[&3].passed.contains_key("you look"));
    assert!(press(&mut l, 1, 30));
    let told = crate::fleet::list::news::of_the_owner(&l, |_| false, 30 + GRACE);
    let about: Vec<_> = told.into_iter().map(|i| i.about).collect();
    assert_eq!(about, ["fine:2:30", "fine:3:23"]);
}

#[test]
fn a_press_waits_until_their_answer_was_read() {
    let mut l = list(true);
    request(&mut l, 1, finished());
    let ask = json!({"text": "Also on phones?", "kind": "look", "request": "R1", "areas": {},
        "options": [{"label": "Yes"}]});
    l.ask(serde_json::from_value(ask).unwrap(), 10).unwrap();
    let pressed = super::super::Source::Pressed;
    l.answer(1, Some(1), None, pressed, 11).unwrap();
    assert_eq!(l.press(1), None);
    l.tell(12);
    assert!(l.press(1).is_some());
}

#[test]
fn a_press_that_was_undone_is_not_taken_for_the_same() {
    let mut l = list(false);
    request(&mut l, 1, json!({"passed": {"building": built(5)}}));
    set(&mut l, 1, json!({"live": "pictures"}), 7).unwrap();
    let shown = l.press(1).unwrap().shown();
    assert!(l.say_fine(1, &shown, 20));
    l.requests.get_mut(&1).unwrap().passed.remove("you look");
    set(&mut l, 1, json!({"live": "pictures"}), 30).unwrap();
    assert!(!l.say_fine(1, &shown, 31), "the same words, said anew");
    assert!(press(&mut l, 1, 32));
    assert!(l.requests[&1].passed.contains_key("you look"));
}

#[test]
fn what_is_missing_counts_though_a_question_came_up_meanwhile() {
    let mut l = list(true);
    request(&mut l, 1, finished());
    let ask = json!({"text": "Also on phones?", "kind": "look", "request": "R1", "areas": {}});
    l.ask(serde_json::from_value(ask).unwrap(), 10).unwrap();
    says_missing(&mut l, 1, 20);
    assert!(l.still_no(1, "you look"));
}

#[test]
fn the_assistant_sees_no_press_that_can_still_be_taken_back() {
    let mut l = with_parts();
    let was = l.clone();
    press(&mut l, 1, 20);
    assert_eq!(l.as_told(), was);
    l.tell(20 + GRACE);
    assert_eq!(l.as_told(), l);
}

#[test]
fn what_waits_for_a_request_waits_until_its_press_is_sure() {
    let mut l = list(true);
    request(&mut l, 1, finished());
    request(
        &mut l,
        2,
        json!({"next": {"what": "go on", "look": 999_999_999, "after": ["R1"]}}),
    );
    press(&mut l, 1, 20);
    assert_eq!(l.due(2, 30, |_| false), None);
    l.tell(20 + GRACE);
    assert!(l.due(2, 20 + GRACE, |_| false).is_some());
}

#[test]
fn a_later_word_on_what_is_missing_keeps_the_earlier_one() {
    let mut l = list(true);
    let more = json!({"name": "you sign", "group": "yours"});
    l.about.stages.push(serde_json::from_value(more).unwrap());
    request(&mut l, 1, finished());
    says_missing(&mut l, 1, 20);
    let yes = json!({"by": "owner", "proof": "x", "at": 21});
    let yes = serde_json::from_value(yes).unwrap();
    l.requests
        .get_mut(&1)
        .unwrap()
        .passed
        .insert("you look".into(), yes);
    says_missing(&mut l, 1, 30);
    assert_eq!(
        l.requests[&1].missing.as_ref().unwrap().stages,
        ["you look", "you sign"]
    );
}

#[test]
fn two_presses_before_the_assistant_knows_are_taken_back_together() {
    let mut l = list(false);
    let more = json!({"name": "you sign", "group": "yours"});
    let at = l
        .about
        .stages
        .iter()
        .position(|s| s.name == "you look")
        .unwrap();
    (l.about.stages).insert(at + 1, serde_json::from_value(more).unwrap());
    request(&mut l, 1, json!({"passed": {"building": built(5)}}));
    set(&mut l, 1, json!({"live": "pictures"}), 7).unwrap();
    let before = l.requests[&1].passed.clone();
    assert!(press(&mut l, 1, 20) && press(&mut l, 1, 30));
    assert_eq!(
        l.requests[&1].fine.as_ref().unwrap().passed,
        ["you look", "you sign"]
    );
    assert_eq!(l.as_told().requests[&1].passed, before);
    let mut back = l.clone();
    back.unsay_fine(1).unwrap();
    assert_eq!(back.requests[&1].passed, before);

    // One that it knows of stays.
    let mut l = back;
    press(&mut l, 1, 20);
    l.tell(20 + GRACE);
    press(&mut l, 1, 20 + GRACE);
    l.unsay_fine(1).unwrap();
    assert!(l.requests[&1].passed.contains_key("you look"));
    assert!(!l.requests[&1].passed.contains_key("you sign"));
}

#[test]
fn what_was_closed_since_is_not_taken_back() {
    let mut l = list(true);
    request(&mut l, 1, json!({}));
    request(&mut l, 2, finished());
    request(&mut l, 3, json!({}));
    for n in [2, 3] {
        l.requests.get_mut(&n).unwrap().parent = Some(1);
    }
    set(&mut l, 2, json!({"live": "pictures"}), 7).unwrap();
    assert!(press(&mut l, 1, 20));
    assert!(l.requests[&2].fine.is_some() && l.requests[&2].closed_at.is_none());
    l.close("R2", "done", Some("nothing"), 25).unwrap();
    let was = l.clone();
    assert!(l.unsay_fine(2).is_err());
    assert_eq!(l, was);
}

/// A request at their look, with more after it, and the question whether that is fine.
fn at_their_look() -> (Whole, Ask) {
    let mut l = list(false);
    request(&mut l, 1, json!({"passed": {"building": built(5)}}));
    set(&mut l, 1, json!({"live": "the pictures in #7"}), 7).unwrap();
    let ask = json!({"text": "Good like this?", "kind": "look", "request": "R1", "stage": "you look",
        "yes": 1, "areas": {}, "options": [{"label": "Yes"}, {"label": "No"}]});
    (l, serde_json::from_value(ask).unwrap())
}

const PRESSED: super::super::Source = super::super::Source::Pressed;

#[test]
fn a_question_about_their_step_takes_the_place_of_the_press() {
    let (mut l, ask) = at_their_look();
    let why = |l: &Whole| l.due(1, 10, |_| true).map(|d| d.why);
    assert_eq!(why(&l), Some(crate::fleet::list::steps::Why::Step));
    let shown = l.press(1).unwrap().shown();
    l.ask(ask.clone(), 10).unwrap();
    assert_eq!(
        (l.press(1), why(&l), l.step_to_ask(1, 30)),
        (None, None, None)
    );
    assert!(!l.say_fine(1, &shown, 11), "a press that was on its way");
    // Nor is there a second question about it, in other words.
    let mut again = ask.clone();
    again.text = "Is it fine?".into();
    assert!(l.ask(again.clone(), 11).unwrap_err().contains("Q1 asks"));

    // Their yes there settles both, before and after the assistant read it.
    let mut yes = l.clone();
    yes.answer(1, Some(1), None, PRESSED, 12).unwrap();
    assert_eq!(yes.press(1), None);
    yes.tell(13);
    assert_eq!((yes.press(1), yes.step_to_ask(1, 30)), (None, None));
    assert_eq!(yes.stage(1).unwrap().name, "live");

    // So does a no, until something came of it.
    let mut no = l.clone();
    no.answer(1, Some(2), None, PRESSED, 12).unwrap();
    assert_eq!(no.press(1), None);
    no.tell(13);
    assert_eq!((no.press(1), no.step_to_ask(1, 30)), (None, None));
    set(&mut no, 1, json!({"live": "new pictures"}), 14).unwrap();
    assert_eq!(no.step_to_ask(1, 30), Some("you look"));

    // Taken back unanswered, the press is there again.
    l.settle("Q1", "asked too early", 12).unwrap();
    assert!(l.press(1).is_some());
}

#[test]
fn what_they_just_pressed_is_not_asked() {
    let (mut l, ask) = at_their_look();
    assert!(press(&mut l, 1, 20));
    // With the stage or without, and whatever part of it is named.
    let mut other = ask.clone();
    (other.stage, other.yes) = (None, None);
    request(&mut l, 2, json!({"parent": 1}));
    let mut part = other.clone();
    part.request = Some("R2".into());
    let was = l.clone();
    for (ask, now) in [(&ask, 21), (&other, 21), (&part, 21), (&ask, 20 + GRACE)] {
        let why = l.ask(ask.clone(), now).unwrap_err();
        assert!(why.contains("without `request`, in a minute"), "{why}");
    }
    assert_eq!(l, was);

    // Taken back, it is theirs to answer again, in one place.
    let mut back = l.clone();
    back.unsay_fine(1).unwrap();
    back.requests.remove(&2);
    back.ask(ask.clone(), 30).unwrap();
    assert_eq!(back.press(1), None);

    // Once it was told, the assistant knows that the step is over.
    l.tell(20 + GRACE);
    assert_eq!(l.step_to_ask(1, 30), None);
    l.ask(other, 21 + GRACE).unwrap();

    // One that their press closed is not asked about either.
    let mut l = list(true);
    request(&mut l, 1, finished());
    assert_eq!((l.step_to_ask(1, 30), l.due(1, 10, |_| true)), (None, None));
    assert!(press(&mut l, 1, 20));
    let mut may_i = ask;
    (may_i.stage, may_i.yes) = (None, None);
    assert!(l.ask(may_i, 21).unwrap_err().contains("in a minute"));
}

/// Their no on the page is an answer to the step as much as their yes.
#[test]
fn what_is_missing_answers_the_question_too() {
    for (middle, stage) in [(true, "you look"), (false, "you look")] {
        let (mut l, ask) = at_their_look();
        if !middle {
            l.about.stages.swap(2, 3);
            request(&mut l, 1, finished());
        }
        // First the word: nothing is asked before it was sorted.
        let mut first = l.clone();
        let m = says_missing(&mut first, 1, 20);
        let mut other = ask.clone();
        (other.stage, other.yes) = (None, None);
        for ask in [&ask, &other] {
            let why = first.ask(ask.clone(), 21).unwrap_err();
            assert!(why.contains(&format!("(M{m}): sort that first")), "{why}");
        }
        first.messages.get_mut(&m).unwrap().sorted_at = Some(22);
        first.ask(ask.clone(), 23).unwrap();

        // First the question: it is settled with that, and one about something else stays.
        let mut colour = other.clone();
        colour.text = "Which colour?".into();
        l.ask(ask, 10).unwrap();
        l.ask(colour, 10).unwrap();
        says_missing(&mut l, 1, 20);
        assert!(!l.questions[&1].open() && l.questions[&1].settled.is_some());
        assert!(l.questions[&2].open());
        assert!(l.still_no(1, stage));
    }
}

#[test]
fn a_question_about_one_part_leaves_the_other_to_be_asked() {
    let (mut l, ask) = at_their_look();
    request(&mut l, 1, json!({"begun_at": null}));
    for n in [2, 3] {
        request(
            &mut l,
            n,
            json!({"parent": 1, "passed": {"building": built(5)}}),
        );
        set(&mut l, n, json!({"live": "pictures"}), 7).unwrap();
    }
    let of = |r: &str, text: &str| {
        let mut a = ask.clone();
        (a.request, a.text) = (Some(r.into()), text.into());
        a
    };
    let why = |l: &Whole, n| l.due(n, 10, |_| true).map(|d| d.why);
    l.ask(of("R2", "The first?"), 10).unwrap();
    assert_eq!(
        (l.press(1), l.step_to_ask(2, 10), why(&l, 2)),
        (None, None, None)
    );
    assert_eq!(l.step_to_ask(3, 10), Some("you look"));
    assert_eq!(why(&l, 3), Some(crate::fleet::list::steps::Why::Step));
    l.ask(of("R3", "The second?"), 11).unwrap();
    // Nor the whole while a part of it is asked about, or the other way round.
    let twice = l.ask(of("R1", "All of it?"), 12).unwrap_err();
    assert!(twice.contains("Q1 asks them"), "{twice}");
    for q in ["Q1", "Q2"] {
        l.settle(q, "as one", 13).unwrap();
    }
    // A yes to the whole would leave them to be asked about each part again.
    let whole = l.ask(of("R1", "All of it?"), 14).unwrap_err();
    assert!(whole.contains("ask about R2, R3"), "{whole}");
    // One that an older version took stands for its parts.
    let mut old = l.questions[&1].clone();
    (old.request, old.settled_at) = (Some(1), None);
    l.questions.insert(9, old);
    assert!(l.ask(of("R2", "The first?"), 15).is_err());
    assert_eq!((l.step_to_ask(2, 15), why(&l, 2)), (None, None));
}

#[test]
fn what_is_announced_about_their_step_is_not_asked_as_well() {
    let (mut l, ask) = at_their_look();
    let d = json!({"what": "Take it", "why": "x", "areas": {}, "request": 1, "stage": "you look",
        "at": 8, "not_before": 100});
    l.decisions.insert(1, serde_json::from_value(d).unwrap());
    assert_eq!(l.step_to_ask(1, 10), None);
    assert!(l
        .ask(ask.clone(), 10)
        .unwrap_err()
        .contains("D1 is announced"));
    l.call_off("D1", "no", 11).unwrap();
    assert_eq!(l.step_to_ask(1, 12), Some("you look"));
    l.ask(ask, 12).unwrap();
}

/// They had one part before them as they wrote, whatever they were asked meanwhile.
#[test]
fn what_is_missing_of_one_part_says_nothing_of_another() {
    let (mut l, ask) = at_their_look();
    request(&mut l, 1, json!({"begun_at": null}));
    for n in [2, 3] {
        request(
            &mut l,
            n,
            json!({"parent": 1, "passed": {"building": built(5)}}),
        );
        set(&mut l, n, json!({"live": "pictures"}), 7).unwrap();
    }
    assert_eq!(l.press(1).unwrap().items[0].request, 2);
    for (r, text) in [("R2", "The first?"), ("R3", "The second?")] {
        let mut a = ask.clone();
        (a.request, a.text) = (Some(r.into()), text.into());
        l.ask(a, 10).unwrap();
    }
    says_missing(&mut l, 1, 20);
    assert!(l.still_no(2, "you look") && !l.still_no_around(3, "you look"));
    assert!(!l.questions[&1].open() && l.questions[&2].open());
}

#[test]
fn what_is_announced_about_their_step_goes_with_their_answer() {
    let (mut l, _) = at_their_look();
    let shown = l.press(1).unwrap().shown();
    let d = json!({"what": "Take it", "why": "x", "areas": {}, "request": 1, "stage": "you look",
        "at": 8, "not_before": 100});
    l.decisions.insert(1, serde_json::from_value(d).unwrap());
    assert!(
        !l.say_fine(1, &shown, 10),
        "the page shows something else now"
    );
    says_missing(&mut l, 1, 20);
    assert!(!l.decisions[&1].waits(21));
}

/// After a no the page asks again by itself, once something came of it.
#[test]
fn a_finished_one_is_never_to_be_asked_about() {
    let mut l = with_parts();
    assert!(l.closes_with(3, "you look"));
    l.requests.get_mut(&2).unwrap().turned_down = vec!["you look".into()];
    let m = says_missing(&mut l, 1, 20);
    l.messages.get_mut(&m).unwrap().sorted_at = Some(21);
    for n in [2, 3] {
        assert!(l.closes_with(n, "you look") && l.step_in_the_middle(n).is_none());
    }
    // Nor does the no hide that nobody works on it.
    assert!(l.due(2, 30, |_| false).is_some());

    let mut l = with_parts();
    let (_, mut ask) = at_their_look();
    ask.request = Some("R1".into());
    let whole = l.ask(ask, 20).unwrap_err();
    assert!(whole.contains("their page asks them"), "{whole}");
}

/// What the whole did itself is not held up by a part that has nothing to look at yet.
#[test]
fn a_whole_with_work_of_its_own_is_asked_about_beside_a_part_on_its_way() {
    let (mut l, ask) = at_their_look();
    request(&mut l, 3, json!({"parent": 1}));
    assert_eq!(l.step_to_ask(1, 10), Some("you look"));
    l.clone().ask(ask.clone(), 10).unwrap();
    // At the step too, the part is asked about first, and then the whole.
    let r = l.requests.get_mut(&3).unwrap();
    r.passed
        .insert("building".into(), serde_json::from_value(built(8)).unwrap());
    assert!(l.ask(ask.clone(), 10).unwrap_err().contains("ask about R3"));
    l.requests.get_mut(&3).unwrap().closed_at = Some(11);
    l.clone().ask(ask.clone(), 12).unwrap();
    // One that only has parts is them.
    request(&mut l, 1, json!({"begun_at": null}));
    request(&mut l, 3, json!({"parent": 1}));
    assert!(l.ask(ask, 13).unwrap_err().contains("ask about R3"));
}
