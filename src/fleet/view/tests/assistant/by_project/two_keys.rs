//! `tab` or a number ticks and `enter` sends, with nothing asked in between: what sending does is said
//! at the tick and on the held row, `u` works for all of the 5 seconds, and no stray or held-down
//! `enter` sends what the owner did not just tick or see.

use super::*;

use crate::fleet::view::ui::{AMBER, GREY, LAVENDER};

fn at(t: Instant, ms: u64) -> Instant {
    t + Duration::from_millis(ms)
}

/// A decision named `topic` that asks `question`, with an answer ready.
fn told(id: i64, topic: &str, question: &str, answers: [&str; 2]) -> Value {
    let mut v = ask(id, &format!("s{id}"), question);
    v["suggested_answers"] = json!(answers);
    v["brief"] = json!({"topic": topic, "needs": format!("Settle {topic}."),
        "recommend_action": "reply", "recommend_reply": answers[0],
        "recommend_basis": "rule", "recommend_why": "You did the last ones."});
    v
}

fn merge(id: i64) -> Value {
    told(id, "Merge #12", "Merge #12 now?", ["Merge it", "Not yet"])
}

fn delete(id: i64, topic: &str) -> Value {
    let mut v = told(id, topic, "Do they go?", ["Delete them", "Keep them"]);
    // Nobody suggests one that can't be undone.
    v["brief"]["recommend_action"] = json!("none");
    v["brief"]["recommend_reply"] = Value::Null;
    v
}

fn plain(id: i64) -> Value {
    told(
        id,
        &format!("Region {id}"),
        "Which region is first?",
        ["West", "East"],
    )
}

fn row(a: &App, w: u16, h: u16, text: &str) -> String {
    let lines = lines_of(a, w, h);
    lines[row_with(&lines, text)].clone()
}

/// The cursor on decision `id`.
fn to(a: &mut App, id: i64) {
    press(a, KeyCode::Home);
    for _ in 0..20 {
        if a.assistant.card_id() == Some(id) {
            return;
        }
        press(a, KeyCode::Down);
    }
    panic!("{id} is not on the page");
}

/// The answer of every kind of decision is held by a tick and `enter`: nothing is asked.
#[test]
fn a_tick_and_enter_hold_an_answer_of_every_kind() {
    let mut guess = taste(1, "one", "The red kettle");
    guess["always_ask"] = json!(true);
    let mut yours = plain(1);
    yours["always_ask"] = json!(true);
    yours["reason"] = json!("hard limit: money");
    let post = told(1, "Note", "Post it on the wall?", ["Yes", "No"]);
    let mock = told(
        1,
        "Mock v2",
        "Do you sign off the mock?",
        ["Yes", "Not yet"],
    );
    let all: [(Value, KeyCode, &str, &str); 11] = [
        (plain(1), KeyCode::Tab, "West", ""),
        (plain(1), KeyCode::Char('2'), "East", ""),
        (merge(1), KeyCode::Char('1'), "Merge it", "merges #12"),
        (merge(1), KeyCode::Char('2'), "Not yet", "mentions a merge"),
        (
            delete(1, "Old backups"),
            KeyCode::Char('1'),
            "Delete them",
            "can't be undone: deletes \"Old backups\"",
        ),
        (
            delete(1, "Old backups"),
            KeyCode::Char('2'),
            "Keep them",
            "",
        ),
        (mock, KeyCode::Char('1'), "Yes", "signs off \"Mock v2\""),
        (post.clone(), KeyCode::Char('1'), "Yes", "sends a message"),
        (post, KeyCode::Char('2'), "No", "mentions a message"),
        (guess, KeyCode::Tab, "The red kettle", ""),
        (yours, KeyCode::Tab, "West", ""),
    ];
    for (v, key, text, says) in all {
        for card in [false, true] {
            let mut a = paged(home(vec![v.clone(), plain(2)]));
            to(&mut a, 1);
            if card {
                press(&mut a, KeyCode::Right);
            }
            assert_eq!(act_line(&a, 120, 40), "", "{text}: nothing is ticked");
            later(&mut a, key);
            for (w, h) in [(120, 40), (80, 24)] {
                assert_eq!(act_line(&a, w, h), says, "{text} {w} card {card}");
            }
            assert!(!a.assistant.confirming());
            assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
            assert!(!a.assistant.confirming(), "{text}");
            assert_eq!(a.assistant.held_text(), Some((1, text.into())));
            let held = row(&a, 120, 40, "you said");
            assert_eq!(
                !says.is_empty() && held.contains(says),
                !says.is_empty(),
                "{held}"
            );
            assert_eq!(held_out(&mut a), [answer(1, text)]);
        }
    }
}

/// None of the words of the question there was is on any screen.
#[test]
fn no_screen_says_a_question_comes_first() {
    let all = || {
        vec![
            merge(1),
            delete(2, "Old backups"),
            several(3, "three"),
            plain(4),
        ]
    };
    for (w, h) in [(120, 40), (80, 24)] {
        for card in [false, true] {
            let mut a = paged(home(all()));
            for _ in 0..4 {
                if card {
                    press(&mut a, KeyCode::Right);
                }
                for _ in 0..3 {
                    for t in [
                        "y/n",
                        "n cancel",
                        "product call",
                        "guess of mine",
                        "guesses of mine",
                    ] {
                        let text = screen(&a, w, h);
                        assert!(!text.contains(t), "{t} {text}");
                    }
                    later(&mut a, KeyCode::Char('1'));
                }
                later(&mut a, KeyCode::Enter);
            }
            assert_eq!(held_out(&mut a).len(), 4);
        }
    }
}

/// The line is above why, its key lavender, and amber only for what is done for sure or for good.
#[test]
fn the_line_is_under_the_answers_in_its_colour() {
    for (v, key, says, color) in [
        (merge(1), '1', "merges #12", AMBER),
        (merge(1), '2', "mentions a merge", GREY),
        (delete(1, "Old backups"), '1', "can't be undone", AMBER),
    ] {
        let mut a = paged(home(vec![v]));
        later(&mut a, KeyCode::Char(key));
        let lines = lines_of(&a, 120, 40);
        let at = row_with(&lines, &format!("    enter      {says}"));
        assert!(
            lines[at - 1].contains("2  ") || lines[at - 1].contains("✓  "),
            "{lines:#?}"
        );
        if let Some(why) = lines.iter().position(|l| l.contains("    Why   ")) {
            assert_eq!(why, at + 1);
        }
        let buf = rendered(&a, 120, 40);
        assert_eq!(fg_at(&buf, says).0, color, "{says}");
        assert_eq!(fg_at(&buf, "enter      ").0, LAVENDER);
        // On its held row in the same colour.
        later(&mut a, KeyCode::Enter);
        let buf = rendered(&a, 120, 40);
        assert_eq!(fg_at(&buf, says).0, color, "{says}");
    }
}

/// A long name wraps under its own text, cut at 40 characters and nowhere else.
#[test]
fn a_long_name_wraps_and_the_line_never_gives_way() {
    let name = "Quarterly backups of the old EU bucket and of the older US one";
    assert!(name.chars().count() > 60);
    let mut all: Vec<Value> = (2..8).map(plain).collect();
    all.insert(0, delete(1, name));
    let mut a = paged(home(all));
    to(&mut a, 1);
    later(&mut a, KeyCode::Char('1'));
    let cut: String = name.chars().take(39).collect();
    for (w, h) in [(120, 40), (120, 24), (80, 24), (80, 16), (60, 24)] {
        let says = act_line(&a, w, h);
        assert_eq!(
            says,
            format!("can't be undone: deletes \"{cut}…\""),
            "{w}x{h}"
        );
    }
}

/// With several questions it comes when `enter` would send, about the ticks only.
#[test]
fn several_questions_say_it_once_when_enter_would_send() {
    let mut v = several(1, "one");
    v["brief"]["parts"] = json!([
        {"label": "Merge #31", "ask": "Merge #31 now?", "options": ["Yes, merge it", "Not yet"]},
        {"label": "Old photos", "ask": "Do they go?", "options": ["Delete them", "Keep them"]},
        {"label": "Name", "ask": "What is it called?", "options": ["Cart", "Basket"]}
    ]);
    let mut a = paged(home(vec![v]));
    for (key, says) in [
        ('1', ""),
        ('1', ""),
        ('1', "merges #31 · can't be undone: deletes \"Old photos\""),
    ] {
        later(&mut a, KeyCode::Char(key));
        assert_eq!(act_line(&a, 120, 40), says);
    }
    press(&mut a, KeyCode::Backspace);
    press(&mut a, KeyCode::Backspace);
    later(&mut a, KeyCode::Char('2'));
    assert_eq!(act_line(&a, 120, 40), "merges #31", "they are kept");
    // Words for the last question while the first is ticked: enter would go without the second.
    press(&mut a, KeyCode::Esc);
    later(&mut a, KeyCode::Char('1'));
    ch(&mut a, ' ');
    type_text(&mut a, "delete all but one");
    assert_eq!(act_line(&a, 120, 40), "", "the next question comes first");
    later(&mut a, KeyCode::Enter);
    assert_eq!(act_line(&a, 120, 40), "merges #31");
}

/// The first form that has room, and always on one line with the act, the countdown and `u`.
#[test]
fn the_held_row_gives_way_in_order() {
    let held = |topic: &str, answer: &str, w: u16| {
        let mut v = delete(1, topic);
        v["suggested_answers"] = json!([answer, "Keep them"]);
        let mut a = paged(home(vec![v, plain(2)]));
        to(&mut a, 1);
        ch(&mut a, '1');
        // Not `later`: the countdown is of the real clock.
        let t = at(Instant::now(), 450);
        key_at(&mut a, KeyCode::Enter, t);
        let line = row(&a, w, 24, " deletes \"").replace("in 6s", "in 5s");
        assert!(line.chars().count() <= w as usize, "{line}");
        line
    };
    let act = "can't be undone: deletes \"Backups\"";
    let long = "Delete them, please";
    for (w, says) in [
        (
            120,
            format!("you said \"{long}\" · {act} · sends in 5s · u take it back"),
        ),
        (
            103,
            format!("you said \"{long}\" · {act} · sends in 5s · u undo"),
        ),
        (97, format!("you said \"{long}\" · {act} · in 5s · u undo")),
        (
            96,
            format!("you said \"Delete them, plea…\" · {act} · in 5s · u undo"),
        ),
        (82, format!("{act} · sends in 5s · u undo")),
        (66, format!("{act} · in 5s · u undo")),
    ] {
        let line = held("Backups", long, w);
        // (No room is left that a longer form would fit in: the first that does is the one.)
        assert!(line.ends_with(&format!("  {says}")), "{w}: {line}\n{says}");
    }
    let line = held("Quarterly backups", long, 80);
    assert!(
        line.ends_with("can't be undone: deletes \"Quarterly back…\" · in 5s · u undo"),
        "{line}"
    );
    let line = held("Retention rules of the old bucket", long, 80);
    assert!(
        line.ends_with("can't be undone: deletes \"Retenti…\" · in 5s · u undo"),
        "{line}"
    );
}

/// What it does goes from the row when the 5 seconds are over.
#[test]
fn the_held_row_says_what_it_does_only_while_u_works() {
    let mut a = paged(home(vec![merge(1), plain(2)]));
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    assert!(row(&a, 120, 40, "you said").contains(" · merges #12 · "));
    held_out(&mut a);
    let sending = row(&a, 120, 40, "you said");
    assert!(
        sending.contains("\"Merge it\" · sending…") && !sending.contains("merges"),
        "{sending}"
    );
    a.assistant_sent(1, Instant::now());
    let sent = row(&a, 120, 40, "you said");
    assert!(
        sent.contains("\"Merge it\" · sent ") && !sent.contains("merges"),
        "{sent}"
    );
    // One that does nothing is as it was.
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    let row = row(&a, 120, 40, "you said \"West\"");
    assert!(row.contains("you said \"West\" · sends in "), "{row}");
}

/// `u` brings the tick and the line back until the last of the 5 seconds, and nothing is sent.
#[test]
fn u_works_for_all_of_the_five_seconds() {
    for ms in [0, 40, 200, 1000, 2500, 4000, 4999] {
        for last in [false, true] {
            let mut all = vec![merge(1)];
            all.extend((!last).then(|| plain(2)));
            let mut a = paged(home(all));
            let t = at(Instant::now(), 10_000);
            key_at(&mut a, KeyCode::Char('1'), t);
            key_at(&mut a, KeyCode::Enter, t);
            assert!(a.assistant_tick(at(t, ms)).is_empty(), "{ms}");
            key_at(&mut a, KeyCode::Char('u'), at(t, ms));
            assert_eq!(a.assistant.card_id(), Some(1));
            assert_eq!(a.assistant.reply_text(), "Merge it");
            assert_eq!(act_line(&a, 120, 40), "merges #12");
            assert!(held_out(&mut a).is_empty(), "{ms}");
        }
    }
}

/// A second `enter` at any pace sends nothing: not a decision with nothing ticked, not one ticked
/// earlier that the cursor came to by itself, and not what is held.
#[test]
fn a_second_enter_sends_nothing() {
    let trip = item(9, "s-t", "acme/trip-planner", "t", "held", "T?");
    for ms in [50, 200, 700, 2000] {
        // Nothing ticked there.
        let mut a = paged(home(vec![merge(1), plain(2)]));
        let t = at(Instant::now(), 10_000);
        key_at(&mut a, KeyCode::Char('1'), t);
        key_at(&mut a, KeyCode::Enter, t);
        key_at(&mut a, KeyCode::Enter, at(t, ms));
        assert_eq!(a.assistant.card_id(), Some(2));
        assert!(a.assistant_tick(at(t, 4999)).is_empty());
        assert_eq!(
            a.assistant_tick(at(t, 5000)),
            [answer(1, "Merge it")],
            "{ms}"
        );

        // One ticked earlier, or with the owner's own words.
        for own in [false, true] {
            let mut a = paged(home(vec![plain(1), delete(2, "Old backups")]));
            press(&mut a, KeyCode::Down);
            let says = if own {
                ch(&mut a, ' ');
                type_text(&mut a, "all but one");
                press(&mut a, KeyCode::Esc);
                "all but one"
            } else {
                ch(&mut a, '1');
                "Delete them"
            };
            press(&mut a, KeyCode::Up);
            key_at(&mut a, KeyCode::Tab, t);
            key_at(&mut a, KeyCode::Enter, t);
            assert_eq!(a.assistant.card_id(), Some(2));
            key_at(&mut a, KeyCode::Enter, at(t, ms));
            key_at(&mut a, KeyCode::Enter, at(t, ms + 2000));
            assert_eq!(a.assistant.held_text(), Some((1, "West".into())), "{ms}");
            // It says so, with nothing in amber that `enter` would do.
            let lines = lines_of(&a, 120, 40);
            row_with(&lines, "tab your answers again");
            row_with(&lines, &format!("    You said   {says}"));
            assert_eq!(act_line(&a, 120, 40), "");
            assert!(a
                .assistant_footer(120)
                .starts_with("tab your answers again"));
            // `tab` takes it up, and then `enter` sends it.
            key_at(&mut a, KeyCode::Tab, at(t, ms + 2500));
            assert_eq!(a.assistant.reply_text(), says);
            key_at(&mut a, KeyCode::Enter, at(t, ms + 2600));
            assert_eq!(a.assistant.held_text(), Some((2, says.into())));
        }

        // The last decision: on to no other project, and the hold is whole.
        let mut a = paged(home(vec![merge(1), trip.clone()]));
        key_at(&mut a, KeyCode::Char('1'), t);
        key_at(&mut a, KeyCode::Enter, t);
        key_at(&mut a, KeyCode::Enter, at(t, ms));
        assert_eq!(a.assistant.card_id(), Some(1), "{ms}");
        assert!(!a.assistant_footer(120).contains("next project"));
        assert!(a.assistant_tick(at(t, 4999)).is_empty(), "{ms}");
        assert_eq!(a.assistant_tick(at(t, 5000)), [answer(1, "Merge it")]);
        assert!(a
            .assistant_footer(120)
            .starts_with("enter next project: acme/trip-planner"));
    }
}

/// The ways out of the wait for `tab`: a number, `space`, or the arrows; and `esc` and `x` keep words.
#[test]
fn what_was_given_earlier_is_taken_up_by_a_key_of_the_owners() {
    let on = |own: bool| {
        let mut a = paged(home(vec![plain(1), plain(2), plain(3)]));
        press(&mut a, KeyCode::Down);
        if own {
            ch(&mut a, ' ');
            type_text(&mut a, "north");
            press(&mut a, KeyCode::Esc);
        } else {
            ch(&mut a, '2');
        }
        press(&mut a, KeyCode::Up);
        later(&mut a, KeyCode::Tab);
        later(&mut a, KeyCode::Enter);
        assert_eq!(a.assistant.card_id(), Some(2));
        assert!(a.assistant.reply_text().is_empty());
        a
    };
    let mut a = on(false);
    later(&mut a, KeyCode::Char('1'));
    assert_eq!(a.assistant.reply_text(), "West", "another in its place");
    let mut a = on(true);
    later(&mut a, KeyCode::Char(' '));
    assert!(a.assistant.writing());
    assert_eq!(a.assistant.reply_text(), "north");
    let mut a = on(false);
    press(&mut a, KeyCode::Down);
    press(&mut a, KeyCode::Up);
    assert_eq!(a.assistant.reply_text(), "East");
    // Off the list, or off the page: the words stay.
    let mut a = on(true);
    assert_eq!(
        later(&mut a, KeyCode::Char('x')),
        Action::AssistantDismiss(2)
    );
    assert!(a.assistant.every_word().contains("north"));
    let mut a = on(true);
    press(&mut a, KeyCode::Esc);
    assert!(!a.assistant.on_page());
    assert!(a.assistant.every_word().contains("north"));
    assert_eq!(a.assistant_tick(Instant::now()), [answer(1, "West")]);
}

/// `enter` `tab` `enter` at a quick pace is two answers, one each.
#[test]
fn a_quick_hand_loses_no_key() {
    let mut a = paged(home(vec![plain(1), plain(2), plain(3)]));
    let t = at(Instant::now(), 10_000);
    key_at(&mut a, KeyCode::Tab, t);
    for (n, key) in [KeyCode::Enter, KeyCode::Tab, KeyCode::Enter]
        .into_iter()
        .enumerate()
    {
        key_at(&mut a, key, at(t, 200 * (n as u64 + 1)));
    }
    assert_eq!(held_out(&mut a), [answer(1, "West"), answer(2, "West")]);
}

/// "Send anyway?" is for what the server refused, never for a first send, and only `y` sends it.
#[test]
fn only_a_refused_answer_is_asked_about() {
    let mut a = paged(home(vec![merge(1), plain(2)]));
    later(&mut a, KeyCode::Tab);
    assert_eq!(send_held(&mut a), answer(1, "Merge it"));
    let why = "the session has moved on";
    a.assistant_conflict(1, "Merge it".into(), why.into(), Instant::now());
    press(&mut a, KeyCode::Up);
    assert_eq!(act_line(&a, 120, 40), "merges #12");
    later(&mut a, KeyCode::Enter);
    let lines = lines_of(&a, 120, 40);
    let at = row_with(&lines, "    y          merges #12");
    assert_eq!(
        lines[at + 1],
        "    s1 has moved on. Send anyway? y send · n cancel"
    );
    for key in [
        KeyCode::Enter,
        KeyCode::Tab,
        KeyCode::Char(' '),
        KeyCode::Char('1'),
    ] {
        later(&mut a, key);
        assert!(
            a.assistant.confirming() && a.assistant.held_text().is_none(),
            "{key:?}"
        );
    }
    later(&mut a, KeyCode::Char('y'));
    let sent = held_out(&mut a);
    assert!(
        matches!(&sent[..], [Action::AssistantAnswer { force: true, .. }]),
        "{sent:?}"
    );
}

/// Where the screen is full, the line of a tick takes the place of why: nothing else goes.
#[test]
fn a_tick_pushes_nothing_off_a_full_screen() {
    let all = || {
        let mut m = merge(1);
        m["brief"]["facts"] = json!([
            {"state": "done", "text": "All 6 checks passed"},
            {"state": "done", "text": "Two reviewers approved"}
        ]);
        let mut all = vec![m];
        all.extend((2..=6).map(plain));
        all
    };
    // The last height at which nothing goes before the tick.
    let mut a = paged(home(all()));
    to(&mut a, 1);
    let full = |a: &App, h: u16| {
        let text = screen(a, 80, h);
        !text.contains("↓") && text.contains("Two reviewers approved")
    };
    let h = (18..40)
        .find(|h| full(&a, *h) && screen(&a, 80, *h).contains("Why "))
        .unwrap();
    later(&mut a, KeyCode::Tab);
    assert_eq!(act_line(&a, 80, h), "merges #12");
    assert!(full(&a, h), "{}", screen(&a, 80, h));
    assert!(!screen(&a, 80, h).contains("Why "));
}
