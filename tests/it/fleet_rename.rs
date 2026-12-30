//! A machine gets another name while its agent runs: `pooltime fleet rename-machine`.

use std::time::Duration;

use pooltime::fleet::agent::{self, AgentConfig, Ended};
use pooltime::fleet::server::auth::{JoinCode, Role};
use pooltime::fleet::tls::Trust;
use pooltime::fleet::view::client::{Client, ViewConfig};

use crate::fleet_agent::{join_and_configure, spawn_agent, Fake, Server, View};
use crate::support::eventually;

const SESSION: &str = "aaaa1111-0000-0000-0000-000000000001";

/// The machine that lists the fake's session, while it is online.
async fn on(view: &View) -> Option<String> {
    let snap = view.snapshot().await?;
    let row = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == SESSION)?;
    Some(row.machine.clone())
}

#[tokio::test]
async fn a_running_agent_takes_its_new_name_over_and_its_sessions_stay() {
    let server = Server::new();
    let (fleet, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let fake = Fake::new();
    // What Claude Code keeps of a session, its schedule too, is on the machine.
    let kept = fake.dir.path().join("config/jobs/aaaa1111/state.json");
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    let state = format!(r#"{{"sessionId":"{SESSION}","state":"working","cron":"17 8 * * *"}}"#);
    std::fs::write(&kept, &state).unwrap();

    let cfg = join_and_configure(&server, "mini-1", &fake, fleet.path(), repo.path()).await;
    let (cli, before) = (fake.cli(), cfg.clone());
    let running = tokio::spawn(agent::run(cfg, cli, std::future::pending()));
    let view = View::new(&server).await;
    eventually("the session is listed", || async {
        on(&view).await.as_deref() == Some("mini-1")
    })
    .await;

    // A view that is no admin may not.
    let path = "/fleet/v1/machines/mini-1/rename";
    let to = serde_json::json!({"to": "mac-1"});
    let refused = view.req("POST", path).json(&to).send().await.unwrap();
    assert_eq!(refused.status(), 403);
    let code = JoinCode::decode(&server.code(Role::Admin, "boss")).unwrap();
    let (token, _) = server.state.auth.redeem(&code.code).unwrap();
    let admin = Client::new(&ViewConfig {
        server: server.base.clone(),
        token,
        name: "boss".into(),
        cert: before.cert.clone(),
        trust: Trust::default(),
    })
    .unwrap();
    let left = admin.rename_machine("mini-1", "mac-1").await.unwrap();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(on(&view).await.as_deref(), Some("mac-1"), "at once");

    let ended = tokio::time::timeout(Duration::from_secs(40), running).await;
    assert_eq!(ended.unwrap().unwrap().unwrap(), Ended::Renamed);
    let now = AgentConfig::load(fleet.path()).unwrap();
    assert_eq!(now.machine, "mac-1");
    assert_eq!((&now.token, &now.repos), (&before.token, &before.repos));

    // As its service starts it again.
    let again = spawn_agent(now, &fake);
    eventually("it reports under its new name", || async {
        let snap = view.snapshot().await.unwrap();
        let names: Vec<_> = snap.machines.iter().map(|m| m.name.as_str()).collect();
        names == ["mac-1"] && on(&view).await.as_deref() == Some("mac-1")
    })
    .await;
    again.stop().await;
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), state);
    for changes in ["|stop", "|rm", "|respawn", "|--bg"] {
        assert!(!fake.calls().contains(changes), "{}", fake.calls());
    }
}
