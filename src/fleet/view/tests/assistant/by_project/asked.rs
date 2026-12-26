//! What a session really asks: long questions with lists and paths in them, and a progress note before.

use super::dialog::{go, page_of, samples, sent, sized};
use super::gate::{by_hand, draw, fetched, keys, listed, status, went, WIDE};
use super::*;

pub const SMALL: (u16, u16) = (80, 24);
const NOTE: &str = "The badge is done and its 14 tests pass.";
const ASK: &str = "Which of these goes out first?";

/// Some 900 characters, as a session writes them: what it is about, a list with paths, and the ask.
fn long_question() -> String {
    format!(
        "The spring sale needs three changes, and only one of them fits before Friday. \
         The banner is drawn and waits for its words. The size guide is written, but its table is \
         wider than a phone, so it scrolls sideways there until somebody cuts two columns. \
         The new basket is the largest: it keeps what a guest put in for a week, needs a table of its \
         own, and I have only tried it on the staging shop.\n\n\
         What each of them touches:\n\
         1. ~/shop-app/src/banner/sale.tsx: the words and one picture\n\
         2. ~/shop-app/docs/size-guide/table.md: two columns less\n\
         3. ~/shop-app/src/basket/store.ts: a new table, and a job that empties it\n\n\
         The other two go out the week after, unless something comes up with the payment page. \
         If two of them went out together nobody could tell which of them moved the numbers, and \
         the numbers are what the shop looks at in January. \
         I can't do two at once, as they all change the start page. {ASK}"
    )
}

/// Item 9, a dialog of the session's own, with `question` and these options.
pub fn asks(question: &str, options: &[(&str, &str)]) -> Value {
    let mut v = samples("needs_you", &[9]).remove(0);
    let options: Vec<Value> = (options.iter())
        .map(|(l, d)| json!({"label": l, "description": d}))
        .collect();
    let q =
        json!({"question": question, "header": "Sale", "multi_select": false, "options": options});
    v.as_object_mut().unwrap().remove("unread");
    v["question"] = json!(question);
    v["asked"] = json!({"at": NOW - 60_000, "text": NOTE, "dialog": [q]});
    let mut q = q;
    q["whose"] = json!("its");
    q["pick"] = json!([1]);
    q["basis"] = json!("rule");
    q["why"] = json!("Your rule: small things first");
    v["brief"]["dialog"] = json!([q]);
    v
}

pub const THREE: [(&str, &str); 3] = [
    (
        "The banner",
        "It goes out tonight, and the other two next week with the size guide first.",
    ),
    (
        "The size guide",
        "I cut the two columns and it goes out on Thursday, once you saw it on a phone.",
    ),
    (
        "The basket",
        "It goes out on Friday, and I stay with it over the weekend in case it is slow.",
    ),
];

pub fn at(v: Value, size: (u16, u16)) -> App {
    let mut a = page_of(vec![v]);
    sized(&mut a, size.0, size.1);
    a
}

fn card(v: Value, size: (u16, u16)) -> App {
    let mut a = at(v, size);
    press(&mut a, KeyCode::Right);
    assert!(a.assistant.card_open());
    a
}

/// The question is the sentence that asks; what leads up to it is above, and the options, the row to
/// type on, the reason and the keys are always there.
#[test]
fn a_long_question_is_its_last_sentence() {
    let q = long_question();
    assert!(q.chars().count() > 900, "{}", q.chars().count());
    for size in [WIDE, SMALL] {
        let a = at(asks(&q, &THREE), size);
        let lines = lines_of(&a, size.0, size.1);
        let ask = row_with(&lines, &format!("    {ASK}"));
        for (n, (label, _)) in THREE.iter().enumerate() {
            row_with(&lines[ask..], &format!("{}. {label}", n + 1));
        }
        for w in [
            "4. Type something else",
            "Your rule: small things first",
            "enter to submit",
        ] {
            row_with(&lines[ask..], w);
        }
        let from = row_with(&lines, "It asks ");
        assert!(from < ask);
        let text = lines.join("\n");
        assert!(!text.contains(NOTE), "that is on the card: {text}");
        if size == WIDE {
            // There is room for all of it, in its own lines.
            let about = &lines[from..ask];
            assert!(
                about[0].contains("The spring sale needs three changes"),
                "{text}"
            );
            for (n, name) in ["sale.tsx", "table.md", "store.ts"].iter().enumerate() {
                let row = &about[row_with(about, name)];
                assert!(row.trim().starts_with(&format!("{}. ", n + 1)), "{row}");
            }
            assert!(!about.iter().any(|l| l.contains('…')), "{text}");
        } else {
            // Its end, two rows at the least, under how much is missing.
            assert!(lines[from].contains("It asks    … "), "{text}");
            assert!(lines[from].contains(" lines before this"), "{text}");
            assert!(lines[from].contains("→ all of it"), "{text}");
            let head = row_with(&lines, "Ask · Sale");
            assert!(head >= from + 3, "{text}");
            assert!(lines[head - 1].ends_with("start page."), "{text}");
        }
    }
}

/// The card has the note, and all of the question.
#[test]
fn the_card_has_the_note_and_the_whole_question() {
    let a = card(asks(&long_question(), &THREE), (120, 70));
    let lines = lines_of(&a, 120, 70);
    let note = row_with(&lines, NOTE);
    let about = row_with(&lines, "three changes, and only one of them fits");
    let ask = row_with(&lines, ASK);
    assert!(note < about && about < ask, "{lines:#?}");
    assert_eq!(lines.join("\n").matches(ASK).count(), 1);
}

/// It goes from the smallest usual screen: what asks, what is picked and that there is more are there.
#[test]
fn a_long_question_is_answered_on_a_small_screen() {
    let mut a = by_hand(at(asks(&long_question(), &THREE), SMALL), SMALL);
    keys(&mut a, SMALL, &[KeyCode::Char('2'), KeyCode::Enter]);
    assert_eq!(went(&mut a), 1, "{}: {}", status(&a), draw(&a, SMALL));
}

/// Which sentence asks, and that one that asks nothing stays whole.
#[test]
fn what_asks_is_the_last_sentence_that_does() {
    let more =
        "It is the third time that this came up since the summer, and each time it was put off, \
                because nobody had looked at what the shop loses while the old prices stand there.";
    let shows = |q: &str| {
        let lines = lines_of(&at(asks(q, &THREE), WIDE), 120, 40);
        let ask = row_with(&lines, "Ask · Sale") + 1;
        let end = row_with(&lines, "1. The banner");
        let ask: Vec<&str> = lines[ask..end].iter().map(|l| l.trim()).collect();
        let ask = ask.join(" ").trim().to_owned();
        (ask, lines.join("\n"))
    };
    let (ask, _) = shows(&format!("Should it go? {more} Or do we wait?"));
    assert_eq!(ask, "Or do we wait?");
    // What stands after it follows it.
    let (ask, _) = shows(&format!("{more} Do we wait? The table stays as it is."));
    assert_eq!(ask, "Do we wait? The table stays as it is.");
    let after = screen(
        &card(
            asks(
                &format!("{more} Do we wait? The table stays as it is."),
                &THREE,
            ),
            WIDE,
        ),
        120,
        40,
    );
    assert!(after.contains("The table stays as it is."), "{after}");
    // Neither a file, a number nor a short form ends a sentence, and an address asks nothing.
    let odd =
        format!("{more} See v1.2.3, e.g. The list at https://shop.example/?a=b and say which.");
    let (ask, s) = shows(&odd);
    assert!(
        ask.ends_with("and say which.") && ask.starts_with("It is the third"),
        "{s}"
    );
    let (ask, _) = shows(&format!(
        "{more} Is v1.2 of `docs/list.md`, e.g. The short one, fine?"
    ));
    assert_eq!(ask, "Is v1.2 of docs/list.md, e.g. The short one, fine?");
    // A short one is not cut up.
    let (ask, _) = shows("The badge is red. Keep it?");
    assert_eq!(ask, "The badge is red. Keep it?");
}

/// Of a message in prose what stands before the question is what it is about; what follows is under it.
#[test]
fn prose_shows_what_stands_before_the_question() {
    let mut v = samples("needs_you", &[10]).remove(0);
    let q = "Should the export have the archived orders too?";
    v["asked"]["text"] = json!(format!(
        "The nightly export writes one file a day.\n\n{q}\n\nThe tests are green, by the way."
    ));
    v["asked"]["quote"] = json!(q);
    let s = screen(&at(v.clone(), WIDE), 120, 40);
    assert!(
        s.contains("It asked   The nightly export writes one file a day."),
        "{s}"
    );
    for s in [s, screen(&card(v, WIDE), 120, 40)] {
        let at = |t: &str| row_with(&s.lines().map(str::to_owned).collect::<Vec<_>>(), t);
        let ask = at(&format!(" {q}"));
        assert_eq!(at("The tests are green, by the way."), ask + 1, "{s}");
        assert_eq!(s.matches(q).count(), 1, "{s}");
        assert!(
            at("1. Yes, all orders") == ask + 2 && !s.contains("→ all"),
            "{s}"
        );
    }
}

/// Where not all of it fits it has every row that is left.
#[test]
fn what_it_is_about_has_the_rows_that_are_left() {
    let rows = |h: u16| {
        let lines = lines_of(&at(asks(&long_question(), &THREE), (80, h)), 80, h);
        let (from, to) = (row_with(&lines, "It asks "), row_with(&lines, "Ask · Sale"));
        let bare = lines[..row_with(&lines, "❯ / to start")].iter();
        let bare = bare.skip(from).filter(|l| l.trim().is_empty()).count();
        (to - from, bare)
    };
    let all: Vec<(usize, usize)> = (25..40).map(rows).collect();
    assert!(all.windows(2).all(|w| w[0].0 <= w[1].0), "{all:?}");
    assert!(all.iter().all(|(_, bare)| *bare <= 3), "{all:?}");
    // Two rows, and the one that says how much is missing.
    assert!(all[0].0 == 3 && all[14].0 > 12, "{all:?}");
}

/// The descriptions of the options go before the last two rows of what it is about.
#[test]
fn descriptions_go_before_the_context() {
    let many: Vec<(&str, &str)> = THREE.iter().chain(&THREE).copied().collect();
    let mut v = asks(&long_question(), &many);
    for (n, o) in v["brief"]["dialog"][0]["options"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        o["label"] = json!(format!("Way {n}"));
    }
    let lines = lines_of(&at(v, SMALL), 80, 24);
    let (from, head) = (row_with(&lines, "It asks "), row_with(&lines, "Ask · Sale"));
    assert_eq!(head - from, 3, "{lines:#?}");
    assert!(
        !lines.join("\n").contains("It goes out tonight"),
        "{lines:#?}"
    );
    row_with(&lines, "6. Way 5");
    row_with(&lines, "enter to submit");
}

/// An address is whole. A path is, too, where its row has the room, and else its middle gives way; as a
/// link both open what was written, and that is what is sent.
#[test]
fn a_path_gives_way_in_its_middle() {
    let label = "Keep ~/shop-app/docs/sale/plans/of/this/december/and/of/the/next/one/plan.md";
    let page = "https://live.shop.example/guides/sizes/table.html?lang=en#top";
    let q = format!("Is ~/shop-app/.scratch/basket-on-a-phone.png fine, next to {page}?");
    let about = "Leaves ~/shop-app/docs/old/list.md there";
    for size in [WIDE, SMALL] {
        let mut a = by_hand(at(asks(&q, &[(label, about), ("No", "")]), size), size);
        let s = draw(&a, size);
        let short = "~/shop-app/…/sale/plans/of/this/december/and/of/the/next/one/plan.md";
        let name = if size == WIDE { &label[5..] } else { short };
        for whole in [
            "Is ~/shop-app/.scratch/basket-on-a-phone.png fine",
            page,
            about,
            name,
        ] {
            assert!(s.contains(whole), "{whole}: {s}");
        }
        let area = ratatui::layout::Rect::new(0, 0, size.0, size.1);
        let hit = crate::fleet::view::ui::hit(&a, area, Instant::now(), NOW);
        for (name, to) in [
            (page, page),
            (
                name,
                "docs/sale/plans/of/this/december/and/of/the/next/one/plan.md",
            ),
        ] {
            let link = hit.links.iter().find(|l| l.text == name);
            assert!(link.is_some_and(|l| l.url.contains(to)), "{name}: {s}");
        }
        keys(&mut a, size, &[KeyCode::Char('1'), KeyCode::Enter]);
        assert_eq!(sent(&mut a)[0].picked, [label]);
    }
    // A command is no name of a file.
    let s = screen(
        &at(asks("Shall I run `rm -r docs/old/plan.md`?", &THREE), WIDE),
        120,
        40,
    );
    assert!(s.contains("rm -r docs/old/plan.md"), "{s}");
}

/// Item 15 with its steps in the message that asks, with a line before what leads them in.
fn key_job() -> Value {
    let mut v = samples("more_jobs", &[15]).remove(0);
    let lead = "The size guide needs a new key. Please make one in the console:";
    v["asked"] = json!({"at": NOW - 60_000, "text": format!("{lead}\n\n```\nshop keys add sizes\n```\n\nThen paste it here.")});
    v["brief"]["todo"] = json!([{"do": "shop keys add sizes", "from": "message"}]);
    v["brief"]["also"] = json!([]);
    v["brief"]["passages"] = json!([{"from": "message", "of": 4, "lines": [
        {"n": 1, "text": "The size guide needs a new key."},
        {"n": 2, "text": "Please make one in the console:", "over": true, "joined": true},
        {"n": 3, "text": "shop keys add sizes", "step": 0, "code": true},
        {"n": 4, "text": "Then paste it here.", "after": true},
    ]}]);
    v
}

/// A job whose steps are in the message that asks has it once: around the steps.
#[test]
fn a_jobs_message_is_there_once() {
    let v = key_job();
    for size in [WIDE, SMALL] {
        let lines = lines_of(&at(v.clone(), size), size.0, size.1);
        let words: Vec<&str> = lines.iter().flat_map(|l| l.split_whitespace()).collect();
        let s = words.join(" ");
        for once in [
            "The size guide needs a new key.",
            "Please make one in the console:",
        ] {
            assert_eq!(s.matches(once).count(), 1, "{once}: {s}");
        }
        assert!(!s.contains("It says") && !s.contains("It asks"), "{s}");
        assert!(s.contains("▸ shop keys add sizes"), "{s}");
        // It is one paragraph.
        assert!(
            lines.iter().any(|l| l.contains("new key. Please make")),
            "{lines:#?}"
        );
    }
}

/// Only the question and the answers that go are read for what they mention.
#[test]
fn an_option_that_does_not_go_is_not_mentioned() {
    let ways = [
        ("Clean up", "Branches that are done go."),
        ("Merge by yourself", "You merge what is green."),
    ];
    let q = "Which of these may I always do?";
    let mut v = asks(q, &ways);
    v["question"] = json!(format!("{q} Options: Clean up / Merge by yourself"));
    v["brief"]["needs"] = json!("Say whether it may merge by itself.");
    v["brief"]["dialog"][0]["multi_select"] = json!(true);
    v["brief"]["dialog"][0]["pick"] = json!([]);
    let mut a = by_hand(at(v, WIDE), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Char('1')]);
    let s = draw(&a, WIDE);
    assert!(
        !s.contains("mentions") && s.contains("enter to submit"),
        "{s}"
    );
    keys(&mut a, WIDE, &[KeyCode::Char('2')]);
    assert!(draw(&a, WIDE).contains("merge"), "{}", draw(&a, WIDE));
}

/// A name is cut only where its row is full.
#[test]
fn a_name_has_the_room_there_is() {
    let name = "New product pages, asking first, sizes";
    let mut v = samples("needs_you", &[4, 9]);
    v[1]["brief"]["topic"] = json!(name);
    let mut a = page_of(v);
    for size in [WIDE, SMALL] {
        for on in [4, 9] {
            go(&mut a, on);
            sized(&mut a, size.0, size.1);
            let s = screen(&a, size.0, size.1);
            assert!(s.contains(name), "{on}: {s}");
        }
    }
}

/// Whatever the size, what goes was asked in sight, with all that it is about or that there is more.
fn nothing_is_left_out_unsaid(widths: [u16; 2]) {
    let list = "Three drawings are ready to look at:\n- ~/shop-app/docs/sizes/phone.png\n\
                - ~/shop-app/docs/sizes/wide.png\n- ~/shop-app/docs/sizes/watch.png\n\
                Does the first one go into the guide for good?";
    let (mut whole, mut cut) = (0, 0);
    for (q, begins, asks_it) in [
        (
            long_question(),
            "The spring sale needs three changes, and only",
            ASK,
        ),
        (
            list.to_owned(),
            "Three drawings are ready",
            "Does the first one go into the guide for good?",
        ),
    ] {
        for (w, h) in widths
            .into_iter()
            .flat_map(|w| (14..60).step_by(3).map(move |h| (w, h)))
        {
            let size = (w, h);
            let mut a = by_hand(at(asks(&q, &THREE), size), size);
            let s = draw(&a, size);
            // The row with the keys is never pushed off.
            assert!(s.contains("enter "), "{size:?}: {s}");
            keys(&mut a, size, &[KeyCode::Enter]);
            if went(&mut a) == 0 {
                continue;
            }
            let words: Vec<&str> = s.split_whitespace().collect();
            let words = words.join(" ");
            assert!(words.contains(asks_it), "{size:?}: {s}");
            assert!(words.contains("2. The size guide"), "{size:?}: {s}");
            let more = s.contains("→ all ") || s.contains("↑ ") || s.contains(" before this");
            let all = words.contains(begins);
            assert!(more || all, "{size:?}: {s}");
            whole += usize::from(all);
            cut += usize::from(!all);
        }
    }
    assert!(whole > 9 && cut > 9, "{whole} {cut}");
}

in_parts!(nothing_is_left_out_unsaid: narrow([60, 80]), wide([120, 170]));

/// Once it closed what leads up to the question is still above it, and what was picked below.
#[test]
fn a_closed_long_question_is_split_the_same() {
    let mut a = page_of(vec![
        asks(&long_question(), &THREE),
        samples("needs_you", &[14]).remove(0),
    ]);
    go(&mut a, 9);
    sized(&mut a, 80, 24);
    a.assistant_conflict(
        9,
        "x".into(),
        "the session has moved on".into(),
        Instant::now(),
    );
    let left = samples("needs_you", &[14]);
    load(&mut a, overview(left, vec![], vec![]), vec![]);
    let lines = lines_of(&a, 80, 24);
    let (from, ask) = (
        row_with(&lines, "It asked   … "),
        row_with(&lines, &format!("    {ASK}")),
    );
    assert!(lines[from].contains("→ all "), "{lines:#?}");
    assert!(
        from < ask && lines[ask + 1].contains("The banner"),
        "{lines:#?}"
    );
}

/// Once it is answered, too, with what was said beside it.
#[test]
fn an_answered_name_has_the_room_there_is() {
    let name = "New product pages, asking first, sizes";
    let mut v = asks("Which goes first?", &THREE);
    v["brief"]["topic"] = json!(name);
    let mut a = by_hand(at(v, WIDE), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    let s = draw(&a, WIDE);
    assert!(
        s.contains(&format!("{name}  you said \"The size guide\"")),
        "{s}"
    );
}

/// Of what stands before the steps in the session's message the page has the last three lines.
#[test]
fn a_job_has_the_nearest_lines_of_its_message() {
    let mut v = samples("more_jobs", &[15]).remove(0);
    let before: Vec<String> = (1..=5).map(|n| format!("Line {n} says a thing.")).collect();
    let text = format!("{}\nshop keys add sizes", before.join("\n"));
    v["asked"] = json!({"at": NOW - 60_000, "text": text});
    v["brief"]["todo"] = json!([{"do": "shop keys add sizes", "from": "message"}]);
    v["brief"]["also"] = json!([]);
    let mut lines: Vec<Value> = (before.iter().zip(1..))
        .map(|(t, n)| json!({"n": n, "text": t}))
        .collect();
    lines.push(json!({"n": 6, "text": "shop keys add sizes", "step": 0}));
    v["brief"]["passages"] = json!([{"from": "message", "of": 6, "lines": lines}]);
    let s = screen(&at(v.clone(), WIDE), 120, 40);
    let has: Vec<bool> = before.iter().map(|l| s.contains(l.as_str())).collect();
    assert_eq!(has, [false, false, true, true, true], "{s}");
    assert!(s.contains("→ all 6 lines as written"), "{s}");
    // Where they stand in no message that is here, that message is above.
    let mut other = v.clone();
    other["asked"]["text"] = json!("It is one key.\n\nIs it made?");
    let s = screen(&at(other, WIDE), 120, 40);
    assert!(s.contains("It asks    It is one key."), "{s}");
    // But for the one right before the step.
    assert!(
        s.contains("Line 5") && !s.contains("Line 3") && !s.contains("Line 4"),
        "{s}"
    );
    // Those of another message are there as they were.
    v["brief"]["passages"][0]["at"] = json!(NOW - 900_000);
    let s = screen(&at(v, WIDE), 120, 40);
    assert_eq!(s.matches("says a thing.").count(), 6, "all of it: {s}");
    assert!(s.contains("It asks    Line 1 says a thing."), "{s}");
}

/// The name of the session goes before that of the decision is cut.
#[test]
fn a_long_name_goes_before_its_session() {
    let name = "Rule on the prices of the guides that nobody bought in May";
    let mut v = samples("needs_you", &[9]);
    v[0]["brief"]["topic"] = json!(name);
    let session = "the-session-that-reads-the-old-files";
    v[0]["name"] = json!(session);
    v[0]["always_ask"] = json!(true);
    v[0]["reason"] = json!("hard limit: money");
    let mut a = page_of(v);
    sized(&mut a, 120, 40);
    let lines = lines_of(&a, 120, 40);
    let at = |lines: &[String]| lines[row_with(lines, "❯ Rule on")].clone();
    assert!(
        at(&lines).contains(name) && at(&lines).contains(&session[..20]),
        "{lines:#?}"
    );
    sized(&mut a, 100, 40);
    let lines = lines_of(&a, 100, 40);
    assert!(
        at(&lines).contains(name) && !at(&lines).contains(&session[..9]),
        "{lines:#?}"
    );
}

/// The message that comes after its decision changes nothing that was asked, and is waited for on one row.
#[test]
fn a_message_that_comes_later_is_no_change() {
    for v in [key_job(), asks(&long_question(), &THREE)] {
        let mut a = by_hand(page_of(vec![listed(v.clone())]), WIDE);
        a.server = None;
        let s = draw(&a, WIDE);
        assert!(s.contains("reading its message"), "{s}");
        assert_eq!(s.matches("It asks").count(), 1, "{s}");
        fetched(&mut a, v);
        let s = draw(&a, WIDE);
        assert!(!s.contains("changed"), "{s}");
    }
}

/// Its row says what the assistant would answer, whether or not its brief has that, too.
#[test]
fn a_closed_row_has_the_pick_of_its_dialog() {
    let label = "Into ~/shop-app/docs/guide.md";
    let v = asks(&long_question(), &[("The banner", ""), (label, "")]);
    let mut a = page_of(vec![samples("needs_you", &[4]).remove(0), v]);
    go(&mut a, 4);
    let s = screen(&a, 120, 40);
    assert!(
        s.contains("I'd say \"Into ~/shop-app/docs/guide.md\""),
        "{s}"
    );
}

/// What leads up to the question is there once, wherever else it stands.
#[test]
fn a_long_question_in_prose_is_there_once() {
    let mut v = samples("needs_you", &[10]).remove(0);
    let about = "The nightly export writes one file a day, and the archived orders of that day are in none.";
    let more =
        "The report that reads it counts what is open, so nobody has missed them until the summer.";
    let q = "Should the export have them too?";
    let note = "The export runs again.";
    let all = format!("{about} {more} {q}");
    v["asked"]["text"] = json!(format!("{note}\n\n{about} {more}\n\n{q}"));
    v["asked"]["quote"] = json!(q);
    v["question"] = json!(all);
    v["brief"]["dialog"][0]["question"] = json!(all);
    v["brief"]["dialog"][0]["whose"] = json!("its");
    let a = at(v.clone(), WIDE);
    for s in [screen(&a, 120, 40), screen(&card(v.clone(), WIDE), 120, 40)] {
        for once in [
            note,
            "The nightly export writes",
            "The report that reads it",
        ] {
            assert_eq!(s.matches(once).count(), 1, "{once}: {s}");
        }
    }
    // The same with the question in one piece in its message.
    v["asked"]["text"] = json!(format!("{note}\n\n{all} Nothing else waits."));
    v["asked"]["quote"] = json!(all);
    v["brief"]["dialog"][0]["question"] = json!(format!("{all} Nothing else waits."));
    let s = screen(&card(v, WIDE), 120, 40);
    assert_eq!(s.matches("The nightly export writes").count(), 1, "{s}");
    assert_eq!(s.matches("Nothing else waits.").count(), 1, "{s}");
}

/// What the page doesn't show is said, but not what is beside the page.
#[test]
fn what_is_elsewhere_is_said() {
    let more =
        "It is the third time that this came up since the summer, and it was put off each time.";
    let q = format!("{more} {more} Do we wait? The table stays.");
    let arrow = |v: &Value, w: u16| {
        let s = screen(&at(v.clone(), (w, 40)), w, 40);
        s.contains("→ all ")
    };
    let mut v = asks(&q, &THREE);
    v["asked"].as_object_mut().unwrap().remove("text");
    assert!(!arrow(&v, 120), "all of it is here");
    let short = asks("Do we wait?", &THREE);
    assert!(arrow(&short, 120), "the note");
    assert!(!arrow(&short, 170), "it is beside the page");
}

/// The question is found in its message with the marks around and in it, and leaves none behind.
#[test]
fn marks_hide_no_question() {
    let archived = "Should the export have the archived orders too?";
    let short = "Should the export have them too?";
    for (asks, q, after) in [
        (
            "**Should the export have the archived orders too?**",
            archived,
            "",
        ),
        (
            "1. Should the export have the archived orders too?",
            archived,
            "",
        ),
        (
            "Should the `export` have the **archived** orders too?",
            archived,
            "",
        ),
        (
            "Should the `export` have them too? No hurry.",
            short,
            "No hurry.",
        ),
    ] {
        let mut v = samples("needs_you", &[10]).remove(0);
        v["asked"]["times"] = json!(1);
        v["asked"]["quote"] = json!(q);
        v["brief"]["dialog"][0]["question"] = json!(q);
        for lead in [
            "It writes one file a day.\n\n",
            "It writes one file a day. ",
        ] {
            if lead.ends_with(' ') && asks.starts_with('1') {
                continue;
            }
            v["asked"]["text"] = json!(format!("{lead}{asks}"));
            let s = screen(&at(v.clone(), WIDE), 120, 40);
            let at = s.lines().position(|l| l.contains("It asked ")).unwrap();
            let (row, next) = (s.lines().nth(at).unwrap(), s.lines().nth(at + 1).unwrap());
            assert!(next.trim().starts_with("Since "), "{asks}: {s}");
            let row = row.split_once("It asked ").unwrap().1.trim();
            let (said, all) = row.split_once("  →").unwrap_or((row, ""));
            assert_eq!(said.trim(), "It writes one file a day.", "{asks}: {s}");
            assert!(all.is_empty() && s.contains(after), "{asks}: {s}");
            assert_eq!(s.matches(q).count(), 1, "{asks}: {s}");
        }
    }
}

/// A line of the message that begins with an option's label is left out only when it says no more
/// than the option does.
#[test]
fn a_condition_that_begins_with_an_option_is_said() {
    let with = |line: &str, desc: &str| {
        let mut v = samples("needs_you", &[8]).remove(0);
        let ask = "What shall I do with the old table?";
        v.as_object_mut().unwrap().remove("unread");
        v["question"] = json!(ask);
        v["asked"] = json!({"at": NOW - 60_000, "quote": ask, "text":
            format!("The new table is filled.\n\n{line}\n\n{ask}\n\n- Drop it\n- Keep it")});
        v["brief"]["dialog"] = json!([{"question": ask, "header": "Table", "multi_select": false,
            "whose": "its_list", "options": [{"label": "Drop it", "description": desc},
                {"label": "Keep it", "description": ""}]}]);
        v
    };
    for size in [WIDE, SMALL] {
        for line in [
            "Drop it only if nobody reads it any more.",
            "- Drop it, but only after Friday's backup",
            "**Drop it** would also empty the live one.",
            "1. Drop it: and tell the others",
        ] {
            let s = screen(&at(with(line, ""), size), size.0, size.1);
            let said = line
                .trim_start_matches(['-', '1', '.', ' '])
                .replace("**", "");
            assert!(s.contains(&said), "{line}: {s}");
            // An option that says something else doesn't say it either.
            let s = screen(&at(with(line, "The table goes."), size), size.0, size.1);
            assert!(s.contains(&said), "{line}: {s}");
        }
        for (line, desc) in [
            ("- Drop it", ""),
            ("Drop it.", ""),
            ("- **Drop it**: nobody reads it", "nobody reads it"),
            (
                "- Drop it - Nobody reads it.",
                "Nobody reads it, as far as I see",
            ),
        ] {
            let s = screen(&at(with(line, desc), size), size.0, size.1);
            let times = s.matches("Drop it").count();
            assert_eq!(times, 1, "{line}: {s}");
        }
    }
}

/// What only comes up says whose words it is in: those of the question, or what goes.
#[test]
fn a_mention_says_whose_it_is() {
    let v = || {
        asks(
            "The orders are copied. Shall I drop the old one?",
            &[("Yes", ""), ("No, keep it", "")],
        )
    };
    for size in [WIDE, SMALL] {
        let mut a = by_hand(at(v(), size), size);
        let s = draw(&a, size);
        assert!(s.contains("its question mentions a drop"), "{s}");
        // The owner's own words.
        keys(&mut a, size, &[KeyCode::Char('3')]);
        type_text(&mut a, "drop it on Monday");
        let s = draw(&a, size);
        assert!(s.contains("mentions a drop"), "{s}");
        assert!(!s.contains("its question mentions"), "{s}");
    }
}
