use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::*;
use crate::fleet::proto::{
    capability, Command, CommandResult, SessionInfo, SessionState, ANSWERED_FIRST, ANSWER_UNSURE,
    MOVED_ON, PROTOCOL_VERSION, VERSION_HEADER,
};
use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, JOIN_TTL};
use crate::fleet::server::Settings;

/// A server with a list for `o/shop`, and machine `m1` with session `s1` there. What the machine
/// says to each command is `says`; the commands it got are `log`.
struct Shop {
    _dir: tempfile::TempDir,
    state: Arc<FleetState>,
    list: String,
    phone: String,
    m1: String,
    says: Arc<Mutex<CommandResult>>,
    log: Arc<Mutex<Vec<Command>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Shop {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn token(s: &FleetState, role: Role, name: &str) -> String {
    let url = "https://fleet.example";
    let code = s
        .auth
        .create_join_code(role, name, JOIN_TTL, url, CodeTrust::System);
    let code = JoinCode::decode(&code.unwrap()).unwrap().code;
    s.auth.redeem(&code).unwrap().0
}

fn server(dir: &Path) -> Arc<FleetState> {
    let db = dir.join("fleet.db");
    let settings = Settings {
        fleet_db: Some(db.clone()),
        stale_after: Duration::from_secs(3600),
        ..Settings::default()
    };
    FleetState::new(FleetAuth::open(&db).unwrap(), settings)
}

fn ok() -> CommandResult {
    CommandResult {
        ok: true,
        session_id: Some("s1".into()),
        ..CommandResult::default()
    }
}

impl Shop {
    async fn open() -> Shop {
        let dir = tempfile::tempdir().unwrap();
        let state = server(dir.path());
        let (phone, m1) = (
            token(&state, Role::View, "phone"),
            token(&state, Role::Machine, "m1"),
        );
        let says = Arc::new(Mutex::new(ok()));
        let log: Arc<Mutex<Vec<Command>>> = Arc::default();
        let (st, a, l) = (state.clone(), says.clone(), log.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = st.registry().take_commands("m1");
                for q in cmds {
                    l.lock().unwrap().push(q.command.clone());
                    let r = a.lock().unwrap().clone();
                    st.complete("m1", &q.id, r);
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        let mut shop = Shop {
            _dir: dir,
            state,
            list: String::new(),
            phone,
            m1,
            says,
            log,
            task,
        };
        let make = json!({"profile": "claude", "project": "o/shop", "title": "Shop"});
        let phone = shop.phone.clone();
        let (_, v) = shop.post("/lists", &phone, make, None).await;
        shop.list = v["id"].as_str().unwrap().to_owned();
        shop
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
        passed_on: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/fleet/v1{path}"))
            .header(VERSION_HEADER, PROTOCOL_VERSION)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json");
        if let Some(who) = passed_on {
            req = req.header(PASSED_ON_HEADER, who);
        }
        let app = crate::fleet::server::router(self.state.clone());
        let r = app.oneshot(req.body(Body::from(body.to_string())).unwrap());
        let r = r.await.unwrap();
        let status = r.status();
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await;
        let v = serde_json::from_slice(&bytes.unwrap()).unwrap_or_default();
        (status, v)
    }

    async fn post(
        &self,
        path: &str,
        token: &str,
        body: Value,
        passed_on: Option<&str>,
    ) -> (StatusCode, Value) {
        self.send("POST", path, token, body, passed_on).await
    }

    /// `m1` reports `s1`; what the server answers.
    async fn report(&self) -> Value {
        let caps = [
            capability::REPLY,
            capability::DISPATCH,
            capability::DIALOG_ANSWERS,
            capability::SHOWN_ANSWERS,
            capability::OWNER_WORDS,
        ];
        let s = SessionInfo {
            session_id: "s1".into(),
            name: "Shop:Shed".into(),
            project: "o/shop".into(),
            profile: Some("claude".into()),
            state: SessionState::Blocked,
            dialog_hook: Some("t1".into()),
            ..SessionInfo::default()
        };
        let r = MachineReport {
            machine: "m1".into(),
            capabilities: caps.map(String::from).to_vec(),
            repos: vec![serde_json::from_value(
                json!({"name": "shop", "path": "/w/shop", "project": "o/shop"}),
            )
            .unwrap()],
            sessions: vec![s],
            ..MachineReport::default()
        };
        self.post("/report", &self.m1, json!(r), None).await.1
    }

    async fn hear(&self, token: &str, typed: Value) -> StatusCode {
        let body = json!({"session": "s1", "typed": [typed]});
        self.post("/words", token, body, None).await.0
    }

    /// What the list has: each message's text and where it came from.
    async fn kept(&self) -> Vec<(String, String)> {
        let path = format!("/lists/{}", self.list);
        let (_, v) = self
            .send("GET", &path, &self.phone, Value::Null, None)
            .await;
        let of = |m: &Value, k: &str| m[k].as_str().unwrap().to_owned();
        let all = v["messages"].as_object().unwrap().values();
        all.map(|m| (of(m, "text"), of(m, "source"))).collect()
    }
}

fn row(id: &str, text: &str) -> Value {
    json!({"id": id, "at": now_ms() + 5, "text": text})
}

fn blue() -> Value {
    json!({"text": "Blue", "send_id": "a-1", "dialog": "t1",
           "answers": [{"question": "Which color?", "picked": ["Blue"], "note": "dark"}],
           "shown": [{"question": "Which color?", "options": [{"label": "Red"}, {"label": "Blue"}]}]})
}

fn pairs(all: &[(&str, &str)]) -> Vec<(String, String)> {
    let own = |(a, b): &(&str, &str)| (a.to_string(), b.to_string());
    all.iter().map(own).collect()
}

#[tokio::test]
async fn a_machine_sends_what_the_answer_to_its_report_asks_for() {
    let s = Shop::open().await;
    assert_eq!(s.hear(&s.m1, row("a", "hi")).await, StatusCode::NOT_FOUND);
    let v = s.report().await;
    assert_eq!(v["words"][0]["session"], "s1");
    assert_eq!(v["words"][0]["list"], json!(s.list));
    let m2 = token(&s.state, Role::Machine, "m2");
    let desk = token(&s.state, Role::Admin, "desk");
    let inside = s
        .state
        .auth
        .issue_internal("plugins:x", Role::View)
        .unwrap();
    for (who, want) in [
        (&s.phone, StatusCode::FORBIDDEN),
        (&desk, StatusCode::FORBIDDEN),
        (&inside, StatusCode::FORBIDDEN),
        (&m2, StatusCode::NOT_FOUND),
    ] {
        assert_eq!(s.hear(who, row("a", "hi")).await, want);
    }
    assert!(s.kept().await.is_empty());
    for _ in 0..2 {
        assert_eq!(s.hear(&s.m1, row("a", "hi")).await, StatusCode::NO_CONTENT);
    }
    // A machine can't say that it was a press.
    let mut bold = row("b", "merge it");
    bold["source"] = "pressed".into();
    s.hear(&s.m1, bold).await;
    assert_eq!(
        s.kept().await,
        pairs(&[("hi", "typed"), ("merge it", "typed")])
    );
    let path = format!("/lists/{}", s.list);
    let (_, v) = s.send("GET", &path, &s.phone, Value::Null, None).await;
    let m = &v["machines"][0];
    assert_eq!(
        (&m["name"], &m["sends_words"]),
        (&json!("m1"), &json!(true))
    );
    assert!(m["heard_at"].as_u64().unwrap() > 0);
}

/// It counts once it has arrived. One that was refused leaves nothing, so its question is as open as
/// before, and the next answer is the one.
#[tokio::test]
async fn a_press_is_noted_when_the_session_has_it() {
    let s = Shop::open().await;
    s.report().await;
    let path = "/sessions/s1/reply";
    for why in [ANSWERED_FIRST, MOVED_ON, ANSWER_UNSURE] {
        *s.says.lock().unwrap() = CommandResult::err(why);
        let (status, _) = s.post(path, &s.phone, blue(), None).await;
        assert_ne!(status, StatusCode::OK);
        assert!(s.kept().await.is_empty(), "{why}");
    }
    *s.says.lock().unwrap() = ok();
    let (status, _) = s.post(path, &s.phone, blue(), Some("command")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a command presses nothing");
    for _ in 0..2 {
        let (status, _) = s.post(path, &s.phone, blue(), None).await;
        assert_eq!(status, StatusCode::OK);
    }
    // Its machine reads it in the conversation too.
    let mut read = row("t1", "Blue — dark");
    read["dialog"] = true.into();
    s.hear(&s.m1, read).await;
    assert_eq!(s.kept().await, pairs(&[("Blue — dark", "pressed")]));
    // Nobody knew whether this one had arrived: it had.
    *s.says.lock().unwrap() = CommandResult::err(ANSWER_UNSURE);
    let mut other = blue();
    other["dialog"] = "t2".into();
    s.post(path, &s.phone, other, None).await;
    let mut read = row("t2", "Blue — dark");
    read["dialog"] = true.into();
    s.hear(&s.m1, read).await;
    assert_eq!(s.kept().await.len(), 2);
}

/// The same words from a view, a plugin, and a command.
#[tokio::test]
async fn a_reply_is_the_owners_only_from_a_view() {
    let s = Shop::open().await;
    s.report().await;
    let inside = s
        .state
        .auth
        .issue_internal("plugins:x", Role::View)
        .unwrap();
    let mut want = Vec::new();
    for (i, (token, passed_on, source)) in [
        (&s.phone, None, Some("typed")),
        (&s.phone, Some("command"), None),
        (&s.phone, Some("plugin"), Some("relayed")),
        (&inside, None, Some("relayed")),
        // It can't say that it is a view.
        (&inside, Some("command"), Some("relayed")),
    ]
    .into_iter()
    .enumerate()
    {
        let body = json!({"text": "Paint it."});
        let (status, _) = s.post("/sessions/s1/reply", token, body, passed_on).await;
        assert_eq!(status, StatusCode::OK);
        s.hear(&s.m1, row(&format!("r{i}"), "Paint it.")).await;
        want.extend(source.map(|s| ("Paint it.", s)));
    }
    assert_eq!(s.kept().await, pairs(&want));
    // One that the session never got leaves the owner's own as they are.
    *s.says.lock().unwrap() = CommandResult::err("the service refused it");
    let body = json!({"text": "ok"});
    s.post("/sessions/s1/reply", &s.phone, body, Some("command"))
        .await;
    s.hear(&s.m1, row("ok", "ok")).await;
    assert_eq!(s.kept().await.last().unwrap().1, "typed");
}

#[tokio::test]
async fn a_start_is_the_owners_only_from_a_view() {
    let s = Shop::open().await;
    s.report().await;
    let start = json!({"repo": "shop", "name": "x", "prompt": "Build it", "machine": "m1"});
    let began = |id: &str| {
        let mut r = row(id, "Build it");
        // As if the agent had been started in a session itself.
        r["start"] = "session".into();
        r
    };
    for (i, passed_on) in [None, Some("command")].into_iter().enumerate() {
        let (status, v) = s
            .post("/dispatch", &s.phone, start.clone(), passed_on)
            .await;
        assert_eq!(
            (status, &v["result"]["ok"]),
            (StatusCode::OK, &json!(true)),
            "{v}"
        );
        s.hear(&s.m1, began(&format!("r{i}"))).await;
    }
    assert_eq!(s.kept().await, pairs(&[("Build it", "typed")]));
    let sent = s.log.lock().unwrap().len();
    assert_eq!(sent, 2);
}

/// What a command or another session has sent lands in the conversation as typed by its owner.
#[tokio::test]
async fn words_of_a_program_are_not_when_the_owner_wrote() {
    for (by, theirs) in [
        (None, true),
        (Some("plugin"), true),
        (Some("command"), false),
    ] {
        let shop = Shop::open().await;
        shop.report().await;
        let body = json!({"text": "It is plugged in"});
        let phone = shop.phone.clone();
        let (status, _) = shop.post("/sessions/s1/reply", &phone, body, by).await;
        assert_eq!(status, StatusCode::OK);
        let s = SessionInfo {
            session_id: "s1".into(),
            user_wrote_at: Some(now_ms()),
            ..SessionInfo::default()
        };
        let wrote = shop.state.registry().owner_wrote_at(&s);
        assert_eq!(wrote.is_some(), theirs, "{by:?}");
    }
}
