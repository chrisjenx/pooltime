//! The page of an assistant's list in the built `pooltime view`, against the in-process fleet
//! server: the owner answers, asks and wishes without opening the chat, and the assistant gets it.

use pooltime::fleet::proto::{ProfileInfo, SessionInfo, SessionState, SESSION_HEADER};
use pooltime::fleet::server::auth::{CodeTrust, Role, JOIN_TTL};
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use super::fleet_server::{machine, start_in, Fleet};
use super::view_ends::View;

/// What tool `name` of the list says to the assistant, session `a1` of the machine with `token`.
async fn tool(f: &Fleet, token: &str, name: &str, args: Value) -> String {
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": args}});
    let got: Value = f
        .client
        .post(format!("{}/fleet/v1/fleet-mcp/claude", f.base))
        .header(
            pooltime::fleet::proto::VERSION_HEADER,
            pooltime::fleet::proto::PROTOCOL_VERSION.to_string(),
        )
        .header(SESSION_HEADER, "a1")
        .bearer_auth(token)
        .json(&call)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(got["result"]["isError"], true, "{got}");
    got["result"]["content"][0]["text"].as_str().unwrap().into()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owner_answers_and_wishes_on_the_page_and_the_assistant_gets_it() {
    let f = start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        stale_after: std::time::Duration::from_secs(3600),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let mut report = machine("mini", &["shop"], 0);
    report.profiles = vec![ProfileInfo {
        id: "claude".into(),
        ..ProfileInfo::default()
    }];
    report.sessions = vec![SessionInfo {
        session_id: "a1".into(),
        name: "Shop: assistant".into(),
        profile: Some("claude".into()),
        project: "acme/shop".into(),
        state: SessionState::Working,
        ..SessionInfo::default()
    }];
    f.report(&m, &report).await;

    let v = f.join(Role::View, "owner").await;
    let lists = "/fleet/v1/lists";
    let new = json!({"profile": "claude", "project": "acme/shop", "title": "shop"});
    let made: Value = f
        .req("POST", lists, Some(&v), Some(new))
        .await
        .json()
        .await
        .unwrap();
    let list = format!("{lists}/{}", made["id"].as_str().unwrap());
    let set = json!({"assistant": "a1", "running": "on"});
    assert_eq!(
        f.req("POST", &list, Some(&v), Some(set)).await.status(),
        200
    );
    let ask = json!({"text": "Show the old price?", "kind": "look", "areas": {},
        "options": [{"label": "Yes"}, {"label": "Only in the sale"}]});
    tool(&f, &m, "list_ask", ask).await;

    let home = tempfile::tempdir().unwrap();
    let code = f
        .auth
        .auth
        .create_join_code(
            Role::View,
            "desk",
            JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();
    pooltime::fleet::view::client::join(&home.path().join("fleet"), &code)
        .await
        .unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
    // The rig's proxy that leads nowhere is not for the server.
    cmd.env("NO_PROXY", "127.0.0.1");
    let mut view = View::start_by(cmd, home, &f.base);
    view.shows("Shop: assistant").await;
    // Until the view knows of the list this tries to open the session, which no machine here has.
    crate::support::until(
        "the page",
        std::time::Duration::from_secs(60),
        std::time::Duration::from_secs(2),
        async || {
            view.read();
            let there = view.screen.screen().contents().contains("1 to answer");
            if !there {
                view.keys(b"\r");
            }
            there.then_some(())
        },
    )
    .await;
    view.shows("1 to answer").await;
    view.shows("2 Only in the sale").await;
    // Not taken as an answer within 1.5 seconds.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    view.keys(b"2");
    view.shows("enter to answer: Only in the sale").await;
    view.keys(b"\r");
    view.shows("✓ Show the old price?").await;
    view.keys(b"the receipt should show the day");
    view.shows("enter to tell the assistant").await;
    view.keys(b"\r");
    view.shows("being sorted").await;

    // Ending the view sends what may still be held.
    view.keys(&[0x1a]);
    let got = crate::support::until(
        "the answer is on the list",
        std::time::Duration::from_secs(15),
        std::time::Duration::from_millis(100),
        async || {
            let l: Value = f
                .req("GET", &list, Some(&v), None)
                .await
                .json()
                .await
                .unwrap();
            l["questions"]["Q1"]["answer"].is_object().then_some(l)
        },
    )
    .await;
    assert_eq!(got["questions"]["Q1"]["answer"]["picked"], 2, "{got}");
    assert_eq!(got["questions"]["Q1"]["answer"]["source"], "pressed");
    let said: Vec<&Value> = got["messages"].as_object().unwrap().values().collect();
    assert_eq!(said.len(), 1, "{got}");
    assert_eq!(said[0]["text"], "the receipt should show the day");
    let shown = tool(&f, &m, "list_show", json!({})).await;
    assert!(shown.contains("the receipt should show the day"), "{shown}");
    assert!(shown.contains("Only in the sale"), "{shown}");
}
