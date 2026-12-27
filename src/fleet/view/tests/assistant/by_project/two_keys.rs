//! `tab` or a number ticks and `enter` sends, with nothing asked in between: what sending does is said
//! at the tick and on the held row, `u` works for all of the 5 seconds, and no stray or held-down
//! `enter` sends what the owner did not just tick or see.

use super::*;

use unicode_width::UnicodeWidthStr;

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
    told(
        id,
        "Merge #12",
        "Merge PR #12 now?",
        ["Merge it", "Not yet"],
    )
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

/// Why there is no suggestion names an act only where it is asked, or an answer does it.
#[test]
fn no_suggestion_is_for_an_act_that_is_asked_about() {
    const WAY: &str =
        "The spring sale needs three small changes, and only one can go first. All three are \
                       drafts: none of them is wired in, tested or deployed yet, and each of them \
                       stands by itself, so any order works.";
    for basis in ["guess", "habit"] {
        for (ask, says) in [
            ("Which change goes first?", false),
            ("Which one do I deploy first?", true),
        ] {
            let mut v = told(
                1,
                "Order",
                &format!("{WAY} {ask}"),
                ["The banner", "The guide"],
            );
            v["brief"]["recommend_basis"] = json!(basis);
            v["brief"]["recommend_why"] = json!("Everybody sees it.");
            let s = screen(&paged(home(vec![v])), 120, 40);
            assert!(!s.contains("I'd say") && !s.contains("I'd guess"), "{s}");
            assert_eq!(s.contains("can't be undone"), says, "{basis} {ask}: {s}");
        }
    }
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
        (
            merge(1),
            KeyCode::Char('2'),
            "Not yet",
            "its question mentions a merge",
        ),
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
        (
            post.clone(),
            KeyCode::Char('1'),
            "Yes",
            "its question mentions a message",
        ),
        (
            post,
            KeyCode::Char('2'),
            "No",
            "its question mentions a message",
        ),
        (guess, KeyCode::Tab, "The red kettle", ""),
        (
            yours,
            KeyCode::Tab,
            "West",
            "this decision is marked \"spends money\"",
        ),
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
        (merge(1), '2', "its question mentions a merge", GREY),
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
        {"label": "Merge #31", "ask": "Merge PR #31 now?", "options": ["Yes, merge it", "Not yet"]},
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
            row_with(&lines, &format!("    Not sent   {says}"));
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
    let at = row_with(
        &lines,
        "    y          sends \"Merge it\" to whatever it asks now",
    );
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

/// Decision 1 marked with a risk of `kind`, asking `question`.
fn marked(kind: &str, topic: &str, question: &str, answers: [&str; 2]) -> Value {
    let mut v = told(1, topic, question, answers);
    v["always_ask"] = json!(true);
    v["reason"] = json!(format!("hard limit: {kind}: the owner's."));
    v
}

/// A decision the judge marked with a risk says so whatever is ticked, on the line, while it is held
/// and in the footer: nothing ever says that an answer lets it not happen.
#[test]
fn a_marked_risk_is_said_whatever_is_ticked() {
    for (kind, tag) in [
        ("destructive", "deletes data"),
        ("money", "spends money"),
        ("going public", "goes public"),
        ("contacting people", "contacts someone"),
        ("risky deploy", "risky deploy"),
        ("secrets", "secrets"),
    ] {
        let says = format!("this decision is marked \"{tag}\"");
        for key in ['1', '2'] {
            for (w, h) in [(120, 40), (80, 24), (60, 24)] {
                let v = marked(
                    kind,
                    "Old rows",
                    "Do they go?",
                    ["Yes, all of them", "Keep them"],
                );
                let mut a = paged(home(vec![v, plain(2)]));
                to(&mut a, 1);
                later(&mut a, KeyCode::Char(key));
                assert_eq!(act_line(&a, w, h), says);
                later(&mut a, KeyCode::Enter);
                let held = row(&a, w, h, "  Old rows ");
                assert!(
                    held.contains(&says) || held.contains(&format!("{tag}?")),
                    "{held}"
                );
                assert!(held.contains(" · u "), "{held}");
                let foot = a.assistant_footer(w as usize);
                assert!(foot.contains(&format!("u take back: {tag}?")), "{foot}");
            }
        }
    }
    // A matter of taste is no risk.
    let v = marked("direction", "Old rows", "Do they go?", ["Yes", "No"]);
    let mut a = paged(home(vec![v, plain(2)]));
    to(&mut a, 1);
    later(&mut a, KeyCode::Char('1'));
    assert_eq!(act_line(&a, 120, 40), "");
}

/// An answer that says no, or to keep something, may be what lets it happen.
#[test]
fn no_answer_is_said_to_leave_things_as_they_are() {
    for (question, reply) in [
        ("Delete the old rows tonight. Any objection?", "No"),
        ("Do you want to keep them?", "No"),
        ("Should I wait?", "No"),
        ("Keep deleting old rows every night?", "Keep it"),
        ("Stop the purge, or leave it running?", "Leave it"),
    ] {
        let v = marked("destructive", "Old rows", question, [reply, "Ask me later"]);
        let mut a = paged(home(vec![v.clone(), plain(2)]));
        to(&mut a, 1);
        later(&mut a, KeyCode::Char('1'));
        let says = act_line(&a, 120, 40);
        assert_eq!(
            says, "this decision is marked \"deletes data\"",
            "{question}"
        );
        // With no mark the act that is asked about is still named.
        let mut v = v;
        v["always_ask"] = json!(false);
        let mut a = paged(home(vec![v, plain(2)]));
        to(&mut a, 1);
        later(&mut a, KeyCode::Char('1'));
        let named = !question.contains("I wait") && !question.contains("want to");
        assert_eq!(
            act_line(&a, 120, 40).contains("mentions a"),
            named,
            "{question}"
        );
    }
}

/// The mark goes only where the act named is that one: another beside it hides nothing.
#[test]
fn a_marked_risk_is_said_beside_other_acts() {
    let parts = |kind: &str, asks: [&str; 2]| {
        let mut v = several(1, "one");
        v["always_ask"] = json!(true);
        v["reason"] = json!(format!("hard limit: {kind}: the owner's."));
        v["brief"]["parts"] = json!([
            {"label": "First", "ask": asks[0], "options": ["Yes", "No"]},
            {"label": "Second", "ask": asks[1], "options": ["Yes", "No"]}]);
        v
    };
    let ticked = |v: Value, keys: &str| {
        let mut a = paged(home(vec![v, plain(2)]));
        to(&mut a, 1);
        for k in keys.chars() {
            later(&mut a, KeyCode::Char(k));
        }
        a
    };
    let a = ticked(
        parts("destructive", ["Delete the old rows?", "Do the photos go?"]),
        "21",
    );
    assert_eq!(
        act_line(&a, 120, 40),
        "this decision is marked \"deletes data\""
    );
    let a = ticked(
        parts("money", ["Pay the invoice?", "Upgrade the plan?"]),
        "21",
    );
    assert_eq!(
        act_line(&a, 120, 40),
        "this decision is marked \"spends money\""
    );
    let v = marked(
        "destructive",
        "Both",
        "Merge PR #12 and drop the old table?",
        ["Yes", "No"],
    );
    let mut a = ticked(v, "1");
    let says = "merges #12 · marked \"deletes data\"";
    assert_eq!(act_line(&a, 120, 40), says);
    later(&mut a, KeyCode::Enter);
    assert!(row(&a, 120, 40, "you said").contains(says));
    let narrow = row(&a, 80, 24, "  Both ");
    assert!(narrow.contains("merges #12 · deletes data?"), "{narrow}");
    assert!(
        footer(&a).contains("u take back: merges #12, deletes data?"),
        "{}",
        footer(&a)
    );
    // The same act named says as much.
    let v = marked(
        "destructive",
        "Old rows",
        "Delete the old rows?",
        ["Yes", "No"],
    );
    let a = ticked(v, "1");
    assert_eq!(
        act_line(&a, 120, 40),
        "can't be undone: deletes \"Old rows\""
    );
}

/// An act of the marked kind may be another one than that the decision is marked for.
#[test]
fn a_mark_goes_only_for_the_one_act_that_is_asked() {
    let mut v = several(1, "one");
    v["always_ask"] = json!(true);
    v["reason"] = json!("hard limit: destructive: the owner's.");
    v["brief"]["parts"] = json!([
        {"label": "Old labels", "ask": "Delete the old labels?", "options": ["Yes", "No"]},
        {"label": "Photos", "ask": "Do the photos go?", "options": ["Yes", "No"]}]);
    let mut a = paged(home(vec![v, plain(2)]));
    to(&mut a, 1);
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Char('1'));
    assert_eq!(
        act_line(&a, 120, 40),
        "marked \"deletes data\" · can't be undone: deletes \"Old labels\""
    );
    for (question, mark) in [
        ("Delete the old labels?", false),
        ("Delete the old labels and let the photos go?", true),
        ("Delete the old labels, the photos too?", true),
        ("Delete the old labels? Do the photos go?", true),
        ("Delete the old labels - photos as well?", true),
        ("Delete the old labels — photos as well?", true),
        ("Delete the old labels (photos as well)?", true),
        ("Delete the old labels?\nPhotos as well", true),
        ("Delete the old labels before the photos go?", true),
        ("Delete the old labels once the photos are gone?", true),
    ] {
        let v = marked("destructive", "Old labels", question, ["Yes", "No"]);
        let mut a = paged(home(vec![v, plain(2)]));
        to(&mut a, 1);
        later(&mut a, KeyCode::Char('1'));
        let says = act_line(&a, 120, 40);
        assert_eq!(says.contains("marked"), mark, "{question}: {says}");
    }
}

/// What the owner read as the question may be the judge's sentence alone.
#[test]
fn a_tick_comes_off_with_the_sentence_that_was_the_question() {
    let bare = |needs: &str, question: Option<&str>| {
        let mut v = merge(1);
        v["question"] = json!(question);
        v["brief"]["needs"] = json!(needs);
        v
    };
    let (was, other) = (
        "Say whether the copy goes in.",
        "Say whether the table goes.",
    );
    for (from, to_, stays) in [
        (bare(was, None), bare(was, None), true),
        (bare(was, None), bare(other, None), false),
        (bare(was, None), bare(was, Some("Merge it?")), false),
        (bare(was, Some("Merge it?")), bare(was, None), false),
        (
            bare(was, Some("Merge it?")),
            bare(other, Some("Merge it?")),
            true,
        ),
    ] {
        let mut a = paged(home(vec![from, plain(2)]));
        to(&mut a, 1);
        later(&mut a, KeyCode::Char('1'));
        assert_eq!(a.assistant.reply_text(), "Merge it");
        load(
            &mut a,
            overview(vec![to_.clone(), plain(2)], vec![], vec![]),
            vec![],
        );
        assert_eq!(!a.assistant.reply_text().is_empty(), stays, "{to_}");
    }
}

/// With the field open and empty, `enter` never sends the tick that does not show: it closes the
/// field, and the next one sends.
#[test]
fn enter_in_an_empty_field_only_closes_it() {
    for (card, erase) in [(false, true), (true, true), (false, false)] {
        let mut a = paged(home(vec![merge(1), plain(2)]));
        to(&mut a, 1);
        if card {
            press(&mut a, KeyCode::Right);
        }
        later(&mut a, KeyCode::Char('1'));
        ch(&mut a, ' ');
        if erase {
            type_text(&mut a, "no");
            press(&mut a, KeyCode::Backspace);
            press(&mut a, KeyCode::Backspace);
        }
        assert!(a.assistant.writing());
        assert_eq!(act_line(&a, 120, 40), "");
        assert!(
            footer(&a).starts_with("enter/esc stop writing"),
            "{}",
            footer(&a)
        );
        later(&mut a, KeyCode::Enter);
        assert!(!a.assistant.writing() && a.assistant.held_text().is_none());
        assert!(screen(&a, 120, 40).contains("✓  Merge it"));
        assert_eq!(act_line(&a, 120, 40), "merges #12");
        later(&mut a, KeyCode::Enter);
        assert_eq!(a.assistant.held_text(), Some((1, "Merge it".into())));
    }
}

/// The judge's summary is reworded, the question is the same: the tick stays.
#[test]
fn a_tick_stays_when_only_the_summary_changes() {
    let mut a = paged(home(vec![merge(1), plain(2)]));
    to(&mut a, 1);
    later(&mut a, KeyCode::Tab);
    let mut other = merge(1);
    other["brief"]["topic"] = json!("The copy change");
    other["brief"]["needs"] = json!("Say whether it goes in.");
    load(
        &mut a,
        overview(vec![other.clone(), plain(2)], vec![], vec![]),
        vec![],
    );
    assert_eq!(a.assistant.reply_text(), "Merge it");
    other["suggested_answers"] = json!(["Merge it", "Close it"]);
    load(
        &mut a,
        overview(vec![other, plain(2)], vec![], vec![]),
        vec![],
    );
    assert_eq!(a.assistant.reply_text(), "", "its answers are others");
}

/// The footer names what `u` takes back, also an answer that does nothing of note, and how long it
/// does; in amber where an act is.
#[test]
fn the_footer_says_what_u_takes_back_and_how_long() {
    let mut a = paged(home(vec![plain(1), merge(2)]));
    to(&mut a, 2);
    later(&mut a, KeyCode::Tab);
    to(&mut a, 1);
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    // On another that is resting, and one that is ticked.
    for _ in 0..2 {
        for w in [80, 120] {
            let foot = a.assistant_footer(w);
            assert!(foot.contains("u take back: \"West\" · 5s"), "{foot}");
        }
        later(&mut a, KeyCode::Tab);
    }
    later(&mut a, KeyCode::Enter);
    let foot = footer(&a);
    assert!(foot.contains("u take back: merges #12 · 5s"), "{foot}");
    let buf = rendered(&a, 120, 40);
    assert_eq!(fg_at(&buf, "take back: merges").0, AMBER);
}

/// Where words are typed the held row says the two keys, and nothing says that `u` undoes.
#[test]
fn while_writing_the_way_to_take_back_is_said() {
    let mut a = paged(home(vec![merge(1), plain(2)]));
    to(&mut a, 1);
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    assert!(screen(&a, 120, 40).contains("u undoes it within 5s"));
    later(&mut a, KeyCode::Char(' '));
    let text = screen(&a, 120, 40);
    assert!(text.contains(" · esc, then u takes it back"), "{text}");
    assert!(!text.contains("u undoes it"), "{text}");
    assert!(!screen(&a, 80, 24).contains("u undoes it"));
}

/// A number is named only where it is the pull request's.
#[test]
fn a_merge_names_no_issue() {
    for (question, says) in [
        ("The fix for issue #398 is ready. Merge it?", "merges"),
        ("PR #41 fixes #398. Merge it?", "merges #41"),
        ("The fix for #398 is ready. Merge PR #41?", "merges #41"),
        ("Merge #398, the fix for coupons?", "merges"),
        ("Merge #398 (coupon fix)?", "merges"),
        ("Merge #398: coupon fix?", "merges"),
        ("Merge the #398 fix?", "merges"),
        ("Merge #398's fix?", "merges"),
        ("Merge #398 fix now?", "merges"),
        ("Merge PR #41 now?", "merges #41"),
    ] {
        let v = told(1, "The fix", question, ["Merge it", "Not yet"]);
        let mut a = paged(home(vec![v, plain(2)]));
        to(&mut a, 1);
        later(&mut a, KeyCode::Char('1'));
        assert_eq!(act_line(&a, 120, 40), says, "{question}");
    }
}

/// A name in wide letters takes its room from itself: the act, the countdown and `u` stay.
#[test]
fn wide_letters_push_nothing_off_a_held_row() {
    let topic = "古いバックアップを全部まとめて削除する件";
    let mut a = paged(home(vec![delete(1, topic), plain(2)]));
    to(&mut a, 1);
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Enter);
    for w in [80, 90, 100, 120] {
        let held = row(&a, w, 40, "can't be undone");
        assert!(held.contains("deletes \""), "{w}: {held}");
        assert!(
            held.contains("in ") && held.contains("s · u "),
            "{w}: {held}"
        );
        assert!(
            held.ends_with("undo") || held.ends_with("back"),
            "{w}: {held}"
        );
    }
    for w in [80, 120] {
        let foot = a.assistant_footer(w);
        assert!(foot.contains("← back") && foot.width() <= w - 2, "{foot}");
    }
    // An answer with nothing to say of it, too.
    let mut a = paged(home(vec![
        told(
            1,
            topic,
            "どちら?",
            ["赤いやかんを大きく載せて説明を短く添える", "青"],
        ),
        plain(2),
    ]));
    to(&mut a, 1);
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Enter);
    for w in [80, 120] {
        let held = row(&a, w, 40, "you said");
        assert!(
            held.ends_with("undo") || held.ends_with("back"),
            "{w}: {held}"
        );
    }
}

/// Where the words of a question that went are kept, typing anew is typing.
#[test]
fn typing_beside_kept_words_is_live() {
    let mut a = paged(home(vec![several(1, "one"), plain(2)]));
    to(&mut a, 1);
    ch(&mut a, ' ');
    type_text(&mut a, "the green one");
    let mut less = several(1, "one");
    less["brief"]["parts"].as_array_mut().unwrap().remove(0);
    load(
        &mut a,
        overview(vec![less, plain(2)], vec![], vec![]),
        vec![],
    );
    press(&mut a, KeyCode::Esc);
    // The cursor comes back by itself, once the other is answered.
    to(&mut a, 2);
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Enter);
    assert_eq!(a.assistant.card_id(), Some(1));
    later(&mut a, KeyCode::Char(' '));
    type_text(&mut a, "all of it");
    let text = screen(&a, 120, 40);
    assert!(text.contains("You say    all of it"), "{text}");
    assert!(
        footer(&a).starts_with("enter next question"),
        "{}",
        footer(&a)
    );
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.reply_text().contains("all of it"));
}

/// `u` is offered only where it is that key.
#[test]
fn u_is_not_offered_where_it_is_a_letter() {
    let mut a = paged(home(vec![merge(1), plain(2), plain(3)]));
    to(&mut a, 1);
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    let offered = |a: &App| row(a, 120, 40, "merges #12 · sends in").contains("u take it back");
    assert!(offered(&a));
    for (open, close) in [
        (' ', KeyCode::Esc),
        ('/', KeyCode::Esc),
        ('l', KeyCode::Esc),
    ] {
        later(&mut a, KeyCode::Char(open));
        assert!(!offered(&a), "{open}: {}", screen(&a, 120, 40));
        later(&mut a, close);
        assert!(offered(&a), "{open}");
    }
}

/// With a long list the cursor goes round to the top: the footer says what is held.
#[test]
fn the_footer_has_what_is_held() {
    let mut all: Vec<Value> = (2..=30).map(plain).collect();
    all.push(merge(1));
    let mut a = paged(home(all));
    a.width = 80;
    a.page = 15;
    press(&mut a, KeyCode::End);
    to(&mut a, 1);
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    for w in [80, 120] {
        let foot = a.assistant_footer(w);
        assert!(foot.contains("u take back: merges #12"), "{foot}");
    }
}

/// Reading a card leaves what is held its 5 seconds, and `u` takes it back there.
#[test]
fn a_card_opens_beside_what_is_held() {
    let mut a = paged(home(vec![merge(1), plain(2)]));
    to(&mut a, 1);
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    let mut t = Instant::now() + Duration::from_secs(700);
    // Held anew at a known time.
    key_at(&mut a, KeyCode::Char('u'), t);
    t = at(t, 1000);
    key_at(&mut a, KeyCode::Enter, t);
    key_at(&mut a, KeyCode::Right, at(t, 700));
    assert!(a.assistant.card_open());
    assert_eq!(a.assistant_tick(at(t, 4900)), [], "still held");
    assert!(
        footer(&a).contains("u take back: merges #12"),
        "{}",
        footer(&a)
    );
    key_at(&mut a, KeyCode::Char('u'), at(t, 4950));
    assert_eq!(
        (a.assistant.card_id(), a.assistant.card_open()),
        (Some(1), false)
    );
    assert_eq!(a.assistant.reply_text(), "Merge it");
    // Not taken back it goes by itself, with the card open.
    key_at(&mut a, KeyCode::Enter, at(t, 6000));
    key_at(&mut a, KeyCode::Right, at(t, 7000));
    assert_eq!(a.assistant_tick(at(t, 10_900)), []);
    assert_eq!(a.assistant_tick(at(t, 11_100)).len(), 1);
    assert!(a.assistant.card_open());
}

/// A tick is for the words it was given under.
#[test]
fn a_tick_comes_off_when_its_question_reads_otherwise() {
    let mut a = paged(home(vec![merge(1), plain(2)]));
    to(&mut a, 1);
    later(&mut a, KeyCode::Tab);
    load(
        &mut a,
        overview(vec![merge(1), plain(2)], vec![], vec![]),
        vec![],
    );
    assert_eq!(a.assistant.reply_text(), "Merge it", "nothing changed");
    let mut other = merge(1);
    other["question"] = json!("Merge PR #12 and close the branch?");
    load(
        &mut a,
        overview(vec![other, plain(2)], vec![], vec![]),
        vec![],
    );
    assert_eq!(a.assistant.reply_text(), "");
    assert!(screen(&a, 120, 40).contains("what it asks changed"));
}

/// What was ticked and never sent does not read as if it had been.
#[test]
fn a_resting_tick_says_it_is_not_sent() {
    let mut a = paged(home(vec![plain(1), merge(2)]));
    to(&mut a, 2);
    later(&mut a, KeyCode::Tab);
    to(&mut a, 1);
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    let text = screen(&a, 120, 40);
    assert!(text.contains("Not sent   Merge it"), "{text}");
    assert!(!text.contains("You said"), "{text}");
}
