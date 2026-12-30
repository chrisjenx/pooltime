//! A plan is answered from the peek box: the one that was on the screen, and no other.

use super::super::app::Action;
use super::super::replies::Ended;
use super::*;
use crate::fleet::proto::{OpenPlan, SessionStatus};

const PLAN: &str = "## Rate limits\n\n1. Add a token bucket in `src/limiter.rs`\n   \
    - one for each key\n2. Answer 429 with `Retry-After`\n3. Test the refill and a burst";

/// The view with the cursor on a session at the plan `id`, its box open.
fn at(id: &str, text: &str) -> App {
    let mut s = sess("mini-2", "limits", SessionState::Blocked, 60, "plans");
    s.info.session_id = "limits".into();
    s.info.needs = Some("approve plan".into());
    s.info.status = Some(SessionStatus::Waiting);
    s.info.waiting_for = Some("permission prompt".into());
    let mut a = App::new(None);
    a.connected = true;
    a.width = 90;
    a.set_snapshot(Snapshot {
        machines: vec![machine("mini-2", "mini-2.local", true)],
        sessions: vec![s],
        ..Snapshot::default()
    });
    plan(&mut a, Some((id, text)));
    a.select(&RowId::Session("limits".into()));
    a.peek = true;
    a
}

/// The session is at another plan now, or none.
fn plan(a: &mut App, now: Option<(&str, &str)>) {
    let mut s = a.snap.clone();
    s.sessions[0].info.plan = now.map(|(id, text)| OpenPlan {
        id: id.into(),
        text: text.into(),
        cut: false,
    });
    if now.is_none() {
        s.sessions[0].info.status = Some(SessionStatus::Busy);
        s.sessions[0].info.waiting_for = None;
    }
    a.set_snapshot(s);
}

fn types(a: &mut App, text: &str) {
    for c in text.chars() {
        key(a, KeyCode::Char(c));
    }
}

fn key(a: &mut App, code: KeyCode) -> Action {
    a.handle_key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now())
}

fn said(a: &App) -> String {
    let said = a.status_now(Instant::now());
    said.map(|s| s.text.clone()).unwrap_or_default()
}

/// What Enter sends, and to which plan.
fn sends(a: &mut App) -> Option<(String, Option<String>)> {
    match key(a, KeyCode::Enter) {
        Action::Reply(_, text, _, plan) => Some((text, plan)),
        Action::None => None,
        x => panic!("{x:?}"),
    }
}

#[test]
fn the_box_shows_the_plan_and_what_enter_does() {
    let mut a = at("p1", PLAN);
    let s = screen(&a, 90, 30);
    for part in [
        "Plan to approve:",
        "1. Add a token bucket",
        "   - one for each key",
        "3. Test the refill and a burst",
        "yes approves it, anything else says what to change",
    ] {
        assert!(s.contains(part), "{part}: {s}");
    }
    assert!(!s.contains("permission prompt can only"), "{s}");
    types(&mut a, "yes");
    assert!(screen(&a, 90, 30).contains("enter to approve the plan"));
    types(&mut a, ", but smaller");
    assert!(screen(&a, 90, 30).contains("enter to send the plan back with this"));
    let to = Some("p1".to_owned());
    assert_eq!(sends(&mut a), Some(("yes, but smaller".into(), to.clone())));
    // Not delivered: back in the box, and it goes to the same plan again.
    a.reply_ended(1, Ended::Back("not sent".into()), Instant::now());
    let s = a.snap.sessions[0].clone();
    assert_eq!(a.reply_sent(&s, "x", &vec![]), 1);
    a.reply_ended(1, Ended::Back("not sent".into()), Instant::now());
    screen(&a, 90, 30);
    assert_eq!(sends(&mut a), Some(("x".into(), to)));
}

#[test]
fn a_yes_goes_to_no_plan_that_came_up_meanwhile() {
    let mut a = at("p1", PLAN);
    screen(&a, 90, 30);
    types(&mut a, "yes");
    plan(&mut a, Some(("p2", "Drop the database")));
    // Not on the screen yet.
    assert_eq!(sends(&mut a), None);
    assert!(said(&a).contains("isn't on the screen"), "{}", said(&a));
    screen(&a, 90, 30);
    assert_eq!(sends(&mut a), None);
    assert!(said(&a).contains("another plan"), "{}", said(&a));
    assert_eq!(a.reply.text, "yes", "it is kept");
    assert_eq!(sends(&mut a), Some(("yes".into(), Some("p2".into()))));
}

/// One that comes back undelivered, after a word was begun for the next plan.
#[test]
fn a_yes_that_comes_back_is_for_its_own_plan() {
    let mut a = at("p1", PLAN);
    screen(&a, 90, 30);
    types(&mut a, "yes");
    let s = a.snap.sessions[0].clone();
    assert!(sends(&mut a).is_some());
    let n = a.reply_sent(&s, "yes", &vec![]);
    plan(&mut a, Some(("p2", "Drop the database")));
    screen(&a, 90, 30);
    types(&mut a, "n");
    key(&mut a, KeyCode::Backspace);
    a.reply_ended(n, Ended::Back("not sent".into()), Instant::now());
    screen(&a, 90, 30);
    assert_eq!(sends(&mut a), None);
    assert!(said(&a).contains("another plan"), "{}", said(&a));
}

#[test]
fn a_yes_to_a_plan_that_is_over_is_no_message_by_accident() {
    let mut a = at("p1", PLAN);
    screen(&a, 90, 30);
    types(&mut a, "yes");
    plan(&mut a, None);
    screen(&a, 90, 30);
    assert_eq!(sends(&mut a), None);
    assert!(said(&a).contains("is over"), "{}", said(&a));
    assert_eq!(sends(&mut a), Some(("yes".into(), None)));
    // And one begun before any plan was there.
    types(&mut a, "yes");
    plan(&mut a, Some(("p2", PLAN)));
    screen(&a, 90, 30);
    assert_eq!(sends(&mut a), None);
}

/// Not after another session's reply either, nor in the version that takes this one's place.
#[test]
fn each_reply_knows_the_plan_it_was_begun_for() {
    let mut a = at("p1", PLAN);
    let mut s = a.snap.clone();
    let mut other = s.sessions[0].clone();
    other.info.session_id = "other".into();
    other.info.name = "other".into();
    other.info.plan = None;
    other.info.waiting_for = Some("input needed".into());
    s.sessions.push(other);
    a.set_snapshot(s);
    screen(&a, 90, 40);
    types(&mut a, "yes");
    a.select(&RowId::Session("other".into()));
    a.reply_follow();
    screen(&a, 90, 40);
    types(&mut a, "hello");
    let kept = a.replies_kept();
    plan(&mut a, None);
    let mut next = App::new(None);
    next.connected = true;
    next.replies_restore(kept);
    next.set_snapshot(a.snap.clone());
    for a in [&mut a, &mut next] {
        a.select(&RowId::Session("limits".into()));
        a.reply_follow();
        a.peek = true;
        screen(a, 90, 40);
        assert_eq!(a.reply.text, "yes");
        assert_eq!(sends(a), None);
        assert!(said(a).contains("is over"), "{}", said(a));
    }
}

#[test]
fn a_plan_that_does_not_fit_says_how_much_is_missing() {
    let long: String = (1..=80).map(|n| format!("{n}. Step\n")).collect();
    let mut a = at("p1", &long);
    let s = screen(&a, 90, 30);
    assert!(
        s.contains("more lines: open the session to read them"),
        "{s}"
    );
    assert!(s.contains("❯ yes approves it"), "{s}");
    // Nothing of it in sight: nothing to say yes to.
    screen(&a, 90, 9);
    types(&mut a, "yes");
    screen(&a, 90, 9);
    assert_eq!(sends(&mut a), None);
    assert!(said(&a).contains("isn't on the screen"), "{}", said(&a));
}

/// Nothing in it reaches the terminal as a control, or turns its text around.
#[test]
fn a_plan_is_shown_as_plain_text() {
    let a = at("p1", "Do\u{202e}it\x1b[2J now");
    let s = screen(&a, 90, 30);
    assert!(s.contains("Doit [2J now"), "{s}");
}

/// A session with a plan that no hook waits beside, as before.
#[test]
fn without_a_hook_the_reply_stays() {
    let mut a = at("p1", PLAN);
    let mut s = a.snap.clone();
    s.sessions[0].info.plan = None;
    a.set_snapshot(s);
    let s = screen(&a, 90, 30);
    assert!(s.contains("can only be answered in the session"), "{s}");
    types(&mut a, "yes");
    assert_eq!(sends(&mut a), None);
    assert_eq!(a.reply.text, "yes");
}
