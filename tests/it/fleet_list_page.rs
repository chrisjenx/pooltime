//! The page of an assistant's list in the built `pooltime view`, against the in-process fleet
//! server: the owner answers, asks and wishes without opening the chat, and the assistant gets it, or
//! the session that asked.

use pooltime::fleet::proto::{
    capability, Asked, Command, CommandResult, MachineReport, PermissionPrompt, ProfileInfo,
    PromptField, QueuedCommand, SessionInfo, SessionState, SessionStatus, SESSION_HEADER,
};
use pooltime::fleet::server::auth::{CodeTrust, Role, JOIN_TTL};
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use super::fleet_server::{machine, start_in, Fleet};
use super::view_ends::View;

/// What tool `name` of the list says to the assistant, session `a1` of the machine with `token`.
pub(super) async fn tool(f: &Fleet, token: &str, name: &str, args: Value) -> String {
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

/// The machine with `token`: it says what its sessions ask, takes the answers, and tells of each.
async fn machine_of(
    f: &Fleet,
    token: &str,
    report: &MachineReport,
    told: std::sync::Arc<std::sync::Mutex<Vec<Command>>>,
) {
    let mut report = report.clone();
    let question = |text: &str, several, options: &[&str]| pooltime_plugin::Question {
        question: text.into(),
        header: None,
        multi_select: several,
        options: (options.iter())
            .map(|l| pooltime_plugin::QuestionOption {
                label: (*l).into(),
                description: None,
                preview: None,
            })
            .collect(),
    };
    loop {
        let at = "/fleet/v1/commands?wait=5";
        let got = f.req("GET", at, Some(token), None).await;
        let all: Vec<QueuedCommand> = got.json().await.unwrap_or_default();
        for q in all {
            let mut r = CommandResult {
                ok: true,
                ..Default::default()
            };
            match &q.command {
                Command::Peek { session_id, .. } => {
                    r.peek = Some(pooltime_plugin::Peek {
                        session_id: session_id.clone(),
                        question: (session_id == "s2").then(|| pooltime_plugin::OpenQuestion {
                            tool_use_id: "toolu_1".into(),
                            questions: vec![
                                question("Which go into the note?", true, &["Mails", "Totals"]),
                                question("Which colour?", false, &["Red", "Green"]),
                            ],
                            at: None,
                        }),
                        ..Default::default()
                    });
                }
                Command::Prompts { .. } => {
                    r.prompts = Some(vec![PermissionPrompt {
                        id: "p-1".into(),
                        digest: "d-1".into(),
                        tool: "Bash".into(),
                        input: vec![PromptField {
                            name: "command".into(),
                            text: "npm install sharp".into(),
                            length: 17,
                            lines: 1,
                            ..Default::default()
                        }],
                        allowable: true,
                        ..Default::default()
                    }]);
                }
                c @ (Command::Answer { .. } | Command::AnswerPrompt { .. }) => {
                    told.lock().unwrap().push(c.clone());
                    let id = match c {
                        Command::Answer { session_id, .. } => session_id,
                        Command::AnswerPrompt { session_id, .. } => session_id,
                        _ => unreachable!(),
                    };
                    let its = report.sessions.iter_mut().find(|s| s.session_id == *id);
                    let its = its.unwrap();
                    (its.state, its.status) = (SessionState::Working, Some(SessionStatus::Busy));
                    (its.waiting_for, its.asked) = (None, None);
                    (its.dialog, its.dialog_hook) = (None, None);
                    its.prompt_hooks.clear();
                }
                _ => {}
            }
            let at = format!("/fleet/v1/commands/{}/result", q.id);
            let r = serde_json::to_value(&r).unwrap();
            f.req("POST", &at, Some(token), Some(r)).await;
            f.report(token, &report).await;
        }
    }
}

/// A dialog's questions one by one, several choices among them, and a permission prompt: each answer
/// reaches the session that asked, once, with what was shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_other_sessions_wait_for_is_answered_on_the_page() {
    let f = start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        stale_after: std::time::Duration::from_secs(3600),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let mut report = the_assistants_machine();
    report.capabilities = [
        "peek",
        "reply",
        "dialog_answers",
        capability::SHOWN_ANSWERS,
        capability::PROMPT_ANSWERS,
    ]
    .map(str::to_owned)
    .to_vec();
    let waits = |id: &str, name: &str| SessionInfo {
        session_id: id.into(),
        name: name.into(),
        profile: Some("claude".into()),
        project: "acme/shop".into(),
        state: SessionState::Blocked,
        status: Some(SessionStatus::Waiting),
        started_at: Some(1),
        ..SessionInfo::default()
    };
    report.sessions.extend([
        SessionInfo {
            waiting_for: Some("input needed".into()),
            dialog: Some("toolu_1".into()),
            dialog_hook: Some("toolu_1".into()),
            asked: Some(Asked {
                text: "Which go into the note?".into(),
                more: 1,
            }),
            ..waits("s2", "Shop: release")
        },
        SessionInfo {
            waiting_for: Some("permission prompt".into()),
            prompt_hooks: vec!["p-1".into()],
            started_at: Some(2),
            ..waits("s3", "Shop: images")
        },
    ]);
    f.report(&m, &report).await;
    let v = f.join(Role::View, "owner").await;
    a_list(&f, &v).await;
    let told = std::sync::Arc::default();
    let serve = machine_of(&f, &m, &report, std::sync::Arc::clone(&told));
    let owner = async {
        let mut view = the_page(&f, "2 to answer").await;
        view.shows("1 of 2").await;
        view.shows("Mails").await;
        let a_while = || tokio::time::sleep(std::time::Duration::from_secs(2));
        a_while().await;
        view.keys(b"1");
        view.shows("enter to answer: 1").await;
        view.keys(b"2");
        view.shows("enter to answer: 1 and 2").await;
        view.keys(b"\r");
        view.shows("2 of 2").await;
        a_while().await;
        view.keys(b"2");
        view.shows("enter to answer: Green").await;
        view.keys(b"\r");
        view.shows("npm install sharp").await;
        crate::support::until(
            "the first answer, which waits for nothing",
            std::time::Duration::from_secs(4),
            std::time::Duration::from_millis(50),
            async || (told.lock().unwrap().len() == 1).then_some(()),
        )
        .await;
        a_while().await;
        // The cursor is still on the answer: first to the prompt, then to its choice.
        view.keys(b"\x1b[B");
        view.shows("↓ to choose").await;
        view.keys(b"\x1b[B");
        view.shows("enter to allow once").await;
        view.keys(b"\r");
        view.shows("images wants to run a command  allowed").await;
        crate::support::until(
            "both answers",
            std::time::Duration::from_secs(20),
            std::time::Duration::from_millis(100),
            async || (told.lock().unwrap().len() == 2).then_some(()),
        )
        .await;
        // Nothing goes twice, also not as the view ends.
        a_while().await;
        view.keys(&[0x1a]);
        a_while().await;
    };
    tokio::select! {
        () = serve => unreachable!(),
        () = owner => {}
    }
    let told = told.lock().unwrap();
    assert_eq!(told.len(), 2, "{told:?}");
    for c in told.iter() {
        match c {
            Command::Answer {
                session_id,
                dialog,
                answers,
                shown,
                send_id,
                ..
            } => {
                assert_eq!((session_id.as_str(), dialog.as_str()), ("s2", "toolu_1"));
                assert_eq!(answers[0].picked, ["Mails", "Totals"]);
                assert_eq!(answers[1].picked, ["Green"]);
                assert_eq!(shown.as_ref().unwrap().len(), 2);
                assert!(send_id.is_some());
            }
            Command::AnswerPrompt {
                session_id,
                prompt,
                digest,
                ..
            } => {
                let its = (session_id.as_str(), prompt.as_str(), digest.as_str());
                assert_eq!(its, ("s3", "p-1", "d-1"));
            }
            other => panic!("{other:?}"),
        }
    }
}

/// `mini` with the assistant's session on it.
pub(super) fn the_assistants_machine() -> MachineReport {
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
    report
}

/// The list of that assistant, made by the view with token `v`: its path.
pub(super) async fn a_list(f: &Fleet, v: &str) -> String {
    let lists = "/fleet/v1/lists";
    let new = json!({"profile": "claude", "project": "acme/shop", "title": "shop"});
    let made = f.req("POST", lists, Some(v), Some(new)).await;
    let made: Value = made.json().await.unwrap();
    let list = format!("{lists}/{}", made["id"].as_str().unwrap());
    let set = json!({"assistant": "a1", "running": "on"});
    assert_eq!(f.req("POST", &list, Some(v), Some(set)).await.status(), 200);
    list
}

/// The built view, joined to `f`.
pub(super) async fn the_view(f: &Fleet) -> View {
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
    View::start_by(cmd, home, &f.base)
}

/// The built view with the assistant's page open, which shows `shows`.
pub(super) async fn the_page(f: &Fleet, shows: &str) -> View {
    let mut view = the_view(f).await;
    view.shows("Shop: assistant").await;
    let mut now = String::new();
    for _ in 0..120 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        view.read();
        now = view.screen.screen().contents();
        if now.contains(shows) {
            return view;
        }
        // Its row goes to the top once the view knows of the list, so look where it and the cursor are.
        let row = now.lines().position(|l| l.contains("Shop: assistant"));
        let cursor = now.lines().position(|l| l.starts_with('❯'));
        let (Some(row), Some(cursor)) = (row, cursor) else {
            continue;
        };
        match cursor.cmp(&row) {
            std::cmp::Ordering::Less => view.keys(b"\x1b[B"),
            std::cmp::Ordering::Greater => view.keys(b"\x1b[A"),
            std::cmp::Ordering::Equal => {
                // Until it knows, this tries to open the session, which no machine here has.
                view.keys(b"\r");
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            }
        }
    }
    panic!("the page never showed {shows:?}:\n{now}");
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
    f.report(&m, &the_assistants_machine()).await;

    let v = f.join(Role::View, "owner").await;
    let list = a_list(&f, &v).await;
    let ask = json!({"text": "Show the old price?", "kind": "look", "areas": {},
        "options": [{"label": "Yes"}, {"label": "Only in the sale"}]});
    tool(&f, &m, "list_ask", ask).await;

    let mut view = the_page(&f, "1 to answer").await;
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

    // `←` leads from the page to the sessions, and `enter` back to it.
    view.keys(b"\x1b[D");
    view.shows("describe a task").await;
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

/// The page stays open all the time: an answered question says that the assistant hasn't read the answer
/// yet, also after the page was left, and goes by itself once it has. Their own words then stand where
/// other words for the assistant do until they are sorted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answered_question_leaves_the_page_once_the_assistant_has_read_the_answer() {
    let f = start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        stale_after: std::time::Duration::from_secs(3600),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    f.report(&m, &the_assistants_machine()).await;
    let v = f.join(Role::View, "owner").await;
    a_list(&f, &v).await;
    let request = json!({"title": "Sale price", "words": "show the sale price",
        "own": "seen in the shop"});
    tool(&f, &m, "list_add", request).await;
    for (text, request) in [
        ("Show the old price?", Some("R1")),
        ("Release on a Friday?", None),
        ("Which colour for the banner?", None),
    ] {
        let mut ask = json!({"text": text, "kind": "look", "areas": {},
            "options": [{"label": "Yes, do it"}, {"label": "Better not"}]});
        if let Some(r) = request {
            ask["request"] = json!(r);
        }
        tool(&f, &m, "list_ask", ask).await;
    }

    let a_while = || tokio::time::sleep(std::time::Duration::from_secs(2));
    let mut view = the_page(&f, "3 to answer").await;
    for (left, key) in [("2 to answer", b"1"), ("1 to answer", b"2")] {
        a_while().await;
        view.keys(key);
        view.shows("enter to answer: ").await;
        view.keys(b"\r");
        view.shows(left).await;
    }
    a_while().await;
    view.keys(b"3");
    view.shows("type your answer, then enter").await;
    view.keys(b"light green");
    view.keys(b"\r");
    view.shows("✓ Which colour for the banner?").await;
    // All three are there, and nobody has read them.
    let waits = |view: &mut View| {
        view.read();
        let screen = view.screen.screen().contents();
        screen.matches("not read yet").count()
    };
    until_it("three that wait", &mut view, |v| waits(v) == 3).await;
    view.keys(b"\x1b");
    view.shows("Shop: assistant").await;
    view.keys(b"\r");
    until_it("they still wait", &mut view, |v| waits(v) == 3).await;

    let shown = tool(&f, &m, "list_show", json!({})).await;
    assert!(shown.contains("light green"), "{shown}");
    let gone = |view: &mut View| {
        view.read();
        let screen = view.screen.screen().contents();
        ![
            "Show the old price?",
            "Release on a Friday?",
            "✓ Which colour",
        ]
        .iter()
        .any(|q| screen.contains(q))
    };
    until_it("they leave by themselves", &mut view, gone).await;
    view.shows("being sorted").await;
    view.shows("light green").await;
    let sort =
        json!({"message": "M1", "requests": [{"title": "Banner colour", "words": "light green"}]});
    tool(&f, &m, "list_sort", sort).await;
    until_it("only the request is left of it", &mut view, |v| {
        v.read();
        let screen = v.screen.screen().contents();
        !screen.contains("light green") && screen.contains("Banner colour")
    })
    .await;
    view.keys(&[0x1a]);
}

/// Wait until `is` of the `view`, without a key.
pub(super) async fn until_it(what: &str, view: &mut View, mut is: impl FnMut(&mut View) -> bool) {
    let most = std::time::Duration::from_secs(30);
    let end = std::time::Instant::now() + most;
    while !is(view) {
        let screen = view.screen.screen().contents();
        assert!(std::time::Instant::now() < end, "never: {what}\n{screen}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}
