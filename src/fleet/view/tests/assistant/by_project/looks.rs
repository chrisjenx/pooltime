//! What there is to look at for a decision: each thing by its name, as a link, and `v`.

use super::*;
use crate::fleet::view::assistant::looks::LookOpen;
use crate::fleet::view::assistant::CardFetched;
use crate::fleet::view::links::Links;

const PHONE: &str = "~/shop/phone.png";
const DESK: &str = "~/shop/desk.html";
const MIN: u64 = 60_000;

fn look(label: &str, target: &str) -> Value {
    json!({"label": label, "target": target})
}

fn both() -> Value {
    json!([look("On a phone", PHONE), look("On a desktop", DESK)])
}

/// Asks for a sign-off of what `looks` has; `first`: what the judge says to look at.
fn item(looks: Value, first: Option<&str>) -> Value {
    let mut v = taste(1, "one", "The red kettle");
    v["looks"] = looks;
    if let Some(first) = first {
        v["brief"]["recommend_action"] = json!("none");
        v["brief"]["look_first"] = json!(first);
    }
    v
}

fn missing(mut v: Value) -> Value {
    v["ask"] = json!({"missing": ["link"], "state": "offered"});
    v
}

/// Its page, with its session on another machine.
fn app(v: Value) -> App {
    let mut s = done_session("s-one", vec![], None);
    s.machine = "mini-1".into();
    s.info.project = SHOP.into();
    let mut a = open_app(vec![s], vec![v], vec![]);
    a.links = Some(Links::fixed("http://127.0.0.1:20000/t"));
    for c in ["assistant_looks", "assistant_ask"] {
        a.snap.server_capabilities.push(c.into());
    }
    paged(a)
}

fn row_of(a: &App, w: u16, h: u16, start: &str) -> String {
    let lines = lines_of(a, w, h);
    lines[row_with(&lines, start)].clone()
}

fn hits(a: &App, h: u16) -> crate::fleet::view::ui::Hit {
    let area = ratatui::layout::Rect::new(0, 0, 120, h);
    crate::fleet::view::ui::hit(a, area, Instant::now(), NOW)
}

fn press_v(a: &mut App) -> LookOpen {
    match ch(a, 'v') {
        Action::AssistantLook(o) => *o,
        other => panic!("{other:?}"),
    }
}

#[test]
fn each_thing_is_a_link_and_v_opens_them_all() {
    let mut a = app(item(both(), Some("the two drawings")));
    let row = row_of(&a, 120, 40, "Look first");
    assert!(row.contains("On a phone · On a desktop"), "{row}");
    assert!(row.ends_with("v look at both"), "{row}");
    assert!(row_of(&a, 80, 24, "Look first").ends_with("v look"));
    assert!(footer(&a).contains("v look"), "{}", footer(&a));
    // A click on a name opens that one, through the session's own link target.
    let hit = hits(&a, 40);
    let url = |t: &str| hit.links.iter().find(|l| l.text == t).unwrap().url.clone();
    assert!(url("On a phone").ends_with("/mini-1/s-one/~/shop/phone.png"));
    let o = press_v(&mut a);
    assert_eq!((o.machine.as_str(), o.local), ("mini-1", false));
    let paths: Vec<_> = o.all.iter().map(|l| l.path.as_deref().unwrap()).collect();
    assert_eq!(paths, [PHONE, DESK]);
    assert_eq!(o.all[1].url, url("On a desktop"));
    assert!(row_of(&a, 120, 40, "Look first").ends_with("opening…"));
    // Once is enough while they come.
    assert_eq!(ch(&mut a, 'v'), Action::None);
    a.assistant_looked(1, Default::default(), true);
    let row = row_of(&a, 120, 40, "Look at ");
    assert!(row.contains("opened ") && row.ends_with("v again"), "{row}");
    press_v(&mut a);
}

#[test]
fn what_did_not_open_says_why() {
    let mut a = app(item(both(), Some("the two drawings")));
    press_v(&mut a);
    let gone = || (PHONE.to_owned(), "the file is gone".to_owned());
    a.assistant_looked(1, [gone()].into(), true);
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        assert!(text.contains("On a phone (not opened)"), "{text}");
        assert!(
            text.contains("couldn't open \"On a phone\": the file is gone"),
            "{text}"
        );
        assert!(text.contains("1 of 2 opened · v again"), "{text}");
        assert!(text.contains("1  The red kettle"), "{text}");
    }
    let off = |t: &str| (t.to_owned(), "mini-1 is offline".to_owned());
    a.assistant_looked(1, [off(PHONE), off(DESK)].into(), false);
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("couldn't open 2 of them: mini-1 is offline"),
        "{text}"
    );
    assert!(
        text.contains("Look first") && text.contains("not opened · v again"),
        "{text}"
    );
}

#[test]
fn what_is_known_not_to_open_is_no_link() {
    let mut looks = both();
    looks[0]["wont"] = json!("gone");
    let mut a = app(item(looks.clone(), Some("the drawings")));
    let row = row_of(&a, 120, 40, "Look first");
    assert!(row.contains("On a phone (gone) · On a desktop"), "{row}");
    let o = press_v(&mut a);
    assert_eq!(o.all.len(), 1);
    // None left: it is offered to be asked for, and `v` says why.
    looks[1]["wont"] = json!("folder");
    let mut a = app(missing(item(looks, Some("the drawings"))));
    let text = screen(&a, 120, 40);
    assert!(text.contains("On a desktop (a folder)"), "{text}");
    assert!(
        text.contains("Ask the session for the link first"),
        "{text}"
    );
    assert_eq!(ch(&mut a, 'v'), Action::None);
    assert!(a.status.as_ref().unwrap().text.contains("gone"));
}

#[test]
fn an_offline_machine_is_said_before_v() {
    let mut looks = both();
    looks[1] = look("The board", "https://example.com/b");
    let mut a = app(item(looks, Some("the drawings")));
    let s = a
        .snap
        .sessions
        .iter_mut()
        .find(|s| s.info.session_id == "s-one");
    s.unwrap().offline_since = Some(NOW);
    let row = row_of(&a, 120, 40, "Look first");
    assert!(row.ends_with("mini-1 is offline · v the rest"), "{row}");
    let o = press_v(&mut a);
    assert_eq!(o.all[0].url, "https://example.com/b");
}

#[test]
fn where_it_came_from_is_said_once() {
    let mut looks = both();
    for l in looks.as_array_mut().unwrap() {
        l["at"] = json!(NOW - 40 * MIN);
    }
    let when = crate::fleet::view::assistant::clock(NOW - 40 * MIN);
    let a = app(item(looks.clone(), Some("the drawings")));
    let row = row_of(&a, 120, 40, "Look first");
    assert!(row.contains(&format!("On a desktop  from {when}")), "{row}");
    assert_eq!(row.matches("from").count(), 1, "{row}");
    for l in looks.as_array_mut().unwrap() {
        l["from"] = json!("made");
    }
    let a = app(item(looks, Some("the drawings")));
    let row = row_of(&a, 120, 40, "Look first");
    assert!(row.contains(&format!("made {when}")), "{row}");
}

#[test]
fn nothing_to_open_says_so_and_offers_to_ask() {
    let mut a = app(missing(item(json!([]), Some("the drawings"))));
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        assert!(
            text.contains("Look first the drawings: I found no link"),
            "{text}"
        );
        assert!(
            text.contains("Ask the session for the link first"),
            "{text}"
        );
    }
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a), [Action::AssistantAsk(1)]);
    // A server that says nothing of links is not read as if there were none.
    let mut a = app(item(json!([]), Some("the drawings")));
    a.snap
        .server_capabilities
        .retain(|c| c != "assistant_looks");
    let text = screen(&a, 120, 40);
    assert!(!text.contains("I found no link"), "{text}");
    assert!(
        text.contains("no suggestion until you've seen it"),
        "{text}"
    );
}

#[test]
fn a_server_of_the_sessions_own_opens_only_on_its_machine() {
    let l = json!([look("The prototype", "http://localhost:3000/")]);
    let mut a = app(item(l, Some("the prototype")));
    let row = row_of(&a, 120, 40, "Look first");
    assert!(row.ends_with("only opens on mini-1"), "{row}");
    assert_eq!(ch(&mut a, 'v'), Action::None);
    let here = a.local_machine().unwrap().to_owned();
    let s = a
        .snap
        .sessions
        .iter_mut()
        .find(|s| s.info.session_id == "s-one");
    s.unwrap().machine = here;
    let o = press_v(&mut a);
    assert!(o.local);
    assert_eq!(o.all[0].url, "http://localhost:3000/");
}

#[test]
fn a_closed_row_says_there_is_something_to_see() {
    let mut other = taste(2, "two", "The red kettle");
    other["looks"] = both();
    other["brief"]["recommend_action"] = json!("none");
    other["brief"]["look_first"] = json!("the drawings");
    let a = paged(home(vec![taste(1, "one", "The red kettle"), other]));
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        assert!(text.contains("look first · 2 to see"), "{text}");
    }
}

#[test]
fn the_card_has_all_it_asked_with_its_links() {
    let mut v = item(both(), Some("the drawings"));
    let mut a = app(v.clone());
    let long: String = (0..12).map(|n| format!("Step {n} is done.\n\n")).collect();
    let text =
        format!("[First](/w/first.png)\n\n{long}See #163, issue #164 and o/other#7. Is it good?");
    v["asked"] = json!({"at": NOW - 9 * MIN, "text": text});
    v["asked_at"] = json!(NOW - 9 * MIN);
    press(&mut a, KeyCode::Right);
    a.assistant_card_loaded(CardFetched {
        id: 1,
        item: serde_json::from_value(v).ok(),
        recent: vec![],
    });
    let lines = lines_of(&a, 120, 80);
    let at = row_with(&lines, "It asked");
    let when = crate::fleet::view::assistant::clock(NOW - 9 * MIN);
    assert!(lines[at].ends_with(&when), "{}", lines[at]);
    row_with(&lines, "Step 0 is done.");
    row_with(&lines, "Step 11 is done.");
    let hit = hits(&a, 80);
    let has = |t: &str, end: &str| (hit.links.iter()).any(|l| l.text == t && l.url.ends_with(end));
    assert!(has("First", "/w/first.png"));
    assert!(has("#164", "/acme/shop-app/issues/164"));
    // It may be another project's, or no issue at all.
    assert!(!hit.links.iter().any(|l| l.text == "#163"));
    assert!(has("o/other#7", "/o/other/issues/7"));
}

/// Asks whether something the owner had to do is done; `todo`: the steps, as the judge gave them.
fn job(todo: Value) -> Value {
    let mut v = item(
        json!([look("issue #163", "https://github.com/o/shop/issues/163")]),
        None,
    );
    v["suggested_answers"] = json!(["Done, the form is updated", "Later"]);
    v["brief"] = json!({"topic": "Data form", "needs": "Say where the data form stands.",
        "recommend_action": "none", "job": true, "todo": todo});
    v
}

fn step(text: &str, link: bool) -> Value {
    let mut s = json!({"do": text, "from": "message"});
    if link {
        s["from"] = json!("issue #163");
        s["link"] = json!("https://github.com/o/shop/issues/163");
    }
    s
}

#[test]
fn a_job_shows_its_steps_above_done() {
    let steps = json!([
        step("Set Retention to 30 days", true),
        step("Set Shared with to nobody", true),
        step("Press Save", false),
    ]);
    let a = app(job(steps));
    for (w, h) in [(120, 40), (80, 24)] {
        let lines = lines_of(&a, w, h);
        let at = row_with(&lines, "To do");
        assert!(
            lines[at].contains("- Set Retention to 30 days"),
            "{lines:?}"
        );
        assert!(lines[at + 1].contains("nobody  issue #163"), "{lines:?}");
        assert!(
            lines[at + 2].contains("- Press Save  its message"),
            "{lines:?}"
        );
        assert!(at < row_with(&lines, "1  Done"), "{lines:?}");
    }
    let hit = hits(&a, 40);
    let link = hit.links.iter().filter(|l| l.text == "issue #163");
    assert!(link.count() >= 2);
}

#[test]
fn done_is_not_offered_without_saying_that_the_steps_are_missing() {
    let mut v = job(json!([]));
    v["ask"] = json!({"missing": ["steps"], "state": "offered"});
    v["brief"]["todo_none"] = json!(true);
    let text = screen(&app(v), 80, 24);
    assert!(text.contains("it didn't say what to change"), "{text}");
    assert!(
        text.contains("Ask the session for the steps first"),
        "{text}"
    );
    // From a server or agent that knows no steps.
    let mut v = job(json!([]));
    v["brief"].as_object_mut().unwrap().remove("job");
    let text = screen(&app(v.clone()), 80, 24);
    assert!(text.contains("the steps are not listed here"), "{text}");
    v["suggested_answers"] = json!(["Red", "Green"]);
    assert!(!screen(&app(v), 80, 24).contains("To do"));
}

/// What else its message links to is told apart, and comes after.
#[test]
fn another_link_is_not_what_it_is_told_to_look_at() {
    let mut looks = both();
    let all = looks.as_array_mut().unwrap();
    all[1]["label"] = json!("The page on a desktop with a long name");
    all.push(look("PR #88", "https://github.com/o/shop/pull/88"));
    let a = app(item(looks, Some("the drawings")));
    assert!(screen(&a, 120, 40).contains("name · also PR #88"));
    assert!(screen(&a, 80, 24).contains("           also PR #88"));
}

/// Only its kind fits what the question says: it is not told as what is meant.
#[test]
fn a_weak_match_is_a_maybe_with_where_it_is_from() {
    let mut looks = both();
    for l in looks.as_array_mut().unwrap() {
        (l["at"], l["maybe"]) = (json!(NOW - 40 * MIN), json!(true));
    }
    let when = crate::fleet::view::assistant::clock(NOW - 40 * MIN);
    let a = app(item(looks, Some("the drawings")));
    for (w, h) in [(120, 40), (80, 24)] {
        let row = row_of(&a, w, h, "Maybe");
        assert!(row.contains("On a phone · On a desktop"), "{row}");
        assert!(row.contains(&format!("from {when}")), "{row}");
        assert!(!screen(&a, w, h).contains("Look first"));
    }
}

#[test]
fn what_nobody_looked_at_says_so_and_opens() {
    let mut looks = both();
    looks[0]["unchecked"] = json!(true);
    let mut a = app(item(looks, Some("the drawings")));
    let row = row_of(&a, 120, 40, "Look first");
    assert!(row.contains("On a phone (not checked) · On a"), "{row}");
    assert_eq!(press_v(&mut a).all.len(), 2);
}

/// The session's pull request, or what else it linked to, doesn't stand for the drawings.
#[test]
fn something_else_does_not_hide_that_it_gave_no_link() {
    let pull = look("#7", "https://github.com/o/shop/pull/7");
    let with_pr = |v: Value| {
        let mut a = app(v);
        let mut sessions = a.snap.sessions.iter_mut();
        let s = sessions.find(|s| s.info.session_id == "s-one").unwrap();
        s.info.prs = vec![crate::fleet::proto::PrInfo {
            number: 7,
            url: "https://github.com/o/shop/pull/7".into(),
            state: "open".into(),
            ..Default::default()
        }];
        a
    };
    let a = with_pr(missing(item(json!([]), Some("the drawings"))));
    let text = screen(&a, 120, 40);
    assert!(text.contains("the drawings: I found no link"), "{text}");
    let a = with_pr(missing(item(json!([pull]), Some("the drawings"))));
    for (w, h) in [(120, 40), (80, 24)] {
        let lines = lines_of(&a, w, h);
        let at = row_with(&lines, "Look first");
        assert!(lines[at].contains("I found no link"), "{lines:?}");
        assert!(lines[at + 1].contains("Look at    #7"), "{lines:?}");
    }
    // A pull request may be the change.
    let a = with_pr(item(json!([]), Some("the change")));
    assert!(!screen(&a, 120, 40).contains("I found no link"));
}

const ISSUE: &str = "https://github.com/o/shop/issues/163";

/// That there are none is said only where the agent knows that.
#[test]
fn no_steps_found_is_not_told_as_none_said() {
    let mut v = job(json!([]));
    v["brief"]["todo_more"] = json!([
        {"from": "message", "maybe": true},
        {"from": "issue #163", "link": ISSUE, "maybe": true},
    ]);
    for (w, h) in [(120, 40), (80, 24)] {
        let a = app(v.clone());
        let lines = lines_of(&a, w, h);
        let at = row_with(&lines, "To do");
        let want = "I found no steps · issue #163 may have them";
        assert!(lines[at].contains(want), "{lines:?}");
        let next = &lines[if w == 80 { at + 1 } else { at }];
        assert!(next.contains("→ has what it asked"), "{lines:?}");
        let links = hits(&a, h).links;
        assert!(links
            .iter()
            .any(|l| l.text == "issue #163" && usize::from(l.y) == at));
    }
    // From an agent or server that doesn't tell.
    let v = job(json!([]));
    let text = screen(&app(v), 80, 24);
    assert!(text.contains("I found no steps · → has what"), "{text}");
    assert!(!text.contains("it didn't say"), "{text}");
}

#[test]
fn an_issue_that_could_not_be_read_is_named() {
    let mut v = job(json!([]));
    v["brief"]["todo_unread"] = json!(["issue #163"]);
    let text = screen(&app(v.clone()), 80, 24);
    let want = "I found no steps · couldn't read #163 · →";
    assert!(text.contains(want), "{text}");
    // Beside those it has, too.
    v["brief"]["todo"] = json!([step("Press Save", false)]);
    let lines = lines_of(&app(v), 80, 24);
    let at = row_with(&lines, "- Press Save");
    assert!(lines[at + 1].contains("couldn't read #163"), "{lines:?}");
}

/// A short list never looks like a whole one.
#[test]
fn what_is_not_among_the_steps_is_said() {
    let steps = |n: usize| (0..n).map(|n| step(&format!("Set box {n} on"), true));
    let with = |n: usize, more: Value| {
        let mut v = job(steps(n).collect());
        v["brief"]["todo_more"] = more;
        v
    };
    let left = json!([{"from": "issue #163", "link": ISSUE, "left": 2}]);
    let least = json!([{"from": "issue #163", "link": ISSUE, "left": 2, "maybe": true}]);
    let maybe = json!([
        {"from": "message", "maybe": true},
        {"from": "issue #163", "link": ISSUE, "maybe": true},
    ]);
    for (n, more, want, open) in [
        (2, left.clone(), "2 more not shown: issue #163", true),
        (2, least, "at least 2 more not shown: issue #163", true),
        (
            2,
            json!([{"from": "message", "left": 1}]),
            "1 more not shown: its message · →",
            false,
        ),
        (2, maybe, "maybe more: its message, issue #163 · →", true),
        // Beside those that the card has.
        (9, left, "2 more not shown: issue #163", true),
    ] {
        let a = app(with(n, more));
        for (w, h) in [(120, 40), (80, 24)] {
            let lines = lines_of(&a, w, h);
            let at = row_with(&lines, want);
            assert_eq!(lines[at - 1].contains("+5 more"), n == 9, "{lines:?}");
            let links = hits(&a, h).links;
            let is = links
                .iter()
                .any(|l| l.text == "issue #163" && usize::from(l.y) == at);
            assert!(w == 120 || is == open, "{want}");
        }
    }
    // The card has them all.
    let v = with(9, json!([{"from": "issue #163", "link": ISSUE, "left": 2}]));
    let mut a = app(v.clone());
    press(&mut a, KeyCode::Right);
    a.assistant_card_loaded(CardFetched {
        id: 1,
        item: serde_json::from_value(v).ok(),
        recent: vec![],
    });
    let text = screen(&a, 80, 60);
    assert!(
        (0..9).all(|n| text.contains(&format!("- Set box {n} on"))),
        "{text}"
    );
    assert!(text.contains("2 more not shown: issue #163"), "{text}");
    assert!(!text.contains("+5 more"), "{text}");
    // Whole: nothing is said.
    let text = screen(&app(with(3, json!([]))), 80, 24);
    assert!(!text.contains("more"), "{text}");
}

/// On this machine a file is given to the system, which would run a script.
#[test]
fn a_local_script_is_never_opened() {
    let all = [
        "/w/a.png",
        "/w/run.command",
        "/w/x.sh",
        "/w/tool",
        "/w/y.py",
    ];
    let l: Vec<Value> = all.iter().map(|p| look(p, p)).collect();
    let mut a = app(item(json!(l), Some("the drawings")));
    let here = a.local_machine().unwrap().to_owned();
    let mut sessions = a.snap.sessions.iter_mut();
    let s = sessions.find(|s| s.info.session_id == "s-one").unwrap();
    s.machine = here;
    let o = press_v(&mut a);
    assert!(o.local);
    let paths: Vec<_> = o.all.iter().map(|l| l.target.as_str()).collect();
    assert_eq!(paths, ["/w/a.png"]);
}
