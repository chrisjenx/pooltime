//! The way to the assistant's own page and back, with something open on either.

use super::drawn::drawn;
use super::levels::{at, decided, shop};
use super::shots::{less, open};
use super::*;
use crate::fleet::list::levels::{Area, Level};

fn shopping() -> (Page_, Value) {
    let mut l = shop(&[]);
    decided(&mut l);
    let p = open(&l, less(&[]).1, (104, 40));
    (p, l)
}

fn there_and_back(p: &mut Page_) {
    p.ctrl('x');
    assert!(p.page().behind.is_some());
    p.key(KeyCode::Esc);
    assert!(p.page().behind.is_none());
}

#[test]
fn what_was_asked_before_the_own_page_is_not_done_by_an_enter_after_it() {
    for n in ['1', '2'] {
        let (mut p, _) = shopping();
        at(&mut p, Spot::Request(17));
        p.key(KeyCode::Enter);
        at(&mut p, Spot::Drop(17));
        p.key(KeyCode::Enter);
        p.key(KeyCode::Char(n));
        p.has("can't be put back");
        there_and_back(&mut p);
        assert_eq!(p.page().at, Spot::Drop(17));
        assert_eq!(p.key(KeyCode::Enter), Action::None);
        p.has("can't be put back");

        let (mut p, _) = shopping();
        at(&mut p, Spot::Fold(Fold::Decided));
        p.key(KeyCode::Enter);
        at(&mut p, Spot::Decision(2));
        p.key(KeyCode::Enter);
        at(&mut p, Spot::Undo(2));
        p.key(KeyCode::Enter);
        p.key(KeyCode::Char(n));
        there_and_back(&mut p);
        assert_eq!(p.page().at, Spot::Decision(2));
        assert_eq!(p.key(KeyCode::Enter), Action::None);
    }
}

#[test]
fn asked_for_before_the_list_came_it_opens_with_no_question_hidden_behind_it() {
    let (mut l, f) = (day(), fleet());
    l["areas"] = shop(&[])["areas"].clone();
    let mut p = open(&l, f, (104, 40));
    p.app.lists.page.as_mut().unwrap().read = None;
    p.app.lists.page.as_mut().unwrap().open = None;
    p.ctrl('x');
    assert!(p.page().behind.is_none());
    p.come(&l);
    assert_eq!(p.page().at, Spot::Area(Area::Merge));
    assert_eq!(p.page().open, None);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
}

#[test]
fn from_finding_it_goes_back_to_where_they_were() {
    let (mut p, _) = shopping();
    at(&mut p, Spot::Request(17));
    p.ctrl('f');
    p.write("cart");
    p.key(KeyCode::Down);
    there_and_back(&mut p);
    assert_eq!(p.page().at, Spot::Request(17));
}

#[test]
fn the_way_to_stop_it_says_what_is_so() {
    for (running, row, says) in [
        ("on", "Pause it or turn it off…", "enter to pause it"),
        (
            "paused",
            "Let it go on or turn it off…",
            "enter to let it go on or turn it off",
        ),
    ] {
        let (mut l, f) = drawn();
        l["about"]["running"] = json!(running);
        l["sessions"] = json!([]);
        let mut p = open(&l, f, (140, 60));
        p.app
            .lists_came(Ok(heads(&json!({"lists": [l.clone()]}))), Instant::now());
        p.ctrl('x');
        p.has(row);
        at(&mut p, Spot::Turn);
        assert!(p.says().starts_with(says), "{}", p.says());
    }
    // One that is off was set up here all the same.
    let (mut l, f) = drawn();
    l["about"]["running"] = json!("off");
    let mut p = open(&l, f.clone(), (140, 60));
    p.ctrl('x');
    p.has("It is off");
    p.hasnt("not set up here");
    p.ctrl('x');
    p.has("it is off already");
    // A server that doesn't say whose the sessions are can't turn it off.
    let (l, _) = drawn();
    let mut p = open(&l, f, (140, 60));
    p.ctrl('x');
    p.has("the fleet server has to be updated first");
    p.hasnt("not set up here");
}

#[test]
fn esc_closes_what_it_says() {
    let (mut l, f) = drawn();
    decided(&mut l);
    let mut p = open(&l, f, (140, 60));
    p.ctrl('x');
    p.key(KeyCode::Enter);
    at(&mut p, Spot::Steps);
    p.has("← or esc closes Merging");
    // A step takes the area's place, and an area a step's.
    at(&mut p, Spot::Way("live".into()));
    p.key(KeyCode::Enter);
    p.hasnt("▾ Merging");
    p.has("← or esc closes it");
    at(&mut p, Spot::Steps);
    p.has("← or esc closes “live”");
    at(&mut p, Spot::Area(Area::Merge));
    p.key(KeyCode::Enter);
    p.has("▾ Merging");
    p.hasnt("▾ live");
    p.key(KeyCode::Esc);
    assert_eq!(p.page().at, Spot::Area(Area::Merge));
    // In text `←` is no way back.
    p.key(KeyCode::Enter);
    at(&mut p, Spot::Area(Area::Merge));
    p.write("more");
    let says = p.says();
    assert!(
        says.ends_with("esc twice clears what you typed") && !says.contains('←'),
        "{says}"
    );
}

#[test]
fn an_area_whose_level_is_on_its_way_takes_no_other() {
    let (mut p, mut l) = shopping();
    p.ctrl('x');
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('3'));
    assert!(matches!(
        p.key(KeyCode::Enter),
        Action::Page(Do::Set { .. })
    ));
    // Back to what it was: not before the first is there.
    p.key(KeyCode::Enter);
    p.hasnt("stays at");
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("not changed: “don't ask” is still on its way");
    let all = json!({"area": "merge", "from": "some", "to": "all", "at": NOW, "by": "owner"});
    l["about"]["moves"].as_array_mut().unwrap().push(all);
    l["rev"] = json!(6);
    p.come(&l);
    at(&mut p, Spot::Area(Area::Merge));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('2'));
    assert!(matches!(
        p.key(KeyCode::Enter),
        Action::Page(Do::Set { .. })
    ));
}

#[test]
fn another_limit_is_set_once_the_list_has_it() {
    let (mut p, mut l) = shopping();
    let limit = |most: u64, at: u64| {
        json!({"area": "money", "from": "ask", "to": "all", "at": at, "by": "owner",
            "limit": {"amount": most, "unit": "€"}})
    };
    let moves = |l: &mut Value, m: Value| l["about"]["moves"].as_array_mut().unwrap().push(m);
    moves(&mut l, limit(50, NOW - DAY));
    l["rev"] = json!(6);
    p.come(&l);
    p.ctrl('x');
    at(&mut p, Spot::Area(Area::Money));
    p.key(KeyCode::Enter);
    assert_eq!(p.page().at, Spot::Level(Area::Money, Level::All));
    p.write("80 €");
    assert!(matches!(
        p.key(KeyCode::Enter),
        Action::Page(Do::Set { .. })
    ));
    l["rev"] = json!(7);
    p.come(&l);
    p.hasnt("Set: ");
    moves(&mut l, limit(80, NOW));
    l["rev"] = json!(8);
    p.come(&l);
    p.has("Set: from now on it spends up to 80 € in 30 days without asking you.");
}

#[test]
fn more_of_what_it_decided_leaves_the_cursor_on_the_first_of_it() {
    let (mut p, _) = shopping();
    p.ctrl('x');
    p.key(KeyCode::Enter);
    at(&mut p, Spot::Fold(Fold::More(Area::Merge)));
    p.key(KeyCode::Enter);
    assert_eq!(p.page().at, Spot::Decision(4));
    let screen = p.screen();
    let row = screen.lines().find(|l| l.contains("Merged #240"));
    assert!(row.is_some_and(|l| l.contains('❯')), "{screen}");
}

/// The server keeps what is so already without a word.
#[test]
fn the_same_limit_again_is_not_sent_and_blocks_nothing() {
    let (mut p, mut l) = shopping();
    l["about"]["moves"].as_array_mut().unwrap().push(
        json!({"area": "money", "from": "ask", "to": "all", "at": NOW - DAY, "by": "owner",
            "limit": {"amount": 50, "unit": "€"}}),
    );
    l["rev"] = json!(6);
    p.come(&l);
    p.ctrl('x');
    at(&mut p, Spot::Area(Area::Money));
    p.key(KeyCode::Enter);
    p.write("50€");
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("Nothing changed: the limit is 50 € already.");
    p.key(KeyCode::Enter);
    p.write("80 €");
    assert!(matches!(
        p.key(KeyCode::Enter),
        Action::Page(Do::Set { .. })
    ));
}

#[test]
fn two_areas_are_set_one_after_the_other() {
    let (mut p, mut l) = shopping();
    p.ctrl('x');
    let set = |p: &mut Page_, a: Area| {
        at(p, Spot::Area(a));
        p.key(KeyCode::Enter);
        p.key(KeyCode::Char('3'));
        p.key(KeyCode::Enter)
    };
    for a in [Area::Merge, Area::Release] {
        assert!(matches!(set(&mut p, a), Action::Page(Do::Set { .. })));
    }
    assert_eq!(set(&mut p, Area::Merge), Action::None);
    p.has("is still on its way");
    // One that is refused, or anything else that fails, says nothing of the others.
    let now = p.now;
    p.app
        .not_set(Some(Area::Release), "Not changed: no.".into(), now);
    p.app.page_told(Some("Not dropped: no.".into()), now);
    let left: Vec<Area> = p.page().setting.keys().copied().collect();
    assert_eq!(left, [Area::Merge]);
    let all = json!({"area": "merge", "from": "some", "to": "all", "at": NOW, "by": "owner"});
    l["about"]["moves"].as_array_mut().unwrap().push(all);
    l["rev"] = json!(6);
    p.come(&l);
    p.has("Set: from now on it merges everything without asking you.");
    // What never comes blocks its area only for a while.
    p.now += GIVE_UP;
    let now = p.now;
    p.app.answers_leave(now);
    assert!(p.page().setting.is_empty());
}

#[test]
fn a_page_that_is_set_up_hides_no_question_behind_the_own_page() {
    let l = super::setup::open_list();
    let mut p = Page_::open(&l, (104, 40));
    p.app.lists.page.as_mut().unwrap().read = None;
    p.ctrl('x');
    p.come(&l);
    assert!(p.page().setting_up().is_some() && p.page().behind.is_none());
}
