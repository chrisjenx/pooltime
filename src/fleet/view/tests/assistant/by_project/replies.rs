//! Answers given where they are asked: ticks and the owner's own words at their questions, what
//! goes out of them, and that none is lost or lands under another question.

use super::*;

use crate::fleet::view::ui::AMBER;

const MERGE: &str = "Merge #12: yes, merge it.";

/// Two questions of one session: whether to merge, and a colour with no suggestion.
fn two_things(id: i64, name: &str) -> Value {
    let mut v = ask(id, name, "Merge #12, and which colour for the lid?");
    v["reason"] = json!("judge held it for the owner");
    v["brief"] = json!({
        "summary": "The lid is drawn.", "needs": "Settle both.", "topic": "Merge and lid",
        "recommend_action": "none",
        "parts": [
            {"label": "Merge #12", "ask": "Merge PR #12 now?",
             "options": ["Yes, merge it", "Not yet"], "pick": 0, "basis": "rule"},
            {"label": "Lid colour", "ask": "Which colour for the lid?",
             "options": ["Orange", "Red"]}
        ]
    });
    v
}

/// A third question for [`two_things`].
fn add_box(v: &mut Value) {
    let box_ = json!({"label": "Box", "ask": "Which box?", "options": ["A", "B"]});
    v["brief"]["parts"].as_array_mut().unwrap().push(box_);
}

/// Three questions nothing risky hangs on.
fn calm(id: i64, name: &str) -> Value {
    let mut v = several(id, name);
    v["always_ask"] = json!(false);
    v["reason"] = json!("judge held it for the owner");
    v
}

fn say(a: &mut App, text: &str) {
    ch(a, ' ');
    assert!(a.assistant.writing());
    type_text(a, text);
}

/// `v` with its first question agreed with and the rest picked by the last number, refused by the
/// server and taken up again: what "Send anyway?" is asked about.
fn refused(v: Value) -> App {
    let questions = v["brief"]["parts"].as_array().unwrap().len();
    let mut a = paged(home(vec![v, ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Tab);
    for _ in 1..questions {
        later(&mut a, KeyCode::Char('2'));
    }
    let text = text_of(&a);
    later(&mut a, KeyCode::Enter);
    assert!(!a.assistant.confirming(), "never on a first send");
    assert_eq!(held_out(&mut a), [answer(1, &text)]);
    a.assistant_conflict(1, text, "the session has moved on".into(), Instant::now());
    press(&mut a, KeyCode::Up);
    a
}

fn text_of(a: &App) -> String {
    a.assistant.reply_text()
}

/// Item `v` as a fetch has it now.
fn reread(a: &mut App, all: Vec<Value>) {
    load(a, overview(all, vec![], vec![]), vec![]);
}

#[test]
fn a_pick_shows_at_its_question_and_nowhere_else() {
    for key in [KeyCode::Tab, KeyCode::Char('1')] {
        let mut a = paged(home(vec![two_things(1, "one")]));
        later(&mut a, key);
        for (w, h) in [(120, 40), (80, 24)] {
            let lines = lines_of(&a, w, h);
            let has: Vec<&String> = lines.iter().filter(|l| l.contains("merge it")).collect();
            assert_eq!(has.len(), 1, "{lines:#?}");
            assert!(
                has[0].contains(&format!("✓ 1 of 2   {MERGE}")),
                "{lines:#?}"
            );
            row_with(&lines, "▸ 2 of 2   Which colour for the lid?");
        }
    }
    // One question: the tick takes the number's place, and the label stays with what is suggested.
    let mut a = paged(home(vec![ready(1, "one", "Which region?", "West")]));
    ch(&mut a, ' ');
    press(&mut a, KeyCode::Esc);
    let mut b = paged(home(vec![taste(1, "one", "The red kettle")]));
    ch(&mut b, '2');
    let lines = lines_of(&b, 120, 40);
    row_with(&lines, "    My guess   1  The red kettle");
    row_with(&lines, "               ✓  The blue kettle");
    assert_eq!(screen(&b, 120, 40).matches("The blue kettle").count(), 1);
    assert!(!screen(&b, 120, 40).contains("tab agree"));
}

#[test]
fn an_answered_question_reads_as_the_line_that_is_sent() {
    let mut a = paged(home(vec![calm(1, "one")]));
    for c in ['1', '2', '3'] {
        later(&mut a, KeyCode::Char(c));
    }
    let lines = lines_of(&a, 120, 40);
    let folded: Vec<String> = (lines.iter())
        .filter_map(|l| l.trim().strip_prefix("✓ "))
        .map(|l| l.split_once("   ").unwrap().1.replace("  ← my guess", ""))
        .collect();
    assert_eq!(folded.len(), 3);
    assert_eq!(folded.join("\n"), text_of(&a));
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a), [answer(1, &folded.join("\n"))]);
}

#[test]
fn own_words_at_a_question_go_under_its_label_unchanged() {
    let mut a = paged(home(vec![two_things(1, "one")]));
    ch(&mut a, ' ');
    row_with(&lines_of(&a, 120, 40), "    You say    to one, as typed");
    // No letter is a command, no space or stop is added or taken away.
    type_text(&mut a, "not  yet; x u b 1?");
    row_with(&lines_of(&a, 120, 40), "    You say    not  yet; x u b 1?");
    later(&mut a, KeyCode::Enter);
    ch(&mut a, '2');
    assert_eq!(
        text_of(&a),
        "Merge #12: not  yet; x u b 1?\nLid colour: red."
    );
}

#[test]
fn words_and_picks_mix_in_one_reply() {
    let mut a = paged(home(vec![two_things(1, "one"), ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Tab);
    say(&mut a, "teal, like the box");
    let lines = lines_of(&a, 80, 24);
    row_with(&lines, "    ✓ 1 of 2   Merge #12: yes, merge it.");
    row_with(&lines, "    You say    teal, like the box");
    assert!(footer(&a).starts_with("enter send · shift+enter new line"));
    // The merge that is ticked is said, whatever was typed beside it.
    press(&mut a, KeyCode::Esc);
    let lines = lines_of(&a, 120, 40);
    let at = row_with(&lines, "    You say    teal, like the box");
    assert_eq!(lines[at + 1], "    enter      merges #12");
    later(&mut a, KeyCode::Enter);
    let all = "Merge #12: yes, merge it.\nLid colour: teal, like the box";
    assert_eq!(held_out(&mut a), [answer(1, all)]);
}

#[test]
fn the_yn_is_under_the_answers_and_only_y_sends() {
    let mut a = refused(two_things(1, "one"));
    a.width = 120;
    for no in [KeyCode::Char('n'), KeyCode::Esc] {
        later(&mut a, KeyCode::Enter);
        for other in [
            KeyCode::Enter,
            KeyCode::Tab,
            KeyCode::Char('1'),
            KeyCode::Char('/'),
            KeyCode::Char(' '),
            KeyCode::Down,
        ] {
            later(&mut a, other);
            assert!(a.assistant.confirming(), "{other:?}");
        }
        assert!(held_out(&mut a).is_empty());
        press(&mut a, no);
        assert!(!a.assistant.confirming());
        assert_eq!(text_of(&a), "Merge #12: yes, merge it.\nLid colour: red.");
    }
    // Short: the answers and the question stay in sight, the facts go.
    later(&mut a, KeyCode::Enter);
    assert!(screen(&a, 120, 40).ends_with("─\n"), "no other key acts");
    let text = screen(&a, 80, 16);
    for t in [MERGE, "Lid colour: red.", "n cancel"] {
        assert!(text.contains(t), "{t}: {text}");
    }
}

#[test]
fn typed_words_are_never_screened_and_never_cleared_by_esc_or_a_number() {
    // Words alone never ask, whatever is in them.
    let mut a = paged(home(vec![two_things(1, "one"), ask(2, "two", "B?")]));
    say(&mut a, "merge it, then delete the branch and deploy");
    later(&mut a, KeyCode::Enter);
    say(&mut a, "drop the table of colours");
    later(&mut a, KeyCode::Enter);
    assert!(!a.assistant.confirming());
    let all = "Merge #12: merge it, then delete the branch and deploy\n\
               Lid colour: drop the table of colours";
    assert_eq!(held_out(&mut a), [answer(1, all)]);

    let mut a = paged(home(vec![two_things(1, "one")]));
    say(&mut a, "after lunch");
    press(&mut a, KeyCode::Esc);
    ch(&mut a, '2');
    assert_eq!(text_of(&a), "Merge #12: after lunch");
    assert_eq!(
        footer(&a),
        "question 1 has your words: space edits them, ctrl+c clears them"
    );
    later(&mut a, KeyCode::Tab);
    assert_eq!(text_of(&a), "Merge #12: after lunch");
    // `esc` clears what is ticked, never what is typed, and says so before it leaves.
    later(&mut a, KeyCode::Enter);
    ch(&mut a, '2');
    press(&mut a, KeyCode::Esc);
    assert_eq!(text_of(&a), "Merge #12: after lunch");
    press(&mut a, KeyCode::Esc);
    assert!(a.assistant.on_page());
    assert_eq!(
        footer(&a),
        "your words here are not sent: enter sends them, ctrl+c clears them"
    );
    press(&mut a, KeyCode::Esc);
    assert!(!a.assistant.on_page());
    press(&mut a, KeyCode::Enter);
    row_with(&lines_of(&a, 120, 40), "Merge #12: after lunch");
    // The page came to it by itself: a key takes it up.
    assert!(text_of(&a).is_empty());
    later(&mut a, KeyCode::Tab);
    assert_eq!(text_of(&a), "Merge #12: after lunch", "still there");
}

#[test]
fn words_put_a_tick_aside_and_an_emptied_line_brings_it_back() {
    let mut a = paged(home(vec![two_things(1, "one")]));
    later(&mut a, KeyCode::Tab);
    press(&mut a, KeyCode::Backspace);
    row_with(&lines_of(&a, 120, 40), "✓  Yes, merge it");
    say(&mut a, "no");
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("1  Yes, merge it") && !text.contains("✓"),
        "{text}"
    );
    press(&mut a, KeyCode::Backspace);
    press(&mut a, KeyCode::Backspace);
    row_with(&lines_of(&a, 120, 40), "✓  Yes, merge it");
    assert_eq!(text_of(&a), MERGE);
}

#[test]
fn enter_in_a_typed_answer_never_sends_while_questions_are_left() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    say(&mut a, "the green one");
    assert!(
        footer(&a).starts_with("enter next question · "),
        "{}",
        footer(&a)
    );
    let t = Instant::now() + Duration::from_secs(3600);
    // Pressed twice, or held down: it goes on to the next question and no further.
    hold_key(&mut a, KeyCode::Enter, t, 90);
    assert!(!a.assistant.writing() && held_out(&mut a).is_empty());
    assert_eq!(text_of(&a), "Photo: the green one");
    let text = screen(&a, 120, 40);
    assert!(text.contains("✓ 1 of 3   Photo: the green one"), "{text}");
    assert!(text.contains("▸ 2 of 3"), "{text}");
}

#[test]
fn own_words_can_go_without_the_rest() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Tab);
    say(&mut a, "a third");
    later(&mut a, KeyCode::Enter);
    assert!(
        footer(&a).starts_with("enter send without question 3 · 1-3 answer question 3"),
        "{}",
        footer(&a)
    );
    later(&mut a, KeyCode::Enter);
    assert_eq!(
        held_out(&mut a),
        [answer(1, "Photo: the red kettle.\nSize: a third")]
    );
    // All of it in one's own words: one more `enter` than one question takes.
    let mut a = paged(home(vec![calm(1, "one")]));
    say(&mut a, "leave the page as it is");
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Enter);
    assert_eq!(
        held_out(&mut a),
        [answer(1, "Photo: leave the page as it is")]
    );
}

#[test]
fn what_goes_without_a_question_says_so_while_yn_is_asked() {
    let mut v = two_things(1, "one");
    add_box(&mut v);
    let mut a = paged(home(vec![v]));
    later(&mut a, KeyCode::Tab);
    say(&mut a, "teal");
    later(&mut a, KeyCode::Enter);
    let foot = a.assistant_footer(120);
    assert!(foot.starts_with("enter send without question 3"), "{foot}");
    assert_eq!(act_line(&a, 120, 40), "merges #12");
    later(&mut a, KeyCode::Enter);
    let text = sent_text(&held_out(&mut a));
    a.assistant_conflict(1, text, "the session has moved on".into(), Instant::now());
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    let lines = lines_of(&a, 120, 40);
    let row = &lines[row_with(&lines, "3 of 3   Which box?")];
    assert!(row.ends_with("goes without an answer"), "{row}");
    row_with(
        &lines,
        "    y          sends \"Merge #12: yes, merge it. Lid…\" to whatever it asks now",
    );
    assert!(foot_of(&lines).contains("Send anyway? y send · n cancel"));
}

#[test]
fn picks_alone_never_go_without_the_rest() {
    let mut a = paged(home(vec![calm(1, "one")]));
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    assert_eq!(footer(&a), "1 question left to answer");
    // An empty line is no answer either.
    ch(&mut a, ' ');
    later(&mut a, KeyCode::Enter);
    assert!(!a.assistant.writing() && held_out(&mut a).is_empty());
}

#[test]
fn a_double_enter_sends_one_answer() {
    for gap in [40, 200, 400, 700, 2000] {
        let mut a = paged(home(vec![calm(1, "one"), calm(2, "two")]));
        // The other decision is answered already, and not sent.
        press(&mut a, KeyCode::Down);
        for c in ['1', '1', '1'] {
            later(&mut a, KeyCode::Char(c));
        }
        press(&mut a, KeyCode::Up);
        for c in ['2', '2', '2'] {
            later(&mut a, KeyCode::Char(c));
        }
        let t = Instant::now() + Duration::from_secs(7200);
        key_at(&mut a, KeyCode::Enter, t);
        key_at(&mut a, KeyCode::Enter, t + Duration::from_millis(gap));
        assert_eq!(a.assistant.card_id(), Some(2));
        let sent = a.assistant_tick(t + Duration::from_secs(60));
        assert_eq!(sent.len(), 1, "{gap}: {sent:?}");
        // It waits for a key of its own.
        assert!(text_of(&a).is_empty());
        row_with(&lines_of(&a, 120, 40), "tab your answers again");
        key_at(&mut a, KeyCode::Tab, t + Duration::from_secs(9));
        assert!(text_of(&a).starts_with("Photo: the red kettle."));
    }
}

#[test]
fn a_paste_keeps_its_line_breaks_and_sends_nothing() {
    let mut a = paged(home(vec![two_things(1, "one")]));
    later(&mut a, KeyCode::Tab);
    a.paste(
        "teal\n\n  - like the box\r\n  - not the lid\n",
        Instant::now(),
    );
    assert!(a.assistant.writing() && held_out(&mut a).is_empty());
    let lines = lines_of(&a, 80, 24);
    let at = row_with(&lines, "    You say    teal");
    assert_eq!(lines[at + 1].trim(), "");
    assert_eq!(lines[at + 2], "                 - like the box");
    press(&mut a, KeyCode::Esc);
    assert_eq!(
        text_of(&a),
        "Merge #12: yes, merge it.\nLid colour: teal\n\n  - like the box\n  - not the lid"
    );
    // All of it above what it does, line for line.
    let lines = lines_of(&a, 80, 24);
    let at = row_with(&lines, "    You say    teal");
    assert_eq!(lines[at + 3].trim(), "- not the lid");
    assert!(lines[at + 5].contains("enter      merges #12"));
}

#[test]
fn long_words_wrap_under_themselves_and_scroll_past_eight_lines() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    a.width = 80;
    a.page = 16;
    let words: Vec<String> = (0..70).map(|n| format!("kettle{n}")).collect();
    say(&mut a, &words.join(" "));
    let lines = lines_of(&a, 80, 24);
    let at = row_with(&lines, "    You say    ↑ ");
    assert!(lines[at].trim_end().ends_with(" lines"), "{lines:#?}");
    let last = row_with(&lines, "kettle69");
    assert_eq!(last - at, 8, "{lines:#?}");
    assert!(lines[at + 1].starts_with("               kettle"));
    assert!(lines.iter().all(|l| l.chars().count() <= 80));
    // The cursor stands after the last word, in the frame.
    let (x, y) = cursor(&a, 80, 24);
    assert_eq!(y as usize, last);
    assert_eq!(x as usize, lines[last].trim_end().chars().count());
    // ↑ goes through it, row by row, to its first word.
    for _ in 0..20 {
        press(&mut a, KeyCode::Up);
    }
    let lines = lines_of(&a, 80, 24);
    row_with(&lines, "    You say    kettle0 ");
    row_with(&lines, "↓ ");
    assert_eq!(a.assistant.card_id(), Some(1), "never off the decision");
}

/// Where the terminal's cursor is.
fn cursor(a: &App, w: u16, h: u16) -> (u16, u16) {
    use ratatui::backend::{Backend, TestBackend};
    let mut t = ratatui::Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| {
        crate::fleet::view::ui::render(f, a, Instant::now(), NOW);
    })
    .unwrap();
    let at = t.backend_mut().get_cursor_position().unwrap();
    (at.x, at.y)
}

#[test]
fn undo_puts_every_answer_back_at_its_question() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Char('2'));
    say(&mut a, "a third");
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Char('3'));
    let (before, was) = (text_of(&a), screen(&a, 120, 40));
    later(&mut a, KeyCode::Enter);
    assert!(text_of(&a).is_empty(), "the next decision has none of it");
    ch(&mut a, 'u');
    assert_eq!(text_of(&a), before);
    let now = screen(&a, 120, 40);
    for l in was.lines().filter(|l| l.contains(" of 3   ")) {
        assert!(now.contains(l), "{l}: {now}");
    }
    assert!(!a.assistant.writing());
    // Its words can be edited where they are.
    press(&mut a, KeyCode::Backspace);
    press(&mut a, KeyCode::Backspace);
    ch(&mut a, ' ');
    type_text(&mut a, " of it");
    assert!(
        text_of(&a).contains("Size: a third of it\n"),
        "{}",
        text_of(&a)
    );
}

fn came_back(a: &mut App) -> String {
    later(a, KeyCode::Tab);
    say(a, "teal, like the box");
    later(a, KeyCode::Enter);
    ch(a, 'y');
    let sent = held_out(a);
    let [Action::AssistantAnswer { text, .. }] = &sent[..] else {
        panic!("{sent:?}");
    };
    let why = "the session has moved on";
    a.assistant_conflict(1, text.clone(), why.into(), Instant::now());
    text.clone()
}

#[test]
fn a_returned_answer_is_at_its_questions() {
    let mut a = paged(home(vec![two_things(1, "one"), ask(2, "two", "B?")]));
    let all = came_back(&mut a);
    // The cursor is elsewhere: its row says so.
    let lines = lines_of(&a, 120, 40);
    row_with(&lines, "2 answers kept");
    row_with(&lines, "not sent: one has moved on");
    row_with(&lines, "1 not sent");
    row_with(&lines_of(&a, 80, 24), "2 answers came back · 12m");
    press(&mut a, KeyCode::Up);
    assert_eq!(text_of(&a), all);
    let lines = lines_of(&a, 120, 40);
    row_with(&lines, "    ✓ 1 of 2   Merge #12: yes, merge it.");
    row_with(&lines, "    ✓ 2 of 2   Lid colour: teal, like the box");
    assert!(
        footer(&a).starts_with("enter send again · backspace change an answer · ctrl+c clear"),
        "{}",
        footer(&a)
    );
    // It asks: where the words go, and that the session moved on.
    later(&mut a, KeyCode::Enter);
    row_with(
        &lines_of(&a, 120, 40),
        "    y          sends \"Merge #12: yes, merge it. Lid…\" to whatever it asks now",
    );
    assert_eq!(
        footer(&a),
        "one has moved on. Send anyway? y send · n cancel"
    );
    ch(&mut a, 'y');
    assert_eq!(
        held_out(&mut a),
        [Action::AssistantAnswer {
            id: 1,
            text: all,
            force: true
        }]
    );
}

#[test]
fn a_returned_answer_the_cursor_landed_on_waits_for_tab() {
    let mut a = paged(home(vec![two_things(1, "one")]));
    let all = came_back(&mut a);
    assert_eq!(a.assistant.card_id(), Some(1));
    let text = screen(&a, 120, 40);
    assert!(text.contains(MERGE) && !text.contains("✓"), "{text}");
    assert!(text.contains("tab your answers again"), "{text}");
    later(&mut a, KeyCode::Enter);
    assert!(!a.assistant.confirming() && text_of(&a).is_empty());
    later(&mut a, KeyCode::Tab);
    assert_eq!(text_of(&a), all);
    // `ctrl+c` gives it up, a question at a time.
    a.assistant_interrupt(Instant::now());
    assert_eq!(text_of(&a), MERGE);
    a.assistant_interrupt(Instant::now());
    assert!(text_of(&a).is_empty());
    assert!(!screen(&a, 120, 40).contains("not sent"));
}

#[test]
fn unsent_answers_stay_with_their_decision() {
    let mut a = paged(home(vec![
        two_things(1, "one"),
        ready(2, "two", "Which size?", "Small"),
        ask(3, "three", "C?"),
    ]));
    let first = a.assistant.card_id().unwrap();
    later(&mut a, KeyCode::Tab);
    let given = text_of(&a);
    press(&mut a, KeyCode::Down);
    assert!(text_of(&a).is_empty());
    let lines = lines_of(&a, 120, 40);
    let amber = row_with(&lines, "1 answer, not sent");
    assert_eq!(fg_at(&rendered(&a, 120, 40), "1 answer, not").0, AMBER);
    assert!(amber > 0);
    say(&mut a, "half a thought");
    press(&mut a, KeyCode::Esc);
    let second = a.assistant.card_id().unwrap();
    press(&mut a, KeyCode::Down);
    row_with(&lines_of(&a, 80, 24), "your words, not sent · 12m");
    // Leaving the page, the mode, and a refresh keep both.
    press(&mut a, KeyCode::Left);
    ctrl_n(&mut a);
    ctrl_n(&mut a);
    press(&mut a, KeyCode::Enter);
    // The page came to the first by itself.
    assert!(text_of(&a).is_empty());
    later(&mut a, KeyCode::Tab);
    let mut seen = Vec::new();
    for _ in 0..3 {
        seen.push((a.assistant.card_id().unwrap(), text_of(&a)));
        press(&mut a, KeyCode::Down);
    }
    assert!(seen.contains(&(first, given)), "{seen:?}");
    assert!(
        seen.iter()
            .any(|(id, t)| *id == second && t.contains("half a thought")),
        "{seen:?}"
    );
    assert!(held_out(&mut a).is_empty());
    // Closing the view says what was not sent.
    let said = a.assistant_unsent();
    assert!(
        said.iter()
            .any(|l| l.contains("half a thought") && l.contains("you had not sent it")),
        "{said:?}"
    );
}

#[test]
fn enter_sends_the_open_decision_only() {
    let mut a = paged(home(vec![
        calm(1, "one"),
        calm(2, "two"),
        ask(3, "three", "C?"),
    ]));
    for c in ['1', '1', '1'] {
        later(&mut a, KeyCode::Char(c));
    }
    press(&mut a, KeyCode::Down);
    for c in ['2', '2', '2'] {
        later(&mut a, KeyCode::Char(c));
    }
    later(&mut a, KeyCode::Enter);
    assert_eq!(
        held_out(&mut a),
        [answer(
            2,
            "Photo: the blue kettle.\nSize: all of it.\nCaption: no."
        )]
    );
}

#[test]
fn an_answer_never_lands_under_another_question() {
    let part = |label: &str, ask: &str| json!({"label": label, "ask": ask, "options": ["A", "B"]});
    let with = |parts: Vec<Value>| {
        let mut v = calm(1, "one");
        v["brief"]["parts"] = json!(parts);
        v
    };
    let (x, y, z) = (
        part("X", "Which x?"),
        part("Y", "Which y?"),
        part("Z", "Which z?"),
    );
    let half = || {
        let mut a = paged(home(vec![with(vec![x.clone(), y.clone()])]));
        later(&mut a, KeyCode::Char('1'));
        say(&mut a, "my own y");
        a
    };
    // Another question first, and the order changed: each answer is with its own.
    let mut a = half();
    reread(&mut a, vec![with(vec![z.clone(), y.clone(), x.clone()])]);
    assert!(a.assistant.writing(), "still at the same question");
    type_text(&mut a, "!");
    assert_eq!(text_of(&a), "Y: my own y!\nX: A.");
    later(&mut a, KeyCode::Enter);
    row_with(&lines_of(&a, 120, 40), "▸ 1 of 3   Which z?");
    // Its question went: the words are kept apart, and never sent for another.
    let mut a = half();
    reread(&mut a, vec![with(vec![x.clone(), z.clone()])]);
    assert!(a.assistant.writing(), "the line stays open on them");
    assert_eq!(text_of(&a), "X: A.");
    press(&mut a, KeyCode::Esc);
    let lines = lines_of(&a, 120, 40);
    let at = row_with(&lines, "    Kept       my own y");
    assert!(lines[at + 1].contains("for \"Y\", no longer asked · space then ctrl+y"));
    // Put in by hand where the owner writes, they are kept once.
    press(&mut a, KeyCode::Esc);
    let mut a = half();
    reread(&mut a, vec![with(vec![x.clone(), z.clone()])]);
    press(&mut a, KeyCode::Esc);
    ch(&mut a, ' ');
    a.handle_key(
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
        Instant::now(),
    );
    assert_eq!(text_of(&a), "X: A.\nZ: my own y");
    assert!(!screen(&a, 120, 40).contains("Kept"));
    // Asked again, they are at their question again.
    let mut a = half();
    reread(&mut a, vec![with(vec![x.clone(), z.clone()])]);
    reread(&mut a, vec![with(vec![x.clone(), y.clone()])]);
    assert_eq!(text_of(&a), "X: A.\nY: my own y");
    // The same words with other answers are another question for a tick, too.
    let mut a = half();
    let mut other = x.clone();
    other["options"] = json!(["B", "A"]);
    reread(&mut a, vec![with(vec![other, y.clone()])]);
    assert_eq!(text_of(&a), "Y: my own y");
    // And a brief without questions of its own takes neither.
    let mut a = half();
    reread(&mut a, vec![ask(1, "one", "Which kettle?")]);
    press(&mut a, KeyCode::Esc);
    assert!(text_of(&a).is_empty());
    row_with(&lines_of(&a, 120, 40), "    Kept       my own y");
}

#[test]
fn questions_that_change_under_the_yn_send_nothing() {
    let mut a = refused(two_things(1, "one"));
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.confirming());
    let mut v = two_things(1, "one");
    v["brief"]["parts"][1]["ask"] = json!("Which colour for the box?");
    reread(&mut a, vec![v]);
    assert!(!a.assistant.confirming());
    ch(&mut a, 'y');
    assert!(held_out(&mut a).is_empty());
    assert_eq!(text_of(&a), MERGE);
    row_with(
        &lines_of(&a, 120, 40),
        "▸ 2 of 2   Which colour for the box?",
    );
}

#[test]
fn a_new_question_beside_a_ticked_merge_leaves_what_it_does() {
    let mut a = paged(home(vec![two_things(1, "one")]));
    later(&mut a, KeyCode::Tab);
    assert_eq!(act_line(&a, 120, 40), "", "`enter` would not send");
    let mut v = two_things(1, "one");
    add_box(&mut v);
    reread(&mut a, vec![v]);
    later(&mut a, KeyCode::Char('1'));
    assert_eq!(act_line(&a, 120, 40), "");
    later(&mut a, KeyCode::Char('1'));
    assert_eq!(act_line(&a, 120, 40), "merges #12");
    // The owner's words in the merge's place: nothing is said of those.
    for _ in 0..3 {
        press(&mut a, KeyCode::Backspace);
    }
    say(&mut a, "hold on until Monday");
    assert_eq!(act_line(&a, 120, 40), "");
}

#[test]
fn words_for_a_decision_that_closed_stay_in_sight() {
    let both = || vec![two_things(1, "one"), ask(2, "two", "B?")];
    let mut a = paged(home(both()));
    say(&mut a, "after lunch");
    reread(&mut a, vec![ask(2, "two", "B?")]);
    // Being typed: the cursor stays, and `enter` sends nothing.
    assert_eq!(a.assistant.card_id(), Some(1));
    type_text(&mut a, "!");
    press(&mut a, KeyCode::Esc);
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Enter);
    assert!(held_out(&mut a).is_empty());
    let lines = lines_of(&a, 120, 40);
    row_with(&lines, "resolved without you · your words, not sent");
    row_with(&lines, "Merge #12: after lunch!");
    // Still there after leaving, until they are cleared.
    press(&mut a, KeyCode::Left);
    press(&mut a, KeyCode::Enter);
    row_with(&lines_of(&a, 120, 40), "your words, not sent");
    while a.assistant.card_id() != Some(1) {
        press(&mut a, KeyCode::Down);
    }
    a.assistant_interrupt(Instant::now());
    assert!(!screen(&a, 120, 40).contains("your words"));
}

#[test]
fn the_card_has_the_same_answers_in_the_same_places() {
    let mut a = paged(home(vec![two_things(1, "one"), ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Tab);
    press(&mut a, KeyCode::Right);
    assert!(a.assistant.card_open());
    let lines = lines_of(&a, 120, 40);
    row_with(&lines, " ✓ 1 of 2    Merge #12: yes, merge it.");
    row_with(&lines, " ▸ 2 of 2    Which colour for the lid?");
    say(&mut a, "teal");
    row_with(&lines_of(&a, 80, 24), " You say     teal");
    assert!(footer(&a).starts_with("enter send · shift+enter new line"));
    // Back on the page and in again, nothing went.
    press(&mut a, KeyCode::Esc);
    press(&mut a, KeyCode::Left);
    assert!(text_of(&a).ends_with("Lid colour: teal"));
    press(&mut a, KeyCode::Right);
    let lines = lines_of(&a, 120, 40);
    let at = row_with(&lines, " You say     teal");
    assert_eq!(lines[at + 1], " enter       merges #12");
    later(&mut a, KeyCode::Enter);
    let all = "Merge #12: yes, merge it.\nLid colour: teal";
    assert_eq!(held_out(&mut a), [answer(1, all)]);
}

#[test]
fn an_older_server_without_questions_takes_ticks_and_words() {
    let mut v = ask(1, "one", "Which colour for the lid?");
    v["suggested_answers"] = json!(["Orange", "Red"]);
    let mut a = paged(home(vec![v.clone()]));
    ch(&mut a, '2');
    row_with(&lines_of(&a, 120, 40), "               ✓  Red");
    say(&mut a, "teal, with a dot.");
    let text = screen(&a, 120, 40);
    assert!(text.contains("2  Red") && !text.contains("✓"), "{text}");
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a), [answer(1, "teal, with a dot.")]);
}

/// Words to a session that asked nothing go as they are typed, held like an answer.
#[test]
fn words_to_a_working_session_go_from_its_row() {
    let mut s = done_session("s-x", vec![], None);
    s.info.name = "Search index".into();
    s.info.created_at = Some(NOW - 12 * 60_000);
    s.info.project = SHOP.into();
    s.info.state = crate::fleet::proto::SessionState::Working;
    s.info.status = Some(crate::fleet::proto::SessionStatus::Busy);
    let on = || {
        let mut a = paged(open_app(vec![s.clone()], vec![ask(1, "one", "A?")], vec![]));
        press(&mut a, KeyCode::Down);
        press(&mut a, KeyCode::Right);
        press(&mut a, KeyCode::Down);
        a
    };
    let mut a = on();
    assert!(footer(&a).starts_with("space write"), "{}", footer(&a));
    // How old it is, at the right as in the sessions list.
    let lines = lines_of(&a, 120, 40);
    let line = &lines[row_with(&lines, "Search index")];
    assert!(line.ends_with("  12m"), "{line}");
    ch(&mut a, ' ');
    row_with(
        &lines_of(&a, 120, 40),
        "You say    to Search index, as typed",
    );
    type_text(&mut a, "delete the old rows, x");
    assert!(footer(&a).starts_with("enter send to Search index · shift+enter"));
    // Moved away and back, they are there.
    press(&mut a, KeyCode::Esc);
    press(&mut a, KeyCode::Up);
    row_with(&lines_of(&a, 120, 40), "your words, not sent");
    press(&mut a, KeyCode::Down);
    later(&mut a, KeyCode::Enter);
    assert!(!a.assistant.confirming(), "never screened");
    let row = |a: &App| {
        let lines = lines_of(a, 120, 40);
        lines[row_with(&lines, "Search index")].clone()
    };
    assert!(row(&a).contains("you said \"delete the old rows, x\" · sends in"));
    let lines = lines_of(&a, 80, 24);
    let at = row_with(&lines, "Search index");
    // Too long for the row there: whole under it, and said once.
    assert!(lines[at].contains(" sends in "), "{}", lines[at]);
    assert!(lines[at].contains("s · u undo  "), "{}", lines[at]);
    assert!(lines[at].ends_with("  12m"), "{}", lines[at]);
    assert_eq!(lines[at + 1], "    you said   delete the old rows, x");
    ch(&mut a, 'u');
    assert_eq!(text_of(&a), "delete the old rows, x");
    later(&mut a, KeyCode::Enter);
    let sent = held_out(&mut a);
    let [Action::AssistantSay {
        id,
        session_id,
        text,
    }] = &sent[..]
    else {
        panic!("{sent:?}");
    };
    assert_eq!(
        (session_id.as_str(), text.as_str()),
        ("s-x", "delete the old rows, x")
    );
    // It did not get there: the words are back on the row, and go again from it.
    let why = "the machine is offline".to_owned();
    a.assistant_restore(*id, text.clone(), why, false, Instant::now());
    assert!(
        row(&a).contains("not sent: the machine is offline"),
        "{}",
        row(&a)
    );
    press(&mut a, KeyCode::Up);
    press(&mut a, KeyCode::Down);
    assert_eq!(text_of(&a), "delete the old rows, x");
    // Its session left the fleet meanwhile: still there.
    let mut a = on();
    say(&mut a, "skip the archive");
    let mut snap = a.snap.clone();
    snap.sessions.clear();
    a.set_snapshot(snap);
    assert!(row(&a).contains("no longer in the fleet"), "{}", row(&a));
    row_with(&lines_of(&a, 120, 40), "You say    skip the archive");
}

/// Three questions of `calm`, without the first.
fn calm_less(id: i64, name: &str) -> Value {
    let mut v = calm(id, name);
    v["brief"]["parts"].as_array_mut().unwrap().remove(0);
    v
}

/// The one answer that went, and it came back as `reason`.
fn sent_text(sent: &[Action]) -> String {
    let [Action::AssistantAnswer { text, .. }] = sent else {
        panic!("{sent:?}");
    };
    text.clone()
}

fn not_reached(a: &mut App, id: i64, text: &str) {
    let why = "can't reach the fleet server".to_owned();
    a.assistant_restore(id, text.to_owned(), why, false, Instant::now());
}

/// `text` typed a key at a time, as fast as fingers do.
fn type_fast(a: &mut App, text: &str, t: &mut Instant) -> Vec<Action> {
    let mut acts = Vec::new();
    for c in text.chars() {
        *t += Duration::from_millis(80);
        acts.push(a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), *t));
    }
    acts.retain(|a| *a != Action::None);
    acts
}

#[test]
fn words_whose_question_went_outlive_the_answer_that_is_sent() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    say(&mut a, "wait for the audit");
    later(&mut a, KeyCode::Enter);
    say(&mut a, "teal");
    reread(&mut a, vec![calm_less(1, "one"), ask(2, "two", "B?")]);
    assert!(a.assistant.writing(), "the second question is still asked");
    press(&mut a, KeyCode::Esc);
    row_with(&lines_of(&a, 120, 40), "Kept       wait for the audit");
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Enter);
    let text = sent_text(&held_out(&mut a));
    assert!(text.contains("teal") && !text.contains("audit"), "{text}");
    // Taken back or sent, they are still there.
    a.assistant_sent(1, Instant::now());
    let lines = lines_of(&a, 120, 40);
    row_with(&lines, "· 1 kept, not sent");
    press(&mut a, KeyCode::Up);
    row_with(&lines_of(&a, 120, 40), "wait for the audit");
    let said = a.assistant_unsent();
    assert!(said.iter().any(|l| l.contains("audit")), "{said:?}");
}

#[test]
fn kept_words_that_are_part_of_an_answer_stay() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    say(&mut a, "no");
    reread(&mut a, vec![calm_less(1, "one"), ask(2, "two", "B?")]);
    press(&mut a, KeyCode::Esc);
    say(&mut a, "not now");
    row_with(&lines_of(&a, 120, 40), "Kept       no");
    // Put in, they are there once.
    let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
    a.handle_key(y, Instant::now());
    assert!(text_of(&a).ends_with("not nowno"), "{}", text_of(&a));
    assert!(!screen(&a, 120, 40).contains("Kept"));
}

#[test]
fn enter_on_an_empty_line_closes_it_and_the_footer_says_so() {
    let mut a = paged(home(vec![two_things(1, "one"), ask(2, "two", "B?")]));
    say(&mut a, "after lunch");
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Char(' '));
    assert!(a.assistant.writing());
    assert!(
        footer(&a).starts_with("enter/esc stop writing"),
        "{}",
        footer(&a)
    );
    let t = Instant::now() + Duration::from_secs(5000);
    // Held down, it closes the line and no more.
    hold_key(&mut a, KeyCode::Enter, t, 90);
    assert!(!a.assistant.writing());
    assert!(held_out(&mut a).is_empty());
    assert_eq!(text_of(&a), "Merge #12: after lunch");
    let foot = a.assistant_footer(120);
    assert!(foot.starts_with("enter send without question 2"), "{foot}");
}

#[test]
fn all_of_a_long_answer_can_be_read_above_the_yn() {
    let mut a = paged(home(vec![ask(1, "one", "A?"), ask(2, "two", "B?")]));
    a.width = 80;
    a.page = 15;
    ch(&mut a, ' ');
    let text: String = (1..=24).map(|n| format!("line {n}.\n")).collect();
    a.paste(&text, Instant::now());
    later(&mut a, KeyCode::Enter);
    let text = sent_text(&held_out(&mut a));
    let why = "the session has moved on".to_owned();
    a.assistant_conflict(1, text, why, Instant::now());
    while a.assistant.card_id() != Some(1) {
        press(&mut a, KeyCode::Up);
    }
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.confirming());
    // From its first line, with how much is left, and the question in sight all along.
    let first = screen(&a, 80, 24);
    assert!(first.contains("line 1."), "{first}");
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..30 {
        let text = screen(&a, 80, 24);
        assert!(text.contains("y send · n cancel"), "{text}");
        seen.extend((1..=24).filter(|n| text.contains(&format!("line {n}."))));
        let end = text.contains("line 24.");
        assert_eq!(!end, text.contains(" more line"), "{text}");
        press(&mut a, KeyCode::Down);
    }
    assert_eq!(seen.len(), 24, "{seen:?}");
}

#[test]
fn tab_on_the_card_takes_the_answer_that_came_back() {
    for own in [false, true] {
        let mut a = paged(home(vec![taste(1, "one", "The red kettle")]));
        if own {
            say(&mut a, "The green one");
        } else {
            ch(&mut a, '2');
        }
        later(&mut a, KeyCode::Enter);
        if a.assistant.confirming() {
            ch(&mut a, 'y');
        }
        let text = sent_text(&held_out(&mut a));
        not_reached(&mut a, 1, &text);
        press(&mut a, KeyCode::Right);
        assert!(a.assistant.card_open());
        later(&mut a, KeyCode::Tab);
        assert_eq!(text_of(&a), text);
        later(&mut a, KeyCode::Enter);
        if a.assistant.confirming() {
            ch(&mut a, 'y');
        }
        assert_eq!(held_out(&mut a), [answer(1, &text)]);
    }
}

#[test]
fn typing_goes_on_when_its_question_goes() {
    let part = |label: &str, ask: &str| json!({"label": label, "ask": ask, "options": ["A", "B"]});
    let with = |parts: &[&Value]| {
        let mut v = calm(1, "one");
        v["brief"]["parts"] = json!(parts);
        vec![v, ask(2, "two", "B?")]
    };
    let (x, y, z) = (
        &part("X", "Which x?"),
        &part("Y", "Which y?"),
        &part("Z", "Which z?"),
    );
    for rest in ["d with red dots", "t", "x", "2", "/", " "] {
        let mut a = paged(home(with(&[x, y])));
        later(&mut a, KeyCode::Char('1'));
        say(&mut a, "bordere");
        reread(&mut a, with(&[x, z]));
        let mut t = Instant::now() + Duration::from_secs(9000);
        assert!(type_fast(&mut a, rest, &mut t).is_empty());
        assert!(a.assistant.writing());
        assert_eq!(a.assistant.card_id(), Some(1));
        assert_eq!(text_of(&a), "X: A.");
        let lines = lines_of(&a, 120, 40);
        let at = row_with(
            &lines,
            format!("You say    bordere{rest}").trim_end().trim_start(),
        );
        assert!(
            lines[at + 1].contains("that question is gone, not sent"),
            "{lines:#?}"
        );
        // `enter` sends nothing and leaves the words where they are.
        for _ in 0..2 {
            t += Duration::from_secs(2);
            key_at(&mut a, KeyCode::Enter, t);
        }
        assert!(a.assistant.writing());
        assert!(a.assistant_tick(t + Duration::from_secs(60)).is_empty());
        // Asked again, it is an answer again.
        reread(&mut a, with(&[z, y]));
        assert_eq!(text_of(&a), format!("Y: bordere{rest}").trim_end());
        assert!(a.assistant.writing());
    }
}

#[test]
fn an_answer_that_came_back_is_taken_up_at_the_questions_of_now() {
    let mut a = paged(home(vec![two_things(1, "one")]));
    say(&mut a, "after lunch");
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Enter);
    let text = sent_text(&held_out(&mut a));
    not_reached(&mut a, 1, &text);
    let mut v = two_things(1, "one");
    v["brief"]["parts"][0] = json!({"label": "Box", "ask": "Which box?", "options": ["A", "B"]});
    reread(&mut a, vec![v]);
    let mut t = Instant::now() + Duration::from_secs(9000);
    key_at(&mut a, KeyCode::Char(' '), t);
    assert!(type_fast(&mut a, "xy", &mut t).is_empty());
    assert_eq!(text_of(&a), "Lid colour: xy");
    row_with(&lines_of(&a, 120, 40), "Kept       after lunch");
}

#[test]
fn enter_on_a_decision_that_closed_leaves_the_line_open() {
    for v in [ask(1, "one", "A?"), two_things(1, "one")] {
        let mut a = paged(home(vec![v, ask(2, "two", "B?")]));
        say(&mut a, "after lunch");
        reread(&mut a, vec![ask(2, "two", "B?")]);
        later(&mut a, KeyCode::Enter);
        assert!(a.assistant.writing());
        type_text(&mut a, " and more");
        assert!(text_of(&a).ends_with("after lunch and more"));
        assert!(!footer(&a).contains("enter send"), "{}", footer(&a));
        assert!(held_out(&mut a).is_empty());
    }
}

#[test]
fn enter_waits_after_what_is_asked_changed() {
    // A tick that went, a question that came, and a stop of the session that is another one.
    let ticks = |a: &mut App| {
        for c in ['1', '1', '1'] {
            later(a, KeyCode::Char(c));
        }
    };
    let one = |a: &mut App| {
        ch(a, '2');
    };
    let mut other = calm(1, "one");
    other["brief"]["parts"][2]["options"] = json!(["No", "Yes", "Later"]);
    let mut moved = taste(1, "one", "The red kettle");
    moved["fingerprint"] = json!("another stop");
    type Case<'a> = (Value, &'a dyn Fn(&mut App), Value);
    let cases: [Case; 3] = [
        (calm(1, "one"), &ticks, other),
        (calm_less(1, "one"), &ticks, calm(1, "one")),
        (taste(1, "one", "The red kettle"), &one, moved),
    ];
    for (n, (was, give, now)) in cases.into_iter().enumerate() {
        let mut a = paged(home(vec![was, ask(2, "two", "B?")]));
        give(&mut a);
        // From before the change came: however long the screens take to draw, the Enter below
        // is within the wait that starts with it.
        let t = Instant::now();
        reread(&mut a, vec![now, ask(2, "two", "B?")]);
        let title = |a: &App| screen(a, 120, 40).contains("what it asks changed");
        assert!(title(&a), "{n}: {}", screen(&a, 120, 40));
        key_at(&mut a, KeyCode::Enter, t + Duration::from_millis(350));
        assert_eq!(a.assistant.card_id(), Some(1), "{n}");
        assert!(a.assistant_tick(t + Duration::from_secs(60)).is_empty());
        assert_eq!(footer(&a), "what it asks changed: look again");
        // Seen, it does what it says again.
        later(&mut a, KeyCode::Enter);
        assert!(!title(&a), "{n}");
        if a.assistant.confirming() {
            ch(&mut a, 'y');
        }
        let sent = held_out(&mut a);
        assert_eq!(
            sent.len(),
            usize::from(n == 2),
            "{n}: {}",
            screen(&a, 120, 40)
        );
    }
}

/// `enter` held down closes, holds or goes on once: it never does the next thing too.
#[test]
fn an_enter_that_did_something_waits() {
    let mut s = done_session("s-x", vec![], None);
    s.info.project = SHOP.into();
    s.info.state = crate::fleet::proto::SessionState::Working;
    s.info.status = Some(crate::fleet::proto::SessionStatus::Busy);
    let mut a = paged(open_app(vec![s], vec![ask(1, "one", "A?")], vec![]));
    for k in [KeyCode::Down, KeyCode::Right, KeyCode::Down] {
        press(&mut a, k);
    }
    say(&mut a, "use the short list");
    let t = Instant::now() + Duration::from_secs(5000);
    key_at(&mut a, KeyCode::Enter, t);
    key_at(&mut a, KeyCode::Enter, t + Duration::from_millis(300));
    assert_eq!(footer(&a), "held: press again");
    // The same after a note.
    let mut v = ready(1, "one", "Which region?", "West");
    v["kind"] = json!("would_reply");
    let mut a = paged(home(vec![v]));
    later(&mut a, KeyCode::Tab);
    ch(&mut a, 'w');
    let t = Instant::now() + Duration::from_secs(5000);
    let act = a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), t);
    assert!(matches!(act, Action::AssistantWrong { .. }));
    key_at(&mut a, KeyCode::Enter, t + Duration::from_millis(300));
    assert!(a.assistant_tick(t + Duration::from_secs(60)).is_empty());
}

#[test]
fn ctrl_c_clears_one_question_and_ctrl_y_brings_it_back() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    say(&mut a, "the green one");
    later(&mut a, KeyCode::Enter);
    say(&mut a, "a third");
    assert!(a.assistant_interrupt(Instant::now()));
    assert_eq!(text_of(&a), "Photo: the green one");
    ch(&mut a, ' ');
    let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
    a.handle_key(y, Instant::now());
    assert_eq!(text_of(&a), "Photo: the green one\nSize: a third");
    // With nothing at the marked question, the one before it; then there is nothing left.
    press(&mut a, KeyCode::Esc);
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant_interrupt(Instant::now()));
    assert_eq!(text_of(&a), "Photo: the green one");
    assert!(a.assistant_interrupt(Instant::now()));
    assert!(text_of(&a).is_empty());
    assert!(!a.assistant_interrupt(Instant::now()));
    // The only words there were come back too.
    ch(&mut a, ' ');
    a.handle_key(y, Instant::now());
    assert_eq!(text_of(&a), "Photo: the green one");
}

#[test]
fn an_answer_from_the_card_is_held_like_one_from_the_page() {
    let mut a = paged(home(vec![calm(1, "one"), calm(2, "two")]));
    press(&mut a, KeyCode::Right);
    for c in ['1', '1', '1'] {
        later(&mut a, KeyCode::Char(c));
    }
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.on_page());
    assert_eq!(a.assistant.card_id(), Some(2));
    assert!(screen(&a, 120, 40).contains("sends in"));
    ch(&mut a, 'u');
    assert!(held_out(&mut a).is_empty());
    assert_eq!(a.assistant.card_id(), Some(1));
    assert!(text_of(&a).starts_with("Photo: the red kettle."));
}

#[test]
fn a_question_back_has_one_name_and_goes_last() {
    let mut v = two_things(1, "one");
    v["brief"]["look_first"] = json!("the lid in PR #12");
    let prs = vec![open_pr(12, "open", 1, 0, 0)];
    let on = open_app(vec![done_session("s-one", prs, None)], vec![v], vec![]);
    let mut a = paged(on);
    later(&mut a, KeyCode::Tab);
    for w in [80, 120] {
        let foot = a.assistant_footer(w);
        assert!(foot.contains("backspace question 1"), "{foot}");
        assert!(!foot.contains("backspace back"), "{foot}");
        // It is at the answer already.
        assert!(!foot.contains("tab agree"), "{foot}");
    }
    assert!(!a.assistant_footer(60).contains("b PR"));
    assert!(a.assistant_footer(120).contains("b PR #12"));
}

#[test]
fn what_was_said_stays_in_its_column() {
    let long = "Which of the two kettles";
    let mut a = paged(home(vec![ask(1, "one", "A?"), ask(2, "two", long)]));
    let at = |a: &App| {
        let lines = lines_of(a, 120, 40);
        let line = &lines[row_with(&lines, "you said \"first\"")];
        line.find("you said")
    };
    say(&mut a, "first");
    later(&mut a, KeyCode::Enter);
    let was = at(&a);
    say(&mut a, "second");
    later(&mut a, KeyCode::Enter);
    assert_eq!(at(&a), was);
}

/// A question of another kind beside the words that are typed leaves both the keys and them be.
#[test]
fn a_note_is_still_there_when_its_item_goes() {
    let mut v = ready(1, "one", "Which region?", "West");
    v["kind"] = json!("would_reply");
    let mut a = paged(home(vec![v, ask(2, "two", "B?")]));
    ch(&mut a, 'w');
    type_text(&mut a, "wrong reg");
    reread(&mut a, vec![ask(2, "two", "B?")]);
    type_text(&mut a, "ion");
    row_with(&lines_of(&a, 120, 40), "Note       wrong region");
}

#[test]
fn y_sends_only_what_it_was_asked_about() {
    let on = || {
        let mut a = refused(two_things(1, "one"));
        later(&mut a, KeyCode::Enter);
        assert!(a.assistant.confirming());
        a
    };
    // Its session stopped anew: the question is called off.
    let mut a = on();
    let mut v = two_things(1, "one");
    v["fingerprint"] = json!("another stop");
    reread(&mut a, vec![v, ask(2, "two", "B?")]);
    assert!(!a.assistant.confirming());
    ch(&mut a, 'y');
    assert!(held_out(&mut a).is_empty());
    // It was answered elsewhere.
    let mut a = on();
    reread(&mut a, vec![ask(2, "two", "B?")]);
    ch(&mut a, 'y');
    assert!(held_out(&mut a).is_empty());
    // It did arrive, while it was asked whether to send it again.
    let mut a = on();
    a.assistant_settled(1, Some(true), Instant::now());
    ch(&mut a, 'y');
    assert!(held_out(&mut a).is_empty());
}

/// Words from before are no part of an answer that is out, and none hides it when it comes back.
#[test]
fn kept_words_never_stand_in_for_an_answer_that_came_back() {
    let one = || ask(1, "one", "Which kettle?");
    let mut a = paged(home(vec![one(), ask(2, "two", "B?")]));
    say(&mut a, "the green one");
    reread(&mut a, vec![calm(1, "one"), ask(2, "two", "B?")]);
    press(&mut a, KeyCode::Esc);
    say(&mut a, "the tall one");
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Enter);
    press(&mut a, KeyCode::Up);
    reread(&mut a, vec![one(), ask(2, "two", "B?")]);
    press(&mut a, KeyCode::Up);
    let text = sent_text(&held_out(&mut a));
    not_reached(&mut a, 1, &text);
    press(&mut a, KeyCode::Down);
    press(&mut a, KeyCode::Up);
    let shown = screen(&a, 120, 40);
    assert!(shown.contains("the tall one"), "{shown}");
    assert!(shown.contains("the green one"), "{shown}");
}

/// What the owner typed is theirs, also where it is an answer that is offered: nothing is said of it.
#[test]
fn an_offered_answer_typed_out_is_the_owners_own() {
    let mut one = ask(1, "one", "Merge #12?");
    one["suggested_answers"] = json!(["Yes, merge it", "No"]);
    let mut two = two_things(1, "one");
    two["brief"]["parts"].as_array_mut().unwrap().reverse();
    for (v, questions) in [(one, 1), (two, 2)] {
        let mut a = paged(home(vec![v, ask(2, "two", "B?")]));
        if questions == 2 {
            later(&mut a, KeyCode::Char('1'));
        }
        say(&mut a, "yes, merge it");
        assert_eq!(act_line(&a, 120, 40), "");
        later(&mut a, KeyCode::Enter);
        assert!(!screen(&a, 120, 40).contains("merges #12"));
        assert!(sent_text(&held_out(&mut a)).ends_with("yes, merge it"));
    }
}

#[test]
fn ctrl_y_where_nothing_is_asked_leaves_the_words() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    say(&mut a, "the green one");
    reread(&mut a, vec![calm_less(1, "one"), ask(2, "two", "B?")]);
    let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
    a.handle_key(y, Instant::now());
    type_text(&mut a, "!");
    row_with(&lines_of(&a, 120, 40), "You say    the green one!");
}

/// The row the cursor is on goes while the owner writes: every key is still text, where it was.
#[test]
fn a_session_that_leaves_the_fleet_takes_no_line_with_it() {
    let mut s = done_session("s-x", vec![], None);
    s.info.name = "Search index".into();
    s.info.project = SHOP.into();
    s.info.state = crate::fleet::proto::SessionState::Working;
    s.info.status = Some(crate::fleet::proto::SessionStatus::Busy);
    for key in ['/', ' '] {
        let mut a = paged(open_app(vec![s.clone()], vec![ask(1, "one", "A?")], vec![]));
        for k in [KeyCode::Down, KeyCode::Right, KeyCode::Down] {
            press(&mut a, k);
        }
        ch(&mut a, key);
        let mut snap = a.snap.clone();
        snap.sessions.clear();
        a.set_snapshot(snap);
        reread(&mut a, vec![ask(1, "one", "A?")]);
        assert!(a.assistant.writing(), "{key}");
        if key == ' ' {
            row_with(
                &lines_of(&a, 120, 40),
                "You say    to Search index, as typed",
            );
        }
        type_text(&mut a, "x 1 kettles");
        let text = screen(&a, 120, 40);
        assert!(text.contains("x 1 kettles"), "{key}: {text}");
        assert!(held_out(&mut a).is_empty());
    }
}

/// What was ticked when it could not be undone still says so, whatever the next look says.
#[test]
fn a_tick_still_says_what_it_does_after_the_next_look() {
    let mut was = calm_less(1, "one");
    was["brief"]["irreversible"] = json!(true);
    // The same questions, and one more that goes without an answer.
    for now in [calm_less(1, "one"), calm(1, "one")] {
        let mut a = paged(home(vec![was.clone(), ask(2, "two", "B?")]));
        later(&mut a, KeyCode::Char('1'));
        say(&mut a, "only on phones");
        press(&mut a, KeyCode::Esc);
        reread(&mut a, vec![now, ask(2, "two", "B?")]);
        if a.assistant.reply_text().lines().count() < 3 && act_line(&a, 120, 40).is_empty() {
            // On to the new question, which may go without an answer.
            later(&mut a, KeyCode::Enter);
        }
        let says = "this decision is marked \"can't be undone\"";
        assert_eq!(act_line(&a, 120, 40), says);
    }
}

#[test]
fn taking_a_decision_off_the_list_keeps_the_words_that_came_back() {
    let mut a = paged(home(vec![ask(1, "one", "A?")]));
    say(&mut a, "after lunch");
    later(&mut a, KeyCode::Enter);
    let text = sent_text(&held_out(&mut a));
    not_reached(&mut a, 1, &text);
    assert_eq!(
        later(&mut a, KeyCode::Char('x')),
        Action::AssistantDismiss(1)
    );
    let said = a.assistant_unsent();
    assert!(said.iter().any(|l| l.contains("after lunch")), "{said:?}");
}

#[test]
fn a_tick_whose_question_went_asks_no_more() {
    let mut a = paged(home(vec![two_things(1, "one"), ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Tab);
    say(&mut a, "teal");
    press(&mut a, KeyCode::Esc);
    let mut v = calm(1, "one");
    let lid = two_things(1, "one")["brief"]["parts"][1].clone();
    v["brief"]["parts"][1] = lid;
    reread(&mut a, vec![v, ask(2, "two", "B?")]);
    for _ in 0..2 {
        later(&mut a, KeyCode::Enter);
    }
    assert!(!a.assistant.confirming());
    assert_eq!(held_out(&mut a), [answer(1, "Lid colour: teal")]);
}

/// It did arrive after all: what the owner made of it since stays, and an open line stays open.
#[test]
fn a_late_word_that_it_arrived_takes_nothing_from_the_owner() {
    let on = || {
        let mut a = paged(home(vec![ask(1, "one", "A?"), ask(2, "two", "B?")]));
        say(&mut a, "after lunch");
        later(&mut a, KeyCode::Enter);
        let text = sent_text(&held_out(&mut a));
        a.assistant_restore(1, text, "no answer".into(), true, Instant::now());
        held_out(&mut a);
        press(&mut a, KeyCode::Up);
        assert_eq!(text_of(&a), "after lunch");
        a
    };
    // As it was sent: it is the session's now.
    let mut a = on();
    a.assistant_settled(1, Some(true), Instant::now());
    assert!(text_of(&a).is_empty());
    // Changed since, or being changed.
    let mut a = on();
    say(&mut a, " or at four");
    press(&mut a, KeyCode::Esc);
    a.assistant_settled(1, Some(true), Instant::now());
    assert_eq!(text_of(&a), "after lunch or at four");
    let mut a = on();
    ch(&mut a, ' ');
    let t = Instant::now() + Duration::from_secs(9000);
    a.assistant_settled(1, Some(true), t);
    assert!(a.assistant.writing());
    key_at(&mut a, KeyCode::Enter, t + Duration::from_millis(200));
    assert_eq!(footer(&a), "your answer did arrive: look again");
    type_text(&mut a, ", please");
    assert_eq!(text_of(&a), "after lunch, please");
    assert!(a.assistant_footer(120).starts_with("enter send to one"));
}

#[test]
fn no_number_changes_an_answer_once_all_have_one() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    for c in ['1', '1', '1'] {
        later(&mut a, KeyCode::Char(c));
    }
    let all = text_of(&a);
    later(&mut a, KeyCode::Char('2'));
    assert_eq!(text_of(&a), all);
    assert_eq!(footer(&a), "backspace changes an answer");
}

/// That its session moved on is why it came back: said once, and `enter` needs no second press.
#[test]
fn an_answer_sent_back_since_its_session_moved_on_waits_no_more() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    say(&mut a, "the green one");
    for _ in 0..2 {
        later(&mut a, KeyCode::Enter);
    }
    let text = sent_text(&held_out(&mut a));
    let mut v = calm(1, "one");
    v["fingerprint"] = json!("another stop");
    reread(&mut a, vec![v, ask(2, "two", "B?")]);
    a.assistant_conflict(1, text, "it moved on".into(), Instant::now());
    press(&mut a, KeyCode::Up);
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("not sent: it moved on") && !text.contains("what it asks changed"),
        "{text}"
    );
    // Changed since, that is what is said when the view closes.
    press(&mut a, KeyCode::Backspace);
    say(&mut a, ", or the red one");
    let said = a.assistant_unsent();
    assert!(
        said[0].contains("the green one, or the red one"),
        "{said:?}"
    );
    assert_eq!(said.len(), 1, "{said:?}");
}

#[test]
fn more_words_for_a_session_are_never_screened() {
    let mut one = ask(1, "one", "Merge #12?");
    one["suggested_answers"] = json!(["Yes, merge it", "No"]);
    let mut a = paged(home(vec![one, ask(2, "two", "B?")]));
    say(&mut a, "hold it");
    later(&mut a, KeyCode::Enter);
    held_out(&mut a);
    a.assistant_sent(1, Instant::now());
    press(&mut a, KeyCode::Up);
    say(&mut a, "Yes, merge it");
    later(&mut a, KeyCode::Enter);
    assert!(!a.assistant.confirming());
    let sent = held_out(&mut a);
    assert!(
        matches!(&sent[..], [Action::AssistantSay { text, .. }] if text == "Yes, merge it"),
        "{sent:?}"
    );
}

/// `enter` with nothing left goes to the next project, but not from a card, nor as the row it was
/// on goes.
#[test]
fn enter_leaves_the_page_only_when_it_says_so() {
    let mut other = ask(2, "two", "B?");
    other["project"] = json!("acme/till");
    let row = |id: i64| ready(id, "three", "Which region?", "West");
    let now_is = |a: &mut App, check: Vec<Value>| {
        load(a, overview(vec![other.clone()], check, vec![]), vec![]);
    };
    let mut a = paged(home(vec![ask(1, "one", "A?"), other.clone()]));
    let on = |a: &App| screen(a, 120, 40).contains(" acme/shop-app · ");
    now_is(&mut a, vec![row(3), row(4)]);
    for k in [KeyCode::Down, KeyCode::Right, KeyCode::Down] {
        press(&mut a, k);
    }
    assert_eq!(a.assistant.card_id(), Some(3), "{}", screen(&a, 120, 40));
    // Its card is open.
    press(&mut a, KeyCode::Right);
    assert!(a.assistant.card_open());
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.card_open());
    press(&mut a, KeyCode::Left);
    let t = Instant::now();
    now_is(&mut a, vec![row(4)]);
    key_at(&mut a, KeyCode::Enter, t + Duration::from_millis(1000));
    assert!(on(&a), "{}", footer(&a));
}

/// With nothing given there is nothing to look at again.
#[test]
fn a_change_where_nothing_is_given_says_nothing() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    ch(&mut a, ' ');
    press(&mut a, KeyCode::Esc);
    reread(&mut a, vec![calm_less(1, "one"), ask(2, "two", "B?")]);
    assert!(!screen(&a, 120, 40).contains("what it asks changed"));
}

/// Words kept here from a question that went, and an answer that came back and waits for `tab`.
fn kept_and_back() -> App {
    let mut a = paged(home(vec![calm(1, "one")]));
    say(&mut a, "wait for the audit");
    later(&mut a, KeyCode::Enter);
    say(&mut a, "teal and wide");
    reread(&mut a, vec![calm_less(1, "one")]);
    press(&mut a, KeyCode::Esc);
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Enter);
    let text = sent_text(&held_out(&mut a));
    not_reached(&mut a, 1, &text);
    assert!(text_of(&a).is_empty());
    row_with(&lines_of(&a, 120, 40), "tab your answers again");
    a
}

#[test]
fn ctrl_c_on_kept_words_leaves_the_answer_that_came_back() {
    let mut a = kept_and_back();
    assert!(a.assistant_interrupt(Instant::now()));
    assert!(!a.assistant.every_word().contains("audit"));
    row_with(&lines_of(&a, 120, 40), "tab your answers again");
    later(&mut a, KeyCode::Tab);
    assert!(text_of(&a).contains("teal and wide"), "{}", text_of(&a));
    // Taken up, it goes one question at a time, and then it is given up.
    for _ in 0..2 {
        assert!(a.assistant_interrupt(Instant::now()));
    }
    assert!(!a.assistant.every_word().contains("teal"));
    assert_eq!(a.assistant.returned_count(), 0);
}

/// The answer nobody confirmed did arrive after the owner ticked another: that one says what it
/// does too.
#[test]
fn a_tick_that_goes_as_further_words_says_what_it_does() {
    for card in [false, true] {
        let mut one = ask(1, "one", "Merge PR #12 now?");
        one["suggested_answers"] = json!(["Yes, merge it", "Not yet"]);
        let mut a = paged(home(vec![one, ask(2, "two", "B?")]));
        later(&mut a, KeyCode::Char('2'));
        later(&mut a, KeyCode::Enter);
        let text = sent_text(&held_out(&mut a));
        a.assistant_restore(1, text, "no answer".into(), true, Instant::now());
        held_out(&mut a);
        press(&mut a, KeyCode::Up);
        if card {
            press(&mut a, KeyCode::Right);
        }
        later(&mut a, KeyCode::Char('1'));
        assert_eq!(text_of(&a), "Yes, merge it");
        a.assistant_settled(1, Some(true), Instant::now());
        if !card {
            assert_eq!(act_line(&a, 120, 40), "merges #12");
        }
        later(&mut a, KeyCode::Enter);
        let at = format!("card {card}: {}", screen(&a, 120, 40));
        let sent = held_out(&mut a);
        assert!(
            matches!(&sent[..], [Action::AssistantSay { text, .. }] if text == "Yes, merge it"),
            "{at} {sent:?}"
        );
    }
}

/// A tick goes with its decision also where words are kept beside it: it can't go unasked.
#[test]
fn a_tick_beside_kept_words_goes_when_its_decision_closes() {
    let mut a = paged(home(vec![two_things(1, "one"), ask(2, "two", "B?")]));
    say(&mut a, "after lunch");
    let mut one = ask(1, "one", "Merge PR #12 now?");
    one["suggested_answers"] = json!(["Yes, merge it", "Not yet"]);
    reread(&mut a, vec![one, ask(2, "two", "B?")]);
    press(&mut a, KeyCode::Esc);
    later(&mut a, KeyCode::Char('2'));
    later(&mut a, KeyCode::Enter);
    if a.assistant.confirming() {
        ch(&mut a, 'y');
    }
    let text = sent_text(&held_out(&mut a));
    a.assistant_restore(1, text, "no answer".into(), true, Instant::now());
    held_out(&mut a);
    press(&mut a, KeyCode::Up);
    later(&mut a, KeyCode::Char('1'));
    assert_eq!(text_of(&a), "Yes, merge it");
    a.assistant_settled(1, Some(true), Instant::now());
    reread(&mut a, vec![ask(2, "two", "B?")]);
    for _ in 0..2 {
        later(&mut a, KeyCode::Enter);
    }
    assert!(held_out(&mut a).is_empty());
    row_with(&lines_of(&a, 120, 40), "after lunch");
}

/// The decision closes while its last question is written at, a tick before it: the line stays
/// open on the same words.
#[test]
fn typing_goes_on_when_its_decision_closes() {
    for last in [false, true] {
        let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
        later(&mut a, KeyCode::Char('1'));
        if last {
            later(&mut a, KeyCode::Char('1'));
        }
        say(&mut a, "teal");
        reread(&mut a, vec![ask(2, "two", "B?")]);
        type_text(&mut a, " and wide");
        assert!(a.assistant.writing());
        let words = a.assistant.every_word();
        assert!(words.contains("teal and wide"), "{last}: {words}");
        assert!(!text_of(&a).contains("red kettle"), "{}", text_of(&a));
        // Listed again, it is asked as before.
        press(&mut a, KeyCode::Esc);
        reread(&mut a, vec![calm(1, "one"), ask(2, "two", "B?")]);
        assert!(a.assistant.every_word().contains("teal and wide"));
    }
}

/// The answer the y/n was about is the session's now; words kept beside it must not make `y` send
/// an empty one.
#[test]
fn y_sends_nothing_once_the_answer_above_it_went() {
    let mut a = paged(home(vec![two_things(1, "one"), ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Tab);
    say(&mut a, "teal");
    let mut v = two_things(1, "one");
    v["brief"]["parts"][1] = json!({"label": "Box", "ask": "Which box?", "options": ["A", "B"]});
    reread(&mut a, vec![v, ask(2, "two", "B?")]);
    press(&mut a, KeyCode::Esc);
    later(&mut a, KeyCode::Char('1'));
    for _ in 0..2 {
        later(&mut a, KeyCode::Enter);
    }
    let text = sent_text(&held_out(&mut a));
    a.assistant_conflict(1, text, "the session has moved on".into(), Instant::now());
    press(&mut a, KeyCode::Up);
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.confirming());
    a.assistant_settled(1, Some(true), Instant::now());
    ch(&mut a, 'y');
    assert!(a.assistant.held_text().is_none());
    assert!(held_out(&mut a).is_empty());
    assert!(a.assistant.every_word().contains("teal"));
}

/// A number on an answer that came back lands at the questions of now.
#[test]
fn a_number_takes_up_what_came_back_at_the_questions_of_now() {
    let mut a = paged(home(vec![calm_less(1, "one")]));
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Char('1'));
    let was = text_of(&a);
    later(&mut a, KeyCode::Enter);
    let text = sent_text(&held_out(&mut a));
    assert_eq!(text, was);
    // One more is asked now, before the others.
    reread(&mut a, vec![calm(1, "one")]);
    not_reached(&mut a, 1, &text);
    later(&mut a, KeyCode::Char('2'));
    let now = text_of(&a);
    assert_eq!(now.lines().count(), 3, "{now}");
    for l in was.lines() {
        assert!(now.contains(l), "{now}");
    }
}

/// `n` lines of the owner's own.
fn long_text(n: usize) -> String {
    (1..=n).map(|n| format!("line {n}.\n")).collect()
}

/// A colour in `n` lines and a merge that is ticked, with what that does under them.
fn long_yn(n: usize) -> App {
    let mut v = two_things(2, "two");
    v["brief"]["parts"].as_array_mut().unwrap().reverse();
    let mut a = paged(home(vec![ask(1, "one", "A?"), v, ask(3, "three", "C?")]));
    a.width = 80;
    a.page = 15;
    while a.assistant.card_id() != Some(2) {
        press(&mut a, KeyCode::Down);
    }
    ch(&mut a, ' ');
    a.paste(&long_text(n), Instant::now());
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Tab);
    a
}

/// What goes out shows from its first line, with what it does under it.
#[test]
fn a_long_answer_shows_from_its_first_line_with_what_it_does() {
    let mut a = long_yn(24);
    a.page = 7;
    assert_eq!(act_line(&a, 80, 16), "merges #12");
    let text = screen(&a, 80, 16);
    let first = text.contains("✓ 1 of 2   Lid colour: line 1.");
    assert!(first, "{text}");
}

#[test]
fn at_a_long_answer_the_title_stays_and_the_rows_say_how_much_is_cut() {
    for anyway in [false, true] {
        let mut a = long_yn(24);
        let below = if anyway {
            let text = text_of(&a);
            later(&mut a, KeyCode::Enter);
            held_out(&mut a);
            a.assistant_conflict(2, text, "the session has moved on".into(), Instant::now());
            while a.assistant.card_id() != Some(2) {
                press(&mut a, KeyCode::Up);
            }
            later(&mut a, KeyCode::Enter);
            assert!(a.assistant.confirming());
            "y send · n cancel"
        } else {
            "    enter      merges #12"
        };
        let lines = lines_of(&a, 80, 24);
        let title = row_with(&lines, "❯ Merge and lid");
        assert!(lines[title + 1].contains("✓ 1 of 2"), "{lines:#?}");
        // The arrows are for the next decision, but where only y or n does anything.
        for _ in 0..2 {
            press(
                &mut a,
                if anyway {
                    KeyCode::Down
                } else {
                    KeyCode::PageDown
                },
            );
            let lines = lines_of(&a, 80, 24);
            let title = row_with(&lines, "❯ Merge and lid");
            assert!(lines[title + 1].contains("↑ "), "{lines:#?}");
            assert!(lines[title + 1].contains(" line"), "{lines:#?}");
            assert!(!lines.iter().any(|l| l.contains(" above")), "{lines:#?}");
            row_with(&lines, below);
        }
    }
}

/// Only typed lines are ever below the fold: what is ticked at a later question, and what sending
/// does, stay in sight.
#[test]
fn a_long_answer_never_hides_what_is_ticked_further_on() {
    let mut v = two_things(1, "one");
    v["brief"]["parts"].as_array_mut().unwrap().reverse();
    add_box(&mut v);
    let mut a = paged(home(vec![v, ask(2, "two", "B?")]));
    a.width = 80;
    a.page = 15;
    ch(&mut a, ' ');
    a.paste(&long_text(24), Instant::now());
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Char('2'));
    let mut seen = std::collections::BTreeSet::new();
    for n in 0..20 {
        let text = screen(&a, 80, 24);
        for t in [
            "✓ 2 of 3   Merge #12",
            "✓ 3 of 3   Box: B.",
            "    enter      merges #12",
        ] {
            assert!(text.contains(t), "{n} {t} {text}");
        }
        seen.extend((1..=24).filter(|n| text.contains(&format!("line {n}."))));
        if !text.contains(" more line") {
            break;
        }
        press(&mut a, KeyCode::PageDown);
    }
    assert_eq!(a.assistant.card_id(), Some(1));
    assert_eq!(seen.len(), 24, "{seen:?}");
    // Too small for all of them, what it does stays.
    for h in 13..24 {
        assert_eq!(act_line(&a, 80, h), "merges #12", "{h}");
    }
}

#[test]
fn kept_words_say_the_keys_that_put_them_in() {
    let mut a = paged(home(vec![calm(1, "one"), ask(2, "two", "B?")]));
    say(&mut a, "no");
    reread(&mut a, vec![calm_less(1, "one"), ask(2, "two", "B?")]);
    press(&mut a, KeyCode::Esc);
    row_with(
        &lines_of(&a, 120, 40),
        "for \"Photo\", no longer asked · space then ctrl+y puts it in",
    );
    // `space` is text there.
    say(&mut a, "x");
    row_with(
        &lines_of(&a, 120, 40),
        "for \"Photo\", no longer asked · ctrl+y puts it in",
    );
}
