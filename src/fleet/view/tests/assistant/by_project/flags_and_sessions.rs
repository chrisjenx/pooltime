//! To-dos, decisions and all of a project's sessions on one page: each session has one line, `u`
//! takes back the newest of answers and dismissals, and every key does what its footer says.

use std::collections::HashSet;

use super::sessions::{
    answered, asks, busy, done, go, line, over, page, say_here, under, MIN, QUEUED,
};
use super::*;
use crate::fleet::proto::NeedsYou;
use crate::fleet::view::tests::flags::{flag, shell_flag, sid};

const SIZES: [(u16, u16); 6] = [
    (200, 50),
    (120, 40),
    (120, 24),
    (80, 24),
    (80, 16),
    (60, 14),
];

fn flagged(mut s: FleetSession, f: NeedsYou) -> FleetSession {
    s.info.needs_you = Some(f);
    s
}

/// One session for each thing: a to-do, a decision, at work, finished.
fn each() -> App {
    let phone = flag("Plug in your iPhone", 60 * MIN);
    let mut decides = ready(1, "cart-copy", "Which line?", "The short one");
    decides["session_id"] = json!("s-cart-copy");
    paged(open_app(
        vec![
            flagged(busy("device-tests"), phone),
            done("cart-copy", 4),
            busy("coupons"),
            over("search-index", SessionState::Done, 18, "Reindexed it all."),
        ],
        vec![decides],
        vec![],
    ))
}

/// The cursor on the line that starts with `what`.
fn on(a: &mut App, what: &str) {
    press(a, KeyCode::Home);
    for _ in 0..40 {
        if lines_of(a, 120, 60)
            .iter()
            .any(|l| l.starts_with(&format!("❯ {what}")))
        {
            return;
        }
        press(a, KeyCode::Down);
    }
    panic!("never on {what}: {}", screen(a, 120, 60));
}

/// The sessions changed.
fn change(a: &mut App, f: impl FnOnce(&mut Vec<FleetSession>)) {
    let mut snap = a.snap.clone();
    f(&mut snap.sessions);
    a.set_snapshot(snap);
}

fn info<'a>(all: &'a mut [FleetSession], name: &str) -> &'a mut SessionInfo {
    let s = all.iter_mut().find(|s| s.info.name == name);
    &mut s.expect(name).info
}

/// Its session is on another machine now.
fn moved(a: &mut App) {
    change(a, |all| {
        let s = all.iter_mut().find(|s| s.info.name == "mock");
        s.unwrap().machine = "mini-2".into();
    });
}

fn said(a: &App) -> String {
    let s = a.status.as_ref();
    s.map(|s| s.text.clone()).unwrap_or_default()
}

/// What goes at `t`, and arrives: the names of dismissed sessions and the texts of answers.
fn goes(a: &mut App, t: Instant) -> Vec<String> {
    let mut out = Vec::new();
    for act in a.held_due(t, false) {
        out.push(match act {
            Action::DismissFlag(s) => format!("x {}", s.info.name),
            Action::AssistantAnswer { id, text, .. } | Action::AssistantSay { id, text, .. } => {
                a.assistant_sent(id, t);
                text
            }
            other => panic!("{other:?}"),
        });
    }
    out
}

fn clear(a: &mut App) {
    let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    a.handle_key(key, Instant::now() + Duration::from_secs(5000));
}

#[test]
fn a_to_do_a_decision_and_a_finished_session_are_on_the_page_once() {
    let mut a = each();
    let title = line(&a, 120, 40, " acme/shop-app · ");
    assert!(
        title.starts_with(" acme/shop-app · 1 decision · 1 to do · 1 answer ready  "),
        "{title}"
    );
    assert!(title.contains("4 sessions, 1 working"), "{title}");
    assert_eq!(
        line(&a, 120, 40, " Sessions  "),
        " Sessions  4: 2 wait on you · 1 working · 1 done"
    );
    assert_eq!(line(&a, 120, 40, " Working  "), " Working  1 ▸  coupons");
    assert_eq!(
        line(&a, 120, 40, " Other sessions  "),
        " Other sessions  1 ▸  search-index"
    );
    go(&mut a, "coupons");
    go(&mut a, "search-index");
    let text = screen(&a, 120, 40);
    for name in ["device-tests", "cart-copy", "coupons", "search-index"] {
        assert_eq!(text.matches(name).count(), 1, "{name}: {text}");
    }
    let lines = lines_of(&a, 120, 40);
    let order = [
        " To do",
        " Decisions",
        " Working  1 ▾",
        " Other sessions  1 ▾",
    ];
    assert!(order.map(|t| row_with(&lines, t)).is_sorted(), "{text}");
    // The first screen counts the to-do and the decision, and no session that ended.
    press(&mut a, KeyCode::Left);
    let first = line(&a, 120, 40, "❯ acme/shop-app");
    assert!(
        first.contains(" 1 decision · 1 to do · answer ready  "),
        "{first}"
    );
    assert!(first.contains(" 4, 1 working "), "{first}");
    let head = line(&a, 120, 40, " Assistant · ");
    assert!(head.starts_with(" Assistant · 1 decision and 1 to do in 1 project"));
}

/// Each key on each of them, and what the footer and the hint say of it.
#[test]
fn each_line_has_its_own_keys() {
    let none = "nothing to answer here: x dismisses it";
    let mut a = each();
    // An open to-do.
    on(&mut a, "Plug in your iPhone");
    assert_eq!(
        footer(&a),
        "x dismiss · space write · → session · ↑↓ move · L level · ← back · ? keys"
    );
    for key in [KeyCode::Enter, KeyCode::Tab, KeyCode::Char('1')] {
        a.status = None;
        assert_eq!(later(&mut a, key), Action::None);
        assert_eq!(said(&a), none, "{key:?}");
    }
    // A dismissed one takes nothing but `u` and words.
    later(&mut a, KeyCode::Char('x'));
    let foot = footer(&a);
    assert!(foot.starts_with("space write · → session"), "{foot}");
    assert!(
        foot.contains("u take back: dismisses \"Plug in your iPhone\" · "),
        "{foot}"
    );
    later(&mut a, KeyCode::Char('x'));
    assert_eq!(said(&a), "already dismissed: u takes it back");
    for key in [KeyCode::Tab, KeyCode::Char('1')] {
        a.status = None;
        later(&mut a, key);
        assert_ne!(said(&a), none, "{key:?}");
    }
    later(&mut a, KeyCode::Char('u'));
    // A finished session: nothing to tick or take off, and it takes words.
    go(&mut a, "search-index");
    assert_eq!(
        footer(&a),
        "space write · → session · ↑↓ move · L level · ← back · ? keys"
    );
    for key in [
        KeyCode::Enter,
        KeyCode::Tab,
        KeyCode::Char('1'),
        KeyCode::Char('x'),
        KeyCode::Char('u'),
    ] {
        a.status = None;
        assert_eq!(later(&mut a, key), Action::None, "{key:?}");
        assert!(!said(&a).contains("dismiss"), "{key:?}: {}", said(&a));
    }
    say_here(&mut a, "one more");
    later(&mut a, KeyCode::Enter);
    assert!(footer(&a).contains("u take back: \"one more\" · "));
    let far = Instant::now() + Duration::from_secs(60);
    assert_eq!(goes(&mut a, far), ["one more"]);
    // The decision answers as it does without the others: a tick and `enter`.
    on(&mut a, "Which line?");
    later(&mut a, KeyCode::Tab);
    assert!(footer(&a).starts_with("enter send · "), "{}", footer(&a));
    later(&mut a, KeyCode::Enter);
    assert!(footer(&a).contains("u take back: \"The short one\" · "));
    let far = far + Duration::from_secs(60);
    assert_eq!(goes(&mut a, far), ["The short one"]);
}

/// Side by side each keeps its own 5 seconds, and `u` takes the newest back first, on the page and on
/// a card over it.
#[test]
fn u_takes_the_newest_back_first_whatever_it_is() {
    for (answer_first, card) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut a = each();
        let t = Instant::now() + Duration::from_secs(1000);
        let sec = Duration::from_secs(1);
        let give = |a: &mut App, at: Instant| {
            on(a, "Which line?");
            key_at(a, KeyCode::Tab, at);
            key_at(a, KeyCode::Enter, at);
        };
        let dismiss = |a: &mut App, at: Instant| {
            on(a, "Plug in your iPhone");
            key_at(a, KeyCode::Char('x'), at);
        };
        if answer_first {
            give(&mut a, t);
            dismiss(&mut a, t + sec);
        } else {
            dismiss(&mut a, t);
            give(&mut a, t + sec);
        }
        let now = t + sec * 2;
        assert_eq!(goes(&mut a, now), [""; 0]);
        if card {
            // One more decision, to have a card to open.
            let ov = a.assistant.overview.clone().unwrap();
            let mut more = ov;
            let two = serde_json::from_value(ask(2, "coupons", "Which size?")).unwrap();
            more.needs_you.push(two);
            load(&mut a, more, vec![]);
            on(&mut a, "Which size?");
            key_at(&mut a, KeyCode::Right, now);
            assert!(a.assistant.card_open());
            assert_eq!(goes(&mut a, now), [""; 0], "a card ends no hold");
        }
        let foot = |a: &App| a.assistant_footer_at(120, now);
        let (phone, line) = (
            "u take back: dismisses \"Plug in",
            "u take back: \"The short one\"",
        );
        let (newest, oldest) = match answer_first {
            true => (phone, line),
            false => (line, phone),
        };
        assert!(foot(&a).contains(newest), "{}", foot(&a));
        key_at(&mut a, KeyCode::Char('u'), now);
        assert!(a.assistant.on_page());
        assert!(foot(&a).contains(oldest), "{}", foot(&a));
        // What is left goes when its own time is up.
        let left = match answer_first {
            true => "The short one",
            false => "x device-tests",
        };
        assert_eq!(goes(&mut a, t + Duration::from_millis(4900)), [""; 0]);
        assert_eq!(goes(&mut a, t + sec * 5), [left]);
        assert_eq!(goes(&mut a, t + sec * 60), [""; 0]);
    }
}

#[test]
fn u_twice_takes_both_back() {
    let mut a = each();
    on(&mut a, "Which line?");
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    on(&mut a, "Plug in your iPhone");
    later(&mut a, KeyCode::Char('x'));
    let title = line(&a, 120, 40, " acme/shop-app · ");
    assert!(title.contains(" · nothing left · 1 answered"), "{title}");
    // Neither session waits on the owner any more.
    let facts = line(&a, 120, 40, " Sessions  ");
    assert_eq!(facts, " Sessions  4: 2 working · 2 done");
    ch(&mut a, 'u');
    assert!(line(&a, 120, 40, " acme/shop-app · ").contains(" · 1 to do · 1 answered"));
    ch(&mut a, 'u');
    assert_eq!(a.assistant.reply_text(), "The short one");
    let far = Instant::now() + Duration::from_secs(60);
    assert_eq!(goes(&mut a, far), [""; 0]);
    let title = line(&a, 120, 40, " acme/shop-app · ");
    assert!(title.contains(" · 1 decision · 1 to do"), "{title}");
}

/// `enter` never cuts an answer's 5 seconds short, whatever the cursor is on.
#[test]
fn enter_on_a_dismissed_to_do_waits_for_a_held_answer() {
    let mut other = ask(2, "two", "B?");
    other["project"] = json!("acme/trip-planner");
    let mut a = paged(open_app(
        vec![flagged(busy("one"), flag("Plug it in", MIN))],
        vec![ready(1, "cart-copy", "Which line?", "Short"), other],
        vec![],
    ));
    on(&mut a, "Which line?");
    later(&mut a, KeyCode::Tab);
    later(&mut a, KeyCode::Enter);
    on(&mut a, "Plug it in");
    later(&mut a, KeyCode::Char('x'));
    assert!(!footer(&a).contains("next project"), "{}", footer(&a));
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.on_page());
    line(&a, 120, 40, " acme/shop-app · ");
    assert_eq!(goes(&mut a, Instant::now()), [""; 0]);
}

/// One that finished with its flag up is a to-do and nothing else, until the page is opened anew.
#[test]
fn a_finished_session_with_a_flag_is_a_to_do_and_then_an_other_session() {
    let f = shell_flag("Look at the mock", 30 * MIN);
    let mut a = page(vec![flagged(done("mock", 30), f), done("two", 9)]);
    go(&mut a, "two");
    assert_eq!(under(&a, " Other sessions  1 ▾"), ["two"]);
    assert_eq!(screen(&a, 120, 40).matches("mock ·").count(), 1);
    on(&mut a, "Look at the mock");
    later(&mut a, KeyCode::Char('x'));
    // Its line stays, and is where it is written to.
    assert_eq!(under(&a, " Other sessions  1 ▾"), ["two"]);
    let far = Instant::now() + Duration::from_secs(60);
    assert_eq!(goes(&mut a, far), ["x mock"]);
    line(&a, 120, 40, "❯ Look at the mock");
    assert_eq!(under(&a, " Other sessions  1 ▾"), ["two"]);
    say_here(&mut a, "thanks");
    later(&mut a, KeyCode::Enter);
    assert!(screen(&a, 120, 40).contains("    you said \"thanks\" · sends in "));
    let far = far + Duration::from_secs(60);
    assert_eq!(goes(&mut a, far), ["thanks"]);
    press(&mut a, KeyCode::Left);
    press(&mut a, KeyCode::Enter);
    go(&mut a, "mock");
    assert!(!screen(&a, 120, 40).contains("Look at the mock"));
}

/// A question that has no decision is not hidden by its session's flag: each is settled its own way.
#[test]
fn a_question_without_a_decision_has_a_row_beside_the_to_do() {
    let f = flag("Add the key", 120 * MIN);
    let mut a = page(vec![flagged(asks("push-setup", "Which bundle id?"), f)]);
    go(&mut a, "push-setup");
    let text = screen(&a, 120, 40);
    assert!(text.contains("asks · Which bundle id?"), "{text}");
    assert!(text.contains("  Add the key  "), "{text}");
    say_here(&mut a, "com.acme.test");
    // Written once, where the cursor is.
    assert_eq!(screen(&a, 120, 40).matches("com.acme.test").count(), 1);
    later(&mut a, KeyCode::Enter);
    let held = "you said \"com.acme.test\" · sends in";
    assert_eq!(screen(&a, 120, 40).matches(held).count(), 1);
    on(&mut a, "Add the key");
    assert_eq!(screen(&a, 120, 40).matches(held).count(), 1);
    ch(&mut a, 'u');
    assert_eq!(a.assistant.reply_text(), "com.acme.test");
    // Once a decision has the question, the row is no longer needed.
    clear(&mut a);
    let mut q = ask(2, "push-setup", "Which bundle id?");
    q["session_id"] = json!(sid(&a, "push-setup"));
    let ov = overview(vec![ask(1, "one", "A?"), q], vec![], vec![]);
    on(&mut a, "A?");
    load(&mut a, ov, vec![]);
    assert!(!screen(&a, 120, 60).contains(" Other sessions"));
}

/// A flag that goes up while its session's row is in use moves neither the cursor nor the words.
#[test]
fn a_flag_that_comes_leaves_the_row_the_owner_writes_at() {
    let mut a = page(vec![busy("the-one"), busy("two")]);
    go(&mut a, "the-one");
    say_here(&mut a, "use ");
    let up = |all: &mut Vec<FleetSession>| {
        info(all, "the-one").needs_you = Some(flag("Plug it in", 0));
    };
    change(&mut a, up);
    type_text(&mut a, "port 80");
    let text = screen(&a, 120, 40);
    assert!(text.contains("❯   the-one"), "{text}");
    assert!(text.contains("  Plug it in · still working  "), "{text}");
    assert_eq!(text.matches("use port 80").count(), 1, "{text}");
    // Left behind, they are at the to-do, where they can be sent.
    press(&mut a, KeyCode::Esc);
    on(&mut a, "A?");
    assert_eq!(under(&a, " Working  1 ▾"), ["two"]);
    let text = screen(&a, 120, 40);
    assert_eq!(text.matches("your words, not sent").count(), 1, "{text}");
    on(&mut a, "Plug it in");
    assert_eq!(a.assistant.reply_text(), "use port 80");
}

/// Words written at a to-do go on at the row of its session, wherever that is.
#[test]
fn words_for_a_settled_to_do_go_on_at_a_finished_sessions_row() {
    let f = flag("Look at the mock", MIN);
    let mut a = page(vec![flagged(done("mock", 3), f), busy("two")]);
    on(&mut a, "Look at the mock");
    say_here(&mut a, "I ");
    change(&mut a, |all| info(all, "mock").needs_you = None);
    type_text(&mut a, "did");
    assert_eq!(a.assistant.reply_text(), "I did");
    let text = screen(&a, 120, 40);
    assert!(text.contains(" Other sessions  1 ▾"), "{text}");
    assert!(text.contains("❯   mock"), "{text}");
}

/// Queued words: a flag does not hide that their session runs, and `x` acts on what its key says.
#[test]
fn queued_words_of_a_flagged_session_are_at_its_to_do() {
    let queued = || {
        let mut a = page(vec![flagged(done("mock", 3), flag("Look at it", MIN))]);
        on(&mut a, "Look at it");
        say_here(&mut a, "nice");
        later(&mut a, KeyCode::Enter);
        let sent = held_out(&mut a);
        answered(&mut a, &sent, QUEUED);
        a
    };
    let mut a = queued();
    let text = screen(&a, 120, 40);
    let note = "    you said \"nice\" · queued on laptop · goes when it next starts";
    assert!(text.contains(note), "{text}");
    a.status = None;
    assert!(footer(&a).starts_with("x dismiss · "), "{}", footer(&a));
    assert!(!footer(&a).contains("x hide"), "{}", footer(&a));
    later(&mut a, KeyCode::Char('x'));
    assert!(screen(&a, 120, 40).contains(note), "the flag goes first");
    assert!(footer(&a).contains("x hide"), "{}", footer(&a));
    // It starts, with its flag still up: they went.
    let mut a = queued();
    change(&mut a, |all| {
        info(all, "mock").state = SessionState::Working;
    });
    assert!(a.assistant.notes_all().is_empty());
    // It moved: they are lost, and cleared before the flag is.
    let mut a = queued();
    moved(&mut a);
    let text = screen(&a, 120, 40);
    assert!(text.contains("but the session moved: not sent"), "{text}");
    let title = line(&a, 120, 40, " acme/shop-app · ");
    assert!(title.contains(" · 1 decision · 1 to do · ") && title.contains(" · 1 not sent"));
    a.status = None;
    let foot = footer(&a);
    assert!(foot.contains("x clear the queued words"), "{foot}");
    assert!(!foot.contains("x dismiss"), "{foot}");
    later(&mut a, KeyCode::Char('x'));
    assert_eq!(said(&a), "cleared: \"nice\"");
    a.status = None;
    assert!(footer(&a).starts_with("x dismiss · "), "{}", footer(&a));
    let far = Instant::now() + Duration::from_secs(60);
    assert_eq!(goes(&mut a, far), [""; 0], "the flag is up still");
}

/// Words that don't go and a flag, and no decision: neither hides the other.
#[test]
fn lost_words_and_a_to_do_are_both_counted() {
    let mut a = paged(open_app(
        vec![flagged(done("mock", 3), flag("Look at it", MIN))],
        vec![],
        vec![],
    ));
    on(&mut a, "Look at it");
    say_here(&mut a, "nice");
    later(&mut a, KeyCode::Enter);
    let sent = held_out(&mut a);
    answered(&mut a, &sent, QUEUED);
    moved(&mut a);
    let title = line(&a, 120, 40, " acme/shop-app · ");
    assert!(
        title.starts_with(" acme/shop-app · 1 to do · 1 not sent  "),
        "{title}"
    );
    press(&mut a, KeyCode::Left);
    for w in [120, 80] {
        let row = line(&a, w, 40, "❯ acme/shop-app");
        assert!(row.contains(" 1 to do · 1 not sent"), "{row}");
        let head = line(&a, w, 40, " Assistant · ");
        assert!(head.contains(" · 1 to do in 1 project"), "{head}");
    }
}

/// A session of no project has one line too, and its own level and care are set there.
#[test]
fn a_to_do_of_no_project_is_its_sessions_only_line() {
    let mut s = flagged(done("stray", 3), flag("Look at it", MIN));
    s.info.project.clear();
    let mut a = paged(open_app(vec![s], vec![], vec![]));
    on(&mut a, "Look at it");
    assert!(!screen(&a, 120, 40).contains("Other sessions"));
    let foot = footer(&a);
    assert!(
        foot.contains("L level") && foot.contains("c care"),
        "{foot}"
    );
}

/// Many of each, on any screen: what the cursor is on is in sight, and so is what a tick does.
#[test]
fn everything_can_be_reached_on_any_screen() {
    let mut sessions = Vec::new();
    for n in 1..=9 {
        let f = flag(&format!("Do thing {n}"), n * MIN);
        sessions.push(flagged(busy(&format!("flagged{n}")), f));
        sessions.push(done(&format!("ended{n}"), n));
        sessions.push(busy(&format!("busy{n}")));
    }
    let needs = (4..=8)
        .map(|id| {
            let mut v = ask(id, &format!("m{id}"), &format!("Merge PR #{id} now?"));
            v["suggested_answers"] = json!(["Merge it", "Not yet"]);
            v
        })
        .collect::<Vec<_>>();
    for (w, h) in SIZES {
        let mut a = open_app(sessions.clone(), needs.clone(), vec![]);
        a.width = w;
        let mut a = paged(a);
        press(&mut a, KeyCode::Home);
        let mut seen = HashSet::new();
        for _ in 0..60 {
            let lines = lines_of(&a, w, h);
            let mark = lines
                .iter()
                .find(|l| l.starts_with("❯ ") && !l.contains("/ "));
            let mark = mark.unwrap_or_else(|| panic!("{w}x{h}: {lines:#?}"));
            seen.insert(mark.split("  ").take(3).collect::<String>());
            if mark.contains("▸") {
                later(&mut a, KeyCode::Right);
            }
            if mark.contains("Merge PR") {
                later(&mut a, KeyCode::Char('1'));
                let text = screen(&a, w, h);
                assert!(text.contains("  merges #"), "{w}x{h}: {text}");
                press(&mut a, KeyCode::Esc);
            }
            press(&mut a, KeyCode::Down);
        }
        // 9 to-dos, 5 decisions, 2 headings folded and open, 18 sessions (one line is `older`'s).
        assert!(seen.len() >= 9 + 5 + 2 + 18, "{w}x{h}: {seen:#?}");
    }
}

/// Long words at a to-do keep its title and the end of what is typed in sight.
#[test]
fn long_words_at_a_to_do_stay_in_sight() {
    let sessions: Vec<_> = (1..=4)
        .map(|n| flagged(busy(&format!("s{n}")), flag(&format!("Do thing {n}"), MIN)))
        .collect();
    for (w, h) in SIZES {
        let mut a = open_app(sessions.clone(), vec![ask(9, "one", "A?")], vec![]);
        a.width = w;
        let mut a = paged(a);
        on(&mut a, "Do thing 3");
        say_here(&mut a, &"many words ".repeat(60));
        type_text(&mut a, "END");
        let text = screen(&a, w, h);
        assert!(text.contains("❯ Do thing 3"), "{w}x{h}: {text}");
        assert!(text.contains("END"), "{w}x{h}: {text}");
    }
}

fn next(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

/// Flags, questions, ends and keys at random: every session has its one line (two where it asks what
/// no decision has, or its row is in use), no hold ends early, and `u` takes back the newest.
fn every_session_has_its_line_whatever_happens(seeds: std::ops::RangeInclusive<u64>) {
    let (mut dismissed, mut gave, mut back) = (0, 0, 0);
    for seed in seeds {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let names = ["aa-one", "bb-two", "cc-three", "dd-four"];
        let mut a = page([&[done("ended", 1)], &names.map(busy)[..]].concat());
        a.width = 120;
        // All there is, is in sight.
        go(&mut a, "dd-four");
        go(&mut a, "ended");
        let mut t = Instant::now() + Duration::from_secs(1000);
        // What is held, the newest last: a session dismissed or words given.
        let mut held: Vec<(String, Instant)> = Vec::new();
        let mut log: Vec<String> = Vec::new();
        for n in 0..90 {
            t += Duration::from_millis([200, 700, 1500, 2600][next(&mut s) as usize % 4]);
            for out in goes(&mut a, t) {
                let at = held.iter().position(|(h, _)| *h == out);
                let at = at.unwrap_or_else(|| panic!("{seed}: {out} {log:?}"));
                let (_, since) = held.remove(at);
                assert!(t >= since + Duration::from_secs(5), "{seed}: {out} {log:?}");
            }
            let key = match next(&mut s) % 14 {
                0..=2 => {
                    // One of them is flagged, settled, ends, asks or works again.
                    let name = names[next(&mut s) as usize % 4];
                    let what = next(&mut s) % 6;
                    log.push(format!("{name} {what}"));
                    let kept = held.iter().any(|(h, _)| *h == format!("x {name}"));
                    change(&mut a, |all| {
                        let i = info(all, name);
                        match what {
                            0 | 1 if i.needs_you.is_none() => {
                                i.needs_you = Some(flag(&format!("Do {name} {n}"), MIN));
                            }
                            2 if !kept => i.needs_you = None,
                            3 => (i.state, i.status) = (SessionState::Done, None),
                            4 => i.state = SessionState::Blocked,
                            _ => i.state = SessionState::Working,
                        }
                    });
                    None
                }
                3..=5 => Some(KeyCode::Down),
                6 | 7 => Some(KeyCode::Up),
                8 | 9 => Some(KeyCode::Char('x')),
                10 | 11 => Some(KeyCode::Char('u')),
                12 => Some(KeyCode::Home),
                _ => Some(KeyCode::Char(' ')),
            };
            if let Some(key) = key {
                let text = screen(&a, 120, 60);
                let row = text.lines().find(|l| l.starts_with('❯')).unwrap_or("");
                let (row, foot) = (row.to_owned(), a.assistant_footer_at(120, t));
                log.push(format!("{key:?} {row}"));
                // Not the decision's own, and the sections stay open.
                let section = row.contains('▸') || row.contains('▾');
                match key {
                    KeyCode::Char('x') if row.contains("A?") => continue,
                    KeyCode::Char(' ') if row.contains("A?") || section => continue,
                    _ => {}
                }
                key_at(&mut a, key, t);
                match key {
                    KeyCode::Char('x') if foot.contains("x dismiss") => {
                        let name = names.iter().find(|n| row.contains(**n)).unwrap();
                        held.push((format!("x {name}"), t));
                        dismissed += 1;
                    }
                    KeyCode::Char('u') => {
                        assert_eq!(foot.contains("u take back"), !held.is_empty());
                        if let Some((h, _)) = held.pop() {
                            back += 1;
                            let words = a.assistant.reply_text();
                            assert!(h.starts_with("x ") || h == words, "{seed}: {h} {log:?}");
                            if h == words {
                                clear(&mut a);
                            }
                        }
                    }
                    KeyCode::Char(' ') if a.assistant.writing() => {
                        let words = format!("w{n}");
                        a.paste(&words, t);
                        if a.assistant.reply_text() == words {
                            t += Duration::from_millis(700);
                            key_at(&mut a, KeyCode::Enter, t);
                            held.push((words, t));
                            gave += 1;
                        } else {
                            panic!("{seed}: {} {log:?}", a.assistant.reply_text());
                        }
                    }
                    _ => {}
                }
            }
            let text = screen(&a, 120, 80);
            for name in names {
                let i = &a.snap.sessions.iter().find(|s| s.info.name == name);
                let i = &i.unwrap().info;
                let rows = (text.lines())
                    .filter(|l| {
                        l.starts_with(&format!("    {name} "))
                            || l.starts_with(&format!("❯   {name} "))
                    })
                    .count();
                let todo = text.contains(&format!("Do {name} "));
                let on = text.contains(&format!("❯   {name} "));
                let want = usize::from(!todo || i.state == SessionState::Blocked || on);
                assert_eq!(rows, want, "{seed}: {name} {log:?} {text}");
            }
        }
    }
    assert!(
        dismissed > 12 && gave > 12 && back > 12,
        "{dismissed} {gave} {back}"
    );
}

in_parts!(every_session_has_its_line_whatever_happens:
    from_1(1..=6), from_7(7..=12), from_13(13..=19),
);
