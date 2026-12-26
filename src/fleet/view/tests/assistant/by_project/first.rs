//! Asking the session first: the ask is ticked, held, taken back and sent as an answer is, goes at
//! most once, and never once its question changed or has an answer.

use super::*;
use crate::fleet::ask::Refusal;
use crate::fleet::view::assistant::{ask_failed, AskEnd};
use crate::fleet::view::ui::{AMBER, GREY};

const ASK: &str = "Ask the session for a picture first";

/// `v` with an ask for a picture in `state`, made three minutes ago where it was made.
fn owing(mut v: Value, state: &str) -> Value {
    v["ask"] = json!({"missing": ["picture"], "state": state});
    if ["waiting", "answered", "unanswered"].contains(&state) {
        v["ask"]["at"] = json!(NOW - 3 * 60_000);
    }
    v
}

fn header(state: &str) -> Value {
    let mut v = taste(1, "header", "Blue");
    v["question"] = json!("Should the header be blue or green?");
    v["suggested_answers"] = json!(["Blue", "Green"]);
    v["brief"]["needs"] = json!("Pick blue or green for the header");
    v["brief"]["topic"] = json!("Header colour");
    v["brief"]["recommend_why"] = json!("Blue has the higher contrast.");
    owing(v, state)
}

fn second() -> Value {
    ask(2, "stock-import", "Shall I start on the export next?")
}

/// The first screen on a server that can ask.
fn able(needs: Vec<Value>) -> App {
    let mut a = home(needs);
    let mut snap = a.snap.clone();
    snap.server_capabilities.push("assistant_ask".into());
    a.set_snapshot(snap);
    a
}

/// The page with the header's decision open and another under it.
fn offered() -> App {
    let a = paged(able(vec![header("offered"), second()]));
    assert_eq!(a.assistant.card_id(), Some(1));
    a
}

fn fetch(a: &mut App, needs: Vec<Value>) {
    load(a, overview(needs, vec![], vec![]), vec![]);
}

/// A fetch that was asked for before anything was sent.
fn stale(a: &mut App, needs: Vec<Value>) {
    let version = a.snap.assistant.as_ref().unwrap().version;
    a.assistant_loaded(Fetched {
        version,
        seq: 0,
        profile: None,
        overview: overview(needs, vec![], vec![]),
        projects: None,
    });
}

fn ticked(a: &App) -> bool {
    screen(a, 120, 40).contains(&format!("I'd do     ✓  {ASK}"))
}

/// Tick the ask and give it: held.
fn give_ask(a: &mut App) {
    later(a, KeyCode::Tab);
    assert!(ticked(a), "{}", screen(a, 120, 40));
    assert_eq!(later(a, KeyCode::Enter), Action::None);
    assert!(screen(a, 120, 40).contains("asking for a picture · sends in"));
}

fn line(a: &App, text: &str) -> String {
    let lines = lines_of(a, 120, 40);
    lines[row_with(&lines, text)].clone()
}

fn status(a: &App) -> String {
    a.status
        .as_ref()
        .map(|s| s.text.clone())
        .unwrap_or_default()
}

#[test]
fn tab_ticks_the_ask_and_enter_holds_it_for_five_seconds() {
    let mut a = offered();
    assert!(line(&a, ASK).ends_with("tab agree"));
    assert_eq!(later(&mut a, KeyCode::Tab), Action::None);
    assert!(held_out(&mut a).is_empty(), "a tick sends nothing");
    assert!(ticked(&a));
    assert!(footer(&a).starts_with("enter ask · 1-2 pick instead · space write · esc clear · "));
    // Again: nothing.
    later(&mut a, KeyCode::Tab);
    assert!(ticked(&a) && status(&a).is_empty(), "{}", status(&a));
    let t = Instant::now() + Duration::from_secs(100);
    let mut a = offered();
    key_at(&mut a, KeyCode::Tab, t);
    // One Enter, no y/n; the second of a double press does nothing.
    for ms in [0, 80, 300] {
        key_at(&mut a, KeyCode::Enter, t + Duration::from_millis(ms));
    }
    assert!(!a.assistant.confirming());
    assert_eq!(a.assistant.card_id(), Some(2), "on to the next");
    let lines = lines_of(&a, 120, 40);
    row_with(&lines, "Header colour    ");
    row_with(&lines, "asking for a picture · sends in");
    row_with(&lines, " · u take it back");
    row_with(&lines, " · 1 decision left · 1 asked");
    assert!(!lines.join("\n").contains("answered"), "{lines:#?}");
    assert!(a.assistant_tick(t + Duration::from_millis(4900)).is_empty());
    let due = t + Duration::from_secs(5);
    assert_eq!(a.assistant_tick(due), [Action::AssistantAsk(1)]);
    assert!(held_out(&mut a).is_empty(), "once");
    row_with(&lines_of(&a, 120, 40), "asking for a picture · sending…");
}

#[test]
fn u_takes_a_held_ask_back_as_a_tick() {
    let mut a = offered();
    give_ask(&mut a);
    assert_eq!(ch(&mut a, 'u'), Action::None);
    assert_eq!(a.assistant.card_id(), Some(1));
    assert!(ticked(&a));
    assert!(held_out(&mut a).is_empty());
    // And it can be given again.
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a), [Action::AssistantAsk(1)]);
}

#[test]
fn an_answer_takes_the_asks_place_and_esc_and_ctrl_c_untick_it() {
    let mut a = offered();
    later(&mut a, KeyCode::Tab);
    ch(&mut a, '2');
    assert!(!ticked(&a));
    assert_eq!(a.assistant.reply_text(), "Green");
    row_with(&lines_of(&a, 120, 40), "               ✓  Green");
    for clear in [
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        let mut a = offered();
        later(&mut a, KeyCode::Tab);
        a.handle_key(clear, Instant::now());
        assert!(a.assistant.on_page() && !ticked(&a));
        assert!(line(&a, ASK).ends_with("tab agree"));
        later(&mut a, KeyCode::Enter);
        assert!(held_out(&mut a).is_empty());
    }
}

#[test]
fn tab_never_changes_an_answer_and_says_how_to_ask_after_all() {
    let ctrl_c = |a: &mut App| {
        let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        a.handle_key(key, Instant::now());
    };
    // A tick.
    let mut a = offered();
    ch(&mut a, '2');
    later(&mut a, KeyCode::Tab);
    assert_eq!(
        status(&a),
        "you have an answer here: esc clears it, then tab agrees"
    );
    assert_eq!(a.assistant.reply_text(), "Green");
    let row = line(&a, ASK);
    assert!(!row.contains("tab") && !row.contains('✓'), "{row}");
    press(&mut a, KeyCode::Esc);
    later(&mut a, KeyCode::Tab);
    assert!(ticked(&a), "as it said");
    // Words, which `esc` never clears.
    let mut a = offered();
    ch(&mut a, ' ');
    type_text(&mut a, "teal");
    later(&mut a, KeyCode::Tab);
    assert_eq!(
        a.assistant.reply_text(),
        "teal",
        "text's own key while writing"
    );
    press(&mut a, KeyCode::Esc);
    later(&mut a, KeyCode::Tab);
    assert_eq!(
        status(&a),
        "you have your own words here: ctrl+c clears them, then tab agrees"
    );
    assert_eq!(a.assistant.reply_text(), "teal");
    ctrl_c(&mut a);
    later(&mut a, KeyCode::Tab);
    assert!(ticked(&a), "as it said");
}

#[test]
fn words_go_before_a_ticked_ask_and_it_is_back_when_they_are_cleared() {
    let mut a = offered();
    later(&mut a, KeyCode::Tab);
    ch(&mut a, ' ');
    assert!(a.assistant.writing());
    assert!(!ticked(&a));
    // Nothing written: enter only closes the line.
    later(&mut a, KeyCode::Enter);
    assert!(!a.assistant.writing() && ticked(&a));
    assert!(held_out(&mut a).is_empty());
    ch(&mut a, ' ');
    type_text(&mut a, "teal");
    assert!(footer(&a).starts_with("enter send · "));
    let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    a.handle_key(key, Instant::now());
    assert!(ticked(&a));
    ch(&mut a, ' ');
    type_text(&mut a, "teal");
    assert_eq!(
        send_held(&mut a),
        answer(1, "teal"),
        "the words, not the ask"
    );
}

#[test]
fn a_tick_left_halfway_is_there_on_coming_back() {
    let mut a = offered();
    later(&mut a, KeyCode::Tab);
    press(&mut a, KeyCode::Down);
    let row = line(&a, "ask for a picture: enter not pressed yet");
    assert!(
        fg_at(&rendered(&a, 120, 40), "ask for a picture: enter").0 == AMBER,
        "{row}"
    );
    row_with(&lines_of(&a, 80, 24), "ask for a picture: no enter yet · ");
    press(&mut a, KeyCode::Up);
    assert!(ticked(&a));
    // Off the page and back too.
    press(&mut a, KeyCode::Left);
    assert!(held_out(&mut a).is_empty());
    press(&mut a, KeyCode::Enter);
    // The page came to it by itself: it waits for a key of the owner's.
    assert!(!ticked(&a), "{}", screen(&a, 120, 40));
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.held_text().is_none());
    later(&mut a, KeyCode::Tab);
    assert!(ticked(&a), "{}", screen(&a, 120, 40));
    // Not given: quitting sends nothing, and has nothing of the owner's to tell of.
    assert!(a.assistant_flush(Instant::now()).is_empty());
    assert!(a.assistant_unsent().is_empty());
}

#[test]
fn leaving_or_quitting_sends_a_held_ask_and_what_became_of_it_is_told() {
    let mut a = offered();
    give_ask(&mut a);
    press(&mut a, KeyCode::Left);
    assert_eq!(a.assistant_tick(Instant::now()), [Action::AssistantAsk(1)]);
    let said = |end: Option<AskEnd>| {
        let mut a = offered();
        give_ask(&mut a);
        let now = Instant::now();
        assert_eq!(a.assistant_flush(now), [Action::AssistantAsk(1)]);
        if let Some(end) = end {
            a.assistant_asked(1, end, now);
        }
        a.assistant_unsent().join("\n")
    };
    let unsure = "pooltime: not confirmed: asking header for a picture (no answer from the \
                  fleet server). It may have arrived.";
    assert_eq!(said(None), unsure);
    assert_eq!(said(Some(AskEnd::Unsure)), unsure);
    assert_eq!(said(Some(AskEnd::Asked)), "");
    assert_eq!(
        said(Some(AskEnd::Refused(Refusal::Dialog))),
        "pooltime: header was not asked for a picture (header has a dialog open). \
         It is still in Needs you."
    );
}

#[test]
fn once_asked_the_row_is_grey_in_its_place_and_counted_apart() {
    let mut a = paged(able(vec![header("offered"), second(), {
        ready(3, "copy", "Which line?", "The short one")
    }]));
    press(&mut a, KeyCode::Down);
    let before: Vec<usize> = ["Header colour", "export next"]
        .map(|t| row_with(&lines_of(&a, 120, 40), t))
        .into();
    assert!(before[0] < before[1]);
    press(&mut a, KeyCode::Up);
    while a.assistant.card_id() != Some(1) {
        press(&mut a, KeyCode::Down);
    }
    give_ask(&mut a);
    held_out(&mut a);
    a.assistant_asked(1, AskEnd::Asked, Instant::now());
    let check = |a: &App| {
        for (w, count) in [
            (120, " · 2 decisions · 1 answer ready · 1 asked"),
            (80, " · 2 decisions · 1 ready · 1 asked"),
        ] {
            let lines = lines_of(a, w, 40);
            row_with(&lines, count);
            let row = row_with(&lines, "asked for a picture");
            assert!(row < row_with(&lines, "export next"));
            let buf = rendered(a, w, 40);
            assert_eq!(fg_at(&buf, "Header colour"), (GREY, false));
        }
    };
    check(&a);
    // A fetch that was on its way knows nothing of it.
    stale(
        &mut a,
        vec![
            header("offered"),
            second(),
            ready(3, "copy", "Which line?", "The short one"),
        ],
    );
    check(&a);
    // The first screen has the same count.
    press(&mut a, KeyCode::Left);
    row_with(
        &lines_of(&a, 120, 40),
        "2 decisions · 1 answer ready · 1 asked",
    );
    row_with(&lines_of(&a, 80, 24), "2 decisions · 1 ready · 1 asked");
}

#[test]
fn no_answer_is_marked_while_asking_is_the_suggestion() {
    let marks = ["My guess", "I'd say", "← my guess", "Why  ", "1 guess"];
    for (state, text, guess) in [
        ("offered", ASK, false),
        ("waiting", "Asked      for a picture, 3m ago", false),
        (
            "answered",
            "Asked      for a picture: the session answered, look first",
            true,
        ),
        (
            "unanswered",
            "Asked      for a picture 3m ago: no answer",
            true,
        ),
        ("barred", "Missing    a picture", true),
        ("a later one", "Missing    a picture", true),
    ] {
        for (w, h) in [(120, 40), (80, 24)] {
            let a = paged(able(vec![header(state)]));
            let lines = lines_of(&a, w, h);
            let all = lines.join("\n");
            let at = row_with(&lines, text);
            // First of the answers, which are all there.
            assert!(at < row_with(&lines, "1  Blue"), "{all}");
            row_with(&lines, "2  Green");
            for m in marks
                .iter()
                .filter(|m| **m != "I'd say" && **m != "← my guess")
            {
                assert_eq!(all.contains(m), guess, "{state} {w}: {m}\n{all}");
            }
        }
        // Several questions in one decision.
        let mut v = several(1, "kettles");
        v = owing(v, state);
        let a = paged(able(vec![v]));
        let lines = lines_of(&a, 120, 40);
        let all = lines.join("\n");
        assert!(row_with(&lines, text) < row_with(&lines, "1 of 3"));
        assert_eq!(all.matches(text).count(), 1);
        assert_eq!(all.contains("← my guess"), guess, "{state}\n{all}");
        assert_eq!(
            all.matches("tab agree").count(),
            usize::from(state != "waiting")
        );
    }
}

#[test]
fn the_ask_line_never_gives_way() {
    for state in ["offered", "waiting", "answered", "unanswered", "barred"] {
        let mut a = paged(able(vec![header(state), second()]));
        ch(&mut a, '?');
        let lines = lines_of(&a, 80, 24);
        let text = lines.join("\n");
        assert!(
            text.contains("for a picture") || text.contains("Missing    a picture"),
            "{text}"
        );
    }
}

#[test]
fn each_state_has_its_words_on_a_closed_row_and_on_the_first_screen() {
    for (state, words, colour) in [
        ("offered", "I'd ask for a picture", GREY),
        ("waiting", "asked for a picture", GREY),
        ("answered", "the session answered", AMBER),
        ("unanswered", "asked, no answer", GREY),
        ("barred", "missing a picture", GREY),
    ] {
        let mut a = able(vec![header(state), second()]);
        row_with(&lines_of(&a, 120, 40), words);
        press(&mut a, KeyCode::Enter);
        while a.assistant.card_id() != Some(2) {
            press(&mut a, KeyCode::Down);
        }
        for w in [120, 80] {
            assert_eq!(fg_at(&rendered(&a, w, 40), words).0, colour, "{state} {w}");
        }
    }
    // One is named, more are counted; opened, all are.
    let mut v = header("offered");
    v["ask"]["missing"] = json!(["picture", "why", "tested"]);
    let mut a = able(vec![v, second()]);
    row_with(&lines_of(&a, 120, 40), "I'd ask for 3 things");
    press(&mut a, KeyCode::Enter);
    let all = "Ask the session for a picture, the reason and proof of testing first";
    row_with(&lines_of(&a, 120, 40), all);
}

#[test]
fn several_questions_are_asked_about_once_or_answered_one_by_one() {
    let kettles = || owing(several(1, "kettles"), "offered");
    let mut a = paged(able(vec![kettles(), second()]));
    later(&mut a, KeyCode::Tab);
    assert!(ticked(&a));
    assert!(
        footer(&a).starts_with("enter ask · 1-2 answer question 1 · "),
        "{}",
        footer(&a)
    );
    let narrow = a.assistant_footer(80);
    assert!(
        narrow.starts_with("enter ask · 1-2 pick instead · "),
        "{narrow}"
    );
    // It stands for all of them: the options of each go grey, as after any tick.
    let buf = rendered(&a, 120, 40);
    for option in ["The red kettle", "Half the width", "Only on phones"] {
        let lines = lines_of(&a, 120, 40);
        let (y, at) = lines
            .iter()
            .enumerate()
            .find_map(|(y, l)| Some((y, l.find(option)?)))
            .unwrap_or_else(|| panic!("no {option}"));
        let x = lines[y][..at].chars().count();
        let fg = buf[(x as u16, y as u16)].fg;
        assert_eq!(fg, crate::fleet::view::ui::GREY, "{option}");
    }
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a), [Action::AssistantAsk(1)]);
    // A number answers the marked question in its place, and then `tab` asks nothing.
    let mut a = paged(able(vec![kettles(), second()]));
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Char('2'));
    assert!(!ticked(&a));
    row_with(&lines_of(&a, 120, 40), "✓ 1 of 3   Photo: the blue kettle.");
    later(&mut a, KeyCode::Tab);
    assert!(status(&a).starts_with("you have an answer here: esc clears it"));
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Char('1'));
    // None of them was a guess of the assistant's that the owner could see.
    assert!(
        !screen(&a, 120, 40).contains("guess"),
        "{}",
        screen(&a, 120, 40)
    );
}

#[test]
fn a_waiting_decision_can_be_answered_and_comes_back_with_todays_words() {
    let mut a = paged(able(vec![second(), header("waiting")]));
    press(&mut a, KeyCode::Down);
    row_with(&lines_of(&a, 120, 40), "Asked      for a picture, 3m ago");
    later(&mut a, KeyCode::Char('2'));
    later(&mut a, KeyCode::Enter);
    ch(&mut a, 'y');
    assert_eq!(held_out(&mut a), [answer(1, "Green")]);
    let why = "the session has moved on".to_owned();
    a.assistant_conflict(1, "Green".into(), why, Instant::now());
    let text = screen(&a, 120, 40);
    assert!(text.contains("not sent: header has moved on"), "{text}");
    assert!(text.contains("1 asked · 1 not sent"), "{text}");
}

#[test]
fn with_only_waiting_decisions_enter_offers_the_next_project() {
    let mut other = second();
    other["project"] = json!("acme/trip-planner");
    let mut a = able(vec![header("offered"), other]);
    while !line(&a, SHOP).contains('❯') {
        press(&mut a, KeyCode::Down);
    }
    let mut a = paged(a);
    give_ask(&mut a);
    held_out(&mut a);
    a.assistant_asked(1, AskEnd::Asked, Instant::now());
    let text = screen(&a, 120, 40);
    assert!(text.contains("nothing needs you · 1 asked"), "{text}");
    assert!(footer(&a).starts_with("enter next project: acme/trip-planner"));
    later(&mut a, KeyCode::Enter);
    row_with(&lines_of(&a, 120, 40), " acme/trip-planner · 1 decision");
    press(&mut a, KeyCode::Left);
    assert!(line(&a, SHOP).contains("1 asked"));
    // Opened again the cursor is on it, and it can still be answered.
    let a = paged(able(vec![header("waiting")]));
    assert_eq!(a.assistant.card_id(), Some(1));
}

#[test]
fn each_refusal_names_the_session_and_only_some_leave_it_offered() {
    for (why, said, lasts) in [
        (Refusal::Dialog, "header has a dialog open", true),
        (Refusal::Asked, "header was asked once already", true),
        (Refusal::MovedOn, "header has moved on", false),
        (Refusal::Off, "the assistant is off for header", false),
        (Refusal::Working, "header is working again", false),
        (Refusal::Other, "header can't be asked now", false),
        (Refusal::Attached, "you have header open", false),
        (Refusal::Driving, "you have header open", false),
        (Refusal::Unreachable, "can't reach header", false),
        (
            Refusal::Busy,
            "something else is on its way to header",
            false,
        ),
    ] {
        let mut a = offered();
        give_ask(&mut a);
        held_out(&mut a);
        // Of what lasts, a server without codes goes on offering it.
        let end = if lasts {
            AskEnd::Untold(why)
        } else {
            AskEnd::Refused(why)
        };
        a.assistant_asked(1, end, Instant::now());
        let said = format!("not asked: {said}");
        for round in 0..2 {
            for (w, h) in [(120, 40), (80, 24)] {
                let lines = lines_of(&a, w, h);
                let row = &lines[row_with(&lines, "Header colour")];
                assert!(
                    row.contains(&said) || (w == 80 && row.contains("not asked: ")),
                    "{row}"
                );
                assert_eq!(fg_at(&rendered(&a, w, h), "not asked: ").0, AMBER);
            }
            let text = screen(&a, 120, 40);
            assert_eq!(text.contains("missing a picture"), lasts, "{text}");
            assert_eq!(text.contains("I'd ask for a picture"), !lasts, "{text}");
            // An older server still offers it.
            if round == 0 {
                fetch(&mut a, vec![header("offered"), second()]);
            }
        }
        press(&mut a, KeyCode::Up);
        let row = line(&a, "❯ Header colour");
        assert!(row.ends_with(&said), "no y/n beside it: {row}");
        // Not ticked any more. What lasts can't be asked again, the rest can.
        assert!(!ticked(&a));
        later(&mut a, KeyCode::Tab);
        assert_eq!(ticked(&a), !lasts);
        press(&mut a, KeyCode::Esc);
        // Said until the page is left; that it can't be asked stays.
        press(&mut a, KeyCode::Left);
        press(&mut a, KeyCode::Enter);
        let text = screen(&a, 120, 40);
        assert!(!text.contains("not asked"), "{text}");
        assert_eq!(text.contains("Missing    a picture"), lasts, "{text}");
        // Another question of the session is not barred by it.
        let mut new = header("offered");
        new["fingerprint"] = json!("g");
        fetch(&mut a, vec![new, second()]);
        assert!(!screen(&a, 120, 40).contains("Missing"));
    }
}

/// A server with codes knows what it refused: what it lists next is so.
#[test]
fn a_later_list_that_offers_it_again_is_believed() {
    for why in Refusal::ALL {
        let mut a = offered();
        give_ask(&mut a);
        held_out(&mut a);
        a.assistant_asked(1, AskEnd::Refused(why), Instant::now());
        // Asked for before the refusal: it knows less.
        stale(&mut a, vec![header("offered"), second()]);
        let text = screen(&a, 120, 40);
        assert_eq!(text.contains("missing a picture"), why.lasts(), "{text}");
        fetch(&mut a, vec![header("offered"), second()]);
        press(&mut a, KeyCode::Up);
        later(&mut a, KeyCode::Tab);
        assert!(ticked(&a), "{why:?}: {}", screen(&a, 120, 40));
        // And once the page was left, whichever came first.
        let mut a = offered();
        give_ask(&mut a);
        held_out(&mut a);
        a.assistant_asked(1, AskEnd::Refused(why), Instant::now());
        press(&mut a, KeyCode::Left);
        fetch(&mut a, vec![header("offered"), second()]);
        press(&mut a, KeyCode::Enter);
        let text = screen(&a, 120, 40);
        assert!(!text.contains("issing"), "{why:?}: {text}");
    }
}

/// An ask under words goes with them: it can't come back beside an answer that was refused, where
/// `enter` asks "Send anyway?".
#[test]
fn an_ask_never_meets_the_y_n_of_words_that_came_back() {
    for now in ["offered", "waiting"] {
        let mut a = offered();
        later(&mut a, KeyCode::Tab);
        ch(&mut a, ' ');
        type_text(&mut a, "teal");
        assert_eq!(send_held(&mut a), answer(1, "teal"));
        let why = "the session has moved on".to_owned();
        a.assistant_conflict(1, "teal".into(), why, Instant::now());
        fetch(&mut a, vec![header(now), second()]);
        while a.assistant.card_id() != Some(1) {
            press(&mut a, KeyCode::Up);
        }
        later(&mut a, KeyCode::Tab);
        assert_eq!(a.assistant.reply_text(), "teal");
        let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        a.handle_key(key, Instant::now());
        assert!(!ticked(&a), "{}", screen(&a, 120, 40));
        assert!(!footer(&a).contains("enter ask"), "{}", footer(&a));
        // Where it can be asked it is, with nothing of the refused answer left.
        later(&mut a, KeyCode::Tab);
        later(&mut a, KeyCode::Enter);
        assert!(!a.assistant.confirming());
        let want: &[Action] = match now {
            "offered" => &[Action::AssistantAsk(1)],
            _ => &[],
        };
        assert_eq!(held_out(&mut a), want, "{now}");
    }
}

#[test]
fn a_refused_ask_is_not_told_after_the_owner_answered() {
    let refused = || {
        let mut a = offered();
        give_ask(&mut a);
        held_out(&mut a);
        a.assistant_asked(1, AskEnd::Refused(Refusal::Driving), Instant::now());
        press(&mut a, KeyCode::Up);
        a
    };
    let told = |a: &App| a.assistant_unsent().join("\n");
    assert!(told(&refused()).contains("was not asked"));
    let mut a = refused();
    later(&mut a, KeyCode::Char('2'));
    later(&mut a, KeyCode::Enter);
    if a.assistant.confirming() {
        ch(&mut a, 'y');
    }
    assert_eq!(held_out(&mut a), [answer(1, "Green")]);
    a.assistant_sent(1, Instant::now());
    assert_eq!(told(&a), "");
    // From another view.
    let mut a = refused();
    let mut done = header("offered");
    done["resolution"] = json!("answered");
    fetch(&mut a, vec![done, second()]);
    assert_eq!(told(&a), "");
}

#[test]
fn a_guess_from_before_the_answer_says_so() {
    for (state, before) in [("answered", true), ("unanswered", false), ("barred", false)] {
        for v in [header(state), owing(several(1, "kettles"), state)] {
            let a = paged(able(vec![v]));
            let text = screen(&a, 120, 40);
            let n = text.matches("Before it answered: ").count();
            assert_eq!(n, usize::from(before), "{state}\n{text}");
        }
    }
}

#[test]
fn a_held_ask_never_goes_once_its_question_changed_or_has_an_answer() {
    let mut moved = header("offered");
    moved["fingerprint"] = json!("g");
    let mut more = header("offered");
    more["ask"]["missing"] = json!(["picture", "tested"]);
    let mut done = header("offered");
    done["resolution"] = json!("answered");
    let mut none = header("offered");
    none.as_object_mut().unwrap().remove("ask");
    for (what, now, said) in [
        (
            "another question",
            vec![moved],
            "not asked: header has moved on",
        ),
        ("lacks more", vec![more], "not asked: header has moved on"),
        (
            "answered elsewhere",
            vec![done],
            "not asked: header has moved on",
        ),
        ("gone", vec![], "not asked: header has moved on"),
        (
            "nothing missing",
            vec![none],
            "not asked: header has moved on",
        ),
        (
            "barred",
            vec![header("barred")],
            "not asked: header can't be asked now",
        ),
        (
            "asked elsewhere",
            vec![header("waiting")],
            "asked for a picture",
        ),
        (
            "asked and answered",
            vec![header("answered")],
            "the session answered",
        ),
    ] {
        let mut a = offered();
        give_ask(&mut a);
        let listed = now.into_iter().chain([second()]).collect();
        fetch(&mut a, listed);
        assert!(held_out(&mut a).is_empty(), "{what}");
        assert!(held_out(&mut a).is_empty(), "{what}: later neither");
        let text = format!("{}\n{}", screen(&a, 120, 40), status(&a));
        assert!(text.contains(said), "{what}: {text}");
        assert!(!text.contains("asking for"), "{what}: {text}");
    }
}

#[test]
fn a_ticked_ask_goes_with_what_it_was_for() {
    // Asked from another view, no longer possible, or for something else now.
    let mut more = header("offered");
    more["ask"]["missing"] = json!(["picture", "tested"]);
    for (now, changed) in [
        (header("waiting"), false),
        (header("barred"), false),
        (more, true),
    ] {
        let mut a = offered();
        later(&mut a, KeyCode::Tab);
        fetch(&mut a, vec![now, second()]);
        let text = screen(&a, 120, 40);
        assert!(!text.contains('✓'), "{text}");
        assert_eq!(text.contains("what it asks changed"), changed, "{text}");
        later(&mut a, KeyCode::Enter);
        assert!(held_out(&mut a).is_empty());
    }
    // A later stop that still lacks it: as for any tick, enter waits and the title says why.
    let mut a = offered();
    later(&mut a, KeyCode::Tab);
    let mut moved = header("offered");
    moved["fingerprint"] = json!("g");
    fetch(&mut a, vec![moved, second()]);
    assert!(ticked(&a));
    row_with(&lines_of(&a, 120, 40), "what it asks changed");
    press(&mut a, KeyCode::Enter);
    assert!(held_out(&mut a).is_empty());
}

#[test]
fn an_ask_nobody_confirmed_reads_as_asked_until_the_server_says() {
    let mut a = offered();
    give_ask(&mut a);
    held_out(&mut a);
    a.assistant_asked(1, AskEnd::Unsure, Instant::now());
    row_with(&lines_of(&a, 120, 40), "asked for a picture");
    stale(&mut a, vec![header("offered"), second()]);
    row_with(&lines_of(&a, 120, 40), "asked for a picture");
    // It did arrive.
    fetch(&mut a, vec![header("waiting"), second()]);
    row_with(&lines_of(&a, 120, 40), "asked for a picture");
    assert!(!screen(&a, 120, 40).contains("not confirmed"));
    // It did not, as far as the server knows: it can be asked again.
    let mut a = offered();
    give_ask(&mut a);
    held_out(&mut a);
    a.assistant_asked(1, AskEnd::Unsure, Instant::now());
    fetch(&mut a, vec![header("offered"), second()]);
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("not confirmed: no answer from the fleet server"),
        "{text}"
    );
    assert!(text.contains("I'd ask for a picture"), "{text}");
}

#[test]
fn the_servers_no_is_read_by_its_code_and_an_older_ones_by_its_words() {
    let coded = |status, message: &str, code: Option<&str>| {
        anyhow::Error::from(crate::fleet::retry::Refused {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            retry_after: None,
            message: message.into(),
            code: code.map(str::to_owned),
        })
    };
    for r in Refusal::ALL {
        // Whatever the words say.
        let e = coded(409, "you are driving that session", Some(r.as_str()));
        assert_eq!(ask_failed(&e), AskEnd::Refused(r));
    }
    for (status, message, want) in [
        (
            409,
            "a dialog or permission prompt is open there: a message would count as its answer",
            AskEnd::Untold(Refusal::Dialog),
        ),
        (
            409,
            "that session can't be asked: a dialog is open, or it was asked once already",
            AskEnd::Refused(Refusal::Other),
        ),
        (
            409,
            "that session was asked already",
            AskEnd::Untold(Refusal::Asked),
        ),
        (
            409,
            "the session has moved on",
            AskEnd::Refused(Refusal::MovedOn),
        ),
        (
            409,
            "that item is already resolved",
            AskEnd::Refused(Refusal::MovedOn),
        ),
        (
            409,
            "the assistant is off for that session",
            AskEnd::Refused(Refusal::Off),
        ),
        (
            409,
            "that session is open in a terminal: ask it there",
            AskEnd::Refused(Refusal::Attached),
        ),
        (
            409,
            "you are driving that session: ask it there",
            AskEnd::Refused(Refusal::Driving),
        ),
        (
            409,
            "couldn't check the session before asking it",
            AskEnd::Refused(Refusal::Unreachable),
        ),
        (
            404,
            "no online machine has that session",
            AskEnd::Refused(Refusal::Unreachable),
        ),
        (
            502,
            "the session did not take the reply",
            AskEnd::Refused(Refusal::Unreachable),
        ),
        // It may have arrived.
        (504, "the machine did not answer", AskEnd::Unsure),
        (502, "502 Bad Gateway", AskEnd::Unsure),
    ] {
        assert_eq!(ask_failed(&coded(status, message, None)), want, "{message}");
    }
    // A later server's code: nobody here knows what it means.
    assert_eq!(ask_failed(&coded(409, "x", Some("later"))), AskEnd::Unsure);
    assert_eq!(ask_failed(&anyhow::anyhow!("reset")), AskEnd::Unsure);
}

#[test]
fn an_older_server_and_look_first_show_nothing_to_ask() {
    // Without the capability it can't be asked.
    let mut a = paged(home(vec![header("offered")]));
    row_with(&lines_of(&a, 120, 40), "Missing    a picture");
    later(&mut a, KeyCode::Tab);
    assert_eq!(a.assistant.reply_text(), "Blue", "tab is the guess's");
    let mut look = header("offered");
    look["brief"]["look_first"] = json!("the preview");
    let mut empty = header("offered");
    empty["ask"]["missing"] = json!(["a later one"]);
    let mut none = header("offered");
    none.as_object_mut().unwrap().remove("ask");
    for v in [look, empty, none] {
        let text = screen(&paged(able(vec![v])), 120, 40);
        assert!(
            !text.contains("a picture") && !text.contains("Ask the"),
            "{text}"
        );
    }
    // The card says why it can't be, where the server does.
    for (why, note) in [
        (
            json!("dialog"),
            "A dialog is open there, and only you can answer it.",
        ),
        (json!("asked"), "It was asked once already."),
        (
            json!("later"),
            "It can't take a message now, or it was asked once already.",
        ),
        (
            json!(null),
            "It can't take a message now, or it was asked once already.",
        ),
    ] {
        let mut v = header("barred");
        v["ask"]["why"] = why;
        let mut a = able(vec![v]);
        to_card(&mut a);
        row_with(&lines_of(&a, 120, 60), &format!("Not asked   {note}"));
    }
}

#[test]
fn the_card_asks_too_and_has_the_ask_as_one_plain_row() {
    use crate::fleet::ask::{message, Missing};
    use crate::fleet::view::assistant::{Said, Who};
    let mut a = able(vec![header("offered"), second()]);
    to_card(&mut a);
    later(&mut a, KeyCode::Tab);
    row_with(&lines_of(&a, 120, 40), &format!("I'd do      ✓  {ASK}"));
    assert!(
        footer(&a).starts_with("enter ask · 1-2 pick instead · "),
        "{}",
        footer(&a)
    );
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.on_page(), "on to the next decision");
    assert_eq!(held_out(&mut a), [Action::AssistantAsk(1)]);

    let mut a = able(vec![header("answered")]);
    to_card(&mut a);
    let text = message(&[Missing::Picture]).unwrap();
    let said = |who, text: &str| Said {
        at: Some(NOW - 60_000),
        who,
        text: text.to_owned(),
    };
    let all = vec![
        said(Who::Assistant, &text),
        said(Who::Session, "Both are drawn."),
    ];
    a.assistant_card_transcript(1, Some(all));
    let page = screen(&a, 120, 60);
    assert!(page.contains("assistant  asked for a picture\n"), "{page}");
    assert!(!page.contains("[pooltime"), "{page}");
    assert!(!page.contains("o session"), "→ opens it here: {page}");
}

#[test]
fn the_footer_leaves_out_the_session_where_its_line_has_the_key() {
    let a = paged(able(vec![header("answered")]));
    assert!(line(&a, "the session answered").ends_with("o session"));
    assert!(!footer(&a).contains("o session"));
    for state in ["offered", "waiting", "unanswered", "barred"] {
        let a = paged(able(vec![header(state)]));
        assert!(footer(&a).contains("o session"), "{state}");
        assert!(
            footer(&a).starts_with("1-2 pick · space write · "),
            "{state}"
        );
    }
}

#[test]
fn a_new_question_takes_the_old_ones_place() {
    let mut again = header("offered");
    again["id"] = json!(9);
    again["fingerprint"] = json!("g");
    again["brief"]["topic"] = json!("Header colour again");
    let third = || ask(3, "third", "Which third?");
    let start = || {
        let mut a = paged(able(vec![second(), header("offered"), third()]));
        while a.assistant.card_id() != Some(1) {
            press(&mut a, KeyCode::Down);
        }
        give_ask(&mut a);
        held_out(&mut a);
        a.assistant_asked(1, AskEnd::Asked, Instant::now());
        a
    };
    // At once, or after a while in which the old one was gone.
    for between in [false, true] {
        let mut a = start();
        let on = a.assistant.card_id();
        let above = |a: &App| {
            let lines = lines_of(a, 120, 40);
            ["Shall I start", "Header colour", "Which third"].map(|t| row_with(&lines, t))
        };
        let was = above(&a);
        if between {
            fetch(&mut a, vec![second(), third()]);
        }
        fetch(&mut a, vec![second(), third(), again.clone()]);
        let is = above(&a);
        assert_eq!(is, was);
        assert_eq!(a.assistant.card_id(), on, "the cursor stays");
        let text = screen(&a, 120, 40);
        assert!(text.contains("Header colour again"), "{text}");
        assert!(!text.contains("1 new"), "{text}");
        assert!(!text.contains("resolved without you"), "{text}");
    }
    // The cursor on it follows, and a key meant for the old question does nothing.
    let mut a = start();
    while a.assistant.card_id() != Some(1) {
        press(&mut a, KeyCode::Up);
    }
    fetch(&mut a, vec![second(), third(), again.clone()]);
    assert_eq!(a.assistant.card_id(), Some(9));
    press(&mut a, KeyCode::Tab);
    assert!(!ticked(&a));
    // The owner's words to the old one keep their row.
    let mut a = start();
    while a.assistant.card_id() != Some(1) {
        press(&mut a, KeyCode::Up);
    }
    ch(&mut a, ' ');
    type_text(&mut a, "teal");
    fetch(&mut a, vec![second(), third(), again]);
    assert!(a.assistant.every_word().contains("teal"));
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("teal") && text.contains("Header colour again"),
        "{text}"
    );
}

#[test]
fn the_list_counts_no_decision_that_waits_for_its_session() {
    let mut a = able(vec![header("waiting"), second()]);
    ctrl_n(&mut a);
    row_with(&lines_of(&a, 120, 40), "1 needs you");
}

/// Keys, fetches, refusals and lost answers at random: an ask goes at most once for a question
/// unless the server said it did not arrive, only while the last fetch offers it, only after an
/// `enter` on its tick, and never beside an answer.
fn an_ask_goes_once_and_only_as_it_was_ticked(seeds: std::ops::RangeInclusive<u64>) {
    let next = |s: &mut u64| {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s as usize
    };
    let (mut went, mut said, mut asked_first) = (0, 0, 0);
    for seed in seeds {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut item = header("offered");
        let mut a = paged(able(vec![item.clone(), second()]));
        let mut t = Instant::now() + Duration::from_secs(1000);
        let mut stops = 0;
        let mut soon: Vec<KeyCode> = Vec::new();
        let (mut given, mut asked, mut log) = (false, false, Vec::new());
        for _ in 0..60 {
            t += Duration::from_millis([60, 400, 1200, 3000][next(&mut s) % 4]);
            // Now and then what an owner does in one go: words over a tick, and clearing those that
            // came back.
            let ctrl_c = KeyCode::Null;
            if soon.is_empty() && next(&mut s) % 12 == 0 {
                soon = match next(&mut s) % 2 {
                    0 => vec![
                        KeyCode::Tab,
                        KeyCode::Char(' '),
                        KeyCode::Char('y'),
                        KeyCode::Enter,
                    ],
                    _ => vec![KeyCode::Up, KeyCode::Tab, ctrl_c, KeyCode::Enter],
                };
                soon.reverse();
            }
            let picked = soon.pop();
            let roll = picked.map_or_else(|| next(&mut s) % 18, |_| 99);
            let key = match roll {
                0..=2 => KeyCode::Tab,
                3..=5 => KeyCode::Enter,
                6 => KeyCode::Char('u'),
                7 => KeyCode::Char('1'),
                8 => KeyCode::Up,
                9 => KeyCode::Down,
                10 => KeyCode::Esc,
                11 => KeyCode::Char('y'),
                12 => KeyCode::Char(' '),
                13 => ctrl_c,
                99 => picked.unwrap_or(ctrl_c),
                _ => {
                    if next(&mut s) % 4 == 0 {
                        stops += 1;
                        item = header("offered");
                        item["fingerprint"] = json!(format!("f{stops}"));
                        asked = false;
                    } else if next(&mut s) % 6 == 0 {
                        item = header("barred");
                        item["fingerprint"] = json!(format!("f{stops}"));
                    }
                    log.push(format!("fetch {}", item["ask"]["state"]));
                    fetch(&mut a, vec![item.clone(), second()]);
                    continue;
                }
            };
            let on = a.assistant_footer(120).starts_with("enter ask");
            if key == ctrl_c {
                let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
                a.handle_key(key, t);
            } else {
                key_at(&mut a, key, t);
            }
            if !a.assistant.on_page() {
                key_at(&mut a, KeyCode::Enter, t);
            }
            given |= key == KeyCode::Enter && on;
            log.push(format!("{key:?}"));
            if on {
                assert_eq!(item["ask"]["state"], "offered", "{seed}: {log:?}");
            }
            if on && key == KeyCode::Enter {
                // It asks, with no y/n; or it came too soon, and says so.
                assert!(!a.assistant.confirming(), "{seed}: {log:?}");
                let out = a.assistant.held_text().is_some_and(|(_, t)| t.is_empty());
                assert!(out || !status(&a).is_empty(), "{seed}: {log:?}");
            }
            asked_first += usize::from(a.assistant.confirming());
            for act in a.assistant_tick(t) {
                match act {
                    Action::AssistantAsk(id) => {
                        went += 1;
                        assert_eq!(id, 1, "{seed}: {log:?}");
                        assert!(given, "{seed}: not given: {log:?}");
                        assert!(!asked, "{seed}: twice: {log:?}");
                        assert_eq!(item["ask"]["state"], "offered", "{seed}: {log:?}");
                        given = false;
                        let end = match next(&mut s) % 4 {
                            0 => AskEnd::Refused(Refusal::Unreachable),
                            1 => AskEnd::NoServer,
                            n => {
                                asked = true;
                                item["ask"]["state"] = json!("waiting");
                                item["ask"]["at"] = json!(NOW);
                                [AskEnd::Asked, AskEnd::Unsure][n - 2].clone()
                            }
                        };
                        log.push(format!("asked {end:?}"));
                        a.assistant_asked(1, end, t);
                    }
                    Action::AssistantAnswer { id, text, .. } => {
                        said += 1;
                        assert!(!text.trim().is_empty(), "{seed}: {log:?}");
                        log.push(format!("said {id}"));
                        let why = "the session has moved on".to_owned();
                        match next(&mut s) % 2 {
                            0 => a.assistant_restore(id, text, "no server".into(), false, t),
                            _ => a.assistant_conflict(id, text, why, t),
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(
        went > 7 && said > 10 && asked_first > 10,
        "{went} {said} {asked_first}"
    );
}

in_parts!(an_ask_goes_once_and_only_as_it_was_ticked:
    from_1(1..=60), from_61(61..=119),
);
