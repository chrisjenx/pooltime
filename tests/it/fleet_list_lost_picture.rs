//! A question on an assistant's list whose picture goes away after it was asked, as when its worktree
//! is removed.

use std::time::Duration;

use base64::Engine;
use pooltime::fleet::proto::{capability, Command, CommandResult, QueuedCommand};
use pooltime::fleet::server::{auth::Role, Settings};
use serde_json::{json, Value};

use super::fleet_list_page::{a_list, the_assistants_machine, tool};
use super::fleet_server::{start_in, Fleet};

/// The machine with `token` reads the files it is asked for.
async fn reads_files(f: &Fleet, token: &str) {
    loop {
        let got = f
            .req("GET", "/fleet/v1/commands?wait=5", Some(token), None)
            .await;
        for q in got.json::<Vec<QueuedCommand>>().await.unwrap_or_default() {
            let Command::ReadFile { path, .. } = &q.command else {
                continue;
            };
            // As a machine does that finds a file of that name elsewhere.
            if path.ends_with("/other.png") {
                let r = json!({"ok": true, "data": "eA==", "path": "/w/tree/other.png"});
                let at = format!("/fleet/v1/commands/{}/result", q.id);
                f.req("POST", &at, Some(token), Some(r)).await;
                continue;
            }
            let r = match std::fs::read(path) {
                Ok(bytes) => CommandResult {
                    ok: true,
                    data: Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                    ..Default::default()
                },
                Err(_) => CommandResult {
                    error: Some(format!("no file at {path}")),
                    ..Default::default()
                },
            };
            let at = format!("/fleet/v1/commands/{}/result", q.id);
            let r = serde_json::to_value(&r).unwrap();
            f.req("POST", &at, Some(token), Some(r)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_keeps_its_pictures_when_their_files_go() {
    let f = start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        stale_after: Duration::from_secs(3600),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let mut report = the_assistants_machine();
    report.capabilities.push(capability::FILES.into());
    // The session that drew them, which goes with its worktree.
    let mut drew = report.sessions[0].clone();
    (drew.session_id, drew.name) = ("s1".into(), "Shop: colours".into());
    report.sessions.push(drew);
    f.report(&m, &report).await;
    let v = f.join(Role::View, "owner").await;
    let list = a_list(&f, &v).await;

    let tree = tempfile::tempdir().unwrap();
    let file = |n: &str| tree.path().join(n).display().to_string();
    let (gone, kept, never) = (file("gone.png"), file("kept.png"), file("never.png"));
    std::fs::write(&gone, "gone").unwrap();
    std::fs::write(&kept, "kept").unwrap();

    let see = async |n: usize| {
        let at = format!("{list}/questions/Q1/pictures/{n}");
        let r = f.req("GET", &at, Some(&v), None).await;
        let (status, got) = (r.status().as_u16(), r.bytes().await.unwrap());
        (status, String::from_utf8_lossy(&got).into_owned())
    };
    let ok = |text: &str| (200, text.to_owned());
    let all = async {
        let from = |path: &str| json!({"path": path, "session": "s1"});
        let ask = json!({"text": "Is the key made?", "kind": "Setup", "areas": {}, "detail": "Ten minutes.",
            "options": [{"label": "Yes"}, {"label": "Later"}], "run": {"text": "make key", "on": "the mini"},
            "pictures": [from(&gone), from(&kept), from(&never)]});
        let said = tool(&f, &m, "list_ask", ask).await;
        // It is asked all the same, and its assistant learns which one nobody will see.
        assert!(said.starts_with("Q1 is on their list."), "{said}");
        assert!(
            said.contains("CAN'T SEE") && said.contains(&never),
            "{said}"
        );
        assert!(!said.contains(&gone) && !said.contains(&kept), "{said}");

        std::fs::remove_file(&gone).unwrap();
        let l = f.req("GET", &list, Some(&v), None).await;
        let l: Value = l.json().await.unwrap();
        let q = &l["questions"]["Q1"];
        assert_eq!(
            (&q["kind"], &q["detail"], &q["run"]["text"]),
            (&json!("setup"), &json!("Ten minutes."), &json!("make key"))
        );
        assert_eq!(q["pictures"].as_array().unwrap().len(), 3, "{q}");
        assert_eq!(see(1).await, ok("gone"));
        assert_eq!(see(2).await, ok("kept"));
        let (status, why) = see(3).await;
        assert!(status == 404 && why.contains("no file"), "{why}");
        for none in [0, 4] {
            let (status, why) = see(none).await;
            assert!(status == 404 && why.contains("no such picture"), "{why}");
        }

        // A question never changes, and neither does what was shown with it.
        std::fs::write(&kept, "another").unwrap();
        assert_eq!(see(2).await, ok("kept"));

        // The session is removed, and then its machine is away.
        let mut without = report.clone();
        without.sessions.pop();
        f.report(&m, &without).await;
        assert_eq!(see(1).await, ok("gone"));
        let (status, why) = see(3).await;
        assert!(
            status == 404 && why.contains("the session that had it is gone"),
            "{why}"
        );
    };
    tokio::select! {
        () = all => {}
        () = reads_files(&f, &m) => unreachable!(),
    }
    assert_eq!(see(1).await, ok("gone"));
}

/// What `list_ask` says, and what is then shown, where no copy is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_not_copied_is_said_and_nothing_else_is_shown_for_it() {
    let f = start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        stale_after: Duration::from_secs(3600),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let mut report = the_assistants_machine();
    report.capabilities.push(capability::FILES.into());
    // One of a profile of which no text may be kept.
    let mut other = report.sessions[0].clone();
    (other.session_id, other.name) = ("w1".into(), "work".into());
    other.profile = Some("claude-work".into());
    report.sessions.push(other);
    f.report(&m, &report).await;
    // A machine that is up and answers nothing.
    let slow = f.join(Role::Machine, "air").await;
    let mut away = the_assistants_machine();
    away.machine = "air".into();
    away.capabilities.push(capability::FILES.into());
    (away.sessions[0].session_id, away.sessions[0].name) = ("b9".into(), "away".into());
    assert!(f.report(&slow, &away).await.status().is_success());
    let v = f.join(Role::View, "owner").await;
    let list = a_list(&f, &v).await;

    let tree = tempfile::tempdir().unwrap();
    let file = |n: &str| tree.path().join(n).display().to_string();
    let (secret, page, there) = (file("work.png"), file("page.html"), file("away.png"));
    for p in [&secret, &page] {
        std::fs::write(p, "x").unwrap();
    }
    // Asked for by its full path, and its machine found one of that name elsewhere.
    let stray = "/w/tree/elsewhere/other.png".to_owned();

    let all = async {
        let of = |session: &str, path: &str| json!({"path": path, "session": session});
        let ask = json!({"text": "Which?", "kind": "Look", "areas": {},
            "options": [{"label": "A"}, {"label": "B"}],
            "pictures": [of("w1", &secret), of("a1", &page), of("b9", &there), of("a1", &stray)]});
        let said = tool(&f, &m, "list_ask", ask).await;
        assert!(said.starts_with("Q1 is on their list."), "{said}");
        // Each under what is true of it; only what is gone is to be asked anew.
        let under = |path: &str| {
            let at = said.find(path).unwrap_or_else(|| panic!("{path}: {said}"));
            said[..at].rsplit("\n\n").next().unwrap().to_owned()
        };
        assert!(under(&secret).starts_with("Not copied"), "{said}");
        assert!(
            under(&page).starts_with("Only pictures are copied"),
            "{said}"
        );
        assert!(
            under(&there).starts_with("Their machine didn't answer"),
            "{said}"
        );
        assert!(under(&stray).starts_with("YOUR USER CAN'T SEE"), "{said}");

        let at = format!("{list}/questions/Q1/pictures/4");
        let r = f.req("GET", &at, Some(&v), None).await;
        assert_eq!(r.status().as_u16(), 404, "another file of that name");
        std::fs::remove_file(&secret).unwrap();
        let at = format!("{list}/questions/Q1/pictures/1");
        let r = f.req("GET", &at, Some(&v), None).await;
        assert_eq!(r.status().as_u16(), 404, "no copy was made");
    };
    tokio::select! {
        () = all => {}
        () = reads_files(&f, &m) => unreachable!(),
    }
}
