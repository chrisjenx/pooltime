//! A question answered on its page in the browser, as the list's page shows it, and what that page hears
//! of an answer given here.

use super::asked::{able, at_dialog, colour, goes_on, page_of};
use super::*;
use crate::fleet::dialog::DialogAnswer;

const ASKS: &str = "Show the delivery day in the cart like this?";
const COLOUR: &str = "Which colour for the sale banner?";

/// An answer to question 1 of the list, sent in the browser.
fn to_list(picked: Option<usize>, words: Option<&str>) -> FromWeb {
    FromWeb {
        id: "w1".into(),
        list: Some("l1".into()),
        key: Key::Asked(1),
        picked,
        words: words.map(str::to_owned),
        reply: None,
        questions: Vec::new(),
    }
}

/// `Green` to the dialog of `sale`, sent in the browser.
fn to_dialog() -> FromWeb {
    FromWeb {
        list: None,
        key: Key::Dialog("s-sale".into(), "d1".into()),
        reply: Some(Reply {
            session: "s-sale".into(),
            dialog: "d1".into(),
            way: Way::Dialog,
            send_id: "w1".into(),
            answers: vec![DialogAnswer {
                question: COLOUR.into(),
                picked: vec!["Green".into()],
                words: None,
                note: None,
            }],
            shown: Vec::new(),
            text: "Green".into(),
        }),
        questions: vec![colour()],
        ..to_list(None, None)
    }
}

fn answered(rev: u64) -> Value {
    let mut l = day();
    l["rev"] = json!(rev);
    l["questions"]["Q1"]["answer"] = json!({"picked": 1, "at": NOW, "source": "pressed"});
    l
}

#[test]
fn a_question_answered_in_the_browser_shows_its_answer_from_the_press_on() {
    let mut p = Page_::open(&day(), (104, 60));
    assert_eq!(p.page().open_question(), Some(&Key::Asked(1)));
    p.app.web_goes(to_list(Some(1), None));
    p.has(&format!("✓ {ASKS}  Yes"));
    p.has("on its way");
    assert_eq!(p.page().open_question(), None);
    // No second answer here meanwhile, and none that the view would send or speak of as its own.
    p.app.lists.page.as_mut().unwrap().at = Spot::Question(Key::Asked(1));
    p.key(KeyCode::Enter);
    assert_eq!(p.page().open_question(), None);
    assert!(p.app.answers_due(p.now, true, true).is_empty());
    assert!(p.app.answers_unsent().is_empty() && p.app.answered_here().is_empty());

    p.app
        .web_arrived("Shop", Some(to_list(Some(1), None)), 6, p.now);
    p.has(&format!("✓ {ASKS}  Yes"));
    assert!(
        p.app.answered_here().is_empty(),
        "nor while the list is read"
    );
    p.come(&answered(6));
    p.has(&format!("✓ {ASKS}  Yes"));
    p.has("sent to the assistant · not read yet");
    assert!(p.app.lists.held.is_empty());
}

#[test]
fn what_was_being_written_here_goes_on_when_the_browser_answers() {
    let mut p = Page_::open(&day(), (104, 60));
    p.app.lists.page.as_mut().unwrap().at = Spot::Choice(Key::Asked(1), 4);
    p.write("Only on pho");
    p.app.web_goes(to_list(None, Some("In green")));
    p.has(&format!("✓ {ASKS}  In green"));
    p.write("nes");
    assert_eq!(p.page().words.field.text, "Only on phones");
    // An `enter` that was meant for the question sends none of it.
    p.app.lists.page.as_mut().unwrap().moved = Some(p.now);
    assert_eq!(p.quick(KeyCode::Enter), Action::None);
    assert_eq!(p.page().words.field.text, "Only on phones");
}

#[test]
fn an_answer_from_the_browser_that_is_not_taken_leaves_the_question_waiting() {
    let mut p = Page_::open(&day(), (104, 60));
    let waits = |p: &Page_| p.app.waits(&Key::Asked(1));
    p.app.web_goes(to_list(Some(1), None));
    assert!(!waits(&p));
    p.app.web_back(&to_list(Some(1), None));
    assert!(waits(&p) && p.app.lists.held.is_empty());
    p.hasnt(&format!("✓ {ASKS}"));
    // One that was given here at the same moment is the view's to send.
    p.app.lists.page.as_mut().unwrap().at = Spot::Question(Key::Asked(1));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    p.app.web_goes(to_list(Some(1), None));
    p.app.web_back(&to_list(Some(1), None));
    assert_eq!(p.app.answers_due(p.now, false, false)[0].picked, Some(2));
}

#[test]
fn a_dialog_answered_in_the_browser_shows_its_answer() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", COLOUR, 5 * MINUTE);
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour()]);
    p.app.web_goes(to_dialog());
    p.has(&format!("✓ {COLOUR}  Green"));
    p.has("on its way");
    p.app.web_arrived("sale", Some(to_dialog()), 0, p.now);
    // The fleet's list still has it for a moment.
    p.app.set_snapshot(f.clone());
    p.has(&format!("✓ {COLOUR}  Green"));
    p.hasnt("to answer");
    goes_on(&mut f, "sale");
    p.app.set_snapshot(f);
    p.has(&format!("✓ {COLOUR}  Green"));
    p.hasnt("no longer waits");
}

/// It can't be handed over: the view says so, and takes it back if nobody can have it.
#[test]
fn an_answer_from_the_browser_that_waits_can_be_taken_back_here() {
    let mut p = Page_::open(&day(), (104, 60));
    p.app
        .web_goes(to_list(None, Some("Yes — in green\n[Image #1]")));
    p.app.web_waits("w1", true);
    p.has("waits for");
    p.app.lists.page.as_mut().unwrap().at = Spot::Question(Key::Asked(1));
    p.has("enter changes your answer");
    assert!(p.app.answers_due(p.now + 2 * AGAIN, true, true).is_empty());
    p.app.web_again("w1");
    p.has("on its way");
    p.app.web_waits("w1", false);
    p.has("not confirmed yet, tried again");
    p.app.lists.page.as_mut().unwrap().at = Spot::Question(Key::Asked(1));
    p.key(KeyCode::Enter);
    assert_eq!(p.page().open_question(), None);
    // The note says no more than the row.
    p.hasnt("the assistant has your answer");
    p.hasnt("enter again");
    p.has("it may be there already, and is tried again");

    p.app.web_waits("w1", true);
    p.key(KeyCode::Enter);
    assert_eq!(p.page().open_question(), Some(&Key::Asked(1)));
    assert!(p.app.lists.held.is_empty());
    assert_eq!(p.page().words.own[&Key::Asked(1)].text, "Yes — in green");
    // What its page says of it then changes nothing.
    p.app.web_waits("w1", true);
    p.app.web_back(&to_list(None, None));
    assert_eq!(p.page().open_question(), Some(&Key::Asked(1)));
}

/// The id that a dialog has until its call is written is another one later.
#[test]
fn a_dialog_that_goes_by_another_id_by_now_is_the_same() {
    for back in [true, false] {
        let mut f = able();
        at_dialog(&mut f, "sale", "unwritten:1", COLOUR, 5 * MINUTE);
        let mut p = page_of(f.clone(), (104, 52));
        p.read(vec![colour()]);
        let mut a = to_dialog();
        a.key = Key::Dialog("s-sale".into(), "unwritten:1".into());
        p.app.web_goes(a.clone());
        at_dialog(&mut f, "sale", "d1", COLOUR, 5 * MINUTE);
        p.app.set_snapshot(f);
        p.has(&format!("✓ {COLOUR}  Green"));
        assert!(p.app.answered_here().is_empty());
        match back {
            true => p.app.web_back(&a),
            false => p.app.web_arrived("sale", Some(a), 0, p.now),
        }
        assert!(p.app.lists.held.is_empty());
        let waits = p.app.waits(&Key::Dialog("s-sale".into(), "d1".into()));
        assert_eq!(waits, back);
    }
}

#[test]
fn without_the_page_the_view_says_who_has_the_answer() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", COLOUR, 5 * MINUTE);
    let mut p = page_of(f.clone(), (104, 52));
    p.app.leave_page();
    // It is on its way, and not to be given twice.
    let key = to_dialog().key;
    p.app.web_goes(to_dialog());
    assert!(!p.app.waits(&key));
    p.app.web_back(&to_dialog());
    assert!(p.app.waits(&key));
    p.app.web_goes(to_dialog());
    p.app.web_arrived("sale", Some(to_dialog()), 0, p.now);
    p.has("sale has your answer");
    // And a page that is opened now doesn't ask it again.
    let own = p.app.snap.sessions[0].clone();
    p.app.open_page(&own);
    let mut l = day();
    l["questions"] = json!({});
    p.come(&l);
    p.hasnt(COLOUR);

    // One on a list: whether its assistant still waits is asked for at once.
    let mut p = Page_::open(&day(), (104, 60));
    p.app.leave_page();
    p.app.snap.server_capabilities = vec!["lists".into()];
    assert_eq!(p.app.lists_wanted(p.now), Some(Want::Heads));
    p.app.lists.flying = false;
    assert_eq!(p.app.lists_wanted(p.now), None);
    p.app.web_goes(to_list(Some(1), None));
    p.app
        .web_arrived("Shop", Some(to_list(Some(1), None)), 6, p.now);
    assert_eq!(p.app.lists_wanted(p.now), Some(Want::Heads));
    assert!(p.app.lists.held.is_empty());
}

#[test]
fn the_browser_hears_what_was_answered_here() {
    let mut p = Page_::open(&day(), (104, 60));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let here = |key: Key, list: Option<&str>, said: &str, arrived: bool| Here {
        list: list.map(str::to_owned),
        key,
        said: said.into(),
        arrived,
    };
    let one = here(Key::Asked(1), Some("l1"), "Yes", false);
    assert_eq!(p.app.answered_here(), std::slice::from_ref(&one));
    assert!(one.is(Some("l1"), &Key::Asked(1)) && !one.is(Some("l2"), &Key::Asked(1)));
    // Until the list has it.
    let sent = p.app.answers_due(p.now, false, false).remove(0);
    p.app.answer_sent(&sent, Ok(6), p.now);
    assert_eq!(
        p.app.answered_here(),
        [Here {
            arrived: true,
            ..one
        }]
    );
    p.come(&answered(6));
    assert!(p.app.answered_here().is_empty());

    let mut f = able();
    at_dialog(&mut f, "sale", "d1", COLOUR, 5 * MINUTE);
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    let key = Key::Dialog("s-sale".into(), "d1".into());
    let one = here(key, None, "Green", false);
    assert_eq!(p.app.answered_here(), std::slice::from_ref(&one));
    // Until the fleet has it.
    let sent = p.app.answers_due(p.now, false, false).remove(0);
    p.app.answer_sent(&sent, Ok(0), p.now);
    p.app.set_snapshot(f.clone());
    assert_eq!(
        p.app.answered_here(),
        [Here {
            arrived: true,
            ..one
        }]
    );
    goes_on(&mut f, "sale");
    p.app.set_snapshot(f);
    assert!(p.app.answered_here().is_empty());
}

/// What a page in the browser goes on to: what stands under "Needs you", as it stands there.
#[test]
fn a_page_in_the_browser_is_told_what_waits_here_in_its_order() {
    let mut p = Page_::open(&day(), (104, 60));
    let (list, all) = p.app.waiting_here().expect("a page is open");
    assert_eq!(list, "l1");
    let questions: Vec<&Key> = (all.iter()).filter_map(|w| w.key.as_ref()).collect();
    let rows: Vec<Key> = p.page().rows.iter().map(|r| r.key.clone()).collect();
    assert_eq!(questions, rows.iter().collect::<Vec<_>>());
    // What only the view can answer is named, and never opened in the browser.
    let theirs: Vec<&str> = (all.iter().filter(|w| w.of.is_none()))
        .map(|w| w.title.as_str())
        .collect();
    assert!(!theirs.is_empty(), "{all:?}");
    // One with its answer on the way waits no more.
    p.app.web_goes(to_list(Some(1), None));
    let (_, all) = p.app.waiting_here().expect("a page is open");
    assert!(all.iter().all(|w| w.key != Some(Key::Asked(1))));
}
