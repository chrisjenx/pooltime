//! What a flag makes in the Assistant mode: a to-do of its project.

use super::*;
use crate::fleet::proto::NeedsYou;
use crate::fleet::view::tests::flags::{flag, flagged_fleet, shell_flag, sid};
use crate::fleet::view::ui::{AMBER, GREY};

const HOUR: u64 = 3_600_000;
const NOTHING: &str = "nothing to answer here: x dismisses it";

/// acme/shop-app: 12 sessions, two decisions and three flags, one session with both.
fn shop() -> App {
    let mut a = on_app();
    let mut snap = a.snap.clone();
    let mine = [
        "checkout-copy",
        "device tests",
        "mock review",
        "push setup",
        "search index",
        "flaky login test",
        "price rounding",
        "map tiles",
        "onboarding copy",
        "cache warmup",
        "tidy README",
        "seo titles",
    ];
    snap.sessions = flagged_fleet().sessions;
    snap.sessions
        .retain(|s| mine.contains(&s.info.name.as_str()));
    for s in &mut snap.sessions {
        s.info.project = SHOP.into();
        s.info.prs.retain(|p| [88, 412, 415].contains(&p.number));
        for p in &mut s.info.prs {
            p.url = format!("https://github.com/{SHOP}/pull/{}", p.number);
            if p.number == 415 {
                p.state = "draft".into();
            }
        }
    }
    a.set_snapshot(snap);
    let decision = |id: i64, name: &str, hours: u64, topic: &str, needs: &str| {
        let mut v = ask(id, name, needs);
        v["session_id"] = json!(sid(&a, name));
        v["created_at"] = json!(NOW - hours * HOUR);
        v["suggested_answers"] = json!(["Keep the short one", "The friendly one"]);
        v["brief"] = json!({
            "summary": "Both are ready.", "needs": needs, "topic": topic,
            "recommend_action": "none"
        });
        v
    };
    let mut line = decision(
        1,
        "checkout-copy",
        3,
        "Empty-cart line",
        "Pick the short or the friendly line for the empty cart.",
    );
    line["kind"] = json!("would_reply");
    line["reply"] = json!("Keep the short one");
    line["brief"]["recommend_action"] = json!("reply");
    line["brief"]["recommend_reply"] = json!("Keep the short one");
    line["brief"]["recommend_basis"] = json!("habit");
    let bundle = decision(
        2,
        "push setup",
        2,
        "Test bundle id",
        "Pick the bundle id the test build uses.",
    );
    let row = project("default", SHOP, "safe", "normal", figures(json!({})));
    load(
        &mut a,
        overview(vec![line, bundle], vec![], vec![]),
        vec![row],
    );
    ctrl_n(&mut a);
    a
}

/// The same with no decision, and only these of its sessions flagged.
fn only(flags: &[(&str, NeedsYou)]) -> App {
    let mut a = shop();
    load(&mut a, overview(vec![], vec![], vec![]), vec![]);
    set_flags(&mut a, flags);
    a
}

fn set_flags(a: &mut App, flags: &[(&str, NeedsYou)]) {
    let mut snap = a.snap.clone();
    for s in &mut snap.sessions {
        let f = flags.iter().find(|(n, _)| *n == s.info.name);
        s.info.needs_you = f.map(|(_, f)| f.clone());
    }
    a.set_snapshot(snap);
}

/// On the page, the cursor on the to-do `what`.
fn at(a: &mut App, what: &str) {
    press(a, KeyCode::Home);
    for _ in 0..40 {
        let lines = lines_of(a, 120, 40);
        if lines[row_with(&lines, what)].starts_with('❯') {
            return;
        }
        press(a, KeyCode::Down);
    }
    panic!("never on {what}: {:#?}", lines_of(a, 120, 40));
}

fn sent(actions: &[Action]) -> Vec<&str> {
    (actions.iter())
        .map(|a| match a {
            Action::DismissFlag(s) => s.info.name.as_str(),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn said(a: &App) -> String {
    a.status
        .as_ref()
        .map(|s| s.text.clone())
        .unwrap_or_default()
}

#[test]
fn the_assistant_home_lists_a_flag_with_its_project() {
    let a = shop();
    let lines = lines_of(&a, 120, 40);
    row_with(&lines, " Assistant · 2 decisions and 3 to do in 1 project");
    let row = &lines[row_with(&lines, "❯ acme/shop-app")];
    assert!(
        row.contains(" 2 decisions · 3 to do · 1 answer ready  "),
        "{row}"
    );
    assert!(row.contains(" 12, 6 working "), "{row}");
    assert!(row.ends_with(" 7h"), "the wait counts flags: {row}");
    let buf = rendered(&a, 120, 40);
    assert_eq!(fg_at(&buf, "3 to do · 1").0, AMBER);
    let under = row_with(&lines, "❯ acme/shop-app") + 1;
    assert_eq!(
        lines[under..under + 4],
        [
            "    Plug in your iPhone             to do",
            "    Send feedback on the cart mock  to do",
            "    Add the APNs key to Bitwarden   to do",
            "    2 more",
        ]
    );
}

#[test]
fn a_project_with_only_a_flag_needs_you() {
    let mut a = only(&[("map tiles", flag("Pay for the tiles", 2 * HOUR))]);
    for w in [120, 80] {
        let lines = lines_of(&a, w, 40);
        row_with(&lines, " Assistant · 1 to do in 1 project");
        let row = &lines[row_with(&lines, "acme/shop-app ")];
        assert!(row.contains(" 1 to do ") && row.ends_with(" 2h"), "{row}");
        assert!(!lines
            .join("\n")
            .to_lowercase()
            .contains("nothing needs you"));
        assert!(!lines.join("\n").contains("0 decisions"));
    }
    // Its line on a screen too short for more.
    row_with(&lines_of(&a, 120, 20), "    Pay for the tiles · to do");
    press(&mut a, KeyCode::Enter);
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        assert!(text.contains(" acme/shop-app · 1 to do "), "{text}");
        assert!(!text.contains("needs you"), "{text}");
        assert!(!text.contains("0 decisions"), "{text}");
        assert!(text.contains("❯ Pay for the tiles"), "{text}");
    }
    // None of it is one of an automated session, nor of a machine that is offline.
    let mut snap = a.snap.clone();
    for s in &mut snap.sessions {
        s.info.automated = Some(Default::default());
    }
    press(&mut a, KeyCode::Esc);
    a.set_snapshot(snap);
    assert!(!screen(&a, 120, 40).contains("to do"));
}

#[test]
fn a_flag_of_a_session_with_no_project_is_listed_under_none() {
    let mut a = only(&[("map tiles", flag("Pay for the tiles", HOUR))]);
    let mut snap = a.snap.clone();
    for s in &mut snap.sessions {
        s.info.project.clear();
    }
    a.set_snapshot(snap);
    let lines = lines_of(&a, 120, 40);
    row_with(&lines, " Assistant · 1 to do");
    let row = &lines[row_with(&lines, "No project")];
    assert!(row.contains(" 1 to do "), "{row}");
}

#[test]
fn the_page_has_the_to_dos_above_the_decisions() {
    let a = paged(shop());
    let lines = lines_of(&a, 120, 40);
    let title = &lines[row_with(&lines, " acme/shop-app · ")];
    assert!(
        title.starts_with(" acme/shop-app · 2 decisions · 3 to do · 1 answer ready  "),
        "{title}"
    );
    assert!(
        title.ends_with("12 sessions, 6 working · safe · oldest 7h"),
        "{title}"
    );
    row_with(&lines, " Sessions  12: 4 wait on you · 6 working · 2 done");
    let todo = row_with(&lines, " To do");
    let ends = |l: &str, left: &str, right: &str| {
        assert!(l.starts_with(left) && l.ends_with(right), "{l}");
    };
    ends(
        &lines[todo + 1],
        "  Plug in your iPhone · still working   ",
        "   device tests · 7h",
    );
    ends(
        &lines[todo + 2],
        "  Send feedback on the cart mock   ",
        "   mock review · 40m",
    );
    ends(
        &lines[todo + 3],
        "  Add the APNs key to Bitwarden   ",
        "   push setup · 2h",
    );
    assert_eq!(lines[todo + 4], "");
    assert!(lines[todo + 5].starts_with(" Decisions"));
    assert!(lines[todo + 6].starts_with("❯ Empty-cart line"));
    // The other sessions at work, and none twice.
    row_with(&lines, " Working  6 ▸");
    let buf = rendered(&a, 120, 40);
    assert_eq!(fg_at(&buf, "3 to do").0, AMBER);
    for what in ["Plug in", "Send feedback", "Add the APNs", "Test bundle id"] {
        assert!(bold_at(&a, what), "{what}");
    }
    assert!(!bold_at(&a, "still working"));
    assert_eq!(fg_at(&buf, "still working").0, GREY);
}

#[test]
fn a_to_do_under_the_cursor_says_what_goes_on() {
    let mut a = paged(shop());
    at(&mut a, "Send feedback on the cart mock");
    let lines = lines_of(&a, 120, 40);
    let row = row_with(&lines, "❯ Send feedback on the cart mock");
    assert_eq!(
        lines[row + 1..row + 3],
        [
            "    Going on   waiting on 1 background shell",
            "    Read from  a waiting script",
        ]
    );
    assert_eq!(
        footer(&a),
        "x dismiss · space write · → session · ↑↓ move · L level · ← back · ? keys"
    );
    // The agent's own says no source.
    at(&mut a, "Plug in your iPhone");
    let text = screen(&a, 120, 40);
    let doing = "    Going on   waiting on 1 background shell · Running the unit tests";
    assert!(text.contains(doing), "{text}");
    assert!(!text.contains("Read from"), "{text}");
    // Nothing of its own to answer with.
    assert!(!text.contains("tab agree") && !text.contains("I'd say    "));
    for key in [KeyCode::Tab, KeyCode::Enter, KeyCode::Char('1')] {
        a.status = None;
        assert_eq!(later(&mut a, key), Action::None);
        assert_eq!(said(&a), NOTHING, "{key:?}");
    }
    assert!(a.assistant.on_page());
    assert_eq!(a.held_due(Instant::now(), true), []);
    for go in [KeyCode::Right, KeyCode::Char('o')] {
        let act = press(&mut a, go);
        assert!(matches!(&act, Action::Attach(s) if s.info.name == "device tests"));
    }
    a.help = true;
    assert!(screen(&a, 120, 40).contains("x to dismiss a to-do"));
}

#[test]
fn x_dismisses_a_to_do_and_u_takes_it_back() {
    let mut a = paged(shop());
    at(&mut a, "Send feedback on the cart mock");
    assert_eq!(ch(&mut a, 'x'), Action::None);
    let lines = lines_of(&a, 120, 40);
    let row = &lines[row_with(&lines, "❯ Send feedback on the cart mock")];
    assert!(
        row.ends_with("  dismissed · sends in 5s · u take it back"),
        "{row}"
    );
    assert!(!bold_at(&a, "Send feedback"));
    row_with(&lines, " acme/shop-app · 2 decisions · 2 to do");
    assert!(footer(&a).contains("u take back"), "{}", footer(&a));
    assert!(!footer(&a).contains("x dismiss"), "{}", footer(&a));
    ch(&mut a, 'u');
    assert_eq!(
        a.held_due(Instant::now() + Duration::from_secs(60), false),
        []
    );
    row_with(
        &lines_of(&a, 120, 40),
        " acme/shop-app · 2 decisions · 3 to do",
    );
    // For good this time: its line stays, and says when.
    ch(&mut a, 'x');
    let out = a.held_due(Instant::now() + Duration::from_secs(6), false);
    assert_eq!(sent(&out), ["mock review"]);
    let lines = lines_of(&a, 120, 40);
    let row = &lines[row_with(&lines, "❯ Send feedback on the cart mock")];
    let when = crate::fleet::view::assistant::clock(NOW);
    assert!(row.ends_with(&format!("  dismissed {when}")), "{row}");
    // Refused: it is there again.
    a.change_failed(&sid(&a, "mock review"));
    let lines = lines_of(&a, 120, 40);
    let row = &lines[row_with(&lines, "❯ Send feedback on the cart mock")];
    assert!(row.ends_with("mock review · 40m"), "{row}");
    row_with(&lines, " acme/shop-app · 2 decisions · 3 to do");
    // Taken: the fleet lists it no more, and its line stays.
    ch(&mut a, 'x');
    a.held_due(Instant::now() + Duration::from_secs(6), false);
    let snap = a.snap.clone();
    a.set_snapshot(snap);
    let lines = lines_of(&a, 120, 40);
    let row = &lines[row_with(&lines, "❯ Send feedback on the cart mock")];
    assert!(row.ends_with(&format!("  dismissed {when}")), "{row}");
}

#[test]
fn enter_on_a_dismissed_to_do_goes_to_the_next_project() {
    let mut a = only(&[("device tests", flag("Plug in your iPhone", HOUR))]);
    let mut other = ask(2, "two", "B?");
    other["project"] = json!("acme/trip-planner");
    load(&mut a, overview(vec![other], vec![], vec![]), vec![]);
    let mut a = paged(a);
    at(&mut a, "Plug in your iPhone");
    let next = "enter next project: acme/trip-planner";
    assert!(!footer(&a).contains(next), "{}", footer(&a));
    later(&mut a, KeyCode::Enter);
    assert_eq!(said(&a), NOTHING);
    ch(&mut a, 'x');
    a.status = None;
    assert!(footer(&a).starts_with(next), "{}", footer(&a));
    later(&mut a, KeyCode::Tab);
    assert_ne!(said(&a), NOTHING);
    later(&mut a, KeyCode::Enter);
    row_with(&lines_of(&a, 120, 40), " acme/trip-planner · 1 decision");
    assert_eq!(sent(&a.held_due(Instant::now(), false)), ["device tests"]);
}

#[test]
fn u_takes_back_the_newest_of_answers_and_to_dos() {
    let mut a = paged(shop());
    let t = Instant::now() + Duration::from_secs(1);
    ch(&mut a, ' ');
    type_text(&mut a, "Short");
    a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), t);
    at(&mut a, "Plug in your iPhone");
    let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
    a.handle_key(x, t + Duration::from_secs(1));
    ch(&mut a, 'u');
    let out = a.held_due(t, true);
    assert_eq!(out, [answer(1, "Short")], "the to-do is back");
}

#[test]
fn leaving_the_page_sends_a_dismissal_once() {
    let ways: [fn(&mut App); 3] = [
        |a| {
            press(a, KeyCode::Left);
        },
        ctrl_n,
        ctrl_s,
    ];
    for (n, leave) in ways.into_iter().enumerate() {
        let mut a = paged(shop());
        at(&mut a, "Plug in your iPhone");
        ch(&mut a, 'x');
        assert_eq!(a.held_due(Instant::now(), false), [], "{n}");
        leave(&mut a);
        let out = a.held_due(Instant::now(), false);
        assert_eq!(sent(&out), ["device tests"], "{n}");
        assert_eq!(a.held_due(Instant::now(), true), [], "{n}: once");
    }
}

#[test]
fn x_on_a_decision_does_what_it_did() {
    let mut a = paged(shop());
    assert_eq!(ch(&mut a, 'x'), Action::AssistantDismiss(1));
    assert_eq!(a.held_due(Instant::now(), true), []);
}

#[test]
fn space_on_a_to_do_writes_to_its_session() {
    let mut a = paged(shop());
    at(&mut a, "Plug in your iPhone");
    ch(&mut a, ' ');
    type_text(&mut a, "It is in now");
    let lines = lines_of(&a, 120, 40);
    let row = row_with(&lines, "❯ Plug in your iPhone");
    assert!(
        lines[row + 1..row + 5]
            .iter()
            .any(|l| l.contains("It is in now")),
        "{lines:#?}"
    );
    assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("you said \"It is in now\" · sends in"),
        "{text}"
    );
    // Back where they were written, then for good.
    ch(&mut a, 'u');
    assert_eq!(a.assistant.reply_text(), "It is in now");
    row_with(&lines_of(&a, 120, 40), "❯ Plug in your iPhone");
    later(&mut a, KeyCode::Enter);
    let out = held_out(&mut a);
    assert!(
        matches!(&out[..], [Action::AssistantSay { session_id, text, .. }]
            if *session_id == sid(&a, "device tests") && text == "It is in now"),
        "{out:?}"
    );
}

#[test]
fn a_flag_that_is_settled_leaves_the_page() {
    let mut a = paged(shop());
    at(&mut a, "Send feedback on the cart mock");
    let phone = flag("Plug in your iPhone", 7 * HOUR);
    let key = flag("Add the APNs key to Bitwarden", 2 * HOUR);
    set_flags(
        &mut a,
        &[("device tests", phone), ("push setup", key.clone())],
    );
    let lines = lines_of(&a, 120, 40);
    assert!(!lines.join("\n").contains("Send feedback"), "{lines:#?}");
    // The next one has the cursor, and a key meant for the other does nothing.
    row_with(&lines, "❯ Add the APNs key to Bitwarden");
    ch(&mut a, 'x');
    assert_eq!(a.held_due(Instant::now(), true), []);
    // One that comes goes last.
    let photo = flag("Pick a photo", 0);
    set_flags(&mut a, &[("map tiles", photo), ("push setup", key)]);
    let lines = lines_of(&a, 120, 40);
    assert!(row_with(&lines, "Pick a photo") > row_with(&lines, "Add the APNs"));
}

#[test]
fn words_for_a_settled_to_do_stay_with_its_session() {
    let mut a = paged(shop());
    at(&mut a, "Plug in your iPhone");
    ch(&mut a, ' ');
    type_text(&mut a, "It is ");
    set_flags(&mut a, &[]);
    type_text(&mut a, "in");
    assert_eq!(a.assistant.reply_text(), "It is in");
    row_with(&lines_of(&a, 120, 40), "❯   device tests");
}

#[test]
fn a_to_do_is_in_sight_on_any_screen() {
    let names: Vec<String> = shop()
        .snap
        .sessions
        .iter()
        .map(|s| s.info.name.clone())
        .collect();
    let what: Vec<String> = (0..names.len())
        .map(|n| format!("Do thing {n:02}"))
        .collect();
    let flags: Vec<(&str, NeedsYou)> = names
        .iter()
        .zip(&what)
        .map(|(n, w)| (n.as_str(), flag(w, HOUR)))
        .collect();
    for (w, h) in [
        (120, 40),
        (120, 24),
        (80, 24),
        (80, 14),
        (40, 10),
        (200, 50),
    ] {
        for bare in [false, true] {
            let mut a = shop();
            if bare {
                load(&mut a, overview(vec![], vec![], vec![]), vec![]);
            }
            set_flags(&mut a, &flags);
            a.width = w;
            let mut a = paged(a);
            press(&mut a, KeyCode::Home);
            for t in &what {
                let text = screen(&a, w, h);
                assert!(text.contains(&format!("❯ {t}")), "{w}x{h} {t}: {text}");
                press(&mut a, KeyCode::Down);
            }
        }
    }
}

#[test]
fn a_flag_makes_where_it_stands_old() {
    let mut a = shop();
    let ov = a.assistant.overview.clone().unwrap();
    let mut row = project("default", SHOP, "safe", "normal", figures(json!({})));
    row.overall = Some("The cart is built and waits for its tiles.".into());
    row.summary_at = Some(NOW - 60 * 60_000);
    load(&mut a, ov, vec![row]);
    let mut a = paged(a);
    let dated = |a: &App| screen(a, 120, 40).contains("as of ");
    assert!(dated(&a), "one was raised 40 minutes ago");
    set_flags(&mut a, &[("map tiles", flag("Pay", 2 * HOUR))]);
    assert!(!dated(&a));
}

#[test]
fn an_answered_session_with_a_flag_is_working_again() {
    let mut a = shop();
    let mut snap = a.snap.clone();
    let s = snap.sessions.iter_mut();
    for s in s.filter(|s| s.info.name == "checkout-copy") {
        s.info.needs_you = Some(flag("Pick up the keys", HOUR));
        s.info.state = SessionState::Working;
        s.info.needs = None;
    }
    a.set_snapshot(snap);
    let mut a = paged(a);
    give(&mut a, "Short");
    held_out(&mut a);
    a.assistant_sent(1, Instant::now());
    let text = screen(&a, 120, 40);
    assert!(text.contains(" · working again"), "{text}");
}

#[test]
fn a_wide_first_screen_has_the_to_dos_beside_it() {
    let text = screen(&shop(), 200, 40);
    assert!(text.contains(" to do · 7h"), "{text}");
    let a = only(&[("mock review", shell_flag("Send feedback", HOUR))]);
    let text = screen(&a, 200, 40);
    assert!(text.contains(" to do · 1h"), "{text}");
}

#[test]
fn the_printed_report_lists_to_dos_under_needs_you() {
    use crate::fleet::view::assistant::report;
    let a = shop();
    let ov = a.assistant.overview.clone().unwrap();
    let text = report(ov, vec![], &a.snap, NOW);
    let lines: Vec<&str> = text.lines().take(6).collect();
    assert_eq!(
        lines[..4],
        [
            "Needs you",
            "  acme/shop-app · device tests   Plug in your iPhone · still working  to do  7h",
            "  acme/shop-app · mock review    Send feedback on the cart mock  to do  40m",
            "  acme/shop-app · push setup     Add the APNs key to Bitwarden  to do  2h",
        ]
    );
    assert!(lines[4].starts_with("  acme/shop-app · checkout-copy  "));
    let text = report(overview(vec![], vec![], vec![]), vec![], &a.snap, NOW);
    assert!(!text.contains("nothing needs you"), "{text}");
}

/// A session whose job was put off has its line under Your jobs, and a to-do beside that; no third one.
#[test]
fn a_job_put_off_and_a_to_do_are_all_a_session_has() {
    use super::dialog::{page_with, samples};
    for flagged in [false, true] {
        let mut a = page_with(samples("needs_you", &[4]), samples("jobs", &[11]), vec![]);
        let mut snap = a.snap.clone();
        let job = snap.sessions.last_mut().unwrap();
        job.info.state = SessionState::Blocked;
        job.info.needs_you = flagged.then(|| flag("Plug in the test iPad", HOUR));
        a.set_snapshot(snap);
        let s = screen(&a, 120, 40);
        assert!(s.contains("Your jobs  1 ▸  Store data form"), "{s}");
        assert_eq!(s.contains("Plug in the test iPad"), flagged, "{s}");
        assert!(!s.contains("Other sessions"), "{s}");
    }
}
