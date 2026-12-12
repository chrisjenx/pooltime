//! `pooltime view join` and `pooltime view --json` against the in-process fleet server.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use pooltime::fleet::proto::{
    Command as FleetCommand, CommandResult, QueuedCommand, Snapshot, PROTOCOL_VERSION,
    VERSION_HEADER,
};
use pooltime::fleet::server::auth::{CodeTrust, Role};
use pooltime::fleet::server::Settings;
use pooltime::fleet::view::client::Client;

use super::fleet_server::{machine, start};
use crate::support::procs;

fn view(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    procs::output(
        Command::new(env!("CARGO_BIN_EXE_pooltime"))
            .env("POOLTIME_HOME", home)
            .arg("view")
            .args(args)
            .stdin(std::process::Stdio::null()),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn join_then_json_prints_the_snapshot() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    f.report(&m, &machine("mini", &["app"], 2)).await;
    let home = tempfile::tempdir().unwrap();
    let code = f
        .auth
        .auth
        .create_join_code(
            Role::View,
            "laptop",
            pooltime::fleet::server::auth::JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();

    let out = view(home.path(), &["join", &code]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let fleet = home.path().join("fleet");
    for file in ["view.toml", "view-server.pem"] {
        let mode = std::fs::metadata(fleet.join(file))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{file}");
    }

    let out = view(home.path(), &["--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let snap: Snapshot = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(snap.machines.len(), 1);
    assert_eq!(snap.machines[0].name, "mini");
    assert_eq!(snap.sessions.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_machine_code_is_not_a_view_code_and_json_needs_a_join() {
    let f = start(Settings::default()).await;
    let home = tempfile::tempdir().unwrap();
    let code = f
        .auth
        .auth
        .create_join_code(
            Role::Machine,
            "mini",
            pooltime::fleet::server::auth::JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();
    let out = view(home.path(), &["join", &code]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a view"));
    let out = view(home.path(), &["--json"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("pooltime view join"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_client_pins_through_the_server_to_the_machine() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let mut report = machine("mini", &["app"], 1);
    report.capabilities.push("pin".into());
    f.report(&m, &report).await;
    let home = tempfile::tempdir().unwrap();
    let code = f
        .auth
        .auth
        .create_join_code(
            Role::View,
            "laptop",
            pooltime::fleet::server::auth::JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();
    let cfg = pooltime::fleet::view::join(home.path(), &code)
        .await
        .unwrap();
    let client = Client::new(&cfg).unwrap();
    let pin = tokio::spawn(async move { client.pin("mini-s0", true).await });

    let http =
        pooltime::fleet::tls::pinned_client(&std::fs::read_to_string(&cfg.cert).unwrap()).unwrap();
    let get = |path: String| {
        http.request(reqwest::Method::GET, format!("{}{path}", f.base))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&m)
    };
    let cmds: Vec<QueuedCommand> = get("/fleet/v1/commands?wait=10".into())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        cmds[0].command,
        FleetCommand::Pin {
            session_id: "mini-s0".into(),
            pinned: true
        }
    );
    http.post(format!(
        "{}/fleet/v1/commands/{}/result",
        f.base, cmds[0].id
    ))
    .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
    .bearer_auth(&m)
    .json(&CommandResult {
        ok: true,
        ..Default::default()
    })
    .send()
    .await
    .unwrap();
    let (machine_name, result) = pin.await.unwrap().unwrap();
    assert_eq!(machine_name, "mini");
    assert!(result.ok);
}
