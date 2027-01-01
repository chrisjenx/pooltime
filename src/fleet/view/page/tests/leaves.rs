//! What becomes of a question's row after the answer: it says who has it, and leaves by itself once
//! nothing is left to do for the owner, while the page stays open.

use super::asked::{able, at_dialog, at_prompts, colour, goes_on, install, of, page_of};
use super::*;
use crate::fleet::view::allow::Outcome;

const ASKS: &str = "Show the delivery day in the cart like this?";

/// The list of the day at `rev`, with `its` in question 1.
fn with(rev: u64, its: Value) -> Value {
    let mut l = day();
    l["rev"] = json!(rev);
    let q = l["questions"]["Q1"].as_object_mut().unwrap();
    q.extend(its.as_object().unwrap().clone());
    l
}

fn yes(at: u64) -> Value {
    json!({"picked": 1, "at": at, "source": "pressed"})
}

impl Page_ {
    /// So much time goes by, without a key.
    fn wait(&mut self, t: Duration) {
        self.app.answers_leave(self.now);
        self.now += t;
        self.app.answers_leave(self.now);
        self.screen();
    }

    fn has_row(&self, key: &Key) -> bool {
        self.page().rows.iter().any(|r| r.key == *key)
    }
}

#[test]
fn an_answer_says_that_it_waits_and_leaves_once_it_is_read() {
    let mut p = Page_::open(&day(), (104, 60));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let sent = p.app.answers_due(p.now + HOLD, false, false).remove(0);
    p.app.answer_sent(&sent, Ok(6), p.now);
    p.come(&with(6, json!({"answer": yes(NOW)})));
    p.has(&format!("✓ {ASKS}  Yes"));
    p.has("waits for the assistant\n");
    // Nobody reads it: it stays, and says since when.
    p.come(&with(7, json!({"answer": yes(NOW - 12 * MINUTE)})));
    p.wait(Duration::from_secs(3600));
    p.has("waits for the assistant, 12m\n");
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Up);
    p.has("waits for the assistant · enter to change it");
    assert!(p.says().starts_with("enter to change your answer"));

    let read = with(8, json!({"answer": yes(NOW), "taken_at": NOW}));
    p.come(&read);
    p.has("the assistant has read it");
    p.wait(LEAVES - Duration::from_millis(1));
    p.has(ASKS);
    p.wait(LEAVES);
    p.hasnt(ASKS);
    // The cursor was on it: `enter` does nothing to what stands there now, and ↓ goes there.
    assert_eq!(p.quick(KeyCode::Enter), Action::None);
    assert!(p.app.lists.held.is_empty() && p.page().open.is_none());
    assert_eq!(p.quick(KeyCode::Right), Action::None);
    p.quick(KeyCode::Down);
    assert_eq!(p.page().at, Spot::Question(Key::Asked(2)));
    // Nor does it come back.
    p.come(&read);
    p.hasnt(ASKS);
    p.has("Delivery day in the cart             the line is built");
}

/// Left and opened again before the assistant read it: it isn't lost, and can still be changed.
#[test]
fn an_answer_that_nobody_read_is_there_when_the_page_is_opened_again() {
    for running in ["on", "paused", "off"] {
        let mut l = with(6, json!({"answer": yes(NOW - 12 * MINUTE)}));
        l["about"]["running"] = json!(running);
        let mut p = Page_::open(&l, (104, 60));
        p.has(&format!("✓ {ASKS}"));
        p.has("waits for the assistant, 12m");
        p.has("7 to answer");
        assert_ne!(p.page().open_question(), Some(&Key::Asked(1)));
        p.app.lists.page.as_mut().unwrap().at = Spot::Question(Key::Asked(1));
        p.key(KeyCode::Enter);
        assert_eq!(p.page().open_question(), Some(&Key::Asked(1)));
    }
    let l = with(6, json!({"answer": yes(NOW), "taken_at": NOW}));
    Page_::open(&l, (104, 60)).hasnt(ASKS);
}

/// It stands open here and is answered on the phone or the web page: that shows at once, before the
/// assistant has read it, and can be changed here as well.
#[test]
fn one_that_is_answered_elsewhere_shows_the_answer_at_once() {
    let mut p = Page_::open(&day(), (104, 60));
    p.key(KeyCode::Char('3'));
    p.come(&with(6, json!({"answer": yes(NOW)})));
    assert_eq!(p.page().open_question(), None);
    p.has(&format!("❯✓ {ASKS}  Yes"));
    p.has("waits for the assistant · enter to change it");
    // Opened to change it, it stays open whatever else comes.
    p.key(KeyCode::Enter);
    assert_eq!(p.page().open_question(), Some(&Key::Asked(1)));
    p.come(&with(7, json!({"answer": yes(NOW)})));
    assert_eq!(p.page().open_question(), Some(&Key::Asked(1)));
    p.come(&with(8, json!({"answer": yes(NOW), "taken_at": NOW})));
    assert_eq!(p.page().open_question(), None);
}

/// What they were writing there when the answer came from elsewhere is in the field, all of it, and an
/// `enter` that was meant for the question doesn't send it.
#[test]
fn what_was_being_written_is_not_lost_when_the_answer_comes_from_elsewhere() {
    for (before, its) in [
        ("", json!({"answer": yes(NOW)})),
        ("my wish", json!({"answer": yes(NOW)})),
        ("", json!({"answer": yes(NOW), "taken_at": NOW})),
        (
            "my wish",
            json!({"settled_at": NOW, "settled": "not needed"}),
        ),
    ] {
        let mut p = Page_::open(&day(), (104, 60));
        p.write(before);
        p.app.lists.page.as_mut().unwrap().at = Spot::Choice(Key::Asked(1), 4);
        p.write("Only on pho");
        p.come(&with(6, its.clone()));
        assert_eq!(p.page().open_question(), None);
        p.has("That question is over: what you wrote is in the field.");
        // The page takes the clock for it.
        assert!(p.page().moved.is_some(), "{its}");
        p.app.lists.page.as_mut().unwrap().moved = Some(p.now);
        assert_eq!(p.quick(KeyCode::Enter), Action::None, "{its}");
        let all = [before, "Only on pho"].map(str::to_owned);
        let field = p.page().words.field.text.clone();
        assert!(all.iter().all(|t| field.contains(t)), "{its}: {field}");
    }
}

/// The same while they look at what the assistant decides: it isn't open again when they come back.
#[test]
fn one_that_is_answered_elsewhere_does_not_come_back_open() {
    for inside in [None, Some(Open::Levels(Area::Merge)), Some(Open::Rule(1))] {
        let mut p = Page_::open(&day(), (104, 60));
        assert_eq!(p.page().open_question(), Some(&Key::Asked(1)));
        p.app.do_levels(Spot::Decides, p.now);
        assert!(p.page().behind.is_some());
        p.app.lists.page.as_mut().unwrap().open = inside.clone();
        p.come(&with(6, json!({"answer": yes(NOW)})));
        for _ in 0..4 {
            if p.page().behind.is_some() {
                p.key(KeyCode::Esc);
            }
        }
        assert!(p.page().behind.is_none());
        assert_eq!(p.page().open_question(), None, "{inside:?}");
        p.has("waits for the assistant");
    }
}

/// However narrow the window: what was asked can be told, and that the answer waits.
#[test]
fn the_question_can_be_told_in_a_narrow_window() {
    for (width, there, here) in [
        (50, "not read, 12m", "enter to change it"),
        (80, "waits for the assistant, 12m", "enter to change it"),
        (
            104,
            "waits for the assistant, 12m",
            "waits for the assistant · enter to change it",
        ),
    ] {
        let answered = json!({"answer": yes(NOW - 12 * MINUTE)});
        let mut p = Page_::open(&with(6, answered), (width, 40));
        for says in [there, here] {
            let screen = p.screen();
            let row = screen
                .lines()
                .find(|l| l.contains("✓ Show the delivery day"));
            assert!(row.is_some_and(|r| r.ends_with(says)), "{width}\n{screen}");
            p.app.lists.page.as_mut().unwrap().at = Spot::Question(Key::Asked(1));
        }
    }
}

/// An answer that waits for the assistant is nothing that waits for the owner.
#[test]
fn with_only_an_unread_answer_nothing_waits() {
    let mut l = with(6, json!({"answer": yes(NOW)}));
    let q = l["questions"].as_object_mut().unwrap();
    q.retain(|k, _| k == "Q1");
    let mut p = page_of(able(), (104, 60));
    p.app.lists.page = None;
    let own = p.app.snap.sessions[0].clone();
    assert!(p.app.open_page(&own));
    p.come(&l);
    assert!(p.page().quiet);
    p.has("Gift wrapping");
}

/// How a question ended without the owner is news to them.
#[test]
fn one_that_ended_without_them_stays_until_they_leave() {
    let mut p = Page_::open(&day(), (104, 60));
    p.come(&with(
        6,
        json!({"settled_at": NOW, "settled": "not needed"}),
    ));
    p.wait(LEAVES * 9);
    p.has("no longer needed: not needed");
}

/// Their own words are a message too: in one place at a time, and never in none.
#[test]
fn own_words_stand_in_one_place_until_they_are_sorted() {
    let words = "only on sundays";
    let once = |p: &mut Page_| {
        let screen = p.screen();
        assert_eq!(screen.matches(words).count(), 1, "{screen}");
    };
    let list = |rev: u64, taken: bool, sorted: bool| {
        let answer = json!({"message": 2, "at": NOW, "source": "pressed"});
        let mut l = with(rev, json!({"answer": answer}));
        if taken {
            l["questions"]["Q1"]["taken_at"] = json!(NOW);
        }
        l["messages"]["M2"] = json!({"text": words, "at": NOW, "source": "pressed", "to": 1});
        if sorted {
            l["messages"]["M2"]["sorted_at"] = json!(NOW);
        }
        l
    };
    let mut p = Page_::open(&day(), (104, 60));
    p.come(&list(6, false, false));
    once(&mut p);
    p.hasnt("Just now");
    p.come(&list(7, true, false));
    once(&mut p);
    p.hasnt("Just now");
    p.wait(LEAVES);
    once(&mut p);
    p.has(&format!(
        "Just now\n   {ASKS} “{words}”\n     ✻ being sorted"
    ));
    p.come(&list(8, true, true));
    p.hasnt(words);
}

/// What sessions asked leaves as well, once they have the answer or go on.
#[test]
fn a_sessions_question_leaves_once_that_has_the_answer() {
    let dialog = || {
        let mut f = able();
        at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
        let mut p = page_of(f.clone(), (104, 60));
        p.read(vec![colour()]);
        (p, f, Key::Dialog("s-sale".into(), "d1".into()))
    };
    let (mut p, _, key) = dialog();
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let sent = p.app.answers_due(p.now + HOLD, false, false).remove(0);
    p.wait(LEAVES * 2);
    assert!(p.has_row(&key), "it is on its way");
    p.app.answer_sent(&sent, Ok(0), p.now);
    p.wait(Duration::from_secs(1));
    p.has("Which colour?");
    p.wait(LEAVES);
    assert!(!p.has_row(&key));
    assert!(p.page().words.field.is_empty());

    // Answered in the session itself. Of one that ended, or whose machine is away, nobody knows.
    for (what, leaves) in [("goes on", true), ("ended", false), ("is away", false)] {
        let (mut p, mut f, key) = dialog();
        goes_on(&mut f, "sale");
        let s = of(&mut f, "sale");
        match what {
            "ended" => s.info.state = SessionState::Failed,
            "is away" => s.offline_since = Some(NOW),
            _ => {}
        }
        p.app.set_snapshot(f);
        p.wait(LEAVES);
        assert_eq!(p.has_row(&key), !leaves, "{what}");
    }

    for (came, leaves) in [(Outcome::Taken, true), (Outcome::Late, false)] {
        let mut f = able();
        at_prompts(&mut f, "images", &["p1"]);
        let mut p = page_of(f, (104, 60));
        p.read_prompt(install("p1"));
        p.key(KeyCode::Down);
        let Action::Prompt(a, _) = p.key(KeyCode::Enter) else {
            panic!("it was not sent");
        };
        let key = Key::Prompt("s-images".into(), "p1".into());
        p.wait(LEAVES * 2);
        assert!(p.has_row(&key), "it is on its way");
        p.app.ask_answered(&a, "images", came.clone(), p.now);
        p.wait(LEAVES);
        assert_eq!(p.has_row(&key), !leaves, "{came:?}");
    }
}

/// Words that were begun there are not left without their question.
#[test]
fn a_question_with_a_draft_stays_as_long_as_that() {
    let mut p = Page_::open(&day(), (104, 60));
    p.key(KeyCode::Char('4'));
    p.write("later");
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Down);
    p.key(KeyCode::Enter);
    p.come(&with(6, json!({"answer": yes(NOW), "taken_at": NOW})));
    p.wait(LEAVES);
    assert!(p.has_row(&Key::Asked(1)));
    p.quick(KeyCode::Esc);
    p.app.page_sync();
    assert_eq!(p.page().words.field.text, "later");
    p.wait(LEAVES);
    assert!(!p.has_row(&Key::Asked(1)));
}

/// A click was meant for what stood there before the rows moved up.
#[test]
fn a_click_just_after_a_row_left_does_nothing() {
    let click = |p: &mut Page_| {
        let kind = MouseEventKind::Down(MouseButton::Left);
        let spot = Spot::Choice(Key::Asked(2), 1);
        p.app.page_mouse(kind, Some(spot), p.now);
    };
    let mut p = Page_::open(&day(), (104, 60));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.app.lists.held.clear();
    p.come(&with(6, json!({"answer": yes(NOW), "taken_at": NOW})));
    p.wait(LEAVES);
    assert_eq!(p.page().open_question(), Some(&Key::Asked(2)));
    click(&mut p);
    assert!(p.app.lists.held.is_empty());
    assert_eq!(p.says(), "not done: the rows moved, click again");
    p.now += TOO_SOON;
    click(&mut p);
    assert_eq!(p.app.lists.held.len(), 1);
}
