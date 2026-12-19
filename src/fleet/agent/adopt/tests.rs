//! Planning against fixture configs, and passes against a fake fleet server on 127.0.0.1 (no
//! external network) with a file credential store in a temp dir (never the Keychain).

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};

use super::*;

const FAR: u64 = 4_000_000_000_000;

fn cred(name: &str, url: &str, refresh: Option<&str>) -> McpCred {
    McpCred {
        key: format!("{name}|0123456789abcdef"),
        server_name: name.into(),
        server_url: url.into(),
        client_id: Some("client-1".into()),
        client_secret: None,
        refresh_token: refresh.map(str::to_owned),
        expires_ms: FAR,
        scope: Some("read".into()),
        issuer: Some("https://auth.example.com".into()),
    }
}

fn key_of(p: &Path) -> Option<String> {
    p.file_name()
        .map(|n| format!("git__example.com__acme__{}", n.to_string_lossy()))
        .filter(|k| !k.ends_with("plain"))
}

fn scan<'a>(cj: &'a Value, skip: &'a [String], adopted: &'a [AdoptedName]) -> Scan<'a> {
    Scan {
        claude_json: cj,
        skip,
        adopted,
        repo_key: &key_of,
        now_ms: 1_000_000_000_000,
    }
}

#[test]
fn each_sign_in_is_found_where_it_is_configured_or_kept_with_a_reason() {
    let d = tempfile::tempdir().unwrap();
    let proj = d.path().join("app");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join(".mcp.json"),
        json!({"mcpServers": {"errors": {"type": "http", "url": "https://errors.example.com/mcp"}}})
            .to_string(),
    )
    .unwrap();
    let local = d.path().join("api");
    let plain = d.path().join("plain");
    let cj = json!({
        "mcpServers": {
            "tracker": {"type": "http", "url": "https://tracker.example.com/mcp"},
            "chat": {"type": "http", "url": "https://chat.example.com/mcp"},
            "tool": {"command": "tool", "args": []},
        },
        "projects": {
            proj.to_string_lossy(): {"mcpServers": {}},
            local.to_string_lossy(): {"mcpServers": {"docs": {"type": "http", "url": "https://docs.example.com/mcp"}}},
            plain.to_string_lossy(): {"mcpServers": {"wiki": {"type": "http", "url": "https://wiki.example.com/mcp"}}},
        },
    });
    let mut soon = cred(
        "plugin:soon:soon",
        "https://soon.example.com/mcp",
        Some("r"),
    );
    soon.expires_ms = 1_000_000_000_000 + 60_000;
    let creds = vec![
        cred(
            "plugin:chat:chat",
            "https://chat.example.com/mcp",
            Some("r1"),
        ),
        // The user entry of the same URL: one hand-over, both sign-ins taken out.
        cred("chat", "https://chat.example.com/mcp", Some("r2")),
        cred("tracker", "https://tracker.example.com/mcp", Some("r3")),
        cred("errors", "https://errors.example.com/mcp", Some("r4")),
        cred("docs", "https://docs.example.com/mcp", Some("r5")),
        cred("wiki", "https://wiki.example.com/mcp", Some("r6")),
        cred("plugin:notes:notes", "https://notes.example.com/mcp", None),
        cred(
            "plugin:kept:kept",
            "https://kept.example.com/mcp",
            Some("r7"),
        ),
        cred("plugin:here:here", "http://127.0.0.1:8123/mcp", Some("r8")),
        cred("gone", "https://gone.example.com/mcp", Some("r9")),
        cred(
            "claude.ai Mail",
            "https://mail.example.com/mcp",
            Some("r10"),
        ),
        // A plugin's server whose name a user-scope stdio server already uses.
        cred(
            "plugin:tool:tool",
            "https://tool.example.com/mcp",
            Some("r11"),
        ),
        soon,
    ];
    let skip = vec!["kept".to_owned()];
    let (c, notes) = plan(&creds, &scan(&cj, &skip, &[]));
    let got: Vec<(String, Option<String>, String, usize)> = c
        .iter()
        .map(|c| {
            (
                c.name.clone(),
                c.repo.clone(),
                c.source.describe(),
                c.keys.len(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("chat".into(), None, "plugin chat".into(), 2),
            ("tracker".into(), None, "user".into(), 1),
            (
                "errors".into(),
                Some("git__example.com__acme__app".into()),
                "project".into(),
                1
            ),
            (
                "docs".into(),
                Some("git__example.com__acme__api".into()),
                "local".into(),
                1
            ),
        ]
    );
    let why = |label: &str| {
        notes
            .iter()
            .find(|n| n.label == label)
            .map(|n| n.why.clone())
            .unwrap_or_else(|| panic!("no note for {label}: {notes:?}"))
    };
    assert!(why("wiki").contains("can't key"));
    assert!(why("notes").contains("no refresh token"));
    assert!(why("notes").contains("pooltime server mcp login notes --url"));
    assert!(why("kept").contains("--skip"));
    assert!(why("here").contains("on this machine"));
    assert!(why("gone").contains("not configured"));
    assert!(why("claude.ai Mail").contains("out of scope"));
    assert!(why("soon").contains("next pass"));
    assert!(why("tool").contains("same name is another server"));
    // Never a token in a note.
    assert!(!format!("{notes:?}").contains("r1"));
}

#[test]
fn a_sign_in_handed_over_before_is_found_again_after_its_config_moved_to_the_broker() {
    let cj = json!({"mcpServers": {"tracker": {"type": "http", "url": "https://fleet.example.com/fleet/v1/mcp/p/tracker", "headersHelper": "x"}}});
    let prev = vec![AdoptedName {
        name: "tracker".into(),
        url: "https://tracker.example.com/mcp".into(),
        source: "user".into(),
        ..Default::default()
    }];
    let creds = vec![cred(
        "tracker",
        "https://tracker.example.com/mcp",
        Some("r"),
    )];
    let (c, _) = plan(&creds, &scan(&cj, &[], &prev));
    assert_eq!(c.len(), 1);
    assert!(is_adopted(&prev, "tracker", None) && !is_adopted(&prev, "tracker", Some("x")));
}

#[test]
fn a_laptop_that_uses_no_brokered_servers_still_uses_the_ones_it_moved() {
    use crate::fleet::agent::mcp::{BrokerConfig, BrokerMode};
    use crate::fleet::proto::MachineRole;
    let moved = vec![AdoptedName {
        name: "chat".into(),
        ..Default::default()
    }];
    let mut off = BrokerConfig {
        mode: BrokerMode::Off,
        ..Default::default()
    };
    let light = MachineRole::Light;
    assert!(used_here(&off, light, &moved, "chat", None));
    assert!(!used_here(
        &off,
        light,
        &moved,
        "chat",
        Some("git__h__o__r")
    ));
    assert!(!used_here(&off, light, &moved, "tracker", None));
    assert!(!used_here(
        &BrokerConfig::default(),
        light,
        &[],
        "tracker",
        None
    ));
    assert!(used_here(
        &BrokerConfig::default(),
        MachineRole::Heavy,
        &[],
        "tracker",
        None
    ));
    off.skip = vec!["chat".into()];
    assert!(
        !used_here(&off, light, &moved, "chat", None),
        "a skipped name stays skipped"
    );
}

// --- Passes against a fake fleet server --------------------------------------------------------

#[derive(Default)]
struct Fleet {
    list: Mutex<Vec<Value>>,
    /// The adopt answer: status and body.
    answer: Mutex<(u16, Value)>,
    adopts: Mutex<Vec<(String, Value)>>,
}

type F = Arc<Fleet>;

async fn list(State(f): State<F>) -> Response {
    axum::Json(json!({"servers": f.list.lock().unwrap().clone()})).into_response()
}

async fn adopt_route(
    State(f): State<F>,
    axum::extract::Path((profile, name)): axum::extract::Path<(String, String)>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    f.adopts
        .lock()
        .unwrap()
        .push((format!("{profile}/{name}"), body));
    let (status, body) = f.answer.lock().unwrap().clone();
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

async fn fake_fleet() -> (F, String) {
    let f: F = Arc::default();
    *f.answer.lock().unwrap() = (200, json!({"outcome": "adopted"}));
    let app = Router::new()
        .route("/fleet/v1/mcp-broker", get(list))
        .route(
            "/fleet/v1/mcp-broker/{profile}/{name}/adopt",
            post(adopt_route),
        )
        .with_state(f.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (f, url)
}

fn file_store(dir: &Path, _home: &Path) -> Vec<Box<dyn mcp_oauth::Store>> {
    vec![Box::new(mcp_oauth::FileStore(
        dir.join(".credentials.json"),
    ))]
}

struct Machine {
    _d: tempfile::TempDir,
    cfg: crate::fleet::agent::AgentConfig,
    state: PathBuf,
    config: PathBuf,
    cj: PathBuf,
    home: PathBuf,
}

impl Machine {
    fn new(server: &str) -> Machine {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let config = home.join(".claude-personal");
        let state = home.join(".pooltime/fleet");
        std::fs::create_dir_all(&config).unwrap();
        let mut cfg = crate::fleet::agent::AgentConfig::new(
            server.into(),
            "machine-token".into(),
            "laptop".into(),
            state.join("cert.pem"),
        );
        cfg.trust = crate::fleet::tls::Trust::System;
        let cj = config.join(".claude.json");
        std::fs::write(
            &cj,
            json!({"mcpServers": {"tracker": {"type": "http", "url": "https://tracker.example.com/mcp"}}})
                .to_string(),
        )
        .unwrap();
        std::fs::write(
            config.join(".credentials.json"),
            json!({
                "claudeAiOauth": {"accessToken": ""},
                "mcpOAuth": {
                    "tracker|0123456789abcdef": {
                        "serverName": "tracker",
                        "serverUrl": "https://tracker.example.com/mcp",
                        "clientId": "client-1",
                        "accessToken": "AT-SECRET",
                        "refreshToken": "RT-SECRET",
                        "expiresAt": FAR,
                        "issuer": "https://auth.example.com",
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        Machine {
            _d: d,
            cfg,
            state,
            config,
            cj,
            home,
        }
    }

    async fn pass(&self, dry_run: bool) -> Report {
        run(&Pass {
            cfg: &self.cfg,
            state_dir: &self.state,
            profile: "claude-personal",
            config_dir: &self.config,
            claude_json: &self.cj,
            home: &self.home,
            only: &[],
            dry_run,
            stores: file_store,
            client: Some(reqwest::Client::new()),
        })
        .await
    }

    fn signed_in_here(&self) -> bool {
        let (c, _) = mcp_oauth::read_all(&file_store(&self.config, &self.home));
        c.iter().any(|c| c.server_name == "tracker")
    }
}

#[tokio::test]
async fn a_hand_over_records_the_name_then_takes_the_local_sign_in_out() {
    let (f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    // A dry run changes nothing and sends nothing.
    let r = m.pass(true).await;
    assert_eq!(r.moved, vec![("tracker".into(), "would be moved".into())]);
    assert!(f.adopts.lock().unwrap().is_empty() && m.signed_in_here());
    let r = m.pass(false).await;
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    let sent = f.adopts.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "claude-personal/tracker");
    assert_eq!(sent[0].1["refresh_token"], "RT-SECRET");
    assert_eq!(sent[0].1["client_id"], "client-1");
    assert_eq!(sent[0].1["issuer"], "https://auth.example.com");
    assert!(sent[0].1.get("repo").is_none());
    assert!(!m.signed_in_here(), "the local copy is gone");
    let a = adopted(&m.state, "claude-personal");
    assert_eq!(a.len(), 1);
    assert_eq!(
        (a[0].name.as_str(), a[0].source.as_str()),
        ("tracker", "user")
    );
    // The rest of the store is kept.
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(m.config.join(".credentials.json")).unwrap())
            .unwrap();
    assert!(v.get("claudeAiOauth").is_some());
    assert!(describe(&r).iter().all(|l| !l.contains("SECRET")));
}

#[tokio::test]
async fn a_refused_hand_over_changes_nothing_here() {
    let (f, url) = fake_fleet().await;
    *f.answer.lock().unwrap() = (
        422,
        json!({"error": "the authorization server refused the sign-in (invalid_grant)"}),
    );
    let m = Machine::new(&url);
    let r = m.pass(false).await;
    assert!(r.moved.is_empty());
    assert!(r.failed[0].why.contains("invalid_grant"), "{r:?}");
    assert!(m.signed_in_here());
    assert!(adopted(&m.state, "claude-personal").is_empty());
    // The fleet server unreachable (the laptop offline): nothing changes either.
    let mut m2 = Machine::new("http://127.0.0.1:9");
    m2.cfg.trust = crate::fleet::tls::Trust::System;
    let r = m2.pass(false).await;
    assert!(r.blocked.is_some() && m2.signed_in_here());
    assert!(adopted(&m2.state, "claude-personal").is_empty());
}

#[tokio::test]
async fn a_name_brokered_and_working_is_switched_to_without_sending_the_sign_in() {
    let (f, url) = fake_fleet().await;
    f.list.lock().unwrap().push(json!({
        "profile": "claude-personal", "name": "tracker",
        "url": "https://tracker.example.com/mcp/", "status": "ok",
    }));
    let m = Machine::new(&url);
    let r = m.pass(false).await;
    assert_eq!(r.moved, vec![("tracker".into(), "already".into())]);
    assert!(f.adopts.lock().unwrap().is_empty(), "nothing sent");
    assert!(!m.signed_in_here());
    assert_eq!(adopted(&m.state, "claude-personal").len(), 1);
    // Brokered at another URL: kept here.
    let (f2, url2) = fake_fleet().await;
    f2.list.lock().unwrap().push(json!({
        "profile": "claude-personal", "name": "tracker",
        "url": "https://elsewhere.example.com/mcp", "status": "ok",
    }));
    let m2 = Machine::new(&url2);
    let r = m2.pass(false).await;
    assert!(r.moved.is_empty() && m2.signed_in_here());
    assert!(r.kept.iter().any(|n| n.why.contains("another URL")));
}

#[tokio::test]
async fn a_pinned_fleet_server_moves_nothing() {
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.cfg.trust = crate::fleet::tls::Trust::Pinned;
    let r = m.pass(false).await;
    assert!(r.blocked.as_deref().unwrap().contains("pinned"));
    assert!(f.adopts.lock().unwrap().is_empty() && m.signed_in_here());
}
