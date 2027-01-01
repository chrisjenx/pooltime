//! The page of a set-up: read, changed, approved, or said to be wrong.
//! `SETUP_SHOTS=<folder> cargo test --lib page::tests::setup -- --ignored` writes the approved pictures'
//! screens as HTML, drawn by the real code.

use super::levels::shop;
use super::shots::html;
use super::*;
use crate::fleet::list::levels::{Area, Level};

fn does(a: Area, l: Level) -> &'static str {
    a.does(l).unwrap()
}

fn pick(a: Area, l: Level, why: &str) -> Value {
    json!({"area": a, "name": a.name(), "level": l, "does": does(a, l), "why": why, "kept": false})
}

fn stage(name: &str, group: &str) -> Value {
    json!({"name": name, "group": group})
}

/// The page of picture 4.
fn page() -> Value {
    use Area::*;
    let mut levels = vec![
        pick(
            Merge,
            Level::Some,
            "because you merged your last 14 fixes without changing anything",
        ),
        pick(Release, Level::Ask, ""),
        pick(Look, Level::Ask, ""),
        pick(Start, Level::Ask, ""),
        pick(Cleanup, Level::Some, ""),
        pick(Money, Level::Ask, ""),
        pick(Irreversible, Level::Ask, ""),
    ];
    levels[1]["suggests"] = json!({"level": "all", "does": does(Release, Level::All)});
    let found = |n: u64, sort: &str, title: &str, words: &str| json!({"title": title, "words": words, "link": format!("https://github.com/o/shop/{sort}/{n}")});
    let seen = |name: &str, watch: bool, why: &str| json!({"id": format!("s-{name}"), "name": name, "watch": watch, "why": why});
    json!({
        "how": "your last 5 merged pull requests all went this way",
        "stages": [
            stage("asked", "waiting"), stage("building", "moving"), json!({"name": "2 checks pass", "group": "moving", "check": "pr-checks"}),
            json!({"name": "merged (squash)", "group": "moving", "check": "pr-merged"}), json!({"name": "released (version tag)", "group": "done", "check": "in-release"})],
        "levels": levels,
        "from": "from 12 open issues and 3 pull requests",
        "found": [
            found(188, "issues", "Coupon can be used twice", "a used coupon is refused"),
            found(171, "issues", "Product images load slowly", "find out why, make them faster"),
            found(204, "pull", "Postcode check", "get it reviewed and merged, quiet for 9 days")],
        "sessions": [
            seen("coupon rounding", true, ""), seen("postcode check", true, ""),
            seen("checkout copy", false, "you wrote in it today")],
    })
}

fn list(setup: Value) -> Value {
    let mut l = shop(&[]);
    l["about"]["running"] = json!("setting_up");
    l["about"]["stages"] = json!([]);
    l["requests"] = json!({});
    l["messages"] = json!({});
    for a in l["areas"].as_array_mut().unwrap() {
        let area = Area::ALL
            .into_iter()
            .find(|x| json!(x) == a["area"])
            .unwrap();
        a["note"] = json!(area.note());
    }
    l["setup"] = setup;
    l
}

fn ready(page: Value) -> Value {
    list(json!({"state": "ready", "started_at": NOW - 5 * MINUTE, "page": page}))
}

/// The list of an assistant whose page waits.
pub(in crate::fleet::view) fn open_list() -> Value {
    ready(page())
}

fn open(size: (u16, u16)) -> Page_ {
    Page_::open(&ready(page()), size)
}

/// The next `rev` of the list, with `setup`.
fn next(p: &mut Page_, setup: Value) {
    let mut l = list(setup);
    l["rev"] = json!(p.page().read.as_ref().unwrap().rev + 1);
    p.come(&l);
}

#[track_caller]
fn asked(a: Action) -> SetupAsk {
    match a {
        Action::Page(Do::Setup { list, ask }) if list == "l1" => ask,
        a => panic!("nothing was said: {a:?}"),
    }
}

#[track_caller]
fn yes(a: Action) -> Value {
    match asked(a) {
        SetupAsk::Yes(v) => v,
        a => panic!("no yes: {a:?}"),
    }
}

fn refused(status: u16, message: &str) -> anyhow::Error {
    retry::Refused {
        status: reqwest::StatusCode::from_u16(status).unwrap(),
        retry_after: None,
        message: message.into(),
        code: None,
    }
    .into()
}

#[test]
fn it_stands_whole_in_a_wide_window_and_folds_in_a_small_one() {
    let mut p = open((120, 30));
    let got = p.screen();
    println!("{got}");
    let mut small = open((80, 24));
    let got80 = small.screen();
    println!("{got80}");
    for p in [&mut p, &mut small] {
        p.has("nothing starts until you approve");
        p.has("asked → building → 2 checks pass → merged (squash) → released (version tag)");
        for a in Area::ALL {
            p.has(a.name());
        }
        p.has("because you merged your last 14 fixes without changing anything");
        p.has("✦ it suggests “don't ask”");
        p.has("1. Approve and start");
        p.has("2. Something is wrong, tell it…");
        assert_eq!(p.page().at, Spot::Area(Area::Merge));
    }
    p.has("#188  Coupon can be used twice");
    small.has("▸ Found, and put on your list");
    small.has("2 watched, 1 left alone");
    small.hasnt("more line");
    at_fold(&mut small, Fold::Found);
    small.key(KeyCode::Enter);
    small.has("#188  Coupon can be used twice");
    small.has("1. Approve and start");
    small.has("from 12 open issues");
}

fn at_fold(p: &mut Page_, f: Fold) {
    for _ in 0..20 {
        if p.page().at == Spot::Fold(f) {
            return;
        }
        p.quick(KeyCode::Down);
    }
    panic!("no such row");
}

#[test]
fn a_yes_goes_with_the_page_as_it_came() {
    let mut p = open((80, 24));
    // Not by `enter` alone, nor right after it came up.
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.key(KeyCode::Esc);
    let mut p = open((80, 24));
    p.quick(KeyCode::Tab);
    assert_eq!(p.quick(KeyCode::Enter), Action::None);
    p.has("not approved: enter again");
    let body = yes(p.key(KeyCode::Enter));
    assert_eq!(body, json!({"shown": page(), "levels": []}));
    // Once.
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("on its way");
    p.app.setup_told("l1", &SetupAsk::Yes(body), Ok(6), p.now);
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    // Then its own page opens.
    let mut l = shop(&["Q2"]);
    l["setup"] = json!({"state": "approved", "waits": "mini-1 is offline"});
    l["rev"] = json!(6);
    p.come(&l);
    p.has("2 to answer");
    p.has("? Which line for the empty cart?");
    p.has("The assistant hasn't started yet: mini-1 is offline.");
    p.hasnt("Approve and start");
}

#[test]
fn a_level_is_changed_before_the_yes_and_goes_with_it() {
    let mut p = open((120, 30));
    p.key(KeyCode::Down);
    p.key(KeyCode::Enter);
    p.has("╭─ Releases ─");
    p.has("✦ It suggests “don't ask”.");
    p.has(does(Area::Release, Level::All));
    p.has("A fix repairs what is broken");
    p.quick(KeyCode::Char('3'));
    // Straight after the box opened it was meant for something else.
    p.key(KeyCode::Enter);
    p.has("you changed it here, from “ask me”");
    p.hasnt("it suggests");
    assert_eq!(p.page().at, Spot::Area(Area::Release));
    p.key(KeyCode::Tab);
    p.has("enter to approve it with your change");
    let body = yes(p.key(KeyCode::Enter));
    let want =
        json!([{"area": "release", "level": "all", "does": does(Area::Release, Level::All)}]);
    assert_eq!(body["levels"], want);
    assert_eq!(body["shown"], page());

    // Set back to what was proposed, nothing is changed.
    let mut p = open((120, 30));
    for n in ['1', '2'] {
        p.key(KeyCode::Enter);
        p.quick(KeyCode::Char(n));
        p.key(KeyCode::Enter);
    }
    p.hasnt("you changed it");
    p.key(KeyCode::Tab);
    assert_eq!(yes(p.key(KeyCode::Enter))["levels"], json!([]));
}

#[test]
fn a_level_is_not_set_too_soon_nor_by_a_click_nor_by_esc() {
    let mut p = open((120, 30));
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Char('3'));
    p.quick(KeyCode::Enter);
    p.has("not set: enter again");
    p.key(KeyCode::Esc);
    p.hasnt("you changed it");
    assert_eq!(p.page().at, Spot::Area(Area::Merge));
    p.key(KeyCode::Enter);
    p.now += Duration::from_secs(5);
    let click = MouseEventKind::Down(MouseButton::Left);
    p.app
        .page_mouse(click, Some(Spot::Level(Area::Merge, Level::All)), p.now);
    assert!(p.page().words.setup.is_empty());
    p.key(KeyCode::Esc);
    p.app.page_mouse(click, Some(Spot::Approve), p.now);
    assert_eq!(p.page().at, Spot::Approve, "a click only moves there");
    assert_eq!(p.page().setup.open, None);
}

#[test]
fn money_can_not_be_raised_there() {
    let mut p = open((120, 30));
    p.app.lists.page.as_mut().unwrap().at = Spot::Area(Area::Money);
    p.key(KeyCode::Enter);
    p.has("╭─ Spending money ─");
    p.has("To let it spend, set a limit on its page after you approve.");
    p.has("esc to close");
    p.hasnt("don't ask");
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    assert!(p.page().words.setup.is_empty());
}

#[test]
fn what_is_wrong_is_told_and_the_next_page_is_looked_at_anew() {
    let mut p = open((80, 24));
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('2'));
    assert_eq!(p.key(KeyCode::Enter), Action::None, "nothing is written");
    p.write("188");
    p.key(KeyCode::Enter);
    p.has("a number alone says too little");
    p.write(" is done already");
    p.has("2. 188 is done already");
    // With that there a yes says two things.
    p.key(KeyCode::Up);
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("not approved: you wrote that something is wrong");
    p.key(KeyCode::Down);
    let SetupAsk::Wrong(first) = asked(p.key(KeyCode::Enter)) else {
        panic!()
    };
    assert_eq!(first["text"], "188 is done already");
    let ask = SetupAsk::Wrong(first.clone());
    let gone = anyhow::anyhow!("no route");
    p.app.setup_told("l1", &ask, Err(gone), p.now);
    p.has("Not confirmed: the fleet server doesn't answer. Enter tries again.");
    let again = asked(p.key(KeyCode::Enter));
    assert_eq!(again, ask, "under the same id");
    p.app.setup_told("l1", &again, Ok(6), p.now);
    let said = json!({"M1": {"text": "188 is done already", "at": NOW, "source": "pressed", "of_page": true}});
    let mut l = list(json!({"state": "reading", "started_at": NOW}));
    (l["rev"], l["messages"]) = (json!(6), said);
    p.come(&l);
    p.has("It corrects the page from what you wrote.");
    p.has("You wrote: “188 is done already”");
    assert_eq!(p.key(KeyCode::Enter), Action::None);

    let mut other = page();
    other["found"].as_array_mut().unwrap().remove(0);
    p.key(KeyCode::Tab);
    next(&mut p, json!({"state": "ready", "page": other}));
    p.has("It corrected the page: read it again.");
    p.has("enter to change the level");
    assert_eq!(p.page().at, Spot::Area(Area::Merge));
    // The level they had set is still theirs, and says so.
    p.has("you changed it here, from “ask about some”");
    p.quick(KeyCode::Tab);
    p.has("you changed it");
    assert_eq!(p.quick(KeyCode::Enter), Action::None, "too soon");
    let body = yes(p.key(KeyCode::Enter));
    assert_eq!(body["shown"], other);
    assert_eq!(body["levels"][0]["level"], "ask");
}

#[test]
fn a_page_that_changed_meanwhile_takes_no_yes_to_the_one_before() {
    let mut p = open((80, 24));
    p.key(KeyCode::Tab);
    // It comes between the last look and the press.
    let mut other = page();
    other["how"] = json!("nothing was merged yet");
    let mut l = ready(other.clone());
    l["rev"] = json!(6);
    let read = Read::of(&l, NOW);
    p.app.list_came("l1", read, p.now);
    p.now += Duration::from_secs(3);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(p.app.handle_key(enter, p.now), Action::None);
    p.key(KeyCode::Esc);
    p.key(KeyCode::Tab);
    let ask = asked(p.key(KeyCode::Enter));
    let e = refused(409, "it isn't what you were shown");
    p.app.setup_told("l1", &ask, Err(e), p.now);
    p.has("Not approved: the page changed meanwhile. Look at it again.");
    assert_eq!(p.page().at, Spot::Area(Area::Merge));
}

#[test]
fn in_a_window_that_is_too_small_all_of_it_has_to_be_gone_through() {
    let mut p = open((80, 14));
    p.has("↓");
    p.key(KeyCode::Tab);
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("not approved: go through the page first");
    p.key(KeyCode::Tab);
    for _ in 0..7 {
        p.quick(KeyCode::Down);
    }
    p.key(KeyCode::Tab);
    yes(p.key(KeyCode::Enter));
    // Whatever the size is, nothing panics, and the keys are said.
    for (w, h) in [(10, 3), (20, 6), (40, 10), (56, 24), (200, 60), (1, 1)] {
        let mut p = open((w, h));
        for k in [
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::PageDown,
        ] {
            p.key(k);
        }
    }
}

#[test]
fn what_can_not_all_be_shown_takes_no_yes() {
    let mut unknown = page();
    unknown["runs"] = json!("a script");
    let mut stage = page();
    stage["stages"][1]["script"] = json!("x");
    let mut short = page();
    short["levels"].as_array_mut().unwrap().pop();
    for v in [unknown, stage, short] {
        let mut p = Page_::open(&ready(v), (80, 24));
        p.has("written by a newer pooltime");
        p.key(KeyCode::Tab);
        assert_eq!(p.key(KeyCode::Enter), Action::None);
    }
}

#[test]
fn what_they_began_is_there_when_they_come_back() {
    let mut p = open((80, 24));
    p.key(KeyCode::Char('2'));
    p.write("merging is wrong");
    p.key(KeyCode::Esc);
    p.key(KeyCode::Esc);
    assert!(!p.app.on_page());
    let own = p.app.snap.sessions[0].clone();
    assert!(p.app.open_page(&own));
    let l = ready(page());
    p.come(&l);
    p.has("2. merging is wrong");
}

#[test]
fn left_leaves_the_page_but_not_what_is_typed() {
    let mut p = open((80, 24));
    p.key(KeyCode::Char('2'));
    p.write("ab");
    for _ in 0..3 {
        p.quick(KeyCode::Left);
    }
    p.write("x");
    p.has("2. xab");
    p.quick(KeyCode::End);
    for _ in 0..3 {
        p.quick(KeyCode::Backspace);
    }
    p.quick(KeyCode::Left);
    assert!(!p.app.on_page());

    // An open level closes first; while it reads there is nothing to type.
    let mut p = open((80, 24));
    super::levels::at(&mut p, Spot::Area(Area::Merge));
    p.key(KeyCode::Enter);
    assert!(p.page().setup.open.is_some());
    p.quick(KeyCode::Left);
    assert!(p.app.on_page() && p.page().setup.open.is_none());
    next(&mut p, json!({"state": "reading", "started_at": NOW}));
    // Held down it is the same press still.
    p.quick(KeyCode::Left);
    assert!(p.app.on_page());
    p.key(KeyCode::Left);
    assert!(!p.app.on_page());
}

#[test]
fn one_that_failed_is_started_again() {
    let l = list(json!({"state": "failed", "why": "its session is gone"}));
    let mut p = Page_::open(&l, (80, 24));
    p.has("There is no page: its session is gone.");
    let SetupAsk::Again(v) = asked(p.key(KeyCode::Enter)) else {
        panic!()
    };
    assert_eq!(
        v,
        json!({"profile": "claude", "project": "o/shop", "again": true})
    );
}

#[test]
fn a_stage_says_what_its_name_may_not() {
    let mut v = page();
    v["stages"] = json!([
        {"name": "planned", "group": "waiting"},
        {"name": "your look", "group": "yours", "area": "look", "kinds": ["visible"]},
        {"name": "tried", "group": "yours"},
        {"name": "merged", "group": "done", "check": "pr-merged"}]);
    let mut p = Page_::open(&ready(v), (120, 30));
    p.has("your look (only visible; unless “Visible changes” lets it) → tried (you) → merged");
    // A name says nothing about who passes it.
    let mut v = page();
    v["stages"] = json!([
        {"name": "your look", "group": "moving", "check": "pr-checks"},
        {"name": "seen", "group": "yours", "area": "look", "words": true}]);
    let mut p = Page_::open(&ready(v), (120, 30));
    p.has("your look (passes without you) → seen (you, also by what you write, unless “Visible changes” lets it)");
}

#[test]
fn the_first_page_comes_while_they_look_on() {
    let mut p = Page_::open(&list(json!({"state": "reading"})), (80, 24));
    p.has("It only reads, for a few minutes.");
    next(&mut p, json!({"state": "ready", "page": page()}));
    p.has("1. Approve and start");
    p.hasnt("read it again");
}

#[test]
fn a_level_they_lowered_stays_whatever_is_proposed_next() {
    let mut p = open((120, 30));
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.has("you changed it here");
    let mut same = page();
    same["levels"][0] = pick(Area::Merge, Level::Ask, "");
    next(&mut p, json!({"state": "ready", "page": same}));
    p.has("The page changed: read it again.");
    p.hasnt("you changed it here");
    next(&mut p, json!({"state": "ready", "page": page()}));
    p.has("you changed it here, from “ask about some”");
    p.key(KeyCode::Tab);
    assert_eq!(yes(p.key(KeyCode::Enter))["levels"][0]["level"], "ask");
}

#[test]
fn a_name_can_not_pose_as_what_the_page_says() {
    let with = |stage: Value| {
        let mut v = page();
        v["stages"][1] = stage;
        Page_::open(&ready(v), (120, 30))
    };
    with(json!({"name": "merged (you)", "group": "moving"}))
        .has("merged (you) (passes without you)");
    // Nothing checks this one, whatever it is called.
    let mut p = with(json!({"name": "all checks pass", "group": "moving"}));
    p.has("checked on GitHub: checks green, merged, released; else a session's word");
    for name in [
        "asked → you look",
        "a -> b",
        "a ➜ b",
        "\u{2800}\u{3164}",
        "…",
        "“b”",
        "уоu",
    ] {
        with(json!({"name": name, "group": "moving"})).has("written by a newer pooltime");
    }
    for kind in ["fixes; you", "fixes) → tried (you", "you"] {
        let v = json!({"name": "merged", "group": "moving", "kinds": [kind]});
        with(v).has("written by a newer pooltime");
    }
}

/// Every way a stage can pass is said, without the names that the assistant gave them.
#[test]
fn what_is_checked_is_said_as_it_is() {
    let says = |stages: Value, want: &str| {
        let mut v = page();
        v["stages"] = stages;
        Page_::open(&ready(v), (120, 30)).has(want);
    };
    let check =
        |group: &str, check: &str| json!({"name": "2 checks pass", "group": group, "check": check});
    let bare = |group: &str| json!({"name": "2 checks pass", "group": group});
    says(
        json!([bare("waiting"), check("done", "pr-merged")]),
        "checked on GitHub: merged; else a session's word",
    );
    says(
        json!([check("done", "issue-closed")]),
        "checked on GitHub: issue closed\n",
    );
    says(
        json!([bare("moving"), bare("yours")]),
        "nothing is checked on GitHub: it takes a session's word, or yours",
    );
    says(
        json!([bare("yours"), check("done", "in-release")]),
        "checked on GitHub: released; else your word",
    );
    says(
        json!([bare("moving")]),
        "nothing is checked on GitHub: it takes a session's word\n",
    );
}

#[test]
fn a_changed_page_is_approved_at_every_width() {
    // Under 30 columns a level can't be changed.
    for w in 30..130 {
        for (area, n) in [(1, '2'), (1, '3'), (0, '1')] {
            let mut p = open((w, 60));
            (0..area).for_each(|_| {
                p.quick(KeyCode::Down)
                    .eq(&Action::None)
                    .then_some(())
                    .unwrap()
            });
            p.key(KeyCode::Enter);
            p.quick(KeyCode::Char(n));
            p.key(KeyCode::Enter);
            p.key(KeyCode::Tab);
            let a = p.key(KeyCode::Enter);
            assert!(matches!(a, Action::Page(_)), "{w}, {n}:\n{}", p.screen());
        }
    }
}

#[test]
fn a_refusal_is_said_whatever_the_list_shows_by_then() {
    // The start went under way, and then didn't come about.
    let failed = |rev: u64| {
        let mut l = list(json!({"state": "failed", "why": "its session is gone"}));
        l["rev"] = json!(rev);
        l
    };
    let mut p = Page_::open(&failed(5), (80, 24));
    let ask = asked(p.key(KeyCode::Enter));
    next(&mut p, json!({"state": "reading"}));
    let why = refused(502, "the session did not start on mini-1: no disk space");
    p.app.setup_told("l1", &ask, Err(why), p.now);
    p.come(&failed(7));
    p.has("Not started: the session did not start on mini-1: no disk space.");
    // Somebody else's yes was first: theirs, with their level, didn't count.
    let mut p = open((80, 24));
    p.key(KeyCode::Tab);
    let ask = asked(p.key(KeyCode::Enter));
    let mut own = shop(&["Q2"]);
    (own["setup"], own["rev"]) = (json!({"state": "approved"}), json!(6));
    p.come(&own);
    let why = refused(400, "this page was approved or replaced meanwhile");
    p.app.setup_told("l1", &ask, Err(why), p.now);
    p.has("Not approved: this page was approved or replaced meanwhile.");
}

#[test]
fn a_lost_answer_is_not_said_to_have_failed() {
    let lost = || Err(anyhow::anyhow!("no route"));
    let mut own = shop(&["Q2"]);
    (own["setup"], own["rev"]) = (json!({"state": "approved"}), json!(6));
    let gateway = || Err(refused(504, "gateway timeout"));
    for (list_first, by_gateway) in [(true, false), (false, false), (true, true), (false, true)] {
        let lost = || if by_gateway { gateway() } else { lost() };
        let mut p = open((80, 24));
        p.key(KeyCode::Tab);
        let ask = asked(p.key(KeyCode::Enter));
        if list_first {
            p.come(&own);
        }
        p.app.setup_told("l1", &ask, lost(), p.now);
        p.come(&own);
        p.has("Which line for the empty cart?");
        p.hasnt("Not confirmed");
    }
    // What is wrong arrived: it doesn't stand there as something still to send.
    let mut p = open((80, 24));
    p.key(KeyCode::Char('2'));
    p.write("never squash");
    let ask = asked(p.key(KeyCode::Enter));
    let SetupAsk::Wrong(v) = &ask else { panic!() };
    let key = format!("view:me:{}", v["send_id"].as_str().unwrap());
    p.app.setup_told("l1", &ask, lost(), p.now);
    let mut l = list(json!({"state": "reading"}));
    l["messages"] = json!({"M1": {"text": "never squash", "at": NOW, "source": "pressed",
        "of_page": true, "key": key}});
    l["rev"] = json!(6);
    p.come(&l);
    p.hasnt("Not confirmed");
    next(&mut p, json!({"state": "ready", "page": page()}));
    p.key(KeyCode::Tab);
    yes(p.key(KeyCode::Enter));
    // Nor a start that takes long.
    let failed = list(json!({"state": "failed", "why": "its session is gone"}));
    let mut p = Page_::open(&failed, (80, 24));
    let ask = asked(p.key(KeyCode::Enter));
    next(&mut p, json!({"state": "reading"}));
    p.app.setup_told("l1", &ask, lost(), p.now);
    p.hasnt("Not confirmed");
}

#[test]
fn a_level_that_has_no_room_is_not_approved() {
    for w in [36, 26, 16] {
        let mut p = open((w, 60));
        p.key(KeyCode::Tab);
        let a = p.key(KeyCode::Enter);
        if w == 16 {
            assert_eq!(a, Action::None);
        } else {
            p.has("●●○ ask about some");
            yes(a);
        }
    }
}

#[test]
fn long_words_leave_the_page_and_their_end_in_view() {
    let mut p = open((80, 24));
    p.key(KeyCode::Char('2'));
    p.app
        .page_paste(&format!("{} the end", "wrong ".repeat(250)), p.now);
    p.has("the end");
    p.has("Can't be undone");
    p.has("enter to tell it");
}

#[test]
fn a_list_that_is_gone_says_so() {
    let mut p = open((80, 24));
    p.app.lists_came(Ok(Vec::new()), p.now);
    p.has("This list is not there any more.");
}

/// Long words, many things, and nothing at all.
fn others() -> Vec<(&'static str, Value)> {
    let mut long = page();
    long["how"] = json!("4 of your last 5 merged pull requests went this way; one was released without a merge, and the release notes say otherwise");
    long["stages"].as_array_mut().unwrap().insert(
        3,
        json!({"name": "your look at the pictures", "group": "yours", "area": "look"}),
    );
    long["levels"][2] = pick(
        Area::Look,
        Level::Some,
        "because you said yes to the last 6 pictures at once",
    );
    long["levels"][4]["kept"] = json!(true);
    long["found"].as_array_mut().unwrap().extend([
        json!({"title": "Orders from abroad get no invoice when the address has no state", "words": "the invoice is written without one", "link": "https://github.com/o/shop/issues/93"}),
        json!({"title": "Search finds nothing with an accent", "words": "é finds e", "link": "https://github.com/o/shop/issues/61"})]);
    long["sessions"].as_array_mut().unwrap().extend([
        json!({"id": "s-x", "name": "delivery days in the cart", "watch": true, "why": ""}),
        json!({"id": "s-y", "name": "try-out of a new font", "watch": false, "why": "it is about nothing on the list"})]);
    let mut none = page();
    none["how"] = json!("the README says so; nothing was merged yet");
    none["levels"][0] = pick(Area::Merge, Level::Ask, "");
    none["levels"][1] = pick(Area::Release, Level::Ask, "");
    (none["found"], none["sessions"], none["from"]) = (json!([]), json!([]), json!(""));
    vec![("long", long), ("nothing yet", none)]
}

#[test]
#[ignore = "writes pictures: see above"]
fn shots() {
    let Ok(folder) = std::env::var("SETUP_SHOTS") else {
        return;
    };
    let mut all: Vec<(String, String, String)> = Vec::new();
    let mut take = |f: &str, says: &str, p: &mut Page_| {
        all.push((f.into(), says.into(), html(p)));
    };
    take("4-the-page", "", &mut open((120, 30)));
    let mut p = open((80, 24));
    take("4b-the-page-80x24", "As it opens", &mut p);
    at_fold(&mut p, Fold::Found);
    p.key(KeyCode::Enter);
    take("4b-the-page-80x24", "↓ to “Found”, enter", &mut p);
    for (w, h, tag) in [(120, 20, ""), (80, 24, "-80x24")] {
        for (a, says) in [
            (Area::Merge, "Enter on Merging"),
            (Area::Cleanup, "Enter on Cleaning up"),
            (Area::Release, "Enter on Releases"),
            (Area::Money, "Enter on Spending money"),
        ] {
            let mut p = open((w, h));
            p.app.lists.page.as_mut().unwrap().at = Spot::Area(a);
            p.key(KeyCode::Enter);
            take(&format!("5-how-much-it-decides{tag}"), says, &mut p);
        }
    }
    for (w, h, tag) in [(120, 30, ""), (80, 24, "-80x24")] {
        let f = format!("after-a-press{tag}");
        let mut p = open((w, h));
        p.key(KeyCode::Down);
        p.key(KeyCode::Enter);
        p.key(KeyCode::Char('3'));
        p.key(KeyCode::Enter);
        take(&f, "Releases was changed", &mut p);
        p.key(KeyCode::Tab);
        take(&f, "Tab: on the yes", &mut p);
        p.key(KeyCode::Down);
        take(&f, "On “Something is wrong”", &mut p);
        p.write(
            "we never squash, and 188 is done since yesterday: the coupon was wrong, not the code",
        );
        take(&f, "You write", &mut p);
        let ask = asked(p.key(KeyCode::Enter));
        let mut q = open((w, h));
        q.app.setup_told(
            "l1",
            &ask,
            Err(refused(400, "this page was approved or replaced meanwhile")),
            q.now,
        );
        take(&f, "It didn't go through", &mut q);
        let mut l = list(json!({"state": "reading"}));
        l["messages"] = json!({"M1": {"text": "we never squash, and 188 is done since yesterday: the coupon was wrong, not the code",
            "at": NOW, "source": "pressed", "of_page": true}});
        l["rev"] = json!(6);
        p.app.setup_told("l1", &ask, Ok(6), p.now);
        p.come(&l);
        take(&f, "It corrects the page", &mut p);
        l["rev"] = json!(7);
        l["setup"] = ready(page())["setup"].clone();
        p.come(&l);
        take(&f, "The corrected page", &mut p);
        let l = list(json!({"state": "failed", "why": "it took longer than 15 minutes"}));
        take(&f, "It failed", &mut Page_::open(&l, (w, h)));
        for (says, v) in others() {
            take(
                &format!("others{tag}"),
                says,
                &mut Page_::open(&ready(v), (w, h)),
            );
        }
    }
    take("others-narrow", "56 columns", &mut open((56, 24)));
    for (i, (picture, says, body)) in all.iter().enumerate() {
        let file = std::path::Path::new(&folder).join(format!("{picture}_{i:02}.html"));
        std::fs::write(file, format!("<h3>{says}</h3><pre>{body}</pre>")).unwrap();
    }
}
