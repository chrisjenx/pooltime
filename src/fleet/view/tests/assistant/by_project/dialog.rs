//! A decision as the question dialog, filled in by the assistant: the samples the server's own
//! tests write (`tests/fixtures/assistant-dialogs.json`), drawn and answered.

use super::*;

/// When the samples are read.
const THEN: u64 = 1_798_120_800_000;

/// `v` with its times moved, so that what was four minutes ago still is.
fn moved(v: &mut Value) {
    match v {
        Value::Number(n) => {
            if let Some(t) = n.as_u64().filter(|t| *t > THEN - 1_000_000_000) {
                *v = json!(t + NOW - THEN);
            }
        }
        Value::Array(all) => all.iter_mut().for_each(moved),
        Value::Object(all) => all.values_mut().for_each(moved),
        _ => {}
    }
}

/// The samples of `list`, by their numbers.
pub fn samples(list: &str, ids: &[i64]) -> Vec<Value> {
    let text = include_str!("../../../../../../tests/fixtures/assistant-dialogs.json");
    let mut all: Value = serde_json::from_str(text).unwrap();
    moved(&mut all);
    let of = all[list].as_array().unwrap().clone();
    ids.iter()
        .map(|id| {
            let mut i = of.iter().find(|i| i["id"] == *id).unwrap().clone();
            i["profile"] = ask(1, "x", "x")["profile"].clone();
            i
        })
        .collect()
}

fn sessions_of(items: &[Value]) -> Vec<FleetSession> {
    let one = |i: &Value| {
        let text = |k: &str| i[k].as_str().unwrap().to_owned();
        let mut s = done_session(&text("session_id"), vec![], None);
        s.info.name = text("name");
        s.info.project = text("project");
        s.machine = text("machine");
        if text("name") == "search-filters" {
            s.info.prs = vec![open_pr(44, "open", 6, 0, 0)];
        }
        s
    };
    items.iter().map(one).collect()
}

/// The page with these decisions, and the cursor on the first of them.
pub fn page_of(needs: Vec<Value>) -> App {
    let first = needs[0]["id"].as_i64().unwrap();
    let mut a = open_app(sessions_of(&needs), needs, vec![]);
    let can = [
        "assistant_answers",
        "assistant_looks",
        "assistant_ask",
        "assistant_dialog",
    ];
    a.snap.server_capabilities.extend(can.map(String::from));
    a.links = Some(crate::fleet::view::links::Links::fixed(
        "http://127.0.0.1:20000/t",
    ));
    let mut a = a;
    let t = Instant::now() - Duration::from_secs(5);
    a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), t);
    go(&mut a, first);
    a
}

/// Put the cursor on decision `id`, long enough ago for every key.
pub fn go(a: &mut App, id: i64) {
    let sel = crate::fleet::view::assistant::Sel::Item(id);
    let t = Instant::now() - Duration::from_secs(5);
    a.assistant_click(sel, t);
}

pub fn sample(id: i64) -> App {
    page_of(samples("needs_you", &[id]))
}

/// The rows of the open decision's dialog, from its title to its keys.
fn shape(a: &App, w: u16, h: u16) -> Vec<String> {
    let lines = lines_of(a, w, h);
    let from = row_with(&lines, "    Ask ");
    let to = (from..lines.len())
        .rfind(|n| lines[*n].starts_with("    ") && !lines[*n].trim().is_empty())
        .unwrap();
    let own = |l: &&String| l.starts_with("    ") || l.is_empty();
    let rows = lines[from..=to].iter().take_while(own);
    rows.filter(|l| !l.is_empty()).cloned().collect()
}

fn hint(a: &App) -> String {
    shape(a, 120, 40).pop().unwrap().trim().to_owned()
}

/// The row that starts with `text` at 120x40, without its indent.
fn row(a: &App, text: &str) -> String {
    let lines = lines_of(a, 120, 40);
    lines[row_with(&lines, text)].trim().to_owned()
}

/// The option the pointer is on, by its number.
fn pointer(a: &App) -> Option<usize> {
    let all = shape(a, 120, 40);
    let on = all.iter().find(|l| l.starts_with("    ❯"))?;
    on.split_once(". ")?
        .0
        .trim()
        .rsplit(' ')
        .next()?
        .parse()
        .ok()
}

/// The options with the assistant's mark, by their numbers.
fn marks(a: &App) -> Vec<usize> {
    let of = |l: &String| {
        let (_, rest) = l.split_once(" ✦ ")?;
        rest.split_once(". ")?.0.parse().ok()
    };
    shape(a, 120, 40).iter().filter_map(of).collect()
}

/// The answers that go to the server once the hold is over.
fn sent(a: &mut App) -> Vec<crate::fleet::dialog::DialogAnswer> {
    let mut all = held_out(a);
    all.retain(|x| !matches!(x, Action::AssistantSaw { .. }));
    match &all[..] {
        [Action::AssistantAnswers { answers, .. }] => answers.clone(),
        other => panic!("{other:?}"),
    }
}

/// How many decisions have an answer on their line.
fn held(a: &App) -> usize {
    screen(a, 120, 40).matches("you said \"").count()
}

/// Nothing is held and nothing goes.
fn nothing_goes(a: &mut App) -> bool {
    held(a) == 0
        && held_out(a)
            .iter()
            .all(|x| matches!(x, Action::AssistantSaw { .. }))
}

/// The tool's own dialog as Claude Code 2.1.358 draws it, but for the mark's column, the reason
/// and the words of the keys.
#[test]
fn it_has_the_tools_own_shape() {
    let mut one = samples("needs_you", &[4]).remove(0);
    let q = json!({"header": "Layout", "whose": "its", "question": "Which layout should the acme shop product page use?",
        "options": [
            {"label": "Grid of four (Recommended)", "description": "Four photos of equal size; the page gets 40 px taller."},
            {"label": "One large photo", "description": "The kettle fills the width, three thumbnails under it."},
            {"label": "Photo strip", "description": "A row that scrolls sideways; untested on phones."}],
        "pick": [0], "basis": "rule", "why": "Your rule."});
    one["brief"]["dialog"] = json!([q]);
    let a = page_of(vec![one]);
    let real = [
        "Ask · Layout",
        "Which layout should the acme shop product page use?",
        "❯ 1. Grid of four (Recommended)",
        "     Four photos of equal size; the page gets 40 px taller.",
        "  2. One large photo",
        "     The kettle fills the width, three thumbnails under it.",
        "  3. Photo strip",
        "     A row that scrolls sideways; untested on phones.",
        "  4. Type something else",
    ];
    // The column between the pointer and the numbers is ours.
    let ours: Vec<String> = shape(&a, 120, 40)
        .iter()
        .map(|l| {
            let l: Vec<char> = l.chars().skip(4).collect();
            let option = matches!(l[0], '❯' | ' ');
            let text: String = match option {
                true => l[..2].iter().chain(&l[4..]).collect(),
                false => l.iter().collect(),
            };
            text
        })
        .collect();
    assert_eq!(ours[..real.len()], real);
    assert_eq!(
        ours[real.len()..].len(),
        2,
        "the reason and the keys: {ours:?}"
    );
}

/// Where the pointer starts, for each thing the assistant can have.
#[test]
fn the_pointer_starts_where_the_owner_would_have_it() {
    // (sample, the pointer, the marks, how the reason starts)
    let cases: [(i64, Option<usize>, &[usize], &str); 8] = [
        (4, Some(1), &[1], "✦ I'd say · Your rule for this project"),
        (14, Some(2), &[2], "✦ I'd say · You wanted the best sellers"),
        // A guess is only marked.
        (10, None, &[2], "✦ My guess · The report it replaces"),
        // Something lasting is, too, whatever it rests on.
        (5, None, &[1], "✦ I'd say · Your rule: \"Merge a green PR"),
        // Something to look at first, a job, and one that was not read.
        (3, None, &[], "No pick · Not until you've seen them."),
        (6, None, &[], "No pick · This is yours to do."),
        (
            9,
            None,
            &[],
            "Not read · mini-1 is offline. I read it when it is back.",
        ),
        // Asking the session for what is missing is neither lasting nor a guess.
        (
            7,
            Some(4),
            &[4],
            "✦ I'd say · Nobody can do this from what it wrote.",
        ),
    ];
    for (id, at, marked, why) in cases {
        let mut a = sample(id);
        assert_eq!(pointer(&a), at, "{id}");
        assert_eq!(marks(&a), marked, "{id}");
        row(&a, why);
        // Without one `enter` sends nothing and says what to do.
        if at.is_none() {
            later(&mut a, KeyCode::Enter);
            assert!(nothing_goes(&mut a), "{id}");
            assert!(screen(&a, 120, 40).contains("pick one: 1-"), "{id}");
        }
        // `tab` puts it on the mark.
        let mut a = sample(id);
        press(&mut a, KeyCode::Tab);
        assert_eq!(pointer(&a), marked.first().copied(), "{id}");
        assert_eq!(marks(&a), marked, "{id}");
    }
}

/// The session's recommendation alone never places the pointer and is never marked.
#[test]
fn what_the_session_recommends_is_not_the_assistants_choice() {
    let a = sample(9);
    let lines = shape(&a, 120, 40).join("\n");
    assert!(lines.contains("        2. Green (Recommended)"), "{lines}");
    assert!(!lines.contains('✦'), "{lines}");
}

/// The mark stays on the same rows whatever the owner does.
#[test]
fn the_mark_never_moves() {
    for (id, keys) in [
        (4, "2 1⇥2⎋"),
        (5, "2⇥2⎋"),
        (10, "⇥1⎋"),
        (2, "1 1⇥3 4⎋"),
        (7, "1⇥2⎋"),
    ] {
        let mut a = sample(id);
        let was = marks(&a);
        assert!(!was.is_empty(), "{id}");
        for k in keys.chars() {
            match k {
                '⇥' => press(&mut a, KeyCode::Tab),
                '⎋' => press(&mut a, KeyCode::Esc),
                ' ' => press(&mut a, KeyCode::Down),
                c => ch(&mut a, c),
            };
            assert_eq!(marks(&a), was, "{id} after {k:?} of {keys:?}");
        }
    }
}

/// It reads without colour: a glyph and bold, both nowhere else.
#[test]
fn the_mark_is_a_sign_and_bold() {
    for (w, h) in [(120u16, 40u16), (80, 24)] {
        let mut a = sample(5);
        a.width = w;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            render(f, &a, Instant::now(), NOW);
        })
        .unwrap();
        let buf = term.backend().buffer();
        let lines = lines_of(&a, w, h);
        for (label, marked) in [("Merge it", true), ("Not yet", false)] {
            let y = row_with(&lines, &format!(". {label}"));
            let x = lines[y].chars().position(|c| c == '.').unwrap() + 2;
            let bold = buf[(x as u16, y as u16)]
                .modifier
                .contains(ratatui::style::Modifier::BOLD);
            assert_eq!(bold, marked, "{label} at {w}x{h}");
            assert_eq!(lines[y].contains('✦'), marked, "{label} at {w}x{h}");
            // The numbers stand in one column.
            assert_eq!(x, 11, "{label} at {w}x{h}");
        }
    }
}

/// What each key does, and that no number and no arrow ever sends.
#[test]
fn the_keys_of_one_question() {
    let mut a = sample(4);
    press(&mut a, KeyCode::Down);
    assert_eq!(pointer(&a), Some(2));
    assert_eq!(
        hint(&a),
        "enter to submit with your pick · tab for mine again"
    );
    press(&mut a, KeyCode::Down);
    assert_eq!(pointer(&a), Some(3), "its own words are a row too");
    ch(&mut a, '1');
    assert_eq!(pointer(&a), Some(1));
    ch(&mut a, '9');
    assert_eq!(pointer(&a), Some(1), "no such option");
    press(&mut a, KeyCode::Down);
    press(&mut a, KeyCode::Esc);
    assert_eq!(pointer(&a), Some(1), "as it opened");
    assert!(nothing_goes(&mut a));
    ch(&mut a, '2');
    assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
    let s = screen(&a, 120, 40);
    assert!(s.contains("you said \"No, leave it\""), "{s}");
    let went = sent(&mut a);
    assert_eq!(went.len(), 1);
    assert_eq!(
        went[0].question,
        "Turn coupon stacking off for orders under €20?"
    );
    assert_eq!(went[0].picked, ["No, leave it"]);
    assert_eq!((&went[0].words, &went[0].note), (&None, &None));
}

/// Past the last row the cursor goes to the decision below, and back above the first.
#[test]
fn arrows_leave_at_the_ends() {
    let mut a = page_of(samples("needs_you", &[4, 14]));
    let first = pointer(&a);
    assert_eq!(first, Some(1));
    for _ in 0..3 {
        press(&mut a, KeyCode::Down);
    }
    let s = screen(&a, 120, 40);
    assert!(s.contains("❯ Empty search page"), "{s}");
    // It opened as it was: the arrows gave nothing.
    press(&mut a, KeyCode::Up);
    press(&mut a, KeyCode::Up);
    assert!(screen(&a, 120, 40).contains("❯ Coupon stacking"));
    assert_eq!(pointer(&a), Some(1));
}

/// `space` writes a note to the option the pointer is on, own words where there is none.
#[test]
fn a_note_goes_with_the_answer() {
    let mut a = sample(4);
    ch(&mut a, ' ');
    type_text(&mut a, "but keep it for the gift bundle");
    assert_eq!(row(&a, "Note:"), "3. Note: but keep it for the gift bundle");
    assert_eq!(pointer(&a), Some(1), "the answer is still the option");
    assert!(
        hint(&a).starts_with("enter to submit with the note"),
        "{}",
        hint(&a)
    );
    later(&mut a, KeyCode::Enter);
    let went = sent(&mut a);
    assert_eq!(went[0].picked, ["Yes, go ahead"]);
    assert_eq!(
        went[0].note.as_deref(),
        Some("but keep it for the gift bundle")
    );
    assert_eq!(went[0].words, None);

    // `backspace` at the start of the words makes them the answer.
    let mut a = sample(4);
    ch(&mut a, ' ');
    type_text(&mut a, "only from May");
    press(&mut a, KeyCode::Home);
    press(&mut a, KeyCode::Backspace);
    assert_eq!(pointer(&a), Some(3));
    later(&mut a, KeyCode::Enter);
    let went = sent(&mut a);
    assert!(went[0].picked.is_empty());
    assert_eq!(went[0].words.as_deref(), Some("only from May"));

    // With no pointer there is nothing to note.
    let mut a = sample(3);
    ch(&mut a, ' ');
    type_text(&mut a, "wider photos");
    assert_eq!(row(&a, "3. "), "❯   3. wider photos");
    later(&mut a, KeyCode::Enter);
    assert_eq!(sent(&mut a)[0].words.as_deref(), Some("wider photos"));
}

/// Three questions are filled in at once; it opens on the first that needs the owner, and `enter`
/// sends only when each has an answer.
#[test]
fn several_questions_are_tabs() {
    let mut a = sample(1);
    let tabs = |a: &App| shape(a, 120, 40)[0].trim().to_owned();
    assert_eq!(tabs(&a), "Ask  Guests ✔   Extras   Button   Submit");
    row(&a, "Which extras show under the price?");
    later(&mut a, KeyCode::Enter);
    assert!(nothing_goes(&mut a), "two have no answer");
    let mut a = sample(1);
    // An owner's own answer is not taken back by `tab`, which fills in the rest.
    press(&mut a, KeyCode::Left);
    ch(&mut a, '1');
    press(&mut a, KeyCode::Tab);
    assert_eq!(tabs(&a), "Ask  Guests ✔   Extras ✔   Button ✔   Submit");
    row(&a, "Guests:  Yes, with an email only (Recommended)");
    row(
        &a,
        "Yours. ✦ I'd say \"Yes, and ask to sign up after paying\".",
    );
    row(&a, "Extras:  ✦ Gift wrap, Gift note");
    row(&a, "My guess: the two that need no new work");
    row(&a, "❯ Submit answers");
    // Pressed again it is all the assistant's.
    press(&mut a, KeyCode::Tab);
    row(&a, "Guests:  ✦ Yes, and ask to sign up after paying");
    // A number opens a question to change it, and going on comes back.
    ch(&mut a, '2');
    ch(&mut a, '1');
    ch(&mut a, '3');
    row(
        &a,
        "The two that need no new work; the others need a supplier. You unticked 1 and added 3.",
    );
    press(&mut a, KeyCode::Right);
    press(&mut a, KeyCode::Right);
    row(&a, "Extras:  ✦ Gift note, Engraving");
    row(&a, "Engraving is yours; you left out ✦ Gift wrap.");
    later(&mut a, KeyCode::Enter);
    let went = sent(&mut a);
    let picked: Vec<Vec<String>> = went.into_iter().map(|w| w.picked).collect();
    assert_eq!(
        picked,
        [
            vec!["Yes, and ask to sign up after paying"],
            vec!["Gift note", "Engraving"],
            vec!["Wide"]
        ]
    );
}

/// Without a hook that waits, an answer per question goes as one message: it says so before.
#[test]
fn one_message_is_said_before() {
    let text = "goes as one message: its dialog takes one answer from here";
    let mut v = samples("needs_you", &[1]);
    v[0]["hook"] = json!(false);
    let mut a = page_of(v.clone());
    press(&mut a, KeyCode::Tab);
    row(&a, text);
    v[0]["hook"] = json!(true);
    let mut a = page_of(v);
    press(&mut a, KeyCode::Tab);
    assert!(!screen(&a, 120, 40).contains(text));
}

/// Whose question it is, after the header.
#[test]
fn whose_words_it_is_in() {
    for (id, title) in [
        (9, "Ask · Badge"),
        (14, "Ask · Search · its question and its list"),
        (3, "Ask · Layouts · its question, my options"),
        (4, "Ask · Coupons · my wording of its question, my options"),
        (5, "Ask · Merge · it asked nothing; my question and options"),
        (
            7,
            "Ask · Data form · its question, its options, one of mine",
        ),
    ] {
        assert_eq!(shape(&sample(id), 120, 40)[0].trim(), title, "{id}");
    }
}

/// What it said is above, with its question last where the dialog words it otherwise and left out
/// where the dialog has it; and what happened since.
#[test]
fn the_context_is_above() {
    let rows = |id: i64| {
        let lines = lines_of(&sample(id), 120, 40);
        let (from, to) = (row_with(&lines, "    It "), row_with(&lines, "    Ask "));
        let all: Vec<String> = lines[from..to]
            .iter()
            .map(|l| l.trim().to_owned())
            .collect();
        all.join(" ")
    };
    let own = rows(4);
    assert!(own.starts_with("It asks    Stacking two coupons"), "{own}");
    assert!(own.contains("Shall I turn it off for those?"), "{own}");
    let its = rows(3);
    assert!(
        its.starts_with("It asked   The three product page"),
        "{its}"
    );
    assert!(!its.contains("Are you happy"), "said once: {its}");
    assert!(!its.contains("grid.png"), "a link of its own row: {its}");
    assert!(
        its.contains("Since      6 messages, none from you · it went on to"),
        "{its}"
    );
    let again = rows(10);
    assert!(again.contains("twice, first at "), "{again}");
    assert!(
        again.contains("11 messages, 2 from you about the footer"),
        "{again}"
    );
    assert!(again.contains(", then stopped at "), "{again}");
    assert!(
        rows(5).starts_with("It says    All 6 checks"),
        "{}",
        rows(5)
    );
}

/// What the answer does is said before it goes, once the pointer is on it, and not before.
#[test]
fn something_lasting_takes_two_keys_and_says_what_it_does() {
    let mut a = sample(5);
    assert_eq!(hint(&a), "tab or 1 to pick it · then enter to submit");
    press(&mut a, KeyCode::Tab);
    assert_eq!(
        hint(&a),
        "enter merges #44 · 5 seconds to take it back with u"
    );
    ch(&mut a, '2');
    assert!(!hint(&a).contains("merges"), "{}", hint(&a));
    press(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    let s = screen(&a, 120, 40);
    assert!(
        s.contains("merges #44 · sends in "),
        "while it is held too: {s}"
    );
}

/// `u` within the hold puts the pointer, the note and the words back.
#[test]
fn undo_brings_the_whole_dialog_back() {
    let mut a = sample(1);
    press(&mut a, KeyCode::Tab);
    ch(&mut a, '1');
    ch(&mut a, '3');
    ch(&mut a, '1');
    press(&mut a, KeyCode::Down);
    ch(&mut a, ' ');
    type_text(&mut a, "from May");
    press(&mut a, KeyCode::Esc);
    let was = shape(&a, 120, 40);
    let t = Instant::now() + Duration::from_secs(3);
    a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), t);
    assert!(held(&a) == 1, "{}", screen(&a, 120, 40));
    ch(&mut a, 'u');
    assert!(held(&a) == 0);
    assert_eq!(shape(&a, 120, 40), was);
    assert!(nothing_goes(&mut a));
}

/// After an answer the cursor goes on by itself, to a pointer that may stand: `enter` waits for
/// 600 ms, and one that is held down never gets through.
#[test]
fn enter_waits_where_the_cursor_came_by_itself() {
    for (ms, goes) in [(50, false), (200, false), (500, false), (700, true)] {
        let mut a = page_of(samples("needs_you", &[4, 14]));
        let t = Instant::now() + Duration::from_secs(5);
        key_at(&mut a, KeyCode::Enter, t);
        assert_eq!(held(&a), 1);
        let next = t + Duration::from_millis(ms);
        if !goes {
            assert!(drawn_at(&a, next).contains("enter in a moment"), "{ms}");
        }
        key_at(&mut a, KeyCode::Enter, next);
        assert_eq!(held(&a), if goes { 2 } else { 1 }, "{ms}");
    }
    let mut a = page_of(samples("needs_you", &[4, 14]));
    hold_key(
        &mut a,
        KeyCode::Enter,
        Instant::now() + Duration::from_secs(5),
        300,
    );
    assert_eq!(held(&a), 1, "held down");
}

fn drawn_at(a: &App, now: Instant) -> String {
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| {
        render(f, a, now, NOW);
    })
    .unwrap();
    let buf = term.backend().buffer();
    let line = |y| (0..120).map(|x| buf[(x, y)].symbol()).collect::<String>();
    (0..40).map(line).collect::<Vec<_>>().join("\n")
}

/// What was given on a decision that is still open waits there, grey, until `tab`.
#[test]
fn what_was_given_earlier_is_not_sent_by_an_enter_in_passing() {
    let mut a = page_of(samples("needs_you", &[4, 14]));
    go(&mut a, 14);
    ch(&mut a, '1');
    go(&mut a, 4);
    let t = Instant::now() + Duration::from_secs(5);
    key_at(&mut a, KeyCode::Enter, t);
    assert!(
        hint(&a).starts_with("tab for what you gave here"),
        "{}",
        hint(&a)
    );
    key_at(&mut a, KeyCode::Enter, t + Duration::from_secs(2));
    assert_eq!(held(&a), 1);
    key_at(&mut a, KeyCode::Tab, t + Duration::from_secs(4));
    assert_eq!(
        pointer(&a),
        Some(1),
        "the owner's pick, not the assistant's"
    );
    key_at(&mut a, KeyCode::Enter, t + Duration::from_secs(6));
    assert_eq!(held(&a), 2);
}

/// The option that asks the session goes its own way, never as an answer.
#[test]
fn asking_first_is_no_answer() {
    let mut a = sample(7);
    assert!(hint(&a).starts_with("enter to ask it"), "{}", hint(&a));
    later(&mut a, KeyCode::Enter);
    let all = held_out(&mut a);
    assert!(matches!(&all[..], [Action::AssistantAsk(7)]), "{all:?}");
}

/// An older server gets the same answers as one text.
#[test]
fn a_server_without_answers_gets_words() {
    let mut a = sample(4);
    (a.snap.server_capabilities).retain(|c| c != "assistant_answers");
    ch(&mut a, ' ');
    type_text(&mut a, "from May");
    later(&mut a, KeyCode::Enter);
    let all = held_out(&mut a);
    match &all[..] {
        [Action::AssistantAnswer { text, .. }] => {
            assert!(text.contains("Yes, go ahead"), "{text}");
            assert!(text.contains("from May"), "{text}");
        }
        other => panic!("{other:?}"),
    }
}

/// The answers the server refused are in their dialog again, words and all.
#[test]
fn a_refused_answer_is_back_in_its_dialog() {
    let mut a = sample(4);
    ch(&mut a, ' ');
    type_text(&mut a, "from May");
    later(&mut a, KeyCode::Enter);
    assert_eq!(sent(&mut a).len(), 1);
    let why = "the session's machine is offline".to_owned();
    a.assistant_restore(4, "x".into(), why, false, Instant::now());
    assert_eq!(pointer(&a), Some(1));
    row(&a, "3. Note: from May");
    let s = screen(&a, 120, 40);
    assert!(s.contains("offline"), "{s}");
    // The cursor came back by itself: `tab` takes it up.
    assert!(hint(&a).starts_with("tab for what you gave here"));
    press(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    assert_eq!(held(&a), 1, "{}", screen(&a, 120, 40));
    assert_eq!(sent(&mut a)[0].note.as_deref(), Some("from May"));
}

/// The questions may change while the owner is at them: what still fits stays, and `enter` waits
/// for a look.
#[test]
fn a_question_that_changed_is_not_answered_by_the_old_answer() {
    let mut a = sample(4);
    ch(&mut a, ' ');
    type_text(&mut a, "from May");
    press(&mut a, KeyCode::Esc);
    let mut v = samples("needs_you", &[4]);
    v[0]["brief"]["dialog"][0]["question"] = json!("Turn it off for every order?");
    load(&mut a, overview(v, vec![], vec![]), vec![]);
    later(&mut a, KeyCode::Enter);
    assert!(held(&a) == 0, "{}", screen(&a, 120, 40));
    assert!(screen(&a, 120, 40).contains("from May"), "never lost");
}

/// Where rows are short: what gives way, and what never does.
#[test]
fn what_never_goes_where_rows_are_short() {
    let long = "It keeps every one of the photos and moves the price under them. ".repeat(5);
    for (w, h) in [(120, 40), (100, 30), (80, 24), (56, 30)] {
        for many in [1, 4] {
            let ids = [4, 14, 10, 5];
            let mut v = samples("needs_you", &ids[..many]);
            for o in v[0]["brief"]["dialog"][0]["options"]
                .as_array_mut()
                .unwrap()
            {
                o["description"] = json!(long);
            }
            let mut a = page_of(v);
            a.width = w;
            let s = screen(&a, w, h);
            for text in [
                "Coupon stacking",
                "Ask · Coupons",
                "Turn coupon stacking off",
                "✦ 1. Yes, go ahead",
                "2. No, leave it",
                "3. Type something else",
                "✦ I'd say · Your rule",
                "enter to submit",
            ] {
                assert!(s.contains(text), "{text:?} at {w}x{h} with {many}:\n{s}");
            }
        }
    }
}

/// The server says why an answer was not used, short enough for its row; the words stay.
#[test]
fn each_refusal_of_an_answer_is_said() {
    let said = |code: &str, message: &str| {
        let e = anyhow::Error::new(crate::fleet::retry::Refused {
            status: reqwest::StatusCode::CONFLICT,
            retry_after: None,
            message: message.into(),
            code: Some(code.into()),
        });
        match crate::fleet::view::answer_failed(4, "x".into(), false, &e) {
            crate::fleet::view::Msg::AssistantRestore { reason, .. } => reason,
            crate::fleet::view::Msg::AssistantConflict { reason, .. } => format!("? {reason}"),
            _ => panic!("{message}"),
        }
    };
    let first = said("answered_first", "that dialog was answered first");
    assert_eq!(first, "answered in the session first");
    let hidden = said("hidden_label", "part of a picked option is hidden here");
    assert_eq!(
        hidden,
        "part of that label is hidden: answer in your own words"
    );
    let moved = "the session has moved on: send with \"force\": true to answer anyway";
    assert_eq!(said("moved_on", moved), "? the session has moved on");
}
