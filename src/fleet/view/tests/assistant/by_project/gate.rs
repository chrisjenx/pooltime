//! One gate that every answer passes: it goes only as the last frame showed it, whatever key sends
//! it and whatever happened since. Nothing is drawn here but by [`draw`].

use super::dialog::{go, page_of, sample, samples, sent, sized};
use super::*;
use crate::fleet::view::assistant::UNCONFIRMED;

/// The page, at a size, with nothing drawn by itself.
pub fn by_hand(mut a: App, (w, h): (u16, u16)) -> App {
    sized(&mut a, w, h);
    a.draws = None;
    draw(&a, (w, h));
    a
}

pub fn draw(a: &App, size: (u16, u16)) -> String {
    draw_at(a, size, Instant::now())
}

/// The frame of the moment `t`.
pub fn draw_at(a: &App, (w, h): (u16, u16), t: Instant) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    let drawn = term.draw(|f| drop(render(f, a, t, NOW))).unwrap();
    let rows = drawn.buffer.content.chunks(usize::from(w));
    let row = |r: &[ratatui::buffer::Cell]| r.iter().map(|c| c.symbol()).collect::<String>();
    let rows: Vec<String> = rows.map(|r| row(r).trim_end().to_owned()).collect();
    rows.join("\n")
}

/// `keys` with a frame after each.
pub fn keys(a: &mut App, size: (u16, u16), keys: &[KeyCode]) {
    for k in keys {
        later(a, *k);
        draw(a, size);
    }
}

pub fn refresh(a: &mut App, v: Vec<Value>) {
    load(a, overview(v, vec![], vec![]), vec![]);
}

/// `v` as a list has it: without the message, which only the item's own route has.
pub fn listed(mut v: Value) -> Value {
    v["asked"].as_object_mut().unwrap().remove("text");
    v["asked"]["short"] = json!(true);
    v
}

pub fn fetched(a: &mut App, v: Value) {
    use crate::fleet::view::assistant::CardFetched;
    let id = v["id"].as_i64().unwrap();
    let item = Some(serde_json::from_value(v).unwrap());
    a.assistant_card_loaded(CardFetched {
        id,
        item,
        recent: vec![],
    });
}

/// A list has no message: it comes with the item, stays through a refresh, and is no change.
#[test]
fn what_it_asks_comes_with_the_item() {
    let all = samples("needs_you", &[4]).remove(0);
    let said = "Coupon";
    let mut a = by_hand(page_of(vec![listed(all.clone())]), WIDE);
    a.server = None;
    assert!(
        draw(&a, WIDE).contains("reading its message"),
        "not here yet"
    );
    fetched(&mut a, all.clone());
    let s = draw(&a, WIDE);
    assert!(s.contains("It asks ") && s.contains(said), "{s}");
    refresh(&mut a, vec![listed(all.clone())]);
    assert_eq!(draw(&a, WIDE), s, "it stays");
    // Another message is fetched anew; until it is here the old one doesn't stand for it.
    std::thread::sleep(Duration::from_millis(260));
    assert!(a.assistant_card_wanted().is_some());
    assert!(a.assistant_card_wanted().is_none(), "once");
    fetched(&mut a, all.clone());
    let mut other = all.clone();
    other["asked"]["at"] = json!(all["asked"]["at"].as_u64().unwrap() + 1);
    other["asked"]["text"] = json!("Something else came up. Turn it off for all?");
    refresh(&mut a, vec![listed(other.clone())]);
    assert!(a.assistant_card_wanted().is_some());
    assert!(!draw(&a, WIDE).contains("Something else"));
    fetched(&mut a, other);
    let s = draw(&a, WIDE);
    assert!(s.contains("Something else came up."), "{s}");
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(
        (went(&mut a), status(&a)),
        (0, "what it asks changed: look again")
    );
}

/// The message coming is no change to look at again.
#[test]
fn the_message_coming_changes_nothing() {
    let all = samples("needs_you", &[4]).remove(0);
    let mut a = by_hand(page_of(vec![listed(all.clone())]), WIDE);
    a.server = None;
    keys(&mut a, WIDE, &[C2]);
    fetched(&mut a, all);
    draw(&a, WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1, "{}", status(&a));
}

fn is_answer(x: &Action) -> bool {
    matches!(
        x,
        Action::AssistantAnswers { .. } | Action::AssistantAnswer { .. }
    )
}

pub fn went(a: &mut App) -> usize {
    held_out(a).iter().filter(|x| is_answer(x)).count()
}

pub fn status(a: &App) -> &str {
    a.status.as_ref().map_or("", |s| s.text.as_str())
}

pub const WIDE: (u16, u16) = (120, 40);
const SMALL: (u16, u16) = (80, 24);
const C1: KeyCode = KeyCode::Char('1');
const C2: KeyCode = KeyCode::Char('2');
const HELP: KeyCode = KeyCode::Char('?');

/// With the help open the keys are the dialog's, as without it.
#[test]
fn the_help_changes_no_key() {
    for (id, key) in [(4, C2), (5, C1)] {
        for card in [false, true] {
            let mut a = by_hand(sample(id), WIDE);
            if card {
                keys(&mut a, WIDE, &[KeyCode::Right]);
            }
            keys(&mut a, WIDE, &[HELP, key]);
            let n = if key == C1 { "1." } else { "2." };
            let s = screen(&a, 120, 40);
            let on = s.lines().find(|l| l.contains('❯') && l.contains(n));
            assert!(on.is_some(), "{id}: {s}");
            keys(&mut a, WIDE, &[KeyCode::Enter]);
            assert_eq!(went(&mut a), 1, "{id}, card {card}");
        }
    }
    // And a change is looked at first.
    let mut a = by_hand(sample(4), WIDE);
    keys(&mut a, WIDE, &[HELP]);
    let mut v = samples("needs_you", &[4]);
    v[0]["brief"]["dialog"][0]["question"] = json!("Delete them all?");
    refresh(&mut a, v);
    draw(&a, WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 0);
}

/// No key of the block that a dialog took the place of does anything, with any modifier.
#[test]
fn the_old_keys_are_shut_under_a_dialog() {
    let mods = [
        KeyModifiers::NONE,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL,
        KeyModifiers::SHIFT | KeyModifiers::ALT,
    ];
    let all = [
        KeyCode::Enter,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Backspace,
        C1,
        C2,
        KeyCode::Char(' '),
        KeyCode::Char('r'),
    ];
    for card in [false, true] {
        for help in [false, true] {
            for m in mods {
                for k in all {
                    let mut a = by_hand(sample(5), WIDE);
                    if card {
                        keys(&mut a, WIDE, &[KeyCode::Right]);
                    }
                    if help {
                        keys(&mut a, WIDE, &[HELP]);
                    }
                    let t = Instant::now() + Duration::from_secs(9);
                    a.handle_key(KeyEvent::new(k, m), t);
                    assert_eq!(a.assistant.reply_text(), "", "{k:?} {m:?}");
                    draw(&a, WIDE);
                    a.handle_key(KeyEvent::new(KeyCode::Enter, m), t + Duration::from_secs(9));
                    let picked = matches!(k, C1 | C2 | KeyCode::Tab) && m.is_empty();
                    assert_eq!(went(&mut a), usize::from(picked), "{k:?} {m:?}");
                }
            }
        }
    }
}

pub fn confirming() -> App {
    let mut a = by_hand(sample(4), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
    let why = "the session has moved on".to_owned();
    a.assistant_conflict(4, "x".into(), why, Instant::now());
    keys(&mut a, WIDE, &[KeyCode::Tab, KeyCode::Enter]);
    assert!(a.assistant.confirming());
    a
}

/// Only a plain `y` sends past a refusal, and only a plain `n` or `esc` ends it.
#[test]
fn only_a_plain_y_sends_anyway() {
    for m in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ] {
        for c in ['y', 'Y', 'a', 'k', 'u', 'x', 'r', '1'] {
            let mut a = confirming();
            a.handle_key(KeyEvent::new(KeyCode::Char(c), m), Instant::now());
            assert!(a.assistant.confirming(), "{m:?} {c}");
            assert_eq!(went(&mut a), 0, "{m:?} {c}");
        }
        let mut a = confirming();
        a.handle_key(KeyEvent::new(KeyCode::Char('n'), m), Instant::now());
        // `ctrl+n` is the view's own.
        let own = m.contains(KeyModifiers::CONTROL);
        assert!(own || a.assistant.confirming(), "{m:?}");
    }
    let mut a = confirming();
    keys(&mut a, WIDE, &[KeyCode::Char('y')]);
    assert_eq!(went(&mut a), 1);
}

/// While y/n is asked no other key is offered for the words that are kept.
#[test]
fn no_ctrl_y_is_offered_beside_y() {
    let mut a = by_hand(sample(4), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
    a.write_meanwhile(4, "and tell Kim");
    a.assistant_conflict(4, "x".into(), "it moved on".into(), Instant::now());
    keys(&mut a, WIDE, &[KeyCode::Tab]);
    assert!(draw(&a, WIDE).contains("ctrl+y"));
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    let s = draw(&a, WIDE);
    assert!(
        s.contains("Send anyway?") && s.contains("and tell Kim"),
        "{s}"
    );
    assert!(!s.contains("ctrl+y"), "{s}");
}

/// What is picked has to be on screen, however long the card is; it comes there first.
#[test]
fn a_pick_out_of_sight_never_goes() {
    for size in [SMALL, (60, 20), (120, 14), (100, 18)] {
        for id in [2, 4, 14] {
            let mut a = by_hand(sample(id), size);
            keys(&mut a, size, &[KeyCode::Right]);
            assert!(a.assistant.card_open());
            for _ in 0..3 {
                let s = draw(&a, size);
                let flat = |s: &str| s.split_whitespace().collect::<String>();
                let picked: &[&str] = match id {
                    2 => &["1. [✔]", "2. [✔]"],
                    4 => &["1. Yes, go ahead"],
                    _ => &["2. "],
                };
                let on = |p: &&str| s.lines().any(|l| flat(l).contains(&flat(p)));
                let shows = picked.iter().all(on);
                later(&mut a, KeyCode::Enter);
                let n = went(&mut a);
                assert!(n == 0 || shows, "{id} at {size:?}: {s}");
                if n > 0 {
                    break;
                }
            }
        }
    }
    let short = (80, 21);
    let mut a = by_hand(sample(14), short);
    keys(&mut a, short, &[KeyCode::Right, KeyCode::Enter]);
    assert_eq!(went(&mut a), 0);
    assert!(status(&a).contains("look again"), "{}", status(&a));
    keys(&mut a, short, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
}

/// What came since the last frame was not seen: also a key of the owner's own.
#[test]
fn nothing_goes_that_was_not_drawn() {
    // A pick, and words.
    let mut a = by_hand(sample(4), WIDE);
    later(&mut a, C2);
    later(&mut a, KeyCode::Enter);
    assert_eq!(went(&mut a), 0);
    assert!(status(&a).contains("look again"), "{}", status(&a));
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 0, "that frame is drawn after the key");
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(sent(&mut a)[0].picked, ["No, leave it"]);
    // One that never was on a screen.
    let mut a = sample(4);
    sized(&mut a, 120, 40);
    a.draws = None;
    go(&mut a, 4);
    a.assistant.forget_frame();
    later(&mut a, KeyCode::Enter);
    assert_eq!(went(&mut a), 0);
}

/// A question that changed and changed back goes as it was seen, or not at all.
#[test]
fn a_change_there_and_back_costs_no_pick() {
    let mut a = by_hand(sample(4), WIDE);
    keys(&mut a, WIDE, &[C2]);
    let mut v = samples("needs_you", &[4]);
    v[0]["brief"]["dialog"][0]["options"] = json!([{"label": "Delete all"}]);
    refresh(&mut a, v);
    refresh(&mut a, samples("needs_you", &[4]));
    later(&mut a, KeyCode::Enter);
    let all = held_out(&mut a);
    for x in all.iter().filter(|x| is_answer(x)) {
        let Action::AssistantAnswers { answers, .. } = x else {
            panic!("{x:?}");
        };
        assert_eq!(answers[0].picked, ["No, leave it"]);
    }
}

/// Several questions go from their summary, where all of the answers are.
#[test]
fn several_go_from_submit_alone() {
    let mut a = by_hand(sample(1), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Tab]);
    keys(&mut a, WIDE, &[C1, C2]);
    keys(&mut a, WIDE, &[KeyCode::Left, KeyCode::Left]);
    assert!(!draw(&a, WIDE).contains("Submit answers"));
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 0);
    assert!(draw(&a, WIDE).contains("❯ Submit answers"));
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
}

/// The message above the question is part of what is asked; why the assistant picks is not.
#[test]
fn another_message_with_the_same_question_is_a_change() {
    let with = |change: fn(&mut Value)| {
        let mut v = samples("needs_you", &[4]);
        change(&mut v[0]);
        v
    };
    let mut a = by_hand(sample(4), WIDE);
    refresh(
        &mut a,
        with(|v| {
            v["asked"]["text"] = json!("I deleted the staging shop. Next is the live one.");
            v["asked"]["at"] = json!(NOW - 1000);
        }),
    );
    draw(&a, WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 0);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
    let mut a = by_hand(sample(4), WIDE);
    refresh(
        &mut a,
        with(|v| {
            v["brief"]["topic"] = json!("Coupons");
            v["brief"]["dialog"][0]["why"] = json!("Another rule.");
        }),
    );
    draw(&a, WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
}

/// Coming back to a decision is a look at it.
#[test]
fn coming_back_to_a_decision_is_a_look() {
    let mut a = by_hand(page_of(samples("needs_you", &[4, 14])), WIDE);
    go(&mut a, 14);
    let mut v = samples("needs_you", &[4, 14]);
    v[0]["brief"]["dialog"][0]["options"][0]["description"] = json!("Deletes them.");
    refresh(&mut a, v);
    go(&mut a, 4);
    let s = draw(&a, WIDE);
    assert!(!s.contains("what it asks changed"), "{s}");
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
}

/// The label of an answer that came back is no word of the owner's.
#[test]
fn a_label_is_never_kept_as_words() {
    let mut a = by_hand(sample(14), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
    let back = |a: &mut App| {
        a.assistant_restore(14, "x".into(), UNCONFIRMED.into(), true, Instant::now());
    };
    back(&mut a);
    let (left, right) = (KeyCode::Left, KeyCode::Right);
    keys(&mut a, WIDE, &[right, left, right]);
    keys(
        &mut a,
        WIDE,
        &[KeyCode::Enter, KeyCode::Tab, KeyCode::Enter],
    );
    if went(&mut a) == 0 {
        keys(&mut a, WIDE, &[KeyCode::Enter]);
        assert_eq!(went(&mut a), 1);
    }
    back(&mut a);
    let s = draw(&a, WIDE);
    assert!(!s.contains("kept, not sent"), "{s}");
}

/// Words written after a refusal, or kept beside one, outlive the decision: on screen and in what
/// is printed at the end.
#[test]
fn words_beside_a_refused_answer_outlive_its_decision() {
    for aside in [false, true] {
        for unsure in [false, true] {
            let all = samples("needs_you", &[4, 14]);
            let mut a = by_hand(page_of(all), WIDE);
            keys(&mut a, WIDE, &[KeyCode::Char('3')]);
            type_text(&mut a, "old words");
            draw(&a, WIDE);
            keys(&mut a, WIDE, &[KeyCode::Enter]);
            assert_eq!(went(&mut a), 1);
            if aside {
                a.write_meanwhile(4, "and tell Kim");
            }
            let t = Instant::now();
            match unsure {
                true => a.assistant_restore(4, "x".into(), UNCONFIRMED.into(), true, t),
                false => a.assistant_conflict(4, "x".into(), "it moved on".into(), t),
            }
            go(&mut a, 4);
            if !aside {
                keys(&mut a, WIDE, &[KeyCode::Tab, KeyCode::Char('r')]);
                type_text(&mut a, " and tell Kim");
                keys(&mut a, WIDE, &[KeyCode::Esc]);
            }
            refresh(&mut a, samples("needs_you", &[14]));
            let quit = a.assistant_unsent().concat();
            let s = draw(&a, WIDE);
            for w in ["old words", "and tell Kim"] {
                assert!(quit.contains(w), "{aside} {unsure} {w}: {quit}");
                assert!(s.contains(w), "{aside} {unsure} {w}: {s}");
            }
            // It is closed, and looks it.
            assert!(!s.contains("enter to submit"), "{s}");
            assert!(!s.contains("1. Yes, go ahead"), "{s}");
        }
    }
}

/// A decision that closed and is asked again has the words that were written for it.
#[test]
fn words_come_back_with_their_decision() {
    let mut a = by_hand(page_of(samples("needs_you", &[4, 14])), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Char('3')]);
    type_text(&mut a, "from May");
    keys(&mut a, WIDE, &[KeyCode::Esc]);
    go(&mut a, 14);
    refresh(&mut a, samples("needs_you", &[14]));
    refresh(&mut a, samples("needs_you", &[4, 14]));
    go(&mut a, 4);
    let s = draw(&a, WIDE);
    assert!(s.contains("1 kept, not sent: \"from May\""), "{s}");
    // `x` takes no decision off with words in it.
    keys(&mut a, WIDE, &[KeyCode::Char('x')]);
    assert!(status(&a).contains("ctrl+c"), "{}", status(&a));
    assert!(draw(&a, WIDE).contains("from May"));
}

/// So has one whose refused answer was kept.
#[test]
fn a_refused_answer_comes_back_with_its_decision() {
    let mut a = by_hand(page_of(samples("needs_you", &[4, 14])), WIDE);
    keys(&mut a, WIDE, &[C2, KeyCode::Char('r')]);
    type_text(&mut a, "from May");
    keys(&mut a, WIDE, &[KeyCode::Esc, KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
    a.assistant_conflict(4, "x".into(), "it moved on".into(), Instant::now());
    refresh(&mut a, samples("needs_you", &[14]));
    refresh(&mut a, samples("needs_you", &[4, 14]));
    go(&mut a, 4);
    let s = draw(&a, WIDE);
    assert!(s.contains("3. Note: from May"), "{s}");
    assert!(!s.contains("kept, not sent"), "{s}");
}

/// A picked answer that was refused, and its decision closed: no pick stands there.
#[test]
fn a_closed_decision_does_not_look_open() {
    let mut a = by_hand(page_of(samples("needs_you", &[4, 14])), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
    a.assistant_conflict(4, "x".into(), "it moved on".into(), Instant::now());
    go(&mut a, 4);
    refresh(&mut a, samples("needs_you", &[14]));
    let s = draw(&a, WIDE);
    assert!(s.contains("Yes, go ahead"), "its answer is still said: {s}");
    assert!(!s.contains("1. Yes, go ahead"), "{s}");
    assert!(!s.contains("enter to submit"), "{s}");
}

/// It keeps its layout: what was asked with all of its options, what was given ticked, the answer that
/// was not sent, and no key that would answer it.
#[test]
fn a_closed_decision_keeps_its_layout() {
    let closed = |id: i64, picks: &[KeyCode]| {
        let mut a = by_hand(page_of(samples("needs_you", &[id, 14])), WIDE);
        keys(&mut a, WIDE, picks);
        assert_eq!(went(&mut a), 1, "{id}");
        a.assistant_conflict(id, "x".into(), "it moved on".into(), Instant::now());
        go(&mut a, id);
        refresh(&mut a, samples("needs_you", &[14]));
        a
    };
    let old = ["I'd say ", "I'd do ", "Now   ", "1  ", "enter to submit"];
    let check = |a: &App, want: &[&str]| {
        let s = draw(a, WIDE);
        // Only the open one.
        let at = s.find("not sent: ").expect("its reason");
        let from = s[..at].rfind('\n').unwrap();
        let end = s[at..]
            .find("\n  Empty search page")
            .or(s[at..].find("────"));
        let block = &s[from..at + end.unwrap()];
        for w in want {
            assert!(block.contains(w), "{w}: {s}");
        }
        for w in old {
            assert!(!block.contains(w), "{w}: {s}");
        }
    };
    let mut a = closed(4, &[KeyCode::Enter]);
    let asked = ["Ask · Coupon", "✔ ✦ Yes, go ahead", "    No, leave it"];
    check(&a, &asked);
    check(&a, &["You said   Yes, go ahead", "tab your answers again"]);
    assert!(
        !draw(&a, WIDE).contains("enter sends"),
        "{}",
        draw(&a, WIDE)
    );
    // Taken up it is words for its session, and no tick stands beside them.
    keys(&mut a, WIDE, &[KeyCode::Tab, KeyCode::Char(' ')]);
    type_text(&mut a, ", from May");
    check(
        &a,
        &["  ✦ Yes, go ahead", "You say    Yes, go ahead, from May"],
    );
    assert!(!draw(&a, WIDE).contains('✔'));
    keys(&mut a, WIDE, &[KeyCode::Esc, KeyCode::Right]);
    if a.assistant.card_open() {
        check(&a, &["  ✦ Yes, go ahead", "You say"]);
    }
    let all = [
        KeyCode::Tab,
        C1,
        KeyCode::Enter,
        KeyCode::Enter,
        KeyCode::Enter,
    ];
    let a = closed(1, &all);
    check(
        &a,
        &[
            "Ask · 3 questions",
            "✔ Yes, and ask to sign up",
            "✔ Gift wrap, Gift note",
        ],
    );
    let a = closed(6, &[C1, KeyCode::Enter]);
    check(&a, &["Ask · ", "✔   Done", "You said   Done"]);
    // The message came with its own fetch, and stays with it.
    check(&a, &["It asked   I can't sign in"]);
}

/// On a narrow screen the footer names what `u` takes back before anything else is said.
#[test]
fn a_narrow_footer_names_what_u_takes_back() {
    for id in [1, 2, 4, 6, 7, 14] {
        let mut a = by_hand(page_of(samples("needs_you", &[5, id])), (40, 24));
        keys(&mut a, (40, 24), &[C1]);
        for _ in 0..3 {
            if a.assistant.held_text().is_none() {
                keys(&mut a, (40, 24), &[KeyCode::Enter]);
            }
        }
        assert!(a.assistant.held_text().is_some(), "{id}");
        for k in [KeyCode::Down, KeyCode::Down, KeyCode::Down] {
            for w in [40, 50, 60] {
                let foot = a.assistant_footer(w);
                assert!(foot.contains("u take back: merges #44"), "{id}: {foot}");
            }
            keys(&mut a, (40, 24), &[k]);
        }
    }
}

/// An act with a long name, too, before the other keys.
#[test]
fn a_narrow_footer_names_a_long_act_first() {
    let mut v = samples("needs_you", &[4, 14]);
    let q = &mut v[0]["brief"]["dialog"][0];
    q["question"] = json!("Close the books for May?");
    q["options"] = json!([{"label": "Close them"}, {"label": "Not now"}]);
    q["lasting"] = json!(true);
    let mut a = by_hand(page_of(v), (40, 24));
    keys(&mut a, (40, 24), &[C1, KeyCode::Enter, KeyCode::Enter]);
    assert!(a.assistant.held_text().is_some());
    let foot = a.assistant_footer(40);
    assert!(
        foot.starts_with("u undo: does something that lasts"),
        "{foot}"
    );
    let foot = a.assistant_footer(44);
    assert!(
        foot.starts_with("u take back: does something that lasts"),
        "{foot}"
    );
}

/// The next of a fixed run of numbers, below `n`.
fn next(s: &mut u64, n: usize) -> usize {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    (*s % n as u64) as usize
}

/// Some of the samples, now and then with something else in what they ask.
fn some(s: &mut u64) -> Vec<Value> {
    let mut ids = vec![1, 2, 4, 5, 7, 14];
    ids.retain(|_| next(s, 5) > 0);
    let mut out = samples("needs_you", &ids);
    for v in &mut out {
        let q = &mut v["brief"]["dialog"][0];
        match next(s, 12) {
            0 => q["options"].as_array_mut().unwrap().reverse(),
            1 => q["question"] = json!("Another one?"),
            2 => q["options"][0]["label"] = json!("Delete the live shop"),
            3 => v["asked"]["text"] = json!("I deleted the staging shop."),
            _ => {}
        }
        // Now and then a question ends with what it hangs on, in words of its own.
        for q in v["brief"]["dialog"].as_array_mut().unwrap() {
            if next(s, 3) == 0 {
                let (a, b) = (next(s, 1 << 30), next(s, 1 << 30));
                let ends = format!(
                    "What came in since the copy of May is lost with z{a}z, and nobody at the shop can \
                     bring that back once it is done, but for z{b}z."
                );
                q["question"] = json!(format!("{} {ends}", q["question"].as_str().unwrap()));
            }
        }
    }
    out
}

fn packed(t: &str) -> String {
    t.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Keys, refreshes, refusals and closing decisions in any order: what goes is what the last frame
/// showed, and no word the owner typed is ever gone.
fn any_order_of_keys_sends_what_was_drawn_and_keeps_every_word(
    seeds: std::ops::RangeInclusive<u64>,
) {
    let (mut answers, mut back, mut closed, mut hung) = (0, 0, 0, 0);
    for seed in seeds {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let size = [WIDE, SMALL][seed as usize % 2];
        let mut a = by_hand(page_of(samples("needs_you", &[1, 4, 5, 14])), size);
        let mut t = Instant::now() + Duration::from_secs(1000);
        let (mut typed, mut sent, mut log) = (0, String::new(), Vec::<String>::new());
        let mut last = draw_at(&a, size, t);
        let (mut listed, mut seen) = (Vec::new(), String::new());
        for _ in 0..70 {
            seen.push_str(&last);
            t += Duration::from_millis([90, 700, 2500][next(&mut s, 3)]);
            let writing = a.assistant.writing();
            let key = |c| KeyEvent::new(c, KeyModifiers::NONE);
            let k = match next(&mut s, 24) {
                0..=6 => key(KeyCode::Enter),
                7 => key(KeyCode::Tab),
                8 if !writing => key(C1),
                9 if !writing => key(C2),
                10 | 11 if !writing => {
                    a.handle_key(
                        key([KeyCode::Char(' '), KeyCode::Char('r')][next(&mut s, 2)]),
                        t,
                    );
                    if a.assistant.writing() {
                        typed += 1;
                        let word = format!(" w{typed}x");
                        log.push(format!("type{word}"));
                        // Not into the middle of another.
                        a.handle_key(key(KeyCode::End), t);
                        a.paste(&word, t);
                    }
                    key(KeyCode::Right)
                }
                12 => key(KeyCode::Esc),
                13 => key(KeyCode::Down),
                14 => key(KeyCode::Up),
                15 => key(KeyCode::Left),
                16 => key(KeyCode::Right),
                17 if !writing => key(HELP),
                18 if !writing || next(&mut s, 2) > 0 => {
                    if writing {
                        a.handle_key(key(KeyCode::End), t);
                    }
                    KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)
                }
                19 if !writing => key(KeyCode::Char(['y', 'y', 'n', 'u', 'x'][next(&mut s, 5)])),
                _ => {
                    let all = some(&mut s);
                    closed += usize::from(all.len() < 5);
                    let ids: Vec<&Value> = all.iter().map(|v| &v["id"]).collect();
                    log.push(format!("refresh {ids:?}"));
                    refresh(&mut a, all.clone());
                    listed = all;
                    if next(&mut s, 3) > 0 {
                        last = draw_at(&a, size, t);
                    }
                    continue;
                }
            };
            log.push(format!("{:?} {:?}", k.code, k.modifiers));
            let held = a.assistant.held_all();
            a.handle_key(k, t);
            let now = a.assistant.held_all();
            for (id, text) in now.iter().filter(|h| !held.contains(h)) {
                answers += 1;
                let sends = matches!(k.code, KeyCode::Enter | KeyCode::Char('y'));
                assert!(sends && k.modifiers.is_empty(), "{seed}: {log:?}");
                // Every row of each of its questions was drawn before.
                let of = listed.iter().filter(|v| v["id"] == json!(id));
                for v in of {
                    let all = v["brief"]["dialog"].to_string();
                    let marks = all.split(|c: char| !c.is_ascii_alphanumeric());
                    for m in marks.filter(|w| w.len() > 3 && w.starts_with('z') && w.ends_with('z'))
                    {
                        hung += 1;
                        assert!(
                            seen.contains(m),
                            "{seed}: {id} {m} {log:?}\n{} {all}",
                            &seen[seen.len().saturating_sub(9000)..]
                        );
                    }
                }
                let shown = packed(&last);
                for line in text.lines() {
                    // A label may be cut in no place but where it wraps.
                    let line = line.split_once(": ").map_or(line, |(_, l)| l);
                    for part in line.split(" — ").flat_map(|p| p.split(", ")) {
                        let on = shown.contains(&packed(part));
                        assert!(on, "{seed}: {id} {part:?} {log:?}\n{last}");
                    }
                }
            }
            if !a.assistant.on_page() && !a.assistant.card_open() {
                // Off the page: on it again.
                a.handle_key(key(KeyCode::Enter), t + Duration::from_secs(5));
                t += Duration::from_secs(5);
            }
            for x in a.assistant_tick(t) {
                let (Action::AssistantAnswers { id, text, .. }
                | Action::AssistantAnswer { id, text, .. }
                | Action::AssistantSay { id, text, .. }) = x
                else {
                    continue;
                };
                log.push(format!("sent {id} {text:?}"));
                back += 1;
                match next(&mut s, 5) {
                    0 => a.assistant_restore(id, text, UNCONFIRMED.into(), true, t),
                    1 => a.assistant_restore(id, text, "no server".into(), false, t),
                    2 => a.assistant_conflict(id, text, "it moved on".into(), t),
                    _ => {
                        back -= 1;
                        sent.push_str(&text);
                        a.assistant_sent(id, t);
                    }
                }
            }
            if next(&mut s, 12) == 0 {
                let arrived = next(&mut s, 2) > 0;
                for id in [1, 2, 4, 5, 7, 14] {
                    let was = a.assistant.returned_text(id).filter(|_| arrived);
                    sent.push_str(&was.unwrap_or_default());
                    a.assistant_settled(id, Some(arrived), t);
                }
            }
            let kept = format!("{sent}{}", a.assistant_unsent().concat());
            for n in 1..=typed {
                assert!(
                    kept.contains(&format!("w{n}x")),
                    "{seed}: w{n}x {log:?}\n{kept}"
                );
            }
            if next(&mut s, 5) > 0 {
                last = draw_at(&a, size, t);
            }
        }
    }
    assert!(
        answers > 20 && back > 7 && closed > 20 && hung > 5,
        "{answers} {back} {closed} {hung}"
    );
}

in_parts!(any_order_of_keys_sends_what_was_drawn_and_keeps_every_word:
    from_1(1..=7), from_8(8..=14),
);

/// What only marks a decision is not said as what `enter` does.
#[test]
fn a_mark_is_nothing_that_enter_does() {
    let mut v = samples("needs_you", &[4]).remove(0);
    v["always_ask"] = json!(true);
    v["reason"] = json!("hard limit: physical step: It is yours.");
    let mut a = by_hand(page_of(vec![v]), WIDE);
    keys(&mut a, WIDE, &[C1]);
    let s = draw(&a, WIDE);
    assert!(
        s.contains("enter to submit · this decision is marked \"physical step\""),
        "{s}"
    );
}

/// That a job is the owner's to do is all there is to say of it: that it is done does nothing.
#[test]
fn a_job_has_one_tag() {
    let mut v = samples("needs_you", &[6]).remove(0);
    v["always_ask"] = json!(true);
    v["reason"] = json!("hard limit: physical step: It is yours.");
    for size in [WIDE, (80, 24)] {
        let mut a = by_hand(page_of(vec![v.clone()]), size);
        let is_plain = |a: &App| {
            let s = draw(a, size);
            assert!(
                !s.contains("physical step") && !s.contains("your call"),
                "{s}"
            );
            s
        };
        assert!(is_plain(&a).contains("a job for you"));
        keys(&mut a, size, &[C1]);
        let s = is_plain(&a);
        assert!(s.contains("enter to submit"), "{s}");
        keys(&mut a, size, &[KeyCode::Right, KeyCode::Right]);
        assert!(a.assistant.card_open());
        is_plain(&a);
        // Another limit is still said.
        let mut other = v.clone();
        other["reason"] = json!("hard limit: money: It costs.");
        let a = by_hand(page_of(vec![other]), size);
        let s = draw(&a, size);
        assert!(s.contains("spends money") || size != WIDE, "{s}");
    }
}

/// A pick of several is no missing suggestion on the line of a decision that isn't open, and a reason
/// ends before what was changed of it.
#[test]
fn a_pick_of_several_is_said() {
    let mut v = samples("needs_you", &[4]).remove(0);
    let q = &mut v["brief"]["dialog"][0];
    q["multi_select"] = json!(true);
    q["pick"] = json!([0, 1]);
    q["why"] = json!("You send both now");
    let names: Vec<String> = (0..2)
        .map(|n| q["options"][n]["label"].as_str().unwrap().to_owned())
        .collect();
    let mut a = by_hand(
        page_of(vec![v.clone(), samples("needs_you", &[3]).remove(0)]),
        WIDE,
    );
    go(&mut a, 3);
    let s = draw(&a, WIDE);
    assert!(s.contains(&format!("\"{}\"", names.join(", "))), "{s}");
    go(&mut a, 4);
    keys(&mut a, WIDE, &[KeyCode::Tab, C1]);
    let s = draw(&a, WIDE);
    assert!(s.contains("You send both now. You left out 1."), "{s}");
}

/// A table in what it asks reads as its cells.
#[test]
fn a_table_in_what_it_asks_has_no_pipes() {
    let mut v = samples("needs_you", &[4]).remove(0);
    v["asked"]["text"] = json!("Two are left:\n\n| Rule | Cost |\n|---|:--|\n| *.a.example | 4 |");
    let s = draw(&by_hand(page_of(vec![v]), WIDE), WIDE);
    let lines: Vec<&str> = s.lines().map(str::trim).collect();
    let at = lines.iter().position(|l| l.ends_with("Two are left:"));
    let at = at.unwrap_or_else(|| panic!("{s}"));
    assert_eq!(lines[at + 1..at + 3], ["Rule · Cost", "*.a.example · 4"]);
}
