//! The fleet server over real TLS on a loopback port, in this process.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use pooltime::config::{AssistantCfg, Level, ProfileCfg, PushCfg};
use pooltime::fleet::agent::{self, AgentConfig};
use pooltime::fleet::claude::ClaudeCli;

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
    dir: tempfile::TempDir,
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
    let mut settings = settings(dir.path());
    let material = tls::load_or_create(&dir.path().join("tls"), None).unwrap();
    let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // Machine join codes an admin asks for point here, as `Hosted` would set it.
    if settings.join.is_none() {
        settings.join = Some(server::JoinTarget {
            url: format!("https://127.0.0.1:{port}"),
            system: false,
            fingerprint: material.fingerprint.clone(),
            spki: tls::spki_pin(&material).unwrap(),
            saved_in: None,
        });
    }
    let state = FleetState::new(auth, settings);
    let router = server::router(state.clone());
    let cfg = tls::server_config(&material).unwrap();
    let server = tokio::spawn(async move {
        let _ = server::serve(listener, cfg, router).await;
    });
    Fleet {
        dir,
        base: format!("https://127.0.0.1:{port}"),
        client: tls::pinned_client(&material.cert_pem).unwrap(),
        auth: state,
        fingerprint: material.fingerprint,
        server,
    }
}

/// A fleet server on a runtime of its own, as in a process of its own, that can be restarted
/// on the same port, data and certificate: [`Restarting::restart`] ends every connection it
/// has (attach streams included), as a server restarting onto an update does, and the new one
/// knows no machine until it reports again.
pub(crate) struct Restarting {
    dir: PathBuf,
    port: u16,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// [`start`], with the server [`Restarting`]. The [`Fleet`]'s `auth` is the first server's.
pub(crate) async fn start_restarting() -> (Fleet, Restarting) {
    let dir = tempfile::tempdir().unwrap();
    let material = tls::load_or_create(&dir.path().join("tls"), None).unwrap();
    let port = procs::free_port();
    let mut r = Restarting {
        dir: dir.path().to_path_buf(),
        port,
        stop: None,
        thread: None,
    };
    let state = r.launch();
    let fleet = Fleet {
        dir,
        base: format!("https://127.0.0.1:{port}"),
        client: tls::pinned_client(&material.cert_pem).unwrap(),
        auth: state,
        fingerprint: material.fingerprint,
        server: tokio::spawn(async {}),
    };
    (fleet, r)
}

impl Restarting {
    fn launch(&mut self) -> std::sync::Arc<FleetState> {
        let (dir, port) = (self.dir.clone(), self.port);
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let material = tls::load_or_create(&dir.join("tls"), None).unwrap();
                let auth = FleetAuth::open(&dir.join("fleet.db")).unwrap();
                let settings = Settings {
                    join: Some(server::JoinTarget {
                        url: format!("https://127.0.0.1:{port}"),
                        system: false,
                        fingerprint: material.fingerprint.clone(),
                        spki: tls::spki_pin(&material).unwrap(),
                        saved_in: None,
                    }),
                    ..Settings::default()
                };
                let state = FleetState::new(auth, settings);
                tx.send(state.clone()).unwrap();
                // The last one's port may take a moment to come free.
                let listener = loop {
                    match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                        Ok(l) => break l,
                        Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                    }
                };
                let cfg = tls::server_config(&material).unwrap();
                tokio::select! {
                    _ = server::serve(listener, cfg, server::router(state)) => {}
                    _ = stopped => {}
                }
            });
            // Every connection it served ends with it.
            rt.shutdown_timeout(Duration::from_secs(2));
        });
        self.stop = Some(stop);
        self.thread = Some(thread);
        rx.recv().unwrap()
    }

    /// Stop it, as its process ending would.
    pub(crate) async fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(t) = self.thread.take() {
            tokio::task::spawn_blocking(move || t.join())
                .await
                .unwrap()
                .unwrap();
        }
    }

    /// Start it again (stopped first): a new server with the same data, on the same port.
    pub(crate) async fn restart(&mut self) {
        self.stop().await;
        self.launch();
    }
}

impl Drop for Restarting {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

impl Fleet {
    /// A join code as `pooltime agent join` takes it (server URL and pin included).
    pub(crate) fn join_code(&self, role: Role, name: &str) -> String {
        self.auth
            .auth
            .create_join_code(
                role,
                name,
                JOIN_TTL,
                &self.base,
                CodeTrust::Pinned(&self.fingerprint),
            )
            .unwrap()
    }

    fn code(&self, role: Role, name: &str) -> String {
        JoinCode::decode(&self.join_code(role, name)).unwrap().code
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
        200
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
async fn whoami_names_the_token_and_the_profiles_other_machines_serve() {
    let f = start(Settings::default()).await;
    let a = f.join(Role::Machine, "a").await;
    let b = f.join(Role::Machine, "b").await;
    let view = f.join(Role::View, "laptop").await;
    let with = |name: &str, ids: &[&str]| {
        let mut r = machine(name, &[], 0);
        r.profiles = ids
            .iter()
            .map(|id| pooltime::fleet::proto::ProfileInfo {
                id: id.to_string(),
                ..Default::default()
            })
            .collect();
        r
    };
    assert_eq!(
        f.report(&a, &with("a", &["claude-work", "only-a"]))
            .await
            .status(),
        200
    );
    assert_eq!(
        f.report(&b, &with("b", &["claude-personal", "claude-work"]))
            .await
            .status(),
        200
    );
    let path = "/fleet/v1/whoami";
    let v: Value = f
        .req("GET", path, Some(&a), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(v["name"], "a");
    assert_eq!(v["role"], "machine");
    assert_eq!(
        v["fleet_profiles"],
        json!(["claude-personal", "claude-work"])
    );
    let v: Value = f
        .req("GET", path, Some(&view), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(v["role"], "view");
    assert_eq!(
        v["fleet_profiles"],
        json!(["claude-personal", "claude-work", "only-a"])
    );
    assert_eq!(f.req("GET", path, None, None).await.status(), 401);
    assert_eq!(
        f.req("GET", path, Some("ptf_nope"), None).await.status(),
        401
    );
}

#[tokio::test]
async fn resources_and_version_reach_the_snapshot() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    let mut r = machine("mini", &["app"], 0);
    r.pooltime_version = Some("9.9.9".into());
    r.resources = Resources {
        disk_use: vec![],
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
        secrets_login: Some(pooltime::fleet::proto::SecretsLoginStatus {
            state: "fleet".into(),
            takes: true,
            ..Default::default()
        }),
    };
    assert_eq!(f.report(&m, &r).await.status(), 200);
    let snap = f.snapshot(&v).await;
    assert_eq!(snap.machines[0].resources, r.resources);
    assert_eq!(snap.machines[0].pooltime_version.as_deref(), Some("9.9.9"));
}

#[tokio::test]
async fn reports_are_answered_with_the_fleets_version_and_versions_are_kept() {
    use pooltime::fleet::proto::{MachineUpdate, UpdateState};
    use pooltime::fleet::server::update::{self, Policy};
    let f = start_in(|dir| Settings {
        update_dir: Some(dir.to_path_buf()),
        first_turn_after: Duration::ZERO,
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    let mut r = machine("mini", &["app"], 0);
    r.pooltime_version = Some("1.19.0".into());
    r.cc_version = Some("2.1.400".into());
    r.update = Some(MachineUpdate {
        auto_update: true,
        state: UpdateState::Deferred,
        target: Some(env!("CARGO_PKG_VERSION").into()),
        ..Default::default()
    });
    let answer: Value = f.report(&m, &r).await.json().await.unwrap();
    // By default: the server's own version.
    assert_eq!(answer["update"]["policy"], "server");
    assert_eq!(answer["update"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(answer["update"]["claude_code_newest"], "2.1.400");
    let snap = f.snapshot(&v).await;
    assert_eq!(
        snap.machines[0].update.as_ref().map(|u| u.state),
        Some(UpdateState::Deferred)
    );
    // Kept on disk for `pooltime server tokens`.
    let kept = update::read_versions(f.dir.path());
    assert_eq!(kept["mini"].pooltime.as_deref(), Some("1.19.0"));
    assert_eq!(kept["mini"].claude_code.as_deref(), Some("2.1.400"));

    // A new policy applies at once, also to `whoami`.
    update::save(f.dir.path(), &Policy::Latest).unwrap();
    let later = std::time::SystemTime::now() + Duration::from_secs(5);
    filetime::set_file_mtime(
        f.dir.path().join(update::POLICY_FILE),
        filetime::FileTime::from_system_time(later),
    )
    .unwrap();
    let answer: Value = f.report(&m, &r).await.json().await.unwrap();
    assert_eq!(answer["update"]["policy"], "latest");
    assert_eq!(answer["update"].get("version"), None);
    let who: Value = f
        .req("GET", "/fleet/v1/whoami", Some(&m), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(who["update"]["policy"], "latest");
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
    assert_eq!(resp.status(), 200);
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
    // Why: the least loaded, by busy weight (a medium session and this one, of 8).
    assert_eq!(out["placement"]["machine"], "idle");
    assert_eq!(out["placement"]["rule"], "least_loaded");
    assert_eq!(out["placement"]["busy"], 4.0);
    assert!(out["placement"]["summary"]
        .as_str()
        .unwrap()
        .starts_with("idle: least loaded · busy 4/8"));
    assert!(out["placement"].get("warning").is_none());
}

#[tokio::test]
async fn weights_are_listed_to_views_and_set_by_admins_in_the_config() {
    let f = start_in(|dir| Settings {
        config: Some(pooltime::config::Paths::under(dir)),
        fleet_db: Some(dir.join("fleet.db")),
        weights: [("app".to_owned(), 3.0)].into_iter().collect(),
        ..Settings::default()
    })
    .await;
    let view = f.join(Role::View, "phone").await;
    let admin = f.join(Role::Admin, "owner").await;
    let get = |token: String| {
        let f = &f;
        async move {
            let r = f.req("GET", "/fleet/v1/weights", Some(&token), None).await;
            assert_eq!(r.status(), 200);
            r.json::<Value>().await.unwrap()
        }
    };
    let v = get(view.clone()).await;
    assert_eq!(v["can_apply"], false, "a plain view can't apply");
    assert_eq!(v["weights"][0]["project"], "app");
    assert_eq!(v["weights"][0]["class"], "heavy");
    assert_eq!(get(admin.clone()).await["can_apply"], true);

    let set = |token: String, body: Value| {
        let f = &f;
        async move {
            f.req("POST", "/fleet/v1/weights", Some(&token), Some(body))
                .await
        }
    };
    assert_eq!(
        set(view.clone(), json!({"project": "web", "weight": "light"}))
            .await
            .status(),
        403
    );
    assert_eq!(
        set(admin.clone(), json!({"project": "web", "weight": "huge"}))
            .await
            .status(),
        400
    );
    assert_eq!(
        set(admin.clone(), json!({"project": " ", "weight": 1}))
            .await
            .status(),
        400
    );
    let r = set(admin.clone(), json!({"project": "web", "weight": "light"})).await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    let web = v["weights"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["project"] == "web")
        .unwrap()
        .clone();
    assert_eq!(
        (web["weight"].as_f64(), web["configured"].as_bool()),
        (Some(1.0), Some(true))
    );
    let text = std::fs::read_to_string(f.dir.path().join("config.toml")).unwrap();
    assert!(text.contains("web = \"light\""), "{text}");
    // Cleared: back to medium, out of the file.
    let r = set(admin.clone(), json!({"project": "web", "weight": null})).await;
    assert_eq!(r.status(), 200);
    let text = std::fs::read_to_string(f.dir.path().join("config.toml")).unwrap();
    assert!(!text.contains("web ="), "{text}");
    let snap = f.snapshot(&view).await;
    assert!(snap.server_capabilities.iter().any(|c| c == "weights"));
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

/// Answer the one command queued for `token`'s machine with `result`, and return it.
async fn answer_next(f: &Fleet, token: &str, result: &CommandResult) -> QueuedCommand {
    let mut cmds: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=10", Some(token), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(cmds.len(), 1);
    let c = cmds.remove(0);
    let path = format!("/fleet/v1/commands/{}/result", c.id);
    let r = f.req("POST", &path, Some(token), Some(json!(result))).await;
    assert_eq!(r.status(), 204);
    c
}

#[tokio::test]
async fn a_start_goes_to_a_machine_new_to_the_repo_and_falls_back_when_its_clone_fails() {
    let f = start(Settings::default()).await;
    let has = f.join(Role::Machine, "has").await;
    let fresh = f.join(Role::Machine, "fresh").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&has, &machine("has", &["app"], 3)).await;
    let mut r = machine("fresh", &[], 0);
    r.capabilities.push("clone".into());
    f.report(&fresh, &r).await;
    let body = json!({"repo": "app", "name": "fix", "prompt": "do it"});
    let ok = CommandResult {
        ok: true,
        session_id: Some("s-new".into()),
        ..Default::default()
    };

    // The less loaded machine takes it, told what to clone.
    let (res, cmd) = tokio::join!(
        f.req("POST", "/fleet/v1/dispatch", Some(&v), Some(body.clone())),
        answer_next(&f, &fresh, &ok),
    );
    assert!(
        matches!(&cmd.command, FleetCommand::Dispatch { clone: Some(p), .. } if p == "acme/app")
    );
    let out: Value = res.json().await.unwrap();
    assert_eq!(out["machine"], "fresh", "{out}");

    // It can't clone: the machine with a copy takes it.
    let failed = CommandResult {
        clone_failed: true,
        ..CommandResult::err("could not clone acme/app")
    };
    let (res, _, cmd) = tokio::join!(
        f.req("POST", "/fleet/v1/dispatch", Some(&v), Some(body.clone())),
        answer_next(&f, &fresh, &failed),
        answer_next(&f, &has, &ok),
    );
    assert!(matches!(
        &cmd.command,
        FleetCommand::Dispatch { clone: None, .. }
    ));
    let out: Value = res.json().await.unwrap();
    assert_eq!(out["machine"], "has", "{out}");
    assert_eq!(out["result"]["ok"], true, "{out}");

    // Any other failure there may have started something: it is only reported.
    let boom = CommandResult::err("boom");
    let (res, _) = tokio::join!(
        f.req("POST", "/fleet/v1/dispatch", Some(&v), Some(body.clone())),
        answer_next(&f, &fresh, &boom),
    );
    let out: Value = res.json().await.unwrap();
    assert_eq!(out["machine"], "fresh", "{out}");
    assert_eq!(out["result"]["error"], "boom", "{out}");

    // `Owner/Repo` as its owner types it is the same project, for the fallback too.
    let mut typed = body.clone();
    typed["repo"] = json!("Acme/App");
    let (res, _, _) = tokio::join!(
        f.req("POST", "/fleet/v1/dispatch", Some(&v), Some(typed)),
        answer_next(&f, &fresh, &failed),
        answer_next(&f, &has, &ok),
    );
    let out: Value = res.json().await.unwrap();
    assert_eq!(out["machine"], "has", "{out}");

    // A project no machine has is not cloned on a machine nobody named.
    let mut unknown = body.clone();
    unknown["repo"] = json!("acme/typo");
    let res = f
        .req("POST", "/fleet/v1/dispatch", Some(&v), Some(unknown))
        .await;
    assert_eq!(res.status(), 409);
    assert!(res.text().await.unwrap().contains("no machine has repo"));

    // Nobody else has a copy where it was asked to go: the clone's own failure is the answer.
    let mut there = body.clone();
    there["repo"] = json!("acme/new");
    there["machine"] = json!("@remote");
    let (res, _) = tokio::join!(
        f.req("POST", "/fleet/v1/dispatch", Some(&v), Some(there)),
        answer_next(&f, &fresh, &failed),
    );
    let out: Value = res.json().await.unwrap();
    assert_eq!(out["machine"], "fresh", "{out}");
    assert_eq!(out["result"]["clone_failed"], true, "{out}");

    // One asked for by name is not swapped for another.
    let mut named = body.clone();
    named["machine"] = json!("fresh");
    let (res, _) = tokio::join!(
        f.req("POST", "/fleet/v1/dispatch", Some(&v), Some(named)),
        answer_next(&f, &fresh, &failed),
    );
    let out: Value = res.json().await.unwrap();
    assert_eq!(out["machine"], "fresh", "{out}");
    assert_eq!(out["result"]["ok"], false, "{out}");
}

/// `[fleet.machines."NAME".cleanup]`: in the answer to that machine's own report, as the file has
/// it now.
#[tokio::test]
async fn a_machine_hears_the_cleanup_times_the_config_sets_for_it() {
    use pooltime::fleet::server::machines::write_cleanup;
    let home = tempfile::tempdir().unwrap();
    let paths = pooltime::config::Paths::under(home.path());
    let f = start(Settings {
        config: Some(paths.clone()),
        ..Default::default()
    })
    .await;
    let one = f.join(Role::Machine, "mini-1").await;
    let two = f.join(Role::Machine, "mini-2").await;
    let heard = async |token: &str, name: &str| {
        let body = serde_json::to_value(machine(name, &["app"], 0)).unwrap();
        let r = f.req("POST", "/fleet/v1/report", Some(token), Some(body));
        let v: Value = r.await.json().await.unwrap();
        v.get("cleanup").cloned()
    };
    let none = Some(json!({}));
    assert_eq!(heard(&one, "mini-1").await, none);
    let set = [
        ("unclaimed_hours".to_owned(), Some(1)),
        ("build_output_hours".to_owned(), Some(12)),
    ];
    write_cleanup(&paths, "mini-1", &set).unwrap();
    assert_eq!(
        heard(&one, "mini-1").await,
        Some(json!({"unclaimed_hours": 1, "build_output_hours": 12}))
    );
    assert_eq!(heard(&two, "mini-2").await, none);
    let clear = set.map(|(k, _)| (k, None));
    write_cleanup(&paths, "mini-1", &clear).unwrap();
    assert_eq!(heard(&one, "mini-1").await, none);
}

/// `[fleet] start_on`: remote unless set, for every start that names no machine.
#[tokio::test]
async fn a_start_that_names_no_machine_goes_where_start_on_says() {
    let home = tempfile::tempdir().unwrap();
    let paths = pooltime::config::Paths::under(home.path());
    let f = start(Settings {
        config: Some(paths.clone()),
        ..Default::default()
    })
    .await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let mini = f.join(Role::Machine, "mini-1").await;
    let view = f.join(Role::View, "phone").await;
    let admin = f.join(Role::Admin, "desk").await;
    let mut at_hand = machine("laptop", &["app"], 0);
    at_hand.location = Some(pooltime::fleet::proto::MachineLocation::Local);
    f.report(&laptop, &at_hand).await;
    f.report(&mini, &machine("mini-1", &["app"], 5)).await;
    let ok = CommandResult {
        ok: true,
        session_id: Some("s-new".into()),
        ..Default::default()
    };
    let go = async |machine: Option<&str>, on: &str| {
        let body = json!({"repo": "app", "name": "n", "prompt": "p", "machine": machine});
        let token = if on == "laptop" { &laptop } else { &mini };
        let (res, _) = tokio::join!(
            f.req("POST", "/fleet/v1/dispatch", Some(&view), Some(body)),
            answer_next(&f, token, &ok),
        );
        let out: Value = res.json().await.unwrap();
        assert_eq!(out["machine"], on, "{machine:?}: {out}");
    };
    let set = async |token: &str, on: &str| {
        let body = json!({ "start_on": on });
        let res = f
            .req("POST", "/fleet/v1/start-on", Some(token), Some(body))
            .await;
        res.status().as_u16()
    };
    let shown = async || {
        let res = f.req("GET", "/fleet/v1/sessions", Some(&view), None).await;
        res.json::<Value>().await.unwrap()["start_on"].clone()
    };
    assert_eq!(shown().await, "remote");
    go(None, "mini-1").await;
    go(Some("@local"), "laptop").await;
    go(Some("laptop"), "laptop").await;

    assert_eq!(set(&view, "local").await, 403, "admins only");
    // Edited by hand, and the next thing to read the file is a weight being set.
    std::fs::write(&paths.config, "[fleet]\nstart_on = \"local\"\n").unwrap();
    let weight = json!({"project": "app", "weight": "light"});
    let res = f
        .req("POST", "/fleet/v1/weights", Some(&admin), Some(weight))
        .await;
    assert_eq!(res.status(), 200);
    assert_eq!(shown().await, "local");
    assert_eq!(set(&admin, "remote").await, 200);
    assert_eq!(set(&admin, "moon").await, 400);
    assert_eq!(shown().await, "remote");
    assert_eq!(set(&admin, "local").await, 200);
    assert_eq!(shown().await, "local");
    assert!(std::fs::read_to_string(&paths.config)
        .unwrap()
        .contains("start_on = \"local\""));
    go(None, "laptop").await;
    go(Some("@remote"), "mini-1").await;
    assert_eq!(set(&admin, "any").await, 200);
    go(None, "laptop").await;

    // Remote again: a profile only the laptop serves goes there, though mini-1 has the repo.
    assert_eq!(set(&admin, "remote").await, 200);
    let serving = |mut r: pooltime::fleet::proto::MachineReport, ids: &[&str]| {
        r.capabilities.push("profiles".into());
        r.profiles = ids
            .iter()
            .map(|id| pooltime::fleet::proto::ProfileInfo {
                id: id.to_string(),
                ..Default::default()
            })
            .collect();
        r
    };
    f.report(&laptop, &serving(at_hand, &["mine", "work"]))
        .await;
    f.report(&mini, &serving(machine("mini-1", &["app"], 0), &["mine"]))
        .await;
    for (profile, token, on, rule) in [
        ("mine", &mini, "mini-1", "location"),
        ("work", &laptop, "laptop", "location_fallback"),
    ] {
        let body = json!({"repo": "app", "name": "n", "prompt": "p", "profile": profile});
        let (res, _) = tokio::join!(
            f.req("POST", "/fleet/v1/dispatch", Some(&view), Some(body)),
            answer_next(&f, token, &ok),
        );
        let out: Value = res.json().await.unwrap();
        assert_eq!(out["machine"], on, "{profile}: {out}");
        assert_eq!(out["placement"]["rule"], rule, "{profile}: {out}");
    }
}

#[tokio::test]
async fn a_machine_without_the_repo_is_only_picked_when_it_serves_the_profile() {
    use pooltime::fleet::proto::ProfileInfo;
    let f = start(Settings::default()).await;
    let has = f.join(Role::Machine, "has").await;
    let fresh = f.join(Role::Machine, "fresh").await;
    let v = f.join(Role::View, "laptop").await;
    let serving = |name: &str, repos: &[&str], active, profiles: &[&str]| {
        let mut r = machine(name, repos, active);
        r.capabilities.extend(["clone".into(), "profiles".into()]);
        r.profiles = profiles
            .iter()
            .map(|p| ProfileInfo {
                id: p.to_string(),
                ..Default::default()
            })
            .collect();
        r
    };
    let ps = ["claude-personal", "claude-work"];
    f.report(&has, &serving("has", &["app"], 3, &ps)).await;
    f.report(&fresh, &serving("fresh", &[], 0, &ps[..1])).await;
    let ok = CommandResult {
        ok: true,
        session_id: Some("s-new".into()),
        ..Default::default()
    };
    for (profile, token, name) in [(ps[1], &has, "has"), (ps[0], &fresh, "fresh")] {
        let body = json!({"repo": "app", "name": "n", "prompt": "p", "profile": profile});
        let (res, _) = tokio::join!(
            f.req("POST", "/fleet/v1/dispatch", Some(&v), Some(body)),
            answer_next(&f, token, &ok),
        );
        let out: Value = res.json().await.unwrap();
        assert_eq!(out["machine"], name, "{profile}: {out}");
    }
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
async fn pins_on_two_machines_keep_one_order_every_view_sees() {
    let f = start(Settings::default()).await;
    let a = f.join(Role::Machine, "a").await;
    let b = f.join(Role::Machine, "b").await;
    let mover = f.join(Role::View, "laptop").await;
    let other = f.join(Role::View, "phone").await;
    for (token, name) in [(&a, "a"), (&b, "b")] {
        let mut r = machine(name, &["app"], 1);
        r.sessions[0].pinned = true;
        r.sessions[0].pin_order = Some(0);
        f.report(token, &r).await;
    }
    let places = || async {
        let snap: Value = f
            .req("GET", "/fleet/v1/sessions", Some(&other), None)
            .await
            .json()
            .await
            .unwrap();
        let mut pins: Vec<(u64, String)> = snap["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let id = s["session_id"].as_str().unwrap().to_owned();
                (s["pin_order"].as_u64().unwrap(), id)
            })
            .collect();
        pins.sort();
        pins.into_iter().map(|(_, id)| id).collect::<Vec<_>>()
    };
    assert_eq!(places().await, ["a-s0", "b-s0"]);
    // Neither machine is asked: no pin of its own was passed.
    let r = f
        .req(
            "POST",
            "/fleet/v1/sessions/b-s0/pin_order",
            Some(&mover),
            Some(json!({"to": 0})),
        )
        .await;
    assert_eq!(r.status(), 200);
    let out: Value = r.json().await.unwrap();
    assert_eq!(out["result"]["ok"], true);
    assert_eq!(places().await, ["b-s0", "a-s0"]);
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
                dialog: None,
                send_id: None,
                tried_ms_ago: None,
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
    // Its session stays listed, offline, and a command for it says why it can't go.
    assert_eq!(snap.offline_sessions.len(), 1);
    let gone = &snap.offline_sessions[0];
    assert_eq!(gone.machine, "mini");
    assert!(gone.offline_since.is_some());
    let path = format!("/fleet/v1/sessions/{}/stop", gone.info.session_id);
    let r = f.req("POST", &path, Some(&v), None).await;
    assert_eq!(r.status(), 404);
    let why = r.text().await.unwrap();
    assert!(why.contains("machine mini is offline"), "{why}");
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
    let snap = f.snapshot(&v).await;
    assert!(snap.machines[0].online);
    assert_eq!(snap.sessions.len(), 1, "live again");
    assert!(snap.offline_sessions.is_empty());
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

/// The stream comes compressed only to a client that asks for that in the address: apps from before
/// it, whose phone or proxy may accept zstd on its own, get it plain.
#[tokio::test]
async fn events_come_compressed_to_who_asks_and_plain_to_everyone_else() {
    use futures_util::StreamExt;
    let f = start(Settings {
        sse_keepalive: Duration::from_millis(300),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "laptop").await;
    f.report(&m, &machine("mini", &["app"], 1)).await;
    let get = async |query: &str| {
        f.client
            .get(format!("{}/fleet/v1/events{query}", f.base))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .header("accept-encoding", "gzip, deflate, br, zstd")
            .bearer_auth(&v)
            .send()
            .await
            .unwrap()
    };
    for query in ["", "?encoding=lz9", "?other=1"] {
        let resp = get(query).await;
        assert_eq!(resp.status(), 200, "{query}");
        assert!(resp.headers().get("content-encoding").is_none(), "{query}");
        let first = resp.bytes_stream().next().await.unwrap().unwrap();
        assert!(first.starts_with(b"event: snapshot\ndata: "), "{query}");
    }

    let resp = get("?encoding=zstd").await;
    assert_eq!(resp.headers()["content-encoding"], "zstd");
    assert_eq!(
        resp.headers()["content-type"],
        "text/event-stream; charset=utf-8"
    );
    let mut stream = resp.bytes_stream();
    let mut zstd = pooltime::compress::StreamDecoder::new().unwrap();
    let mut text = String::new();
    let mut until = async |what: &str| {
        let wait = async {
            while !text.contains(what) {
                let chunk = stream.next().await.unwrap().unwrap();
                text.push_str(&String::from_utf8(zstd.push(&chunk).unwrap()).unwrap());
            }
            std::mem::take(&mut text)
        };
        let got = tokio::time::timeout(Duration::from_secs(10), wait).await;
        got.unwrap_or_else(|_| panic!("no {what} in time"))
    };
    let first = until("\n\n").await;
    assert!(first.starts_with("event: snapshot\ndata: ") && first.contains("mini-s0"));
    until(": keepalive\n\n").await;
    f.report(&m, &machine("mini", &["app"], 2)).await;
    until("mini-s1").await;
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

async fn ask(f: &Fleet, token: &str, body: Value) -> reqwest::Response {
    f.req(
        "POST",
        "/fleet/v1/machines/join-code",
        Some(token),
        Some(body),
    )
    .await
}

#[tokio::test]
async fn only_admins_make_machine_join_codes_and_each_works_once() {
    let f = start(Settings::default()).await;
    let view = f.join(Role::View, "laptop").await;
    let admin = f.join(Role::Admin, "boss").await;
    let machine = f.join(Role::Machine, "m0").await;
    let path = "/fleet/v1/machines/join-code";

    // A view or a machine may not; nor may no token.
    for token in [&view, &machine] {
        let r = ask(&f, token, json!({"name": "mini-1"})).await;
        assert_eq!(r.status(), 403);
    }
    let r = f
        .req("POST", path, None, Some(json!({"name": "mini-1"})))
        .await;
    assert_eq!(r.status(), 401);
    assert!(f.auth.auth.pending_codes().unwrap().is_empty());

    // A bad name or trust is refused; `check` answers without making a code.
    for body in [
        json!({"name": "mini 1"}),
        json!({"name": "mini-1", "trust": "nope"}),
        json!({"name": "mini-1", "trust": "system"}),
        json!({"name": "mini-1", "trust": "system", "url": "http://fleet.example.com"}),
        json!({"name": "mini-1", "url": "http://10.0.0.5:3470"}),
    ] {
        assert_eq!(ask(&f, &admin, body.clone()).await.status(), 400, "{body}");
    }
    let r = ask(&f, &admin, json!({"name": "mini-1", "check": true})).await;
    assert_eq!(r.status(), 200);
    assert!(f.auth.auth.pending_codes().unwrap().is_empty());

    // An admin gets a pinned code for this server, valid for the usual 10 minutes.
    let r = ask(&f, &admin, json!({"name": "mini-1"})).await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["name"], "mini-1");
    assert_eq!(v["expires_in"], JOIN_TTL.as_secs());
    let code = v["code"].as_str().unwrap().to_string();
    let jc = JoinCode::decode(&code).unwrap();
    assert_eq!(jc.url, f.base);
    assert_eq!(jc.fingerprint, f.fingerprint);
    let pending = f.auth.auth.pending_codes().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        (pending[0].name.as_str(), pending[0].role),
        ("mini-1", Role::Machine)
    );
    let ttl = pending[0].expires_at - pooltime::util::now_secs();
    assert!((590..=600).contains(&ttl), "{ttl}");

    // It joins a machine, once.
    let dir = tempfile::tempdir().unwrap();
    let (cfg, _) = agent::join(dir.path(), &code).await.unwrap();
    assert_eq!(cfg.machine, "mini-1");
    let again = f
        .req(
            "POST",
            "/fleet/v1/join",
            None,
            Some(json!({"code": jc.code})),
        )
        .await;
    assert_eq!(again.status(), 403);

    // Revoking a name drops its unused code.
    let r = ask(&f, &admin, json!({"name": "mini-2"})).await;
    let code2: Value = r.json().await.unwrap();
    let secret2 = JoinCode::decode(code2["code"].as_str().unwrap())
        .unwrap()
        .code;
    f.auth.auth.revoke("mini-2").unwrap();
    let r = f
        .req(
            "POST",
            "/fleet/v1/join",
            None,
            Some(json!({"code": secret2})),
        )
        .await;
    assert_eq!(r.status(), 403);

    // System trust carries the URL asked for.
    let r = ask(
        &f,
        &admin,
        json!({"name": "mini-3", "trust": "system", "url": "https://fleet.example.com"}),
    )
    .await;
    let v: Value = r.json().await.unwrap();
    assert!(v["code"].as_str().unwrap().starts_with("ptj2."), "{v}");

    // A promoted view may too, with the token it has.
    f.auth.auth.promote("laptop").unwrap();
    assert_eq!(
        ask(&f, &view, json!({"name": "mini-4"})).await.status(),
        200
    );

    // The code's setup script: fetched with nothing but the secret in the path (no token, no
    // protocol header), carrying the options asked for; fetching doesn't use the code.
    let r = ask(
        &f,
        &admin,
        json!({"name": "mini-6", "setup": {"role": "heavy", "gui": true,
            "repos": [{"name": "app", "url": "https://github.com/example/app.git"}]}}),
    )
    .await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    let code6 = v["code"].as_str().unwrap().to_string();
    let secret6 = JoinCode::decode(&code6).unwrap().code;
    let path6 = v["script_path"].as_str().unwrap().to_string();
    assert_eq!(path6, format!("/fleet/v1/join/{secret6}/install.sh"));
    let one_liner = v["one_liner"].as_str().unwrap();
    assert!(
        one_liner.starts_with("{ curl -fsLk --pinnedpubkey 'sha256//"),
        "{one_liner}"
    );
    assert!(
        one_liner.contains(&format!("{}{path6}' || echo ", f.base))
            && one_liner.ends_with("; } | sh"),
        "{one_liner}"
    );
    let get = |path: String| f.client.get(format!("{}{path}", f.base)).send();
    for _ in 0..2 {
        let r = get(path6.clone()).await.unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["cache-control"], "no-store");
        let script = r.text().await.unwrap();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("P_NAME='mini-6'\n"));
        assert!(script.contains(&format!("P_CODE='{code6}'\n")));
        assert!(script.contains("P_ROLE='heavy'\n"));
        assert!(script.contains("P_GUI='1'\n"));
        assert!(script.contains("P_REPOS='app https://github.com/example/app.git'\n"));
        assert!(script.contains("P_PROFILE='~/.claude-personal'\n"));
    }
    // Unknown, malformed, a view's, used or revoked: a bare 404 either way.
    let view_code = f.code(Role::View, "tablet");
    for path in [
        format!("/fleet/v1/join/{}/install.sh", "0".repeat(32)),
        "/fleet/v1/join/not-hex/install.sh".to_string(),
        format!("/fleet/v1/join/{view_code}/install.sh"),
        format!("/fleet/v1/join/{}/install.sh", jc.code),
        format!("/fleet/v1/join/{secret2}/install.sh"),
    ] {
        let r = get(path.clone()).await.unwrap();
        assert_eq!(r.status(), 404, "{path}");
        assert!(r.bytes().await.unwrap().is_empty(), "{path}");
    }
    // The same code still joins; then its script is gone.
    let dir6 = tempfile::tempdir().unwrap();
    agent::join(dir6.path(), &code6).await.unwrap();
    assert_eq!(get(path6.clone()).await.unwrap().status(), 404);
    // A setup script on a machine joined already drops its unused code by the secret alone
    // (no token, no protocol header): gone for its script and for joining. A used code, a
    // view's, an unknown or a malformed one is left alone (a bare 404).
    let r = ask(&f, &admin, json!({"name": "mini-6"})).await;
    let v: Value = r.json().await.unwrap();
    let code8 = v["code"].as_str().unwrap().to_string();
    let secret8 = JoinCode::decode(&code8).unwrap().code;
    let del = |secret: String| {
        f.client
            .delete(format!("{}/fleet/v1/join/{secret}", f.base))
            .send()
    };
    assert_eq!(del(secret8.clone()).await.unwrap().status(), 204);
    assert_eq!(
        get(format!("/fleet/v1/join/{secret8}/install.sh"))
            .await
            .unwrap()
            .status(),
        404
    );
    assert!(agent::join(tempfile::tempdir().unwrap().path(), &code8)
        .await
        .is_err());
    let view_secret = f.code(Role::View, "tablet-2");
    for secret in [
        secret8,
        secret6.clone(),
        view_secret,
        "0".repeat(32),
        "not-hex".to_string(),
    ] {
        assert_eq!(del(secret.clone()).await.unwrap().status(), 404, "{secret}");
    }
    // Bad setup options are refused before any code is made.
    for setup in [
        json!({"role": "huge"}),
        json!({"repos": [{"name": "../x", "url": "https://x"}]}),
        json!({"repos": [{"name": "app", "url": "https://x/$(id)"}]}),
        json!({"profile": "a b"}),
    ] {
        let r = ask(&f, &admin, json!({"name": "mini-7", "setup": setup})).await;
        assert_eq!(r.status(), 400, "{setup}");
    }
    assert!(f
        .auth
        .auth
        .pending_codes()
        .unwrap()
        .iter()
        .all(|c| c.name != "mini-7"));

    // Each admin makes only so many in a while; `check` doesn't count.
    let made = 5; // mini-1, mini-2, mini-3 and mini-6 twice (mini-4 was laptop's)
    for i in made..server::JOIN_CODE_LIMIT {
        let r = ask(&f, &admin, json!({"name": format!("x-{i}")})).await;
        assert_eq!(r.status(), 200, "code {i}");
    }
    let r = ask(&f, &admin, json!({"name": "one-too-many"})).await;
    assert_eq!(r.status(), 429);
    assert!(r.headers().get("retry-after").is_some());
    assert_eq!(
        ask(&f, &admin, json!({"name": "x", "check": true}))
            .await
            .status(),
        200
    );
    // Another admin has its own allowance.
    assert_eq!(
        ask(&f, &view, json!({"name": "mini-5"})).await.status(),
        200
    );
}

/// The one-liner's `curl` trusts exactly this server's key (`--pinnedpubkey`), though its
/// certificate is self-signed; another key is refused. Loopback only.
#[tokio::test]
async fn the_one_liner_fetches_the_script_pinned_to_the_servers_key() {
    if Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let f = start(Settings::default()).await;
    let admin = f.join(Role::Admin, "boss").await;
    let r = f
        .req(
            "POST",
            "/fleet/v1/machines/join-code",
            Some(&admin),
            Some(json!({"name": "mini-1"})),
        )
        .await;
    let v: Value = r.json().await.unwrap();
    let one_liner = v["one_liner"].as_str().unwrap();
    // Print the script instead of running it.
    let fetch = one_liner
        .replacen("curl ", "curl --max-time 20 ", 1)
        .replace(" | sh", " | cat");
    // Off the runtime's thread: the server answers on it.
    let run = |cmd: String| {
        tokio::task::spawn_blocking(move || {
            Command::new("/bin/sh").args(["-c", &cmd]).output().unwrap()
        })
    };
    let out = run(fetch.clone()).await.unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let script = String::from_utf8(out.stdout).unwrap();
    assert!(script.starts_with("#!/bin/sh\n"), "{script}");
    assert!(script.contains("P_NAME='mini-1'"));
    // Another key: refused, and the one-liner fails saying so rather than running nothing.
    let out = run(one_liner
        .replacen("curl ", "curl --max-time 20 ", 1)
        .replace("sha256//", "sha256//AAAA"))
    .await
    .unwrap();
    assert!(!out.status.success(), "a wrong pin was accepted");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("pooltime: couldn't fetch the setup script from the fleet server (curl error"),
        "{err}"
    );
    assert!(!err.contains("curl: ("), "curl's own line shows: {err}");
    // So does a link whose code is unknown (or used, or expired): a bare 404.
    let secret = one_liner.split("/fleet/v1/join/").nth(1).unwrap()[..32].to_string();
    let out = run(one_liner
        .replacen("curl ", "curl --max-time 20 ", 1)
        .replace(&secret, &"0".repeat(32)))
    .await
    .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("pooltime: no setup script at that link"),
        "{err}"
    );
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
    // A saved join URL is what codes carry from then on, with its trust.
    let out = run(&[
        "server",
        "join-url",
        "https://fleet.example.com",
        "--trust",
        "system",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run(&[
        "server",
        "add-machine",
        "mini-2",
        "--repo",
        "app=https://github.com/example/app.git",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let code = JoinCode::decode(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
    assert_eq!(code.url, "https://fleet.example.com");
    assert!(code.fingerprint.is_empty());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        err.contains(&format!(
            "{{ curl -fsL 'https://fleet.example.com/fleet/v1/join/{}/install.sh' || echo ",
            code.code
        )),
        "{err}"
    );
    // No --ssh: said; the onboard hint carries the same options.
    assert!(err.contains("warning: no --ssh"), "{err}");
    assert!(
        err.contains("pooltime fleet onboard [user@]host --name mini-2 --repo app=https://github.com/example/app.git"),
        "{err}"
    );
    // A code for a machine that has joined already: warned.
    {
        let auth = FleetAuth::open(&home.path().join("fleet/fleet.db")).unwrap();
        let joined = auth
            .create_join_code(
                Role::Machine,
                "mini-9",
                JOIN_TTL,
                "https://fleet.example.com",
                CodeTrust::System,
            )
            .unwrap();
        auth.redeem(&JoinCode::decode(&joined).unwrap().code)
            .unwrap();
    }
    let out = run(&[
        "server",
        "add-machine",
        "mini-9",
        "--ssh",
        "me@mini-9.example.lan",
    ]);
    assert!(out.status.success());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("mini-9 is already an active machine"), "{err}");
    assert!(!err.contains("no --ssh"), "{err}");
    assert!(
        err.contains("pooltime fleet onboard me@mini-9.example.lan --name mini-9"),
        "{err}"
    );
    let shown = String::from_utf8(run(&["server", "join-url"]).stdout).unwrap();
    assert!(
        shown.contains("https://fleet.example.com (system trust; saved)"),
        "{shown}"
    );
    assert!(run(&["server", "join-url", "--clear"]).status.success());
    let shown = String::from_utf8(run(&["server", "join-url"]).stdout).unwrap();
    assert!(
        shown.contains("pinned trust; the first advertised host"),
        "{shown}"
    );
    // Only a joined view can be promoted.
    let out = run(&["server", "promote", "me"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no active view token"));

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
        Some(booted.app.mcp_key.clone()),
        false,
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

/// A machine's session reaches the pool's own MCP through the fleet server: in-process, with the
/// pool's MCP token, never the machine's.
#[tokio::test]
async fn a_machine_reaches_the_pools_mcp_through_the_fleet() {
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
        Some(booted.app.mcp_key.clone()),
        false,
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
    let http = tls::pinned_client(&pem).unwrap();
    let call = |t: Option<String>, body: Value| {
        let mut r = http
            .post(format!("{base}/fleet/v1/pool-mcp"))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body.to_string());
        if let Some(t) = t {
            r = r.bearer_auth(t);
        }
        r.send()
    };
    let mini = token(Role::Machine, "mini");
    // No protocol header (Claude Code sends none), the machine's token.
    let r = call(
        Some(mini.clone()),
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    let tools: Vec<&str> = v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tools.contains(&"pool_health"), "{tools:?}");
    assert!(tools.contains(&"usage_by_project"), "{tools:?}");
    // Read-only by default; start_relogin never (its callback is the pool host's loopback).
    assert!(!tools.contains(&"set_weight"), "{tools:?}");
    assert!(!tools.contains(&"start_relogin"), "{tools:?}");
    for name in ["set_weight", "start_relogin", "a_later_tool"] {
        let r = call(
            Some(mini.clone()),
            json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
                   "params": {"name": name, "arguments": {}}}),
        )
        .await
        .unwrap();
        assert_eq!(r.status(), 200);
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["id"], 7, "{v}");
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("isn't available through the fleet server"),
            "{v}"
        );
    }
    let r = call(
        Some(mini.clone()),
        json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call",
               "params": {"name": "pool_health", "arguments": {}}}),
    )
    .await
    .unwrap();
    let v: Value = r.json().await.unwrap();
    assert!(v["result"]["content"].is_array(), "{v}");
    let r = call(
        Some(mini.clone()),
        json!([{"jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": {"name": "set_weight"}}]),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 400, "no batches");
    let list = http
        .get(format!("{base}/fleet/v1/mcp-broker"))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(&mini)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(list["pool_mcp"], true, "{list}");

    let r = call(None, json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = call(
        Some(token(Role::View, "phone")),
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 403, "machines only");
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
            shown: false,
            salt: None,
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
        Some(booted.app.mcp_key.clone()),
        false,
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

/// A machine's Claude Code through its agent's inference relay: the request reaches the pool's
/// real inference route over the fleet server's TLS with the machine's own pool key, the journal
/// names the machine as for a direct call, and the pool still refuses a request without the key.
#[tokio::test]
async fn a_machine_relays_inference_to_the_pool_as_itself() {
    use crate::support::fake_anthropic::{FakeAnthropic, Hold, Reply, MESSAGES};
    use futures_util::StreamExt;
    use pooltime::fleet::agent::inference::{bind, relay_url, Relay};

    let fake = FakeAnthropic::start().await;
    let frame =
        |name: &str, data: Value| (Duration::ZERO, format!("event: {name}\ndata: {data}\n\n"));
    fake.script(
        MESSAGES,
        vec![Reply::sse(vec![
            frame(
                "message_start",
                json!({"type": "message_start", "message": {"id": "msg_r", "type": "message",
                       "role": "assistant", "model": "claude", "content": [],
                       "usage": {"input_tokens": 1, "output_tokens": 1}}}),
            ),
            frame(
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": "hello through the relay"}}),
            ),
            frame("message_stop", json!({"type": "message_stop"})),
        ])
        // Upstream keeps the body open: only a streamed relay delivers the events now.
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
        None,
        false,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "https://127.0.0.1:{}",
        listener.local_addr().unwrap().port()
    );
    let fleet = tokio::spawn(hosted.clone().serve_on(listener));
    let pem = std::fs::read_to_string(dir.path().join("tls").join("cert.pem")).unwrap();
    let code = hosted
        .auth
        .create_join_code(
            Role::Machine,
            "mini",
            JOIN_TTL,
            &base,
            CodeTrust::Pinned(&hosted.fingerprint),
        )
        .unwrap();
    let token = hosted
        .auth
        .redeem(&JoinCode::decode(&code).unwrap().code)
        .unwrap()
        .0;
    let pool_key = hosted.auth.issue_proxy_key("mini").unwrap();
    let relay = Relay::with_client(tls::pinned_client(&pem).unwrap(), &base, &token);
    let relay_listener = bind(0).await.unwrap();
    let url = relay_url(relay_listener.local_addr().unwrap().port());
    let relay_task = tokio::spawn(relay.serve(relay_listener));

    let body = json!({"model": "claude-sonnet-4-5", "max_tokens": 64, "stream": true,
                      "messages": [{"role": "user", "content": "hi"}]});
    let http = reqwest::Client::new();
    let messages = |key: Option<&str>| {
        let mut r = http
            .post(format!("{url}/v1/messages"))
            .header("anthropic-version", "2023-06-01")
            .json(&body);
        if let Some(k) = key {
            r = r.bearer_auth(k);
        }
        r.send()
    };
    // Without the machine's pool key the pool itself refuses, and that answer comes back as is.
    let refused = messages(None).await.unwrap();
    assert_eq!(refused.status(), 401);
    assert!(refused.headers().contains_key("x-pooltime-request-id"));
    assert!(fake.requests_to(MESSAGES).is_empty());

    let resp = messages(Some(&pool_key)).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().contains_key("x-pooltime-request-id"));
    let mut stream = resp.bytes_stream();
    let mut got = String::new();
    while !got.contains("message_stop") {
        let chunk = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("events before upstream ends its body")
            .expect("more body")
            .unwrap();
        got.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    assert!(got.contains("hello through the relay"), "{got}");
    drop(stream);

    // Upstream got the account's credential, never the machine's key or fleet token.
    let sent = &fake.requests_to(MESSAGES)[0];
    let headers = format!("{:?}", sent.headers);
    assert!(!headers.contains(&token), "{headers}");
    assert!(!headers.contains(&pool_key), "{headers}");
    assert!(sent.header(VERSION_HEADER).is_none(), "{headers}");
    // The journal names the machine, as for a direct call with its key.
    crate::support::eventually("journal row naming the machine", async || {
        pool.store
            .read(|c| pooltime::store::journal::list(c, false, 10))
            .unwrap()
            .iter()
            .any(|r| r.request.client.as_deref() == Some("mini"))
    })
    .await;
    // The pool's health and the model list relay too.
    let health = http.get(format!("{url}/health")).send().await.unwrap();
    assert_eq!(health.status(), 200);
    let models: Value = http
        .get(format!("{url}/v1/models"))
        .bearer_auth(&pool_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(models["data"].is_array(), "{models}");
    relay_task.abort();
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
            at: None,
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
/// it asks as before. The file the agent really read, when not the one asked for, comes back in
/// `x-pooltime-path`.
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
                let at = r
                    .headers()
                    .get("x-pooltime-path")
                    .map(|v| v.to_str().unwrap().to_owned());
                (r.status().as_u16(), at, r.bytes().await.unwrap())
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
                offset: None,
                len: None,
            },
            "{query}"
        );
        let path = format!("/fleet/v1/commands/{}/result", cmds[0].id);
        // An agent that found the file elsewhere says where; the view gets it percent-encoded.
        let result = match session {
            Some(_) => json!({"ok": true, "data": "aGk=", "path": "/Users/me/out/spec 2.md"}),
            None => json!({"ok": true, "data": "aGk="}),
        };
        f.req("POST", &path, Some(&m_token), Some(result)).await;
        let (status, at, body) = file.await.unwrap();
        assert_eq!(status, 200);
        assert_eq!(&body[..], b"hi");
        assert_eq!(
            at.as_deref(),
            session.map(|_| "%2FUsers%2Fme%2Fout%2Fspec%202.md"),
            "{query}"
        );
    }
}

// ---- The assistant end to end: a real fleet server running the assistant, a real agent, a fake
// `claude` per profile and a fake FCM. ----

/// A fake `claude`. It logs `config dir|cwd|args` per run (a `-p` run logs only `-p`, its
/// `--add-dir` folders, `--strict-mcp-config`, and its `--settings` and `--disallowedTools`
/// values, never the prompt), lists `$CLAUDE_CONFIG_DIR/agents.json`, and answers `-p` with
/// `$FAKE_DIR/verdict.json`. Named `claude` so one agent may serve several profiles.
const ASSISTANT_CLAUDE: &str = r#"#!/bin/sh
if [ "$1" = "-p" ]; then
  line="${CLAUDE_CONFIG_DIR-<unset>}|$PWD|-p"
  prev=""
  for a in "$@"; do
    [ "$a" = "--" ] && break
    [ "$prev" = "--add-dir" ] && line="$line|add-dir=$a"
    [ "$prev" = "--settings" ] && line="$line|settings=$a"
    [ "$prev" = "--disallowedTools" ] && line="$line|disallowed=$a"
    [ "$a" = "--strict-mcp-config" ] && line="$line|strict-mcp-config"
    prev="$a"
  done
  printf '%s\n' "$line" >> "$FAKE_DIR/calls.log"
  cat "$FAKE_DIR/verdict.json"
  exit 0
fi
printf '%s|%s|%s\n' "${CLAUDE_CONFIG_DIR-<unset>}" "$PWD" "$*" >> "$FAKE_DIR/calls.log"
case "$1" in
  --version) echo "2.1.99 (Claude Code)" ;;
  agents) cat "$CLAUDE_CONFIG_DIR/agents.json" 2>/dev/null || { : > "$CLAUDE_CONFIG_DIR/.claude.json"; echo '[]'; } ;;
  *) true ;;
esac
"#;

/// What the stuck session asks, what the judge would answer and why: session text that must
/// never reach the server's disk for a profile that keeps none. No keyword-screen word in them
/// ("migration" would be held at `safe`).
const STUCK_ASKS: &str = "Want me to run the remaining integration tests on this branch?";
const STUCK_REPLY: &str = "Yes, run the remaining integration tests on this branch.";
const STUCK_REASON: &str = "The standing rule says to run them.";
/// The standing rule the judge quotes, which the server looks up in the profile's file.
const STUCK_RULE: &str = "Run the remaining integration tests on a branch.";
/// The URL the pooled profile's settings point at (never contacted).
const GATEWAY: &str = "https://127.0.0.1:9/inference";

/// One profile's run of the fake `claude`.
struct ClaudeCall {
    dir: String,
    args: String,
}

/// Profile folders in a temp dir, a git repo per project, the agent's fleet dir and the fake.
struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    /// Profiles named `names` (`.claude-personal`, say), each listing no sessions.
    fn new(names: &[&str]) -> Machine {
        use std::os::unix::fs::PermissionsExt;
        let m = Machine {
            root: tempfile::tempdir().unwrap(),
        };
        for n in names {
            std::fs::create_dir_all(m.profile(n)).unwrap();
            std::fs::write(m.profile(n).join("agents.json"), "[]").unwrap();
        }
        let bin = m.root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("claude"), ASSISTANT_CLAUDE).unwrap();
        std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        // A High-confidence reply to a reversible, private step a standing rule answers. The
        // session blocks with `needs`, so the detector confirms a Question, and the loop keeps
        // that over the judge's lower-risk `offer` label. At `safe` a Question is sent only when
        // a standing rule answers it: `rule_cited: true` is what lets this blocked session be
        // answered at `safe` (without it, the item is held).
        let verdict = json!({
            "stall": "offer", "verdict": "reply", "ask_type": "none",
            "reply": STUCK_REPLY, "owner_question": null, "steps": [], "suggested_answers": [],
            "reason": STUCK_REASON, "precedent": null, "rule_cited": true,
            "grounds": {"kind": "rule", "quote": STUCK_RULE},
            "confidence": "high", "decision_key": "run-remaining-tests",
            "reversible": true, "private": true,
        });
        let out = json!({"type": "result", "is_error": false, "structured_output": verdict});
        std::fs::write(m.root.path().join("verdict.json"), out.to_string()).unwrap();
        m
    }

    fn profile(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn fleet_dir(&self) -> PathBuf {
        self.root.path().join("fleet")
    }

    /// The profile runs on the pool: its settings point Claude Code at the fleet's gateway.
    fn pooled(&self, name: &str) {
        std::fs::write(
            self.profile(name).join("settings.json"),
            json!({"env": {"ANTHROPIC_BASE_URL": GATEWAY}}).to_string(),
        )
        .unwrap();
    }

    /// A git checkout whose origin is `github.com/<project>`.
    fn repo(&self, project: &str) -> PathBuf {
        let dir = self.root.path().join("src").join(project.replace('/', "-"));
        std::fs::create_dir_all(&dir).unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "remote",
                "add",
                "origin",
                &format!("https://github.com/{project}.git"),
            ],
        ] {
            let out = procs::output(Command::new("git").args(&args).current_dir(&dir));
            assert!(out.status.success(), "git {args:?}");
        }
        dir
    }

    /// List one session of job `job` in `profile`, started in `cwd`: working, or blocked on
    /// [`STUCK_ASKS`].
    fn session(&self, profile: &str, job: &str, name: &str, cwd: &Path, blocked: bool) {
        let state = if blocked { "blocked" } else { "working" };
        let sid = session_id(job);
        let cwd = cwd.to_string_lossy();
        let row = json!({"id": job, "sessionId": sid, "name": name, "cwd": cwd,
            "kind": "background", "state": state});
        std::fs::write(
            self.profile(profile).join("agents.json"),
            json!([row]).to_string(),
        )
        .unwrap();
        let mut file = json!({"sessionId": sid, "name": name, "state": state, "cwd": cwd});
        if blocked {
            file["needs"] = json!(STUCK_ASKS);
        }
        let jobs = self.profile(profile).join("jobs").join(job);
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::write(jobs.join("state.json"), file.to_string()).unwrap();
    }

    /// The session's job file (a reply the agent could not hand to a running service is queued
    /// there as `queuedPrompt`).
    fn job_state(&self, profile: &str, job: &str) -> Value {
        let path = self
            .profile(profile)
            .join("jobs")
            .join(job)
            .join("state.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn calls(&self) -> Vec<ClaudeCall> {
        std::fs::read_to_string(self.root.path().join("calls.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let mut parts = l.splitn(3, '|');
                let dir = parts.next()?.to_string();
                let _cwd = parts.next()?;
                Some(ClaudeCall {
                    dir,
                    args: parts.next()?.to_string(),
                })
            })
            .collect()
    }

    fn judge_runs(&self) -> Vec<ClaudeCall> {
        self.calls()
            .into_iter()
            .filter(|c| c.args == "-p" || c.args.starts_with("-p|"))
            .collect()
    }

    /// The agent's status line cache, once it exists.
    fn status_cache(&self) -> Option<Value> {
        let text = std::fs::read_to_string(self.fleet_dir().join("assistant-status.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Join `f` as machine `name`, serving `profiles` (the first is the default) with the fake.
    async fn join(&self, f: &Fleet, name: &str, profiles: &[&str]) -> AgentConfig {
        let fleet_dir = self.fleet_dir();
        agent::join(&fleet_dir, &f.join_code(Role::Machine, name))
            .await
            .unwrap();
        let mut cfg = AgentConfig::load(&fleet_dir).unwrap();
        cfg.claude = vec![self.root.path().join("bin/claude").to_string_lossy().into()];
        cfg.claude_profiles = profiles
            .iter()
            .map(|p| self.profile(p).to_string_lossy().into_owned())
            .collect();
        cfg.gateway_url = Some(GATEWAY.into());
        cfg.ssh = Some(format!("x@{name}.local"));
        cfg.auto_update = false;
        cfg.save(&fleet_dir).unwrap();
        AgentConfig::load(&fleet_dir).unwrap()
    }

    fn cli(&self) -> ClaudeCli {
        let mut cli = ClaudeCli::new(vec![self
            .root
            .path()
            .join("bin/claude")
            .to_string_lossy()
            .into()]);
        cli.env
            .insert("FAKE_DIR".into(), self.root.path().to_string_lossy().into());
        cli
    }
}

fn session_id(job: &str) -> String {
    format!("{job}-0000-0000-0000-000000000001")
}

/// A fleet server with the assistant on (`cfg`, looking at a stall at once) and `push`, its push
/// watcher and the assistant's loop running, as `pooltime server run` starts them.
async fn assistant_fleet(cfg: AssistantCfg, push: PushCfg) -> Fleet {
    let f = start_in(|dir| Settings {
        push,
        assistant: AssistantCfg {
            enabled: true,
            grace: Duration::ZERO,
            ..cfg
        },
        assistant_dir: Some(dir.join("assistant")),
        ..Settings::default()
    })
    .await;
    assert!(f.auth.assistant.is_some(), "the assistant is on");
    f.auth.start_push();
    server::assistant::run::spawn(&f.auth);
    f
}

/// The owner's rules file for `profile`, with [`STUCK_RULE`] in it.
fn stuck_rule(f: &Fleet, profile: &str) {
    let dir = f.dir.path().join("assistant/rules");
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!("## Never ask\n- {STUCK_RULE}\n");
    std::fs::write(dir.join(format!("{profile}.md")), text).unwrap();
}

/// A view with one phone registered for pushes.
async fn phone(f: &Fleet) -> String {
    let v = f.join(Role::View, "phone").await;
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/register",
            Some(&v),
            Some(json!({"token": "live-token", "platform": "android"})),
        )
        .await;
    assert_eq!(r.status(), 200);
    v
}

async fn get_json(f: &Fleet, path: &str, token: &str) -> Value {
    let r = f.req("GET", path, Some(token), None).await;
    assert_eq!(r.status(), 200, "{path}");
    r.json().await.unwrap()
}

/// Generous: the machine running the tests may be busy.
const E2E_WAIT: Duration = Duration::from_secs(90);

/// Wait (up to [`E2E_WAIT`]) for `check`.
async fn soon(what: &str, mut check: impl AsyncFnMut() -> bool) {
    crate::support::until(what, E2E_WAIT, Duration::from_millis(200), async || {
        check().await.then_some(())
    })
    .await
}

/// The session is in the fleet, in `project`, and the push watcher has had time to take the
/// machine's baseline (so the block that follows is news).
async fn listed_working(f: &Fleet, view: &str, sid: &str, project: &str) {
    soon("the session in the fleet", async || {
        let snap: Snapshot = f
            .req("GET", "/fleet/v1/sessions", Some(view), None)
            .await
            .json()
            .await
            .unwrap();
        snap.sessions
            .iter()
            .any(|s| s.info.session_id == sid && s.info.project == project)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
}

/// The generic "needs input" pushes the fake FCM has seen.
fn needs_input_pushes(fcm: &crate::fleet_push::Fake) -> usize {
    fcm.fcm()
        .iter()
        .filter(|(_, _, b)| b["message"]["data"]["event"] == "needs_input")
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn assistant_answers_a_stuck_session_at_safe_end_to_end() {
    let fcm = crate::fleet_push::fake().await;
    let keys = tempfile::tempdir().unwrap();
    let sa = crate::fleet_push::service_account(keys.path(), &fcm);
    let f = assistant_fleet(
        AssistantCfg::default(),
        crate::fleet_push::push_cfg(&sa, &fcm),
    )
    .await;
    let view = phone(&f).await;
    stuck_rule(&f, "claude-personal");

    let m = Machine::new(&[".claude-personal"]);
    m.pooled(".claude-personal");
    let repo = m.repo("o/homelab");
    m.session(".claude-personal", "aaaa1111", "tidy-up", &repo, false);
    let cfg = m.join(&f, "mini", &[".claude-personal"]).await;
    let agent = crate::fleet_agent::spawn_agent_with(cfg, m.cli());
    let sid = session_id("aaaa1111");
    listed_working(&f, &view, &sid, "o/homelab").await;

    // The owner raises the project to safe; the assistant sees it there.
    let r = f
        .req(
            "PUT",
            "/fleet/v1/assistant/settings",
            Some(&view),
            Some(json!({"profile": "claude-personal", "project": "o/homelab", "level": "safe"})),
        )
        .await;
    assert_eq!(r.status(), 200);
    soon("the session at safe", async || {
        let snap = get_json(&f, "/fleet/v1/sessions", &view).await;
        snap["assistant"]["levels"][&sid] == "safe"
    })
    .await;

    // It stalls: the assistant judges it in its own profile and answers it.
    m.session(".claude-personal", "aaaa1111", "tidy-up", &repo, true);
    soon("the reply delivered to the session", async || {
        m.calls().iter().any(|c| c.args == "respawn aaaa1111")
    })
    .await;
    assert_eq!(
        m.job_state(".claude-personal", "aaaa1111")["queuedPrompt"],
        STUCK_REPLY
    );
    let personal = m.profile(".claude-personal").to_string_lossy().into_owned();
    let runs = m.judge_runs();
    assert_eq!(runs.len(), 1, "one judge run");
    assert_eq!(runs[0].dir, personal);
    // No MCP server or tool, and none of the profile's hooks.
    let flags: Vec<&str> = runs[0].args.split('|').collect();
    assert!(flags.contains(&"strict-mcp-config"), "{}", runs[0].args);
    assert!(
        flags.contains(&r#"settings={"disableAllHooks":true}"#),
        "{}",
        runs[0].args
    );
    assert!(
        flags.iter().any(|f| f
            .strip_prefix("disallowed=")
            .is_some_and(|d| d.split(',').any(|t| t == "mcp__*"))),
        "{}",
        runs[0].args
    );

    soon("one handled item", async || {
        let o = get_json(&f, "/fleet/v1/assistant", &view).await;
        o["handled"].as_array().is_some_and(|h| h.len() == 1)
    })
    .await;
    let o = get_json(&f, "/fleet/v1/assistant", &view).await;
    let item = &o["handled"][0];
    assert_eq!(item["session_id"], sid.as_str());
    assert_eq!(item["kind"], "handled");
    assert_eq!(item["level"], "safe");
    assert_eq!(item["reply"], STUCK_REPLY);
    assert_eq!(o["needs_you"], json!([]));

    // The agent's status line cache lists the session at safe.
    soon("the status cache", async || {
        m.status_cache()
            .is_some_and(|c| c["sessions"][&sid]["level"] == "safe")
    })
    .await;

    // The generic push was held back for the assistant, which answered: the phone hears nothing,
    // not even a late one sent once the claim's settle time is up.
    tokio::time::sleep(server::assistant::claims::SETTLE + Duration::from_secs(3)).await;
    assert_eq!(needs_input_pushes(&fcm), 0, "{:?}", fcm.fcm());
    assert!(fcm.fcm().is_empty(), "{:?}", fcm.fcm());
    agent.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_profile_runs_in_its_own_profile_end_to_end() {
    use pooltime::fleet::agent::share::project_dir_name;

    // The work profile is raised to safe in the config; it keeps no text (the default for a
    // profile off the pool).
    let mut cfg = AssistantCfg::default();
    cfg.profiles.insert(
        "claude-work".into(),
        ProfileCfg {
            max_level: Some(Level::Safe),
            default_level: Some(Level::Safe),
            ..ProfileCfg::default()
        },
    );
    let f = assistant_fleet(cfg, PushCfg::default()).await;
    let view = f.join(Role::View, "laptop").await;
    stuck_rule(&f, "claude-work");

    let m = Machine::new(&[".claude-personal", ".claude-work"]);
    m.pooled(".claude-personal");
    let repo = m.repo("o/shop-app");
    // Both profiles have a memory folder for the project; only the work one may be read.
    let memory = |p: &str| {
        let d = m
            .profile(p)
            .join("projects")
            .join(project_dir_name(&repo))
            .join("memory");
        std::fs::create_dir_all(&d).unwrap();
        d.to_string_lossy().into_owned()
    };
    let (personal_memory, work_memory) = (memory(".claude-personal"), memory(".claude-work"));
    m.session(".claude-work", "cccc3333", "work-task", &repo, false);
    let agent_cfg = m
        .join(&f, "mini", &[".claude-personal", ".claude-work"])
        .await;
    let agent = crate::fleet_agent::spawn_agent_with(agent_cfg, m.cli());
    let sid = session_id("cccc3333");
    listed_working(&f, &view, &sid, "o/shop-app").await;

    m.session(".claude-work", "cccc3333", "work-task", &repo, true);
    soon("the reply delivered to the work session", async || {
        m.calls().iter().any(|c| c.args == "respawn cccc3333")
    })
    .await;

    let (personal, work) = (
        m.profile(".claude-personal").to_string_lossy().into_owned(),
        m.profile(".claude-work").to_string_lossy().into_owned(),
    );
    let runs = m.judge_runs();
    assert_eq!(runs.len(), 1, "one judge run");
    for run in &runs {
        assert_eq!(run.dir, work, "the judge runs in the work profile");
        assert!(!run.args.contains(&personal), "{}", run.args);
        assert!(
            run.args.contains(&format!("add-dir={work_memory}")),
            "{}",
            run.args
        );
        assert!(!run.args.contains(&personal_memory));
    }
    let respawn: Vec<_> = m
        .calls()
        .into_iter()
        .filter(|c| c.args.starts_with("respawn"))
        .collect();
    assert!(respawn.iter().all(|c| c.dir == work));
    assert_eq!(
        m.job_state(".claude-work", "cccc3333")["queuedPrompt"],
        STUCK_REPLY
    );

    // The item is there, without its text on the server's disk.
    soon("the handled work item", async || {
        let o = get_json(&f, "/fleet/v1/assistant", &view).await;
        o["handled"]
            .as_array()
            .is_some_and(|h| h.iter().any(|i| i["session_id"] == sid.as_str()))
    })
    .await;
    let o = get_json(&f, "/fleet/v1/assistant", &view).await;
    assert_eq!(o["handled"][0]["profile"], "claude-work");
    // The item's line in the decision log, written with its row; then a settle, so the scan
    // covers the activity entry and any write that follows it.
    let decisions = f.dir.path().join("assistant/decisions.md");
    soon("the item in the decision log", async || {
        std::fs::read_to_string(&decisions).is_ok_and(|t| {
            t.lines()
                .any(|l| l.contains(&format!("session={sid}")) && l.contains("kind=handled"))
        })
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut files = Vec::new();
    let mut dirs = vec![f.dir.path().to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else {
                files.push(p);
            }
        }
    }
    assert!(files.iter().any(|p| p.ends_with("fleet.db")));
    for p in &files {
        let bytes = std::fs::read(p).unwrap();
        for text in [STUCK_ASKS, STUCK_REPLY, STUCK_REASON, "work-task"] {
            assert!(
                !bytes.windows(text.len()).any(|w| w == text.as_bytes()),
                "{} holds session text",
                p.display()
            );
        }
    }
    agent.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_watch_never_runs_claude_p() {
    let fcm = crate::fleet_push::fake().await;
    let keys = tempfile::tempdir().unwrap();
    let sa = crate::fleet_push::service_account(keys.path(), &fcm);
    let f = assistant_fleet(
        AssistantCfg::default(),
        crate::fleet_push::push_cfg(&sa, &fcm),
    )
    .await;
    let view = phone(&f).await;

    let m = Machine::new(&[".claude-personal"]);
    m.pooled(".claude-personal");
    let repo = m.repo("o/homelab");
    m.session(".claude-personal", "aaaa1111", "tidy-up", &repo, false);
    let cfg = m.join(&f, "mini", &[".claude-personal"]).await;
    let agent = crate::fleet_agent::spawn_agent_with(cfg, m.cli());
    let sid = session_id("aaaa1111");
    listed_working(&f, &view, &sid, "o/homelab").await;

    // No settings: the project is at watch. The stall is listed with its own question and the
    // phone gets the generic push.
    m.session(".claude-personal", "aaaa1111", "tidy-up", &repo, true);
    soon("one held item", async || {
        let o = get_json(&f, "/fleet/v1/assistant", &view).await;
        o["needs_you"].as_array().is_some_and(|h| h.len() == 1)
    })
    .await;
    let o = get_json(&f, "/fleet/v1/assistant", &view).await;
    let item = &o["needs_you"][0];
    assert_eq!(item["session_id"], sid.as_str());
    assert_eq!(item["kind"], "held");
    assert_eq!(item["level"], "watch");
    assert_eq!(item["question"], STUCK_ASKS);
    soon("the generic push", async || needs_input_pushes(&fcm) == 1).await;

    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(m.judge_runs().is_empty(), "no claude -p at watch");
    assert!(m.calls().iter().all(|c| !c.args.starts_with("respawn")));
    assert_eq!(needs_input_pushes(&fcm), 1);
    let o = get_json(&f, "/fleet/v1/assistant", &view).await;
    assert_eq!(o["needs_you"].as_array().map(Vec::len), Some(1));
    assert_eq!(o["handled"], json!([]));
    agent.stop().await;
}

/// A host that is one release behind and can update itself; records each start.
#[derive(Default)]
struct BehindHost {
    started: std::sync::Mutex<Vec<bool>>,
}

#[async_trait::async_trait]
impl server::remote_update::Starter for BehindHost {
    async fn latest(&self) -> anyhow::Result<pooltime::version::Version> {
        Ok(pooltime::version::Version::parse("999.0.0").unwrap())
    }
    fn installed(&self) -> Option<pooltime::version::Version> {
        pooltime::version::Version::parse(env!("CARGO_PKG_VERSION"))
    }
    fn blocked(&self) -> Option<String> {
        None
    }
    fn start(&self, stale: bool) -> anyhow::Result<()> {
        self.started.lock().unwrap().push(stale);
        Ok(())
    }
    fn attempt(&self) -> Option<pooltime::fleet::selfupdate::Attempt> {
        None
    }
}

#[tokio::test]
async fn an_admin_view_updates_the_fleet_and_agents_hear_the_nudge() {
    let host = std::sync::Arc::new(BehindHost::default());
    let starter = server::remote_update::StarterRef(host.clone());
    let f = start_in(|dir| Settings {
        update_dir: Some(dir.to_path_buf()),
        update_starter: Some(starter),
        ..Settings::default()
    })
    .await;
    let view = f.join(Role::View, "laptop").await;
    let admin = f.join(Role::Admin, "boss").await;
    let m = f.join(Role::Machine, "mini").await;
    let path = "/fleet/v1/update";
    // Only admin views, for both reading and asking.
    for token in [&view, &m] {
        assert_eq!(f.req("GET", path, Some(token), None).await.status(), 403);
        let r = f.req("POST", path, Some(token), Some(json!({}))).await;
        assert_eq!(r.status(), 403);
    }
    // A check starts nothing and nudges nobody.
    let st: Value = f
        .req("POST", path, Some(&admin), Some(json!({"check": true})))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(st["action"], "updating");
    assert_eq!(st["target"], "999.0.0");
    assert_eq!(st["running"], env!("CARGO_PKG_VERSION"));
    assert!(host.started.lock().unwrap().is_empty());
    let answer: Value = f
        .report(&m, &machine("mini", &[], 0))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(answer["update"].get("nudge_ms"), None);
    // The real one starts the host's update and the agents hear the nudge.
    let st: Value = f
        .req("POST", path, Some(&admin), Some(json!({})))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(*host.started.lock().unwrap(), [false]);
    let nudge = st["nudge_ms"].as_u64().unwrap();
    let answer: Value = f
        .report(&m, &machine("mini", &[], 0))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(answer["update"]["nudge_ms"].as_u64(), Some(nudge));
    let got: Value = f
        .req("GET", path, Some(&admin), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(got["nudge_ms"].as_u64(), Some(nudge));
    assert!(f
        .dir
        .path()
        .join(server::remote_update::NUDGE_FILE)
        .exists());
}

#[tokio::test]
async fn model_changes_route_to_the_holder_and_check_capability_and_values() {
    let f = start(Settings::default()).await;
    let a = f.join(Role::Machine, "a").await;
    let b = f.join(Role::Machine, "b").await;
    let v = f.join(Role::View, "laptop").await;
    let mut report_b = machine("b", &["app"], 1);
    report_b.capabilities.push("session_model".into());
    f.report(&a, &machine("a", &["app"], 1)).await;
    f.report(&b, &report_b).await;
    let snap: Value = f
        .req("GET", "/fleet/v1/sessions", Some(&v), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(snap["server_capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("session_model")));

    // `a` predates model changes.
    let r = f
        .req(
            "POST",
            "/fleet/v1/sessions/a-s0/model",
            Some(&v),
            Some(json!({"model": "sonnet"})),
        )
        .await;
    assert_eq!(r.status(), 409);
    for body in [
        json!({}),
        json!({"model": "", "effort": " "}),
        json!({"model": "a b"}),
        json!({"effort": "ultra"}),
    ] {
        let r = f
            .req(
                "POST",
                "/fleet/v1/sessions/b-s0/model",
                Some(&v),
                Some(body.clone()),
            )
            .await;
        assert_eq!(r.status(), 400, "{body}");
    }

    let sent = {
        let (client, url, token) = (
            f.client.clone(),
            format!("{}/fleet/v1/sessions/b-s0/model", f.base),
            v.clone(),
        );
        tokio::spawn(async move {
            client
                .post(url)
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .json(&json!({"model": "sonnet", "effort": "default"}))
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
        FleetCommand::SetModel {
            session_id: "b-s0".into(),
            model: Some("sonnet".into()),
            effort: Some("default".into()),
        }
    );
    f.req(
        "POST",
        &format!("/fleet/v1/commands/{}/result", cmds[0].id),
        Some(&b),
        Some(json!(CommandResult {
            ok: true,
            model_change: Some("applied".into()),
            ..Default::default()
        })),
    )
    .await;
    let out = sent.await.unwrap();
    assert_eq!(out["machine"], "b");
    assert_eq!(out["result"]["model_change"], "applied");
}

#[tokio::test]
async fn a_start_with_an_effort_goes_only_to_an_agent_that_takes_it() {
    let f = start(Settings::default()).await;
    let old = f.join(Role::Machine, "old").await;
    let new = f.join(Role::Machine, "new").await;
    let v = f.join(Role::View, "laptop").await;
    let mut report_new = machine("new", &["app"], 0);
    report_new
        .capabilities
        .extend(["model".into(), "session_model".into()]);
    f.report(&old, &machine("old", &["app"], 0)).await;
    f.report(&new, &report_new).await;

    let r = f
        .req(
            "POST",
            "/fleet/v1/dispatch",
            Some(&v),
            Some(json!({"repo": "app", "name": "n", "prompt": "p", "effort": "extreme"})),
        )
        .await;
    assert_eq!(r.status(), 400);
    let r = f
        .req(
            "POST",
            "/fleet/v1/dispatch",
            Some(&v),
            Some(json!({"repo": "app", "name": "n", "prompt": "p", "effort": "low", "machine": "old"})),
        )
        .await;
    assert_eq!(r.status(), 409);

    let sent = {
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
                .json(&json!({"repo": "app", "name": "n", "prompt": "p", "model": "opus", "effort": "xhigh"}))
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
    match &cmds[0].command {
        FleetCommand::Dispatch { model, effort, .. } => {
            assert_eq!(model.as_deref(), Some("opus"));
            assert_eq!(effort.as_deref(), Some("xhigh"));
        }
        other => panic!("{other:?}"),
    }
    f.req(
        "POST",
        &format!("/fleet/v1/commands/{}/result", cmds[0].id),
        Some(&new),
        Some(json!(CommandResult {
            ok: true,
            session_id: Some("new-s9".into()),
            ..Default::default()
        })),
    )
    .await;
    assert_eq!(sent.await.unwrap()["machine"], "new");
}

// ---- Answers to a dialog, question by question, through the plugin's hook. ----

/// The command Claude Code runs beside a question dialog, as the pooltime plugin has it.
fn dialog_hook() -> String {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/pooltime/hooks/hooks.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let hook = &v["hooks"]["PermissionRequest"][0];
    assert_eq!(hook["matcher"], "AskUserQuestion");
    hook["hooks"][0]["command"].as_str().unwrap().to_owned()
}

/// [`dialog_hook`] as Claude Code runs it, with `pooltime` found in `bin` and its home at `home`.
fn run_dialog_hook(bin: &Path, home: &Path, input: &Value) -> std::process::Child {
    run_hook(&dialog_hook(), bin, home, input)
}

fn run_hook(command: &str, bin: &Path, home: &Path, input: &Value) -> std::process::Child {
    use std::io::Write;
    use std::process::Stdio;
    let mut c = Command::new("/bin/sh");
    c.args(["-c", command])
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", home)
        .env("POOLTIME_HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = procs::spawn(&mut c);
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes());
    child
}

#[test]
fn the_dialog_hook_says_nothing_where_pooltime_is_missing_old_or_has_no_agent() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let pooltime = bin.join("pooltime");
    let quiet = |what: &str| {
        let out = run_dialog_hook(&bin, d.path(), &json!({}))
            .wait_with_output()
            .unwrap();
        let said = (out.status.code(), out.stdout.len(), out.stderr.len());
        assert_eq!(said, (Some(0), 0, 0), "{what}: {out:?}");
    };
    // One from before the hook: it knows no such command.
    std::fs::write(
        &pooltime,
        "#!/bin/sh\necho 'unrecognized subcommand' >&2\nexit 2\n",
    )
    .unwrap();
    std::fs::set_permissions(&pooltime, std::fs::Permissions::from_mode(0o755)).unwrap();
    quiet("old");
    std::fs::remove_file(&pooltime).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pooltime"), &pooltime).unwrap();
    quiet("no agent");
}

/// The plugin's hook for the prompt to enter a worktree, as Claude Code runs it: with no agent there,
/// a yes for the project's own once that is turned on, and nothing else.
#[test]
fn the_plugin_enters_a_worktree_of_the_same_project_once_turned_on() {
    use std::io::Write;
    use std::process::Stdio;
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/pooltime/hooks/hooks.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    // Claude Code runs both for this tool: this one, and the one beside any prompt.
    let hooks = &v["hooks"]["PermissionRequest"];
    assert_eq!(hooks[1]["matcher"], "EnterWorktree");
    let command = |n: usize| hooks[n]["hooks"][0]["command"].as_str().unwrap();
    let which = std::cell::Cell::new(1);

    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let (repo, bin, fleet) = (root.join("shop"), root.join("bin"), root.join("fleet"));
    for dir in [&repo, &bin, &fleet] {
        std::fs::create_dir(dir).unwrap();
    }
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pooltime"), bin.join("pooltime")).unwrap();
    let other = root.join("other");
    std::fs::create_dir(&other).unwrap();
    let git = |repo: &Path, args: &[&str]| {
        let mut c = Command::new("git");
        c.arg("-C").arg(repo);
        c.env("GIT_CEILING_DIRECTORIES", &root);
        c.args(["-c", "user.name=T", "-c", "user.email=user@example.com"]);
        let out = procs::output(c.args(args));
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    let own = repo.join(".claude/worktrees/own");
    let outside = root.join("outside");
    let others = other.join(".claude/worktrees/x");
    for (repo, at) in [(&repo, &own), (&repo, &outside), (&other, &others)] {
        if !repo.join(".git").exists() {
            git(repo, &["init", "-q"]);
            git(repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        }
        let at = at.to_str().unwrap();
        git(repo, &["worktree", "add", "-q", "--detach", at]);
    }
    // What the session's own environment says of git.
    let env = std::cell::RefCell::new(Vec::new());
    let said = |path: &Path| {
        let input = json!({"session_id": "s", "cwd": repo, "permission_mode": "auto",
            "agent_id": "a1", "hook_event_name": "PermissionRequest",
            "tool_name": "EnterWorktree", "tool_input": {"path": path}});
        let mut c = Command::new("/bin/sh");
        c.args(["-c", command(which.get())])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", &root)
            .env("POOLTIME_HOME", &root)
            .env("CLAUDE_PROJECT_DIR", &repo)
            .envs(env.borrow().iter().cloned())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = procs::spawn(&mut c);
        let mut to = child.stdin.take().unwrap();
        to.write_all(input.to_string().as_bytes()).unwrap();
        drop(to);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(said(&own), "", "no agent was ever set up");
    let toml = "server = \"https://fleet.example\"\ntoken = \"t\"\nmachine = \"mini\"\n\
                cert = \"cert.pem\"\n";
    std::fs::write(fleet.join("agent.toml"), toml).unwrap();
    assert_eq!(said(&own), "", "not turned on");
    let on = format!("{toml}[prompts]\nown_worktrees = true\n");
    std::fs::write(fleet.join("agent.toml"), on).unwrap();
    // macOS' `/usr/bin/git` looks for the real one at first use, and a busy runner takes longer for
    // that than the hook gives git. It remembers it for the same PATH and HOME.
    let mut first = Command::new("git");
    first
        .arg("--version")
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", &root);
    let out = procs::output(&mut first);
    assert!(out.status.success(), "{out:?}");
    let yes: Value = serde_json::from_str(&said(&own)).unwrap();
    let decision = &yes["hookSpecificOutput"]["decision"];
    assert_eq!(decision, &json!({"behavior": "allow"}));
    assert_eq!(said(&outside), "", "a worktree somewhere else");
    // It counts for nothing: git would answer for the repository named there.
    for vars in [
        vec![("GIT_DIR", other.join(".git"))],
        vec![
            ("GIT_DIR", other.join(".git")),
            ("GIT_WORK_TREE", other.clone()),
        ],
        vec![("GIT_COMMON_DIR", other.join(".git"))],
    ] {
        *env.borrow_mut() = vars.clone();
        assert_ne!(said(&own), "", "its own all the same, with {vars:?}");
        assert_eq!(said(&others), "", "the other one's, with {vars:?}");
    }

    // With Allow and Deny turned on as well, the yes is still given once, and no view is asked.
    env.borrow_mut().clear();
    let on = format!("{toml}[prompts]\nown_worktrees = true\nanswers = true\n");
    std::fs::write(fleet.join("agent.toml"), on).unwrap();
    let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    std::fs::set_permissions(&fleet, private).unwrap();
    let agent = std::os::unix::net::UnixListener::bind(fleet.join("hook.sock")).unwrap();
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = asked.clone();
    // It lets go of each at once.
    std::thread::spawn(move || {
        while agent.accept().is_ok() {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let asked = || asked.load(std::sync::atomic::Ordering::SeqCst);
    assert_ne!(said(&own), "");
    which.set(2);
    assert_eq!((said(&own), asked()), (String::new(), 0));
    assert_eq!((said(&outside), asked()), (String::new(), 1), "a view may");
    which.set(1);
    assert_eq!((said(&outside), asked()), (String::new(), 1));
}

/// The plugin updates itself, so its hook beside any prompt meets a pooltime that knows only the
/// ones for dialogs and worktrees. That would hold a subagent's prompt back for days, or answer
/// twice: it is called in a way it refuses.
#[test]
fn the_hook_beside_any_prompt_is_one_that_an_older_pooltime_refuses() {
    use std::os::unix::fs::PermissionsExt;
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/pooltime/hooks/hooks.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let hooks = v["hooks"]["PermissionRequest"].as_array().unwrap();
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let pooltime = bin.join("pooltime");
    // As 1.76 takes its arguments: `agent dialog-hook`, and nothing after it.
    let old = "#!/bin/sh\n[ \"$*\" = 'agent dialog-hook' ] && { echo yes; exit 0; }\n\
               echo 'unexpected argument' >&2\nexit 2\n";
    std::fs::write(&pooltime, old).unwrap();
    std::fs::set_permissions(&pooltime, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut said = Vec::new();
    for entry in hooks {
        let command = entry["hooks"][0]["command"].as_str().unwrap();
        let out = run_hook(command, &bin, d.path(), &json!({}));
        let out = out.wait_with_output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        let matcher = entry["matcher"].as_str().unwrap().to_owned();
        said.push((matcher, String::from_utf8(out.stdout).unwrap()));
    }
    let of = |m: &str, said: &str| (m.to_owned(), said.to_owned());
    let want = [
        of("AskUserQuestion", "yes\n"),
        of("EnterWorktree", "yes\n"),
        // Every tool but the two whose prompt takes more than a yes.
        of("^(?!AskUserQuestion$|ExitPlanMode$)", ""),
    ];
    assert_eq!(said, want);
}

/// Claude Code went away without a word to the hook, which waits on an agent that says nothing: it
/// is not left behind.
#[test]
fn a_dialog_hook_ends_when_its_parent_is_gone() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use std::time::Instant;
    for (tool, asks, hook) in [
        ("AskUserQuestion", json!({"questions": []}), "dialog-hook"),
        (
            "Bash",
            json!({"command": "git push"}),
            "dialog-hook --prompts",
        ),
    ] {
        let command = format!("\"$0\" agent {hook} < \"$1\" & read -r x");
        let d = tempfile::tempdir().unwrap();
        let own = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::create_dir(d.path().join("fleet")).unwrap();
        std::fs::set_permissions(d.path().join("fleet"), own).unwrap();
        let toml = "server = \"https://fleet.example\"\ntoken = \"t\"\nmachine = \"m\"\n\
                    cert = \"cert.pem\"\n[prompts]\nanswers = true\n";
        std::fs::write(d.path().join("fleet/agent.toml"), toml).unwrap();
        let listener = UnixListener::bind(d.path().join("fleet/hook.sock")).unwrap();
        let input = d.path().join("input");
        let hook = json!({"session_id": "s", "hook_event_name": "PermissionRequest",
        "tool_name": tool, "tool_input": asks});
        std::fs::write(&input, hook.to_string()).unwrap();
        // The parent: it starts the hook and stays until its own input closes.
        let mut c = Command::new("/bin/sh");
        c.args(["-c", &command])
            .arg(env!("CARGO_BIN_EXE_pooltime"))
            .arg(&input)
            .env("HOME", d.path())
            .env("POOLTIME_HOME", d.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut parent = procs::spawn(&mut c);
        listener.set_nonblocking(true).unwrap();
        let end = Instant::now() + E2E_WAIT;
        let mut hook = loop {
            match listener.accept() {
                Ok((c, _)) => break c,
                Err(_) => assert!(Instant::now() < end, "the hook never came"),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        hook.set_nonblocking(false).unwrap();
        hook.set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let mut said = [0; 1024];
        assert!(hook.read(&mut said).unwrap() > 0, "it says what it is for");
        if tool == "Bash" {
            // The agent is well, which it has to say there.
            let mut agent = hook.try_clone().unwrap();
            std::thread::spawn(move || {
                while agent.write_all(b"\n").is_ok() {
                    std::thread::sleep(Duration::from_secs(1));
                }
            });
        }
        let _ = parent.stdin.take().unwrap().write_all(b"\n");
        parent.wait().unwrap();
        // An error here is the time limit: the hook is still there. (It ends with this connection.)
        assert_eq!(hook.read(&mut said).expect("the hook ends"), 0, "{tool}");
    }
}

/// Claude Code 2.1.358 writes an open dialog's row to the transcript only where a `PreToolUse` hook
/// matches the tool; without the row neither the agent nor the assistant sees the dialog.
#[test]
fn the_plugin_makes_claude_code_write_an_open_dialog_down() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/pooltime/hooks/hooks.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let hook = &v["hooks"]["PreToolUse"][0];
    assert_eq!(hook["matcher"], "AskUserQuestion");
    let command = hook["hooks"][0]["command"].as_str().unwrap();
    let out = procs::output(Command::new("/bin/sh").args(["-c", command]).env_clear());
    let said = (out.status.code(), out.stdout.len(), out.stderr.len());
    assert_eq!(said, (Some(0), 0, 0), "it decides nothing: {out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dialogs_questions_are_answered_one_by_one_end_to_end() {
    use std::io::Write;
    let f = assistant_fleet(AssistantCfg::default(), PushCfg::default()).await;
    let view = f.join(Role::View, "laptop").await;
    let m = Machine::new(&[".claude-personal"]);
    m.pooled(".claude-personal");
    let repo = m.repo("o/shop-app");
    m.session(".claude-personal", "aaaa1111", "cart", &repo, true);
    let sid = session_id("aaaa1111");
    let project = m.profile(".claude-personal").join("projects/shop");
    std::fs::create_dir_all(&project).unwrap();
    let transcript = project.join(format!("{sid}.jsonl"));
    let questions = json!([
        {"question": "Which color?", "header": "Color", "multiSelect": false,
         "options": [{"label": "Red", "description": "warm"}, {"label": "Blue"}]},
        {"question": "Which fruits?", "header": "Fruits", "multiSelect": true,
         "options": [{"label": "Apple"}, {"label": "Plum"}]},
        {"question": "Which size?", "header": "Size", "multiSelect": false,
         "options": [{"label": "S"}, {"label": "M"}]},
    ]);
    let row = |v: Value| {
        let mut file = std::fs::File::options()
            .create(true)
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file, "{v}").unwrap();
    };
    row(json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "toolu_1", "name": "AskUserQuestion",
         "input": {"questions": questions}}]}}));
    let cfg = m.join(&f, "mini", &[".claude-personal"]).await;
    let agent = crate::fleet_agent::spawn_agent_with(cfg, m.cli());
    let socket = m.fleet_dir().join("hook.sock");
    soon("the agent listening", async || socket.exists()).await;

    let bin = m.root.path().join("tools");
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pooltime"), bin.join("pooltime")).unwrap();
    let input = json!({"session_id": sid, "transcript_path": transcript,
        "hook_event_name": "PermissionRequest", "tool_name": "AskUserQuestion",
        "tool_input": {"questions": questions}});
    let hook = run_dialog_hook(&bin, m.root.path(), &input);

    let mut id = 0;
    soon("the item, with its hook waiting", async || {
        let o = get_json(&f, "/fleet/v1/assistant", &view).await;
        let i = &o["needs_you"][0];
        id = i["id"].as_i64().unwrap_or_default();
        i["hook"] == true
    })
    .await;
    // Claude Code: what the hook prints is the dialog's answer.
    let session = tokio::task::spawn_blocking({
        let (questions, transcript) = (questions.clone(), transcript.clone());
        move || {
            let out = hook.wait_with_output().unwrap();
            assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
            let v: Value = serde_json::from_slice(&out.stdout).unwrap();
            let given = v["hookSpecificOutput"]["decision"]["updatedInput"].clone();
            let done = json!({"type": "user",
                "toolUseResult": {"questions": questions, "answers": given["answers"]},
                "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "x"}]}});
            let mut file = std::fs::File::options()
                .append(true)
                .open(transcript)
                .unwrap();
            writeln!(file, "{done}").unwrap();
            given
        }
    });
    let answers = json!([
        {"question": "Which color?", "words": "dark green, please"},
        {"question": "Which fruits?", "picked": ["Apple", "Plum"], "note": "ripe ones"},
    ]);
    let r = f
        .req(
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            Some(&view),
            Some(json!({"answers": answers})),
        )
        .await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["sent_as"], "answers", "{v}");
    assert_eq!(v["resolution"], "answered");
    assert_eq!(v["answers"], answers);
    assert_eq!(
        session.await.unwrap(),
        json!({"questions": questions,
            "answers": {"Which color?": "dark green, please", "Which fruits?": "Apple, Plum"},
            "annotations": {"Which fruits?": {"notes": "ripe ones"}}})
    );

    // Answered in the session instead: the next dialog's hook ends by itself, saying nothing.
    row(json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "toolu_2", "name": "AskUserQuestion",
         "input": {"questions": questions}}]}}));
    let hook = run_dialog_hook(&bin, m.root.path(), &input);
    soon("the next dialog's hook waiting", async || {
        let snap = get_json(&f, "/fleet/v1/sessions", &view).await;
        snap["sessions"][0]["dialog_hook"] == "toolu_2"
    })
    .await;
    row(
        json!({"type": "user", "toolUseResult": {"answers": {"Which size?": "M"}},
        "message": {"content": [
            {"type": "tool_result", "tool_use_id": "toolu_2", "content": "x"}]}}),
    );
    let out = tokio::task::spawn_blocking(move || hook.wait_with_output().unwrap());
    let out = tokio::time::timeout(E2E_WAIT, out).await.unwrap().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    agent.stop().await;
}

/// A prompt that the session shows is allowed, and a subagent's, which it doesn't while the hook waits,
/// denied: from a view, through the server and the agent, by what the hook prints.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_permission_prompt_is_allowed_or_denied_end_to_end() {
    use std::io::Write;
    let f = start(Settings::default()).await;
    let view = f.join(Role::View, "laptop").await;
    let m = Machine::new(&[".claude-personal"]);
    m.pooled(".claude-personal");
    let repo = m.repo("o/shop-app");
    m.session(".claude-personal", "aaaa1111", "cart", &repo, true);
    let sid = session_id("aaaa1111");
    let profile = m.profile(".claude-personal");
    let transcript = profile.join(format!("projects/shop/{sid}.jsonl"));
    let agents = transcript.with_extension("").join("subagents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(&transcript, "").unwrap();
    std::fs::create_dir_all(profile.join("sessions")).unwrap();
    // What Claude Code's process says of the session.
    let status = |v: Value| {
        let mut all = json!({"sessionId": sid, "unwatched": true});
        for (k, v) in v.as_object().unwrap() {
            all[k] = v.clone();
        }
        let at = profile.join("sessions/4242.json");
        std::fs::write(at, all.to_string()).unwrap();
    };
    let mut cfg = m.join(&f, "mini", &[".claude-personal"]).await;
    cfg.prompts.answers = true;
    // The hook looks there as well.
    cfg.save(&m.fleet_dir()).unwrap();
    let agent = crate::fleet_agent::spawn_agent_with(cfg, m.cli());
    let socket = m.fleet_dir().join("hook.sock");
    soon("the agent listening", async || socket.exists()).await;
    let bin = m.root.path().join("tools");
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pooltime"), bin.join("pooltime")).unwrap();
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/pooltime/hooks/hooks.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let entry = &v["hooks"]["PermissionRequest"][2];
    assert!(entry["hooks"][0]["timeout"].as_u64().unwrap() > 24 * 3600);
    let command = entry["hooks"][0]["command"].as_str().unwrap();

    for (subagent, decision, behavior) in [(false, "allow", "allow"), (true, "deny", "deny")] {
        let mut input = json!({"session_id": sid, "transcript_path": transcript, "cwd": repo,
            "permission_mode": "auto", "hook_event_name": "PermissionRequest",
            "tool_name": "Bash", "tool_input": {"command": "git push"}});
        if subagent {
            input["agent_id"] = json!("a1");
            input["agent_type"] = json!("general-purpose");
            status(json!({"status": "busy"}));
        } else {
            status(json!({"status": "waiting", "waitingFor": "permission prompt"}));
        }
        let hook = run_hook(command, &bin, m.root.path(), &input);
        let mut row = Value::Null;
        soon("the prompt on its session", async || {
            let snap = get_json(&f, "/fleet/v1/sessions", &view).await;
            row = snap["sessions"][0].clone();
            let held = row["prompt_hooks"].as_array();
            // A report under way may still have the session as it was before.
            let said = !subagent || row["needs"] == "approve Bash: git push";
            held.is_some_and(|p| !p.is_empty()) && said
        })
        .await;
        assert!(!row.to_string().contains("\"tool\""), "only its id: {row}");
        assert!(!subagent || row["state"] == "blocked", "{row}");
        let at = format!("/fleet/v1/sessions/{sid}/prompt");
        let p = get_json(&f, &at, &view).await["prompts"][0].clone();
        assert_eq!(p["id"], row["prompt_hooks"][0]);
        let whole = json!([{"name": "command", "type": "string", "text": "git push",
            "length": 8, "lines": 1}]);
        assert_eq!((&p["input"], &p["allowable"]), (&whole, &json!(true)));
        // Claude Code: it goes on, or tells Claude that it may not.
        let session = tokio::task::spawn_blocking({
            let (transcript, agents) = (transcript.clone(), agents.clone());
            let at = profile.join("sessions/4242.json");
            let busy = json!({"sessionId": sid, "status": "busy", "unwatched": true});
            move || {
                let out = hook.wait_with_output().unwrap();
                assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
                let v: Value = serde_json::from_slice(&out.stdout).unwrap();
                let said = v["hookSpecificOutput"]["decision"].clone();
                std::fs::write(at, busy.to_string()).unwrap();
                if said["behavior"] == "deny" {
                    assert!(subagent && transcript.exists());
                    let file = std::fs::File::create(agents.join("agent-a1.jsonl"));
                    let mut file = file.unwrap();
                    for row in [
                        json!({"message": {"content": [{"type": "tool_use", "id": "t1",
                            "name": "Bash", "input": {"command": "git push"}}]}}),
                        json!({"message": {"content": [{"type": "tool_result",
                            "tool_use_id": "t1", "is_error": true,
                            "content": said["message"]}]}}),
                    ] {
                        writeln!(file, "{row}").unwrap();
                    }
                }
                said
            }
        });
        let mut body = json!({"id": p["id"], "digest": p["digest"], "decision": decision});
        if subagent {
            body["words"] = json!("not on main");
        }
        let r = f.req("POST", &at, Some(&view), Some(body.clone())).await;
        let status = r.status();
        assert_eq!(status, 200, "{}", r.text().await.unwrap());
        let said = session.await.unwrap();
        assert_eq!(said["behavior"], behavior);
        assert!(!subagent || said["message"].as_str().unwrap().contains("not on main"));
        // A second one comes too late.
        let r = f.req("POST", &at, Some(&view), Some(body)).await;
        assert_eq!(r.status(), 409);
    }
    agent.stop().await;
}

/// The agent has a listener for either kind of hook, and serves and reports only what is turned on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_serves_only_the_hooks_that_are_turned_on() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for (dialogs, prompts) in [(true, false), (false, true)] {
        let f = start(Settings::default()).await;
        let view = f.join(Role::View, "laptop").await;
        let m = Machine::new(&[".claude-personal"]);
        m.pooled(".claude-personal");
        let repo = m.repo("o/shop-app");
        m.session(".claude-personal", "aaaa1111", "cart", &repo, true);
        let sid = session_id("aaaa1111");
        let mut cfg = m.join(&f, "mini", &[".claude-personal"]).await;
        assert!(cfg.dialogs.answers && !cfg.prompts.answers, "the defaults");
        (cfg.dialogs.answers, cfg.prompts.answers) = (dialogs, prompts);
        let agent = crate::fleet_agent::spawn_agent_with(cfg, m.cli());
        let socket = m.fleet_dir().join("hook.sock");
        let mut caps = Value::Null;
        soon("the agent's report", async || {
            let snap = get_json(&f, "/fleet/v1/sessions", &view).await;
            caps = snap["machines"][0]["capabilities"].clone();
            let here = snap["sessions"][0]["session_id"] == sid.as_str();
            here && socket.exists() && caps.to_string().contains("_answers")
        })
        .await;
        let has = |c: &str| caps.as_array().unwrap().iter().any(|x| x == c);
        let on = (has("dialog_answers"), has("prompt_answers_2"));
        assert_eq!(on, (dialogs, prompts), "{caps}");
        let r = f
            .req(
                "GET",
                &format!("/fleet/v1/sessions/{sid}/prompt"),
                Some(&view),
                None,
            )
            .await;
        assert_eq!(r.status(), if prompts { 200 } else { 409 });

        // Whether the agent takes one is what it says at once, whoever asks.
        let mut c = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let hook = json!({"session_id": sid, "hook_event_name": "PermissionRequest",
            "tool_name": "Bash", "tool_input": {"command": "git push"}});
        let line = format!("{}\n", json!({"hook": hook, "says": true}));
        c.write_all(line.as_bytes()).await.unwrap();
        let mut said = Vec::new();
        let read = tokio::time::timeout(E2E_WAIT, c.read_to_end(&mut said));
        read.await.expect("let go").unwrap();
        assert_eq!(!said.is_empty(), prompts);
        agent.stop().await;
    }
}

#[tokio::test]
async fn one_machine_at_a_time_is_sent_to_the_servers_version() {
    use pooltime::fleet::proto::{MachineLocation, MachineUpdate, UpdateState};
    let f = start_in(|dir| Settings {
        update_dir: Some(dir.to_path_buf()),
        first_turn_after: Duration::ZERO,
        ..Settings::default()
    })
    .await;
    let own = env!("CARGO_PKG_VERSION");
    let at = |name: &str| {
        let mut r = machine(name, &["app"], 0);
        r.pooltime_version = Some("1.20.0".into());
        r.update = Some(MachineUpdate {
            auto_update: true,
            ..Default::default()
        });
        r
    };
    let (m, l) = (
        f.join(Role::Machine, "mini").await,
        f.join(Role::Machine, "laptop").await,
    );
    let v = f.join(Role::Admin, "desk").await;
    let (mut mini, mut laptop) = (at("mini"), at("laptop"));
    laptop.location = Some(MachineLocation::Local);
    let told = |a: Value| {
        (
            a["update"]["version"].as_str().unwrap().to_owned(),
            a["update"]["waits"].as_str().map(str::to_owned),
        )
    };
    let a = told(f.report(&m, &mini).await.json().await.unwrap());
    assert_eq!(a, (own.to_owned(), None));
    let a = told(f.report(&l, &laptop).await.json().await.unwrap());
    let waits = Some("mini updates first".to_owned());
    assert_eq!(a, ("1.20.0".to_owned(), waits));
    // It fails there: the laptop stays, and `fleet update` can say so.
    let u = mini.update.as_mut().unwrap();
    (u.state, u.attempt_ms, u.detail) = (UpdateState::Failed, Some(5), Some("no".into()));
    f.report(&m, &mini).await;
    let a = told(f.report(&l, &laptop).await.json().await.unwrap());
    assert_eq!(a.0, "1.20.0");
    assert!(a.1.unwrap().ends_with("failed on mini"));
    let st: Value = f
        .req("GET", "/fleet/v1/update", Some(&v), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(st["rollout"]["stopped"], "mini");
    assert_eq!(st["rollout"]["why"], "no");
}

#[tokio::test]
async fn under_latest_machines_are_told_the_release_in_turn() {
    use pooltime::fleet::proto::MachineUpdate;
    use pooltime::fleet::server::update::{save, Policy};
    let f = start_in(|dir| {
        save(dir, &Policy::Latest).unwrap();
        Settings {
            update_dir: Some(dir.to_path_buf()),
            first_turn_after: Duration::ZERO,
            update_starter: Some(server::remote_update::StarterRef(std::sync::Arc::new(
                BehindHost::default(),
            ))),
            ..Settings::default()
        }
    })
    .await;
    let mut told = Vec::new();
    for name in ["m1", "m2"] {
        let token = f.join(Role::Machine, name).await;
        let mut r = machine(name, &["app"], 0);
        r.pooltime_version = Some("1.20.0".into());
        r.update = Some(MachineUpdate {
            auto_update: true,
            ..Default::default()
        });
        let mut a: Value = f.report(&token, &r).await.json().await.unwrap();
        // The release is looked up in the background: until then it waits where it is.
        for _ in 0..100 {
            if a["update"]["waits"] != "the server doesn't know the newest release yet" {
                break;
            }
            assert_eq!(a["update"]["version"], "1.20.0");
            tokio::time::sleep(Duration::from_millis(50)).await;
            a = f.report(&token, &r).await.json().await.unwrap();
        }
        assert_eq!(a["update"]["policy"], "server");
        told.push(a["update"]["version"].clone());
    }
    assert_eq!(told, ["999.0.0", "1.20.0"]);
}
