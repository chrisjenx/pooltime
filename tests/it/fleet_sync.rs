//! Config sync and secrets through a real fleet server (TLS on a loopback port, in this process).

use pooltime::fleet::proto::{
    MachineReport, ProfileInfo, SecretAdoptAnswer, SecretsAnswer, SyncIndex, SyncPushAnswer,
};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use pooltime::fleet::sync::{encode, sha256_hex};
use serde_json::json;

use crate::fleet_server::{machine, start_in};

fn change(path: &str, body: &str) -> serde_json::Value {
    json!({
        "path": path,
        "base_seq": 0,
        "sha256": sha256_hex(body.as_bytes()),
        "edited_ms": 1,
        "body": encode(body.as_bytes()),
    })
}

/// A machine's report that says it serves the `claude-personal` profile.
fn serving(name: &str) -> MachineReport {
    let mut r = machine(name, &[], 0);
    r.profiles = vec![ProfileInfo {
        id: "claude-personal".into(),
        default: true,
        ..Default::default()
    }];
    r
}

#[tokio::test]
async fn machines_push_and_pull_bundles_and_get_secrets_until_revoked() {
    let f = start_in(|dir| Settings {
        sync_dir: Some(dir.to_path_buf()),
        ..Settings::default()
    })
    .await;
    let lap = f.join(Role::Machine, "laptop").await;
    let mini = f.join(Role::Machine, "mini").await;
    let view = f.join(Role::View, "phone").await;
    // Before a machine reports serving a profile, it can't read or write its bundle.
    let r = f
        .req("GET", "/fleet/v1/sync/claude-personal", Some(&lap), None)
        .await;
    assert_eq!(r.status(), 403);
    assert_eq!(f.report(&mini, &serving("mini")).await.status(), 200);
    assert_eq!(f.report(&lap, &serving("laptop")).await.status(), 200);
    let r = f
        .req("GET", "/fleet/v1/sync/made-up", Some(&lap), None)
        .await;
    assert_eq!(r.status(), 403, "a profile no machine reported");

    let r = f
        .req(
            "POST",
            "/fleet/v1/sync/claude-personal",
            Some(&lap),
            Some(json!({"changes": [
                change("config/CLAUDE.md", "hello"),
                change("machines/mini/marketplaces.json", "{}"),
            ]})),
        )
        .await;
    assert_eq!(r.status(), 200);
    let a: SyncPushAnswer = r.json().await.unwrap();
    let outcomes = serde_json::to_value(&a.outcomes).unwrap();
    assert_eq!(outcomes[0]["outcome"], "accepted");
    assert_eq!(
        outcomes[1]["outcome"], "refused",
        "another machine's folder"
    );

    let idx: SyncIndex = f
        .req(
            "GET",
            "/fleet/v1/sync/claude-personal?since=0",
            Some(&mini),
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(idx.files.len(), 1);
    assert_eq!(idx.files[0].machine, "laptop");
    let again: SyncIndex = f
        .req(
            "GET",
            &format!("/fleet/v1/sync/claude-personal?since={}", idx.seq),
            Some(&mini),
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    assert!(again.files.is_empty());
    // A page at a time when asked.
    f.req(
        "POST",
        "/fleet/v1/sync/claude-personal",
        Some(&lap),
        Some(json!({"changes": [change("config/a.md", "a"), change("config/b.md", "b")]})),
    )
    .await;
    let page: SyncIndex = f
        .req(
            "GET",
            "/fleet/v1/sync/claude-personal?since=0&limit=2",
            Some(&mini),
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(page.files.len(), 2);
    assert!(page.more);

    // Views and bad profile ids get nothing.
    let r = f
        .req("GET", "/fleet/v1/sync/claude-personal", Some(&view), None)
        .await;
    assert_eq!(r.status(), 403);
    let r = f.req("GET", "/fleet/v1/secrets", Some(&view), None).await;
    assert_eq!(r.status(), 403);
    let r = f
        .req("GET", "/fleet/v1/sync/.hidden", Some(&mini), None)
        .await;
    assert_eq!(r.status(), 400);

    // Secrets reach machines; a revoked machine gets neither secrets nor files.
    f.auth
        .sync
        .as_ref()
        .unwrap()
        .set_secret("GH_TOKEN", "test-value", &[], 1)
        .unwrap();
    let s: SecretsAnswer = f
        .req("GET", "/fleet/v1/secrets", Some(&mini), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(s.secrets["GH_TOKEN"], "test-value");
    // A secret for some machines only reaches those.
    f.auth
        .sync
        .as_ref()
        .unwrap()
        .set_secret("LAPTOP_ONLY_KEY", "v", &["laptop".to_owned()], 2)
        .unwrap();
    let s: SecretsAnswer = f
        .req("GET", "/fleet/v1/secrets", Some(&mini), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(!s.secrets.contains_key("LAPTOP_ONLY_KEY"));
    let s: SecretsAnswer = f
        .req("GET", "/fleet/v1/secrets", Some(&lap), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(s.secrets.contains_key("LAPTOP_ONLY_KEY"));
    f.auth.auth.revoke("mini").unwrap();
    let r = f.req("GET", "/fleet/v1/secrets", Some(&mini), None).await;
    assert_eq!(r.status(), 401);
    let r = f
        .req("GET", "/fleet/v1/sync/claude-personal", Some(&mini), None)
        .await;
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn a_server_without_a_sync_store_answers_404() {
    let f = start_in(|_| Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let r = f.req("GET", "/fleet/v1/secrets", Some(&m), None).await;
    assert_eq!(r.status(), 404);
}

#[tokio::test]
async fn the_mcp_broker_proxy_needs_a_machine_token_but_no_protocol_header() {
    let f = start_in(|dir| Settings {
        mcp_dir: Some(dir.to_path_buf()),
        ..Settings::default()
    })
    .await;
    let mini = f.join(Role::Machine, "mini").await;
    let url = format!("{}/fleet/v1/mcp/claude-personal/linear", f.base);
    // Claude Code sends no protocol header: no token is 401, not 426.
    let r = f.client.post(&url).body("{}").send().await.unwrap();
    assert_eq!(r.status(), 401);
    let r = f
        .client
        .post(&url)
        .bearer_auth(&mini)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "nothing signed in under that name");
    // The callback is reached by a browser: no header, no token.
    let r = f
        .client
        .get(format!(
            "{}/fleet/v1/mcp-callback?state=nope&code=x",
            f.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let r = f
        .req("GET", "/fleet/v1/mcp-broker", Some(&mini), None)
        .await;
    assert_eq!(r.status(), 200);
    let l: pooltime::fleet::proto::McpBrokerList = r.json().await.unwrap();
    assert!(l.servers.is_empty());
    let r = f.req("GET", "/fleet/v1/mcp-broker", None, None).await;
    assert_eq!(r.status(), 401);
}

/// A machine the owner allowed publishes its own command-line sign-in (`pooltime agent
/// credentials adopt`); every machine that takes secrets then gets it. Others may not.
#[tokio::test]
async fn an_allowed_machine_publishes_its_sign_ins_as_secrets() {
    let f = start_in(|dir| Settings {
        sync_dir: Some(dir.to_path_buf()),
        ..Settings::default()
    })
    .await;
    let lap = f.join(Role::Machine, "laptop").await;
    let mini = f.join(Role::Machine, "mini").await;
    let view = f.join(Role::View, "phone").await;
    let path = "/fleet/v1/secrets/adopt";
    let body = json!({"tool": "gh", "values": {"GH_TOKEN": "gho_one", "GITHUB_PERSONAL_ACCESS_TOKEN": "gho_one"}});
    let store = f.auth.sync.as_ref().unwrap();

    // Not allowed yet: refused, with what to run.
    let r = f.req("POST", path, Some(&lap), Some(body.clone())).await;
    assert_eq!(r.status(), 403);
    let e: serde_json::Value = r.json().await.unwrap();
    assert!(
        e["error"]
            .as_str()
            .unwrap()
            .contains("pooltime server secret allow-adopt laptop"),
        "{e}"
    );
    // Views never.
    let r = f.req("POST", path, Some(&view), Some(body.clone())).await;
    assert_eq!(r.status(), 403);

    store.allow_secret_adopter("laptop", true, 1).unwrap();
    // Names that would change what programs run are refused, as are odd values.
    for bad in [
        json!({"tool": "gh", "values": {"PATH": "/evil"}}),
        json!({"tool": "gh", "values": {"ANTHROPIC_BASE_URL": "x"}}),
        json!({"tool": "gh", "values": {"GH_TOKEN": "two words"}}),
        json!({"tool": "gh", "values": {}}),
        json!({"tool": "../x", "values": {"GH_TOKEN": "v"}}),
    ] {
        let r = f.req("POST", path, Some(&lap), Some(bad.clone())).await;
        assert_eq!(r.status(), 400, "{bad}");
    }

    let a: SecretAdoptAnswer = f
        .req("POST", path, Some(&lap), Some(body.clone()))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(a.changed, ["GH_TOKEN", "GITHUB_PERSONAL_ACCESS_TOKEN"]);
    // The same again stores nothing.
    let a: SecretAdoptAnswer = f
        .req("POST", path, Some(&lap), Some(body.clone()))
        .await
        .json()
        .await
        .unwrap();
    assert!(a.changed.is_empty());
    assert_eq!(a.unchanged.len(), 2);

    // Every machine that takes secrets gets it.
    let s: SecretsAnswer = f
        .req("GET", "/fleet/v1/secrets", Some(&mini), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(s.secrets["GH_TOKEN"], "gho_one");
    assert_eq!(s.secrets["GITHUB_PERSONAL_ACCESS_TOKEN"], "gho_one");
    let rows = store.secret_names().unwrap();
    assert!(rows
        .iter()
        .all(|r| r.adopted == Some(("laptop".into(), "gh".into()))));

    // Taken back: refused again; what was published stays.
    store.allow_secret_adopter("laptop", false, 2).unwrap();
    let r = f.req("POST", path, Some(&lap), Some(body)).await;
    assert_eq!(r.status(), 403);
    assert_eq!(store.secrets_for("mini").unwrap()["GH_TOKEN"], "gho_one");
}

/// The fleet account's Bitwarden login (`pooltime secrets`): machines read it with their own
/// token, never views; only a machine allowed to publish its sign-ins may share one.
#[tokio::test]
async fn the_bitwarden_login_goes_to_machines_only() {
    use pooltime::fleet::proto::{SecretsLogin, SecretsLoginAnswer, SecretsLoginShareAnswer};
    let f = start_in(|dir| Settings {
        sync_dir: Some(dir.to_path_buf()),
        ..Settings::default()
    })
    .await;
    let mini = f.join(Role::Machine, "mini").await;
    let other = f.join(Role::Machine, "mini-2").await;
    let view = f.join(Role::View, "phone").await;
    let path = "/fleet/v1/secrets/login";
    let store = f.auth.sync.as_ref().unwrap();
    let body =
        json!({"client_id": "user.FAKE-ID", "client_secret": "FAKE-SECRET", "password": "FAKE pw"});

    // Only to a machine whose last report says it takes the login: none before a report, nor
    // to one that says it doesn't (light, opted out, not a Mac, or an older agent).
    let r = f.req("GET", path, Some(&mini), None).await;
    assert_eq!(r.status(), 403);
    let reporting = |name: &str, takes: Option<bool>| {
        let mut r = machine(name, &[], 0);
        r.resources.secrets_login = takes.map(|takes| pooltime::fleet::proto::SecretsLoginStatus {
            takes,
            ..Default::default()
        });
        r
    };
    for takes in [None, Some(false)] {
        assert_eq!(
            f.report(&mini, &reporting("mini", takes)).await.status(),
            200
        );
        let r = f.req("GET", path, Some(&mini), None).await;
        assert_eq!(r.status(), 403, "{takes:?}");
    }
    assert_eq!(
        f.report(&mini, &reporting("mini", Some(true)))
            .await
            .status(),
        200
    );
    assert_eq!(
        f.report(&other, &reporting("mini-2", Some(true)))
            .await
            .status(),
        200
    );

    // None yet: an empty answer (agents then keep the login typed on them).
    let a: SecretsLoginAnswer = f
        .req("GET", path, Some(&mini), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(a.login, None);
    // No token, or a view's: nothing.
    assert_eq!(f.req("GET", path, None, None).await.status(), 401);
    assert_eq!(f.req("GET", path, Some(&view), None).await.status(), 403);
    assert_eq!(
        f.req("PUT", path, Some(&view), Some(body.clone()))
            .await
            .status(),
        403
    );

    // A machine not allowed to publish sign-ins can't share it, and is told what to run.
    let r = f.req("PUT", path, Some(&mini), Some(body.clone())).await;
    assert_eq!(r.status(), 403);
    let e: serde_json::Value = r.json().await.unwrap();
    let e = e["error"].as_str().unwrap();
    assert!(e.contains("pooltime server secret allow-adopt mini"), "{e}");
    assert!(!e.contains("FAKE"), "{e}");

    store.allow_secret_adopter("mini", true, 1).unwrap();
    for bad in [
        json!({"client_id": "", "client_secret": "FAKE-S", "password": "FAKE-P"}),
        json!({"client_id": "FAKE-I", "client_secret": "FAKE-S", "password": "FAKE\nP"}),
        json!({"client_id": "FAKE-I"}),
    ] {
        let r = f.req("PUT", path, Some(&mini), Some(bad.clone())).await;
        assert_eq!(r.status(), 400, "{bad}");
        let text = r.text().await.unwrap();
        assert!(!text.contains("FAKE"), "{text}");
    }
    let a: SecretsLoginShareAnswer = f
        .req("PUT", path, Some(&mini), Some(body.clone()))
        .await
        .json()
        .await
        .unwrap();
    assert!(a.changed);
    let a: SecretsLoginShareAnswer = f
        .req("PUT", path, Some(&mini), Some(body.clone()))
        .await
        .json()
        .await
        .unwrap();
    assert!(!a.changed, "the same login again changes nothing");
    // Another account's login: a machine's token never switches the fleet to it.
    let other_account =
        json!({"client_id": "user.FAKE-OTHER", "client_secret": "FAKE-S2", "password": "FAKE p2"});
    let r = f.req("PUT", path, Some(&mini), Some(other_account)).await;
    assert_eq!(r.status(), 409);
    let text = r.text().await.unwrap();
    assert!(text.contains("secrets-login set"), "{text}");
    assert!(!text.contains("FAKE"), "{text}");
    // The same account's, rotated, is taken; then put back as it was.
    let rotated = json!({"client_id": "USER.fake-id", "client_secret": "FAKE-ROTATED", "password": "FAKE pw"});
    let a: SecretsLoginShareAnswer = f
        .req("PUT", path, Some(&mini), Some(rotated))
        .await
        .json()
        .await
        .unwrap();
    assert!(a.changed);
    let a: SecretsLoginShareAnswer = f
        .req("PUT", path, Some(&mini), Some(body))
        .await
        .json()
        .await
        .unwrap();
    assert!(a.changed);

    // Every machine gets it.
    let a: SecretsLoginAnswer = f
        .req("GET", path, Some(&other), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        a.login,
        Some(SecretsLogin {
            client_id: "user.FAKE-ID".into(),
            client_secret: "FAKE-SECRET".into(),
            password: "FAKE pw".into(),
        })
    );
    assert!(a.updated_ms > 0);
    assert_eq!(store.secrets_login_info().unwrap().unwrap().1, "mini");
    // The server remembers who fetched this login (and logs it once per machine).
    assert_eq!(store.login_fetched_by().unwrap(), ["mini-2"]);

    // Removed on the server: an empty answer again; a revoked machine gets nothing.
    assert!(store.remove_secrets_login().unwrap());
    let a: SecretsLoginAnswer = f
        .req("GET", path, Some(&other), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(a.login, None);
    f.auth.auth.revoke("mini-2").unwrap();
    assert_eq!(f.req("GET", path, Some(&other), None).await.status(), 401);
}

#[tokio::test]
async fn a_server_without_a_sync_store_has_no_bitwarden_login() {
    let f = start_in(|_| Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let r = f
        .req("GET", "/fleet/v1/secrets/login", Some(&m), None)
        .await;
    assert_eq!(r.status(), 404);
}
