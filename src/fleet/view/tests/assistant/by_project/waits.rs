//! What comes while the owner is at a decision: that it closes, that it changed, and the session's message,
//! which a list has not.

use super::dialog::{go, page_of, samples};
use super::gate::{by_hand, draw, fetched, keys, listed, refresh, status, went, WIDE};
use super::*;
use crate::fleet::view::assistant::CardFetched;

const SPACE: KeyCode = KeyCode::Char(' ');

/// Item 4 as a list has it, with its message not here yet.
fn without_message() -> (App, Value) {
    let all = samples("needs_you", &[4]).remove(0);
    let mut a = page_of(vec![listed(all.clone())]);
    a.server = None;
    (by_hand(a, WIDE), all)
}

/// Its fetch, which brought nothing.
fn failed(a: &mut App, id: i64) {
    a.assistant_card_loaded(CardFetched {
        id,
        item: None,
        recent: vec![],
    });
}

fn asks_for(a: &mut App) -> bool {
    std::thread::sleep(Duration::from_millis(260));
    a.assistant_card_wanted().is_some()
}

/// `all`, on a server that knows no dialogs.
fn no_dialogs(all: Vec<Value>) -> App {
    let mut a = page_of(all);
    let known = &mut a.snap.server_capabilities;
    known.retain(|c| c != crate::fleet::proto::server_capability::ASSISTANT_DIALOG);
    by_hand(a, WIDE)
}

/// A line that was opened before its decision closed is still the owner's, also with nothing on it yet.
#[test]
fn a_line_stays_when_its_decision_closes() {
    let two = || samples("needs_you", &[4, 14]);
    for typed in ["", "from"] {
        // In a dialog, on one without, and at one whose answer came back.
        for how in 0..3 {
            let other = || vec![ask(1, "one", "A?"), ask(2, "two", "B?")];
            let (all, id) = if how == 1 { (other(), 1) } else { (two(), 4) };
            let left = all[1].clone();
            let mut a = match how {
                1 => no_dialogs(all),
                _ => by_hand(page_of(all), WIDE),
            };
            go(&mut a, id);
            draw(&a, WIDE);
            if how == 2 {
                keys(&mut a, WIDE, &[KeyCode::Enter]);
                assert_eq!(went(&mut a), 1);
                a.assistant_conflict(id, "x".into(), "it moved on".into(), Instant::now());
                go(&mut a, id);
                keys(&mut a, WIDE, &[KeyCode::Tab]);
            }
            keys(&mut a, WIDE, &[KeyCode::Char('r')]);
            type_text(&mut a, typed);
            refresh(&mut a, vec![left]);
            assert!(a.assistant.writing(), "{typed} {how}");
            type_text(&mut a, " May on");
            let s = draw(&a, WIDE);
            let want = format!("{typed} May on");
            assert!(s.contains(want.trim()), "{how}: {s}");
            assert!(a.assistant_unsent().concat().contains(want.trim()), "{how}");
            keys(&mut a, WIDE, &[KeyCode::Enter]);
            assert_eq!(went(&mut a), 0, "{typed} {how}");
            assert!(draw(&a, WIDE).contains(want.trim()), "{how}");
        }
    }
    // With nothing written it closes with its line.
    let mut a = by_hand(page_of(two()), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Char('r')]);
    refresh(&mut a, samples("needs_you", &[14]));
    keys(&mut a, WIDE, &[KeyCode::Esc]);
    refresh(&mut a, samples("needs_you", &[14]));
    assert!(!a.assistant.writing());
    assert!(!draw(&a, WIDE).contains("your words"));
}

/// Words go only where the last frame had them, on a decision without a dialog too.
#[test]
fn words_that_were_not_drawn_never_go() {
    let mut a = no_dialogs(vec![ask(1, "one", "A?")]);
    keys(&mut a, WIDE, &[SPACE]);
    type_text(&mut a, "after lunch");
    let s = draw(&a, WIDE);
    let rows: Vec<String> = s.lines().map(str::to_owned).collect();
    let without: Vec<String> = (rows.iter())
        .map(|r| r.replace("after lunch", ""))
        .collect();
    a.assistant_drew(120, &without, &[], Instant::now());
    later(&mut a, KeyCode::Enter);
    assert_eq!(went(&mut a), 0);
    a.assistant_drew(120, &rows, &[], Instant::now());
    later(&mut a, KeyCode::Enter);
    assert_eq!(went(&mut a), 1, "{} {}", status(&a), draw(&a, WIDE));
}

/// The message of the question that was seen is no change; it hides none either.
#[test]
fn a_message_that_comes_late_hides_no_change() {
    let change = |v: &mut Value| {
        v["brief"]["dialog"][0]["options"][0]["description"] = json!("Deletes every coupon.");
    };
    // It changed before the message came.
    let (mut a, mut all) = without_message();
    change(&mut all);
    refresh(&mut a, vec![listed(all.clone())]);
    fetched(&mut a, all);
    draw(&a, WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    let looked = (went(&mut a), status(&a).to_owned());
    assert_eq!(looked, (0, "what it asks changed: look again".to_owned()));
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);

    // The message of an older question does nothing.
    let (mut a, old) = without_message();
    let mut new = old.clone();
    new["fingerprint"] = json!("another");
    new["asked"]["at"] = json!(NOW);
    new["asked"]["text"] = json!("The live shop is next. Turn it off?");
    refresh(&mut a, vec![listed(new.clone())]);
    let before = draw(&a, WIDE);
    fetched(&mut a, old);
    assert_eq!(draw(&a, WIDE), before);
    fetched(&mut a, new);
    draw(&a, WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 0, "it is another question");
}

/// While its message isn't here that is said, and nothing goes; not once it can't be had.
#[test]
fn an_answer_waits_for_the_message() {
    for card in [false, true] {
        let (mut a, all) = without_message();
        if card {
            keys(&mut a, WIDE, &[KeyCode::Right]);
            assert!(a.assistant.card_open());
        }
        assert!(draw(&a, WIDE).contains("reading its message…"), "{card}");
        keys(&mut a, WIDE, &[KeyCode::Enter]);
        assert_eq!(went(&mut a), 0);
        assert!(status(&a).contains("its message"), "{}", status(&a));
        fetched(&mut a, all.clone());
        assert!(!draw(&a, WIDE).contains("reading its message"));
        keys(&mut a, WIDE, &[KeyCode::Enter]);
        assert_eq!(went(&mut a), 1, "{}", status(&a));

        let (mut a, _) = without_message();
        if card {
            keys(&mut a, WIDE, &[KeyCode::Right]);
        }
        assert!(asks_for(&mut a));
        failed(&mut a, 4);
        // Also while it is tried again.
        for _ in 0..2 {
            let s = draw(&a, WIDE);
            assert!(s.contains("couldn't read its message"), "{s}");
            refresh(&mut a, vec![listed(all.clone())]);
            a.assistant_card_wanted();
        }
        draw(&a, WIDE);
        keys(&mut a, WIDE, &[KeyCode::Enter]);
        assert_eq!(went(&mut a), 1, "{}", status(&a));
    }
    // It comes on a later try.
    let (mut a, all) = without_message();
    assert!(asks_for(&mut a));
    failed(&mut a, 4);
    refresh(&mut a, vec![listed(all.clone())]);
    assert!(asks_for(&mut a), "once more with the next list");
    fetched(&mut a, all);
    assert!(!draw(&a, WIDE).contains("couldn't read"));
}

/// A list older than what the item's fetch brought asks for no fetch on every turn.
#[test]
fn an_older_list_is_not_fetched_for_again_and_again() {
    let (mut a, old) = without_message();
    let mut new = old.clone();
    new["asked"]["at"] = json!(NOW);
    new["asked"]["text"] = json!("The live shop is next. Turn it off?");
    assert!(asks_for(&mut a));
    fetched(&mut a, new.clone());
    let mut n = 0;
    for _ in 0..20 {
        n += usize::from(a.assistant_card_wanted().is_some());
    }
    assert_eq!(n, 0);
    // Nor for good, however long the list stays as it is; and then it blocks nothing.
    for _ in 0..20 {
        refresh(&mut a, vec![listed(old.clone())]);
        if a.assistant_card_wanted().is_some() {
            n += 1;
            fetched(&mut a, new.clone());
        }
    }
    assert!(n < 4, "{n}");
    assert!(draw(&a, WIDE).contains("couldn't read its message"));
    // The list that has it needs no fetch.
    refresh(&mut a, vec![listed(new)]);
    assert!(a.assistant_card_wanted().is_none());
    assert!(draw(&a, WIDE).contains("The live shop is next."));
}

/// Another message is a change, by its time while its text isn't here, and without a time by what it is of.
#[test]
fn another_message_counts_without_its_text() {
    let changes: [fn(&mut Value); 2] = [
        |v| v["asked"]["at"] = json!(NOW),
        |v| {
            v["asked"].as_object_mut().unwrap().remove("at");
            v["fingerprint"] = json!("another");
        },
    ];
    for change in changes {
        let mut all = samples("needs_you", &[4]).remove(0);
        let mut first = all.clone();
        if first["asked"]["at"].is_null() || change as usize == changes[1] as usize {
            first["asked"].as_object_mut().unwrap().remove("at");
        }
        let mut a = page_of(vec![listed(first)]);
        a.server = None;
        let mut a = by_hand(a, WIDE);
        assert!(asks_for(&mut a));
        failed(&mut a, 4);
        draw(&a, WIDE);
        change(&mut all);
        refresh(&mut a, vec![listed(all)]);
        asks_for(&mut a);
        failed(&mut a, 4);
        draw(&a, WIDE);
        keys(&mut a, WIDE, &[KeyCode::Enter]);
        assert_eq!(went(&mut a), 0);
        assert_eq!(status(&a), "what it asks changed: look again");
    }
}

/// Another file behind the same words is another answer.
#[test]
fn another_image_is_not_what_was_drawn() {
    let mut a = page_of(samples("needs_you", &[4]));
    let known = crate::fleet::proto::server_capability::ASSISTANT_IMAGES;
    a.snap.server_capabilities.push(known.into());
    let mut a = by_hand(a, WIDE);
    keys(&mut a, WIDE, &[SPACE]);
    type_text(&mut a, "as in [Image #1]");
    a.assistant.swap_image(4, "/tmp/one.png");
    draw(&a, WIDE);
    a.assistant.swap_image(4, "/tmp/two.png");
    later(&mut a, KeyCode::Enter);
    assert_eq!(went(&mut a), 0);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 0, "drawn after that key");
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1, "{}", status(&a));
}

/// What `y` does is what the last frame said of it.
#[test]
fn y_sends_only_what_it_said() {
    let mut a = super::gate::confirming();
    draw(&a, WIDE);
    let session = "coupon-rules";
    for s in &mut a.snap.sessions {
        if s.info.name == session {
            s.info.needs = Some("answer: Delete the live shop?".into());
            s.info.state = crate::fleet::proto::SessionState::Blocked;
        }
    }
    later(&mut a, KeyCode::Char('y'));
    assert_eq!(went(&mut a), 0, "{}", draw(&a, WIDE));
    assert!(draw(&a, WIDE).contains("Delete the live shop?"));
    keys(&mut a, WIDE, &[KeyCode::Char('y')]);
    assert_eq!(went(&mut a), 1, "{}", status(&a));
}

/// Nor does it answer what the session asks only after that: the words come back while they are held.
#[test]
fn what_went_past_a_refusal_answers_no_later_question() {
    let asks = |a: &mut App, q: &str| {
        for s in &mut a.snap.sessions {
            if s.info.name == "coupon-rules" {
                s.info.needs = Some(format!("answer: {q}"));
                s.info.state = crate::fleet::proto::SessionState::Blocked;
            }
        }
    };
    for changes in [false, true] {
        let mut a = super::gate::confirming();
        asks(&mut a, "Which kettle leads?");
        draw(&a, WIDE);
        keys(&mut a, WIDE, &[KeyCode::Char('y')]);
        if changes {
            asks(&mut a, "Delete the live shop?");
        }
        assert_eq!(went(&mut a), usize::from(!changes), "{}", status(&a));
        let s = draw(&a, WIDE);
        assert_eq!(s.contains("asks something else now"), changes, "{s}");
        // They can go to that one too, once the owner has seen it.
        if changes {
            keys(&mut a, WIDE, &[KeyCode::Tab, KeyCode::Enter]);
            assert!(a.assistant.confirming(), "{}", draw(&a, WIDE));
            assert!(draw(&a, WIDE).contains("Delete the live shop?"));
        }
    }
}

/// The answer to one question deletes something, and another asks about a second delete: both are said, before
/// it goes and while it is held.
#[test]
fn a_second_delete_is_said_too() {
    let mut v = samples("needs_you", &[9]).remove(0);
    let q = |header: &str, question: &str, options: [&str; 2], pick: usize| {
        let options = options.map(|l| json!({"label": l}));
        json!({"question": question, "header": header, "multi_select": false, "whose": "its",
            "options": options, "pick": [pick], "basis": "rule", "why": "Your rule"})
    };
    let all = json!([
        q("H0", "Delete the old rows?", ["Yes", "No"], 0),
        q(
            "H1",
            "Delete the live database?",
            ["Only on Friday", "No"],
            0
        )
    ]);
    v.as_object_mut().unwrap().remove("unread");
    v["asked"] = json!({"at": NOW - 60_000, "text": "It is done.", "dialog": all});
    v["brief"]["dialog"] = all;
    let mut a = by_hand(page_of(vec![v]), WIDE);
    let both = |a: &App| {
        let s = draw(a, WIDE);
        assert!(s.contains("deletes \"H0\""), "{s}");
        assert!(s.contains("its question mentions a delete"), "{s}");
    };
    both(&a);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert!(a.assistant.held_text().is_some());
    both(&a);
}

/// Nothing goes while the row that says what `enter` does is out of sight.
#[test]
fn the_row_of_enter_has_to_be_in_sight() {
    use crate::fleet::view::assistant::rich::Row;
    let mut a = by_hand(page_of(samples("needs_you", &[4])), WIDE);
    draw(&a, WIDE);
    let mut rows: Vec<Row> = (0..40).map(Row::Read).collect();
    rows.extend((0..9).map(Row::Must));
    a.assistant_drew(120, &[], &rows, Instant::now());
    later(&mut a, KeyCode::Enter);
    assert_eq!(went(&mut a), 0);
    rows.extend((0..9).map(Row::Does));
    a.assistant_drew(120, &[], &rows, Instant::now());
    later(&mut a, KeyCode::Enter);
    assert_eq!(went(&mut a), 1);
}

/// A path in what it asks is from the folder it asked in, which a list has too: also where nothing of it was
/// looked for.
#[test]
fn a_path_is_from_the_folder_it_was_asked_in() {
    let to = |folder: Option<&str>, card: bool| {
        let mut v = super::asked::asks("Is docs/launch.md fine now?", &super::asked::THREE);
        v["asked"] = json!({"at": NOW - 60_000, "text": "Is docs/launch.md fine now?"});
        if let Some(f) = folder {
            v["asked"]["folder"] = json!(f);
        }
        let mut a = page_of(vec![v]);
        for s in &mut a.snap.sessions {
            s.info.cwd = "/home/u/shop-app".into();
        }
        let mut a = by_hand(a, WIDE);
        if card {
            keys(&mut a, WIDE, &[KeyCode::Right]);
        }
        let area = ratatui::layout::Rect::new(0, 0, WIDE.0, WIDE.1);
        let hit = crate::fleet::view::ui::hit(&a, area, Instant::now(), NOW);
        let l = hit.links.iter().find(|l| l.text.contains("docs/launch.md"));
        let all = || hit.links.iter().map(|l| (&l.text, &l.url));
        l.unwrap_or_else(|| panic!("{:?} {}", all().collect::<Vec<_>>(), draw(&a, WIDE)))
            .url
            .clone()
    };
    for card in [false, true] {
        let tree = "~/git/shop-app/.claude/worktrees/launch";
        let is = to(Some(tree), card);
        assert!(is.ends_with(&format!("/{tree}/docs/launch.md")), "{is}");
        let is = to(None, card);
        assert!(!is.contains("worktrees"), "{is}");
        assert_eq!(to(Some(""), card), is, "an older agent");
    }
}

/// An answer to a session that did something since says that its question may go along; what went in front
/// is before the words once the server said it.
#[test]
fn what_goes_in_front_of_an_answer_is_said() {
    const HELD: &str = "with its question · sends in";
    const FRONT: &str = "You asked: \"Turn it off?\"";
    let given = |since: bool, size: (u16, u16)| {
        let mut v = samples("needs_you", &[4]).remove(0);
        if since {
            v["since"] = json!({"said": 2});
        }
        let mut a = by_hand(
            page_of(vec![v, samples("needs_you", &[14]).remove(0)]),
            size,
        );
        go(&mut a, 4);
        draw(&a, size);
        keys(&mut a, size, &[KeyCode::Char('2'), KeyCode::Enter]);
        a
    };
    for size in [WIDE, (80, 24)] {
        let s = draw(&given(true, size), size);
        let held = if size == WIDE {
            HELD
        } else {
            "you said \"No, leave it\" · with its question · u undo"
        };
        assert!(s.contains(held), "{s}");
        let s = draw(&given(false, size), size);
        assert!(!s.contains("with its question"), "{s}");
    }
    // Past a refusal it may, too.
    let mut a = given(false, WIDE);
    assert_eq!(went(&mut a), 1);
    let no = || "the session has moved on".to_owned();
    a.assistant_conflict(4, "No, leave it".into(), no(), Instant::now());
    go(&mut a, 4);
    draw(&a, WIDE);
    keys(
        &mut a,
        WIDE,
        &[KeyCode::Tab, KeyCode::Enter, KeyCode::Char('y')],
    );
    let s = draw(&a, WIDE);
    assert!(s.contains("with its question · in "), "{s}");

    let sent = |front: Option<&str>, size| {
        let mut a = given(true, size);
        assert_eq!(went(&mut a), 1);
        a.assistant_sent_with(4, front.map(str::to_owned));
        a.assistant_sent(4, Instant::now());
        a
    };
    let a = sent(Some(FRONT), (140, 40));
    let s = draw(&a, (140, 40));
    let row = format!("you said \"{FRONT} No, leave it\"");
    assert!(s.contains(&row) && !s.contains("with its question"), "{s}");
    // Only the owner's words where there is no room, with all of it under the cursor.
    let mut a = sent(Some(FRONT), (80, 24));
    let s = draw(&a, (80, 24));
    assert!(
        s.contains("you said \"No, leave it") && !s.contains("You asked"),
        "{s}"
    );
    go(&mut a, 4);
    let s = draw(&a, (80, 24));
    let at = s
        .lines()
        .position(|l| l.contains(&format!("you said   {FRONT}")));
    let next = s.lines().nth(at.unwrap_or_else(|| panic!("{s}")) + 1);
    assert_eq!(next.unwrap().trim(), "No, leave it");
    let s = draw(&sent(None, (140, 40)), (140, 40));
    assert!(s.contains("you said \"No, leave it\""), "{s}");
}
