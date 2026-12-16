//! The fleet server over real TLS on a loopback port, in this process.

use std::process::Command;
use std::time::Duration;

use pooltime::fleet::proto::{
    Cleanup, Command as FleetCommand, CommandInfo, CommandResult, Load, MachineReport,
    QueuedCommand, Repo, Resources, SessionInfo, SessionState, ShareStatus, Snapshot, WorktreeInfo,
    ACKS_HEADER, PROTOCOL_VERSION, VERSION_HEADER,
};
use pooltime::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
use pooltime::fleet::server::{self, FleetState, Settings};
use pooltime::fleet::tls;
use serde_json::{json, Value};

use crate::support::procs;

pub(crate) struct Fleet {
    _dir: tempfile::TempDir,
    pub(crate) base: String,
    pub(crate) client: reqwest::Client,
    pub(crate) auth: std::sync::Arc<FleetState>,
    pub(crate) fingerprint: String,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fleet {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub(crate) async fn start(settings: Settings) -> Fleet {
    start_in(|_| settings).await
}

/// [`start`] with settings that may use the server's own data dir (an uploads folder).
pub(crate) async fn start_in(settings: impl FnOnce(&std::path::Path) -> Settings) -> Fleet {
    let dir = tempfile::tempdir().unwrap();
    let settings = settings(dir.path());
    let material = tls::load_or_create(&dir.path().join("tls"), None).unwrap();
    let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
    let state = FleetState::new(auth, settings);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = server::router(state.clone());
    let cfg = tls::server_config(&material).unwrap();
    let server = tokio::spawn(async move {
        let _ = server::serve(listener, cfg, router).await;
    });
    Fleet {
        _dir: dir,
        base: format!("https://127.0.0.1:{port}"),
        client: tls::pinned_client(&material.cert_pem).unwrap(),
        auth: state,
        fingerprint: material.fingerprint,
        server,
    }
}

impl Fleet {
    fn code(&self, role: Role, name: &str) -> String {
        let s = self
            .auth
            .auth
            .create_join_code(
                role,
                name,
                JOIN_TTL,
                &self.base,
                CodeTrust::Pinned(&self.fingerprint),
            )
            .unwrap();
        JoinCode::decode(&s).unwrap().code
    }

    pub(crate) async fn join(&self, role: Role, name: &str) -> String {
        let r = self
            .req(
                "POST",
                "/fleet/v1/join",
                None,
                Some(json!({"code": self.code(role, name)})),
            )
            .await;
        assert_eq!(r.status(), 200);
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["role"], role.as_str());
        assert_eq!(v["name"], name);
        v["token"].as_str().unwrap().to_string()
    }

    pub(crate) async fn req(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> reqwest::Response {
        let mut b = self
            .client
            .request(method.parse().unwrap(), format!("{}{path}", self.base))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string());
        if let Some(t) = token {
            b = b.bearer_auth(t);
        }
        if let Some(body) = body {
            b = b.json(&body);
        }
        b.send().await.unwrap()
    }

    pub(crate) async fn report(&self, token: &str, r: &MachineReport) -> reqwest::Response {
        self.req(
            "POST",
            "/fleet/v1/report",
            Some(token),
            Some(serde_json::to_value(r).unwrap()),
        )
        .await
    }

    async fn snapshot(&self, token: &str) -> Snapshot {
        self.req("GET", "/fleet/v1/sessions", Some(token), None)
            .await
            .json()
            .await
            .unwrap()
    }
}

pub(crate) fn machine(name: &str, repos: &[&str], active: usize) -> MachineReport {
    MachineReport {
        protocol: PROTOCOL_VERSION,
        machine: name.into(),
        host: format!("{name}.local"),
        user: "x".into(),
        ssh: Some(format!("x@{name}.local")),
        claude_cmd: Some("claude".into()),
        capabilities: vec!["dispatch".into(), "stop".into(), "remove".into()],
        repos: repos
            .iter()
            .map(|r| Repo {
                name: r.to_string(),
                path: format!("/r/{r}"),
                project: Some(format!("acme/{r}")),
            })
            .collect(),
        load: Load {
            cores: 8,
            ..Default::default()
        },
        sessions: (0..active)
            .map(|i| SessionInfo {
                session_id: format!("{name}-s{i}"),
                name: format!("job {i}"),
                state: SessionState::Working,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn join_report_and_sessions_are_visible_to_a_view() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    assert_eq!(
        f.report(&m, &machine("mini", &["app"], 2)).await.status(),
        204
    );
    let snap = f.snapshot(&v).await;
    assert_eq!(snap.machines.len(), 1);
    assert_eq!(snap.machines[0].name, "mini");
    assert_eq!(snap.machines[0].ssh.as_deref(), Some("x@mini.local"));
    assert!(snap.machines[0].online);
    assert_eq!(snap.sessions.len(), 2);
    assert_eq!(snap.sessions[0].machine, "mini");
}

#[tokio::test]
async fn resources_and_version_reach_the_snapshot() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    let mut r = machine("mini", &["app"], 0);
    r.pooltime_version = Some("9.9.9".into());
    r.resources = Resources {
        disk_free_bytes: Some(40 << 30),
        disk_total_bytes: Some(500 << 30),
        mem_total_bytes: Some(32 << 30),
        worktrees: vec![WorktreeInfo {
            repo: "app".into(),
            path: "/r/app/.wt/a".into(),
            branch: Some("feat/a".into()),
            bytes: Some(3 << 30),
            merged: true,
            idle_secs: Some(200_000),
            removable: true,
            ..Default::default()
        }],
        cleaned: vec![Cleanup {
            at: 1_796_000_000_000,
            path: "/r/app/.wt/b".into(),
            bytes: 1 << 30,
            reason: "merged, clean, idle 3d".into(),
        }],
        reclaimable_bytes: Some(3 << 30),
        commands: vec![CommandInfo {
            name: "deploy".into(),
            kind: "command".into(),
            description: "Ship it".into(),
            repo: Some("app".into()),
        }],
        share: Some(ShareStatus {
            dir: "/mnt/claude".into(),
            online: true,
            linked: 4,
            ..Default::default()
        }),
    };
    assert_eq!(f.report(&m, &r).await.status(), 204);
    let snap = f.snapshot(&v).await;
    assert_eq!(snap.machines[0].resources, r.resources);
    assert_eq!(snap.machines[0].pooltime_version.as_deref(), Some("9.9.9"));
}

#[tokio::test]
async fn an_old_agent_without_resources_still_reports() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "old").await;
    let v = f.join(Role::View, "laptop").await;
    let mut body = serde_json::to_value(machine("old", &["app"], 0)).unwrap();
    let obj = body.as_object_mut().unwrap();
    obj.remove("resources");
    obj.remove("pooltime_version");
    let resp = f
        .req("POST", "/fleet/v1/report", Some(&m), Some(body))
        .await;
    assert_eq!(resp.status(), 204);
    let snap = f.snapshot(&v).await;
    assert_eq!(snap.machines[0].resources, Resources::default());
    assert_eq!(snap.machines[0].pooltime_version, None);
}

#[tokio::test]
async fn a_join_code_works_once() {
    let f = start(Settings::default()).await;
    let code = f.code(Role::View, "laptop");
    let body = json!({"code": code});
    assert_eq!(
        f.req("POST", "/fleet/v1/join", None, Some(body.clone()))
            .await
            .status(),
        200
    );
    assert_eq!(
        f.req("POST", "/fleet/v1/join", None, Some(body))
            .await
            .status(),
        403
    );
}

#[tokio::test]
async fn dispatch_goes_to_the_lowest_score_and_the_result_flows_back() {
    let f = start(Settings::default()).await;
    let busy = f.join(Role::Machine, "busy").await;
    let idle = f.join(Role::Machine, "idle").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&busy, &machine("busy", &["app"], 6)).await;
    f.report(&idle, &machine("idle", &["app"], 1)).await;

    let poll = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/commands?wait=10", f.base),
            idle.clone(),
        );
        tokio::spawn(async move {
            client
                .get(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .json::<Vec<QueuedCommand>>()
                .await
                .unwrap()
        })
    };
    let dispatch = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/dispatch", f.base),
            v.clone(),
        );
        tokio::spawn(async move {
            client
                .post(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                // By GitHub project, as the view sends it: the agent gets its own repo name.
                .json(&json!({"repo": "acme/app", "subdir": "backend", "name": "fix", "prompt": "do it"}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    let cmds = poll.await.unwrap();
    assert_eq!(cmds.len(), 1);
    assert!(
        matches!(&cmds[0].command, FleetCommand::Dispatch { repo, name, subdir, .. }
            if repo == "app" && name == "fix" && subdir.as_deref() == Some("backend"))
    );
    let result = CommandResult {
        ok: true,
        session_id: Some("new-session".into()),
        ..Default::default()
    };
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    assert_eq!(
        f.req("POST", &path, Some(&busy), Some(json!(result)))
            .await
            .status(),
        404
    );
    assert_eq!(
        f.req("POST", &path, Some(&idle), Some(json!(result)))
            .await
            .status(),
        204
    );
    let out = dispatch.await.unwrap();
    assert_eq!(out["machine"], "idle");
    assert_eq!(out["result"]["session_id"], "new-session");
}

#[tokio::test]
async fn a_dispatch_whose_caller_hangs_up_is_withdrawn() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&m, &machine("mini", &["app"], 0)).await;
    let dispatch = {
        let (client, url) = (f.client.clone(), format!("{}/fleet/v1/dispatch", f.base));
        tokio::spawn(async move {
            let _ = client
                .post(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(v)
                .json(&json!({"repo": "app", "name": "fix", "prompt": "do it"}))
                .send()
                .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    dispatch.abort();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let cmds: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=0", Some(&m), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(cmds.is_empty(), "queued command outlived its caller");
}

#[tokio::test]
async fn dispatch_errors_name_the_problem() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&m, &machine("mini", &["app"], 0)).await;
    let r = f
        .req(
            "POST",
            "/fleet/v1/dispatch",
            Some(&v),
            Some(json!({"repo": "nope", "name": "n", "prompt": "p"})),
        )
        .await;
    assert_eq!(r.status(), 409);
    assert!(r.text().await.unwrap().contains("no machine has repo nope"));
    let r = f
        .req(
            "POST",
            "/fleet/v1/dispatch",
            Some(&v),
            Some(json!({"repo": "app", "name": "n", "prompt": "p", "machine": "ghost"})),
        )
        .await;
    assert_eq!(r.status(), 404);
    for body in [
        json!({"repo": "app", "name": "n", "prompt": "  "}),
        json!({"repo": "app", "name": "n", "prompt": "p", "model": "--dangerously-skip"}),
    ] {
        let r = f
            .req("POST", "/fleet/v1/dispatch", Some(&v), Some(body))
            .await;
        assert_eq!(r.status(), 400);
    }
    // This agent predates models: refused instead of quietly ignoring the model.
    let r = f
        .req(
            "POST",
            "/fleet/v1/dispatch",
            Some(&v),
            Some(json!({"repo": "app", "name": "n", "prompt": "p", "model": "haiku"})),
        )
        .await;
    assert_eq!(r.status(), 409);
    let r = f
        .req(
            "POST",
            "/fleet/v1/dispatch",
            Some(&v),
            Some(json!({"repo": "app", "name": "n", "prompt": "p", "model": "haiku", "machine": "mini"})),
        )
        .await;
    assert_eq!(r.status(), 409);
    assert!(r.text().await.unwrap().contains("does not support"));
}

#[tokio::test]
async fn stop_routes_to_the_machine_holding_the_session() {
    let f = start(Settings::default()).await;
    let a = f.join(Role::Machine, "a").await;
    let b = f.join(Role::Machine, "b").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&a, &machine("a", &["app"], 1)).await;
    f.report(&b, &machine("b", &["app"], 1)).await;
    let stop = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/sessions/b-s0/stop", f.base),
            v.clone(),
        );
        tokio::spawn(async move {
            client
                .post(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    let cmds: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=10", Some(&b), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        cmds[0].command,
        FleetCommand::Stop {
            session_id: "b-s0".into()
        }
    );
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    f.req(
        "POST",
        &path,
        Some(&b),
        Some(json!(CommandResult {
            ok: true,
            ..Default::default()
        })),
    )
    .await;
    assert_eq!(stop.await.unwrap()["machine"], "b");
    let r = f
        .req("POST", "/fleet/v1/sessions/unknown/remove", Some(&v), None)
        .await;
    assert_eq!(r.status(), 404);
}

#[tokio::test]
async fn an_acking_agent_gets_a_lost_command_again_and_an_old_one_gets_it_once() {
    let f = start(Settings::default()).await;
    let b = f.join(Role::Machine, "b").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&b, &machine("b", &["app"], 1)).await;
    let stop = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/sessions/b-s0/stop", f.base),
            v.clone(),
        );
        tokio::spawn(async move {
            client
                .post(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    let poll = |q: String| {
        let (f, b) = (&f, b.clone());
        async move {
            let r = f
                .req("GET", &format!("/fleet/v1/commands?{q}"), Some(&b), None)
                .await;
            let acked = r.headers().contains_key(ACKS_HEADER);
            (acked, r.json::<Vec<QueuedCommand>>().await.unwrap())
        }
    };
    let (acked, first) = poll("wait=10&ack=".into()).await;
    assert!(acked, "a server that tracks acks says so");
    assert_eq!(first.len(), 1);
    // That answer was lost: the next poll acks nothing and gets the command again.
    let (_, again) = poll("wait=0&ack=".into()).await;
    assert_eq!(again, first);
    let acked_poll = format!("wait=0&ack={}", first[0].id);
    assert!(poll(acked_poll).await.1.is_empty());
    // An old agent's poll (no `ack`) has no header and gets nothing already acked.
    let (acked, none) = poll("wait=0".into()).await;
    assert!(!acked);
    assert!(none.is_empty());
    let path = format!("/fleet/v1/commands/{}/result", first[0].id);
    let ok = json!(CommandResult {
        ok: true,
        ..Default::default()
    });
    assert_eq!(f.req("POST", &path, Some(&b), Some(ok)).await.status(), 204);
    assert_eq!(stop.await.unwrap()["machine"], "b");
}

#[tokio::test]
async fn pin_routes_to_the_holder_and_needs_the_capability_and_a_body() {
    let f = start(Settings::default()).await;
    let a = f.join(Role::Machine, "a").await;
    let b = f.join(Role::Machine, "b").await;
    let v = f.join(Role::View, "laptop").await;
    let mut report_b = machine("b", &["app"], 1);
    report_b.capabilities.push("pin".into());
    f.report(&a, &machine("a", &["app"], 1)).await;
    f.report(&b, &report_b).await;

    // `a` cannot pin: it never listed the capability.
    let r = f
        .req(
            "POST",
            "/fleet/v1/sessions/a-s0/pin",
            Some(&v),
            Some(json!({"pinned": true})),
        )
        .await;
    assert_eq!(r.status(), 409);
    let r = f
        .req("POST", "/fleet/v1/sessions/b-s0/pin", Some(&v), None)
        .await;
    assert_eq!(r.status(), 400);

    let pin = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/sessions/b-s0/pin", f.base),
            v.clone(),
        );
        tokio::spawn(async move {
            client
                .post(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .json(&json!({"pinned": false}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    let cmds: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=10", Some(&b), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        cmds[0].command,
        FleetCommand::Pin {
            session_id: "b-s0".into(),
            pinned: false
        }
    );
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    f.req(
        "POST",
        &path,
        Some(&b),
        Some(json!(CommandResult {
            ok: true,
            ..Default::default()
        })),
    )
    .await;
    let out = pin.await.unwrap();
    assert_eq!(out["machine"], "b");
    assert_eq!(out["result"]["ok"], true);
}

#[tokio::test]
async fn rename_order_and_reply_route_to_the_holder_and_check_capability_and_body() {
    let f = start(Settings::default()).await;
    let a = f.join(Role::Machine, "a").await;
    let b = f.join(Role::Machine, "b").await;
    let v = f.join(Role::View, "laptop").await;
    let mut report_b = machine("b", &["app"], 1);
    report_b
        .capabilities
        .extend(["rename".into(), "order".into(), "reply".into()]);
    f.report(&a, &machine("a", &["app"], 1)).await;
    f.report(&b, &report_b).await;

    let cases = [
        (
            "rename",
            json!({"name": "  tidy name "}),
            FleetCommand::Rename {
                session_id: "b-s0".into(),
                name: "tidy name".into(),
            },
        ),
        (
            "order",
            json!({"order": 1_796_109_999_999u64}),
            FleetCommand::SetOrder {
                session_id: "b-s0".into(),
                order: 1_796_109_999_999,
            },
        ),
        (
            "reply",
            json!({"text": "go on"}),
            FleetCommand::Reply {
                session_id: "b-s0".into(),
                text: "go on".into(),
                images: vec![],
            },
        ),
    ];
    for (action, body, want) in cases {
        // `a` never listed the capability.
        let r = f
            .req(
                "POST",
                &format!("/fleet/v1/sessions/a-s0/{action}"),
                Some(&v),
                Some(body.clone()),
            )
            .await;
        assert_eq!(r.status(), 409, "{action}");
        let path = format!("/fleet/v1/sessions/b-s0/{action}");
        let r = f.req("POST", &path, Some(&v), None).await;
        assert_eq!(r.status(), 400, "{action}");
        let r = f.req("POST", &path, Some(&a), Some(body.clone())).await;
        assert_eq!(r.status(), 403, "{action} needs a view token");

        let sent = {
            let (client, url, token) = (f.client.clone(), format!("{}{path}", f.base), v.clone());
            tokio::spawn(async move {
                client
                    .post(url)
                    .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                    .bearer_auth(token)
                    .json(&body)
                    .send()
                    .await
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            })
        };
        let cmds: Vec<QueuedCommand> = f
            .req("GET", "/fleet/v1/commands?wait=10", Some(&b), None)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(cmds[0].command, want);
        f.req(
            "POST",
            &format!("/fleet/v1/commands/{}/result", cmds[0].id),
            Some(&b),
            Some(json!(CommandResult {
                ok: true,
                ..Default::default()
            })),
        )
        .await;
        let out = sent.await.unwrap();
        assert_eq!(out["machine"], "b");
        assert_eq!(out["result"]["ok"], true);
    }

    for (action, body) in [
        ("rename", json!({"name": "  "})),
        ("reply", json!({"text": ""})),
        ("order", json!({"order": -1})),
        ("order", json!({"order": "soon"})),
    ] {
        let r = f
            .req(
                "POST",
                &format!("/fleet/v1/sessions/b-s0/{action}"),
                Some(&v),
                Some(body.clone()),
            )
            .await;
        assert_eq!(r.status(), 400, "{action} {body}");
    }
}

#[tokio::test]
async fn a_silent_machine_goes_offline_and_its_sessions_drop() {
    let f = start(Settings {
        stale_after: Duration::from_millis(400),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&m, &machine("mini", &["app"], 1)).await;
    assert_eq!(f.snapshot(&v).await.sessions.len(), 1);
    tokio::time::sleep(Duration::from_millis(700)).await;
    let snap = f.snapshot(&v).await;
    assert!(snap.sessions.is_empty());
    assert!(!snap.machines[0].online);
    let r = f
        .req(
            "POST",
            "/fleet/v1/dispatch",
            Some(&v),
            Some(json!({"repo": "app", "name": "n", "prompt": "p"})),
        )
        .await;
    assert_eq!(r.status(), 409);
    f.report(&m, &machine("mini", &["app"], 1)).await;
    assert!(f.snapshot(&v).await.machines[0].online);
}

#[tokio::test]
async fn roles_are_enforced() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    let admin = f.join(Role::Admin, "boss").await;
    assert_eq!(f.report(&v, &machine("laptop", &[], 0)).await.status(), 403);
    assert_eq!(f.report(&m, &machine("other", &[], 0)).await.status(), 403);
    let dispatch = json!({"repo": "app", "name": "n", "prompt": "p"});
    assert_eq!(
        f.req("POST", "/fleet/v1/dispatch", Some(&m), Some(dispatch))
            .await
            .status(),
        403
    );
    assert_eq!(
        f.req("GET", "/fleet/v1/sessions", Some(&m), None)
            .await
            .status(),
        403
    );
    assert_eq!(
        f.req("GET", "/fleet/v1/commands", Some(&v), None)
            .await
            .status(),
        403
    );
    assert_eq!(
        f.req("GET", "/fleet/v1/sessions", Some(&admin), None)
            .await
            .status(),
        200
    );
    assert_eq!(
        f.req("GET", "/fleet/v1/sessions", None, None)
            .await
            .status(),
        401
    );
    assert_eq!(
        f.req("GET", "/fleet/v1/sessions", Some("bogus"), None)
            .await
            .status(),
        401
    );
    f.auth.auth.revoke("laptop").unwrap();
    assert_eq!(
        f.req("GET", "/fleet/v1/sessions", Some(&v), None)
            .await
            .status(),
        401
    );
}

#[tokio::test]
async fn a_missing_or_wrong_protocol_header_is_426() {
    let f = start(Settings::default()).await;
    let url = format!("{}/fleet/v1/sessions", f.base);
    let r = f.client.get(&url).send().await.unwrap();
    assert_eq!(r.status(), 426);
    assert!(r.text().await.unwrap().contains("protocol 1"));
    let r = f
        .client
        .get(&url)
        .header(VERSION_HEADER, "99")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 426);
}

#[tokio::test]
async fn blobs_are_reserved() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    assert_eq!(
        f.req("GET", "/fleet/v1/blobs/abc", Some(&m), None)
            .await
            .status(),
        501
    );
}

#[tokio::test]
async fn events_send_a_snapshot_then_each_change() {
    use futures_util::StreamExt;
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    let resp = f.req("GET", "/fleet/v1/events", Some(&v), None).await;
    assert_eq!(resp.status(), 200);
    let mut stream = resp.bytes_stream();
    let mut next = async || {
        let chunk = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("an event")
            .unwrap()
            .unwrap();
        String::from_utf8(chunk.to_vec()).unwrap()
    };
    let first = next().await;
    assert!(first.starts_with("event: snapshot\ndata: "), "{first}");
    f.report(&m, &machine("mini", &["app"], 1)).await;
    let second = next().await;
    assert!(
        second.contains("\"mini\"") && second.contains("mini-s0"),
        "{second}"
    );
}

#[tokio::test]
async fn a_waiting_poll_wakes_on_dispatch_and_the_answer_lists_the_session_at_once() {
    use futures_util::StreamExt;
    // A poll re-checks its queue every third of `stale_after` anyway: make that 20 s, so an
    // answer well inside it can only come from the dispatch waking the poll.
    let f = start(Settings {
        stale_after: Duration::from_secs(60),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&m, &machine("mini", &["app"], 0)).await;
    let resp = f.req("GET", "/fleet/v1/events", Some(&v), None).await;
    let mut stream = resp.bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    assert!(first.starts_with(b"event: snapshot"));

    // The agent's long poll is already waiting when the view asks for a session.
    let poll = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/commands?wait=25&ack=", f.base),
            m.clone(),
        );
        tokio::spawn(async move {
            client
                .get(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .json::<Vec<QueuedCommand>>()
                .await
                .unwrap()
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    let asked = std::time::Instant::now();
    let dispatch = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/dispatch", f.base),
            v.clone(),
        );
        tokio::spawn(async move {
            client
                .post(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .json(
                    &json!({"repo": "app", "name": "fix", "prompt": "do it", "client_ref": "v9-1"}),
                )
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    let cmds = poll.await.unwrap();
    // Woken by the dispatch, not by the poll's next re-check (20 s).
    assert!(
        asked.elapsed() < Duration::from_secs(10),
        "{:?}",
        asked.elapsed()
    );
    assert!(matches!(
        &cmds[0].command,
        FleetCommand::Dispatch { client_ref: Some(r), .. } if r == "v9-1"
    ));
    let row = SessionInfo {
        session_id: "new-session".into(),
        job_id: "abcd1234".into(),
        name: "fix".into(),
        client_ref: Some("v9-1".into()),
        state: SessionState::Working,
        ..Default::default()
    };
    let result = CommandResult {
        ok: true,
        job_id: Some("abcd1234".into()),
        session_id: Some("new-session".into()),
        session: Some(row),
        ..Default::default()
    };
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    assert_eq!(
        f.req("POST", &path, Some(&m), Some(json!(result)))
            .await
            .status(),
        204
    );
    let out = dispatch.await.unwrap();
    assert_eq!(out["result"]["session"]["client_ref"], "v9-1");
    // The views hear of it without waiting for the machine's next report.
    let mut text = String::new();
    while !text.contains("new-session") {
        let chunk = tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .expect("a snapshot listing the new session")
            .unwrap()
            .unwrap();
        text = String::from_utf8(chunk.to_vec()).unwrap();
    }
    assert!(text.contains("\"client_ref\":\"v9-1\""), "{text}");
    let snap = f.snapshot(&v).await;
    assert_eq!(snap.sessions.len(), 1);
    assert_eq!(snap.sessions[0].machine, "mini");
}

#[test]
fn server_commands_print_join_codes_and_list_tokens() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        procs::output(
            Command::new(env!("CARGO_BIN_EXE_pooltime"))
                .env("POOLTIME_HOME", home.path())
                .env("HOME", home.path())
                .args(args),
        )
    };
    let out = run(&["server", "add-machine", "mini", "--port", "4000"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let code = JoinCode::decode(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
    assert_eq!(code.url, "https://127.0.0.1:4000");
    assert_eq!(code.fingerprint.len(), 64);
    let out = run(&[
        "server",
        "add-view",
        "me",
        "--admin",
        "--url",
        "https://h:1",
    ]);
    assert!(out.status.success());
    let tokens = String::from_utf8(run(&["server", "tokens"]).stdout).unwrap();
    assert!(
        tokens.contains("mini") && tokens.contains("admin"),
        "{tokens}"
    );
    assert_eq!(run(&["server", "revoke", "mini"]).status.code(), Some(1));

    // System trust: a `ptj2.` code with no fingerprint, only for an https host name.
    let out = run(&[
        "server",
        "add-view",
        "phone",
        "--trust",
        "system",
        "--url",
        "https://fleet.example.com",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("ptj2."), "{text}");
    let code = JoinCode::decode(text.trim()).unwrap();
    assert_eq!(code.url, "https://fleet.example.com");
    assert_eq!(
        code.trust_mode(),
        pooltime::fleet::server::auth::CodeTrust::System
    );
    let out = run(&["server", "add-machine", "m2", "--trust", "system"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs --url"));
    let out = run(&[
        "server",
        "add-machine",
        "m2",
        "--trust",
        "system",
        "--url",
        "https://203.0.113.7",
    ]);
    assert!(!out.status.success());
}

#[tokio::test]
async fn a_joining_machine_gets_its_own_pool_key_and_a_view_does_not() {
    let f = start(Settings {
        inference_url: Some("http://pool.lan:3460".into()),
        ..Settings::default()
    })
    .await;
    let code = |role, name| {
        f.auth
            .auth
            .create_join_code(
                role,
                name,
                JOIN_TTL,
                &f.base,
                CodeTrust::Pinned(&f.fingerprint),
            )
            .unwrap()
    };
    let machine = pooltime::fleet::join::redeem(&code(Role::Machine, "mini"))
        .await
        .unwrap();
    let (url, key) = machine.inference.expect("a machine gets the pool");
    assert_eq!(url, "http://pool.lan:3460");
    assert_eq!(f.auth.auth.proxy_key_owner(&key).as_deref(), Some("mini"));
    let view = pooltime::fleet::join::redeem(&code(Role::View, "laptop"))
        .await
        .unwrap();
    assert!(view.inference.is_none());
}

#[tokio::test]
async fn an_admin_reaches_the_pools_status_and_sign_in_through_the_fleet() {
    let dir = tempfile::tempdir().unwrap();
    let hosted = server::Hosted::open(dir.path(), &pooltime::config::FleetCfg::default()).unwrap();
    let pool = crate::support::Pool::new();
    let booted = pool
        .boot(crate::support::Boot {
            fleet: Some(hosted.clone()),
            ..crate::support::Boot::default()
        })
        .await;
    hosted.set_pool(
        pooltime::server::router(booted.app.clone()),
        booted.app.mgmt_key.clone(),
        booted.addr.port(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "https://127.0.0.1:{}",
        listener.local_addr().unwrap().port()
    );
    let fleet = tokio::spawn(hosted.clone().serve_on(listener));
    let pem = std::fs::read_to_string(dir.path().join("tls").join("cert.pem")).unwrap();
    let token = |role, name| {
        let code = hosted
            .auth
            .create_join_code(
                role,
                name,
                JOIN_TTL,
                &base,
                CodeTrust::Pinned(&hosted.fingerprint),
            )
            .unwrap();
        hosted
            .auth
            .redeem(&JoinCode::decode(&code).unwrap().code)
            .unwrap()
            .0
    };
    let client = |t: String| {
        pooltime::cli::client::Client::via_fleet(&base, tls::pinned_client(&pem).unwrap(), t)
    };
    let admin = client(token(Role::Admin, "me"));

    let status = admin.get("/api/v1/status").await.unwrap();
    assert!(status["pool"].is_object(), "{status}");
    let started = admin
        .post("/api/v1/accounts/remote1/login", json!({"mode": "paste"}))
        .await
        .unwrap();
    assert!(started["authorize_url"]
        .as_str()
        .unwrap()
        .starts_with("https://"));
    let id = started["signin_id"].as_str().unwrap();
    let pending = admin.get(&format!("/api/v1/signin/{id}")).await.unwrap();
    assert_eq!(pending["status"], "pending");

    // Off the list, and a view token, are refused.
    assert!(admin.delete("/api/v1/accounts/remote1").await.is_err());
    let view = client(token(Role::View, "laptop"));
    assert!(view.get("/api/v1/status").await.is_err());
    fleet.abort();
}

#[tokio::test]
async fn peek_routes_to_the_holder_needs_the_capability_and_returns_the_peek() {
    let f = start(Settings::default()).await;
    let old = f.join(Role::Machine, "old").await;
    let new = f.join(Role::Machine, "new").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&old, &machine("old", &["app"], 1)).await;
    let mut m = machine("new", &["app"], 1);
    m.capabilities.push("peek".into());
    f.report(&new, &m).await;
    // An agent that predates peek is refused up front.
    let r = f
        .req("POST", "/fleet/v1/sessions/old-s0/peek", Some(&v), None)
        .await;
    assert_eq!(r.status(), 409);
    let peek = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/sessions/new-s0/peek", f.base),
            v.clone(),
        );
        tokio::spawn(async move {
            client
                .post(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .json(&json!({"tools": 500}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    let cmds: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=10", Some(&new), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        cmds[0].command,
        FleetCommand::Peek {
            session_id: "new-s0".into(),
            tools: Some(50),
        }
    );
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    let result = json!({"ok": true, "peek": {"last_text": "done?", "transcript": true}});
    f.req("POST", &path, Some(&new), Some(result)).await;
    let out = peek.await.unwrap();
    assert_eq!(out["machine"], "new");
    assert_eq!(out["result"]["peek"]["last_text"], "done?");
}

/// The phone app's chat: an admin's `POST /fleet/v1/pool/v1/messages` reaches the pool's real
/// inference route as the fleet client `view:<name>` (past its proxy key, without the management
/// key or the fleet token), and the SSE answer streams back before upstream ends its body.
#[tokio::test]
async fn an_admin_streams_chat_through_the_pool_passthrough() {
    use crate::support::fake_anthropic::{FakeAnthropic, Hold, Reply, MESSAGES};
    use futures_util::StreamExt;

    let fake = FakeAnthropic::start().await;
    let frame =
        |name: &str, data: Value| (Duration::ZERO, format!("event: {name}\ndata: {data}\n\n"));
    fake.script(
        MESSAGES,
        vec![Reply::sse(vec![
            frame(
                "message_start",
                json!({"type": "message_start", "message": {"id": "msg_p", "type": "message",
                       "role": "assistant", "model": "claude", "content": [],
                       "usage": {"input_tokens": 1, "output_tokens": 1}}}),
            ),
            frame(
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": "hello from the pool"}}),
            ),
            frame("message_stop", json!({"type": "message_stop"})),
        ])
        // Upstream keeps the body open: only a streamed passthrough delivers the events now.
        .hold(Hold::For(Duration::from_secs(10)))],
    );
    let dir = tempfile::tempdir().unwrap();
    let hosted = server::Hosted::open(dir.path(), &pooltime::config::FleetCfg::default()).unwrap();
    let pool = crate::support::Pool::new();
    let (policy, _) = crate::support::fast_policy();
    let booted = pool
        .boot(crate::support::Boot {
            fleet: Some(hosted.clone()),
            proxy_key: Some("pool-proxy-key".into()),
            ..crate::support::Boot::default()
                .provider(std::sync::Arc::new(pool.provider(&fake, policy)))
        })
        .await;
    hosted.set_pool(
        pooltime::server::router(booted.app.clone()),
        booted.app.mgmt_key.clone(),
        booted.addr.port(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "https://127.0.0.1:{}",
        listener.local_addr().unwrap().port()
    );
    let fleet = tokio::spawn(hosted.clone().serve_on(listener));
    let pem = std::fs::read_to_string(dir.path().join("tls").join("cert.pem")).unwrap();
    let http = tls::pinned_client(&pem).unwrap();
    let token = |role, name| {
        let code = hosted
            .auth
            .create_join_code(
                role,
                name,
                JOIN_TTL,
                &base,
                CodeTrust::Pinned(&hosted.fingerprint),
            )
            .unwrap();
        hosted
            .auth
            .redeem(&JoinCode::decode(&code).unwrap().code)
            .unwrap()
            .0
    };
    let body = json!({"model": "claude-sonnet-4-5", "max_tokens": 64, "stream": true,
                      "messages": [{"role": "user", "content": "hi"}]});
    let chat = |t: &str| {
        http.post(format!("{base}/fleet/v1/pool/v1/messages"))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .header("anthropic-version", "2023-06-01")
            .bearer_auth(t)
            .json(&body)
            .send()
    };

    // A plain view token may not spend pool quota.
    let view = token(Role::View, "laptop");
    assert_eq!(chat(&view).await.unwrap().status(), 403);
    assert!(fake.requests_to(MESSAGES).is_empty());

    let admin = token(Role::Admin, "me");
    let resp = chat(&admin).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
    let mut stream = resp.bytes_stream();
    let mut got = String::new();
    while !got.contains("event: message_stop") {
        let chunk = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("events stream back while upstream is still open")
            .expect("more body")
            .unwrap();
        got.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    assert!(got.contains("hello from the pool"), "{got}");
    drop(stream);

    // Upstream got the account's credential, never the fleet token, the management key or the
    // fleet protocol header.
    let sent = &fake.requests_to(MESSAGES)[0];
    let headers = format!("{:?}", sent.headers);
    assert!(!headers.contains(&admin), "{headers}");
    assert!(!headers.contains(&booted.app.mgmt_key), "{headers}");
    assert!(sent.header(VERSION_HEADER).is_none(), "{headers}");
    assert_eq!(
        sent.header("authorization"),
        Some(format!("Bearer {}", crate::support::ACCESS).as_str())
    );
    // The journal names the phone like a fleet machine.
    crate::support::eventually("journal row with the fleet client", async || {
        pool.store
            .read(|c| pooltime::store::journal::list(c, false, 10))
            .unwrap()
            .iter()
            .any(|r| r.request.client.as_deref() == Some("view:me"))
    })
    .await;

    // The model list too (the route has no proxy-key guard; the view is refused all the same).
    let models = |t: &str| {
        http.get(format!("{base}/fleet/v1/pool/v1/models"))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(t)
            .send()
    };
    assert_eq!(models(&view).await.unwrap().status(), 403);
    let list: Value = models(&admin).await.unwrap().json().await.unwrap();
    assert!(list["data"].is_array(), "{list}");
    fleet.abort();
}

#[tokio::test]
async fn an_idle_event_stream_sends_keepalive_comments() {
    use futures_util::StreamExt;
    let f = start(Settings {
        sse_keepalive: Duration::from_millis(300),
        ..Settings::default()
    })
    .await;
    let v = f.join(Role::View, "phone").await;
    let resp = f.req("GET", "/fleet/v1/events", Some(&v), None).await;
    let mut stream = resp.bytes_stream();
    let mut parser = pooltime::sse::SseParser::new(pooltime::sse::DEFAULT_MAX_LINE);
    let mut next = async || {
        tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("bytes on an idle stream")
            .unwrap()
            .unwrap()
    };
    let first = parser.push(&next().await).unwrap();
    assert_eq!(first[0].event.as_deref(), Some("snapshot"));
    // Nothing changes: a comment follows, which SSE parsers (the view's) skip.
    let idle = next().await;
    assert_eq!(&idle[..], b": keepalive\n\n");
    let events = parser.push(&idle).unwrap();
    assert!(events.is_empty(), "{events:?}");
}

#[tokio::test]
async fn a_transcript_streams_history_then_the_agents_posts() {
    use futures_util::StreamExt;
    let f = start(Settings::default()).await;
    let old = f.join(Role::Machine, "old").await;
    let new = f.join(Role::Machine, "new").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&old, &machine("old", &["app"], 1)).await;
    let mut m = machine("new", &["app"], 1);
    m.capabilities
        .extend(["transcript".into(), "list_files".into()]);
    m.sessions[0].cwd = "/r/app".into();
    f.report(&new, &m).await;
    // An agent that predates transcripts is refused up front.
    let r = f
        .req(
            "GET",
            "/fleet/v1/sessions/old-s0/transcript",
            Some(&v),
            None,
        )
        .await;
    assert_eq!(r.status(), 409);

    let stream = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/sessions/new-s0/transcript", f.base),
            v.clone(),
        );
        tokio::spawn(async move {
            client
                .get(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
        })
    };
    let poll = async |token: &str| -> Vec<QueuedCommand> {
        f.req("GET", "/fleet/v1/commands?wait=10", Some(token), None)
            .await
            .json()
            .await
            .unwrap()
    };
    let cmds = poll(&new).await;
    assert_eq!(
        cmds[0].command,
        FleetCommand::Transcript {
            session_id: "new-s0".into(),
            before: None,
            after: None,
            limit: None,
            agent_id: None,
        }
    );
    let entry = |uuid: &str, text: &str| json!({"offset": 0, "uuid": uuid, "role": "user", "blocks": [{"type": "text", "text": text}]});
    let page = json!({"ok": true, "transcript": {"entries": [entry("u1", "hello")], "after": 100}});
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    f.req("POST", &path, Some(&new), Some(page)).await;
    let resp = stream.await.unwrap();
    assert_eq!(resp.status(), 200);
    let mut body = resp.bytes_stream();
    let mut next = async || {
        let chunk = tokio::time::timeout(Duration::from_secs(5), body.next())
            .await
            .expect("an event")
            .unwrap()
            .unwrap();
        String::from_utf8(chunk.to_vec()).unwrap()
    };
    let history = next().await;
    assert!(history.starts_with("event: history\n"), "{history}");
    assert!(history.contains("hello"), "{history}");

    // The view's stream takes a watch lease from where the history ended.
    let cmds = poll(&new).await;
    assert_eq!(
        cmds[0].command,
        FleetCommand::TranscriptWatch {
            session_id: "new-s0".into(),
            after: 100,
            lease_secs: 60,
        }
    );
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    f.req("POST", &path, Some(&new), Some(json!({"ok": true})))
        .await;

    // Only the machine holding the session may post to it.
    let push = json!({"entries": [entry("u2", "live line")], "after": 200});
    let r = f
        .req(
            "POST",
            "/fleet/v1/transcript/new-s0",
            Some(&old),
            Some(push.clone()),
        )
        .await;
    assert_eq!(r.status(), 403);
    let r = f
        .req(
            "POST",
            "/fleet/v1/transcript/new-s0",
            Some(&v),
            Some(push.clone()),
        )
        .await;
    assert_eq!(r.status(), 403);
    let r = f
        .req(
            "POST",
            "/fleet/v1/transcript/new-s0",
            Some(&new),
            Some(push),
        )
        .await;
    assert_eq!(r.status(), 204);
    let live = next().await;
    assert!(live.starts_with("event: entries\n"), "{live}");
    assert!(
        live.contains("live line") && live.contains("\"after\":200"),
        "{live}"
    );

    // Files for @ mentions come from the session's folder.
    let files = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/sessions/new-s0/files?q=red", f.base),
            v.clone(),
        );
        tokio::spawn(async move {
            client
                .get(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    let cmds = poll(&new).await;
    assert_eq!(
        cmds[0].command,
        FleetCommand::ListFiles {
            dir: "/r/app".into(),
            query: "red".into(),
        }
    );
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    f.req(
        "POST",
        &path,
        Some(&new),
        Some(json!({"ok": true, "files": ["src/redirect.rs"]})),
    )
    .await;
    assert_eq!(files.await.unwrap(), json!({"files": ["src/redirect.rs"]}));
}

/// A view's request in the background, answered as JSON with its status.
fn spawn_call(
    f: &Fleet,
    method: &'static str,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> tokio::task::JoinHandle<(u16, Value)> {
    let (client, url, token) = (
        f.client.clone(),
        format!("{}{path}", f.base),
        token.to_owned(),
    );
    tokio::spawn(async move {
        let mut req = client
            .request(method.parse().unwrap(), url)
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(token);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status().as_u16();
        (status, resp.json::<Value>().await.unwrap_or(Value::Null))
    })
}

#[tokio::test]
async fn rewind_points_and_rewinds_route_to_the_holder_and_need_the_capability() {
    let f = start(Settings::default()).await;
    let old = f.join(Role::Machine, "old").await;
    let new = f.join(Role::Machine, "new").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&old, &machine("old", &["app"], 1)).await;
    let mut m = machine("new", &["app"], 1);
    m.capabilities.push("rewind".into());
    f.report(&new, &m).await;
    // An agent that predates rewind is refused up front.
    let r = f
        .req(
            "GET",
            "/fleet/v1/sessions/old-s0/rewind-points",
            Some(&v),
            None,
        )
        .await;
    assert_eq!(r.status(), 409);
    let body = json!({"message_uuid": "u1", "mode": "both"});
    let r = f
        .req(
            "POST",
            "/fleet/v1/sessions/old-s0/rewind",
            Some(&v),
            Some(body.clone()),
        )
        .await;
    assert_eq!(r.status(), 409);
    // A machine token cannot ask; a bad body or mode is a 400 naming the shape.
    let r = f
        .req(
            "GET",
            "/fleet/v1/sessions/new-s0/rewind-points",
            Some(&new),
            None,
        )
        .await;
    assert_eq!(r.status(), 403);
    for bad in [
        json!({"mode": "both"}),
        json!({"message_uuid": "u1", "mode": "all"}),
        json!({"message_uuid": " ", "mode": "code"}),
    ] {
        let r = f
            .req(
                "POST",
                "/fleet/v1/sessions/new-s0/rewind",
                Some(&v),
                Some(bad.clone()),
            )
            .await;
        assert_eq!(r.status(), 400, "{bad}");
    }
    let poll = async || -> Vec<QueuedCommand> {
        f.req("GET", "/fleet/v1/commands?wait=10", Some(&new), None)
            .await
            .json()
            .await
            .unwrap()
    };

    let points = spawn_call(
        &f,
        "GET",
        "/fleet/v1/sessions/new-s0/rewind-points",
        &v,
        None,
    );
    let cmds = poll().await;
    assert_eq!(
        cmds[0].command,
        FleetCommand::RewindPoints {
            session_id: "new-s0".into()
        }
    );
    let answer = json!({"ok": true, "rewind_points": {"session_id": "new-s0", "supported": true, "busy": false,
        "points": [{"uuid": "u1", "text": "fix it", "files": ["a.rs"], "conversation": true, "code": true}]}});
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    f.req("POST", &path, Some(&new), Some(answer)).await;
    let (status, out) = points.await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(out["points"][0]["files"], json!(["a.rs"]));
    assert_eq!(out["supported"], true);

    let rewind = spawn_call(
        &f,
        "POST",
        "/fleet/v1/sessions/new-s0/rewind",
        &v,
        Some(json!({"message_uuid": "u1", "mode": "both", "force": true})),
    );
    let cmds = poll().await;
    assert_eq!(
        cmds[0].command,
        FleetCommand::Rewind {
            session_id: "new-s0".into(),
            message_uuid: "u1".into(),
            mode: "both".into(),
            force: true,
            dry_run: false,
        }
    );
    let answer = json!({"ok": true, "rewind": {"mode": "both", "message_uuid": "u1", "prompt": "fix it",
        "restore": ["a.rs"], "delete": [], "safety_ref": "refs/pooltime/rewind/new-s0/20261213T100000Z", "restarted": true}});
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    f.req("POST", &path, Some(&new), Some(answer)).await;
    let (status, out) = rewind.await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(out["machine"], "new");
    assert_eq!(out["result"]["rewind"]["prompt"], "fix it");
    assert_eq!(out["result"]["rewind"]["restore"], json!(["a.rs"]));

    // An agent's refusal reaches the view as the outcome's error.
    let rewind = spawn_call(
        &f,
        "POST",
        "/fleet/v1/sessions/new-s0/rewind",
        &v,
        Some(json!({"message_uuid": "u1", "mode": "conversation"})),
    );
    let cmds = poll().await;
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    f.req(
        "POST",
        &path,
        Some(&new),
        Some(json!({"ok": false, "error": "the session is in the middle of a turn"})),
    )
    .await;
    let (_, out) = rewind.await.unwrap();
    assert_eq!(out["result"]["ok"], false);
    assert!(out["result"]["error"]
        .as_str()
        .unwrap()
        .contains("middle of a turn"));
}

#[tokio::test]
async fn a_reset_push_reaches_the_view_as_a_history_event() {
    use futures_util::StreamExt;
    let f = start(Settings::default()).await;
    let new = f.join(Role::Machine, "new").await;
    let v = f.join(Role::View, "laptop").await;
    let mut m = machine("new", &["app"], 1);
    m.capabilities.push("transcript".into());
    f.report(&new, &m).await;
    let stream = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/sessions/new-s0/transcript", f.base),
            v.clone(),
        );
        tokio::spawn(async move {
            client
                .get(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
        })
    };
    let poll = async || -> Vec<QueuedCommand> {
        f.req("GET", "/fleet/v1/commands?wait=10", Some(&new), None)
            .await
            .json()
            .await
            .unwrap()
    };
    let entry = |uuid: &str, text: &str| json!({"offset": 0, "uuid": uuid, "role": "user", "blocks": [{"type": "text", "text": text}]});
    let cmds = poll().await;
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    let page =
        json!({"ok": true, "transcript": {"entries": [entry("u1", "old turn")], "after": 100}});
    f.req("POST", &path, Some(&new), Some(page)).await;
    let resp = stream.await.unwrap();
    let mut body = resp.bytes_stream();
    let mut next = async || {
        let chunk = tokio::time::timeout(Duration::from_secs(5), body.next())
            .await
            .expect("an event")
            .unwrap()
            .unwrap();
        String::from_utf8(chunk.to_vec()).unwrap()
    };
    assert!(next().await.starts_with("event: history\n"));
    let cmds = poll().await;
    let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
    f.req("POST", &path, Some(&new), Some(json!({"ok": true})))
        .await;
    // The conversation was rewound under the view: the agent posts the newest page as a reset.
    let push = json!({"entries": [entry("u9", "after the rewind")], "after": 300, "reset": true, "before": 120});
    let r = f
        .req(
            "POST",
            "/fleet/v1/transcript/new-s0",
            Some(&new),
            Some(push),
        )
        .await;
    assert_eq!(r.status(), 204);
    let ev = next().await;
    assert!(ev.starts_with("event: history\n"), "{ev}");
    let data: Value =
        serde_json::from_str(ev.lines().find_map(|l| l.strip_prefix("data: ")).unwrap()).unwrap();
    let page: pooltime::fleet::transcript::TranscriptPage = serde_json::from_value(data).unwrap();
    assert!(page.reset);
    assert_eq!((page.after, page.before), (300, Some(120)));
    assert_eq!(page.entries[0].uuid, "u9");
}

/// `GET /fleet/v1/files/{machine}` hands the agent the session the view reads (the phone app
/// sends `session=`) so it may open what that session's transcript names; an older view without
/// it asks as before.
#[tokio::test]
async fn a_file_request_carries_the_session_when_the_view_names_one() {
    let f = start(Settings::default()).await;
    let m_token = f.join(Role::Machine, "mini-1").await;
    let v = f.join(Role::View, "phone").await;
    let mut m = machine("mini-1", &["app"], 0);
    m.capabilities.push("files".into());
    f.report(&m_token, &m).await;
    for (query, session) in [
        (
            "path=%2FUsers%2Fme%2Fmocks%2Fspec.md&session=s-1",
            Some("s-1"),
        ),
        ("path=%2FUsers%2Fme%2Fmocks%2Fspec.md", None),
        ("path=%2FUsers%2Fme%2Fmocks%2Fspec.md&session=", None),
    ] {
        let file = {
            let (client, url, token) = (
                f.client.clone(),
                format!("{}/fleet/v1/files/mini-1?{query}", f.base),
                v.clone(),
            );
            tokio::spawn(async move {
                let r = client
                    .get(url)
                    .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                    .bearer_auth(token)
                    .send()
                    .await
                    .unwrap();
                (r.status().as_u16(), r.bytes().await.unwrap())
            })
        };
        let cmds: Vec<QueuedCommand> = f
            .req("GET", "/fleet/v1/commands?wait=10", Some(&m_token), None)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(
            cmds[0].command,
            FleetCommand::ReadFile {
                path: "/Users/me/mocks/spec.md".into(),
                session_id: session.map(str::to_owned),
            },
            "{query}"
        );
        let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
        let result = json!({"ok": true, "data": "aGk="});
        f.req("POST", &path, Some(&m_token), Some(result)).await;
        let (status, body) = file.await.unwrap();
        assert_eq!(status, 200);
        assert_eq!(&body[..], b"hi");
    }
}
