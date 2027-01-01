//! What is finished is closed with one key, and a step of the owner's in the middle is passed with it. Also
//! the way back, and what is missing.

use super::drawn::{drawn, list, listed, one};
use super::*;

const LIVE: &str = "Postcode check                     live since ";

fn press(a: Action) -> PressAsk {
    match a {
        Action::Page(Do::Press(ask)) => ask,
        a => panic!("nothing was asked for: {a:?}"),
    }
}

fn refused(status: u16, message: &str, code: Option<&str>) -> anyhow::Error {
    retry::Refused {
        status: reqwest::StatusCode::from_u16(status).unwrap(),
        retry_after: None,
        message: message.into(),
        code: code.map(str::to_owned),
    }
    .into()
}

/// The list of the pictures at `rev`, with request 20 as `stands` says.
fn at_rev(rev: u64, stands: Value) -> Value {
    let (mut l, _) = listed();
    l["rev"] = json!(rev);
    l["requests"]["R20"]["stands"] = stands;
    l
}

fn closed(rev: u64) -> Value {
    let mut l = at_rev(rev, json!({"state": "closed"}));
    l["requests"]["R20"]["closed_at"] = json!(NOW);
    l["requests"]["R20"]["fine"] = json!({"at": NOW});
    l
}

fn still(rev: u64) -> Value {
    let (l, _) = listed();
    at_rev(rev, l["requests"]["R20"]["stands"].clone())
}

/// The page with the cursor on the first that is finished.
fn on_it(size: (u16, u16)) -> Page_ {
    let mut p = list(size);
    p.key(KeyCode::Esc);
    at_spot(&mut p, Spot::Request(20));
    p
}

impl Page_ {
    fn goes_by(&mut self, t: Duration) {
        self.now += t;
        self.app.fine_leaves(self.now);
        self.screen();
    }

    fn came_of(&mut self, ask: &PressAsk, got: anyhow::Result<u64>) {
        self.app.pressed(ask, got, self.now);
        self.screen();
    }
}

#[test]
fn one_closes_what_is_finished_at_once() {
    let mut p = on_it((140, 60));
    p.has("✓ Finished: fine to close?  3");
    p.has("3 to close");
    assert!(p.says().starts_with(
        "1 fine, close it · 2 something is missing · → or enter opens it · opt+↑↓ next part"
    ));
    let ask = press(p.key(KeyCode::Char('1')));
    // As the list had it, whole.
    let (l, _) = listed();
    let (of, what, body) = ask.call();
    assert_eq!((of, what.as_str()), ("l1", "requests/R20/close"));
    assert_eq!(
        body,
        json!({"shown": l["requests"]["R20"]["stands"]["press"]})
    );
    p.has("❯ Postcode check                     closing…");
    p.has("✓ Finished: fine to close?  2");
    p.has("2 to close");
    assert!(p.says().starts_with(
        "enter takes it back · ↓ the next one: 1 fine, close it · 2 something is missing"
    ));
    // The same key once more is none.
    assert_eq!(p.key(KeyCode::Char('1')), Action::None);
    assert!(p.page().words.field.is_empty());

    p.came_of(&ask, Ok(6));
    p.come(&closed(6));
    // It stays in its place.
    let s = p.screen();
    let row = |t: &str| s.lines().position(|l| l.contains(t)).unwrap();
    assert!(row("closed just now") < row("Faster search"), "{s}");
    // The next one goes the same way.
    p.quick(KeyCode::Down);
    assert_eq!(p.page().at, Spot::Request(21));
    let next = press(p.quick(KeyCode::Char('1')));
    assert_eq!(next.call().1, "requests/R21/close");
    p.has("1 to close");

    // The first leaves by itself, the one under the cursor later.
    p.goes_by(Duration::from_secs(9));
    p.hasnt("Postcode check");
    p.has("❯ Faster search");
    // The cursor is on a request, wherever its row goes: what is pressed is for that.
    p.came_of(&next, Ok(7));
    p.quick(KeyCode::Down);
    assert_eq!(p.page().at, Spot::Request(22));
    press(p.quick(KeyCode::Char('1')));
    p.has("✓ Finished\n");
    p.hasnt("to close");
}

#[test]
fn enter_takes_it_back() {
    let mut p = on_it((140, 60));
    let ask = press(p.key(KeyCode::Char('1')));
    // Before it is there it is taken back as soon as it is.
    assert!(p.says().starts_with("enter takes it back"));
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("taking it back…");
    assert_eq!(p.app.presses_due(p.now), []);
    p.came_of(&ask, Ok(6));
    let back = p.app.presses_due(p.now).remove(0);
    assert_eq!(back.call().1, "requests/R20/reopen");
    assert_eq!(p.app.presses_due(p.now), []);

    let mut p = on_it((140, 60));
    let ask = press(p.key(KeyCode::Char('1')));
    p.came_of(&ask, Ok(6));
    p.come(&closed(6));
    let back = press(p.key(KeyCode::Enter));
    assert_eq!(
        back.call(),
        ("l1", "requests/R20/reopen".to_owned(), json!({}))
    );
    p.has("taking it back…");
    assert!(p.says().starts_with("it is being taken back"));
    p.came_of(&back, Ok(7));
    p.has("taking it back…");
    p.come(&still(7));
    p.goes_by(Duration::ZERO);
    p.has(LIVE);
    p.has("3 to close");
    // Nothing moved: it can be closed again at once, and the next is still the next.
    press(p.quick(KeyCode::Char('1')));
    p.quick(KeyCode::Down);
    assert_eq!(p.page().at, Spot::Request(21));
}

#[test]
fn what_the_assistant_knows_already_is_not_taken_back() {
    let mut p = on_it((140, 60));
    let ask = press(p.key(KeyCode::Char('1')));
    p.came_of(&ask, Ok(6));
    p.come(&closed(6));
    for (got, says) in [
        (
            refused(400, "the assistant knows already", Some("read")),
            "The assistant was told already that it is fine: say below what is different.",
        ),
        (
            refused(409, "R20 was closed since", None),
            "Not taken back: R20 was closed since.",
        ),
    ] {
        let back = press(p.key(KeyCode::Enter));
        p.came_of(&back, Err(got));
        p.has(says);
        p.has("closed just now");
    }
    // Under the cursor it stays for a minute, then it is over.
    p.goes_by(Duration::from_secs(50));
    p.has("closed just now");
    p.goes_by(Duration::from_secs(20));
    p.hasnt("Postcode check");
    // The cursor is on the next one, which the key that was meant for this one doesn't close.
    assert_eq!(p.page().at, Spot::Request(21));
    assert_eq!(p.quick(KeyCode::Char('1')), Action::None);
    p.has("not done: it changed just now, press again");
    press(p.key(KeyCode::Char('1')));
}

#[test]
fn one_that_is_not_closed_says_why_and_still_waits() {
    let mut p = on_it((140, 60));
    let ask = press(p.key(KeyCode::Char('1')));
    let why = "R20 isn't just what you were shown";
    p.came_of(&ask, Err(refused(409, why, None)));
    p.has("It is not closed: R20 isn't just what you were shown.");
    p.has(LIVE);
    p.has("3 to close");
    press(p.key(KeyCode::Char('1')));
    p.hasnt("It is not closed");
    // The page was left: it is said over the session list.
    let mut p = on_it((140, 60));
    let ask = press(p.key(KeyCode::Char('1')));
    p.key(KeyCode::Esc);
    assert!(!p.app.on_page());
    p.came_of(&ask, Err(refused(409, "it changed", None)));
    p.has("It is not closed: it changed.");
}

/// Nobody knows whether it arrived: it is asked again, and never said to be so or not.
#[test]
fn without_an_answer_it_is_tried_again() {
    let none = || anyhow::anyhow!("no route");
    let mut p = on_it((140, 60));
    let ask = press(p.key(KeyCode::Char('1')));
    assert_eq!(p.app.answers_unsent().len(), 1);
    p.came_of(&ask, Err(none()));
    p.has("closing… The fleet server doesn't answer: it is tried again");
    p.hasnt("not closed");
    assert_eq!(p.app.presses_due(p.now), []);
    p.goes_by(AGAIN);
    assert_eq!(p.app.presses_due(p.now), std::slice::from_ref(&ask));
    assert_eq!(p.app.presses_due(p.now), []);
    // The list has it before the answer comes.
    p.come(&closed(6));
    p.has("closing…");
    p.came_of(&ask, Ok(6));
    p.has("closed just now");
    assert!(p.app.answers_unsent().is_empty());

    // The same on the way back, where the first try did it.
    let back = press(p.key(KeyCode::Enter));
    p.came_of(&back, Err(none()));
    p.has("taking it back… The fleet server doesn't answer: it is tried again");
    p.goes_by(AGAIN);
    assert_eq!(p.app.presses_due(p.now), std::slice::from_ref(&back));
    p.come(&still(7));
    p.came_of(&back, Err(refused(400, "R20 isn't closed", None)));
    p.goes_by(Duration::ZERO);
    p.has(LIVE);
    p.has("3 to close");
    p.hasnt("Not taken back");
}

/// What they want to say may begin with a number: that is no press.
#[test]
fn words_that_begin_with_a_number_close_nothing() {
    let typed = |text: &str| {
        let mut p = on_it((140, 60));
        let mut asks = Vec::new();
        for c in text.chars() {
            if let Action::Page(Do::Press(a)) = p.quick(KeyCode::Char(c)) {
                asks.push(a);
            }
            p.now += Duration::from_millis(200);
        }
        (p, asks)
    };
    for text in [
        "1. fix the cart",
        "1 fix",
        "10 mails",
        "1st page is slow",
        "11 orders are lost",
        "12 of them",
    ] {
        let (mut p, asks) = typed(text);
        assert_eq!(p.page().words.field.text, text);
        p.has("taking it back…");
        p.came_of(&asks[0], Ok(6));
        assert_eq!(p.app.presses_due(p.now)[0].call().1, "requests/R20/reopen");
    }
    for text in [
        "2 bugs in the cart",
        "2. the cart",
        "24 orders",
        "22 orders",
    ] {
        let (mut p, asks) = typed(text);
        assert!(asks.is_empty());
        assert_eq!(p.page().words.field.text, text);
        p.hasnt("what is missing?");
        let Action::Page(Do::Say { about, missing, .. }) = p.key(KeyCode::Enter) else {
            panic!("it was not sent");
        };
        assert_eq!((about, missing), (None, false));
    }
    // On a row that was just closed, and stays so.
    let (mut p, asks) = typed("1");
    p.came_of(&asks[0], Ok(6));
    p.now += Duration::from_secs(5);
    for c in "2 more things".chars() {
        p.quick(KeyCode::Char(c));
    }
    assert_eq!(p.page().words.field.text, "2 more things");
    p.has("closed just now");
    assert_eq!(p.app.presses_due(p.now), []);
    // On a request that has no press, beside an open question, it stands there once.
    let mut p = list((140, 60));
    at_spot(&mut p, Spot::Request(1));
    for c in "1. fix the cart".chars() {
        p.quick(KeyCode::Char(c));
    }
    assert_eq!(p.page().words.field.text, "1. fix the cart");
    // Held down it is one press.
    let (mut p, asks) = typed("111111");
    assert_eq!(asks.len(), 1);
    assert!(p.page().words.field.is_empty());
    p.has("closing…");
    // What is missing, written at once.
    let (mut p, _) = typed("2the mail");
    p.has("✎ the mail");
    // Later on it is another thing that they say.
    let (mut p, asks) = typed("1");
    p.came_of(&asks[0], Ok(6));
    p.key(KeyCode::Char('a'));
    p.has("closed just now");
    assert_eq!(p.page().words.field.text, "a");
}

/// Questions are answered with a number and `enter`: that `enter` takes nothing back.
#[test]
fn an_enter_right_after_the_number_is_part_of_it() {
    for (before, after) in [(150, false), (1200, false), (1600, true)] {
        let mut p = on_it((140, 60));
        let ask = press(p.key(KeyCode::Char('1')));
        p.came_of(&ask, Ok(6));
        p.now += Duration::from_millis(before);
        let did = p.quick(KeyCode::Enter);
        assert_eq!(did != Action::None, after, "{before}");
        if !after {
            p.has("it is taken as your yes: enter again takes it back");
            press(p.key(KeyCode::Enter));
        }
    }
}

/// Each asks for itself: what is due of another stays due.
#[test]
fn a_press_that_is_due_is_not_lost_to_another() {
    let mut p = on_it((140, 60));
    let one = press(p.key(KeyCode::Char('1')));
    p.came_of(&one, Ok(6));
    at_spot(&mut p, Spot::Request(21));
    let two = press(p.key(KeyCode::Char('1')));
    p.came_of(&two, Err(anyhow::anyhow!("no route")));
    p.now += AGAIN;
    at_spot(&mut p, Spot::Request(20));
    assert_eq!(press(p.key(KeyCode::Enter)).call().1, "requests/R20/reopen");
    assert_eq!(p.app.presses_due(p.now), [two]);
}

/// Left in between, it still gets there; the page opened again shows how it is.
#[test]
fn leaving_the_page_loses_no_press() {
    let mut p = on_it((140, 60));
    let ask = press(p.key(KeyCode::Char('1')));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Esc);
    assert!(!p.app.on_page() && !p.app.page_settled());
    p.app.pressed(&ask, Ok(6), p.now);
    let back = p.app.presses_due(p.now).remove(0);
    assert_eq!(back.call().1, "requests/R20/reopen");
    p.app
        .pressed(&back, Err(anyhow::anyhow!("no route")), p.now);
    assert_eq!(p.app.answers_unsent().len(), 1);
    p.now += AGAIN;
    assert_eq!(p.app.presses_due(p.now), std::slice::from_ref(&back));
    p.app.pressed(&back, Ok(7), p.now);
    assert!(p.app.answers_unsent().is_empty());
}

/// A list comes in just before the key: what it would do now isn't what they saw.
#[test]
fn a_press_that_became_another_is_not_done() {
    let mut p = at_a_step(1);
    let (mut l, _) = drawn();
    let mut r = request("Postcode check", &["on the test shop"], "", DAY);
    r["stands"] = json!({"state": "close", "live": {"since": NOW},
        "press": {"title": "Postcode check", "closes": true,
            "items": [{"request": "R1", "title": "Postcode check"}]}});
    l["requests"] = json!({"R1": r});
    (l["questions"], l["rev"]) = (json!({}), json!(6));
    p.come(&l);
    p.has("1 fine, close it");
    assert_eq!(p.quick(KeyCode::Char('1')), Action::None);
    p.has("not done: it changed just now, press again");
    press(p.key(KeyCode::Char('1')));

    // However soon it is pressed again, once that time is over; but not by holding it down.
    for (every, done) in [(800, true), (30, false)] {
        let mut p = at_a_step(1);
        p.come(&l);
        let mut asks = 0;
        for _ in 0..100 {
            asks += usize::from(p.quick(KeyCode::Char('1')) != Action::None);
            p.now += Duration::from_millis(every);
        }
        assert_eq!(asks, usize::from(done), "{every}");
        assert!(p.page().words.field.is_empty());
    }
    // Nor are numbers lost that words begin with.
    let mut p = at_a_step(1);
    p.come(&l);
    for c in "11 orders".chars() {
        assert_eq!(p.quick(KeyCode::Char(c)), Action::None);
        p.now += Duration::from_millis(100);
    }
    assert_eq!(p.page().words.field.text, "11 orders");
}

/// What the assistant has to read first has no press, and a server of before knows none.
#[test]
fn without_a_press_it_says_why() {
    let (l, _) = listed();
    let mut stands = l["requests"]["R20"]["stands"].clone();
    stands.as_object_mut().unwrap().remove("press");
    let mut p = on_it((140, 60));
    p.come(&at_rev(6, stands));
    assert!(p.says().starts_with("→ or enter opens it"));
    assert_eq!(p.key(KeyCode::Char('1')), Action::None);
    p.has("not yet: the assistant reads first what you said last");
    p.key(KeyCode::Enter);
    p.hasnt("Fine, close it");

    let (mut l, f) = listed();
    for (_, r) in l["requests"].as_object_mut().unwrap() {
        r.as_object_mut().unwrap().remove("stands");
    }
    let mut p = drawn::shown(&l, f, (140, 60));
    p.key(KeyCode::Esc);
    at_spot(&mut p, Spot::Request(20));
    assert!(p.says().starts_with("→ or enter opens it"));
    assert_eq!(p.key(KeyCode::Char('1')), Action::None);
    p.has("closing needs a newer fleet server: say below that it is fine");
    // Nor does it take what is missing as that.
    assert_eq!(p.key(KeyCode::Char('2')), Action::None);
    p.has("this needs a newer fleet server: say below what is missing");
    assert_eq!(p.page().at, Spot::Request(20));
}

#[test]
fn two_asks_what_is_missing() {
    let mut p = on_it((140, 60));
    p.key(KeyCode::Char('2'));
    assert_eq!(p.page().at, Spot::Tell(20));
    p.has("   ❯ ✎ what is missing?");
    let says = p.says();
    assert!(
        says.starts_with("type what is missing, then enter: the assistant goes on with it"),
        "{says}"
    );
    assert!(says.ends_with("← or esc closes it"), "{says}");
    // Nothing was written: the line goes with `esc`, and with the cursor.
    p.key(KeyCode::Esc);
    assert_eq!(p.page().at, Spot::Request(20));
    p.hasnt("what is missing?");
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Down);
    p.hasnt("what is missing?");
    assert_eq!(p.page().at, Spot::Request(21));
    // What was written stays.
    p.key(KeyCode::Up);
    p.key(KeyCode::Char('2'));
    p.write("letters 2");
    p.key(KeyCode::Down);
    p.has("✎ letters 2");
    at_spot(&mut p, Spot::Tell(20));
    assert!(p
        .says()
        .starts_with("enter to tell the assistant what is missing"));

    let Action::Page(Do::Say {
        text,
        about,
        missing,
        send_id,
        ..
    }) = p.key(KeyCode::Enter)
    else {
        panic!("it was not sent");
    };
    assert_eq!(
        (text.as_str(), about, missing),
        ("letters 2", Some(20), true)
    );
    p.has("❯ Postcode check                     you wrote: “letters 2”   on its way");
    // It is no question any more, and isn't counted as one.
    p.has("2 to close");
    p.has("✓ Finished: fine to close?  2");
    // Nor can it be closed meanwhile.
    assert_eq!(p.key(KeyCode::Char('1')), Action::None);

    p.app.said_sent("l1", &send_id, Ok(6), p.now);
    p.come(&at_rev(
        6,
        json!({"state": "waiting", "for": "the assistant to read what you said"}),
    ));
    // It went to where it belongs, though the cursor is on it.
    let s = p.screen();
    let row = |t: &str| s.lines().position(|l| l.contains(t)).unwrap();
    assert!(row("Postcode check") > row(" ◷ waiting  8"), "{s}");
    p.has("2 to close");
}

#[test]
fn what_is_missing_and_did_not_arrive_is_written_there_again() {
    let mut p = on_it((140, 60));
    p.key(KeyCode::Char('2'));
    p.write("no letters");
    let Action::Page(Do::Say { send_id, .. }) = p.key(KeyCode::Enter) else {
        panic!("it was not sent");
    };
    p.app
        .said_sent("l1", &send_id, Err(anyhow::anyhow!("no route")), p.now);
    p.has("Not sent: the fleet server doesn't answer. Enter tries again.");
    p.has("✎ no letters");
    p.has("3 to close");
    let Action::Page(Do::Say {
        send_id: again,
        missing,
        ..
    }) = p.key(KeyCode::Enter)
    else {
        panic!("it was not sent again");
    };
    assert!(again == send_id && missing);
}

#[test]
fn an_opened_one_has_both_as_deeds() {
    let mut p = on_it((140, 60));
    p.key(KeyCode::Enter);
    p.has("     1 Fine, close it\n     2 Something is missing…");
    assert!(p.says().starts_with("1 fine, close it"));
    at_spot(&mut p, Spot::Missing(20));
    p.key(KeyCode::Enter);
    p.has("what is missing?");
    p.key(KeyCode::Esc);
    at_spot(&mut p, Spot::Fine(20));
    let ask = press(p.key(KeyCode::Enter));
    p.has("❯ Postcode check                     closing…");
    p.came_of(&ask, Ok(6));
    // Held down it takes nothing back.
    for _ in 0..3 {
        p.now += Duration::from_millis(33);
        assert_eq!(p.quick(KeyCode::Enter), Action::None);
    }
    // While it is asked about dropping it, a number answers that.
    let mut p = on_it((140, 60));
    p.key(KeyCode::Enter);
    at_spot(&mut p, Spot::Drop(20));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    assert_eq!(p.page().at, Spot::DropYes(20));
}

#[test]
fn what_closes_with_it_is_said() {
    let item = |n: u64| json!({"request": format!("R{n}"), "title": format!("Part {n}")});
    for (parts, says) in [
        (1, "1 fine, close it, with its part"),
        (3, "1 fine, close it, with its 3 parts"),
    ] {
        let items: Vec<_> = (1..=parts + 1).map(item).collect();
        let stands =
            json!({"state": "close", "press": {"title": "x", "closes": true, "items": items}});
        let mut p = one(stands, (140, 40));
        at_spot(&mut p, Spot::Request(1));
        assert!(p.says().starts_with(says), "{}", p.says());
    }
}

/// A request at a step of theirs, with more after it. `of`: the request the step is of.
fn at_a_step(of: u64) -> Page_ {
    let (mut l, f) = drawn();
    l["about"]["stages"] = json!([
        {"name": "on the test shop", "group": "moving"},
        {"name": "you look", "group": "yours"},
        {"name": "released", "group": "moving"}]);
    let title = if of == 1 { "Postcode check" } else { "Letters" };
    let mut r = request("Postcode check", &["on the test shop"], "", DAY);
    r["stands"] = json!({"state": "pass", "live": {"since": NOW - 2 * HOUR},
        "press": {"title": "Postcode check", "closes": false,
            "items": [{"request": format!("R{of}"), "title": title}]}});
    let mut part = request("Letters", &["on the test shop"], "", DAY);
    (part["parent"], part["stands"]) = (json!(1), json!({"state": "pass", "part": true}));
    l["requests"] = json!({"R1": r, "R2": part});
    l["questions"] = json!({});
    let mut p = drawn::shown(&l, f, (140, 40));
    at_spot(&mut p, Spot::Request(1));
    p
}

#[test]
fn one_passes_a_step_of_theirs() {
    let mut p = at_a_step(1);
    p.has("? Postcode check: fine to go on?   on the test shop since ");
    p.has("2 to answer");
    assert!(p
        .says()
        .starts_with("1 fine, go on to released · 2 something is missing"));
    let ask = press(p.key(KeyCode::Char('1')));
    assert_eq!(ask.call().1, "requests/R1/close");
    p.has("✓ Postcode check   on its way…");
    p.has("1 to answer");
    p.came_of(&ask, Err(refused(409, "it changed", None)));
    p.has("Your yes was not taken: it changed.");

    let ask = press(p.key(KeyCode::Char('1')));
    p.came_of(&ask, Ok(6));
    p.has("✓ Postcode check   you said fine just now · then: released");
    assert_eq!(press(p.key(KeyCode::Enter)).call().1, "requests/R1/reopen");
}

/// What they wrote is said where it asked.
#[test]
fn what_is_missing_at_a_step_is_said_in_its_row() {
    let mut p = at_a_step(1);
    p.key(KeyCode::Char('2'));
    p.write("the day is wrong");
    p.key(KeyCode::Enter);
    p.has("❯  Postcode check   you wrote: “the day is wrong”   on its way");
    p.hasnt("fine to go on?");
    p.has("1 to answer");
}

/// Also in the row over the chat, before the list has it; another step of theirs counts again.
#[test]
fn a_passed_step_is_not_counted_over_the_chat() {
    let mut p = at_a_step(1);
    let own = p.app.snap.sessions[0].clone();
    let count = |p: &Page_| super::asked::row_text(&p.app.chat(&own).unwrap(), 120);
    assert!(count(&p).contains("2 to answer"));
    press(p.key(KeyCode::Char('1')));
    p.has("1 to answer");
    let mut chat = p.app.chat(&own).unwrap();
    assert!(super::asked::row_text(&chat, 120).contains("1 to answer"));
    // Another part's step comes.
    let (mut l, _) = drawn();
    let mut r = request("Postcode check", &["on the test shop"], "", DAY);
    r["stands"] = json!({"state": "pass", "live": {"since": NOW},
        "press": {"title": "Postcode check", "closes": false,
            "items": [{"request": "R2", "title": "Letters"}]}});
    l["requests"] = json!({"R1": r});
    l["questions"] = json!({});
    chat.came(
        None,
        Some(Read::of(&l, NOW).unwrap_or_else(|e| panic!("{}", e.why))),
    );
    assert!(super::asked::row_text(&chat, 120).contains("2 to answer"));
}

/// Of a part: the press is on the request, and the way back to the part.
#[test]
fn a_step_of_a_part_says_which() {
    let mut p = at_a_step(2);
    p.has("? Postcode check: fine to go on?   its part Letters · on the test shop since ");
    assert!(p
        .says()
        .starts_with("1 fine, go on to released, only its part Letters"));
    let ask = press(p.key(KeyCode::Char('1')));
    assert_eq!(ask.call().1, "requests/R1/close");
    p.came_of(&ask, Ok(6));
    assert_eq!(press(p.key(KeyCode::Enter)).call().1, "requests/R2/reopen");
}

/// While they find something, a number is what they type, and `enter` opens.
#[test]
fn finding_closes_and_takes_back_nothing() {
    let mut p = on_it((140, 60));
    let ask = press(p.key(KeyCode::Char('1')));
    p.came_of(&ask, Ok(6));
    p.come(&closed(6));
    p.ctrl('f');
    p.write("postcode 1");
    assert_eq!(p.page().find.as_ref().unwrap().text, "postcode 1");
    p.quick(KeyCode::Backspace);
    p.quick(KeyCode::Backspace);
    at_spot(&mut p, Spot::Request(20));
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    assert!(p.page().find.is_none());
    p.has("▾ Postcode check");
}

#[test]
fn it_can_be_told_in_a_narrow_window() {
    let mut p = on_it((50, 40));
    let ask = press(p.key(KeyCode::Char('1')));
    p.came_of(&ask, Ok(6));
    p.has("❯ Postcode check\n     closed just now");
    let mut p = on_it((50, 40));
    p.key(KeyCode::Char('2'));
    p.has("✎ what is missing?");
    let mut p = at_a_step(1);
    p.size = (50, 40);
    p.has("? Postcode check: fine to go on?");
    let ask = press(p.key(KeyCode::Char('1')));
    p.came_of(&ask, Ok(6));
    p.has("❯✓ Postcode check\n   you said fine just now · then: released\n");
}

/// On the own page: where more comes after a step of theirs, the press there only goes on.
#[test]
fn the_steps_say_which_press_passes_them() {
    let mut p = at_a_step(1);
    p.ctrl('x');
    p.has("only you: “fine, go on” on the list");
    let (l, f) = drawn();
    let mut p = drawn::shown(&l, f, (140, 40));
    p.ctrl('x');
    p.has("only you: “fine, close it” on the list");
}

#[test]
fn in_a_small_window_the_keys_are_said_too() {
    let mut p = on_it((80, 24));
    let says = p.says();
    assert!(
        says.starts_with("1 fine, close it · 2 something missing"),
        "{says}"
    );
    press(p.key(KeyCode::Char('1')));
    assert!(p.says().starts_with("enter takes it back"));
    let mut p = list((80, 24));
    at_spot(&mut p, Spot::Question(Key::Asked(2)));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let says = p.says();
    assert!(
        says.starts_with("can't be undone: enter once more to send it")
            && says.ends_with("esc: don't"),
        "{says}"
    );
}

/// The list `at_a_step` shows, where the assistant asks about that step now, beside `others`.
fn asked_about_it(rev: u64, others: &[(&str, Value)]) -> Value {
    let (mut l, _) = drawn();
    let mut r = request("Postcode check", &["on the test shop"], "", DAY);
    r["stands"] = json!({"state": "answer", "asks": ["Q9"]});
    let mut q = question("Is the postcode check fine?", 0, &["Yes", "No"]);
    q["request"] = json!(1);
    l["questions"] = json!({"Q9": q});
    l["requests"] = json!({"R1": r});
    for (key, v) in others {
        let part = if key.starts_with('Q') {
            "questions"
        } else {
            "requests"
        };
        l[part][*key] = v.clone();
    }
    l["rev"] = json!(rev);
    l
}

/// The assistant asks about the step while they write what is missing at it: their words stay whole, and
/// about that request.
#[test]
fn what_is_missing_is_written_to_its_end_though_a_question_comes() {
    for open in [false, true] {
        let mut p = at_a_step(1);
        if open {
            p.key(KeyCode::Enter);
        }
        p.key(KeyCode::Char('2'));
        p.write("the day is wro");
        p.come(&asked_about_it(6, &[]));
        p.has("? Is the postcode check fine?");
        p.has("✎ the day is wro");
        // The question is what counts, beside a permission prompt.
        p.has("2 to answer");
        p.hasnt("fine to go on?");
        p.write("ng on phones");
        let Action::Page(Do::Say {
            text,
            about,
            missing,
            send_id,
            ..
        }) = p.key(KeyCode::Enter)
        else {
            panic!("it was not sent");
        };
        assert_eq!(
            (text.as_str(), about, missing),
            ("the day is wrong on phones", Some(1), true)
        );
        // It didn't get there: the words are where the page says.
        let got = Err(anyhow::anyhow!("no route"));
        p.app.said_sent("l1", &send_id, got, p.now);
        p.has("✎ the day is wrong on phones");
        p.has("Not sent: the fleet server doesn't answer.");
    }
    // Nothing was written: with the line the row goes, and the cursor to the question.
    let mut p = at_a_step(1);
    p.key(KeyCode::Char('2'));
    p.come(&asked_about_it(6, &[]));
    p.has("what is missing?");
    p.key(KeyCode::Esc);
    p.hasnt("what is missing?");
    assert_eq!(p.page().at, Spot::Question(Key::Asked(9)));
    assert_ne!(p.page().open_question(), Some(&Key::Asked(9)));
}

/// No key that was for a row that left, or became another, does anything to what is there now.
#[test]
fn no_key_for_a_row_that_left_is_for_another() {
    let at_it = |works: bool| {
        let mut p = at_a_step(1);
        let mut other = request("Wish list", &["on the test shop"], "", DAY);
        other["stands"] = json!({"state": "pass", "live": {"since": NOW - HOUR},
            "press": {"title": "Wish list", "closes": false,
                "items": [{"request": "R5", "title": "Wish list"}]}});
        let mails = question("Delete the old mails?", 0, &["Yes, delete", "No"]);
        let others = [("R5", other), ("Q3", mails)];
        let mut l = asked_about_it(6, &others);
        let (now, _) = drawn();
        let mut first = l.clone();
        first["questions"].as_object_mut().unwrap().remove("Q9");
        first["requests"]["R1"]["stands"] = json!({"state": "pass", "live": {"since": NOW - 2 * HOUR},
            "press": {"title": "Postcode check", "closes": false,
                "items": [{"request": "R1", "title": "Postcode check"}]}});
        first["about"] = now["about"].clone();
        p.come(&first);
        at_spot(&mut p, Spot::Question(Key::Asked(3)));
        p.key(KeyCode::Enter);
        at_spot(&mut p, Spot::Request(1));
        p.key(KeyCode::Down);
        p.key(KeyCode::Up);
        assert_eq!(p.page().at, Spot::Request(1));
        l["rev"] = json!(7);
        if works {
            l["requests"]["R1"]["stands"] = json!({"state": "working"});
            l["questions"].as_object_mut().unwrap().remove("Q9");
        }
        p.come(&l);
        p
    };
    for c in ['1', '2'] {
        let mut p = at_it(false);
        assert_eq!(p.page().at, Spot::Request(5));
        assert_eq!(p.quick(KeyCode::Char(c)), Action::None);
        p.has("not done: it changed just now, press again");
        assert!(p.page().missing.is_none());
        // Its row is still there, and wants nothing: then a number would be for the open question.
        let mut p = at_it(true);
        assert_eq!(p.page().at, Spot::Request(1));
        assert_eq!(p.quick(KeyCode::Char(c)), Action::None);
        p.has("not chosen: a row changed just now, press again");
        assert_eq!(p.page().at, Spot::Request(1));
        p.quick(KeyCode::Enter);
        assert!(p.app.lists.held.is_empty());
        // A while later it is.
        let mut p = at_it(true);
        p.key(KeyCode::Char(c));
        p.key(KeyCode::Enter);
        assert_eq!(p.app.lists.held.len(), 1);
    }
    // One that was closed before isn't taken back.
    let mut p = at_it(false);
    press(p.key(KeyCode::Char('1')));
    p.now += Duration::from_secs(3);
    p.page_mut().other = Some(p.now);
    assert_eq!(p.quick(KeyCode::Enter), Action::None);
    p.has("not taken back: the rows moved, enter again");
    // And words that begin so are words.
    let mut p = at_it(true);
    for c in "1. fix the cart".chars() {
        p.quick(KeyCode::Char(c));
        p.now += Duration::from_millis(50);
    }
    assert_eq!(p.page().words.field.text, "1. fix the cart");
}

/// Held down it is one try, also where the time of a change runs out meanwhile.
#[test]
fn a_held_down_number_is_tried_once() {
    let mut p = at_a_step(1);
    p.page_mut().other = Some(p.now);
    p.now += Duration::from_millis(1200);
    assert_eq!(p.quick(KeyCode::Char('1')), Action::None);
    p.now += Duration::from_millis(500);
    for _ in 0..50 {
        assert_eq!(p.quick(KeyCode::Char('1')), Action::None);
        p.now += Duration::from_millis(33);
    }
    p.has("not done: wait a moment, then press again");
    press(p.key(KeyCode::Char('1')));
}

/// It is worked on again while they write: its row stays for that, and isn't one to close any more.
#[test]
fn a_row_that_only_stays_is_not_counted() {
    let mut p = on_it((140, 60));
    p.key(KeyCode::Char('2'));
    p.write("no letters");
    p.come(&at_rev(6, json!({"state": "working"})));
    p.has("✎ no letters");
    p.has("✓ Finished: fine to close?  2");
    p.has("2 to close");
}
