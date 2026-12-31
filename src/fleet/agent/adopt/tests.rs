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
        Some("refresh-token-0"),
    );
    soon.expires_ms = 1_000_000_000_000 + 60_000;
    let creds = vec![
        cred(
            "plugin:chat:chat",
            "https://chat.example.com/mcp",
            Some("refresh-token-1"),
        ),
        // The user entry of the same URL: one hand-over, both sign-ins taken out.
        cred(
            "chat",
            "https://chat.example.com/mcp",
            Some("refresh-token-2"),
        ),
        cred(
            "tracker",
            "https://tracker.example.com/mcp",
            Some("refresh-token-3"),
        ),
        cred(
            "errors",
            "https://errors.example.com/mcp",
            Some("refresh-token-4"),
        ),
        cred(
            "docs",
            "https://docs.example.com/mcp",
            Some("refresh-token-5"),
        ),
        cred(
            "wiki",
            "https://wiki.example.com/mcp",
            Some("refresh-token-6"),
        ),
        cred("plugin:notes:notes", "https://notes.example.com/mcp", None),
        cred(
            "plugin:kept:kept",
            "https://kept.example.com/mcp",
            Some("refresh-token-7"),
        ),
        cred(
            "plugin:here:here",
            "http://127.0.0.1:8123/mcp",
            Some("refresh-token-8"),
        ),
        cred(
            "gone",
            "https://gone.example.com/mcp",
            Some("refresh-token-9"),
        ),
        cred(
            "claude.ai Mail",
            "https://mail.example.com/mcp",
            Some("refresh-token-10"),
        ),
        // A plugin's server whose name a user-scope stdio server already uses.
        cred(
            "plugin:tool:tool",
            "https://tool.example.com/mcp",
            Some("refresh-token-11"),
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
    // Never a token in a note (they hold random temp paths too, so no short marker).
    assert!(!format!("{notes:?}").contains("refresh-token-"));
}

#[test]
fn a_name_moved_before_is_not_sent_again() {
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
    let (c, notes) = plan(&creds, &scan(&cj, &[], &prev));
    assert!(c.is_empty());
    assert!(
        notes[0].why.contains("moved to the broker earlier"),
        "{notes:?}"
    );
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
    /// The machine's credential store: what it held while each adopt ran (a session's view).
    store: Mutex<Option<PathBuf>>,
    seen: Mutex<Vec<Option<String>>>,
    /// Written over the store while an adopt runs (a session saving a refreshed sign-in).
    during: Mutex<Option<String>>,
    /// The adopt-check answer's outcome; `None`: an older server (404).
    check: Mutex<Option<String>>,
    /// The token hashes asked about.
    checks: Mutex<Vec<String>>,
    /// Answer adopts as a server from before 424 (no answer header).
    old_server: std::sync::atomic::AtomicBool,
}

async fn check_route(State(f): State<F>, axum::Json(body): axum::Json<Value>) -> Response {
    f.checks
        .lock()
        .unwrap()
        .push(body["token_hash"].as_str().unwrap_or("").to_owned());
    match f.check.lock().unwrap().clone() {
        Some(o) => axum::Json(json!({ "outcome": o })).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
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
    let path = f.store.lock().unwrap().clone();
    if let Some(path) = path {
        f.seen
            .lock()
            .unwrap()
            .push(std::fs::read_to_string(&path).ok());
        if let Some(b) = f.during.lock().unwrap().take() {
            std::fs::write(&path, b).unwrap();
        }
    }
    let (status, body) = f.answer.lock().unwrap().clone();
    let mut r = (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response();
    if !f.old_server.load(std::sync::atomic::Ordering::SeqCst) {
        r.headers_mut().insert(
            crate::fleet::proto::ADOPT_ANSWER_HEADER,
            axum::http::HeaderValue::from_static("424"),
        );
    }
    r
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
        .route(
            "/fleet/v1/mcp-broker/{profile}/{name}/adopt-check",
            post(check_route),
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
    sessions: fn(&Path, &Path) -> Vec<String>,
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
            sessions: |_, _| Vec::new(),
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
            client: Some(reqwest::Client::new().into()),
            sessions: self.sessions,
            settle: std::time::Duration::ZERO,
            retry_stuck: false,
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
    // Possibly another account's sign-in: this machine's own is kept (unused), never deleted.
    assert!(m.signed_in_here());
    assert_eq!(adopted(&m.state, "claude-personal").len(), 1);
    assert!(describe(&r)[0].contains("stops using the broker for it here"));
    // The next pass leaves it alone.
    let r = m.pass(false).await;
    assert!(r.moved.is_empty() && m.signed_in_here());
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
async fn a_name_this_machine_handed_over_before_is_asked_about_and_its_used_up_copy_goes() {
    let (f, url) = fake_fleet().await;
    // The broker holds this machine's sign-in (the answer to its hand-over was lost).
    f.list.lock().unwrap().push(json!({
        "profile": "claude-personal", "name": "tracker",
        "url": "https://tracker.example.com/mcp", "status": "ok", "adopted_from": "laptop",
    }));
    *f.answer.lock().unwrap() = (200, json!({"outcome": "adopted-before"}));
    let m = Machine::new(&url);
    let r = m.pass(false).await;
    assert_eq!(
        r.moved,
        vec![("tracker".into(), "adopted-before".into())],
        "{r:?}"
    );
    assert_eq!(f.adopts.lock().unwrap().len(), 1, "asked, not assumed");
    assert!(!m.signed_in_here(), "the used-up local copy is gone");
    assert_eq!(adopted(&m.state, "claude-personal").len(), 1);
    let said = describe(&r);
    assert!(
        said[0].contains("earlier") && !said[0].contains("--skip"),
        "{said:?}"
    );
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

/// A Claude Code session of the profile is running.
fn one_session(_: &Path, _: &Path) -> Vec<String> {
    vec!["4242 (claude)".into()]
}

impl Machine {
    fn store_path(&self) -> PathBuf {
        self.config.join(".credentials.json")
    }

    fn store(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.store_path()).unwrap()).unwrap()
    }

    fn refresh_here(&self) -> Option<String> {
        self.store()["mcpOAuth"]["tracker|0123456789abcdef"]["refreshToken"]
            .as_str()
            .map(str::to_owned)
    }

    fn held(&self) -> bool {
        pending_file(&self.state, "claude-personal").exists()
    }

    fn watch(&self, f: &Fleet) {
        *f.store.lock().unwrap() = Some(self.store_path());
    }
}

#[tokio::test]
async fn a_sign_in_moves_while_sessions_run_out_of_their_reach() {
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    m.watch(&f);
    let r = m.pass(false).await;
    assert!(r.blocked.is_none(), "{r:?}");
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    // While the broker refreshed it, no session could: it wasn't in Claude Code's store.
    let seen = f.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let during: Value = serde_json::from_str(seen[0].as_deref().unwrap()).unwrap();
    assert!(during["mcpOAuth"].get("tracker|0123456789abcdef").is_none());
    assert!(during.get("claudeAiOauth").is_some(), "the rest stayed");
    assert!(!m.signed_in_here() && !m.held());
    let a = adopted(&m.state, "claude-personal");
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].handed, token_hash(Some("RT-SECRET")));
    assert!(
        !std::fs::read_to_string(adopted_file(&m.state, "claude-personal"))
            .unwrap()
            .contains("RT-SECRET")
    );
    // A dry run with sessions running blocks nothing either.
    let r = Machine {
        sessions: one_session,
        ..Machine::new(&url)
    }
    .pass(true)
    .await;
    assert!(r.blocked.is_none() && r.moved.len() == 1, "{r:?}");
}

#[tokio::test]
async fn one_pass_moves_sign_ins_at_a_time() {
    let (f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    std::fs::create_dir_all(&m.state).unwrap();
    let held = crate::fsutil::FileLock::try_acquire(&lock_file(&m.state, "claude-personal"))
        .unwrap()
        .unwrap();
    let r = m.pass(false).await;
    assert!(r.blocked.unwrap().contains("another pass"));
    assert!(f.adopts.lock().unwrap().is_empty() && m.signed_in_here());
    drop(held);
    assert_eq!(m.pass(false).await.moved.len(), 1);
}

#[tokio::test]
async fn a_refused_hand_over_puts_the_sign_in_back_as_it_was() {
    let (f, url) = fake_fleet().await;
    *f.answer.lock().unwrap() = (
        422,
        json!({"error": "the authorization server refused the sign-in (invalid_grant)"}),
    );
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    let before = m.store();
    let r = m.pass(false).await;
    assert!(
        r.moved.is_empty() && r.failed[0].why.contains("invalid_grant"),
        "{r:?}"
    );
    assert_eq!(m.store(), before, "exactly as it was");
    assert!(!m.held() && adopted(&m.state, "claude-personal").is_empty());
}

#[tokio::test]
async fn a_refused_copy_never_goes_over_an_entry_a_session_emptied_meanwhile() {
    // Item 3: after invalid_grant the copy is dead; a session that emptied the key (signing in
    // again) keeps what it wrote, and the dead copy is dropped, not held.
    let (f, url) = fake_fleet().await;
    *f.answer.lock().unwrap() = (
        422,
        json!({"error": "the authorization server refused the sign-in (invalid_grant)"}),
    );
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    m.watch(&f);
    let mut emptied = m.store();
    emptied["mcpOAuth"]["tracker|0123456789abcdef"] = json!({"clientId": "client-1"});
    *f.during.lock().unwrap() = Some(emptied.to_string());
    let r = m.pass(false).await;
    assert!(r.failed[0].why.contains("invalid_grant"), "{r:?}");
    assert_eq!(
        m.store()["mcpOAuth"]["tracker|0123456789abcdef"],
        json!({"clientId": "client-1"})
    );
    assert!(!m.held(), "a dead copy isn't kept");
}

/// A session refreshing the sign-in between the pass's read and the move (its successor is in
/// the store when the pass looks again).
fn session_that_refreshes(config: &Path, _: &Path) -> Vec<String> {
    let f = config.join(".credentials.json");
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    v["mcpOAuth"]["tracker|0123456789abcdef"]["refreshToken"] = json!("RT-NEWER");
    std::fs::write(&f, v.to_string()).unwrap();
    vec!["4242 (claude)".into()]
}

#[tokio::test]
async fn a_session_refreshing_before_the_move_keeps_its_sign_in_and_it_moves_next_pass() {
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = session_that_refreshes;
    let r = m.pass(false).await;
    assert!(
        f.adopts.lock().unwrap().is_empty(),
        "the old one was never sent"
    );
    assert!(
        r.kept
            .iter()
            .any(|n| n.why.contains("refreshed it just now")),
        "{r:?}"
    );
    assert_eq!(m.refresh_here().as_deref(), Some("RT-NEWER"));
    assert!(!m.held());
    // The next pass sends the new one.
    let r = m.pass(false).await;
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    assert_eq!(f.adopts.lock().unwrap()[0].1["refresh_token"], "RT-NEWER");
    assert!(!m.signed_in_here());
}

#[tokio::test]
async fn a_session_refreshing_during_the_move_loses_to_the_broker() {
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    m.watch(&f);
    // A session that had read the store before it moved refreshes and saves its result while
    // the broker works.
    let mut raced = m.store();
    raced["mcpOAuth"]["tracker|0123456789abcdef"]["refreshToken"] = json!("RT-RACED");
    *f.during.lock().unwrap() = Some(raced.to_string());
    let r = m.pass(false).await;
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    let note = r.kept.iter().find(|n| n.why.contains("while it moved"));
    assert!(
        note.is_some_and(|n| n.why.contains("pooltime agent mcp login tracker")),
        "{r:?}"
    );
    // The broker's proved sign-in wins: the session's is taken out, so it can't be refreshed
    // here again (the deny keeps the session off the upstream; it uses the broker next).
    assert!(!m.signed_in_here() && !m.held());
    assert_eq!(adopted(&m.state, "claude-personal").len(), 1);
    assert!(describe(&r).iter().all(|l| !l.contains("RT-")));
}

/// A fleet server that takes the adopt and never answers (its connection drops).
async fn silent_fleet() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = s.read(&mut buf).await.unwrap_or(0);
                if String::from_utf8_lossy(&buf[..n]).starts_with("GET ") {
                    let body = r#"{"servers": []}"#;
                    let _ = s
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                }
                // An adopt: dropped unanswered.
            });
        }
    });
    url
}

#[tokio::test]
async fn with_no_answer_the_sign_in_stays_held_and_the_next_pass_settles_it() {
    let silent = silent_fleet().await;
    let mut m = Machine::new(&silent);
    m.sessions = one_session;
    let r = m.pass(false).await;
    assert!(r.failed[0].why.contains("no answer"), "{r:?}");
    // Not put back (the broker may hold its successor), and not lost: this machine holds it.
    assert!(!m.signed_in_here() && m.held());
    assert!(adopted(&m.state, "claude-personal").is_empty());
    let mode = std::fs::metadata(pending_file(&m.state, "claude-personal"))
        .unwrap()
        .permissions();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
        0o600
    );
    // The fleet server unreachable next time: that says nothing about the earlier send, so the
    // copy stays held (never put back while the broker may hold its successor).
    m.cfg.server = "http://127.0.0.1:9".into();
    let r = m.pass(false).await;
    assert!(!r.failed.is_empty(), "{r:?}");
    assert!(!m.signed_in_here() && m.held());
    // The server had taken it: asked again, it says so, and the held copy goes.
    let (f, url) = fake_fleet().await;
    *f.answer.lock().unwrap() = (200, json!({"outcome": "adopted-before"}));
    m.cfg.server = url;
    let r = m.pass(false).await;
    assert_eq!(
        r.moved,
        vec![("tracker".into(), "adopted-before".into())],
        "{r:?}"
    );
    assert_eq!(f.adopts.lock().unwrap()[0].1["refresh_token"], "RT-SECRET");
    assert!(!m.held() && !m.signed_in_here());
    assert_eq!(adopted(&m.state, "claude-personal").len(), 1);
}

#[tokio::test]
async fn a_held_sign_in_the_server_turns_down_later_goes_back_but_a_5xx_keeps_it_held() {
    let silent = silent_fleet().await;
    let mut m = Machine::new(&silent);
    let before = m.store();
    m.pass(false).await;
    assert!(m.held());
    // Item 5: a 5xx (the server's, or a proxy's in front of it) is no answer: still held.
    let (f, url) = fake_fleet().await;
    *f.answer.lock().unwrap() = (502, json!({"error": "bad gateway"}));
    m.cfg.server = url;
    let r = m.pass(false).await;
    assert!(r.failed.iter().any(|n| n.why.contains("502")), "{r:?}");
    assert!(m.held() && !m.signed_in_here());
    // A body that isn't an answer: the same.
    *f.answer.lock().unwrap() = (200, json!({"what": "?"}));
    m.pass(false).await;
    assert!(m.held() && !m.signed_in_here());
    // A refusal is an answer: it goes back.
    *f.answer.lock().unwrap() = (
        424,
        json!({"error": "finding its authorization server took too long; it stays on the machine"}),
    );
    let r = m.pass(false).await;
    assert!(r.failed.iter().any(|n| n.why.contains("too long")), "{r:?}");
    assert_eq!(m.store(), before);
    assert!(!m.held());
}

/// Writes made right after this machine's next write to a store file (a session saving the
/// store just after the take-out), by path.
static AFTER_WRITE: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

struct SessionSaves(PathBuf);

impl mcp_oauth::Store for SessionSaves {
    fn describe(&self) -> String {
        self.0.display().to_string()
    }
    fn read(&self) -> anyhow::Result<Option<String>> {
        Ok(std::fs::read_to_string(&self.0).ok())
    }
    fn write(&self, body: &str) -> anyhow::Result<()> {
        std::fs::write(&self.0, body)?;
        let mut a = AFTER_WRITE.lock().unwrap();
        if let Some(i) = a.iter().position(|(p, _)| *p == self.0) {
            let (_, b) = a.remove(i);
            std::fs::write(&self.0, b)?;
        }
        Ok(())
    }
}

fn session_saves(dir: &Path, _: &Path) -> Vec<Box<dyn mcp_oauth::Store>> {
    vec![Box::new(SessionSaves(dir.join(".credentials.json")))]
}

impl Machine {
    async fn pass_with(
        &self,
        stores: fn(&Path, &Path) -> Vec<Box<dyn mcp_oauth::Store>>,
    ) -> Report {
        run(&Pass {
            cfg: &self.cfg,
            state_dir: &self.state,
            profile: "claude-personal",
            config_dir: &self.config,
            claude_json: &self.cj,
            home: &self.home,
            only: &[],
            dry_run: false,
            stores,
            client: Some(reqwest::Client::new().into()),
            sessions: self.sessions,
            settle: std::time::Duration::ZERO,
            retry_stuck: false,
        })
        .await
    }

    /// After this machine's next write to the store, a session saves `v` over it.
    fn session_saves_after_next_write(&self, v: &Value) {
        AFTER_WRITE
            .lock()
            .unwrap()
            .push((self.store_path(), v.to_string()));
    }
}

#[tokio::test]
async fn a_newer_sign_in_a_session_saves_right_after_the_take_out_is_never_taken() {
    // Blocker 1: RT-B saved right after the take-out must stay, and RT-A is never sent.
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    let mut b = m.store();
    b["mcpOAuth"]["tracker|0123456789abcdef"]["refreshToken"] = json!("RT-B");
    m.session_saves_after_next_write(&b);
    let r = m.pass_with(session_saves).await;
    assert!(
        f.adopts.lock().unwrap().is_empty(),
        "the used-up RT-A was never sent: {r:?}"
    );
    assert_eq!(m.refresh_here().as_deref(), Some("RT-B"));
    assert!(!m.held());
    // The next pass moves RT-B.
    let r = m.pass(false).await;
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    assert_eq!(f.adopts.lock().unwrap()[0].1["refresh_token"], "RT-B");
}

/// The machine with a plugin's and a user entry's sign-in of one server (two store keys).
fn two_keys(m: &Machine) {
    let mut v = m.store();
    v["mcpOAuth"]["plugin:tracker:tracker|1111111111111111"] = json!({
        "serverName": "plugin:tracker:tracker",
        "serverUrl": "https://tracker.example.com/mcp",
        "clientId": "client-1",
        "accessToken": "AT-P",
        "refreshToken": "RT-PLUGIN",
        "expiresAt": FAR,
        "issuer": "https://auth.example.com",
    });
    std::fs::write(m.store_path(), v.to_string()).unwrap();
}

#[tokio::test]
async fn a_session_refreshing_one_of_two_keys_mid_take_out_loses_neither_sign_in() {
    // Blocker 2: the other key's sign-in goes back too.
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    two_keys(&m);
    let before = m.store();
    // Right after the take-out, a session saves a refreshed user-entry sign-in.
    let mut after = m.store();
    after["mcpOAuth"]
        .as_object_mut()
        .unwrap()
        .remove("plugin:tracker:tracker|1111111111111111");
    after["mcpOAuth"]["tracker|0123456789abcdef"]["refreshToken"] = json!("RT-USER-2");
    m.session_saves_after_next_write(&after);
    let r = m.pass_with(session_saves).await;
    assert!(f.adopts.lock().unwrap().is_empty(), "{r:?}");
    let now = m.store();
    assert_eq!(
        now["mcpOAuth"]["tracker|0123456789abcdef"]["refreshToken"],
        "RT-USER-2"
    );
    assert_eq!(
        now["mcpOAuth"]["plugin:tracker:tracker|1111111111111111"],
        before["mcpOAuth"]["plugin:tracker:tracker|1111111111111111"],
        "the plugin's sign-in is back as it was"
    );
    assert!(!m.held());
}

/// The held copy as a pass writes it, for the store's current `keys`; `sent` the key sent.
fn hold_now(m: &Machine, keys: &[&str], sent: &str) -> Pending {
    let keys: Vec<String> = keys.iter().map(|k| (*k).to_owned()).collect();
    let held = mcp_oauth::hold(&file_store(&m.config, &m.home), &keys).unwrap();
    let rt = held
        .iter()
        .find(|h| h.key == sent)
        .and_then(|h| h.cred())
        .and_then(|c| c.refresh_token);
    Pending {
        record: AdoptedName {
            name: "tracker".into(),
            url: "https://tracker.example.com/mcp".into(),
            source: "user".into(),
            ..Default::default()
        },
        keys,
        held,
        sent_key: sent.into(),
        sent_hash: token_hash(rt.as_deref()),
        at_ms: 0,
        stuck: None,
    }
}

#[tokio::test]
async fn a_held_copy_left_by_a_crash_before_the_take_out_is_taken_out_before_it_is_sent() {
    // Item 4: the machine stopped between keeping the copy and taking it out of the store.
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    m.watch(&f);
    let p = hold_now(
        &m,
        &["tracker|0123456789abcdef"],
        "tracker|0123456789abcdef",
    );
    put_pending(&m.state, "claude-personal", p).unwrap();
    assert!(m.signed_in_here());
    let r = m.pass(false).await;
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    assert_eq!(f.adopts.lock().unwrap().len(), 1, "sent once");
    let during: Value =
        serde_json::from_str(f.seen.lock().unwrap()[0].as_deref().unwrap()).unwrap();
    assert!(
        during["mcpOAuth"].get("tracker|0123456789abcdef").is_none(),
        "out of the store while the broker had it"
    );
    assert!(!m.signed_in_here() && !m.held());
}

#[tokio::test]
async fn a_retry_sends_exactly_the_sign_in_sent_first() {
    // Item 7: of two held sign-ins (plugin and user entry), the one sent first is sent again.
    let (f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    two_keys(&m);
    let p = hold_now(
        &m,
        &[
            "plugin:tracker:tracker|1111111111111111",
            "tracker|0123456789abcdef",
        ],
        "tracker|0123456789abcdef",
    );
    assert_eq!(p.held[0].key, "plugin:tracker:tracker|1111111111111111");
    mcp_oauth::remove(&file_store(&m.config, &m.home), &p.keys).unwrap();
    put_pending(&m.state, "claude-personal", p).unwrap();
    let r = m.pass(false).await;
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    let sent = f.adopts.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["refresh_token"], "RT-SECRET");
    assert!(!m.held());
}

impl Machine {
    async fn restore(&self, force: bool) -> Report {
        restore(
            &Pass {
                cfg: &self.cfg,
                state_dir: &self.state,
                profile: "claude-personal",
                config_dir: &self.config,
                claude_json: &self.cj,
                home: &self.home,
                only: &[],
                dry_run: false,
                stores: file_store,
                client: Some(reqwest::Client::new().into()),
                sessions: self.sessions,
                settle: std::time::Duration::ZERO,
                retry_stuck: false,
            },
            force,
        )
        .await
    }

    /// A move that got no answer: the sign-in held out of the store.
    async fn held_after_no_answer(&mut self) {
        let server = std::mem::replace(&mut self.cfg.server, silent_fleet().await);
        self.pass(false).await;
        assert!(self.held() && !self.signed_in_here());
        self.cfg.server = server;
    }
}

#[tokio::test]
async fn an_explicit_restore_puts_a_held_sign_in_back_even_with_the_server_gone() {
    // Item 6: the fleet server is gone, or the move is no longer wanted.
    let mut m = Machine::new("http://127.0.0.1:9");
    let before = m.store();
    m.held_after_no_answer().await;
    assert!(holds(&m.state, "claude-personal"));
    // Automatic (adopting off, uninstall): the server can't be asked, so it stays held.
    let r = m.restore(false).await;
    assert!(r.failed[0].why.contains("couldn't be asked"), "{r:?}");
    assert!(m.held() && !m.signed_in_here());
    // The owner's explicit --restore: back.
    let r = m.restore(true).await;
    assert_eq!(
        r.moved,
        vec![("tracker".into(), "restored-unasked".into())],
        "{r:?}"
    );
    assert!(describe(&r)[0].contains("/mcp"));
    assert_eq!(m.store(), before);
    assert!(!m.held() && !holds(&m.state, "claude-personal"));
}

#[tokio::test]
async fn an_automatic_restore_asks_the_server_first_and_never_puts_back_a_used_up_token() {
    // Item 1: a hand-over got no answer, though the broker took RT-SECRET. Adopting is then
    // turned off: the copy must not go back (a session would refresh a dead token).
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.held_after_no_answer().await;
    *f.check.lock().unwrap() = Some("adopted-before".into());
    let r = m.restore(false).await;
    assert_eq!(
        f.checks.lock().unwrap().as_slice(),
        [token_hash(Some("RT-SECRET")).unwrap()]
    );
    assert_eq!(
        r.moved,
        vec![("tracker".into(), "adopted-before".into())],
        "{r:?}"
    );
    assert!(!m.signed_in_here() && !m.held(), "not put back");
    let a = adopted(&m.state, "claude-personal");
    assert_eq!(a.len(), 1, "recorded as moved instead");
    assert_eq!(a[0].handed, token_hash(Some("RT-SECRET")));
    assert!(f.adopts.lock().unwrap().is_empty(), "nothing handed over");
    // Even the explicit --restore keeps a taken one out.
    let mut m2 = Machine::new(&url);
    m2.held_after_no_answer().await;
    m2.restore(true).await;
    assert!(!m2.signed_in_here() && !m2.held());
    // The server never took it: back as it was.
    let mut m3 = Machine::new(&url);
    let before = m3.store();
    m3.held_after_no_answer().await;
    *f.check.lock().unwrap() = Some("not-taken".into());
    let r = m3.restore(false).await;
    assert_eq!(
        r.moved,
        vec![("tracker".into(), "restored".into())],
        "{r:?}"
    );
    assert_eq!(m3.store(), before);
    assert!(!m3.held());
    // A server too old to be asked: kept held by the automatic path.
    let mut m4 = Machine::new(&url);
    m4.held_after_no_answer().await;
    *f.check.lock().unwrap() = None;
    let r = m4.restore(false).await;
    assert!(!r.failed.is_empty() && m4.held(), "{r:?}");
}

#[tokio::test]
async fn an_older_servers_502_refusal_puts_the_sign_in_back_but_a_proxys_502_keeps_it_held() {
    // Item 2: before 424, a server answered an adopt that used nothing with 502 and its
    // `{"error": …}`, and no answer header.
    let (f, url) = fake_fleet().await;
    f.old_server
        .store(true, std::sync::atomic::Ordering::SeqCst);
    *f.answer.lock().unwrap() = (502, json!({"error": "the authorization server is down"}));
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    let before = m.store();
    let r = m.pass(false).await;
    assert!(
        r.failed[0].why.contains("authorization server is down"),
        "{r:?}"
    );
    assert_eq!(m.store(), before, "a refusal: back");
    assert!(!m.held());
    // From a current server, a 502 is no answer (a proxy in front of it): held.
    f.old_server
        .store(false, std::sync::atomic::Ordering::SeqCst);
    m.pass(false).await;
    assert!(m.held() && !m.signed_in_here());
    // A 502 with no error body (a proxy's) from no matter which server: held too.
    let (f2, url2) = fake_fleet().await;
    f2.old_server
        .store(true, std::sync::atomic::Ordering::SeqCst);
    *f2.answer.lock().unwrap() = (502, json!("bad gateway"));
    let m2 = Machine::new(&url2);
    m2.pass(false).await;
    assert!(m2.held() && !m2.signed_in_here());
    // A held sign-in shows, with its age, in the doctor's lines.
    let l = held_lines(
        &m2.state,
        "claude-personal",
        crate::util::now_ms() + 5 * 60_000,
    );
    assert_eq!(l.len(), 1);
    assert!(
        l[0].starts_with("tracker: held") && l[0].contains("5 min"),
        "{l:?}"
    );
}

#[tokio::test]
async fn an_auto_mode_tick_moves_a_new_plugin_sign_in_while_sessions_run() {
    // As the agent's minute tick runs it: every name, sessions running.
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    assert_eq!(m.pass(false).await.moved.len(), 1);
    // Nothing new: the next tick sends nothing.
    let r = m.pass(false).await;
    assert!(r.moved.is_empty() && r.failed.is_empty(), "{r:?}");
    assert_eq!(f.adopts.lock().unwrap().len(), 1);
    // The owner signs in to a plugin's server the broker has never seen.
    let mut v = m.store();
    v["mcpOAuth"]["plugin:chat:chat|1111111111111111"] = json!({
        "serverName": "plugin:chat:chat",
        "serverUrl": "https://chat.example.com/mcp",
        "clientId": "client-2",
        "accessToken": "AT-CHAT",
        "refreshToken": "RT-CHAT",
        "expiresAt": FAR,
        "discoveryState": {"authorizationServerUrl": "https://auth.example.com"},
    });
    std::fs::write(m.store_path(), v.to_string()).unwrap();
    let r = m.pass(false).await;
    assert_eq!(r.moved, vec![("chat".into(), "adopted".into())], "{r:?}");
    let sent = f.adopts.lock().unwrap().clone();
    assert_eq!(sent[1].0, "claude-personal/chat");
    assert_eq!(sent[1].1["refresh_token"], "RT-CHAT");
    let a = adopted(&m.state, "claude-personal");
    assert!(a
        .iter()
        .any(|a| a.name == "chat" && a.source == "plugin chat"));
}

#[tokio::test]
async fn a_used_up_copy_a_session_writes_back_is_taken_out_again() {
    let (_f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    let before = std::fs::read_to_string(m.store_path()).unwrap();
    m.pass(false).await;
    assert!(!m.signed_in_here());
    // A session saves the store as it read it before the move.
    std::fs::write(m.store_path(), &before).unwrap();
    let r = m.pass(false).await;
    assert!(!m.signed_in_here(), "{r:?}");
    assert!(
        r.kept.iter().any(|n| n.why.contains("used-up copy")),
        "{r:?}"
    );
    // Kept here (`--skip`): a sign-in there is the owner's, never taken.
    std::fs::write(m.store_path(), &before).unwrap();
    m.cfg.mcp_broker.skip = vec!["tracker".into()];
    m.pass(false).await;
    assert!(m.signed_in_here());
}

/// Claude Code's store as the agent sees a Keychain item it may not write (macOS would ask).
struct ReadOnly(PathBuf);

impl mcp_oauth::Store for ReadOnly {
    fn describe(&self) -> String {
        "read-only store".into()
    }
    fn read(&self) -> anyhow::Result<Option<String>> {
        Ok(std::fs::read_to_string(&self.0).ok())
    }
    fn write(&self, _: &str) -> anyhow::Result<()> {
        anyhow::bail!("macOS would ask")
    }
}

fn read_only(dir: &Path, _: &Path) -> Vec<Box<dyn mcp_oauth::Store>> {
    vec![Box::new(ReadOnly(dir.join(".credentials.json")))]
}

#[tokio::test]
async fn a_store_that_cant_be_edited_moves_only_a_sign_in_no_session_will_refresh_meanwhile() {
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    // Its access token is good for 10 more minutes: a session may refresh it while it moves.
    let mut v = m.store();
    v["mcpOAuth"]["tracker|0123456789abcdef"]["expiresAt"] =
        json!(crate::util::now_ms() + 10 * 60 * 1000);
    std::fs::write(m.store_path(), v.to_string()).unwrap();
    let pass = |m: &Machine| {
        let (cfg, state, config, cj, home, sessions) = (
            m.cfg.clone(),
            m.state.clone(),
            m.config.clone(),
            m.cj.clone(),
            m.home.clone(),
            m.sessions,
        );
        async move {
            run(&Pass {
                cfg: &cfg,
                state_dir: &state,
                profile: "claude-personal",
                config_dir: &config,
                claude_json: &cj,
                home: &home,
                only: &[],
                dry_run: false,
                stores: read_only,
                client: Some(reqwest::Client::new().into()),
                sessions,
                settle: std::time::Duration::ZERO,
                retry_stuck: false,
            })
            .await
        }
    };
    let r = pass(&m).await;
    assert!(f.adopts.lock().unwrap().is_empty(), "{r:?}");
    assert!(
        r.kept.iter().any(|n| n.why.contains("can't be edited")),
        "{r:?}"
    );
    assert!(m.signed_in_here() && !m.held());
    // Good for hours: moved, the deny keeps Claude Code here off its copy.
    v["mcpOAuth"]["tracker|0123456789abcdef"]["expiresAt"] = json!(FAR);
    std::fs::write(m.store_path(), v.to_string()).unwrap();
    let r = pass(&m).await;
    assert_eq!(f.adopts.lock().unwrap().len(), 1);
    assert!(r.failed[0].why.contains("deny entry"), "{r:?}");
    assert_eq!(adopted(&m.state, "claude-personal").len(), 1);
}

#[tokio::test]
async fn a_work_profile_is_never_read() {
    let (f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    let work = m.home.join(".claude-work");
    let r = run(&Pass {
        cfg: &m.cfg,
        state_dir: &m.state,
        profile: "claude-work",
        config_dir: &work,
        claude_json: &work.join(".claude.json"),
        home: &m.home,
        only: &[],
        dry_run: true,
        stores: |_, _| panic!("never read"),
        client: Some(reqwest::Client::new().into()),
        sessions: |_, _| panic!("never looked at"),
        settle: std::time::Duration::ZERO,
        retry_stuck: false,
    })
    .await;
    assert!(r.blocked.unwrap().contains("never read"));
    assert!(f.adopts.lock().unwrap().is_empty());
}

#[test]
fn claude_processes_are_matched_to_their_profile() {
    let home = Path::new("/home/user");
    let personal = home.join(".claude-personal");
    let hash = &crate::fleet::sync::sha256_hex(b"/home/user/.claude-personal")[..8];
    let host = format!("claude bg-pty-host --bg-pty-host /tmp/cc-daemon-501/{hash}/spare/x.sock 200 50 -- /opt/claude");
    assert!(process_of_profile(&host, &personal, home));
    assert!(!process_of_profile(
        &host,
        &home.join(".claude-other"),
        home
    ));
    let daemon = "/home/user/.local/bin/claude daemon run --json-path /home/user/.claude-personal/daemon.json";
    assert!(process_of_profile(daemon, &personal, home));
    assert!(!process_of_profile(daemon, &home.join(".claude"), home));
    let session = "/opt/claude/versions/2.1.0 --resume x TERM=xterm CLAUDE_CONFIG_DIR=/home/user/.claude-personal/";
    assert!(process_of_profile(session, &personal, home));
    let plain = "claude TERM=xterm";
    assert!(process_of_profile(plain, &home.join(".claude"), home));
    assert!(!process_of_profile(plain, &personal, home));
    assert!(!process_of_profile(
        "claude attach 6f9d CLAUDE_CONFIG_DIR=/home/user/.claude-personal",
        &personal,
        home
    ));
    assert!(!process_of_profile(
        "vim notes CLAUDE_CONFIG_DIR=/home/user/.claude-personal",
        &personal,
        home
    ));
    // Claude Code run by Node: the npm package's entry point, or its `claude` script.
    let npm = "/usr/local/bin/node /usr/local/lib/node_modules/@anthropic-ai/claude-code/cli.js \
               --resume x CLAUDE_CONFIG_DIR=/home/user/.claude-personal";
    assert!(process_of_profile(npm, &personal, home));
    let script =
        "node /home/user/.npm-global/bin/claude CLAUDE_CONFIG_DIR=/home/user/.claude-personal";
    assert!(process_of_profile(script, &personal, home));
    assert!(!process_of_profile(
        "node /home/user/.npm-global/bin/claude attach 6f9d CLAUDE_CONFIG_DIR=/home/user/.claude-personal",
        &personal,
        home
    ));
    assert!(!process_of_profile(
        "node server.js CLAUDE_CONFIG_DIR=/home/user/.claude-personal",
        &personal,
        home
    ));
}

#[test]
fn a_config_dir_named_through_a_link_is_the_same_profile() {
    let d = tempfile::tempdir().unwrap();
    let real = d.path().join("real-profile");
    std::fs::create_dir_all(&real).unwrap();
    let link = d.path().join("link-profile");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let line = format!("claude CLAUDE_CONFIG_DIR={}", link.display());
    assert!(process_of_profile(&line, &real, d.path()));
}

// --- Claude Code's Keychain item: only ever read ----------------------------------------------

/// Writes to [`KeychainLike`] (there must never be one).
static KEYCHAIN_WRITES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Claude Code's store as pooltime sees its Keychain item: read (here from the file), never
/// edited.
struct KeychainLike(PathBuf);

impl mcp_oauth::Store for KeychainLike {
    fn describe(&self) -> String {
        "the Keychain item (test)".into()
    }
    fn read(&self) -> anyhow::Result<Option<String>> {
        Ok(std::fs::read_to_string(&self.0).ok())
    }
    fn write(&self, _: &str) -> anyhow::Result<()> {
        KEYCHAIN_WRITES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        anyhow::bail!("never written")
    }
    fn editable(&self) -> bool {
        false
    }
}

fn keychain_like(dir: &Path, _: &Path) -> Vec<Box<dyn mcp_oauth::Store>> {
    vec![Box::new(KeychainLike(dir.join(".credentials.json")))]
}

fn no_keychain_writes() -> bool {
    KEYCHAIN_WRITES.load(std::sync::atomic::Ordering::SeqCst) == 0
}

impl Machine {
    async fn keychain_restore(&self, force: bool, retry_stuck: bool) -> Report {
        restore(
            &Pass {
                cfg: &self.cfg,
                state_dir: &self.state,
                profile: "claude-personal",
                config_dir: &self.config,
                claude_json: &self.cj,
                home: &self.home,
                only: &[],
                dry_run: false,
                stores: keychain_like,
                client: Some(reqwest::Client::new().into()),
                sessions: self.sessions,
                settle: std::time::Duration::ZERO,
                retry_stuck,
            },
            force,
        )
        .await
    }

    /// The tracker sign-in held as an older pooltime held it: taken out of the Keychain item.
    fn held_out_of_the_keychain(&self) {
        let keys = vec!["tracker|0123456789abcdef".to_owned()];
        let held = mcp_oauth::hold(&keychain_like(&self.config, &self.home), &keys).unwrap();
        assert_eq!(held[0].store, "the Keychain item (test)");
        let rt = held[0].cred().and_then(|c| c.refresh_token);
        put_pending(
            &self.state,
            "claude-personal",
            Pending {
                record: AdoptedName {
                    name: "tracker".into(),
                    url: "https://tracker.example.com/mcp".into(),
                    source: "user".into(),
                    ..Default::default()
                },
                keys: keys.clone(),
                held,
                sent_key: keys[0].clone(),
                sent_hash: token_hash(rt.as_deref()),
                at_ms: 0,
                stuck: None,
            },
        )
        .unwrap();
        mcp_oauth::remove(&file_store(&self.config, &self.home), &keys).unwrap();
        assert!(!self.signed_in_here());
    }
}

#[tokio::test]
async fn a_keychain_sign_in_moves_without_a_write_and_the_name_is_denied_here() {
    use crate::fleet::agent::mcp::BrokerConfig;
    use crate::fleet::proto::MachineRole;
    let (f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    let before = std::fs::read_to_string(m.store_path()).unwrap();
    let r = m.pass_with(keychain_like).await;
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    assert!(r.failed.is_empty(), "{r:?}");
    assert_eq!(f.adopts.lock().unwrap().len(), 1);
    // Claude Code's copy stays where it is; nothing is held, nothing to put back.
    assert_eq!(std::fs::read_to_string(m.store_path()).unwrap(), before);
    assert!(!m.held());
    // Moved: this machine uses the broker for it and denies the upstream, so Claude Code here
    // never refreshes the copy left in the Keychain.
    let moved = adopted(&m.state, "claude-personal");
    assert_eq!(moved.len(), 1);
    assert!(moved[0].handed.is_some());
    assert!(used_here(
        &BrokerConfig::default(),
        MachineRole::Light,
        &moved,
        "tracker",
        None
    ));
    assert!(!crate::fleet::agent::mcp::deny_urls("https://tracker.example.com/mcp").is_empty());
    // The next pass sends nothing again and still writes nothing.
    let r = m.pass_with(keychain_like).await;
    assert_eq!(f.adopts.lock().unwrap().len(), 1, "{r:?}");
    assert!(no_keychain_writes());
}

#[tokio::test]
async fn a_sign_in_held_out_of_the_keychain_is_handed_over_never_written_back() {
    let (f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    m.held_out_of_the_keychain();
    let r = m.pass_with(keychain_like).await;
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    assert_eq!(f.adopts.lock().unwrap()[0].1["refresh_token"], "RT-SECRET");
    assert!(!m.held(), "dropped once the broker took it");
    assert!(!m.signed_in_here(), "never written back");
    assert_eq!(adopted(&m.state, "claude-personal").len(), 1);
    // The broker has the name already (another sign-in): the held copy is dropped too.
    let (f, url) = fake_fleet().await;
    *f.answer.lock().unwrap() = (200, json!({"outcome": "already"}));
    let m = Machine::new(&url);
    m.held_out_of_the_keychain();
    let r = m.pass_with(keychain_like).await;
    assert_eq!(r.moved, vec![("tracker".into(), "already".into())], "{r:?}");
    assert!(!m.held() && !m.signed_in_here());
    assert!(no_keychain_writes());
}

#[tokio::test]
async fn a_held_keychain_sign_in_the_broker_refuses_is_kept_said_once_and_left_alone() {
    let (f, url) = fake_fleet().await;
    *f.answer.lock().unwrap() = (403, json!({"error": "this machine may not adopt sign-ins"}));
    let m = Machine::new(&url);
    m.held_out_of_the_keychain();
    let r = m.pass_with(keychain_like).await;
    assert_eq!(r.failed.len(), 1, "{r:?}");
    assert!(r.failed[0].why.contains("stops trying"), "{r:?}");
    assert!(m.held() && !holds_to_settle(&m.state, "claude-personal"));
    assert_eq!(f.adopts.lock().unwrap().len(), 1);
    // The agent's next passes send nothing and say nothing.
    let r = m.pass_with(keychain_like).await;
    assert!(r.failed.is_empty(), "{r:?}");
    assert_eq!(f.adopts.lock().unwrap().len(), 1);
    // Adopting turned off: the agent's restore leaves it alone too.
    let r = m.keychain_restore(false, false).await;
    assert!(r.failed.is_empty() && r.moved.is_empty(), "{r:?}");
    // `--restore`: says the Keychain isn't edited any more; nothing written, the copy kept.
    let r = m.keychain_restore(true, true).await;
    assert!(
        r.failed[0].why.contains("no longer edits the Keychain"),
        "{r:?}"
    );
    assert!(m.held() && !m.signed_in_here());
    assert!(
        held_lines(&m.state, "claude-personal", crate::util::now_ms())[0]
            .contains("not tried again")
    );
    assert!(no_keychain_writes());
}

// --- Review follow-ups: fail closed, never need a human ---------------------------------------

#[test]
fn a_deny_stays_while_claude_code_holds_the_handed_over_copy() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join(".credentials.json");
    let body = |rt: &str| {
        json!({"mcpOAuth": {"tracker|0123456789abcdef": {
            "serverName": "tracker", "serverUrl": "https://tracker.example.com/mcp",
            "refreshToken": rt,
        }}})
        .to_string()
    };
    std::fs::write(&f, body("RT-HANDED")).unwrap();
    let stores: Vec<Box<dyn mcp_oauth::Store>> = vec![Box::new(KeychainLike(f.clone()))];
    let a = AdoptedName {
        name: "tracker".into(),
        url: "https://tracker.example.com/mcp".into(),
        handed: token_hash(Some("RT-HANDED")),
        ..Default::default()
    };
    assert_eq!(
        still_held_copies(&[&a], &stores).0.len(),
        1,
        "the used-up copy"
    );
    assert!(kept_deny_line(&a).contains("forget tracker --force"));
    // Signed in again: another refresh token, the deny may go.
    std::fs::write(&f, body("RT-NEW")).unwrap();
    assert!(still_held_copies(&[&a], &stores).0.is_empty());
    // A store that can't be read, or a hand-over not settled: kept (fail closed).
    std::fs::write(&f, "not json").unwrap();
    assert_eq!(still_held_copies(&[&a], &stores).0.len(), 1);
    std::fs::write(&f, body("RT-NEW")).unwrap();
    let u = AdoptedName {
        unsettled: true,
        ..a.clone()
    };
    assert_eq!(still_held_copies(&[&u], &stores).0.len(), 1);
}

#[test]
fn a_record_of_moved_names_that_cant_be_read_is_never_written_over() {
    let d = tempfile::tempdir().unwrap();
    assert!(adopted_checked(d.path(), "p").unwrap().is_empty());
    std::fs::write(adopted_file(d.path(), "p"), "{ half written").unwrap();
    assert!(adopted_checked(d.path(), "p").is_err());
    assert!(record_name(d.path(), "p", AdoptedName::default()).is_err());
    assert_eq!(
        std::fs::read_to_string(adopted_file(d.path(), "p")).unwrap(),
        "{ half written"
    );
}

#[tokio::test]
async fn a_keychain_sign_in_waits_while_a_session_of_the_profile_runs() {
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = one_session;
    let r = m.pass_with(keychain_like).await;
    assert!(f.adopts.lock().unwrap().is_empty(), "{r:?}");
    assert!(
        r.kept
            .iter()
            .any(|n| n.why.contains("session of this profile is running")),
        "{r:?}"
    );
    assert!(adopted(&m.state, "claude-personal").is_empty());
    m.sessions = |_, _| Vec::new();
    let r = m.pass_with(keychain_like).await;
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    assert!(no_keychain_writes());
}

#[tokio::test]
async fn a_held_keychain_copy_is_stuck_only_when_not_allowed_else_tried_again_later() {
    for (status, body, stuck) in [
        (400, json!({"error": "bad request"}), true),
        (409, json!({"error": "lost"}), false),
        (424, json!({"error": "the refresh failed"}), false),
        (429, json!({"error": "slow down"}), false),
        (
            422,
            json!({"error": "the authorization server refused the sign-in (invalid_client); it stays on the machine"}),
            false,
        ),
    ] {
        let (f, url) = fake_fleet().await;
        *f.answer.lock().unwrap() = (status, body);
        let m = Machine::new(&url);
        m.held_out_of_the_keychain();
        let r = m.pass_with(keychain_like).await;
        assert!(m.held(), "{status}: kept {r:?}");
        assert_eq!(
            holds_to_settle(&m.state, "claude-personal"),
            !stuck,
            "{status}: {r:?}"
        );
        assert_eq!(r.back_off, !stuck, "{status}: {r:?}");
        // Not stuck: sent again at a later pass.
        m.pass_with(keychain_like).await;
        assert_eq!(
            f.adopts.lock().unwrap().len(),
            if stuck { 1 } else { 2 },
            "{status}"
        );
    }
    // 422 for the grant itself: the copy is dead and dropped.
    let (f, url) = fake_fleet().await;
    *f.answer.lock().unwrap() = (
        422,
        json!({"error": "the authorization server refused the sign-in (invalid_grant); it stays on the machine"}),
    );
    let m = Machine::new(&url);
    m.held_out_of_the_keychain();
    m.pass_with(keychain_like).await;
    assert!(!m.held());
    assert!(no_keychain_writes());
}

#[tokio::test]
async fn a_stuck_keychain_copy_gives_way_to_a_new_sign_in_and_can_be_dropped() {
    let (f, url) = fake_fleet().await;
    *f.answer.lock().unwrap() = (403, json!({"error": "not allowed"}));
    let m = Machine::new(&url);
    m.held_out_of_the_keychain();
    m.pass_with(keychain_like).await;
    assert!(m.held() && !holds_to_settle(&m.state, "claude-personal"));
    let line = &held_lines(&m.state, "claude-personal", crate::util::now_ms())[0];
    assert!(!line.contains("--restore puts it back"), "{line}");
    assert!(line.contains("--drop tracker"), "{line}");
    // A new sign-in in Claude Code: the stuck copy goes, and the new one moves.
    let mut v = m.store();
    v["mcpOAuth"]["tracker|0123456789abcdef"] = json!({
        "serverName": "tracker",
        "serverUrl": "https://tracker.example.com/mcp",
        "clientId": "client-1",
        "refreshToken": "RT-FRESH",
        "expiresAt": FAR,
        "issuer": "https://auth.example.com",
    });
    std::fs::write(m.store_path(), v.to_string()).unwrap();
    *f.answer.lock().unwrap() = (200, json!({"outcome": "adopted"}));
    let r = m.pass_with(keychain_like).await;
    assert!(!m.held(), "{r:?}");
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    assert_eq!(
        f.adopts.lock().unwrap().last().unwrap().1["refresh_token"],
        "RT-FRESH"
    );
    // `--drop`: deletes a held copy explicitly, names only.
    let m = Machine::new(&url);
    m.held_out_of_the_keychain();
    assert!(drop_held(&m.state, "claude-personal", &["other".into()])
        .unwrap()
        .is_empty());
    assert_eq!(
        drop_held(&m.state, "claude-personal", &["tracker".into()]).unwrap(),
        vec!["tracker".to_owned()]
    );
    assert!(!m.held());
    // A held Keychain copy that isn't stuck: no "--restore puts it back" either.
    let m = Machine::new(&url);
    m.held_out_of_the_keychain();
    let line = &held_lines(&m.state, "claude-personal", crate::util::now_ms())[0];
    assert!(!line.contains("--restore puts it back"), "{line}");
    assert!(no_keychain_writes());
}

#[tokio::test]
async fn a_keychain_hand_over_with_no_answer_is_denied_until_the_server_says() {
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&silent_fleet().await);
    let r = m.pass_with(keychain_like).await;
    assert!(
        r.failed.iter().any(|n| n.why.contains("denied here")),
        "{r:?}"
    );
    let rec = adopted(&m.state, "claude-personal");
    assert!(rec[0].unsettled, "{rec:?}");
    // Its deny is kept whatever the broker lists (fail closed).
    let refs: Vec<&AdoptedName> = rec.iter().collect();
    assert_eq!(
        still_held_copies(&refs, &keychain_like(&m.config, &m.home))
            .0
            .len(),
        1
    );
    // The server says it never used it: let go.
    m.cfg.server = url.clone();
    *f.check.lock().unwrap() = Some("not-taken".into());
    let r = m.pass_with(keychain_like).await;
    assert!(adopted(&m.state, "claude-personal").is_empty(), "{r:?}");
    // Again with no answer, and then the server says it took it: kept, settled.
    m.cfg.server = silent_fleet().await;
    m.pass_with(keychain_like).await;
    assert!(adopted(&m.state, "claude-personal")[0].unsettled);
    m.cfg.server = url;
    *f.check.lock().unwrap() = Some("adopted-before".into());
    m.pass_with(keychain_like).await;
    let rec = adopted(&m.state, "claude-personal");
    assert!(!rec[0].unsettled && rec[0].handed.is_some(), "{rec:?}");
    assert!(no_keychain_writes());
}

/// Claude Code's Keychain item (here `keychain.json`) and its `.credentials.json` both.
fn both(dir: &Path, _: &Path) -> Vec<Box<dyn mcp_oauth::Store>> {
    vec![
        Box::new(KeychainLike(dir.join("keychain.json"))),
        Box::new(mcp_oauth::FileStore(dir.join(".credentials.json"))),
    ]
}

#[tokio::test]
async fn a_sign_in_in_the_keychain_and_the_file_leaves_only_the_keychain_copy() {
    let (f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    let kc = m.config.join("keychain.json");
    std::fs::copy(m.store_path(), &kc).unwrap();
    let before = std::fs::read_to_string(&kc).unwrap();
    let r = m.pass_with(both).await;
    assert_eq!(r.moved, vec![("tracker".into(), "adopted".into())], "{r:?}");
    assert_eq!(f.adopts.lock().unwrap().len(), 1);
    assert!(!m.signed_in_here(), "the file's copy is taken out");
    assert_eq!(
        std::fs::read_to_string(&kc).unwrap(),
        before,
        "the Keychain's stays"
    );
    assert!(no_keychain_writes());
}

// --- Final review: a way out for every kept deny, and no Keychain reads outside the backoff ---

fn handed(name: &str) -> AdoptedName {
    AdoptedName {
        name: name.into(),
        url: format!("https://{name}.example.com/mcp"),
        handed: token_hash(Some("RT-SECRET")),
        ..Default::default()
    }
}

#[test]
fn a_deny_is_guarded_only_while_the_broker_still_serves_the_name() {
    let moved = vec![handed("tracker"), handed("chat"), handed("wiki")];
    let here = vec![("chat".to_owned(), None)];
    // The broker serves tracker and chat; chat is brokered here, tracker was let go, wiki the
    // broker no longer serves (no successor there: its deny goes).
    let listed = vec![("tracker".to_owned(), None), ("chat".to_owned(), None)];
    let g = released_to_guard(&moved, &here, Some(&listed));
    assert_eq!(
        g.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
        ["tracker"]
    );
    // The broker's list unknown (a revoked token, a pinned server): every let-go name is kept.
    let g = released_to_guard(&moved, &here, None);
    assert_eq!(g.len(), 2);
    // An unsettled one stays guarded even when the broker doesn't list it.
    let mut u = handed("wiki");
    u.unsettled = true;
    assert_eq!(released_to_guard(&[u], &here, Some(&listed)).len(), 1);
}

#[tokio::test]
async fn skip_is_refused_and_forget_needs_force_for_a_name_with_a_used_up_copy() {
    let (_f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    let r = m.pass_with(keychain_like).await;
    assert_eq!(r.moved.len(), 1, "{r:?}");
    let stores = keychain_like(&m.config, &m.home);
    assert_eq!(
        skip_blocked(&m.state, "claude-personal", &stores, &["tracker".into()]).unwrap(),
        vec!["tracker".to_owned()]
    );
    assert!(
        skip_blocked(&m.state, "claude-personal", &stores, &["other".into()])
            .unwrap()
            .is_empty()
    );
    // `forget --force`: no longer moved from here, so skipping it is allowed and the deny goes.
    assert_eq!(
        forget(&m.state, "claude-personal", &["tracker".into()]).unwrap(),
        vec!["tracker".to_owned()]
    );
    assert!(adopted(&m.state, "claude-personal").is_empty());
    assert!(
        skip_blocked(&m.state, "claude-personal", &stores, &["tracker".into()])
            .unwrap()
            .is_empty()
    );
    // It takes the adopt lock.
    let _held = lock_now(&m.state, "claude-personal").unwrap();
    assert!(forget(&m.state, "claude-personal", &["tracker".into()]).is_err());
    assert!(kept_deny_line(&handed("tracker")).contains("forget tracker --force"));
    assert!(!kept_deny_line(&handed("tracker")).contains("/mcp"));
}

#[tokio::test]
async fn drop_takes_the_adopt_lock() {
    let (_f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    m.held_out_of_the_keychain();
    let lock = lock_now(&m.state, "claude-personal").unwrap();
    assert!(drop_held(&m.state, "claude-personal", &["tracker".into()]).is_err());
    assert!(m.held());
    drop(lock);
    assert_eq!(
        drop_held(&m.state, "claude-personal", &["tracker".into()]).unwrap(),
        vec!["tracker".to_owned()]
    );
}

#[tokio::test]
async fn a_keychain_sign_in_near_its_expiry_waits_for_its_refresh() {
    let (f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    let mut v = m.store();
    v["mcpOAuth"]["tracker|0123456789abcdef"]["expiresAt"] =
        json!(crate::util::now_ms() + 10 * 60 * 1000);
    std::fs::write(m.store_path(), v.to_string()).unwrap();
    let r = m.pass_with(keychain_like).await;
    assert!(f.adopts.lock().unwrap().is_empty(), "{r:?}");
    assert!(
        r.kept
            .iter()
            .any(|n| n.why.contains("after its next refresh")),
        "{r:?}"
    );
}

static SESSION_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// None running at the start of the pass, one after (a session started while it moved).
fn starts_meanwhile(_: &Path, _: &Path) -> Vec<String> {
    if SESSION_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
        Vec::new()
    } else {
        vec!["4242 (claude)".into()]
    }
}

#[tokio::test]
async fn a_session_started_during_a_keychain_move_is_told_to_restart() {
    let (_f, url) = fake_fleet().await;
    let mut m = Machine::new(&url);
    m.sessions = starts_meanwhile;
    let r = m.pass_with(keychain_like).await;
    assert_eq!(r.moved.len(), 1, "{r:?}");
    assert!(
        r.kept
            .iter()
            .any(|n| n.why.contains("restart that session")),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_new_sign_in_only_in_the_file_never_supersedes_a_keychain_copy() {
    let (_f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    let kc = m.config.join("keychain.json");
    std::fs::copy(m.store_path(), &kc).unwrap();
    // Held out of the Keychain item (`keychain.json` here) by an older pooltime.
    let keys = vec!["tracker|0123456789abcdef".to_owned()];
    let held = mcp_oauth::hold(&both(&m.config, &m.home)[..1], &keys).unwrap();
    let rt = held[0].cred().and_then(|c| c.refresh_token);
    put_pending(
        &m.state,
        "claude-personal",
        Pending {
            record: AdoptedName {
                name: "tracker".into(),
                url: "https://tracker.example.com/mcp".into(),
                source: "user".into(),
                ..Default::default()
            },
            keys: keys.clone(),
            held,
            sent_key: keys[0].clone(),
            sent_hash: token_hash(rt.as_deref()),
            at_ms: 0,
            stuck: Some("not allowed".into()),
        },
    )
    .unwrap();
    std::fs::write(&kc, json!({"mcpOAuth": {}}).to_string()).unwrap();
    // `.credentials.json` has another refresh token: not a sign-in in the Keychain item.
    let mut v = m.store();
    v["mcpOAuth"]["tracker|0123456789abcdef"]["refreshToken"] = json!("RT-FILE");
    std::fs::write(m.store_path(), v.to_string()).unwrap();
    let stores = both(&m.config, &m.home);
    let item = &load_pending(&m.state, "claude-personal")[0];
    assert!(!superseded(&stores, item));
    // In the Keychain item it does.
    let mut k = m.store();
    k["mcpOAuth"]["tracker|0123456789abcdef"]["refreshToken"] = json!("RT-KEYCHAIN");
    std::fs::write(&kc, k.to_string()).unwrap();
    assert!(superseded(&stores, item));
}

#[tokio::test]
async fn no_pass_runs_on_a_record_of_moved_names_that_cant_be_read() {
    let (f, url) = fake_fleet().await;
    let m = Machine::new(&url);
    crate::fsutil::create_private_dir(&m.state).unwrap();
    std::fs::write(adopted_file(&m.state, "claude-personal"), "{ half").unwrap();
    let r = m.pass_with(keychain_like).await;
    assert!(r.blocked.is_some(), "{r:?}");
    assert!(f.adopts.lock().unwrap().is_empty());
    let r = m.keychain_restore(true, true).await;
    assert!(r.blocked.is_some(), "{r:?}");
}

#[tokio::test]
async fn an_unsettled_hand_over_backs_off_on_its_own_and_settles_with_adopting_off() {
    let (f, url) = fake_fleet().await;
    let mut m = Machine::new(&silent_fleet().await);
    m.pass_with(keychain_like).await;
    assert!(adopted(&m.state, "claude-personal")[0].unsettled);
    // The server can't say (an older one: 404): asked again only after its own wait.
    m.cfg.server = url;
    *f.check.lock().unwrap() = None;
    m.pass_with(keychain_like).await;
    let a = &adopted(&m.state, "claude-personal")[0];
    assert!(a.unsettled && a.checks == 1 && a.next_check_ms > crate::util::now_ms());
    let asked = f.checks.lock().unwrap().len();
    m.pass_with(keychain_like).await;
    assert_eq!(f.checks.lock().unwrap().len(), asked, "not asked again yet");
    assert!(!unsettled_due(&m.state, "claude-personal"));
    // Due again, with adopting off (a restore pass): settled through adopt-check alone.
    let mut a = adopted(&m.state, "claude-personal")[0].clone();
    a.next_check_ms = 0;
    record_name(&m.state, "claude-personal", a).unwrap();
    assert!(unsettled_due(&m.state, "claude-personal"));
    *f.check.lock().unwrap() = Some("adopted-before".into());
    m.keychain_restore(false, false).await;
    assert!(!adopted(&m.state, "claude-personal")[0].unsettled);
    assert!(no_keychain_writes());
}
