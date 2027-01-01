//! `opt+↑`/`↓` on the page: from group to group, as in the session list.

use super::levels::shop;
use super::*;
use crate::fleet::list::levels::Area;

fn jump(p: &mut Page_, code: KeyCode) -> Spot {
    let key = KeyEvent::new(code, KeyModifiers::ALT);
    assert_eq!(p.app.handle_key(key, p.now), Action::None);
    p.screen();
    p.page().at.clone()
}

/// Where the jumps lead until one goes nowhere.
fn all(p: &mut Page_, code: KeyCode) -> Vec<Spot> {
    let mut out = Vec::new();
    loop {
        let was = p.page().at.clone();
        let at = jump(p, code);
        if at == was {
            return out;
        }
        out.push(at);
        assert!(out.len() < 50, "it goes around: {out:?}");
    }
}

/// Put the cursor on `spot`, as the arrows would.
fn on(p: &mut Page_, spot: Spot) {
    p.app.lists.page.as_mut().unwrap().go(spot);
    p.screen();
}

/// The screen's row with the cursor.
fn cursor_row(p: &mut Page_) -> usize {
    let s = p.screen();
    let row = s.lines().position(|l| l.trim_start().starts_with('❯'));
    row.unwrap_or_else(|| panic!("no cursor in\n{s}"))
}

/// The groups of the day's page: the questions, each stage, each line that unfolds or leads on.
fn groups() -> Vec<Spot> {
    vec![
        Spot::Fold(Fold::WentOut),
        Spot::Request(6),
        Spot::Request(8),
        Spot::Request(13),
        Spot::Request(17),
        Spot::Fold(Fold::Waits),
        Spot::Fold(Fold::NotStarted),
        Spot::Fold(Fold::Done),
        Spot::Fold(Fold::Found),
        Spot::Ways,
        Spot::Fold(Fold::Sessions),
    ]
}

#[test]
fn it_stops_at_every_group_and_stays_at_both_ends() {
    for size in [(104, 36), (80, 24), (56, 24), (60, 14)] {
        let mut p = Page_::open(&day(), size);
        p.quick(KeyCode::Esc);
        let first = Spot::Question(p.page().rows[0].key.clone());
        on(&mut p, first.clone());
        let mut stops = groups();
        assert_eq!(all(&mut p, KeyCode::Down), stops, "{size:?}");
        stops.pop();
        stops.reverse();
        stops.push(first);
        assert_eq!(all(&mut p, KeyCode::Up), stops, "{size:?}");
    }
}

#[test]
fn up_goes_to_the_start_of_its_own_group_first() {
    let mut p = Page_::open(&day(), (104, 36));
    on(&mut p, Spot::Request(10));
    assert_eq!(jump(&mut p, KeyCode::Up), Spot::Request(8));
    assert_eq!(jump(&mut p, KeyCode::Up), Spot::Request(6));
    // An unfolded group is passed over as a whole, and its own line is where it starts.
    on(&mut p, Spot::Fold(Fold::NotStarted));
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Down);
    p.quick(KeyCode::Down);
    assert_eq!(jump(&mut p, KeyCode::Down), Spot::Fold(Fold::Done));
    assert_eq!(jump(&mut p, KeyCode::Up), Spot::Fold(Fold::NotStarted));
}

#[test]
fn what_it_lands_on_is_in_sight_with_its_heading_and_rows_of_its_group() {
    for size in [(104, 30), (80, 24), (56, 24)] {
        let mut p = Page_::open(&day(), size);
        p.quick(KeyCode::Esc);
        on(&mut p, Spot::Fold(Fold::WentOut));
        jump(&mut p, KeyCode::Down);
        jump(&mut p, KeyCode::Down);
        let row = cursor_row(&mut p);
        let s = p.screen();
        let rows: Vec<&str> = s.lines().collect();
        assert!(rows[row - 1].contains("building  "), "{size:?}\n{s}");
        // As in the session list, it stands no lower than the middle while more follows.
        assert!(row <= 2 + usize::from(size.1) / 2, "{size:?}\n{s}");
        assert!(rows[row + 1].contains("Refund without"), "{size:?}\n{s}");
    }
}

#[test]
fn a_question_that_is_open_and_words_that_are_typed_stay() {
    let mut p = Page_::open(&day(), (104, 36));
    let open = p
        .page()
        .open_question()
        .cloned()
        .expect("the first is open");
    // From one of its choices, and with words of their own on it.
    let own = Spot::Choice(open.clone(), 4);
    on(&mut p, own.clone());
    p.write("only on phones");
    assert_eq!(jump(&mut p, KeyCode::Down), Spot::Fold(Fold::WentOut));
    assert_eq!(p.page().open_question(), Some(&open));
    assert_eq!(p.page().words.own[&open].text, "only on phones");
    let first = Spot::Question(p.page().rows[0].key.clone());
    assert_eq!(jump(&mut p, KeyCode::Up), first);
    // And with words in the field, which stay there.
    p.write("a wish");
    assert_eq!(jump(&mut p, KeyCode::Down), Spot::Fold(Fold::WentOut));
    assert_eq!(jump(&mut p, KeyCode::Down), Spot::Request(6));
    assert_eq!(p.page().words.field.text, "a wish");
}

#[test]
fn without_a_cursor_it_goes_to_the_first_row() {
    let mut p = Page_::open(&day(), (104, 36));
    p.ctrl('f');
    p.write("cart");
    assert_eq!(p.page().at, Spot::Nowhere);
    let first = jump(&mut p, KeyCode::Down);
    assert_eq!(p.page().view.index.get(), 0, "{first:?}");
    assert!(matches!(first, Spot::Question(_)), "{first:?}");
    assert!(matches!(jump(&mut p, KeyCode::Down), Spot::Request(_)));
}

#[test]
fn at_an_end_it_comes_back_into_sight() {
    let mut p = Page_::open(&day(), (80, 24));
    p.quick(KeyCode::Esc);
    all(&mut p, KeyCode::Down);
    for _ in 0..20 {
        p.app.page_mouse(MouseEventKind::ScrollUp, None, p.now);
    }
    p.hasnt("Sessions  8");
    assert_eq!(jump(&mut p, KeyCode::Down), Spot::Fold(Fold::Sessions));
    p.has("Sessions  8");
}

#[test]
fn in_what_it_decides_it_goes_from_area_to_area() {
    let mut p = Page_::open(&shop(&[]), (104, 36));
    levels::at(&mut p, Spot::Decides);
    p.key(KeyCode::Enter);
    let areas: Vec<Spot> = {
        let offered = &p.page().read.as_ref().unwrap().offered;
        let its = Area::ALL.iter().filter(|a| offered.contains_key(a));
        its.map(|a| Spot::Area(*a)).collect()
    };
    on(&mut p, areas[0].clone());
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Down);
    assert_eq!(all(&mut p, KeyCode::Down), areas[1..]);
    assert_eq!(all(&mut p, KeyCode::Up).last(), Some(&areas[0]));
}

#[test]
fn on_a_set_up_page_it_goes_by_its_parts_to_the_answers() {
    let list = setup::open_list();
    let folded = vec![Spot::Fold(Fold::Found), Spot::Fold(Fold::Sessions)];
    for (size, mut stops) in [((120, 40), vec![]), ((80, 24), folded)] {
        let mut p = Page_::open(&list, size);
        assert_eq!(p.page().at, Spot::Area(Area::Merge));
        p.quick(KeyCode::Down);
        stops.push(Spot::Approve);
        assert_eq!(all(&mut p, KeyCode::Down), stops, "{size:?}");
        stops.pop();
        stops.reverse();
        stops.push(Spot::Area(Area::Merge));
        assert_eq!(all(&mut p, KeyCode::Up), stops, "{size:?}");
    }
}

#[test]
fn what_is_taller_than_the_window_comes_with_its_heading() {
    let mut l = day();
    // All they asked for came in one message: a long row, first under "Since yesterday".
    l["messages"]["M1"] = json!({"text": "all of it", "at": NOW - HOUR, "source": "pressed",
        "sorted_at": NOW - HOUR});
    let mut p = Page_::open(&l, (80, 24));
    // Not `jump`, which draws: how it is drawn the first time counts, and that it stays so.
    let key = KeyEvent::new(KeyCode::Down, KeyModifiers::ALT);
    p.app.handle_key(key, p.now);
    let first = p.screen();
    assert_eq!(p.page().at, Spot::Message(1));
    let top: Vec<&str> = first.lines().skip(2).take(3).collect();
    assert!(top.concat().contains("Since yesterday"), "{first}");
    assert!(top.concat().contains("Delivery day"), "{first}");
    assert!(!first.contains("What you asked for"), "{first}");
    assert_eq!(p.screen(), first);
}

#[test]
fn a_small_window_shows_the_same_when_it_is_drawn_again() {
    for height in 9..26 {
        let mut p = Page_::open(&setup::open_list(), (50, height));
        for code in [KeyCode::Down, KeyCode::Up] {
            for _ in 0..4 {
                p.app
                    .handle_key(KeyEvent::new(code, KeyModifiers::ALT), p.now);
                let first = p.screen();
                assert_eq!(p.screen(), first, "{height} rows");
            }
        }
    }
}

#[test]
fn a_jump_away_from_a_prompt_and_back_allows_nothing() {
    let mut f = asked::able();
    asked::at_prompts(&mut f, "images", &["p1"]);
    let mut p = asked::page_of(f, (104, 40));
    p.read_prompt(asked::install("p1"));
    let key = Key::Prompt("s-images".into(), "p1".into());
    p.key(KeyCode::Down);
    assert_eq!(p.page().at, Spot::Choice(key.clone(), 1));
    assert!(!matches!(jump(&mut p, KeyCode::Down), Spot::Choice(..)));
    jump(&mut p, KeyCode::Up);
    assert!(!matches!(p.page().at, Spot::Choice(..)));
    assert_eq!(p.key(KeyCode::Enter), Action::None);
}
