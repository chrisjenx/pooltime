//! An answer goes with its `enter`, without a wait. What can't be undone takes a second one.

use super::leaves::{with, yes};
use super::*;

const ORDERS: &str = "Delete the 340 test orders from last spring?";
const SURE_OF_IT: &str =
    "can't be undone: enter once more to answer “Delete the 340 orders for good”";

/// The page at the question whose answer can't be undone, which is open. `its` goes into it.
fn for_good(its: Value, size: (u16, u16)) -> Page_ {
    let mut l = day();
    let q = l["questions"]["Q4"].as_object_mut().unwrap();
    q.extend(its.as_object().unwrap().clone());
    let mut p = Page_::open(&l, size);
    p.quick(KeyCode::Esc);
    at_spot(&mut p, Spot::Question(Key::Asked(4)));
    p.key(KeyCode::Enter);
    p.has(&format!("? {ORDERS}   can't be undone"));
    p
}

/// What goes, also what waits whether its `enter` was held down.
fn sent(p: &mut Page_) -> Vec<Send> {
    p.now += REPEATS;
    p.app.answers_due(p.now, false, false)
}

#[test]
fn what_can_not_be_undone_takes_a_second_enter() {
    let mut p = for_good(json!({}), (104, 52));
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty(), "nothing is picked");
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    assert!(sent(&mut p).is_empty());
    p.has(SURE_OF_IT);
    p.has("esc: don't send it");
    p.has("\n     Not sent yet, as it can't be undone: enter once more sends it.");
    p.key(KeyCode::Enter);
    let s = sent(&mut p).remove(0);
    assert_eq!((&s.key, s.picked), (&Key::Asked(4), Some(1)));
    p.has(&format!("❯✓ {ORDERS}"));
    p.hasnt("can't be undone: enter");
}

/// Each other key takes the first `enter` back, and is not lost.
#[test]
fn another_key_takes_the_first_enter_back() {
    let on = |n| Spot::Choice(Key::Asked(4), n);
    for (code, at) in [
        (KeyCode::Esc, on(1)),
        (KeyCode::Left, on(1)),
        (KeyCode::Down, on(2)),
        (KeyCode::Char('2'), on(2)),
    ] {
        let mut p = for_good(json!({}), (104, 52));
        p.key(KeyCode::Char('1'));
        p.key(KeyCode::Enter);
        p.has(SURE_OF_IT);
        p.key(code);
        p.hasnt(SURE_OF_IT);
        assert_eq!(p.page().at, at, "{code:?}");
        // Back on it, it takes two again.
        at_spot(&mut p, on(1));
        p.key(KeyCode::Enter);
        assert!(sent(&mut p).is_empty(), "{code:?}");
        p.has(SURE_OF_IT);
    }
    let mut p = for_good(json!({}), (104, 52));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.ctrl('c');
    p.hasnt(SURE_OF_IT);
}

#[test]
fn a_click_elsewhere_takes_it_back_too() {
    let mut p = for_good(json!({}), (104, 52));
    let click = |p: &mut Page_, spot: Spot| {
        p.now += Duration::from_secs(2);
        let kind = MouseEventKind::Down(MouseButton::Left);
        p.app.page_mouse(kind, Some(spot), p.now);
        p.screen();
    };
    let on = Spot::Choice(Key::Asked(4), 1);
    click(&mut p, on.clone());
    p.has("can't be undone: click once more to answer “Delete the 340");
    p.has("Not sent yet, as it can't be undone: click once more to send it.");
    click(&mut p, Spot::Fold(Fold::Queued));
    p.hasnt("click once more");
    click(&mut p, on.clone());
    assert!(sent(&mut p).is_empty());
    click(&mut p, on.clone());
    assert_eq!(sent(&mut p).len(), 1);
    // A click may be meant only for the window.
    let mut p = for_good(json!({}), (104, 52));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    click(&mut p, on);
    assert!(sent(&mut p).is_empty());
}

/// However long it is held down.
#[test]
fn a_held_down_enter_is_one() {
    let mut p = for_good(json!({}), (104, 52));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.now += Duration::from_millis(660);
    for _ in 0..90 {
        p.quick(KeyCode::Enter);
        p.now += Duration::from_millis(33);
    }
    assert!(sent(&mut p).is_empty());
    p.key(KeyCode::Enter);
    assert_eq!(sent(&mut p).len(), 1);

    // A keyboard that is slow to begin: its first repeat looks like a second press, until the next one.
    for first in [710, 1020, 1800] {
        let mut p = for_good(json!({}), (104, 52));
        p.key(KeyCode::Char('1'));
        p.key(KeyCode::Enter);
        p.now += Duration::from_millis(first);
        for every in [90, 33, 400] {
            for _ in 0..30 {
                p.quick(KeyCode::Enter);
                assert!(p.app.answers_due(p.now, false, false).is_empty(), "{first}");
                p.now += Duration::from_millis(every);
            }
        }
        assert!(sent(&mut p).is_empty(), "{first}");
        p.has(SURE_OF_IT);
        p.key(KeyCode::Enter);
        assert_eq!(sent(&mut p).len(), 1);
    }
    // Their own words are back where they were.
    let mut p = for_good(json!({}), (104, 52));
    p.key(KeyCode::Char('3'));
    p.write("all of them");
    p.key(KeyCode::Enter);
    p.key(KeyCode::Enter);
    p.now += Duration::from_millis(90);
    p.quick(KeyCode::Enter);
    p.has("3 ✎ all of them");
    assert!(sent(&mut p).is_empty());
    // With a draft in the field too, which doesn't go either.
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('4'));
    p.write("not now");
    p.app.lists.page.as_mut().unwrap().words.field.insert('x');
    p.key(KeyCode::Enter);
    assert_eq!(p.app.lists.held.len(), 1);
    p.now += Duration::from_millis(400);
    for _ in 0..20 {
        assert_eq!(p.quick(KeyCode::Enter), Action::None);
        p.now += Duration::from_millis(33);
    }
    assert_eq!(p.page().words.field.text, "x");

    // Nor does it open what it just answered again.
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.now += Duration::from_millis(400);
    for _ in 0..90 {
        p.quick(KeyCode::Enter);
        p.now += Duration::from_millis(33);
    }
    assert_eq!(p.app.lists.held.len(), 1);
    assert_eq!(p.page().open_question(), Some(&Key::Asked(2)));
}

/// What is typed between two of them makes the second one their own, however fast they are.
#[test]
fn words_typed_right_after_an_answer_go() {
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    for c in "the day too".chars() {
        p.now += Duration::from_millis(5);
        p.quick(KeyCode::Char(c));
    }
    p.now += Duration::from_millis(5);
    let Action::Page(Do::Say { text, .. }) = p.quick(KeyCode::Enter) else {
        panic!("it was not sent");
    };
    assert_eq!(text, "the day too");
}

/// Who presses again and again, but doesn't hold it down, gets there.
#[test]
fn a_second_enter_that_came_too_soon_asks_on() {
    let mut p = for_good(json!({}), (104, 52));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.now += Duration::from_millis(600);
    p.quick(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    p.now += Duration::from_millis(600);
    p.quick(KeyCode::Enter);
    assert_eq!(sent(&mut p).len(), 1);
}

/// The screen came late: an `enter` from before they could see that it asks is no second one.
#[test]
fn it_counts_from_when_it_was_on_the_screen() {
    let mut p = for_good(json!({}), (104, 52));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.now += Duration::from_secs(3);
    p.app.page_shown(p.now);
    p.quick(KeyCode::Enter);
    assert!(sent(&mut p).is_empty());
    p.app.page_shown(p.now);
    p.key(KeyCode::Enter);
    assert_eq!(sent(&mut p).len(), 1);
}

/// What is known to let nothing happen goes with one `enter`; own words could be a yes.
#[test]
fn only_a_yes_takes_two() {
    let mut p = for_good(json!({"yes": 1}), (104, 52));
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    assert_eq!(sent(&mut p)[0].picked, Some(2));
    let mut p = for_good(json!({"yes": 1}), (104, 52));
    p.key(KeyCode::Char('3'));
    p.write("only those of may");
    p.key(KeyCode::Enter);
    p.has("enter once more to answer “only those of may”");
    p.has("✎ only those of may\n     Not sent yet, as it can't be undone");
    assert!(sent(&mut p).is_empty());
    // A new line isn't `enter`, and makes them others.
    let line = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
    p.now += Duration::from_secs(2);
    p.app.page_key(line, p.now);
    p.key(KeyCode::Enter);
    assert!(sent(&mut p).is_empty());
    p.key(KeyCode::Backspace);
    // Other words are another answer.
    p.write(" please");
    p.key(KeyCode::Enter);
    assert!(sent(&mut p).is_empty());
    p.key(KeyCode::Enter);
    let words = sent(&mut p).remove(0).words;
    assert_eq!(words.as_deref(), Some("only those of may please"));
}

/// Only this screen asks twice, the server can't: neither a paste nor what looks like one gets past that.
#[test]
fn nothing_pasted_is_the_second_enter() {
    let text = "the 340 orders\n\nall of them\n\n";
    // On the choice itself, and after the first `enter`.
    for first in [false, true] {
        let mut p = for_good(json!({}), (104, 52));
        p.key(KeyCode::Char('1'));
        if first {
            p.key(KeyCode::Enter);
            p.has(SURE_OF_IT);
        }
        p.app.page_paste(text, p.now);
        p.screen();
        p.hasnt(SURE_OF_IT);
        assert!(sent(&mut p).is_empty());
        // What it may have left in the field is no yes to the question.
        p.key(KeyCode::Enter);
        assert!(sent(&mut p).is_empty());
    }
    // Into their own words: each paste makes them another answer.
    let mut p = for_good(json!({}), (104, 52));
    p.key(KeyCode::Char('3'));
    p.app.page_paste(text, p.now);
    p.key(KeyCode::Enter);
    p.has("Not sent yet, as it can't be undone");
    assert!(sent(&mut p).is_empty());
    p.app.page_paste(text, p.now);
    p.key(KeyCode::Enter);
    assert!(sent(&mut p).is_empty());
    p.key(KeyCode::Enter);
    assert_eq!(sent(&mut p).len(), 1);

    // A terminal that doesn't mark a paste types it, line ends too, all at once.
    for start in ["1", "3"] {
        let mut p = for_good(json!({}), (104, 52));
        for c in format!("{start}yes\n\nyes\n\n\n1\n\n").chars() {
            p.quick(match c {
                '\n' => KeyCode::Enter,
                c => KeyCode::Char(c),
            });
            p.now += Duration::from_millis(5);
        }
        assert!(sent(&mut p).is_empty(), "{start}");
    }
}

/// It asks something else since the first `enter`: that one was to what it was.
#[test]
fn a_question_that_changed_meanwhile_takes_two_again() {
    let mut p = for_good(json!({}), (104, 52));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let mut l = day();
    l["rev"] = json!(6);
    l["questions"]["Q4"]["detail"] = json!("Now it is 3,400 orders.");
    p.come(&l);
    p.key(KeyCode::Enter);
    assert!(sent(&mut p).is_empty());
    // It is over: nothing is said of it any more.
    l["rev"] = json!(7);
    l["questions"]["Q4"]["settled_at"] = json!(NOW);
    l["questions"]["Q4"]["settled"] = json!("they are gone already");
    p.come(&l);
    p.hasnt(SURE_OF_IT);
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
}

/// Given for good it can't be changed, also before the assistant has read it.
#[test]
fn an_answer_for_good_is_not_changed() {
    let mut l = day();
    (l["rev"], l["questions"]["Q4"]["answer"]) = (json!(6), yes(NOW));
    let mut p = Page_::open(&l, (104, 52));
    p.quick(KeyCode::Esc);
    at_spot(&mut p, Spot::Question(Key::Asked(4)));
    assert!(!p.says().contains("changes"), "{}", p.says());
    p.key(KeyCode::Enter);
    assert_eq!(p.page().open_question(), None);
    p.has("write below what is different");
}

/// The assistant read the first answer before the second got there.
#[test]
fn a_change_that_comes_too_late_says_so_and_keeps_the_words() {
    let read = || -> anyhow::Error {
        retry::Refused {
            status: reqwest::StatusCode::BAD_REQUEST,
            retry_after: None,
            message: "Q1 was read".into(),
            code: Some("read".into()),
        }
        .into()
    };
    let mut p = Page_::open(&with(6, json!({"answer": yes(NOW)})), (104, 60));
    p.quick(KeyCode::Esc);
    at_spot(&mut p, Spot::Question(Key::Asked(1)));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('4'));
    p.write("only on phones");
    p.key(KeyCode::Enter);
    let s = sent(&mut p).remove(0);
    p.app.answer_sent(&s, Err(read()), p.now);
    p.has("It has read your answer already: say below what is different.");
    assert_eq!(p.page().words.field.text, "only on phones");
    // It is on its way for now: nothing says that it was read.
    let mut p = Page_::open(&day(), (104, 60));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    sent(&mut p);
    p.key(KeyCode::Enter);
    p.has("it is on its way");
}

/// What is pressed next isn't for the question that opened by itself.
#[test]
fn the_cursor_stays_on_the_answer() {
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    assert_eq!(p.page().at, Spot::Question(Key::Asked(1)));
    assert_eq!(p.page().open_question(), Some(&Key::Asked(2)));
    p.has("❯✓ Show the delivery day in the cart like this?");
    p.size = (140, 52);
    assert!(p.says().starts_with(
        "enter on your answer changes it, until the assistant has read it · ↓ the next question"
    ));
    p.key(KeyCode::Down);
    assert_ne!(p.page().at, Spot::Choice(Key::Asked(2), 1));
}

/// Under its title a question has only one line that begins with a number, and says once what can't be undone.
#[test]
fn what_the_yes_is_to_is_said_without_a_number_before_it() {
    let mut p = for_good(
        json!({"yes": 1, "areas": {"irreversible": "ask"}}),
        (104, 52),
    );
    p.hasnt("you also say yes");
    p.hasnt("Can't be undone");
    let its = json!({"yes": 1, "areas": {"irreversible": "ask", "look": "some"}});
    let mut p = for_good(its, (104, 52));
    p.has("   With 1 you also say yes to: Visible changes\n");
}
