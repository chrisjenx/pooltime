//! `→` on the page of an assistant's list, in the built `pooltime view` against the in-process fleet
//! server: what is folded opens, and only the next press goes into its session. And `←`, which goes back a
//! step with each press.

use std::time::Duration;

use pooltime::fleet::proto::{Asked, SessionInfo, SessionState, SessionStatus};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use serde_json::json;

use super::fleet_list_page::{a_list, the_assistants_machine, the_page, tool, until_it};
use super::fleet_server::start_in;
use super::view_ends::View;

const DOWN: &[u8] = b"\x1b[B";
const RIGHT: &[u8] = b"\x1b[C";
const LEFT: &[u8] = b"\x1b[D";
const ESC: &[u8] = b"\x1b";

/// Longer than a key that is held down takes to repeat. The screen is read meanwhile: a terminal nobody
/// reads is soon full, and then shows half of it.
async fn a_while(view: &mut View) {
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        view.read();
    }
}

/// The cursor goes down to the row with `what`.
async fn down_to(view: &mut View, what: &str) {
    for _ in 0..30 {
        view.read();
        let all = view.screen.screen().contents();
        if all.lines().any(|l| l.contains('❯') && l.contains(what)) {
            return;
        }
        view.keys(DOWN);
        // Until it has moved: a second key too early would go past the row.
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            view.read();
            if view.screen.screen().contents() != all {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("never at {what}:\n{}", view.screen.screen().contents());
}

/// What the view says when it goes into a session: these have none on a machine.
const WENT_IN: &str = "can't open sessions on mini";

/// It says so, and some seconds later no more: what comes then is of another key.
async fn went_in(view: &mut View) {
    view.shows(WENT_IN).await;
    until_it("that is gone", view, |v| {
        v.read();
        !v.screen.screen().contents().contains(WENT_IN)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_arrow_opens_first_and_goes_in_second() {
    let f = start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        stale_after: Duration::from_secs(3600),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let mut report = the_assistants_machine();
    let one = |id: &str, name: &str| SessionInfo {
        session_id: id.into(),
        name: name.into(),
        profile: Some("claude".into()),
        project: "acme/shop".into(),
        state: SessionState::Working,
        status: Some(SessionStatus::Busy),
        started_at: Some(1),
        ..SessionInfo::default()
    };
    report.sessions.extend([
        SessionInfo {
            state: SessionState::Blocked,
            status: Some(SessionStatus::Waiting),
            waiting_for: Some("input needed".into()),
            asked: Some(Asked {
                text: "Which colour?".into(),
                more: 0,
            }),
            ..one("s2", "Shop: banner")
        },
        one("s3", "Shop: coupons"),
    ]);
    f.report(&m, &report).await;
    let v = f.join(Role::View, "owner").await;
    a_list(&f, &v).await;
    let add = json!({"title": "Coupons add up", "words": "coupons", "own": "seen in the shop"});
    tool(&f, &m, "list_add", add).await;
    let on = json!({"request": "R1", "who": ["s3"]});
    tool(&f, &m, "list_set", on).await;
    let ask = json!({"text": "Close on Sundays?", "areas": {}, "kind": "product",
        "options": [{"label": "Yes"}, {"label": "No"}]});
    tool(&f, &m, "list_ask", ask).await;

    let mut view = the_page(&f, "2 to answer").await;
    a_while(&mut view).await;
    view.keys(ESC);
    view.shows("→ or enter opens it").await;

    // What a session asks.
    view.keys(b"\x1b[5~");
    down_to(&mut view, "Which colour?").await;
    view.keys(RIGHT);
    view.shows("→ opens the session banner").await;
    a_while(&mut view).await;
    view.keys(RIGHT);
    went_in(&mut view).await;
    view.shows("You can answer only in the session").await;

    // A request, with the key held down.
    down_to(&mut view, "Coupons add up").await;
    view.keys(&RIGHT.repeat(20));
    view.shows("→ Open its session, coupons").await;
    a_while(&mut view).await;
    let all = view.screen.screen().contents();
    assert!(
        all.contains("Coupons add up") && !all.contains(WENT_IN),
        "{all}"
    );
    view.keys(RIGHT);
    went_in(&mut view).await;

    // A question that leads to no session, with an answer begun in it.
    a_while(&mut view).await;
    view.keys(ESC);
    a_while(&mut view).await;
    view.keys(b"\x1b[5~");
    down_to(&mut view, "Close on Sundays?").await;
    view.keys(RIGHT);
    view.shows("3 ✎ In my own words").await;
    a_while(&mut view).await;
    view.keys(RIGHT);
    a_while(&mut view).await;
    view.keys(b"3only in winter");
    view.shows("only in winter").await;
    // In words it moves.
    view.keys(b"\x1b[D\x1b[D\x1b[CX");
    view.shows("only in winteXr").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn left_held_down_goes_back_one_step() {
    let f = start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        stale_after: Duration::from_secs(3600),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    f.report(&m, &the_assistants_machine()).await;
    let v = f.join(Role::View, "owner").await;
    a_list(&f, &v).await;
    let ask = json!({"text": "Close on Sundays?", "areas": {}, "kind": "product",
        "options": [{"label": "Yes"}, {"label": "No"}]});
    tool(&f, &m, "list_ask", ask).await;

    let mut view = the_page(&f, "1 to answer").await;
    view.shows("3 ✎ In my own words").await;
    a_while(&mut view).await;
    view.keys(&LEFT.repeat(20));
    view.shows("→ or enter opens it").await;
    a_while(&mut view).await;
    let all = view.screen.screen().contents();
    assert!(
        all.contains("Needs you") && !all.contains("In my own words"),
        "{all}"
    );
    view.keys(LEFT);
    let sessions = |v: &mut View| {
        v.read();
        !v.screen.screen().contents().contains("Needs you")
    };
    until_it("the sessions are back", &mut view, sessions).await;

    // Two taps are two steps, a quick second one as well as a slow one.
    for gap in [0, 100, 300] {
        view.keys(b"\r");
        view.shows("3 ✎ In my own words").await;
        a_while(&mut view).await;
        view.keys(LEFT);
        tokio::time::sleep(Duration::from_millis(gap)).await;
        view.keys(LEFT);
        until_it("two steps back", &mut view, sessions).await;
    }
}
