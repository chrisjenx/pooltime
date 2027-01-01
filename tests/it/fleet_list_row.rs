//! An assistant's row in the built `pooltime view`, which stays open all through, against the
//! in-process fleet server: it says what of its list waits for the owner, and only that.

use std::time::Duration;

use pooltime::fleet::proto::{Asked, SessionInfo, SessionState, SessionStatus};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use super::fleet_list_page::{a_list, the_assistants_machine, the_view, tool};
use super::fleet_server::{start_in, Fleet};
use super::view_ends::View;

const AMBER: vt100::Color = vt100::Color::Rgb(0xff, 0xc1, 0x07);
const DOES: &str = "most of the time is the image step";

/// Wait until the row of the assistant says `says`, in amber or not, with `waiting` at the top.
async fn row(view: &mut View, says: &str, amber: bool, waiting: usize) {
    let top = format!(" {waiting} awaiting input");
    let mut seen = String::new();
    // Twice what it may take, and room for a busy machine.
    for _ in 0..1_000 {
        view.read();
        let screen = view.screen.screen();
        seen = screen.contents();
        let at =
            (screen.rows(0, 120)).position(|r| r.contains("Shop: assistant") && r.contains(says));
        if let Some(y) = at.filter(|_| seen.contains(&top)) {
            let line = screen.rows(0, 120).nth(y).unwrap();
            let x = line[..line.find(says).unwrap()].chars().count();
            let is = |x: usize| {
                let cell = screen.cell(y as u16, x as u16).unwrap();
                cell.fgcolor() == AMBER
            };
            if (is(2), is(x)) == (amber, amber) {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no {says:?} (amber: {amber}, {waiting} waiting) on:\n{seen}");
}

async fn answer(f: &Fleet, list: &str, v: &str, n: usize) {
    let l: Value = f
        .req("GET", list, Some(v), None)
        .await
        .json()
        .await
        .unwrap();
    let mut shown = l["questions"][format!("Q{n}")].clone();
    let not = ["kind", "at", "open", "answered"];
    (shown.as_object_mut().unwrap()).retain(|k, _| !not.contains(&k.as_str()));
    let at = format!("{list}/questions/Q{n}/answer");
    let body = json!({"shown": shown, "picked": 1});
    assert_eq!(f.req("POST", &at, Some(v), Some(body)).await.status(), 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_assistants_row_says_what_of_its_list_waits_for_the_owner() {
    let f = start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        stale_after: Duration::from_secs(3600),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let mut report = the_assistants_machine();
    report.sessions[0].state = SessionState::Done;
    report.sessions[0].detail = Some(DOES.into());
    f.report(&m, &report).await;
    let v = f.join(Role::View, "owner").await;
    let list = a_list(&f, &v).await;
    let mut view = the_view(&f).await;
    row(&mut view, DOES, false, 0).await;

    for n in 1..=2 {
        let ask = json!({"text": format!("May I close issue {n}?"), "kind": "look", "areas": {},
            "options": [{"label": "Yes"}, {"label": "No"}]});
        tool(&f, &m, "list_ask", ask).await;
    }
    // Idle or asleep, at work, or over.
    for (n, state) in [
        SessionState::Done,
        SessionState::Working,
        SessionState::Stopped,
        SessionState::Failed,
        SessionState::Done,
    ]
    .into_iter()
    .enumerate()
    {
        report.sessions[0].state = state;
        // Once the view shows this one's name it has the report.
        let beside = format!("beside {state:?} {n}");
        report.sessions.truncate(1);
        report.sessions.push(SessionInfo {
            session_id: "s1".into(),
            name: beside.clone(),
            profile: Some("claude".into()),
            state: SessionState::Working,
            started_at: Some(1),
            ..SessionInfo::default()
        });
        f.report(&m, &report).await;
        view.shows(&beside).await;
        let over = match state {
            SessionState::Stopped => "stopped · ",
            SessionState::Failed => "failed · ",
            _ => "",
        };
        let says = format!("{over}2 questions · May I close issue 1?");
        row(&mut view, &says, true, 1).await;
    }
    report.sessions.truncate(1);
    f.report(&m, &report).await;
    answer(&f, &list, &v, 1).await;
    row(&mut view, "1 question · May I close issue 2?", true, 1).await;
    answer(&f, &list, &v, 2).await;
    row(&mut view, DOES, false, 0).await;

    // A session that it runs asks something: that one is folded away with the automated ones.
    report.sessions.push(SessionInfo {
        session_id: "s2".into(),
        name: "Shop: release".into(),
        profile: Some("claude".into()),
        project: "acme/shop".into(),
        state: SessionState::Working,
        started_at: Some(1),
        ..SessionInfo::default()
    });
    f.report(&m, &report).await;
    let tag = Some(json!({"automated": true}));
    let at = "/fleet/v1/sessions/s2/automated";
    assert_eq!(f.req("POST", at, Some(&v), tag).await.status(), 200);
    let worker = &mut report.sessions[1];
    worker.state = SessionState::Blocked;
    worker.status = Some(SessionStatus::Waiting);
    worker.waiting_for = Some("input needed".into());
    worker.dialog = Some("toolu_1".into());
    worker.asked = Some(Asked {
        text: "Which go into the note?".into(),
        more: 0,
    });
    f.report(&m, &report).await;
    row(&mut view, "1 question · Which go into the note?", true, 1).await;

    let steps = json!({"why": "a step was missing", "stages": [
        {"name": "asked", "group": "waiting"}, {"name": "building", "group": "moving"},
        {"name": "merged", "group": "done"}]});
    tool(&f, &m, "list_propose", steps).await;
    let both = "1 question · 1 change to approve · Which go into the note?";
    row(&mut view, both, true, 1).await;
    // Its page counts the same.
    view.keys(b"\r");
    view.shows("1 to answer · 1 change").await;
    // The first `esc` closes the question.
    crate::support::until(
        "the sessions",
        Duration::from_secs(30),
        Duration::from_secs(1),
        async || {
            view.read();
            let there = view.screen.screen().contents().contains("describe a task");
            if !there {
                view.keys(b"\x1b");
            }
            there.then_some(())
        },
    )
    .await;

    report.sessions.pop();
    f.report(&m, &report).await;
    row(&mut view, "1 change to approve · other steps", true, 1).await;
}
