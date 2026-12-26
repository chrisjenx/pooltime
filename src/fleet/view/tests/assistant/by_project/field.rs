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

/// `a` with the y/n asked about its answer "ok".
fn asked_anyway() -> App {
    let mut a = by_hand(at(bare(), WIDE), WIDE);
    types(&mut a, "ok");
    assert_eq!(answered(&mut a), "ok");
    a.assistant_conflict(9, "ok".into(), "it moved on".into(), Instant::now());
    keys(&mut a, WIDE, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(a.assistant.confirming());
    a
}

/// Letters of `text` at a hand's pace from `t` on, each with a frame after it.
fn types_from(a: &mut App, text: &str, mut t: Instant) -> Instant {
    for c in text.chars() {
        t += Duration::from_millis(120);
        a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), t);
        draw_at(a, WIDE, t);
    }
    t
}

/// `n` that is held is no word of the answer: only the y/n was asked.
#[test]
fn a_no_that_is_held_does_not_run_on_into_the_answer() {
    use crossterm::event::KeyEventKind;
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let mut a = asked_anyway();
        let mut t = Instant::now() + Duration::from_secs(300);
        let n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
        a.handle_key(n, t);
        draw_at(&a, WIDE, t);
        assert!(!a.assistant.confirming());
        // Longer than any wait.
        for k in 0..60 {
            t += Duration::from_millis(if k == 0 { 500 } else { 50 });
            a.handle_key(KeyEvent::new_with_kind(n.code, n.modifiers, kind), t);
        }
        assert!(!draw_at(&a, WIDE, t).contains("okn"), "{kind:?}");
        assert!(!a.assistant.writing());
        // Let go of, it is a letter again.
        t += Duration::from_secs(1);
        a.handle_key(n, t);
        assert!(draw_at(&a, WIDE, t).contains("okn"), "{kind:?}");
    }
}

/// What is typed right after the y/n is the answer's: only the same key may still be held, and not once the
/// terminal said that it was let go of.
#[test]
fn words_right_after_a_no_lose_no_letter() {
    let start = Instant::now() + Duration::from_secs(300);
    let key = |c| KeyEvent::new(c, KeyModifiers::NONE);
    let mut a = asked_anyway();
    a.handle_key(key(KeyCode::Char('n')), start);
    a.assistant_key_up(key(KeyCode::Char('n')).code);
    let t = types_from(&mut a, "no, not now", start);
    let s = draw_at(&a, WIDE, t);
    assert!(s.contains("okno, not now"), "{s}");
    // Where nothing is known of that, the same letter waits for less than a second, and no other does.
    let mut a = asked_anyway();
    a.handle_key(key(KeyCode::Char('n')), start);
    types_from(&mut a, "yes", start);
    assert!(draw(&a, WIDE).contains("okyes"));
    let mut a = asked_anyway();
    a.handle_key(key(KeyCode::Char('n')), start);
    types_from(&mut a, "no", start + Duration::from_millis(600));
    assert!(draw(&a, WIDE).contains("okno"));
    // `esc` is no letter.
    let mut a = asked_anyway();
    a.handle_key(key(KeyCode::Esc), start);
    types_from(&mut a, "no", start);
    assert!(draw(&a, WIDE).contains("okno"));
}

/// A change under the owner's hands costs no letter of what they write, whatever it is: it shows, and `enter`
/// is a look first.
#[test]
fn a_change_while_writing_costs_no_letter() {
    let with = |change: &dyn Fn(&mut Value)| {
        let mut v = asks("Which goes first?", &THREE);
        change(&mut v["brief"]["dialog"]);
        v
    };
    let two = |v: &mut Value| {
        let mut other = v[0].clone();
        other["question"] = json!("And which goes last?");
        other["header"] = json!("Last");
        v.as_array_mut().unwrap().push(other);
    };
    type Change = fn(&mut Value);
    let changes: [(&str, Change); 5] = [
        ("another question", |v| {
            v[0]["question"] = json!("Which one stays?")
        }),
        ("no such option", |v| {
            v[0]["options"] = json!([{"label": "None"}, {"label": "Both"}])
        }),
        ("only a field", |v| {
            v[0]["options"] = json!([]);
            v[0]["pick"] = json!([]);
        }),
        ("any of them", |v| v[0]["multi_select"] = json!(true)),
        ("both", |v| {
            v[0]["question"] = json!("Which one stays?");
            v[0]["options"] = json!([{"label": "None"}]);
            v[0]["pick"] = json!([]);
        }),
    ];
    for (what, change) in changes {
        for note in [false, true] {
            let mut a = by_hand(at(with(&|_| ()), WIDE), WIDE);
            let at = if note { ' ' } else { '4' };
            keys(&mut a, WIDE, &[KeyCode::Char(at)]);
            assert!(a.assistant.writing());
            let t = types_from(&mut a, "we keep", Instant::now());
            refresh(&mut a, vec![with(&change)]);
            let t = types_from(&mut a, " xo it until June", t);
            let s = draw_at(&a, WIDE, t);
            assert!(
                s.contains("we keep xo it until June"),
                "{what}, {note}: {s}"
            );
            assert!(s.contains("it changed"), "{what}, {note}: {s}");
            let t = t + Duration::from_secs(3);
            a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), t);
            assert_eq!(went(&mut a), 0, "{what}, {note}");
        }
    }
    // The question is gone, and there are words at each of the others: those that were there are kept.
    let mut a = by_hand(at(with(&two), WIDE), WIDE);
    keys(
        &mut a,
        WIDE,
        &[KeyCode::Left, KeyCode::Left, KeyCode::Char('4')],
    );
    let t = types_from(&mut a, "one", Instant::now());
    a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), t);
    keys(&mut a, WIDE, &[KeyCode::Right, KeyCode::Char('4')]);
    let t = types_from(&mut a, "two", Instant::now());
    refresh(&mut a, vec![with(&|_| ())]);
    let t = types_from(&mut a, " or more", t);
    let s = draw_at(&a, WIDE, t);
    assert!(s.contains("two or more"), "{s}");
    assert!(s.contains("1 kept, not sent: \"one\""), "{s}");
}

const CHANGED: &str = "it changed: letters wait until you pause";
const CLOSED: &str = "that question closed: letters wait until you pause";

/// The pointer was on the text field of a question that `closes`, or else has options now, right before `t`.
fn field_gone(closes: bool) -> (App, Instant) {
    let next = super::dialog::samples("needs_you", &[4]).remove(0);
    let mut a = by_hand(super::dialog::page_of(vec![bare(), next.clone()]), WIDE);
    super::dialog::go(&mut a, 9);
    let t = Instant::now() + Duration::from_secs(300);
    a.handle_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE), t);
    draw_at(&a, WIDE, t);
    let is = match closes {
        true => vec![next],
        false => vec![asks(Q, &THREE), next],
    };
    refresh(&mut a, is);
    draw_at(&a, WIDE, t);
    (a, t)
}

/// A whole sentence and its `enter`, meant for a field that is gone, do nothing at all, at whatever pace.
#[test]
fn a_sentence_for_a_field_that_is_gone_does_nothing() {
    let all = [
        "the next six weeks, but not on Sundays",
        "2 or 3 of them, x is fine too",
        "ok",
        "/plan it for Monday? yes! (or later)",
        "You take over: look, book it, u know best",
        "no, 1 March to 14 April; Kim has the list",
    ];
    for closes in [false, true] {
        for text in all {
            for ms in [40, 120, 300, 650] {
                let what = format!("{text:?}, closes {closes}, {ms} ms");
                let (mut a, mut t) = field_gone(closes);
                let page = |a: &App, t| {
                    let s = draw_at(a, WIDE, t);
                    s.lines().take(35).collect::<Vec<_>>().join("\n")
                };
                let was = (page(&a, t), a.assistant.card_id(), a.assistant.card_open());
                let keys = text.chars().map(KeyCode::Char);
                for k in keys.chain([KeyCode::Backspace, KeyCode::Enter, KeyCode::Enter]) {
                    t += Duration::from_millis(ms);
                    let shift = matches!(k, KeyCode::Char(c) if c.is_uppercase());
                    let with = if shift {
                        KeyModifiers::SHIFT
                    } else {
                        KeyModifiers::NONE
                    };
                    let did = a.handle_key(KeyEvent::new(k, with), t);
                    assert_eq!(did, Action::None, "{what}: {k:?}");
                    assert_eq!(
                        status(&a),
                        if closes { CLOSED } else { CHANGED },
                        "{what}: {k:?}"
                    );
                    assert!(!a.help && !a.assistant.writing(), "{what}: {k:?}");
                    assert!(a.assistant.held_text().is_none(), "{what}: {k:?}");
                    assert_eq!(a.assistant_tick(t), [], "{what}: {k:?}");
                }
                let is = (page(&a, t), a.assistant.card_id(), a.assistant.card_open());
                assert_eq!(was, is, "{what}");
                // After a rest it is a key again.
                t += Duration::from_millis(1500);
                a.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE), t);
                assert!(a.help, "{what}");
            }
        }
    }
}

/// How long letters wait: 1.5 seconds from the change at the least, and 700 ms after the last. A paste and the
/// keys that move end it.
#[test]
fn letters_wait_until_the_owner_pauses() {
    let key = |a: &mut App, k, t| a.handle_key(KeyEvent::new(k, KeyModifiers::NONE), t);
    let help = KeyCode::Char('?');
    let ms = Duration::from_millis;
    for closes in [false, true] {
        for (last, then, is) in [
            (100, 1450, false),
            (100, 1550, true),
            (1400, 2050, false),
            (1400, 2150, true),
        ] {
            let (mut a, t) = field_gone(closes);
            key(&mut a, KeyCode::Char('b'), t + ms(last));
            key(&mut a, help, t + ms(then));
            assert_eq!(a.help, is, "closes {closes}, {last}, {then}");
        }
        for k in [KeyCode::Down, KeyCode::Up, KeyCode::Tab, KeyCode::Esc] {
            let (mut a, t) = field_gone(closes);
            key(&mut a, KeyCode::Char('b'), t + ms(100));
            key(&mut a, k, t + ms(200));
            assert!(!a.help);
            key(&mut a, help, t + ms(300));
            assert!(a.help, "closes {closes}, {k:?}");
        }
        let (mut a, t) = field_gone(closes);
        let t = types_from(&mut a, "bb", t);
        a.paste("From 1 March", t);
        if closes {
            // There is nothing to write at: only the pause is over.
            types_from(&mut a, "?", t);
            assert!(a.help);
        } else {
            let t = types_from(&mut a, " on", t);
            let s = draw_at(&a, WIDE, t);
            assert!(s.contains("From 1 March on"), "{s}");
        }
    }
}

/// Where the owner writes no letter waits, also when the question closes under their hands.
#[test]
fn no_letter_waits_in_an_open_field() {
    let mut a = by_hand(at(bare(), WIDE), WIDE);
    let t = types_from(&mut a, "we keep", Instant::now());
    a.assistant.letters_wait(t + Duration::from_secs(60));
    let t = types_from(&mut a, " xo it, no?", t);
    let s = draw_at(&a, WIDE, t);
    assert!(s.contains("we keep xo it, no?"), "{s}");
    for ms in [40, 120, 300, 650] {
        let (next, t) = (
            super::dialog::samples("needs_you", &[4]).remove(0),
            Instant::now(),
        );
        let mut a = by_hand(super::dialog::page_of(vec![bare(), next.clone()]), WIDE);
        super::dialog::go(&mut a, 9);
        let mut t = types_from(&mut a, "we keep", t);
        refresh(&mut a, vec![next]);
        for c in " xo it, no?".chars() {
            t += Duration::from_millis(ms);
            a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), t);
            draw_at(&a, WIDE, t);
        }
        let s = draw_at(&a, WIDE, t);
        assert!(s.contains("we keep xo it, no?"), "{ms}: {s}");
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
            assert_eq!(status(&a), CLOSED, "{c}");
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
