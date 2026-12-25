//! Where the pointer stands on the text field of a question every letter is text, until `esc`.

use super::asked::{asks, at, SMALL, THREE};
use super::dialog::{pointer, sent};
use super::gate::{by_hand, draw, keys, refresh, status, went, WIDE};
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

/// On the last row of a question with options a letter begins the text, and a digit still picks.
#[test]
fn the_last_row_takes_letters_and_digits_pick() {
    for any in [false, true] {
        let on_last = || {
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
            let s = draw(&a, WIDE);
            assert!(
                s.contains("type your answer · 1-") && s.contains("esc for other keys"),
                "{s}"
            );
            a
        };
        let mut a = on_last();
        types(&mut a, "or neither, 2?");
        assert_eq!(answered(&mut a), "or neither, 2?");
        let mut a = on_last();
        keys(&mut a, WIDE, &[KeyCode::Char('2'), KeyCode::Enter]);
        assert_eq!(sent(&mut a)[0].picked, ["The size guide"]);
        let mut a = on_last();
        keys(&mut a, WIDE, &[KeyCode::Esc, KeyCode::Char('?')]);
        assert!(a.help);
        // On an option they are commands, as ever.
        let mut a = on_last();
        keys(&mut a, WIDE, &[KeyCode::Up, KeyCode::Char('?')]);
        assert!(a.help);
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
