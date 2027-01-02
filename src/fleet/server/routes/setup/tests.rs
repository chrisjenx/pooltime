use std::path::Path as FilePath;

use axum::body::Body;
use tower::ServiceExt;

use super::*;
use crate::fleet::proto::{
    MachineReport, ProfileInfo, Repo, SessionInfo, SessionState, PROTOCOL_VERSION, SESSION_HEADER,
    VERSION_HEADER,
};
use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
use crate::fleet::server::automated::Sweeper;
use crate::fleet::server::Settings;

/// What the machine `mini` does with its commands: as an agent does, but with no Claude Code.
#[derive(Default)]
struct Mini {
    sessions: Vec<SessionInfo>,
    seen: Vec<Command>,
    /// It fails them all with this.
    fails: Option<&'static str>,
    /// How long each takes.
    takes: Duration,
    /// It is switched off.
    away: bool,
    /// What it has of what an assistant needs.
    found: crate::fleet::proto::SetupFound,
}

impl Mini {
    fn take(&mut self, command: Command) -> CommandResult {
        self.seen.push(command.clone());
        if let Some(why) = self.fails {
            return CommandResult {
                error: Some(why.into()),
                ..CommandResult::default()
            };
        }
        let mut done = CommandResult {
            ok: true,
            ..CommandResult::default()
        };
        match command {
            Command::Dispatch {
                read_only, profile, ..
            } => {
                let s = session(&format!("a{}", self.seen.len()), read_only);
                done.session_id = Some(s.session_id.clone());
                assert_eq!(profile.as_deref(), Some("claude"));
                self.sessions.push(s);
            }
            Command::ReadOnly { session_id, on, .. } => {
                for s in &mut self.sessions {
                    if s.session_id == session_id {
                        s.read_only = on;
                    }
                }
            }
            Command::Remove { session_id } => self.sessions.retain(|s| s.session_id != session_id),
            Command::SetupCheck { .. } => done.setup = Some(self.found.clone()),
            Command::Scan { .. } => {
                done.scan = Some(Scan {
                    branch: "main".into(),
                    merged: vec![ScanItem {
                        number: 7,
                        title: "Fix the coupon".into(),
                        checks: "green".into(),
                        ..ScanItem::default()
                    }],
                    ..Scan::default()
                });
            }
            _ => {}
        }
        done
    }
}

fn session(id: &str, read_only: bool) -> SessionInfo {
    SessionInfo {
        session_id: id.into(),
        name: format!("Shop: {id}"),
        profile: Some("claude".into()),
        project: "acme/shop".into(),
        state: SessionState::Working,
        read_only,
        ..SessionInfo::default()
    }
}

struct Rig {
    state: Arc<FleetState>,
    mini: Arc<Mutex<Mini>>,
    machine: String,
    phone: String,
    agent: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.agent.abort();
    }
}

fn token(s: &FleetState, role: Role, name: &str) -> String {
    let url = "https://fleet.example";
    let code = (s.auth)
        .create_join_code(role, name, JOIN_TTL, url, CodeTrust::System)
        .unwrap();
    let code = JoinCode::decode(&code).unwrap().code;
    s.auth.redeem(&code).unwrap().0
}

fn report(s: &FleetState, machine: &str, at: MachineLocation, sessions: Vec<SessionInfo>) {
    let caps = [
        "dispatch",
        "assistants",
        "assistant_check",
        "peers_inbound",
        "peers_starts",
        "remove",
        "reply",
        "profiles",
        "clone",
        "move",
        "remove_finished",
    ];
    let report = MachineReport {
        machine: machine.into(),
        location: Some(at),
        capabilities: caps.map(String::from).into(),
        repos: vec![Repo {
            name: "shop".into(),
            path: "/w/shop".into(),
            project: Some("acme/shop".into()),
        }],
        profiles: vec![ProfileInfo {
            id: "claude".into(),
            ..ProfileInfo::default()
        }],
        sessions,
        ..MachineReport::default()
    };
    s.registry().report(machine, report, Instant::now());
}

fn server(dir: &FilePath, stale_after: Duration) -> Arc<FleetState> {
    let db = dir.join("fleet.db");
    let settings = Settings {
        fleet_db: Some(db.clone()),
        stale_after,
        command_wait: Duration::from_secs(5),
        ..Settings::default()
    };
    FleetState::new(FleetAuth::open(&db).unwrap(), settings)
}

fn page() -> Value {
    json!({
        "how": "your last merge went this way",
        "stages": [
            {"name": "building", "group": "moving"},
            {"name": "merge it", "group": "yours", "area": "merge"},
            {"name": "merged", "group": "done", "check": "pr-merged"},
        ],
        "levels": [{"area": "merge", "level": "some", "why": "you merged #7 as it was"}],
        "found": [{"title": "Coupon", "words": "A coupon counts once"}],
        "sessions": [{"session": "own1", "watch": false, "why": "you write in it"}],
    })
}

impl Rig {
    async fn new() -> Rig {
        Rig::whose_machines_are_missed_after(Duration::from_secs(3600)).await
    }

    async fn whose_machines_are_missed_after(stale_after: Duration) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let state = server(dir.path(), stale_after);
        let mini = Arc::new(Mutex::new(Mini {
            sessions: vec![session("own1", false)],
            ..Mini::default()
        }));
        let machine = token(&state, Role::Machine, "mini");
        let phone = token(&state, Role::View, "phone");
        report(
            &state,
            "mini",
            MachineLocation::Remote,
            vec![session("own1", false)],
        );
        report(&state, "laptop", MachineLocation::Local, vec![]);
        let agent = tokio::spawn({
            let (state, mini) = (state.clone(), mini.clone());
            async move {
                let mut last = Instant::now();
                loop {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    if mini.lock().unwrap().away {
                        continue;
                    }
                    if last.elapsed() > stale_after / 5 {
                        last = Instant::now();
                        let sessions = mini.lock().unwrap().sessions.clone();
                        report(&state, "mini", MachineLocation::Remote, sessions);
                    }
                    let commands = state.registry().take_commands("mini");
                    for q in commands {
                        let takes = mini.lock().unwrap().takes;
                        tokio::time::sleep(takes).await;
                        let (done, sessions) = {
                            let mut m = mini.lock().unwrap();
                            (m.take(q.command), m.sessions.clone())
                        };
                        report(&state, "mini", MachineLocation::Remote, sessions);
                        state.complete("mini", &q.id, done);
                    }
                }
            }
        });
        Rig {
            state,
            mini,
            machine,
            phone,
            agent,
            _dir: dir,
        }
    }

    async fn send(
        &self,
        req: axum::http::request::Builder,
        token: &str,
        body: Value,
    ) -> (u16, Value) {
        let req = req
            .header(VERSION_HEADER, PROTOCOL_VERSION)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let r = crate::fleet::server::router(self.state.clone())
            .oneshot(req)
            .await
            .unwrap();
        let status = r.status().as_u16();
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await;
        (
            status,
            serde_json::from_slice(&bytes.unwrap()).unwrap_or_default(),
        )
    }

    async fn view(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let req = axum::http::Request::builder().method(method);
        self.send(req.uri(format!("/fleet/v1{path}")), &self.phone, body)
            .await
    }

    async fn begin(&self, more: Value) -> (u16, Value) {
        let mut body = json!({"profile": "claude", "project": "acme/shop"});
        for (k, v) in more.as_object().unwrap() {
            body[k] = v.clone();
        }
        self.view("POST", "/assistants", body).await
    }

    /// Start one: the list's id and its session's.
    async fn started(&self) -> (String, String) {
        let (status, v) = self.begin(json!({})).await;
        assert_eq!(status, 200, "{v}");
        let s = |k: &str| v[k].as_str().unwrap().to_owned();
        (s("id"), s("session"))
    }

    async fn rpc(&self, session: &str, locked: bool, method: &str, p: Value) -> Value {
        let mut req = axum::http::Request::builder()
            .method("POST")
            .uri("/fleet/v1/fleet-mcp/claude")
            .header(SESSION_HEADER, session);
        if locked {
            req = req.header(HEADER, "1");
        }
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": p});
        self.send(req, &self.machine, msg).await.1["result"].clone()
    }

    async fn tool(
        &self,
        session: &str,
        locked: bool,
        name: &str,
        args: Value,
    ) -> Result<String, String> {
        let p = json!({"name": name, "arguments": args});
        let v = self.rpc(session, locked, "tools/call", p).await;
        let said = v["content"][0]["text"].as_str().unwrap().to_owned();
        match v["isError"] == json!(true) {
            true => Err(said),
            false => Ok(said),
        }
    }

    async fn list(&self, id: &str) -> Value {
        self.view("GET", &format!("/lists/{id}"), json!({})).await.1
    }

    async fn turn(&self, id: &str, to: &str) -> (u16, Value) {
        self.view("POST", &format!("/lists/{id}"), json!({"running": to}))
            .await
    }

    async fn yes(&self, id: &str, shown: &Value) -> (u16, Value) {
        let at = format!("/lists/{id}/setup/approve");
        self.view("POST", &at, json!({"shown": shown})).await
    }

    /// Start one and have it propose [`page`].
    async fn proposed(&self) -> (String, String) {
        let (id, s) = self.started().await;
        self.tool(&s, true, PAGE, page()).await.unwrap();
        (id, s)
    }

    /// Start one and say yes.
    async fn approved(&self) -> (String, String) {
        let (id, s) = self.proposed().await;
        let shown = self.list(&id).await["setup"]["page"].clone();
        let (status, v) = self.yes(&id, &shown).await;
        assert_eq!((status, &v["waits"]), (200, &Value::Null), "{v}");
        (id, s)
    }

    fn seen(&self) -> Vec<Command> {
        self.mini.lock().unwrap().seen.clone()
    }

    fn read_only(&self, id: &str) -> Option<bool> {
        let m = self.mini.lock().unwrap();
        let mut all = m.sessions.iter();
        all.find(|s| s.session_id == id).map(|s| s.read_only)
    }
}

/// Every tool that the fleet has for a session.
async fn all_tools(rig: &Rig, session: &str) -> Vec<String> {
    let v = rig.rpc(session, false, "tools/list", json!({})).await;
    let all = v["tools"].as_array().unwrap().iter();
    all.map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

/// The whole way without a screen: it can do nothing before the yes, works after it, is held while it is
/// paused, and is off after it was turned off.
#[tokio::test]
async fn an_assistant_is_set_up_paused_and_turned_off() {
    let rig = Rig::new().await;
    let (id, s) = rig.started().await;
    let Command::Dispatch {
        read_only, prompt, ..
    } = &rig.seen()[0]
    else {
        panic!("{:?}", rig.seen());
    };
    assert!(*read_only && prompt.contains("list_setup"));
    let list = rig.list(&id).await;
    assert_eq!(list["about"]["running"], "setting_up");
    assert_eq!(list["setup"]["state"], "reading");
    assert!(list["about"].get("setup").is_none());

    // It is offered three tools, and refused all others, with and without the header.
    let v = rig.rpc(&s, true, "tools/list", json!({})).await;
    let names: Vec<_> = (v["tools"].as_array().unwrap().iter())
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, [SHOW, LOOK, PAGE]);
    let all = all_tools(&rig, &s).await;
    assert!(all.len() > 15, "{all:?}");
    let before = rig.seen().len();
    for name in all.iter().filter(|n| !is_its(n)) {
        for locked in [true, false] {
            let said = rig
                .tool(
                    &s,
                    locked,
                    name,
                    json!({"session": "own1", "project": "acme/shop",
                "prompt": "go", "message": "go"}),
                )
                .await;
            assert!(
                said.clone().unwrap_err().contains("not approved"),
                "{name}: {said:?}"
            );
        }
    }
    assert_eq!(rig.seen().len(), before, "nothing reached a machine");
    assert!(rig
        .tool(&s, true, LOOK, json!({}))
        .await
        .unwrap()
        .contains("#7 Fix the coupon"));

    // Its page changes nothing yet either.
    rig.tool(&s, true, PAGE, page()).await.unwrap();
    let list = rig.list(&id).await;
    assert_eq!(list["setup"]["state"], "ready");
    assert!(list["requests"].as_object().unwrap().is_empty(), "{list}");
    assert!(rig.tool(&s, true, "fleet_start", json!({})).await.is_err());
    assert_eq!(rig.turn(&id, "on").await.0, 400, "not past the page");
    assert_eq!(rig.read_only(&s), Some(true));

    // A yes to anything but what was shown is none.
    let shown = list["setup"]["page"].clone();
    let mut other = shown.clone();
    other["how"] = json!("else");
    assert_ne!(rig.yes(&id, &other).await.0, 200);
    assert_eq!(rig.read_only(&s), Some(true));

    let (status, v) = rig.yes(&id, &shown).await;
    assert_eq!((status, &v["waits"]), (200, &Value::Null), "{v}");
    assert_eq!(rig.read_only(&s), Some(false));
    let say = |c: &Command| match c {
        Command::ReadOnly { say, .. } => say.clone(),
        _ => None,
    };
    assert_eq!(rig.seen().last().and_then(say).as_deref(), Some(APPROVED));
    let list = rig.list(&id).await;
    assert_eq!(list["about"]["running"], "on");
    assert_eq!(list["setup"]["state"], "approved");
    assert_eq!(list["requests"].as_object().unwrap().len(), 1);
    assert_eq!(rig.yes(&id, &shown).await.0, 400, "once");
    let said = rig.tool(&s, false, SHOW, json!({})).await.unwrap();
    assert!(
        said.contains("You hand work out") && said.contains("own1"),
        "{said}"
    );
    let start =
        json!({"project": "acme/shop", "name": "Coupon", "prompt": "fix it", "started_by": s});
    let done = rig.tool(&s, false, "fleet_start", start.clone()).await;
    done.unwrap();
    let worker = rig.mini.lock().unwrap().sessions.last().unwrap().clone();
    assert!(!worker.read_only);

    // Held while it is paused, on its machine and here.
    assert_eq!(rig.turn(&id, "paused").await.0, 200);
    assert_eq!(rig.read_only(&s), Some(true));
    let no = rig.tool(&s, false, "fleet_start", start.clone()).await;
    assert!(no.unwrap_err().contains("paused"));
    assert!(kept(&rig.state).await.unwrap().contains(&worker.session_id));
    assert_eq!(rig.turn(&id, "on").await.0, 200);
    assert_eq!(rig.read_only(&s), Some(false));
    assert_eq!(rig.seen().last().and_then(say).as_deref(), Some(RESUMED));

    // Off: it is held, its worker goes on as the owner's, and only a new set-up starts it.
    rig.state.tag_by_owner(&worker.session_id, true).unwrap();
    assert_eq!(
        rig.view("DELETE", &format!("/lists/{id}"), json!({}))
            .await
            .0,
        400
    );
    assert_eq!(rig.turn(&id, "off").await.0, 200);
    assert_eq!(rig.read_only(&s), Some(true));
    assert_eq!(rig.read_only(&worker.session_id), Some(false));
    assert!(rig.state.registry().automated(&worker.session_id).is_none());
    let no = rig.tool(&s, false, "fleet_start", start).await;
    assert!(no.unwrap_err().contains("turned this assistant off"));
    for to in ["on", "paused"] {
        assert_eq!(rig.turn(&id, to).await.0, 400);
    }
    assert_eq!(
        rig.list(&id).await["requests"].as_object().unwrap().len(),
        1
    );

    // Set up again, with its list.
    assert_eq!(
        rig.begin(json!({})).await.0,
        400,
        "it is asked about the list"
    );
    let (status, v) = rig.begin(json!({"keep": true})).await;
    assert_eq!((status, &v["id"]), (200, &json!(id)), "{v}");
    assert_ne!(v["session"], json!(s));
}

#[tokio::test]
async fn turned_off_before_the_yes_nothing_is_left() {
    let rig = Rig::new().await;
    let (id, s) = rig.proposed().await;
    let (status, v) = rig.turn(&id, "off").await;
    assert_eq!((status, &v["dropped"]), (200, &json!(true)));
    assert_eq!(rig.read_only(&s), None, "its session is gone");
    assert_eq!(
        rig.view("GET", &format!("/lists/{id}"), json!({})).await.0,
        404
    );
    assert_eq!(rig.read_only("own1"), Some(false), "the owner's is there");
}

/// A "stop it" to one that reads doesn't turn off one that works by now.
#[tokio::test]
async fn one_that_was_approved_meanwhile_is_not_stopped_as_unapproved() {
    let rig = Rig::new().await;
    let (id, _) = rig.proposed().await;
    let page = rig.list(&id).await["setup"]["page"].clone();
    assert_eq!(rig.yes(&id, &page).await.0, 200);
    let at = format!("/lists/{id}");
    let body = json!({"running": "off", "unapproved": true});
    let (status, v) = rig.view("POST", &at, body.clone()).await;
    assert_eq!(status, 400, "{v}");
    assert_eq!(rig.list(&id).await["about"]["running"], "on");

    let rig = Rig::new().await;
    let (id, _) = rig.proposed().await;
    let (status, v) = rig.view("POST", &format!("/lists/{id}"), body).await;
    assert_eq!((status, &v["dropped"]), (200, &json!(true)));
}

#[tokio::test]
async fn a_folder_is_trusted_only_on_a_machine_that_is_named() {
    let rig = Rig::new().await;
    let mut body = json!({"profile": "claude", "project": "acme/shop",
        "prepare": {"trust": "~/git/shop"}});
    for machine in [Value::Null, json!("@remote")] {
        body["machine"] = machine;
        let (status, v) = rig.view("POST", "/assistants", body.clone()).await;
        assert_eq!(status, 400, "{v}");
    }
    body["machine"] = json!("mini");
    let (status, v) = rig.view("POST", "/assistants", body).await;
    assert_eq!(status, 200, "{v}");
    let trusts = |c: &Command| match c {
        Command::Dispatch { prepare, .. } => prepare.as_ref().and_then(|p| p.trust.clone()),
        _ => None,
    };
    assert_eq!(
        rig.seen().iter().find_map(trusts).as_deref(),
        Some("~/git/shop")
    );
}

/// A page that waits is told like all else that only the owner can do: in the lists and by a push. It is
/// over with their answer.
#[tokio::test]
async fn a_page_that_waits_needs_the_owner_until_they_answer() {
    let rig = Rig::new().await;
    let needs = |s: &str| rig.state.registry().needs_you(s).map(|f| f.what.clone());
    let (id, s) = rig.started().await;
    assert_eq!(needs(&s), None, "it reads");
    rig.tool(&s, true, PAGE, page()).await.unwrap();
    assert_eq!(needs(&s).as_deref(), Some(NEEDS_YES));
    let body = json!({"text": "We release on Fridays", "send_id": "1"});
    let at = format!("/lists/{id}/setup/wrong");
    assert_eq!(rig.view("POST", &at, body).await.0, 200);
    assert_eq!(needs(&s), None, "it corrects the page");
    rig.tool(&s, true, SHOW, json!({})).await.unwrap();
    rig.tool(&s, true, PAGE, page()).await.unwrap();
    assert_eq!(needs(&s).as_deref(), Some(NEEDS_YES));
    let shown = rig.list(&id).await["setup"]["page"].clone();
    assert_eq!(rig.yes(&id, &shown).await.0, 200);
    assert_eq!(needs(&s), None, "approved");

    let rig = Rig::new().await;
    let (id, s) = rig.proposed().await;
    assert_eq!(rig.turn(&id, "off").await.0, 200);
    assert_eq!(rig.state.registry().needs_you(&s), None, "stopped");
}

#[tokio::test]
async fn what_is_wrong_goes_to_the_assistant_and_comes_back_as_a_page() {
    let rig = Rig::new().await;
    let (id, s) = rig.proposed().await;
    let old = rig.list(&id).await["setup"]["page"].clone();
    let at = format!("/lists/{id}/setup/wrong");
    let body = json!({"text": "We release on Fridays", "send_id": "1"});
    let (status, v) = rig.view("POST", &at, body).await;
    assert_eq!((status, &v["waits"]), (200, &Value::Null));
    assert!(matches!(rig.seen().last(), Some(Command::Reply { text, .. }) if text == WRONG));
    assert_eq!(rig.yes(&id, &old).await.0, 400);
    assert!(
        rig.tool(&s, true, PAGE, page()).await.is_err(),
        "it has not read it"
    );
    let said = rig.tool(&s, true, SHOW, json!({})).await.unwrap();
    assert!(said.contains("We release on Fridays"), "{said}");
    rig.tool(&s, true, PAGE, page()).await.unwrap();
    let new = rig.list(&id).await["setup"]["page"].clone();
    assert_eq!(rig.yes(&id, &new).await.0, 200);
}

/// Neither a machine, so no session, nor another's list.
#[tokio::test]
async fn only_the_owner_starts_and_approves() {
    let rig = Rig::new().await;
    let (id, _) = rig.proposed().await;
    let shown = rig.list(&id).await["setup"]["page"].clone();
    let set = format!("/fleet/v1/lists/{id}/setup");
    for (path, body) in [
        (
            "/fleet/v1/assistants".to_owned(),
            json!({"profile": "claude", "project": "acme/other"}),
        ),
        (format!("{set}/approve"), json!({"shown": shown})),
        (format!("{set}/wrong"), json!({"text": "a", "send_id": "1"})),
        (format!("/fleet/v1/lists/{id}"), json!({"running": "off"})),
    ] {
        let req = axum::http::Request::builder().method("POST").uri(&path);
        assert_eq!(rig.send(req, &rig.machine, body).await.0, 403, "{path}");
    }
    assert_eq!(rig.list(&id).await["about"]["running"], "setting_up");
}

#[tokio::test]
async fn one_that_did_not_start_leaves_nothing() {
    let rig = Rig::new().await;
    assert_eq!(rig.begin(json!({"machine": "laptop"})).await.0, 400);
    assert_eq!(rig.begin(json!({"machine": "@local"})).await.0, 400);
    assert_eq!(rig.begin(json!({"project": "shop"})).await.0, 400);
    assert_eq!(rig.begin(json!({"read_only": false})).await.0, 422);
    assert_eq!(rig.seen(), []);
    rig.mini.lock().unwrap().fails = Some("no");
    assert_eq!(rig.begin(json!({})).await.0, 502);
    assert_eq!(
        rig.view("GET", "/lists", json!({})).await.1["lists"],
        json!([])
    );
    // Where there was a list, it is as it was.
    rig.mini.lock().unwrap().fails = None;
    let (id, _) = rig.approved().await;
    assert_ne!(rig.begin(json!({"again": true})).await.0, 200, "it is on");
    rig.turn(&id, "off").await;
    let was = rig.list(&id).await["about"].clone();
    rig.mini.lock().unwrap().fails = Some("no");
    assert_eq!(rig.begin(json!({"keep": true})).await.0, 502);
    assert_eq!(rig.list(&id).await["about"], was);
}

/// An older pooltime would start one that can do everything.
#[tokio::test]
async fn only_a_machine_that_can_hold_it_starts_it() {
    let rig = Rig::new().await;
    let mut old = rig.state.registry().report_of("mini").unwrap().clone();
    old.capabilities.retain(|c| c != "assistants");
    rig.state.registry().report("mini", old, Instant::now());
    assert_ne!(rig.begin(json!({})).await.0, 200);
    assert_eq!(rig.seen(), []);
}

#[tokio::test]
async fn it_stays_on_its_machine_while_it_can_only_read() {
    let rig = Rig::new().await;
    let (_, s) = rig.started().await;
    let at = format!("/sessions/{s}/move");
    let (status, v) = rig.view("POST", &at, json!({"to": "laptop"})).await;
    assert_eq!(status, 409, "{v}");
}

/// What its machine did not do is said, and done with a later look.
#[tokio::test]
async fn a_yes_or_a_pause_that_did_not_reach_its_machine_is_done_later() {
    let rig = Rig::new().await;
    let (id, s) = rig.proposed().await;
    let shown = rig.list(&id).await["setup"]["page"].clone();
    rig.mini.lock().unwrap().fails = Some("its disk is full");
    let (status, v) = rig.yes(&id, &shown).await;
    assert_eq!((status, &v["waits"]), (200, &json!("its disk is full")));
    assert_eq!(rig.list(&id).await["setup"]["waits"], "its disk is full");
    assert_eq!(
        rig.read_only(&s),
        Some(true),
        "it fails to less, not to more"
    );
    rig.mini.lock().unwrap().fails = None;
    let until = async |want: bool| {
        for _ in 0..500 {
            if rig.read_only(&s) == Some(want) {
                return;
            }
            waiting().remove(&id);
            see_to_all(&rig.state).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never {want}");
    };
    until(false).await;
    rig.mini.lock().unwrap().fails = Some("busy");
    assert_eq!(rig.turn(&id, "paused").await.1["waits"], "busy");
    assert!(
        rig.tool(&s, false, "fleet_start", json!({})).await.is_err(),
        "held here at once"
    );
    rig.mini.lock().unwrap().fails = None;
    until(true).await;
    // One that got its tools back by itself loses them again.
    rig.mini
        .lock()
        .unwrap()
        .sessions
        .iter_mut()
        .for_each(|i| i.read_only = false);
    let now = rig.mini.lock().unwrap().sessions.clone();
    report(&rig.state, "mini", MachineLocation::Remote, now);
    until(true).await;
}

#[tokio::test]
async fn the_sessions_of_a_paused_assistant_are_not_swept_away() {
    let rig = Rig::new().await;
    let (id, s) = rig.approved().await;
    let start =
        json!({"project": "acme/shop", "name": "Coupon", "prompt": "fix it", "started_by": s});
    rig.tool(&s, false, "fleet_start", start).await.unwrap();
    let worker = rig
        .mini
        .lock()
        .unwrap()
        .sessions
        .last()
        .unwrap()
        .session_id
        .clone();
    assert!(
        !kept(&rig.state).await.unwrap().contains(&worker),
        "it cleans up itself"
    );
    let done = {
        let mut m = rig.mini.lock().unwrap();
        for i in m.sessions.iter_mut().filter(|i| i.session_id == worker) {
            i.state = SessionState::Done;
            i.finished_at = Some(1);
        }
        m.sessions.clone()
    };
    report(&rig.state, "mini", MachineLocation::Remote, done);
    rig.state.tag_by_owner(&worker, true).unwrap();
    let removes = |c: &Command| matches!(c, Command::RemoveFinished { .. });
    // Once it goes on its time starts anew: the assistant looks at what it did first.
    let hour = 3600 * 1000;
    let mut sweeper = Sweeper::new(Duration::from_secs(1));
    for (to, at, goes) in [
        ("paused", 0, false),
        ("paused", 24, false),
        ("on", 25, false),
        ("on", 26, true),
    ] {
        rig.turn(&id, to).await;
        sweeper.sweep(&rig.state, now_ms() + at * hour).await;
        assert_eq!(rig.seen().iter().any(removes), goes, "{to}, {at} h");
    }
}

/// While it is paused nobody but the owner answers its sessions: one that asks is among theirs and is
/// pushed, and only as long as it waits. Turned off, all of them are theirs, and what one still asks is pushed.
#[tokio::test]
async fn a_session_of_a_paused_assistant_that_asks_is_its_owners() {
    use crate::fleet::server::lists::asking::see;
    use crate::fleet::server::push::watch::Detector;
    let rig = Rig::new().await;
    let (id, s) = rig.approved().await;
    let start =
        json!({"project": "acme/shop", "name": "Coupon", "prompt": "fix it", "started_by": s});
    rig.tool(&s, false, "fleet_start", start).await.unwrap();
    let worker = rig.mini.lock().unwrap().sessions.last().cloned().unwrap();
    let worker = worker.session_id;
    rig.state
        .tag(&worker, Some(crate::fleet::proto::Automated::default()))
        .unwrap();
    let is = |state: SessionState| {
        let mut m = rig.mini.lock().unwrap();
        for i in m.sessions.iter_mut().filter(|i| i.session_id == worker) {
            i.state = state;
            i.needs = (state == SessionState::Blocked).then(|| "Which colour?".into());
        }
        report(
            &rig.state,
            "mini",
            MachineLocation::Remote,
            m.sessions.clone(),
        );
    };
    let tagged = || {
        let all = rig.state.snapshot().sessions;
        let its = all.into_iter().find(|i| i.info.session_id == worker);
        its.unwrap().info.automated.is_some()
    };
    let mut watch = Detector::default();
    let mut pushed = || {
        let all = watch.next(&rig.state.snapshot(), Instant::now());
        all.iter().filter(|t| t.session_id == worker).count()
    };
    let in_short = || async {
        let (_, v) = rig.view("GET", "/lists", json!({})).await;
        v["lists"][0].clone()
    };
    pushed();
    // (what it is, whether it asks): only what it asks while it is paused is the owner's.
    for (to, is_theirs) in [("on", false), ("paused", true), ("on", false)] {
        is(SessionState::Working);
        rig.turn(&id, to).await;
        assert!(tagged(), "{to}: it works");
        assert_eq!(pushed(), 0, "{to}: it works");
        is(SessionState::Blocked);
        assert_eq!(tagged(), !is_theirs, "{to}: it asks");
        assert_eq!(pushed(), usize::from(is_theirs), "{to}: it asks");
        assert_eq!(in_short().await["sessions"], json!([worker]), "{to}");
        // It may do no more than before: the tag still counts for what automated sessions may not.
        for (tool, args) in [
            (
                "fleet_needs_you",
                json!({"session": worker, "what": "Look at this"}),
            ),
            ("fleet_move", json!({"session": worker, "to": "@local"})),
        ] {
            let no = rig.tool(&worker, false, tool, args).await.unwrap_err();
            assert!(no.contains("automated"), "{to}, {tool}: {no}");
        }
    }
    // It asked before that: until then the assistant was to answer.
    rig.turn(&id, "paused").await;
    assert_eq!((tagged(), pushed()), (false, 1));
    rig.turn(&id, "on").await;
    assert_eq!((tagged(), pushed()), (true, 0));
    // Its page has what its session asks, so its row says so too.
    assert_eq!(in_short().await["asks"]["open"], 1);
    is(SessionState::Working);
    assert_eq!(in_short().await["asks"]["open"], 0);
    let ask = json!({"text": "Which first?", "options": [{"label": "The coupon"}, {"label": "The cart"}], "pick": 1, "why": "it loses money", "kind": "order", "areas": {}});
    rig.tool(&s, false, "list_ask", ask).await.unwrap();
    let asks = in_short().await["asks"].clone();
    let said = (&asks["open"], &asks["changes"], &asks["first"]);
    assert_eq!(said, (&json!(1), &json!(0), &json!("Which first?")));
    assert!(asks["since"].as_u64().is_some_and(|t| t > 0), "{asks}");
    // The assistant's alert spoke for it until then, so it says now itself what it waits for.
    is(SessionState::Blocked);
    see(&rig.state).await;
    assert_eq!(pushed(), 0);
    rig.turn(&id, "off").await;
    is(SessionState::Blocked);
    // However often the lists were looked at before the push looks.
    see(&rig.state).await;
    see(&rig.state).await;
    assert!(!tagged());
    assert_eq!(pushed(), 1, "nobody else tells of it");
    assert_eq!(pushed(), 0, "once");
    assert_eq!(in_short().await.get("sessions"), None);
}

/// Turned off while its machine can't do it, nothing lets go of it before it is held.
#[tokio::test]
async fn one_that_is_off_and_not_held_yet_is_not_forgotten() {
    let rig = Rig::new().await;
    let (id, s) = rig.approved().await;
    rig.mini.lock().unwrap().fails = Some("busy");
    assert_eq!(rig.turn(&id, "off").await.1["waits"], "busy");
    // Even if its machine said before that it only reads.
    let mut stale = rig.mini.lock().unwrap().sessions.clone();
    stale.iter_mut().for_each(|i| i.read_only = true);
    report(&rig.state, "mini", MachineLocation::Remote, stale);
    let at = format!("/lists/{id}");
    let by_hand = json!({"assistant": "own1"});
    let refused = async || {
        [
            rig.view("DELETE", &at, json!({})).await,
            rig.begin(json!({"keep": true})).await,
            rig.begin(json!({"keep": false})).await,
            rig.view("POST", &at, json!({"assistant": "own1"})).await,
        ]
    };
    for (status, v) in refused().await {
        assert_eq!(status, 400, "{v}");
    }
    rig.mini.lock().unwrap().fails = None;
    let now = rig.mini.lock().unwrap().sessions.clone();
    let mut own = now.clone();
    own.iter_mut().for_each(|i| i.read_only = i.session_id == s);
    report(&rig.state, "mini", MachineLocation::Remote, own);
    assert_eq!(rig.read_only(&s), Some(false));
    for _ in 0..300 {
        waiting().remove(&id);
        see_to_all(&rig.state).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        if rig.read_only(&s) == Some(true) {
            break;
        }
    }
    assert_eq!(rig.read_only(&s), Some(true));
    // One that only reads is made nobody's assistant by hand.
    let held = rig.view("POST", &at, json!({"assistant": s})).await;
    assert_eq!(held.0, 400, "{held:?}");
    for _ in 0..300 {
        if rig.view("POST", &at, by_hand.clone()).await.0 == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("it is held, and still not let go");
}

#[tokio::test]
async fn a_pause_that_crosses_the_yes_holds_it() {
    let rig = Rig::new().await;
    let (id, s) = rig.proposed().await;
    let shown = rig.list(&id).await["setup"]["page"].clone();
    rig.mini.lock().unwrap().takes = Duration::from_millis(200);
    let pause = async {
        // While its machine is at what the yes asks of it.
        for _ in 0..1000 {
            if rig.list(&id).await["running"] == "on" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        rig.turn(&id, "paused").await
    };
    let (yes, pause) = tokio::join!(rig.yes(&id, &shown), pause);
    assert_eq!((yes.0, pause.0), (200, 200));
    // Without another look.
    let on = |c: &Command| match c {
        Command::ReadOnly { on, .. } => Some(*on),
        _ => None,
    };
    let sent: Vec<bool> = rig.seen().iter().filter_map(on).collect();
    assert_eq!(sent, [false, true]);
    assert_eq!(rig.read_only(&s), Some(true));
}

#[tokio::test]
async fn that_its_machine_is_away_is_said_until_it_is_back() {
    let rig = Rig::whose_machines_are_missed_after(Duration::from_millis(500)).await;
    let (id, s) = rig.approved().await;
    rig.mini.lock().unwrap().away = true;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let away = json!("its machine is offline");
    assert_eq!(rig.turn(&id, "paused").await.1["waits"], away);
    for _ in 0..3 {
        see_to_all(&rig.state).await;
        assert_eq!(rig.list(&id).await["setup"]["waits"], away);
    }
    rig.mini.lock().unwrap().away = false;
    for _ in 0..300 {
        see_to_all(&rig.state).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        if rig.read_only(&s) == Some(true) {
            return;
        }
    }
    panic!("never held");
}

/// A name can neither hide something on the page nor be read as more than one.
#[test]
fn a_sessions_name_shows_as_it_is() {
    let who = Who {
        id: "x".into(),
        name: format!("a\u{202e}b\u{200b}\n{}", "c".repeat(200)),
        more: Default::default(),
    };
    let seen = seen_sessions(vec![(who, true, String::new())]).unwrap();
    assert!(seen[0].name.starts_with("abcc") && seen[0].name.ends_with('…'));
}

#[tokio::test]
async fn what_it_found_is_of_its_project() {
    let rig = Rig::new().await;
    let (_, s) = rig.started().await;
    for (link, fine) in [
        ("https://github.com/evil/shop/issues/1", false),
        ("https://github.com.evil.example/acme/shop/", false),
        ("https://github.com/acme/shop/../../evil/x", false),
        (
            "https://github.com/acme/shop/issues/1/../../../../evil/x",
            false,
        ),
        ("https://github.com/Acme/Shop/issues/1", true),
        ("", true),
    ] {
        let mut p = page();
        p["found"][0]["link"] = json!(link);
        assert_eq!(rig.tool(&s, true, PAGE, p).await.is_ok(), fine, "{link}");
    }
}

/// The text of a profile that must not be kept goes when its owner says so.
#[tokio::test]
async fn a_list_that_is_shut_can_be_deleted() {
    let mut rig = Rig::new().await;
    let (id, _) = rig.started().await;
    let db = rig._dir.path().join("fleet.db");
    let settings = Settings {
        fleet_db: Some(db.clone()),
        lists: Some(crate::config::ListsCfg {
            refuse_profiles: vec!["claude".into()],
            ..Default::default()
        }),
        ..Settings::default()
    };
    rig.state = FleetState::new(FleetAuth::open(&db).unwrap(), settings);
    let at = format!("/lists/{id}");
    assert_ne!(rig.view("GET", &at, json!({})).await.0, 200);
    assert_eq!(rig.view("DELETE", &at, json!({})).await.0, 204);
}

/// What there is before a start, and what is missing for it, each in its own words.
#[tokio::test]
async fn what_is_missing_is_said_before_the_start() {
    use crate::fleet::proto::{Github, SetupFound};
    let rig = Rig::new().await;
    let check = async |more: Value| {
        let mut body = json!({"project": "Acme/Shop"});
        for (k, v) in more.as_object().unwrap() {
            body[k] = v.clone();
        }
        rig.view("POST", "/assistants/check", body).await
    };
    let whats = |v: &Value| -> Vec<(String, bool)> {
        let all = v["missing"].as_array().unwrap().iter();
        all.map(|m| (m["what"].as_str().unwrap().into(), m["stops"] == true))
            .collect()
    };
    let all_there = SetupFound {
        reaches: true,
        alone: None,
        plugin: true,
        github: Github::Seen,
        untrusted: None,
    };
    rig.mini.lock().unwrap().found = all_there.clone();
    let (code, v) = check(json!({})).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(
        (&v["machine"], &v["profile"]),
        (&json!("mini"), &json!("claude"))
    );
    assert_eq!(v["says"], "online, has the repository");
    assert_eq!((whats(&v), &v["prepare"]), (vec![], &Value::Null));
    assert_eq!(v["before"], Value::Null);
    // Where the one they chose can't, another is offered, and named.
    let (_, v) = check(json!({"machine": "gone"})).await;
    assert_eq!(v["machine"], "mini");
    let (_, v) = check(json!({"project": "acme/blog"})).await;
    assert_eq!(v["says"], "online, gets the repository from GitHub first");

    for (found, what) in [
        (
            SetupFound {
                reaches: false,
                ..all_there.clone()
            },
            ("address", true),
        ),
        (
            SetupFound {
                reaches: false,
                alone: Some(3466),
                ..all_there.clone()
            },
            ("relay", true),
        ),
        (
            SetupFound {
                github: Github::SignedOut,
                ..all_there.clone()
            },
            ("github", false),
        ),
        (
            SetupFound {
                github: Github::NotSeen,
                ..all_there.clone()
            },
            ("github", false),
        ),
        (
            SetupFound {
                plugin: false,
                ..all_there.clone()
            },
            ("plugin", false),
        ),
        (
            SetupFound {
                untrusted: Some("~/git/shop".into()),
                ..all_there.clone()
            },
            ("trust", false),
        ),
    ] {
        rig.mini.lock().unwrap().found = found;
        let (_, v) = check(json!({})).await;
        assert_eq!(whats(&v), [(what.0.to_owned(), what.1)], "{v}");
    }
    assert!(!rig
        .seen()
        .iter()
        .any(|c| !matches!(c, Command::SetupCheck { .. })));
    // A machine that is its own fleet sleeps when its owner closes it.
    rig.mini.lock().unwrap().found = SetupFound {
        alone: Some(3466),
        ..all_there.clone()
    };
    let (_, v) = check(json!({})).await;
    assert_eq!(whats(&v), vec![]);
    assert_eq!(v["says"], "works only while this Mac is awake");
    assert_eq!(v["asleep"], "asleep, nothing is lost: it goes on after");
    let (_, v) = check(json!({"project": "acme/blog"})).await;
    let says = v["says"].as_str().unwrap();
    assert!(says.contains("awake") && says.contains("gets the repository from GitHub first"));
    // Without a copy, the machine can't get one either.
    rig.mini.lock().unwrap().found = SetupFound {
        github: Github::SignedOut,
        ..all_there
    };
    let (_, v) = check(json!({"project": "acme/blog"})).await;
    assert_eq!(whats(&v), [("github".to_owned(), true)]);

    // What was shown goes with the start, and only to a machine that knows it.
    let prepare = json!({"trust": "~/git/shop", "plugin": true});
    let (code, v) = rig
        .begin(json!({"machine": "mini", "prepare": prepare}))
        .await;
    assert_eq!(code, 200, "{v}");
    let went = rig.seen().into_iter().rev().find_map(|c| match c {
        Command::Dispatch { prepare, .. } => prepare,
        _ => None,
    });
    assert_eq!(json!(went), prepare);
    // One that is being read shows in the list of lists, and how far it is.
    let (_, all) = rig.view("GET", "/lists", json!({})).await;
    assert_eq!(all["lists"][0]["setup"]["state"], "reading");
    let (id, s) = (v["id"].as_str().unwrap(), v["session"].as_str().unwrap());
    assert_eq!(rig.list(id).await["setup"]["looked"], Value::Null);
    rig.tool(s, true, LOOK, json!({})).await.unwrap();
    let looked = rig.list(id).await["setup"]["looked"].clone();
    assert_eq!(
        (&looked["github"], &looked["sessions"]),
        (&json!(true), &json!(1))
    );

    // No session may ask, nor start one.
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/fleet/v1/assistants/check");
    let (code, _) = rig
        .send(req, &rig.machine, json!({"project": "acme/shop"}))
        .await;
    assert_eq!(code, 403);
}

#[tokio::test]
async fn why_no_machine_can_run_it_is_told_apart() {
    let rig = Rig::new().await;
    rig.agent.abort();
    let was = rig.state.registry().report_of("mini").unwrap().clone();
    let what = async |project: &str, profile: Option<&str>| {
        let mut body = json!({ "project": project });
        if let Some(p) = profile {
            body["profile"] = json!(p);
        }
        let (code, v) = rig.view("POST", "/assistants/check", body).await;
        assert_eq!(code, 200, "{v}");
        assert!(v["missing"][0]["todo"].is_string(), "{v}");
        v["missing"][0]["what"].as_str().unwrap().to_owned()
    };
    let set = |change: &dyn Fn(&mut MachineReport)| {
        let mut r = was.clone();
        change(&mut r);
        rig.state.registry().report("mini", r, Instant::now());
    };
    assert_eq!(what("acme/shop", Some("other")).await, "profile");
    set(&|r| r.capabilities.retain(|c| c != "clone"));
    assert_eq!(what("acme/blog", None).await, "no_copy");
    set(&|r| r.capabilities.retain(|c| c != "assistant_check"));
    assert_eq!(what("acme/shop", None).await, "too_old");
    set(&|r| r.capabilities.retain(|c| c != "peers_inbound"));
    assert_eq!(what("acme/shop", None).await, "no_mac");
    set(&|r| r.location = Some(MachineLocation::Local));
    assert_eq!(what("acme/shop", None).await, "no_machine");

    let rig = Rig::whose_machines_are_missed_after(Duration::from_millis(200)).await;
    rig.mini.lock().unwrap().away = true;
    let body = json!({"project": "acme/shop"});
    for _ in 0..500 {
        let (_, v) = rig.view("POST", "/assistants/check", body.clone()).await;
        if v["missing"][0]["what"] == "offline" {
            assert!(v["missing"][0]["says"]
                .as_str()
                .unwrap()
                .starts_with("mini is offline"));
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("it is not said to be offline");
}

impl Rig {
    /// A list that was taken over, with nothing but a request on it: its id and its areas.
    async fn taken_over(&self) -> (String, Value) {
        let now = now_ms() / 1000;
        let files = json!({
            "profile": "claude", "project": "acme/shop", "title": "Shop",
            "messages": [{"id": "M1", "text": "Paint it", "at": now, "source": "chat"}],
            "requests": [{"id": "R1", "title": "Paint", "words": "Paint it", "from": "M1", "at": now}],
        });
        let over = async |body: Value| {
            let (status, v) = self.view("POST", "/lists/take-over", body).await;
            assert_eq!(status, 200, "{v}");
            v
        };
        let shown = over(json!({"files": files})).await["digest"].clone();
        let done = over(json!({"files": files, "shown": shown})).await;
        let id = done["id"].as_str().unwrap().to_owned();
        let areas = self.list(&id).await["areas"].clone();
        (id, areas)
    }
}

/// It works at once within the levels its owner was shown, is held like any other, and another can take
/// the list on.
#[tokio::test]
async fn a_list_that_was_taken_over_gets_an_assistant_that_works() {
    let rig = Rig::new().await;
    let (id, areas) = rig.taken_over().await;
    let (status, v) = rig.begin(json!({"taken_over": areas})).await;
    assert_eq!(
        (status, &v["id"], &v["waits"]),
        (200, &json!(id), &Value::Null),
        "{v}"
    );
    let s = v["session"].as_str().unwrap().to_owned();
    // Its machine starts it as one that only reads, and lets it work once the list names it.
    let seen = rig.seen();
    assert!(
        matches!(
            &seen[0],
            Command::Dispatch {
                read_only: true,
                ..
            }
        ),
        "{seen:?}"
    );
    let Some(Command::ReadOnly {
        on: false,
        say: Some(say),
        ..
    }) = seen.last()
    else {
        panic!("{seen:?}");
    };
    assert_eq!(say, ON_TAKEN);
    assert_eq!(rig.read_only(&s), Some(false));
    let list = rig.list(&id).await;
    assert_eq!(list["about"]["running"], "on");
    assert_eq!(list["about"]["assistant"], json!(s));
    assert_eq!(list["setup"]["state"], "approved");
    let said = rig.tool(&s, false, SHOW, json!({})).await.unwrap();
    assert!(
        said.contains("You hand work out") && said.contains("R1"),
        "{said}"
    );

    // One at a time.
    assert_eq!(rig.begin(json!({"taken_over": areas})).await.0, 409);
    assert_eq!(rig.turn(&id, "off").await.0, 200);
    assert_eq!(rig.read_only(&s), Some(true));
    let no = rig.tool(&s, false, "fleet_start", json!({})).await;
    assert!(no.unwrap_err().contains("turned this assistant off"));

    let (status, v) = rig.begin(json!({"taken_over": areas})).await;
    assert_eq!(status, 200, "{v}");
    assert_ne!(v["session"], json!(s));
    let list = rig.list(&id).await;
    assert_eq!(list["about"]["assistant"], v["session"]);
    assert_eq!(list["requests"]["R1"]["title"], "Paint", "its list is kept");

    assert_eq!(rig.turn(&id, "off").await.0, 200);
    let gone = rig.view("DELETE", &format!("/lists/{id}"), json!({})).await;
    assert_eq!(gone.0, 204);
}

/// A list that was emptied for another is none that was taken over any more, also where the server ended
/// before that one had its session; and one with anything on it isn't deleted with a set-up.
#[tokio::test]
async fn an_emptied_list_is_taken_over_no_more() {
    let rig = Rig::new().await;
    let (id, areas) = rig.taken_over().await;
    let lists = rig.state.lists.clone().unwrap();
    assert!(lists.taken_from(&id).unwrap().is_some());
    let emptied = |l: &mut Whole| {
        *l = Whole::default();
        l.about.title = "Shop".into();
        l.begin_setup(true, now_ms());
    };
    let change = |f: &dyn Fn(&mut Whole)| {
        let done = lists.change(&id, ("test", "x"), now_ms(), |_, l| {
            f(l);
            Ok(())
        });
        done.unwrap();
    };
    change(&emptied);
    let (status, v) = rig.begin(json!({"again": true})).await;
    assert_eq!(status, 200, "{v}");
    assert!(lists.taken_from(&id).unwrap().is_none());
    assert_eq!(rig.turn(&id, "off").await.1["dropped"], true);
    assert_eq!(rig.begin(json!({"taken_over": areas})).await.0, 400);

    let (id, _) = rig.taken_over().await;
    let asks = json!({"text": "Which?", "kind": "x", "at": 1});
    let done = lists.change(&id, ("test", "x"), now_ms(), |_, l| {
        emptied(l);
        let q = serde_json::from_value(asks.clone()).unwrap();
        l.questions.insert(1, q);
        Ok(())
    });
    done.unwrap();
    assert_eq!(rig.begin(json!({"again": true})).await.0, 200);
    assert!(lists.taken_from(&id).unwrap().is_some());
    rig.turn(&id, "off").await;
    assert_eq!(rig.list(&id).await["questions"]["Q1"]["text"], "Which?");
}

/// Without a page it starts only for such a list, kept, and with the levels as its owner saw them.
#[tokio::test]
async fn nothing_else_starts_without_a_page() {
    let rig = Rig::new().await;
    let (status, v) = rig.begin(json!({"taken_over": []})).await;
    assert_eq!(status, 400, "no list: {v}");
    let made = json!({"profile": "claude", "project": "acme/shop", "title": "Shop"});
    let id = rig.view("POST", "/lists", made).await.1["id"].clone();
    let at = format!("/lists/{}", id.as_str().unwrap());
    let areas = rig.view("GET", &at, json!({})).await.1["areas"].clone();
    let (status, v) = rig.begin(json!({"taken_over": areas})).await;
    assert_eq!(status, 400, "a list of its own: {v}");
    assert_eq!(rig.view("DELETE", &at, json!({})).await.0, 204);

    let (id, areas) = rig.taken_over().await;
    let before = rig.list(&id).await;
    let mut other = areas.clone();
    other[0]["level"] = json!("all");
    assert_eq!(rig.begin(json!({"taken_over": other})).await.0, 409);
    let (status, _) = rig.begin(json!({"taken_over": areas, "keep": false})).await;
    assert_eq!(status, 400);
    assert!(rig.seen().is_empty(), "nothing reached a machine");

    // One that did not start leaves the list as it was.
    rig.mini.lock().unwrap().fails = Some("no room");
    assert_eq!(rig.begin(json!({"taken_over": areas})).await.0, 502);
    let after = rig.list(&id).await;
    assert_eq!(
        (&after["about"], &after["requests"]),
        (&before["about"], &before["requests"])
    );
    assert!(after.get("setup").is_none(), "{after}");
}

/// Turned off, a list that files were taken over into stays, also where a set-up made it; and one that was
/// emptied since is no such list any more.
#[tokio::test]
async fn what_was_taken_over_is_not_deleted_and_an_empty_list_is_not_taken_over() {
    let rig = Rig::new().await;
    let (made, _) = rig.started().await;
    let (id, areas) = rig.taken_over().await;
    assert_eq!(made, id);
    let (status, v) = rig.turn(&id, "off").await;
    assert_eq!((status, &v["dropped"]), (200, &json!(true)));
    assert_eq!(rig.list(&id).await["requests"]["R1"]["title"], "Paint");

    let (status, v) = rig.begin(json!({"keep": false})).await;
    assert_eq!(status, 200, "{v}");
    let list = rig.list(&id).await;
    assert!(list.get("taken_over").is_none(), "{list}");
    let (status, _) = rig.begin(json!({"taken_over": areas, "again": true})).await;
    assert_eq!(status, 400);
}

/// What its owner did while one started that then failed stays.
#[tokio::test]
async fn a_start_that_fails_undoes_nothing_else() {
    let rig = Rig::new().await;
    let (id, areas) = rig.taken_over().await;
    {
        let mut m = rig.mini.lock().unwrap();
        (m.fails, m.takes) = (Some("no room"), Duration::from_millis(300));
    }
    let said = async {
        for _ in 0..1000 {
            if rig.list(&id).await["setup"]["state"] == "reading" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let body = json!({"text": "And the door", "send_id": "one"});
        let at = format!("/lists/{id}/messages");
        assert_eq!(rig.view("POST", &at, body).await.0, 200);
    };
    let (started, ()) = tokio::join!(rig.begin(json!({"taken_over": areas})), said);
    assert_eq!(started.0, 502);
    let list = rig.list(&id).await;
    assert_eq!(list["about"]["running"], "setting_up");
    assert!(list.get("setup").is_none());
    assert!(list["messages"].to_string().contains("And the door"));
}

/// What the phone app reads of a set-up, from the routes themselves, as the list in
/// `routes::lists` is. `UPDATE_MOBILE_FIXTURES=1` writes it.
#[tokio::test]
async fn the_phone_app_reads_a_set_up_as_it_is_sent() {
    let rig = Rig::new().await;
    rig.mini.lock().unwrap().found = crate::fleet::proto::SetupFound {
        reaches: true,
        plugin: false,
        github: crate::fleet::proto::Github::SignedOut,
        untrusted: Some("/w/shop".into()),
        ..Default::default()
    };
    let ask = json!({"project": "acme/shop"});
    let (_, check) = rig.view("POST", "/assistants/check", ask).await;
    let (_, started) = rig.begin(json!({})).await;
    let id = started["id"].as_str().unwrap().to_owned();
    let s = started["session"].as_str().unwrap().to_owned();
    rig.tool(&s, true, LOOK, json!({})).await.unwrap();
    let mut proposed = page();
    proposed["from"] = json!("3 open issues");
    proposed["stages"][0]["kinds"] = json!(["bug"]);
    proposed["levels"][0]["suggests"] = json!("all");
    proposed["found"][0]["link"] = json!("https://github.com/acme/shop/issues/7");
    rig.tool(&s, true, PAGE, proposed.clone()).await.unwrap();
    let body = json!({"text": "We release on Fridays", "send_id": "1"});
    let at = format!("/lists/{id}/setup/wrong");
    assert_eq!(rig.view("POST", &at, body).await.0, 200);
    rig.tool(&s, true, SHOW, json!({})).await.unwrap();
    rig.tool(&s, true, PAGE, proposed).await.unwrap();
    let list = rig.list(&id).await;
    let (_, heads) = rig.view("GET", "/lists", json!({})).await;

    let root = FilePath::new(env!("CARGO_MANIFEST_DIR"));
    let dir = root.join("apps/mobile/core/src/commonTest/fixtures");
    for (name, mut v) in [
        ("assistant_check", check),
        ("assistant_started", started),
        ("list_setup", list),
        ("list_heads", heads),
    ] {
        steady(&mut v, &id);
        let text = serde_json::to_string_pretty(&v).unwrap() + "\n";
        let path = dir.join(format!("{name}.json"));
        if std::env::var_os("UPDATE_MOBILE_FIXTURES").is_some() {
            std::fs::write(&path, &text).unwrap();
        }
        assert!(
            std::fs::read_to_string(&path).unwrap_or_default() == text,
            "{name}: run UPDATE_MOBILE_FIXTURES=1 cargo test --lib the_phone_app_reads and mend the app"
        );
    }
}

/// The same from run to run: the clock and the list's id are not.
fn steady(v: &mut Value, id: &str) {
    match v {
        Value::Number(n) if n.as_u64().is_some_and(|n| n > 1_000_000_000_000) => {
            *v = json!(1_796_073_776_760u64);
        }
        Value::String(s) => *s = s.replace(id, "l1"),
        Value::Array(all) => all.iter_mut().for_each(|v| steady(v, id)),
        Value::Object(all) => all.values_mut().for_each(|v| steady(v, id)),
        _ => {}
    }
}
