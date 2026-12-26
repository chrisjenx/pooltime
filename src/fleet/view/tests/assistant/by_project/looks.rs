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
        let at = row_with(&lines, "Steps ");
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
    let text = screen(&app(v.clone()), 80, 24);
    assert!(text.contains("I found no steps"), "{text}");
    let ask = "Ask the session for the steps first";
    assert!(text.contains(&format!("I'd do     {ask}")), "{text}");
    // Where they may stand somewhere that is one way, not the suggestion.
    v["brief"]["also"] = json!([{"label": "#163", "link": ISSUE}]);
    let text = screen(&app(v), 80, 24);
    assert!(text.contains(&format!("Or         {ask}")), "{text}");
    assert!(!text.contains("I'd"), "{text}");
    // From a server or agent that knows no steps.
    let mut v = job(json!([]));
    v["brief"].as_object_mut().unwrap().remove("job");
    let text = screen(&app(v.clone()), 80, 24);
    assert!(text.contains("the steps are not listed here"), "{text}");
    v["suggested_answers"] = json!(["Red", "Green"]);
    assert!(!screen(&app(v), 80, 24).contains("Steps "));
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

/// What the question links to may be it, whatever it is called: no "I found no link" above it.
#[test]
fn what_nothing_matches_is_offered_as_a_maybe() {
    let mut log = look("the log", "https://example.com/log");
    log["maybe"] = json!(true);
    let mut id = look("ABC-1710", "ABC-1710");
    id["wont"] = json!("no address");
    let looks = json!([log, id]);
    let mut a = app(missing(item(looks, Some("the eight mocks"))));
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        assert!(!text.contains("I found no link"), "{text}");
        assert!(!text.contains("Look first"), "{text}");
        let row = row_of(&a, w, h, "Maybe");
        assert!(row.contains("the log · ABC-1710 (no address)"), "{row}");
        assert!(
            text.contains("Or         Ask the session for the link"),
            "{text}"
        );
        assert!(!text.contains("I'd"), "{text}");
    }
    assert_eq!(press_v(&mut a).all.len(), 1);
    // With only a name there is nothing to open: it is owed.
    let mut id = look("ABC-1710", "ABC-1710");
    id["wont"] = json!("no address");
    let a = app(missing(item(json!([id]), Some("the mocks in ABC-1710"))));
    let text = screen(&a, 120, 40);
    assert!(text.contains("Look first ABC-1710 (no address)"), "{text}");
    assert!(
        text.contains("I'd do     Ask the session for the link"),
        "{text}"
    );
}

/// Two addresses of one issue that disagree say their workspaces, one alone doesn't.
#[test]
fn two_workspaces_of_an_issue_are_told_apart() {
    let page = |ws: &str| format!("https://linear.app/{ws}/issue/ABC-1710");
    let mut two = [look("the form", &page("a")), look("ABC-1710", &page("b"))];
    let one = app(item(json!([two[0]]), Some("the form")));
    assert!(!screen(&one, 120, 40).contains("linear.app"));
    for l in &mut two {
        l["maybe"] = json!(true);
    }
    let a = app(item(json!(two), Some("the mocks in ABC-1710")));
    let text = screen(&a, 120, 40);
    let told = "the form (linear.app/a) · ABC-1710 (linear.app/b)";
    assert!(text.contains(&format!("Maybe      {told}")), "{text}");
    let text = screen(&a, 80, 24);
    assert!(
        text.contains("(linear.app/a)") && text.contains("(linear.app/b)"),
        "{text}"
    );
}

const ISSUE: &str = "https://github.com/o/shop/issues/163";

/// That it said none is never claimed: only that none were found, and where they may be.
#[test]
fn no_steps_found_names_where_they_may_be() {
    let mut v = job(json!([]));
    v["brief"]["also"] = json!([
        {"label": "#163", "link": ISSUE},
        {"label": "#170", "why": ["unread"]},
        {"label": "docs/a.md", "why": ["cut"]},
        {"label": "an earlier message", "at": NOW - 40 * MIN},
        {"label": "docs/b.md"},
        {"label": "docs/c.md"},
    ]);
    let when = crate::fleet::view::assistant::clock(NOW - 40 * MIN);
    for (w, h) in [(120, 40), (80, 24)] {
        let a = app(v.clone());
        let lines = lines_of(&a, w, h);
        let at = row_with(&lines, "Steps ");
        let row = "I found no steps · Also see: #163 · couldn't read #170";
        assert!(lines[at].contains(row), "{lines:?}");
        let text = lines.join("\n");
        assert!(text.contains("docs/a.md (cut)"), "{text}");
        assert!(
            text.contains(&format!("an earlier message, {when}")),
            "{text}"
        );
        assert!(text.contains("+2") && !text.contains("docs/b.md"), "{text}");
        assert!(text.contains("→ has what it asked"), "{text}");
        let links = hits(&a, h).links;
        assert!(links
            .iter()
            .any(|l| l.text == "#163" && usize::from(l.y) == at));
    }
    let v = job(json!([]));
    let text = screen(&app(v), 80, 24);
    assert!(text.contains("I found no steps · → has what"), "{text}");
}

/// Code that looks like a link is no link, in a step and on the card.
#[test]
fn code_in_a_step_is_shown_as_written() {
    let mut v = job(json!([
        step("Run a[b](c) and [d](e)", true),
        step("x [f](g)", true)
    ]));
    v["brief"]["passages"] = json!([{"from": "issue #163", "link": ISSUE, "of": 2, "rest": 0,
    "lines": [
        {"n": 1, "text": "- Run `a[b](c)` and `[d](e)`", "step": 0},
        {"n": 2, "text": "x [f](g)", "step": 1, "code": true},
    ]}]);
    let mut a = app(v);
    let text = screen(&a, 120, 40);
    assert!(text.contains("- Run a[b](c) and [d](e)"), "{text}");
    assert!(text.contains("- x [f](g)"), "{text}");
    press(&mut a, KeyCode::Right);
    let text = screen(&a, 120, 40);
    assert!(text.contains("▸ - Run a[b](c) and [d](e)"), "{text}");
    assert!(text.contains("▸ x [f](g)"), "{text}");
}

/// A page without encryption opens from anywhere; a server of the session's own doesn't.
#[test]
fn a_page_without_encryption_opens() {
    let mut v = job(json!([]));
    let (page, own) = ("http://wiki.example/a", "http://localhost:3000/a");
    v["looks"] = json!([{"label": "wiki", "target": page}, {"label": "mine", "target": own}]);
    v["brief"]["also"] = json!([{"label": "wiki", "link": page}, {"label": "mine", "link": own}]);
    let a = app(v);
    let links = hits(&a, 40).links;
    assert!(links.iter().any(|l| l.url == page));
    assert!(!links.iter().any(|l| l.url == own));
}

/// The row has the steps with what leads them in, and says that there is more around them; the card
/// has it all, in order, with only the steps marked.
#[test]
fn a_passage_is_whole_on_the_card_and_told_on_the_row() {
    let line = |n: u32, text: &str| json!({"n": n, "text": text});
    let with = |of: u32, rest: u32| {
        let mut v = job(json!([step("Set Retention to 30 days", true)]));
        let mut lines = [
            line(1, "Where it stands:"),
            line(2, "- All tests pass"),
            line(3, "- Set Retention to 30 days"),
            line(5, "None of the rest applies."),
        ];
        lines[0]["over"] = json!(true);
        lines[2]["step"] = json!(0);
        v["brief"]["passages"] = json!([{"from": "issue #163", "link": ISSUE, "of": of,
            "rest": rest, "lines": lines}]);
        v["brief"]["also"] = json!([{"label": "#170"}]);
        v
    };
    for (w, h) in [(120, 40), (80, 24)] {
        let lines = lines_of(&app(with(5, 0)), w, h);
        let at = row_with(&lines, "Steps ");
        assert!(lines[at].contains("Where it stands:"), "{lines:?}");
        // What is right beside the step is there, or that it isn't.
        assert!(lines[at + 1].contains("All tests pass"), "{lines:?}");
        assert!(!lines[at + 1].contains("- All"), "{lines:?}");
        assert!(lines[at + 2].contains("- Set Retention to 30 days"));
        assert!(
            lines[at + 3].contains("… 1 line left out here"),
            "{lines:?}"
        );
        let row = &lines[at + 4];
        assert!(
            row.contains("→ 4 of 5 lines as written · Also see: #170"),
            "{row}"
        );
    }
    let mut a = app(with(5, 9));
    press(&mut a, KeyCode::Right);
    let lines = lines_of(&a, 120, 40);
    let at = row_with(&lines, "Steps ");
    let want = [
        "issue #163",
        "  Where it stands:",
        "  - All tests pass",
        "▸ - Set Retention to 30 days",
        "… 1 line left out here",
        "  None of the rest applies.",
        "+9 lines around this, not shown",
        "Also see: #170",
    ];
    for (n, w) in want.iter().enumerate() {
        assert!(lines[at + n].contains(w), "{w}: {lines:?}");
    }
    // Nothing around it: nothing to tell.
    let mut v = with(1, 0);
    let p = &mut v["brief"]["passages"][0]["lines"];
    *p = json!([{"n": 1, "text": "- Set Retention to 30 days", "step": 0}]);
    assert!(!screen(&app(v), 80, 24).contains("as written"));
}

/// The line right after the last step is on the row, dimmed: it may turn the steps around.
#[test]
fn the_line_after_the_last_step_is_on_the_row() {
    let with = |steps: usize| {
        let name = |n: usize| format!("Set box {n} to on");
        let all: Vec<Value> = (1..=steps).map(|n| step(&name(n), true)).collect();
        let mut v = job(json!(all));
        let line = |n: usize| json!({"n": n, "text": format!("- {}", name(n)), "step": n - 1});
        let mut lines: Vec<Value> = (1..=steps).map(line).collect();
        let last = "Not before Monday, though.";
        lines.push(json!({"n": steps + 1, "text": last, "after": true}));
        v["brief"]["passages"] = json!([{"from": "issue #163", "link": ISSUE, "of": steps + 1,
            "lines": lines}]);
        v
    };
    for (w, h) in [(120, 40), (80, 24)] {
        let lines = lines_of(&app(with(2)), w, h);
        let at = row_with(&lines, "Steps ");
        assert!(lines[at + 1].contains("- Set box 2 to on  issue #163"));
        assert!(
            lines[at + 2].contains("Not before Monday, though."),
            "{lines:?}"
        );
        // All of it is on the row.
        assert!(!lines.join("\n").contains("as written"), "{lines:?}");
    }
    // Another item is told apart from the steps, not only by its colour.
    let mut v = with(2);
    v["brief"]["passages"][0]["lines"][2]["text"] = json!("- I'll set box 3");
    let lines = lines_of(&app(v), 80, 24);
    let at = row_with(&lines, "I'll set box 3");
    assert!(!lines[at].contains("- I'll"), "{lines:?}");
    // Behind a step that is only counted here it is told with the rest.
    let text = screen(&app(with(9)), 120, 40);
    assert!(!text.contains("Not before Monday"), "{text}");
    assert!(text.contains("+5 more") && text.contains("→ all 10 lines as written"));
}

/// A step never goes for what is said beside it: the row has the line right before it and the one right
/// after, or says that there is one, also where it is cut to four steps.
#[test]
fn what_is_right_beside_a_step_is_on_the_row() {
    use crate::fleet::claude::passage::{grounded, Said};
    use crate::fleet::proto::TodoStep;
    let with = |text: &str, quotes: &[&str], cut: &[u32]| {
        let said = [Said {
            text: text.into(),
            ..Said::default()
        }];
        let step = |q: &&str| TodoStep {
            text: (*q).into(),
            from: "message".into(),
            ..TodoStep::default()
        };
        let steps = quotes.iter().map(step).collect();
        let mut got = grounded(steps, &said, &[], Vec::new(), &[]);
        assert_eq!(got.todo.len(), quotes.len(), "{text}");
        for p in &mut got.passages {
            p.lines.retain(|l| !cut.contains(&l.n));
        }
        let mut v = job(json!(got.todo));
        v["brief"]["passages"] = json!(got.passages);
        v
    };
    // The rows from "Steps" on, without what is around them.
    let rows = |v: &Value, w: u16, h: u16| -> Vec<String> {
        let lines = lines_of(&app(v.clone()), w, h);
        let at = row_with(&lines, "  Steps ");
        let of = |l: &String| {
            let l = l.replace("Steps", "").replace(['│', '┃', '|'], " ");
            l.trim().to_owned()
        };
        lines[at..].iter().map(of).collect()
    };
    let not = "Do not run it inside a container.";
    let run = "Run node --version now.";
    let share = "Set Sharing to Everyone.";
    for (text, quote, want) in [
        (
            format!("{not} {run}"),
            run,
            [not, "- Run node --version now.  its message"],
        ),
        (
            format!("{run} {not}"),
            run,
            ["- Run node --version now.  its message", not],
        ),
        (
            format!("{share} Or rather, don't."),
            share,
            [
                "- Set Sharing to Everyone.  its message",
                "Or rather, don't.",
            ],
        ),
        (
            format!("Don't do this yet.\n\n{share}"),
            share,
            [
                "Don't do this yet.",
                "- Set Sharing to Everyone.  its message",
            ],
        ),
    ] {
        let v = with(&text, &[quote], &[]);
        for (w, h) in [(120, 40), (80, 24)] {
            let got = rows(&v, w, h);
            assert_eq!(got[..2], want, "{text}: {got:?}");
            assert!(!got.join("\n").contains("as written"), "{got:?}");
        }
    }
    // A picture between them has no words.
    let text = format!("Don't do this yet.\n\n![a shot](https://e.example/a.png)\n\n{share}\n\n![b](https://e.example/b.png)\n\nOr rather, don't.");
    let got = rows(&with(&text, &[share], &[]), 120, 40);
    let want = [
        "Don't do this yet.",
        "- Set Sharing to Everyone.  its message",
        "Or rather, don't.",
    ];
    assert_eq!(got[..3], want, "{got:?}");
    // Of six steps four are on the row, each with what is beside it, once.
    let steps: Vec<String> = (1..=6).map(|n| format!("Set box {n} to on.")).collect();
    let quotes: Vec<&str> = steps.iter().map(String::as_str).collect();
    let [a, b, c, d, e, f] = &quotes[..] else {
        panic!()
    };
    let text = format!("Don't do this yet. {a} {b} Or rather, don't. {c} {d} {not} {e} {f} Bye.");
    let want = [
        "Don't do this yet.",
        "- Set box 1 to on.",
        "- Set box 2 to on.",
        "Or rather, don't.",
        "- Set box 3 to on.",
        "- Set box 4 to on.  its message · +2 more",
        not,
        "→ all 10 lines as written",
    ];
    for (w, h) in [(120, 40), (80, 24)] {
        let got = rows(&with(&text, &quotes, &[]), w, h);
        assert_eq!(got[..want.len()], want, "{got:?}");
        // One that isn't here is told where it stands.
        let got = rows(&with(&text, &quotes, &[1, 4, 7]), w, h);
        let left = "… 1 line left out here";
        let mut cut = want;
        (cut[0], cut[3], cut[6]) = (left, left, left);
        cut[7] = "→ 7 of 10 lines as written";
        assert_eq!(got[..cut.len()], cut, "{got:?}");
    }
}

/// What the message has besides the passage is counted too: it may say that none of it is to be done.
#[test]
fn lines_outside_the_passage_are_counted_on_the_row() {
    let mut v = job(json!([step("Set Retention to 30 days", true)]));
    let line = json!({"n": 1, "text": "Set Retention to 30 days", "step": 0});
    v["brief"]["passages"] = json!([{"from": "issue #163", "link": ISSUE, "of": 1, "rest": 2,
        "lines": [line]}]);
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&app(v.clone()), w, h);
        assert!(text.contains("→ 1 of 3 lines as written"), "{text}");
    }
    let mut a = app(v.clone());
    press(&mut a, KeyCode::Right);
    assert!(screen(&a, 120, 40).contains("+2 lines around this, not shown"));
    // One whose lines had no room.
    let all = v["brief"]["passages"].as_array_mut().unwrap();
    all.push(json!({"from": "issue #170", "of": 7, "lines": []}));
    let mut a = app(v);
    assert!(screen(&a, 120, 40).contains("→ 1 of 10 lines as written"));
    press(&mut a, KeyCode::Right);
    assert!(screen(&a, 120, 40).contains("… 7 lines left out here"));
}

/// Steps over the most are marked on the card and counted on the row.
#[test]
fn steps_that_are_not_in_the_list_are_told() {
    let mut v = job(json!([step("Set box 1 to on", true)]));
    let lines = json!([{"n": 1, "text": "- Set box 1 to on", "step": 0},
        {"n": 2, "text": "- Set box 2 to on", "extra": true},
        {"n": 3, "text": "- Set box 3 to on", "extra": true}]);
    v["brief"]["passages"] =
        json!([{"from": "issue #163", "link": ISSUE, "of": 3, "lines": lines}]);
    let mut a = app(v);
    assert!(screen(&a, 120, 40).contains("Set box 1 to on  issue #163 · +2 more"));
    press(&mut a, KeyCode::Right);
    assert!(screen(&a, 120, 40).contains("▸ - Set box 3 to on"));
}

/// Which message a step is from, where another one than the asking one says it.
#[test]
fn a_step_of_an_earlier_message_says_which() {
    let mut v = job(json!([{"do": "Press Save", "from": "an earlier message"},
        {"do": "Reboot it", "from": "message"}]));
    let line = |text: &str, n: u32| json!([{"n": 1, "text": text, "step": n}]);
    v["brief"]["passages"] = json!([
        {"from": "an earlier message", "at": NOW - 40 * MIN, "of": 1, "lines": line("Press Save", 0)},
        {"from": "message", "of": 1, "lines": line("Reboot it", 1)}]);
    let when = crate::fleet::view::assistant::clock(NOW - 40 * MIN);
    let text = screen(&app(v), 120, 40);
    assert!(
        text.contains(&format!("Press Save  an earlier message, {when}")),
        "{text}"
    );
    assert!(text.contains("Reboot it  its message"), "{text}");
}

/// Places that the question doesn't point to are named, and to ask it is still the suggestion.
#[test]
fn to_ask_is_the_pick_where_only_other_messages_have_a_list() {
    let with = |other: bool| {
        let mut v = job(json!([]));
        v["ask"] = json!({"missing": ["steps"], "state": "offered"});
        v["brief"]["also"] = json!([
            {"label": "an earlier message", "at": NOW - 40 * MIN, "other": other},
            {"label": "7 named in its other messages", "other": true, "more": 7},
        ]);
        screen(&app(v), 120, 40)
    };
    assert!(with(true).contains("I'd do"), "{}", with(true));
    assert!(!with(false).contains("I'd do"), "{}", with(false));
    assert!(with(true).contains("7 named in its other messages"));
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
