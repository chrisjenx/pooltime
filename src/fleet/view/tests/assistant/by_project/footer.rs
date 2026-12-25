//! What the footer, the help and the short rows say: a notice only while it is true, the keys that
//! are needed at 80 columns, and `/` on the first screen.

use super::*;

use crate::fleet::view::app::Pointer;
use crate::fleet::view::assistant::Sel;
use crate::fleet::view::ui::AMBER;

/// Two questions with a suggestion for each, the first a merge.
fn merge_and_lid() -> Value {
    let mut v = ask(1, "one", "Merge #12, and which colour for the lid?");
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

fn foot(a: &App, w: u16) -> String {
    lines_of(a, w, 24).last().unwrap().trim().to_owned()
}

/// Both answered and refused by the server, and "Send anyway?" asked.
fn at_yn() -> App {
    let mut a = paged(home(vec![merge_and_lid(), ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Char('1'));
    let text = a.assistant.reply_text();
    later(&mut a, KeyCode::Enter);
    held_out(&mut a);
    a.assistant_conflict(1, text, "the session has moved on".into(), Instant::now());
    press(&mut a, KeyCode::Up);
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.confirming());
    a
}

#[test]
fn a_notice_of_a_cancelled_yn_is_gone_once_it_is_sent_after_all() {
    let mut a = at_yn();
    later(&mut a, KeyCode::Char('n'));
    assert_eq!(foot(&a, 120), "nothing sent");
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.confirming());
    later(&mut a, KeyCode::Char('y'));
    assert!(a.assistant.held_text().is_some());
    let text = screen(&a, 120, 40);
    assert!(
        !text.contains("not sent") && !text.contains("nothing sent"),
        "{text}"
    );
    assert!(foot(&a, 120).contains("u take back"), "{}", foot(&a, 120));
    // ctrl+c at a y/n says the same.
    let mut a = at_yn();
    assert!(a.assistant_interrupt(Instant::now()));
    assert_eq!(foot(&a, 120), "nothing sent");
}

#[test]
fn no_notice_of_the_assistant_follows_the_owner_out_of_it() {
    let mut a = paged(home(vec![ask(1, "one", "A?")]));
    ch(&mut a, ' ');
    type_text(&mut a, "after lunch");
    for _ in 0..5 {
        press(&mut a, KeyCode::Esc);
        if !a.assistant.on_page() {
            let text = foot(&a, 120);
            assert!(!text.contains("your words here"), "{text}");
        }
    }
    assert_ne!(a.mode, ViewMode::Assistant);
    assert!(
        foot(&a, 120).contains("? for shortcuts"),
        "{}",
        foot(&a, 120)
    );
}

#[test]
fn a_notice_shows_until_the_next_key_and_an_error_stays() {
    let mut a = paged(home(vec![ask(1, "one", "A?"), ask(2, "two", "B?")]));
    ch(&mut a, ' ');
    type_text(&mut a, "after lunch");
    press(&mut a, KeyCode::Esc);
    press(&mut a, KeyCode::Esc);
    assert!(foot(&a, 120).starts_with("your words here are not sent"));
    press(&mut a, KeyCode::Down);
    assert!(
        foot(&a, 120).starts_with("space write"),
        "{}",
        foot(&a, 120)
    );
    // ctrl+c does what the notice offers: it is done with.
    press(&mut a, KeyCode::Up);
    press(&mut a, KeyCode::Esc);
    assert!(foot(&a, 120).starts_with("your words here are not sent"));
    let c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    a.handle_key(c, Instant::now());
    assert!(
        foot(&a, 120).starts_with("space write"),
        "{}",
        foot(&a, 120)
    );
    // What went wrong is no key's notice.
    a.set_status("can't reach the fleet server", true, Instant::now());
    press(&mut a, KeyCode::Down);
    assert_eq!(foot(&a, 120), "can't reach the fleet server");
    press(&mut a, KeyCode::Left);
    press(&mut a, KeyCode::Esc);
    assert_ne!(a.mode, ViewMode::Assistant);
    // (The list's own footer says where work starts beside it.)
    assert!(foot(&a, 120).starts_with("can't reach the fleet server"));
}

/// What gives way at 80 columns, and that nothing is cut in the middle.
#[test]
fn the_narrow_footer_keeps_the_keys_that_answer() {
    let mut held = paged(home(vec![
        ready(1, "one", "Which region?", "West"),
        taste(2, "two", "The red kettle"),
    ]));
    later(&mut held, KeyCode::Tab);
    later(&mut held, KeyCode::Enter);
    later(&mut held, KeyCode::Char('2'));
    assert_eq!(
        held.assistant_footer(80),
        "enter send · 1-2 pick another · u take back: \"West\" · 5s · ← back · ?"
    );
    let mut a = paged(home(vec![merge_and_lid(), ask(2, "two", "B?")]));
    ch(&mut a, ' ');
    type_text(&mut a, "after lunch");
    later(&mut a, KeyCode::Enter);
    let text = a.assistant_footer(80);
    assert!(
        text.starts_with("enter send without question 2 · 1-2 pick · "),
        "{text}"
    );
    assert!(text.ends_with(" · ← back · ?"), "{text}");
    // With words and a tick, `esc` takes the tick alone.
    let mut a = paged(home(vec![merge_and_lid(), ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Tab);
    assert!(foot(&a, 120).contains("esc clear · "), "{}", foot(&a, 120));
    ch(&mut a, ' ');
    type_text(&mut a, "teal");
    press(&mut a, KeyCode::Esc);
    assert!(
        foot(&a, 120).contains("esc clear ticks"),
        "{}",
        foot(&a, 120)
    );
    for a in [&held, &a] {
        let all: Vec<String> = (a.assistant_footer(300).split(" · "))
            .map(str::to_owned)
            .collect();
        for w in 40..200 {
            let text = a.assistant_footer(w);
            assert!(text.chars().count() + 3 <= w, "{w}: {text}");
            for k in text.split(" · ") {
                // The long names of `?`, `b` and `backspace` are the wide screen's.
                let own = |x: &String| x.starts_with(k) && !k.ends_with('…');
                assert!(all.iter().any(own), "{w}: {k} in {text}");
            }
        }
    }
}

#[test]
fn a_slash_on_the_first_screen_says_where_it_works_and_what_follows_is_no_command() {
    let mut a = home(vec![ask(1, "one", "A?")]);
    ch(&mut a, '/');
    let says = "/ starts new work on a project's page · enter opens acme/shop-app";
    for c in "roll all flags, l L c x p P 1 ?".chars() {
        for (w, h) in [(120, 40), (80, 24)] {
            assert_eq!(lines_of(&a, w, h).last().unwrap().trim(), says, "{c}");
        }
        assert_eq!(ch(&mut a, c), Action::None, "{c}");
        assert!(!a.help && a.assistant_picker_detail().is_none(), "{c}");
    }
    press(&mut a, KeyCode::Backspace);
    press(&mut a, KeyCode::Tab);
    assert_eq!(foot(&a, 120), says);
    // `esc` ends it and no more; so does an arrow.
    press(&mut a, KeyCode::Esc);
    assert_eq!(a.mode, ViewMode::Assistant);
    assert!(foot(&a, 120).starts_with("enter open"), "{}", foot(&a, 120));
    ch(&mut a, '/');
    press(&mut a, KeyCode::Down);
    ch(&mut a, '?');
    assert!(a.help, "letters are commands again");
    ch(&mut a, '?');
    ch(&mut a, '/');
    press(&mut a, KeyCode::Enter);
    assert!(a.assistant.on_page());
    press(&mut a, KeyCode::Left);
    assert!(foot(&a, 120).starts_with("enter open"), "{}", foot(&a, 120));
}

#[test]
fn the_first_screen_says_that_words_wait_unsent() {
    let mut a = paged(home(vec![
        merge_and_lid(),
        ready(2, "two", "Which region?", "West"),
    ]));
    ch(&mut a, ' ');
    type_text(&mut a, "after lunch");
    press(&mut a, KeyCode::Esc);
    press(&mut a, KeyCode::Left);
    assert!(!a.assistant.on_page());
    for (w, h) in [(120, 40), (80, 24)] {
        let buf = rendered(&a, w, h);
        assert_eq!(fg_at(&buf, "your words, not sent").0, AMBER);
        row_with(&lines_of(&a, w, h), "Merge and lid");
    }
    // One with a suggestion says it as well, in its place.
    let mut a = paged(home(vec![ready(2, "two", "Which region?", "West")]));
    ch(&mut a, ' ');
    type_text(&mut a, "East");
    press(&mut a, KeyCode::Esc);
    press(&mut a, KeyCode::Left);
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        assert!(text.contains("your words, not sent"), "{text}");
        assert!(!text.contains("I'd say"), "{text}");
        assert!(text.contains("1 decision · answer ready"), "{text}");
        assert!(!text.contains("I handled 0"), "{text}");
    }
}

#[test]
fn the_help_is_never_cut() {
    let mut page = paged(home(vec![ask(1, "one", "A?")]));
    page.help = true;
    let mut first = home(vec![ask(1, "one", "A?")]);
    first.help = true;
    for w in [80, 90, 100, 110, 120, 160] {
        let text = screen(&page, w, 30);
        for cell in [
            "space to write your own",
            "L for this session's level",
            "u to take back",
            "/ to start new work here",
            "pgup/pgdn to scroll",
            "? to close",
        ] {
            assert!(text.contains(cell), "{w} {cell}: {text}");
        }
        let table = lines_of(&page, w, 30).split_off(20).join("\n");
        assert!(!table.contains('…'), "{w}: {table}");
        // Four to a row where they fit.
        let four = table
            .lines()
            .any(|l| l.contains("tab to agree") && l.contains("space to write"));
        assert_eq!(four, w >= 120, "{w}: {table}");
        let text = screen(&first, w, 30);
        for cell in ["x to dismiss a level suggestion", "? to close"] {
            assert!(text.contains(cell), "{w} {cell}: {text}");
        }
    }
}

#[test]
fn kept_words_look_unlike_what_goes_out() {
    let mut a = paged(home(vec![merge_and_lid(), ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Tab);
    ch(&mut a, ' ');
    type_text(&mut a, "teal, like the box");
    press(&mut a, KeyCode::Esc);
    let mut v = merge_and_lid();
    v["brief"]["parts"][1] = json!({"label": "Lid text", "ask": "What does the lid say?",
        "options": ["Tea", "Coffee"]});
    load(
        &mut a,
        overview(vec![v, ask(2, "two", "B?")], vec![], vec![]),
        vec![],
    );
    let buf = rendered(&a, 80, 24);
    let (x, y) = find(&buf, "teal, like the box");
    assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD));
    // Where it takes two lines it breaks between what it is and the keys.
    let long = "The colour of the lid and of its rim";
    let mut a = paged(home(vec![{
        let mut v = merge_and_lid();
        v["brief"]["parts"][1]["label"] = json!(long);
        v
    }]));
    later(&mut a, KeyCode::Tab);
    ch(&mut a, ' ');
    type_text(&mut a, "teal");
    press(&mut a, KeyCode::Esc);
    let mut v = merge_and_lid();
    v["brief"]["parts"][1]["label"] = json!("Lid text");
    load(&mut a, overview(vec![v], vec![], vec![]), vec![]);
    let lines = lines_of(&a, 80, 24);
    let at = row_with(&lines, "no longer asked");
    assert!(lines[at].ends_with("no longer asked"), "{lines:#?}");
    assert_eq!(lines[at + 1].trim(), "space then ctrl+y puts it in");
}

#[test]
fn small_words_say_what_the_key_does() {
    // A held row at 80 columns.
    let mut a = paged(home(vec![
        ready(
            1,
            "one",
            "Which region?",
            "West of the river, near the old mill and the bridge",
        ),
        ask(2, "two", "B?"),
    ]));
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    if a.assistant.confirming() {
        ch(&mut a, 'y');
    }
    let lines = lines_of(&a, 80, 24);
    let row = &lines[row_with(&lines, "you said \"West")];
    assert!(row.ends_with(" · u undo"), "{row}");
    assert!(row.contains("sends in"), "{row}");
    // `tab` where there is nothing to agree with names the numbers that work.
    let mut one = ask(1, "one", "Merge PR #12 now?");
    one["suggested_answers"] = json!(["Yes, merge it", "Not yet"]);
    let mut a = paged(home(vec![one, ask(2, "two", "B?")]));
    later(&mut a, KeyCode::Tab);
    assert_eq!(foot(&a, 120), "no suggestion here: 1-2 pick · space write");
    press(&mut a, KeyCode::Down);
    later(&mut a, KeyCode::Tab);
    assert_eq!(foot(&a, 120), "no suggestion here: space write");
}

/// Nothing is left to decide here and another project waits, but words are given: `enter` sends
/// those, and that alone is said of it.
#[test]
fn the_footer_says_send_and_not_next_project_while_words_are_given() {
    let mut other = ask(2, "two", "B?");
    other["project"] = json!("acme/trip-planner");
    let mut a = paged(home(vec![ask(1, "docs", "A?"), other]));
    ch(&mut a, ' ');
    type_text(&mut a, "after lunch");
    later(&mut a, KeyCode::Enter);
    held_out(&mut a);
    a.assistant_sent(1, Instant::now());
    press(&mut a, KeyCode::Up);
    let next = "enter next project: acme/trip-planner";
    assert!(a.assistant_footer(80).starts_with(next));
    ch(&mut a, ' ');
    type_text(&mut a, "and the docs");
    press(&mut a, KeyCode::Esc);
    for w in [80, 120] {
        let text = a.assistant_footer(w);
        let enters: Vec<&str> = (text.split(" · "))
            .filter(|k| k.starts_with("enter"))
            .collect();
        assert_eq!(enters, ["enter send to docs"], "{w}: {text}");
    }
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.held_text().is_some());
}

#[test]
fn a_quit_whose_notice_is_gone_takes_two_presses_again() {
    let mut a = home(vec![ask(1, "one", "A?")]);
    let c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let t = Instant::now();
    assert_eq!(a.handle_key(c, t), Action::None);
    key_at(&mut a, KeyCode::Down, t);
    assert_eq!(a.handle_key(c, t), Action::None);
    assert_eq!(foot(&a, 120), "Press Ctrl-C again to exit");
    assert_eq!(a.handle_key(c, t), Action::Quit);
}

#[test]
fn a_click_drops_a_notice_and_no_error() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let click = |a: &mut App| {
        let down = MouseEventKind::Down(MouseButton::Left);
        a.handle_mouse(down, Pointer::Nothing, Instant::now());
    };
    let mut a = home(vec![ask(1, "one", "A?")]);
    a.set_status("open a project to answer", false, Instant::now());
    click(&mut a);
    assert!(foot(&a, 120).starts_with("enter open"), "{}", foot(&a, 120));
    a.set_status("can't reach the fleet server", true, Instant::now());
    click(&mut a);
    assert_eq!(foot(&a, 120), "can't reach the fleet server");
}

#[test]
fn only_enter_esc_and_the_arrows_end_what_a_slash_began() {
    let mut a = home(vec![ask(1, "one", "A?")]);
    ch(&mut a, '/');
    for k in [
        KeyCode::BackTab,
        KeyCode::Delete,
        KeyCode::Insert,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::F(1),
    ] {
        press(&mut a, k);
        assert!(foot(&a, 120).starts_with("/ starts"), "{k:?}");
    }
    // Out of the mode and back, and by a click into a project and back, it is over as well.
    for _ in 0..2 {
        let n = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL);
        a.handle_key(n, Instant::now());
    }
    assert_eq!(a.mode, ViewMode::Assistant);
    assert!(foot(&a, 120).starts_with("enter open"), "{}", foot(&a, 120));
    ch(&mut a, '/');
    let (profile, project) = ("default".to_owned(), "acme/shop-app".to_owned());
    a.assistant_click(Sel::Project(profile, project), Instant::now());
    assert!(a.assistant.on_page());
    press(&mut a, KeyCode::Left);
    assert!(foot(&a, 120).starts_with("enter open"), "{}", foot(&a, 120));
}

#[test]
fn a_long_project_name_is_cut_and_nothing_else() {
    let mut v = ask(1, "one", "A?");
    v["project"] = json!("acme/a-very-long-name-for-a-small-shop-app");
    let mut a = home(vec![v]);
    ch(&mut a, '/');
    let text = foot(&a, 80);
    let lead = "/ starts new work on a project's page · enter opens acme/a-very";
    assert!(text.starts_with(lead) && text.ends_with('…'), "{text}");
    assert!(foot(&a, 120).ends_with("small-shop-app"));
}

#[test]
fn the_help_says_how_to_close_it_on_a_low_screen() {
    let mut a = paged(home(vec![ask(1, "one", "A?")]));
    a.help = true;
    for h in 10..24 {
        for w in [80, 120] {
            let text = screen(&a, w, h);
            assert!(text.contains("? to close"), "{w}x{h}: {text}");
        }
    }
}
