use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use pooltime_plugin::{Peek, Question, QuestionOption};
use tower::ServiceExt;

use super::*;
use crate::fleet::proto::{
    MachineReport, ProfileInfo, SessionInfo, SessionState, SessionStatus, PROTOCOL_VERSION,
    SESSION_HEADER, VERSION_HEADER,
};
use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
use crate::fleet::server::{router, FleetState, Settings};

const CAN: &[&str] = &[
    capability::PEEK,
    capability::REPLY,
    capability::DIALOG_ANSWERS,
    capability::CLOSE_DIALOGS,
    capability::SHOWN_ANSWERS,
];

/// Session `a1` on `m1` is the assistant of the list for `o/shop`. On `m2`, `w1` of that project has
/// the dialog `t1` open, and so has `x1` of another one. `m2` says `result` to what it is sent.
struct Rig {
    state: Arc<FleetState>,
    id: String,
    m1: String,
    m2: String,
    phone: String,
    result: Arc<Mutex<CommandResult>>,
    sent: Arc<Mutex<Vec<Command>>>,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn session(id: &str, project: &str) -> SessionInfo {
    SessionInfo {
        session_id: id.into(),
        name: format!("Shop: {id}"),
        profile: Some("claude".into()),
        project: project.into(),
        state: SessionState::Working,
        ..SessionInfo::default()
    }
}

fn at_a_dialog(id: &str, project: &str) -> SessionInfo {
    SessionInfo {
        state: SessionState::Blocked,
        needs: Some("answer: Which color?".into()),
        dialog: Some("t1".into()),
        dialog_hook: Some("t1".into()),
        ..session(id, project)
    }
}

fn report(state: &FleetState, machine: &str, caps: &[&str], sessions: Vec<SessionInfo>) {
    let r = MachineReport {
        machine: machine.into(),
        capabilities: caps.iter().map(|c| (*c).into()).collect(),
        profiles: vec![ProfileInfo {
            id: "claude".into(),
            ..ProfileInfo::default()
        }],
        sessions,
        ..MachineReport::default()
    };
    state.registry().report(machine, r, Instant::now());
}

fn color() -> Peek {
    let option = |l: &str| QuestionOption {
        label: l.into(),
        ..QuestionOption::default()
    };
    Peek {
        question: Some(OpenQuestion {
            tool_use_id: "t1".into(),
            questions: vec![Question {
                question: "Which color?".into(),
                header: None,
                multi_select: false,
                options: vec![option("Red"), option("Blue")],
            }],
            at: Some(now_ms()),
        }),
        ..Peek::default()
    }
}

fn said(ok: bool, error: &str) -> CommandResult {
    CommandResult {
        ok,
        error: (!ok).then(|| error.to_owned()),
        ..CommandResult::default()
    }
}

impl Rig {
    async fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("fleet.db");
        let settings = Settings {
            fleet_db: Some(db.clone()),
            stale_after: Duration::from_secs(3600),
            command_wait: Duration::from_secs(20),
            ..Settings::default()
        };
        let state = FleetState::new(FleetAuth::open(&db).unwrap(), settings);
        let token = |role, name: &str| {
            let url = "https://fleet.example";
            let code = (state.auth)
                .create_join_code(role, name, JOIN_TTL, url, CodeTrust::System)
                .unwrap();
            let code = JoinCode::decode(&code).unwrap().code;
            state.auth.redeem(&code).unwrap().0
        };
        let (m1, m2) = (token(Role::Machine, "m1"), token(Role::Machine, "m2"));
        let phone = token(Role::View, "phone");
        report(&state, "m1", CAN, vec![session("a1", "o/shop")]);
        let two = vec![at_a_dialog("w1", "o/shop"), at_a_dialog("x1", "o/other")];
        report(&state, "m2", CAN, two);
        let result = Arc::new(Mutex::new(said(true, "")));
        let sent: Arc<Mutex<Vec<Command>>> = Arc::default();
        let task = tokio::spawn({
            let (state, result, sent) = (state.clone(), result.clone(), sent.clone());
            async move {
                loop {
                    let cmds = state.registry().take_commands("m2");
                    for q in cmds {
                        let r = match &q.command {
                            Command::Peek { .. } => CommandResult {
                                peek: Some(color()),
                                ..said(true, "")
                            },
                            c => {
                                sent.lock().unwrap().push(c.clone());
                                result.lock().unwrap().clone()
                            }
                        };
                        state.complete("m2", &q.id, r);
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        });
        let mut rig = Rig {
            state,
            id: String::new(),
            m1,
            m2,
            phone,
            result,
            sent,
            task,
            _dir: dir,
        };
        let list = json!({"profile": "claude", "project": "o/shop", "title": "Shop"});
        let made = rig.view("/lists", list).await.1;
        rig.id = made["id"].as_str().unwrap().into();
        rig.set(json!({"assistant": "a1", "running": "on"})).await;
        rig
    }

    async fn send(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
        self.send_as(method, path, token, None, body).await
    }

    async fn send_as(
        &self,
        method: &str,
        path: &str,
        token: &str,
        session: Option<&str>,
        body: Value,
    ) -> (u16, Value) {
        let mut req = axum::http::Request::builder()
            .method(method)
            .uri(format!("/fleet/v1{path}"))
            .header(VERSION_HEADER, PROTOCOL_VERSION)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json");
        if let Some(s) = session {
            req = req.header(SESSION_HEADER, s);
        }
        let req = req.body(Body::from(body.to_string())).unwrap();
        let r = router(self.state.clone()).oneshot(req).await.unwrap();
        let status = r.status().as_u16();
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX);
        let v = serde_json::from_slice(&bytes.await.unwrap());
        (status, v.unwrap_or_default())
    }

    async fn view(&self, path: &str, body: Value) -> (u16, Value) {
        self.send("POST", path, &self.phone, body).await
    }

    async fn set(&self, body: Value) {
        let path = format!("/lists/{}", self.id);
        assert_eq!(self.view(&path, body).await.0, 200);
    }

    /// What the tool answers the session `who` of the machine with `token`.
    async fn as_session(&self, token: &str, who: &str, args: Value) -> Result<String, String> {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": NAME, "arguments": args}});
        let path = "/fleet-mcp/claude";
        let v = self.send_as("POST", path, token, Some(who), msg).await.1;
        let v = &v["result"];
        let text = v["content"][0]["text"].as_str().unwrap().to_owned();
        match v["isError"] == json!(true) {
            true => Err(text),
            false => Ok(text),
        }
    }

    async fn close(&self, session: &str) -> Result<String, String> {
        let args = json!({"session": session, "dialog": "t1", "why": "the page was dropped"});
        self.as_session(&self.m1, "a1", args).await
    }

    /// The call is refused for `why`, and nothing was sent or is on the list.
    async fn refused(&self, session: &str, why: &str) {
        let e = self.close(session).await.unwrap_err();
        assert!(e.contains(why) && e.ends_with("Nothing was closed."), "{e}");
        assert_eq!(*self.sent.lock().unwrap(), [], "{why}");
        assert_eq!(self.closed().await, json!([]), "{why}");
    }

    /// What the owner's page is told of dialogs that were closed.
    async fn closed(&self) -> Value {
        let path = format!("/lists/{}", self.id);
        let v = self.send("GET", &path, &self.phone, json!({})).await.1;
        v["closed"].clone()
    }

    fn says(&self, r: CommandResult) {
        *self.result.lock().unwrap() = r;
    }
}

#[tokio::test]
async fn an_assistant_closes_a_question_of_its_project_and_its_owner_sees_it() {
    let rig = Rig::new().await;
    let look = json!({"session": "Shop: w1"});
    let open = rig.as_session(&rig.m1, "a1", look).await.unwrap();
    assert!(
        open.contains("the dialog t1 open:\n- Which color? (Red / Blue)"),
        "{open}"
    );
    assert_eq!(*rig.sent.lock().unwrap(), [], "only looked at");
    let ok = rig.close("w1").await.unwrap();
    assert!(ok.contains("not your user's answer"), "{ok}");
    let command = Command::CloseDialog {
        session_id: "w1".into(),
        dialog: "t1".into(),
        why: "the page was dropped".into(),
    };
    assert_eq!(*rig.sent.lock().unwrap(), [command]);
    let closed = rig.closed().await;
    let c = &closed[0];
    assert_eq!(
        (&c["name"], &c["asked"]),
        (&json!("Shop: w1"), &json!("Which color?"))
    );
    assert_eq!(
        (&c["why"], &c["sure"]),
        (&json!("the page was dropped"), &json!(true))
    );
}

#[tokio::test]
async fn whose_question_it_is_not_to_close() {
    let rig = Rig::new().await;
    rig.refused("x1", "no session of your project").await;
    rig.refused("a1", "your own session").await;
    // One in no project that anybody knows.
    let mut nowhere = at_a_dialog("n1", "");
    nowhere.name = "n1".into();
    report(&rig.state, "m2", CAN, vec![nowhere]);
    rig.refused("n1", "no session of your project").await;
}

#[tokio::test]
async fn a_permission_prompt_is_never_closed() {
    let rig = Rig::new().await;
    let prompt = |needs: &str, waiting_for: Option<&str>| SessionInfo {
        needs: Some(needs.into()),
        waiting_for: waiting_for.map(str::to_owned),
        status: Some(SessionStatus::Waiting),
        ..at_a_dialog("w1", "o/shop")
    };
    for s in [
        prompt("approve Bash: rm -r build", Some("permission prompt")),
        prompt("approve plan", None),
        // Also one in front of its question.
        prompt("answer: Which color?", Some("permission prompt")),
    ] {
        report(&rig.state, "m2", CAN, vec![s]);
        rig.refused("w1", "permission prompt or a plan").await;
    }
}

#[tokio::test]
async fn what_the_owner_began_to_answer_is_theirs() {
    // A pick in a view.
    let rig = Rig::new().await;
    let begun = json!({"session": "w1", "dialog": "t1"});
    // No machine's word, so no session's.
    let path = "/dialogs/begun";
    assert_eq!(rig.send("POST", path, &rig.m2, begun.clone()).await.0, 403);
    assert_eq!(rig.view(path, begun).await.0, 204);
    rig.refused("w1", "began to answer").await;

    // One for the dialog while its call wasn't written, by the id it had then.
    let rig = Rig::new().await;
    let begun = json!({"session": "w1", "dialog": "unwritten:0123"});
    assert_eq!(rig.view(path, begun).await.0, 204);
    rig.refused("w1", "began to answer").await;

    // By an id that the session had before.
    let rig = Rig::new().await;
    let mut renamed = at_a_dialog("w1", "o/shop");
    renamed.other_ids = vec!["old-w1".into()];
    report(&rig.state, "m2", CAN, vec![renamed]);
    let begun = json!({"session": "old-w1", "dialog": "t1"});
    assert_eq!(rig.view(path, begun).await.0, 204);
    rig.refused("w1", "began to answer").await;

    // An answer while its machine is away.
    let rig = Rig::new().await;
    let reply = json!({"text": "Red", "dialog": "t1", "send_id": "r-1",
        "answers": [{"question": "Which color?", "picked": ["Red"]}]});
    report(&rig.state, "m2", CAN, vec![]);
    let status = rig.view("/sessions/w1/reply", reply).await.0;
    assert!(status >= 400, "{status}");
    report(&rig.state, "m2", CAN, vec![at_a_dialog("w1", "o/shop")]);
    rig.refused("w1", "began to answer").await;

    // An answer that didn't arrive.
    let rig = Rig::new().await;
    rig.says(said(false, STOPPED_FOR_MOVE));
    let reply = json!({"text": "Red", "dialog": "t1", "send_id": "r-1",
        "answers": [{"question": "Which color?", "picked": ["Red"]}]});
    assert_eq!(rig.view("/sessions/w1/reply", reply).await.0, 409);
    rig.sent.lock().unwrap().clear();
    rig.refused("w1", "began to answer").await;

    // The app shows the session.
    let rig = Rig::new().await;
    let shows = rig.state.transcripts.subscribe("w1");
    rig.refused("w1", "open in the app").await;
    drop(shows);
    rig.close("w1").await.unwrap();
}

#[tokio::test]
async fn only_an_assistant_whose_list_is_on_closes_anything() {
    let rig = Rig::new().await;
    let args = json!({"session": "w1", "dialog": "t1", "why": "over"});
    // Its neighbour on another machine, and that machine in its name.
    for (token, who) in [(&rig.m2, "x1"), (&rig.m2, "a1"), (&rig.m1, "w1")] {
        let e = rig.as_session(token, who, args.clone()).await.unwrap_err();
        assert!(e.contains("only for the session that is"), "{e}");
    }
    for (running, why) in [
        ("paused", "paused this assistant"),
        ("off", "turned this assistant off"),
        ("setting_up", "not turned this assistant on yet"),
    ] {
        rig.set(json!({"running": running})).await;
        rig.refused("w1", why).await;
    }
}

#[tokio::test]
async fn an_older_pooltime_says_that_it_cant() {
    let rig = Rig::new().await;
    let one = || vec![at_a_dialog("w1", "o/shop")];
    report(&rig.state, "m2", &CAN[..3], one());
    rig.refused("w1", "the pooltime on m2 can't close a dialog")
        .await;
    // Its agent is new, the hook beside the dialog is not.
    report(&rig.state, "m2", CAN, one());
    rig.says(said(false, OLD_HOOK));
    let e = rig.close("w1").await.unwrap_err();
    assert!(
        e.contains("before pooltime there could close one") && e.ends_with("Nothing was closed.")
    );
    assert_eq!(rig.closed().await, json!([]));
}

#[tokio::test]
async fn what_the_machine_refuses_is_not_on_the_list() {
    let rig = Rig::new().await;
    for (error, why) in [
        (ANSWERED_FIRST, "answered first"),
        (MAY_BE_ANSWERED, "be answering"),
        (MOVED_ON, "not open there any more"),
        (NO_HOOK, "waits beside"),
    ] {
        rig.says(said(false, error));
        let e = rig.close("w1").await.unwrap_err();
        assert!(e.contains(why) && e.ends_with("Nothing was closed."), "{e}");
        assert_eq!(rig.closed().await, json!([]), "{error}");
    }
    // Another dialog than the one that was looked at, and no reason.
    for args in [
        json!({"session": "w1", "dialog": "t0", "why": "over"}),
        json!({"session": "w1", "dialog": "t1", "why": " \n\u{200b}"}),
        json!({"session": "w1", "dialog": "t1"}),
    ] {
        rig.sent.lock().unwrap().clear();
        let e = rig.as_session(&rig.m1, "a1", args).await.unwrap_err();
        assert!(e.ends_with("Nothing was closed."), "{e}");
        assert_eq!(*rig.sent.lock().unwrap(), []);
    }
}

/// Nobody confirmed it: the list says so, and the next try is the same one.
#[tokio::test]
async fn a_try_that_nobody_confirmed_is_asked_for_again() {
    let rig = Rig::new().await;
    rig.says(said(false, ANSWER_UNSURE));
    let e = rig.close("w1").await.unwrap_err();
    assert!(e.starts_with("Not sure whether"), "{e}");
    assert_eq!(rig.closed().await[0]["sure"], false);
    // A refusal that says nothing of the first try leaves it there.
    rig.says(said(false, MAY_BE_ANSWERED));
    let e = rig.close("w1").await.unwrap_err();
    assert!(!e.contains("Nothing was closed"), "nobody knows: {e}");
    assert_eq!(rig.closed().await[0]["sure"], false);
    rig.says(said(true, ""));
    let args = json!({"session": "w1", "dialog": "t1", "why": "other words"});
    rig.as_session(&rig.m1, "a1", args).await.unwrap();
    let last = rig.sent.lock().unwrap().last().cloned();
    let first = |c| matches!(c, Command::CloseDialog { why, .. } if why == "the page was dropped");
    assert!(last.is_some_and(first), "with the words of the first");
    let closed = rig.closed().await;
    assert_eq!(
        (closed.as_array().unwrap().len(), &closed[0]["sure"]),
        (1, &json!(true))
    );
}

/// Two calls for one dialog: what the one hears takes nothing of the other's from the owner's list.
#[tokio::test]
async fn a_second_call_hides_no_closing_from_its_owner() {
    let rig = Rig::new().await;
    let lists = rig.state.lists.clone().unwrap();
    let mine = |id: &str| id == "a1";
    let of = |why: &str, at: u64| Closing {
        session: "w1".into(),
        name: "Shop: w1".into(),
        dialog: "t1".into(),
        asked: "Which color?".into(),
        why: why.into(),
        at,
        sure: false,
    };
    let now = now_ms();
    let note = |c| lists.closing(&rig.id, mine, c, None).unwrap();
    let (first, again) = note(of("one", now));
    assert!(!again);
    let (second, again) = note(of("two", now));
    assert!(again && second == first, "the same try");
    // One was refused, and nobody knows of the other.
    lists.closed(&rig.id, &first, Some(false)).unwrap();
    lists.closed(&rig.id, &first, None).unwrap();
    let all = lists.closings(&rig.id).unwrap();
    assert!(
        matches!(&all[..], [c] if !c.sure && c.why == "one"),
        "{all:?}"
    );
    // Whichever of them comes back first.
    for order in [[true, false], [false, true]] {
        for is in order {
            lists.closed(&rig.id, &first, Some(is)).unwrap();
        }
        let all = lists.closings(&rig.id).unwrap();
        assert!(
            matches!(&all[..], [c] if c.sure && c.why == "one"),
            "{all:?}"
        );
    }
    lists.closed(&rig.id, &first, None).unwrap();
    assert!(lists.closings(&rig.id).unwrap()[0].sure, "it stays sure");
    // Nor does an answer that came for it.
    lists.not_closed("w1", "t1").unwrap();
    assert_eq!(lists.closings(&rig.id).unwrap().len(), 1);
}

/// The owner answered after a try that nobody confirmed: it was not closed.
#[tokio::test]
async fn an_answer_takes_an_unconfirmed_try_off_the_list() {
    let shown = serde_json::to_value(color().question.unwrap().questions).unwrap();
    for shown in [Some(shown), None] {
        let rig = Rig::new().await;
        rig.says(said(false, ANSWER_UNSURE));
        rig.close("w1").await.unwrap_err();
        assert_eq!(rig.closed().await[0]["sure"], false);
        rig.says(said(true, ""));
        let mut reply = json!({"text": "Red", "dialog": "t1", "send_id": "r-1",
        "answers": [{"question": "Which color?", "picked": ["Red"]}]});
        if let Some(shown) = shown {
            reply["shown"] = shown;
        }
        let (status, v) = rig.view("/sessions/w1/reply", reply).await;
        assert_eq!(status, 200, "{v}");
        assert_eq!(rig.closed().await, json!([]));
    }
}

#[tokio::test]
async fn nothing_is_closed_where_two_dialogs_may_be_open() {
    let rig = Rig::new().await;
    let one = || at_a_dialog("w1", "o/shop");
    let several = SessionInfo {
        dialogs: true,
        ..one()
    };
    let differ = SessionInfo {
        dialog_hook: Some("t2".into()),
        ..one()
    };
    for s in [several, differ] {
        report(&rig.state, "m2", CAN, vec![s]);
        rig.refused("w1", "more than one dialog").await;
    }
}

#[tokio::test]
async fn it_goes_with_its_list_and_after_a_month() {
    let rig = Rig::new().await;
    rig.close("w1").await.unwrap();
    let lists = rig.state.lists.clone().unwrap();
    lists.sweep(now_ms()).unwrap();
    assert_eq!(lists.closings(&rig.id).unwrap().len(), 1);
    lists.sweep(now_ms() + 31 * 24 * 3600 * 1000).unwrap();
    assert_eq!(lists.closings(&rig.id).unwrap(), []);
}
