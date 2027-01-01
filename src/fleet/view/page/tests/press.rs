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
        "1 fine, close it · 2 something is missing · enter opens it · opt+↑↓ next part"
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
    p.has("❯ Postcode check                     closed just now");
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
    p.has("closed just now");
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
    // A key that was meant for what stood there before.
    p.quick(KeyCode::Down);
    assert_eq!(p.quick(KeyCode::Char('1')), Action::None);
    p.has("not done: the rows moved, press again");
    p.came_of(&next, Ok(7));
    press(p.key(KeyCode::Char('1')));
    p.has("✓ Finished\n");
    p.hasnt("to close");
}

#[test]
fn enter_takes_it_back() {
    let mut p = on_it((140, 60));
    let ask = press(p.key(KeyCode::Char('1')));
    // Not before it is there, nor by the same press held down.
    p.key(KeyCode::Enter);
    p.has("it is on its way: enter again");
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
    assert!(p.says().starts_with("↑↓ to choose"), "{}", p.says());
}

#[test]
fn one_that_is_not_closed_says_why_and_still_waits() {
    for (got, why) in [
        (
            refused(409, "R20 isn't just what you were shown", None),
            "It is not closed: R20 isn't just what you were shown.",
        ),
        (
            anyhow::anyhow!("no route"),
            "It is not closed: the fleet server doesn't answer.",
        ),
    ] {
        let mut p = on_it((140, 60));
        let ask = press(p.key(KeyCode::Char('1')));
        p.came_of(&ask, Err(got));
        p.has(why);
        p.has(LIVE);
        p.has("3 to close");
        press(p.key(KeyCode::Char('1')));
        p.hasnt("It is not closed");
    }
    // The page was left: it is said over the session list.
    let mut p = on_it((140, 60));
    let ask = press(p.key(KeyCode::Char('1')));
    p.key(KeyCode::Esc);
    assert!(!p.app.on_page());
    p.came_of(&ask, Err(refused(409, "it changed", None)));
    p.has("It is not closed: it changed.");
}

/// What the assistant has to read first has no press, and a server of before knows none.
#[test]
fn without_a_press_it_says_why() {
    let (l, _) = listed();
    let mut stands = l["requests"]["R20"]["stands"].clone();
    stands.as_object_mut().unwrap().remove("press");
    let mut p = on_it((140, 60));
    p.come(&at_rev(6, stands));
    assert!(p.says().starts_with("enter opens it"));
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
    assert!(p.says().starts_with("enter opens it"));
    assert_eq!(p.key(KeyCode::Char('1')), Action::None);
    p.has("closing needs a newer fleet server: say below that it is fine");
}

#[test]
fn two_asks_what_is_missing() {
    let mut p = on_it((140, 60));
    p.key(KeyCode::Char('2'));
    assert_eq!(p.page().at, Spot::Tell(20));
    p.has("   ❯ ✎ what is missing?");
    assert!(p.says().starts_with("type what is missing, then enter"));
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
    p.has("❯ Postcode check                     closed just now");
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
    p.has("? Postcode check: fine to go on?   then: released");
    p.has("2 to answer");
    assert!(p
        .says()
        .starts_with("1 fine, go on to released · 2 something is missing"));
    let ask = press(p.key(KeyCode::Char('1')));
    assert_eq!(ask.call().1, "requests/R1/close");
    p.has("✓ Postcode check   passed just now");
    p.has("1 to answer");
    p.came_of(&ask, Err(refused(409, "it changed", None)));
    p.has("Your yes was not taken: it changed.");

    let ask = press(p.key(KeyCode::Char('1')));
    p.came_of(&ask, Ok(6));
    assert_eq!(press(p.key(KeyCode::Enter)).call().1, "requests/R1/reopen");
}

/// Of a part: the press is on the request, and the way back to the part.
#[test]
fn a_step_of_a_part_says_which() {
    let mut p = at_a_step(2);
    p.has("? Postcode check: fine to go on?   its part Letters · then: released");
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
    press(p.key(KeyCode::Char('1')));
    p.has("❯ Postcode check\n     closed just now");
    let mut p = on_it((50, 40));
    p.key(KeyCode::Char('2'));
    p.has("✎ what is missing?");
    let mut p = at_a_step(1);
    p.size = (50, 40);
    p.has("? Postcode check: fine to go on?");
    press(p.key(KeyCode::Char('1')));
    p.has("✓ Postcode check   passed just now");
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
        says.starts_with("can't be undone: enter again for “Delete the 340")
            && says.ends_with("esc: not yet"),
        "{says}"
    );
}
