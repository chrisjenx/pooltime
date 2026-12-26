//! What `enter` sends is what the owner saw, and none of their words is lost on the way.

use super::dialog::{
    go, held, hint, page_of, page_with, pointer, row, sample, samples, sent, sized,
};
use super::*;
use crate::fleet::view::assistant::UNCONFIRMED;

const LOOK: &str = "what it asks changed: look again";

/// Its lists, asked anew, with `v` in place of what was there.
fn refresh(a: &mut App, v: Vec<Value>) {
    load(a, overview(v, vec![], vec![]), vec![]);
}

/// Sample `id` after `change` to its first question.
fn with(id: i64, change: impl Fn(&mut Value)) -> Vec<Value> {
    let mut v = samples("needs_you", &[id]);
    change(&mut v[0]["brief"]["dialog"][0]);
    v
}

fn enter(a: &mut App) {
    later(a, KeyCode::Enter);
}

fn write(a: &mut App, text: &str) {
    type_text(a, text);
    press(a, KeyCode::Esc);
}

/// The dialog's answers of all that goes.
fn goes(a: &mut App) -> usize {
    let all = held_out(a);
    all.iter()
        .filter(|x| {
            let asks = matches!(x, Action::AssistantSettle { .. });
            !asks && !matches!(x, Action::AssistantSaw { .. })
        })
        .count()
}

type Change = fn(&mut Value);

/// A refresh right before `enter`: what the owner has not seen never goes, also where they touched
/// nothing.
#[test]
fn a_change_right_before_enter_is_looked_at_first() {
    let changes: [(&str, Change); 7] = [
        ("the pick", |q| q["pick"] = json!([1])),
        ("the question", |q| q["question"] = json!("Turn it on?")),
        ("an option", |q| {
            q["options"][0]["label"] = json!("Delete them")
        }),
        ("what one says", |q| {
            q["options"][0]["description"] = json!("Deletes every coupon.");
        }),
        ("their order", |q| {
            q["options"].as_array_mut().unwrap().reverse();
        }),
        ("one more", |q| {
            let more = json!({"label": "Later"});
            q["options"].as_array_mut().unwrap().push(more);
        }),
        ("what lasts", |q| {
            q["lasting"] = json!(true);
            q["pick"] = json!([0]);
        }),
    ];
    for (what, change) in changes {
        for touched in [false, true] {
            let mut a = sample(4);
            if touched {
                ch(&mut a, '1');
            }
            refresh(&mut a, with(4, change));
            // A key in between is no look at it either.
            if what == "what lasts" {
                press(&mut a, KeyCode::Tab);
            }
            enter(&mut a);
            assert_eq!(held(&a), 0, "{what}, touched: {touched}");
            assert_eq!(a.status.as_ref().unwrap().text, LOOK, "{what}");
            if pointer(&a).is_none() {
                ch(&mut a, '1');
            }
            enter(&mut a);
            assert_eq!(held(&a), 1, "{what}, touched: {touched}: seen now");
        }
    }
    // The same again is no change, nor is a new reason.
    let mut a = sample(4);
    refresh(&mut a, with(4, |q| q["why"] = json!("Your rule.")));
    enter(&mut a);
    assert_eq!(held(&a), 1);
}

/// A guess that became a rule, or a look taken elsewhere, puts the pointer where none was.
#[test]
fn a_pointer_that_came_by_itself_is_looked_at_first() {
    let mut a = sample(10);
    refresh(&mut a, with(10, |q| q["basis"] = json!("rule")));
    assert!(pointer(&a).is_some());
    enter(&mut a);
    assert_eq!(held(&a), 0);
    let pick = |looked: bool| {
        let mut v = with(3, |q| {
            q["pick"] = json!([0]);
            q["basis"] = json!("rule");
        });
        if looked {
            v[0]["looked_at"] = json!(NOW);
        }
        v
    };
    let mut a = page_of(pick(false));
    assert_eq!(pointer(&a), None, "something to look at comes first");
    refresh(&mut a, pick(true));
    assert_eq!(pointer(&a), Some(1));
    enter(&mut a);
    assert_eq!(held(&a), 0);
}

/// "Done" never stands picked, whatever the assistant says, and `tab` doesn't pick it.
#[test]
fn done_is_never_picked_for_the_owner() {
    let mut a = page_of(with(6, |q| {
        q["pick"] = json!([0]);
        q["basis"] = json!("rule");
    }));
    ch(&mut a, ' ');
    press(&mut a, KeyCode::Esc);
    press(&mut a, KeyCode::Tab);
    assert_ne!(pointer(&a), Some(1));
}

/// Others in their place: the pick was not for them.
#[test]
fn a_pick_is_not_kept_for_other_options() {
    let mut a = sample(4);
    ch(&mut a, '2');
    refresh(
        &mut a,
        with(4, |q| {
            q["options"] = json!([{"label": "Delete all"}, {"label": "Delete some"}]);
            q.as_object_mut().unwrap().remove("pick");
        }),
    );
    assert_eq!(pointer(&a), None);
    enter(&mut a);
    enter(&mut a);
    assert_eq!(held(&a), 0);
    // The one that was picked, in another place, still is.
    let mut a = sample(4);
    ch(&mut a, '2');
    let turned = with(4, |q| q["options"].as_array_mut().unwrap().reverse());
    refresh(&mut a, turned);
    assert_eq!(pointer(&a), Some(1));
}

/// Words written as an own answer are the note of what is picked after, as in the tool.
#[test]
fn own_words_become_the_note_of_the_pick() {
    for by in [KeyCode::Char('1'), KeyCode::Tab] {
        let mut a = sample(4);
        ch(&mut a, '3');
        write(&mut a, "from May on");
        if by != KeyCode::Tab {
            press(&mut a, KeyCode::Up);
        }
        press(&mut a, by);
        row(&a, "3. Note: from May on");
        enter(&mut a);
        let s = screen(&a, 120, 40);
        assert!(s.contains("Yes, go ahead — from May on"), "{s}");
        let all = sent(&mut a);
        assert_eq!(all[0].picked, ["Yes, go ahead"]);
        assert_eq!(all[0].note.as_deref(), Some("from May on"));
    }
}

/// The same at one question of several, on `Submit`.
#[test]
fn a_note_of_several_is_on_submit() {
    let mut a = sample(1);
    press(&mut a, KeyCode::Left);
    ch(&mut a, '4');
    write(&mut a, "only in the EU");
    press(&mut a, KeyCode::Up);
    ch(&mut a, '1');
    press(&mut a, KeyCode::Tab);
    row(&a, "Note: only in the EU");
    row(&a, "❯ Submit answers");
    enter(&mut a);
    assert_eq!(sent(&mut a)[0].note.as_deref(), Some("only in the EU"));
}

/// An image in own words goes with the note they become.
#[test]
fn an_image_in_own_words_goes_with_the_pick() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    std::fs::write(&path, b"\x89PNG").unwrap();
    let mut a = sample(4);
    a.snap.server_capabilities.push("assistant_images".into());
    ch(&mut a, '3');
    a.add_image(path, Instant::now());
    press(&mut a, KeyCode::Esc);
    ch(&mut a, '1');
    enter(&mut a);
    let all = held_out(&mut a);
    let act = all
        .iter()
        .find(|x| matches!(x, Action::AssistantAnswers { .. }));
    assert_eq!(a.images_with(act.unwrap()).len(), 1);
}

/// Words for a question that is another now stay the owner's: they never go with the new one by
/// themselves.
#[test]
fn words_for_another_question_are_kept_and_not_sent() {
    for writing in [false, true] {
        for many in [false, true] {
            let mut a = sample(4);
            ch(&mut a, '3');
            type_text(&mut a, "from May");
            if !writing {
                press(&mut a, KeyCode::Esc);
            }
            refresh(
                &mut a,
                with(4, |q| {
                    q["question"] = json!("Which rules go?");
                    q["multi_select"] = json!(many);
                    q["pick"] = json!([0]);
                }),
            );
            if writing {
                // The line stays open under the owner's hands.
                type_text(&mut a, " on");
                let s = screen(&a, 120, 40);
                assert!(s.contains("from May on"), "{s}");
            }
            enter(&mut a);
            assert_eq!(held(&a), 0);
            row(&a, "1 kept, not sent: \"from May");
            assert!(a.assistant_unsent().concat().contains("from May"));
            enter(&mut a);
            let s = screen(&a, 120, 40);
            assert!(s.contains("1 kept, not sent"), "{s}");
            let all = sent(&mut a);
            assert_eq!((&all[0].words, &all[0].note), (&None, &None), "{all:?}");
            assert_eq!(all[0].picked, ["Yes, go ahead"]);
            // `u` brings back both.
            let mut a = sample(4);
            ch(&mut a, '3');
            write(&mut a, "from May");
            refresh(&mut a, with(4, |q| q["question"] = json!("Which rules?")));
            enter(&mut a);
            enter(&mut a);
            ch(&mut a, 'u');
            row(&a, "1 kept, not sent: \"from May\"");
            // And the owner puts them in.
            ch(&mut a, ' ');
            let yank = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
            a.handle_key(yank, Instant::now());
            press(&mut a, KeyCode::Esc);
            row(&a, "3. Note: from May");
            assert!(!screen(&a, 120, 40).contains("kept, not sent"));
            enter(&mut a);
            assert_eq!(sent(&mut a)[0].note.as_deref(), Some("from May"));
        }
    }
}

/// Asking the session takes no words: none is offered, and those there are stay.
#[test]
fn asking_first_keeps_the_owners_words() {
    let mut a = sample(7);
    ch(&mut a, ' ');
    assert!(!a.assistant.writing(), "no note there");
    assert_eq!(
        a.status.as_ref().unwrap().text,
        "asking takes no note: 5 to type an answer"
    );
    ch(&mut a, '5');
    write(&mut a, "all but location");
    press(&mut a, KeyCode::Up);
    assert!(!screen(&a, 120, 40).contains("Note:"));
    assert!(hint(&a).contains("your words are not sent"), "{}", hint(&a));
    enter(&mut a);
    let s = screen(&a, 120, 40);
    assert!(s.contains("1 kept, not sent"), "{s}");
    let all = held_out(&mut a);
    assert!(all.iter().any(|x| matches!(x, Action::AssistantAsk(7))));
    assert!(a.assistant_unsent().concat().contains("all but location"));
}

/// `r` is `space`.
#[test]
fn r_writes_where_space_does() {
    let mut a = sample(4);
    let mut b = sample(4);
    ch(&mut a, 'r');
    ch(&mut b, ' ');
    for x in [&mut a, &mut b] {
        type_text(x, "abc");
    }
    assert_eq!(lines_of(&a, 120, 40), lines_of(&b, 120, 40));
    row(&a, "3. Note: abc");
    enter(&mut a);
    let all = sent(&mut a);
    assert_eq!(all[0].picked, ["Yes, go ahead"]);
    assert_eq!(all[0].note.as_deref(), Some("abc"));
    // On the card too, and where boxes are ticked.
    let mut a = sample(4);
    press(&mut a, KeyCode::Right);
    ch(&mut a, 'r');
    type_text(&mut a, "abc");
    assert!(screen(&a, 120, 40).contains("3. Note: abc"));
    let mut a = sample(2);
    ch(&mut a, 'r');
    assert!(!a.assistant.writing());
    assert!(screen(&a, 120, 40).contains("1. [✔]"));
}

/// Nobody knows whether it arrived: that is said, and where to look before it goes again.
#[test]
fn an_answer_nobody_confirmed_is_not_called_unsent() {
    let mut a = sample(4);
    enter(&mut a);
    assert_eq!(sent(&mut a).len(), 1);
    a.assistant_restore(4, "x".into(), UNCONFIRMED.into(), true, Instant::now());
    let h = hint(&a);
    assert_eq!(
        h,
        "it may have arrived: o opens the session · tab to send it again"
    );
    let s = screen(&a, 80, 24);
    assert!(s.contains("it may have arrived"), "{s}");
    assert!(!s.contains("not sent"), "{s}");
}

/// An act nobody has a word for is said before it goes, and while `u` takes it back.
#[test]
fn something_that_lasts_is_said_to_the_end() {
    let act = |q: &mut Value| {
        q["question"] = json!("Close the books for May?");
        q["options"] = json!([{"label": "Close them"}, {"label": "Not now"}]);
        q["pick"] = json!([0]);
        q["lasting"] = json!(true);
    };
    for (key, says) in [
        ('1', "does something that lasts"),
        ('2', "may do something that lasts"),
    ] {
        for (w, h) in [(120, 40), (80, 24)] {
            let mut v = with(4, act);
            v.extend(samples("needs_you", &[14]));
            let mut a = page_of(v);
            sized(&mut a, w, h);
            ch(&mut a, key);
            assert!(screen(&a, w, h).contains(&format!("enter {says}")));
            enter(&mut a);
            let all = lines_of(&a, w, h);
            let line = &all[row_with(&all, "Coupon stacking")];
            assert!(line.contains(says), "{line}");
            assert!(footer(&a).contains(says), "{}", footer(&a));
        }
    }
}

/// What an act named only on the way to the question says of an answer: that it is mentioned. A yes
/// may be to that act.
#[test]
fn an_act_on_the_way_to_the_question_is_not_what_an_answer_does() {
    const WAY: &str =
        "The spring sale needs three small changes, and only one can go first. All three are \
                       drafts: none of them is wired in, tested or deployed yet, and each of them \
                       stands by itself, so any order works.";
    let act = |ask: &str, first: &str| {
        let (q, first) = (format!("{WAY} {ask}"), first.to_owned());
        move |d: &mut Value| {
            d["question"] = json!(q);
            d["header"] = json!("First");
            d["options"] = json!([{"label": first}, {"label": "The guide"}]);
            d["pick"] = json!([0]);
            d["lasting"] = json!(true);
        }
    };
    for (ask, first, lasts) in [
        ("Which change goes first?", "The banner", false),
        ("Shall I go ahead?", "Yes", true),
        ("Which one do I deploy first?", "The banner", true),
        ("Which change goes first?", "Deploy the banner", true),
    ] {
        let mut a = page_of(with(4, act(ask, first)));
        sized(&mut a, 120, 40);
        ch(&mut a, '1');
        let s = screen(&a, 120, 40);
        let says = s.contains("something that lasts") || s.contains("can't be undone");
        assert_eq!(says, lasts, "{ask} {first}: {s}");
        assert!(lasts || s.contains("mentions a deploy"), "{s}");
    }
}

fn moved_on(a: &mut App, id: i64) {
    let why = "the session has moved on".to_owned();
    a.assistant_conflict(id, "x".into(), why, Instant::now());
}

/// `y` sends past the refusal, but never what was not seen.
#[test]
fn send_anyway_is_for_what_was_seen() {
    let asked = || {
        let mut a = sample(4);
        enter(&mut a);
        assert_eq!(sent(&mut a).len(), 1);
        moved_on(&mut a, 4);
        press(&mut a, KeyCode::Tab);
        enter(&mut a);
        assert!(a.assistant.confirming());
        a
    };
    let mut a = asked();
    ch(&mut a, 'y');
    let all = held_out(&mut a);
    let forced = |x: &Action| matches!(x, Action::AssistantAnswers { force: true, .. });
    assert!(all.iter().any(forced), "{all:?}");
    let mut a = asked();
    refresh(
        &mut a,
        with(4, |q| {
            q["options"][0]["description"] = json!("Deletes them.")
        }),
    );
    ch(&mut a, 'y');
    assert_eq!(goes(&mut a), 0);
    assert_eq!(a.status.as_ref().unwrap().text, LOOK);
}

/// However little room there is, the question and what `enter` does are in sight, or it sends
/// nothing.
#[test]
fn enter_sends_only_what_is_in_sight() {
    let many = |q: &mut Value| {
        let all = (1..=14).map(|n| json!({"label": format!("Item {n}"), "description": "Long."}));
        q["options"] = all.collect();
        q["lasting"] = json!(true);
        q["question"] = json!("Close the books for May, for all of the shops there are?");
    };
    for card in [false, true] {
        for h in 8..=40 {
            for w in [60, 80, 120] {
                let mut v = with(4, many);
                v.extend(samples("needs_you", &[14, 5]));
                let mut a = page_of(v);
                if card {
                    press(&mut a, KeyCode::Right);
                }
                sized(&mut a, w, h);
                ch(&mut a, '9');
                let s: String = screen(&a, w, h).split_whitespace().collect();
                let seen = s.contains("Closethebooks") && s.contains("shopsthereare?");
                let seen = seen && s.contains("dosomethingthatlasts") && s.contains("9.Item9");
                enter(&mut a);
                assert!(seen || h < 20, "{w}x{h}, card {card}: {s}");
                let went = goes(&mut a);
                assert_eq!(went, usize::from(seen), "{w}x{h}, card {card}: {s}");
                if !seen {
                    let said = &a.status.as_ref().unwrap().text;
                    let all = [
                        "the window is too small to show it all: not sent",
                        "all of its question: read it, then enter",
                        "not all of it was on screen: look again",
                    ];
                    assert!(all.contains(&said.as_str()), "{said}");
                }
            }
        }
    }
}

/// That the window is too small is said only while it is.
#[test]
fn too_small_is_said_while_it_is() {
    // As the event loop does.
    let resize = |a: &mut App, w: u16, h: u16| {
        sized(a, w, h);
        screen(a, w, h);
        a.assistant_fits();
    };
    for card in [false, true] {
        let mut a = page_of(with(4, |q| q["lasting"] = json!(true)));
        if card {
            press(&mut a, KeyCode::Right);
        }
        sized(&mut a, 80, 10);
        ch(&mut a, '1');
        screen(&a, 80, 10);
        enter(&mut a);
        let says = |a: &App| {
            let said = a.status.as_ref().map(|s| s.text.as_str());
            said == Some("the window is too small to show it all: not sent")
        };
        assert!(
            says(&a),
            "card {card}: {:?}",
            a.status.as_ref().map(|s| &s.text)
        );
        resize(&mut a, 80, 11);
        assert!(says(&a), "still too small, card {card}");
        resize(&mut a, 120, 40);
        assert!(a.status.is_none(), "card {card}");
        // Nothing else that is said goes with it.
        a.set_status("the machine is offline", true, Instant::now());
        resize(&mut a, 120, 41);
        assert!(a.status.is_some());
    }
}

/// On the card too what is picked comes in sight.
#[test]
fn the_card_follows_the_pointer() {
    let mut a = page_of(with(4, |q| {
        let all = (1..=14).map(|n| json!({"label": format!("Item {n}"), "description": "Long."}));
        q["options"] = all.collect();
    }));
    press(&mut a, KeyCode::Right);
    sized(&mut a, 80, 24);
    for (key, item) in [('9', 9), ('1', 1), ('7', 7)] {
        ch(&mut a, key);
        let s = screen(&a, 80, 24);
        assert!(s.contains(&format!("{item}. Item {item}")), "{s}");
        assert!(s.contains("Turn coupon stacking off"), "{s}");
    }
    for _ in 0..9 {
        press(&mut a, KeyCode::Down);
        assert!(screen(&a, 80, 24).lines().any(|l| l.starts_with(" ❯ ")));
    }
}

/// `enter` sends all answers from any tab: that they go as one message is said on each.
#[test]
fn one_message_is_said_wherever_enter_sends() {
    let mut v = samples("needs_you", &[1]);
    v[0]["hook"] = json!(false);
    for q in v[0]["brief"]["dialog"].as_array_mut().unwrap() {
        q["whose"] = json!("its");
    }
    let mut a = page_of(v);
    press(&mut a, KeyCode::Tab);
    row(&a, "goes as one message");
    ch(&mut a, '1');
    row(&a, "enter for all 3 answers");
    enter(&mut a);
    assert_eq!(held(&a), 0, "it only opens Submit");
    row(&a, "goes as one message");
}

/// A field of a type nobody expects costs that field, and never the whole page.
#[test]
fn one_wrong_field_costs_no_list() {
    use crate::fleet::view::assistant::Overview;
    let good = samples("needs_you", &[4, 5]);
    let read = |v: &[Value]| -> Overview {
        serde_json::from_value(json!({"needs_you": v, "jobs": null})).unwrap()
    };
    let whole = read(&good);
    for (field, bad) in [
        ("hook", json!(null)),
        ("answers", json!({})),
        ("since", json!("x")),
        ("asked", json!([1])),
        ("unread", json!(true)),
        ("looks", json!(null)),
        ("level", json!("beyond")),
    ] {
        let mut v = good.clone();
        v[0][field] = bad;
        let ov = read(&v);
        assert_eq!(ov.needs_you.len(), 2, "{field}");
        assert_eq!(ov.needs_you[0].brief, whole.needs_you[0].brief, "{field}");
        assert_eq!(ov.needs_you[1], whole.needs_you[1], "{field}");
    }
    let mut v = good.clone();
    v[0]["brief"]["job_where"] = json!(7);
    let ov = read(&v);
    let dialog = |ov: &Overview| ov.needs_you[0].brief.as_ref().unwrap().dialog.clone();
    assert_eq!(dialog(&ov), dialog(&whole));
    // One of a dialog that can't be read is none of it.
    v[0]["brief"]["dialog"][0]["multi_select"] = json!(null);
    assert!(dialog(&read(&v)).is_empty());
}

/// What is printed after the view closed has every word of the owner's, and no mark that turns it
/// around.
#[test]
fn the_quit_lines_have_the_words_of_a_dialog() {
    let mut a = sample(4);
    ch(&mut a, '3');
    write(&mut a, "from\u{202e} May\u{2067} on\u{200f}");
    let all = a.assistant_unsent();
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(all[0].contains("\"from May on\""), "{all:?}");
}

/// Its decision closed: the owner's words are still there, for the session.
#[test]
fn words_of_a_closed_decision_stay() {
    let mut a = page_of(samples("needs_you", &[4, 14]));
    ch(&mut a, '3');
    write(&mut a, "from May");
    go(&mut a, 14);
    refresh(&mut a, samples("needs_you", &[14]));
    assert!(a.assistant_unsent().concat().contains("from May"));
    assert!(screen(&a, 120, 40).contains("your words, not sent"));
}

/// The answer comes back while the owner writes more to its session: both are there.
#[test]
fn what_was_written_meanwhile_stays() {
    for writing in [false, true] {
        let mut a = page_of(samples("needs_you", &[4, 14]));
        ch(&mut a, '3');
        type_text(&mut a, "from May");
        enter(&mut a);
        assert_eq!(sent(&mut a).len(), 1);
        a.assistant_sent(4, Instant::now());
        go(&mut a, 4);
        ch(&mut a, ' ');
        type_text(&mut a, "and tell Kim");
        if !writing {
            press(&mut a, KeyCode::Esc);
        }
        let why = "the session's machine is offline".to_owned();
        a.assistant_restore(4, "x".into(), why, false, Instant::now());
        if writing {
            type_text(&mut a, " today");
            press(&mut a, KeyCode::Esc);
        }
        let s = screen(&a, 120, 40);
        assert!(s.contains("from May"), "{writing}: {s}");
        assert!(s.contains("and tell Kim"), "{writing}: {s}");
        assert!(!writing || s.contains("Kim today"), "{s}");
        let quit = a.assistant_unsent().concat();
        assert!(quit.contains("from May") && quit.contains("Kim"), "{quit}");
    }
}

/// The same where they are in its dialog; they go with nothing by themselves.
#[test]
fn words_in_the_dialog_meanwhile_are_kept_aside() {
    let mut a = sample(4);
    enter(&mut a);
    assert_eq!(sent(&mut a).len(), 1);
    a.write_meanwhile(4, "and tell Kim");
    let why = "the session's machine is offline".to_owned();
    a.assistant_restore(4, "x".into(), why, false, Instant::now());
    row(&a, "1 kept, not sent: \"and tell Kim\"");
    press(&mut a, KeyCode::Tab);
    enter(&mut a);
    assert_eq!(sent(&mut a)[0].note, None);
}

/// The answer nobody confirmed did arrive, while the owner wrote on in its dialog.
#[test]
fn what_was_written_after_a_lost_answer_stays() {
    for writing in [false, true] {
        let mut a = page_of(samples("needs_you", &[4, 14]));
        enter(&mut a);
        assert_eq!(sent(&mut a).len(), 1);
        a.assistant_restore(4, "x".into(), UNCONFIRMED.into(), true, Instant::now());
        go(&mut a, 14);
        go(&mut a, 4);
        ch(&mut a, ' ');
        type_text(&mut a, "and tell Kim");
        if !writing {
            press(&mut a, KeyCode::Esc);
        }
        a.assistant_settled(4, Some(true), Instant::now());
        if writing {
            type_text(&mut a, " today");
        }
        let quit = a.assistant_unsent().concat();
        let words = ["and tell Kim", "and tell Kim today"][usize::from(writing)];
        assert!(quit.contains(&format!("\"{words}\"")), "{quit}");
        assert!(screen(&a, 120, 40).contains(words));
        assert_eq!(goes(&mut a), 0);
    }
}

/// What the server only noted is not said to be sent.
#[test]
fn what_is_only_noted_did_not_go() {
    use crate::fleet::view::{answer_went, Msg};
    let went = |sent_as: &str, n: usize| answer_went(4, n, &json!({"sent_as": sent_as}));
    assert!(matches!(went("kept", 1), Msg::AssistantKept { id: 4 }));
    assert!(matches!(went("kept", 3), Msg::AssistantKept { .. }));
    assert!(matches!(went("answers", 3), Msg::AssistantSent { .. }));
    assert!(matches!(went("message", 1), Msg::AssistantSent { .. }));
    assert!(matches!(went("message", 2), Msg::AssistantSentAsOne { .. }));
    for (n, sent_as) in [(1, "message"), (2, "message"), (2, "answers")] {
        let v = json!({"sent_as": sent_as, "in_front": "You asked: \"Now?\""});
        let (Msg::AssistantSent { in_front, .. } | Msg::AssistantSentAsOne { in_front, .. }) =
            answer_went(4, n, &v)
        else {
            panic!("it went");
        };
        assert_eq!(in_front.as_deref(), v["in_front"].as_str());
    }
    let mut a = page_with(samples("needs_you", &[4]), vec![], vec![]);
    enter(&mut a);
    a.assistant_kept(4, Instant::now());
    let s = screen(&a, 120, 40);
    assert!(!s.contains("sent 0"), "{s}");
}
