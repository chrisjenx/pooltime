//! Where the pointer stands on the text field of a question every letter is text, until `esc`.

use super::asked::{asks, at, SMALL, THREE};
use super::dialog::{pointer, sent};
use super::gate::{by_hand, draw, draw_at, keys, refresh, status, went, WIDE};
use super::*;

const Q: &str = "What are the dates of the sale?";
const HINT: &str = "type your answer · esc for other keys";

/// A question with only a text field, that no option is made for.
fn bare() -> Value {
    let mut v = asks(Q, &[]);
    for k in ["pick", "basis"] {
        v["brief"]["dialog"][0].as_object_mut().unwrap().remove(k);
    }
    v
}

fn types(a: &mut App, text: &str) {
    for c in text.chars() {
        let shift = if c.is_uppercase() {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        a.handle_key(KeyEvent::new(KeyCode::Char(c), shift), Instant::now());
        draw(a, WIDE);
    }
}

fn answered(a: &mut App) -> String {
    draw(a, WIDE);
    keys(a, WIDE, &[KeyCode::Enter]);
    let all = sent(a);
    assert_eq!(all.len(), 1, "{}: {}", status(a), draw(a, WIDE));
    all[0].words.clone().unwrap_or_default()
}

/// Whatever comes first is the first of the answer: a letter that is a command elsewhere, too.
#[test]
fn the_first_letter_is_the_first_of_the_answer() {
    let all = ('a'..='z').chain('A'..='Z').chain("?/1290-(\"é日".chars());
    for card in [false, true] {
        for c in all.clone() {
            let mut a = by_hand(at(bare(), WIDE), WIDE);
            if card {
                keys(&mut a, WIDE, &[KeyCode::Right]);
            }
            let text = format!("{c}rom 1 March, ox?");
            types(&mut a, &text);
            assert_eq!(a.assistant.card_open(), card, "{c}");
            assert!(!a.help, "{c}");
            assert_eq!(answered(&mut a), text, "card {card}");
        }
    }
    let mut a = by_hand(at(bare(), WIDE), WIDE);
    types(&mut a, "From 1 March");
    assert_eq!(answered(&mut a), "From 1 March");
}

/// The hint says so, and no other key that would be text is offered.
#[test]
fn the_hint_and_the_footer_say_what_keys_do() {
    for size in [WIDE, SMALL] {
        let mut a = by_hand(at(bare(), size), size);
        assert!(draw(&a, size).contains(HINT), "{}", draw(&a, size));
        for letter in ["o session", "x off", "? keys", " ?"] {
            assert!(!footer(&a).contains(letter), "{}", footer(&a));
        }
        assert!(footer(&a).contains("← back"), "{}", footer(&a));
        keys(&mut a, size, &[KeyCode::Esc]);
        assert!(
            draw(&a, size).contains("space to type your answer"),
            "{}",
            draw(&a, size)
        );
        assert!(footer(&a).contains('?'), "{}", footer(&a));
    }
}

/// A key that the reason names is one only after `esc`.
#[test]
fn the_reason_names_no_letter_as_a_key() {
    let mut v = bare();
    v["level"] = json!("watch");
    v["brief"]["dialog"][0]
        .as_object_mut()
        .unwrap()
        .remove("why");
    let mut a = by_hand(at(v, WIDE), WIDE);
    assert!(
        draw(&a, WIDE).contains("at watch: esc, then l changes that"),
        "{}",
        draw(&a, WIDE)
    );
    types(&mut a, "From");
    let s = draw(&a, WIDE);
    assert!(s.contains("at watch: esc, then l changes that"), "{s}");
    keys(&mut a, WIDE, &[KeyCode::Esc]);
    assert!(draw(&a, WIDE).contains("at watch: l changes that"));
}

/// After `esc` the letters are commands again; the next `esc` goes back.
#[test]
fn esc_leaves_the_field() {
    let left = || {
        let mut a = by_hand(at(bare(), WIDE), WIDE);
        keys(&mut a, WIDE, &[KeyCode::Esc]);
        assert!(a.assistant.on_page());
        a
    };
    let mut a = left();
    keys(&mut a, WIDE, &[KeyCode::Char('?')]);
    assert!(a.help);
    let mut a = left();
    assert!(matches!(
        later(&mut a, KeyCode::Char('x')),
        Action::AssistantDismiss(9)
    ));
    let mut a = left();
    assert!(!matches!(later(&mut a, KeyCode::Char('o')), Action::None) || !status(&a).is_empty());
    assert!(!draw(&a, WIDE).contains("1. o"));
    let mut a = left();
    keys(&mut a, WIDE, &[KeyCode::Esc]);
    assert!(!a.assistant.on_page());
    // `space`, or its number, is in it again.
    for k in [' ', 'r'] {
        let mut a = left();
        keys(&mut a, WIDE, &[KeyCode::Char(k)]);
        types(&mut a, "ox");
        assert_eq!(answered(&mut a), "ox");
    }
    // The same with words in it: they stay.
    let mut a = by_hand(at(bare(), WIDE), WIDE);
    types(&mut a, "March");
    keys(
        &mut a,
        WIDE,
        &[KeyCode::Esc, KeyCode::Char('?'), KeyCode::Char('?')],
    );
    assert!(
        !a.help && draw(&a, WIDE).contains("1. March"),
        "{}",
        draw(&a, WIDE)
    );
    assert_eq!(answered(&mut a), "March");
}

/// The decision that stands first on the page.
fn first(a: &App) -> i64 {
    let s = screen(a, 120, 40);
    let at = |t: &str| s.find(t).unwrap_or(usize::MAX);
    if at("Coupon stacking") < at("What are the dates") {
        4
    } else {
        9
    }
}

/// With nothing in it the keys that move do so, also once it was opened with `space`.
#[test]
fn an_empty_field_holds_no_key() {
    for opened in [false, true] {
        let two = || {
            let mut next = super::dialog::samples("needs_you", &[4]).remove(0);
            next["created_at"] = json!(NOW - 1000);
            let mut a = by_hand(super::dialog::page_of(vec![bare(), next]), WIDE);
            super::dialog::go(&mut a, 9);
            draw(&a, WIDE);
            if opened {
                keys(&mut a, WIDE, &[KeyCode::Char(' ')]);
            }
            a
        };
        let mut a = two();
        keys(&mut a, WIDE, &[KeyCode::Down, KeyCode::Up, KeyCode::Up]);
        // It is one of the two, whichever is first.
        assert!(
            !a.assistant.writing() && a.assistant.card_id() == Some(first(&two())),
            "opened {opened}"
        );
        let mut a = two();
        keys(&mut a, WIDE, &[KeyCode::Right]);
        assert!(a.assistant.card_open(), "opened {opened}");
        let mut a = two();
        keys(&mut a, WIDE, &[KeyCode::Left]);
        assert!(!a.assistant.on_page(), "opened {opened}");
        let mut a = two();
        keys(&mut a, WIDE, &[KeyCode::Tab]);
        assert!(
            status(&a).contains("no pick here: type your answer"),
            "{}",
            status(&a)
        );
        let ctrl = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert_eq!(two().handle_key(ctrl, Instant::now()), Action::PasteImage);
        let mut a = two();
        keys(&mut a, WIDE, &[KeyCode::Esc]);
        assert!(
            a.assistant.on_page() && !a.assistant.writing(),
            "opened {opened}"
        );
        assert!(!draw(&a, WIDE).contains(HINT));
    }
}

/// Three options, with the pointer on the row to type on.
fn on_last(any: bool) -> App {
    let mut v = asks("Which goes first?", &THREE);
    v["brief"]["dialog"][0]["multi_select"] = json!(any);
    v["asked"]["dialog"][0]["multi_select"] = json!(any);
    v["brief"]["dialog"][0]["pick"] = json!([]);
    let mut a = by_hand(at(v, WIDE), WIDE);
    for _ in 0..9 {
        if pointer(&a) == Some(4) {
            break;
        }
        keys(&mut a, WIDE, &[KeyCode::Down]);
    }
    a
}

/// On the last row of a question with options everything typed is the text, digits too, also after
/// `esc`. The arrows leave it, and elsewhere a digit picks.
#[test]
fn the_last_row_takes_letters_and_digits() {
    for any in [false, true] {
        let s = draw(&on_last(any), WIDE);
        assert!(s.contains("type your answer · ↑ for the options"), "{s}");
        for text in ["or neither, 2?", "30 days", "2", "1st of March"] {
            for esc in [false, true] {
                let mut a = on_last(any);
                // After `esc` a letter is a command, a digit never is.
                if esc && !text.starts_with(|c: char| c.is_ascii_digit()) {
                    continue;
                }
                if esc {
                    keys(&mut a, WIDE, &[KeyCode::Esc]);
                    let s = draw(&a, WIDE);
                    assert!(!s.contains("to pick") && !s.contains("to toggle"), "{s}");
                }
                types(&mut a, text);
                assert_eq!(answered(&mut a), text, "any {any}, esc {esc}");
            }
        }
        let mut a = on_last(any);
        keys(&mut a, WIDE, &[KeyCode::Up, KeyCode::Char('2')]);
        assert_eq!(pointer(&a), Some(2));
        keys(&mut a, WIDE, &[KeyCode::Enter]);
        assert_eq!(sent(&mut a)[0].picked, ["The size guide"]);
        let mut a = on_last(any);
        keys(&mut a, WIDE, &[KeyCode::Esc, KeyCode::Char('?')]);
        assert!(a.help);
        // On an option they are commands, as ever.
        let mut a = on_last(any);
        keys(&mut a, WIDE, &[KeyCode::Up, KeyCode::Char('?')]);
        assert!(a.help);
    }
}

/// An answer that came back is one `tab` away; until then nothing typed changes a pick.
#[test]
fn a_digit_on_an_answer_that_came_back_is_text() {
    let mut a = on_last(false);
    types(&mut a, "in");
    assert_eq!(answered(&mut a), "in");
    a.assistant_conflict(9, "in".into(), "it moved on".into(), Instant::now());
    let s = draw(&a, WIDE);
    assert!(s.contains("tab for what you gave here"), "{s}");
    types(&mut a, "30 days");
    let s = draw(&a, WIDE);
    assert!(s.contains("4. in"), "{s}");
    assert!(s.contains("in30 days"), "{s}");
}

/// The line under the page says `/` starts new work only where it does.
#[test]
fn the_bar_says_what_the_slash_does() {
    let bar = |a: &App| draw(a, WIDE).lines().last().unwrap().trim().to_owned();
    let line = |a: &App| {
        let s = draw(a, WIDE);
        let l = s.lines().find(|l| l.contains("to start new work"));
        l.unwrap_or_else(|| panic!("{} {s}", bar(a))).to_owned()
    };
    let mut a = by_hand(at(bare(), WIDE), WIDE);
    assert!(
        line(&a).starts_with("❯ esc, then / to start"),
        "{}",
        line(&a)
    );
    types(&mut a, "x");
    assert!(
        line(&a).starts_with("❯ esc, then / to start"),
        "{}",
        line(&a)
    );
    keys(&mut a, WIDE, &[KeyCode::Esc]);
    assert!(line(&a).starts_with("❯ / to start"), "{}", line(&a));
}

/// `n` that is held, or pressed after `esc`, is no answer and no command: the y/n is what it was for.
#[test]
fn a_no_does_not_run_on_into_the_answer() {
    for first in [KeyCode::Char('n'), KeyCode::Esc] {
        for then in ['n', 'y', 'N'] {
            let mut a = by_hand(at(bare(), WIDE), WIDE);
            types(&mut a, "ok");
            assert_eq!(answered(&mut a), "ok");
            a.assistant_conflict(9, "ok".into(), "it moved on".into(), Instant::now());
            keys(&mut a, WIDE, &[KeyCode::Tab, KeyCode::Enter]);
            assert!(a.assistant.confirming());
            let mut t = Instant::now() + Duration::from_secs(300);
            let mut key = |a: &mut App, k: KeyCode, ms: u64| {
                t += Duration::from_millis(ms);
                a.handle_key(KeyEvent::new(k, KeyModifiers::NONE), t);
                draw(a, WIDE);
            };
            key(&mut a, first, 0);
            assert!(!a.assistant.confirming());
            // Longer than any wait: it is held.
            for n in 0..60 {
                key(&mut a, KeyCode::Char(then), if n == 0 { 500 } else { 50 });
            }
            assert!(
                !draw(&a, WIDE).contains(&format!("ok{then}")),
                "{first:?} {then}"
            );
            assert!(!a.assistant.writing());
            // Let go of, it is a letter again; and so is another one at once.
            key(&mut a, KeyCode::Char(then), 2000);
            assert!(
                draw(&a, WIDE).contains(&format!("ok{then}")),
                "{first:?} {then}"
            );
        }
    }
}

/// The question closes while the owner is about to type: the letter is no command on what is there now.
#[test]
fn a_letter_after_a_question_closed_is_no_command() {
    let next = super::dialog::samples("needs_you", &[4]).remove(0);
    for c in ['x', 'o', '?', '/', 'u', 'l', '2'] {
        for drawn in [false, true] {
            let mut a = by_hand(super::dialog::page_of(vec![bare(), next.clone()]), WIDE);
            super::dialog::go(&mut a, 9);
            draw(&a, WIDE);
            let t = Instant::now() + Duration::from_secs(300);
            a.handle_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE), t);
            draw(&a, WIDE);
            refresh(&mut a, vec![next.clone()]);
            let soon = t + Duration::from_millis(100);
            let before = drawn.then(|| draw_at(&a, WIDE, soon));
            let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
            let did = a.handle_key(key, t + Duration::from_millis(400));
            assert!(matches!(did, Action::None), "{c}: {did:?}");
            assert!(!a.help && !a.assistant.on_line(), "{c}");
            assert!(status(&a).contains("press again"), "{c}: {}", status(&a));
            if let Some(before) = before {
                let after = draw_at(&a, WIDE, soon + Duration::from_millis(400));
                let page = |s: &str| s.lines().take(35).collect::<Vec<_>>().join("\n");
                assert_eq!(page(&before), page(&after), "{c}");
            }
            // Pressed again it is.
            if c == '?' {
                a.handle_key(key, t + Duration::from_secs(4));
                assert!(a.help);
            }
        }
    }
}

/// A pasted text and an image go into it.
#[test]
fn a_paste_goes_into_the_field() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    std::fs::write(&path, b"\x89PNG").unwrap();
    for esc in [false, true] {
        let mut a = by_hand(at(bare(), WIDE), WIDE);
        let of = crate::fleet::proto::server_capability::ASSISTANT_IMAGES.to_owned();
        a.snap.server_capabilities.push(of);
        if esc {
            keys(&mut a, WIDE, &[KeyCode::Esc]);
        }
        a.paste("From 1 March ", Instant::now());
        a.add_image(path.clone(), Instant::now());
        types(&mut a, "x");
        assert_eq!(answered(&mut a), "From 1 March [Image #1] x");
    }
}

/// What was typed goes only once it was drawn, and not after another question came.
#[test]
fn typed_words_pass_the_gate() {
    let mut a = by_hand(at(bare(), WIDE), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 0);
    assert!(status(&a).contains("type your answer"), "{}", status(&a));
    let mut a = by_hand(at(bare(), WIDE), WIDE);
    ch(&mut a, 'o');
    later(&mut a, KeyCode::Enter);
    assert_eq!(went(&mut a), 0, "not drawn");
    draw(&a, WIDE);
    later(&mut a, KeyCode::Enter);
    assert_eq!(went(&mut a), 1);
    let mut a = by_hand(at(bare(), WIDE), WIDE);
    types(&mut a, "ok");
    let mut other = bare();
    for of in ["brief", "asked"] {
        other[of]["dialog"][0]["question"] = json!("Shall I delete them?");
    }
    refresh(&mut a, vec![other]);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 0, "{}", draw(&a, WIDE));
}

/// An answer that is held is taken back with `esc`, then `u`, and its row says that.
#[test]
fn u_is_a_letter_there_too() {
    let next = super::dialog::samples("needs_you", &[4]).remove(0);
    let mut a = by_hand(super::dialog::page_of(vec![next, bare()]), WIDE);
    super::dialog::go(&mut a, 4);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(a.assistant.card_id(), Some(9));
    let s = draw(&a, WIDE);
    assert!(
        s.contains("esc, then u takes it back") && s.contains("esc, u take back"),
        "{s}"
    );
    keys(&mut a, WIDE, &[KeyCode::Esc]);
    assert!(
        draw(&a, WIDE).contains("u take it back"),
        "{}",
        draw(&a, WIDE)
    );
    keys(&mut a, WIDE, &[KeyCode::Char('u')]);
    assert_eq!(went(&mut a), 0);
    assert_eq!(a.assistant.card_id(), Some(4));
}

/// `y` sends past a refusal, and is no letter while that is asked.
#[test]
fn y_is_no_letter_while_it_is_asked() {
    let mut a = by_hand(at(bare(), WIDE), WIDE);
    types(&mut a, "ok");
    assert_eq!(answered(&mut a), "ok");
    let why = "the session has moved on".to_owned();
    a.assistant_conflict(9, "ok".into(), why, Instant::now());
    keys(&mut a, WIDE, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(a.assistant.confirming(), "{}", draw(&a, WIDE));
    keys(&mut a, WIDE, &[KeyCode::Char('y')]);
    let all = held_out(&mut a);
    let forced = |x: &Action| matches!(x, Action::AssistantAnswers { force: true, text, .. } if text.contains("ok") && !text.contains("oky"));
    assert!(all.iter().any(forced), "{all:?}");
}

/// An answer that came back is taken up with `tab`: until then a letter is a command.
#[test]
fn a_letter_on_an_answer_that_came_back_is_a_command() {
    let mut a = by_hand(at(bare(), WIDE), WIDE);
    types(&mut a, "ok");
    assert_eq!(answered(&mut a), "ok");
    a.assistant_conflict(9, "ok".into(), "it moved on".into(), Instant::now());
    draw(&a, WIDE);
    keys(&mut a, WIDE, &[KeyCode::Char('?')]);
    assert!(a.help && !a.assistant.writing(), "{}", draw(&a, WIDE));
    keys(&mut a, WIDE, &[KeyCode::Char('?'), KeyCode::Tab]);
    types(&mut a, "?");
    assert!(!a.help && draw(&a, WIDE).contains("1. ok?"));
}

/// `esc` is for the row it was pressed on: come back to, a letter is text there again.
#[test]
fn a_move_ends_what_esc_did() {
    let mut a = on_last(false);
    keys(&mut a, WIDE, &[KeyCode::Esc]);
    assert!(draw(&a, WIDE).contains("space to type your answer · ↑ for the options"));
    keys(&mut a, WIDE, &[KeyCode::Up, KeyCode::Down]);
    assert_eq!(pointer(&a), Some(4));
    types(&mut a, "or none");
    assert_eq!(answered(&mut a), "or none");
}

/// A box ticked beside the assistant's own is said as that.
#[test]
fn a_box_more_is_said() {
    let mut v = asks("Which go out?", &THREE);
    for of in ["brief", "asked"] {
        v[of]["dialog"][0]["multi_select"] = json!(true);
    }
    v["brief"]["dialog"][0]["pick"] = json!([0]);
    let mut a = by_hand(at(v, WIDE), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Char('3')]);
    let s = draw(&a, WIDE);
    assert!(s.contains("You added 3."), "{s}");
}
