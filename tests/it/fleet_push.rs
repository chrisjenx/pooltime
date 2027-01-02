//! Push notifications (`[fleet.push]`) against a fake OAuth token endpoint and a fake FCM, both on
//! loopback. The service account's RSA key is generated per test run; none is committed.

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der};
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::RsaKeyPair;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use base64::Engine;
use pooltime::config::PushCfg;
use pooltime::fleet::proto::SessionState;
use pooltime::fleet::server::auth::{FleetAuth, Platform, Principal, Role};
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use crate::fleet_server::{machine, start};
use crate::support::{eventually, procs};

/// A token FCM calls unregistered.
const DEAD: &str = "dead-device-token";

#[derive(Default)]
struct Seen {
    oauth: Vec<String>,
    /// (path, authorization, body)
    fcm: Vec<(String, String, Value)>,
}

#[derive(Clone)]
pub(crate) struct Fake {
    base: String,
    seen: Arc<Mutex<Seen>>,
}

impl Fake {
    pub(crate) fn fcm(&self) -> Vec<(String, String, Value)> {
        self.seen.lock().unwrap().fcm.clone()
    }
    fn oauth(&self) -> Vec<String> {
        self.seen.lock().unwrap().oauth.clone()
    }
}

async fn handle(
    State(seen): State<Arc<Mutex<Seen>>>,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> axum::response::Response {
    if uri.path() == "/token" {
        seen.lock().unwrap().oauth.push(body);
        return axum::Json(
            json!({"access_token": "fake-access", "expires_in": 3600, "token_type": "Bearer"}),
        )
        .into_response();
    }
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let dead = v["message"]["token"] == DEAD;
    seen.lock()
        .unwrap()
        .fcm
        .push((uri.path().to_string(), auth, v));
    if dead {
        let err = json!({"error": {"code": 404, "message": "Requested entity was not found.",
            "status": "NOT_FOUND", "details": [{"@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
            "errorCode": "UNREGISTERED"}]}});
        return (StatusCode::NOT_FOUND, axum::Json(err)).into_response();
    }
    axum::Json(json!({"name": "projects/demo-project/messages/1"})).into_response()
}

pub(crate) async fn fake() -> Fake {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let app = axum::Router::new()
        .fallback(handle)
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Fake { base, seen }
}

/// A service account JSON (fresh RSA key) whose token endpoint is the fake's.
pub(crate) fn service_account(dir: &std::path::Path, fake: &Fake) -> std::path::PathBuf {
    let kp = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
    let der = AsDer::<Pkcs8V1Der>::as_der(&kp).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
    let pem = format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----\n");
    let path = dir.join("service-account.json");
    let sa = json!({
        "type": "service_account",
        "project_id": "demo-project",
        "private_key": pem,
        "client_email": "push@demo-project.iam.gserviceaccount.com",
        "token_uri": format!("{}/token", fake.base),
    });
    std::fs::write(&path, sa.to_string()).unwrap();
    path
}

pub(crate) fn push_cfg(sa: &std::path::Path, fake: &Fake) -> PushCfg {
    PushCfg {
        enabled: true,
        service_account: Some(sa.to_path_buf()),
        endpoint: fake.base.clone(),
        ..PushCfg::default()
    }
}

const SECRET: &str = "Which database password should I use?";

#[tokio::test]
async fn a_session_that_blocks_pushes_once_to_registered_devices() {
    let fake = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let sa = service_account(dir.path(), &fake);
    let f = start(Settings {
        push: push_cfg(&sa, &fake),
        ..Settings::default()
    })
    .await;
    f.auth.start_push();
    let m = f.join(Role::Machine, "mini-1").await;
    let v = f.join(Role::View, "phone").await;

    // Registration: a view may, a machine may not; bad bodies are 400s.
    let r = f
        .req("GET", "/fleet/v1/push", Some(&v), None)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        r,
        json!({"enabled": true, "events": ["needs_input", "finished"], "android": null, "registered": 0, "devices": 0})
    );
    let reg =
        |token: &'static str, platform: &'static str| json!({"token": token, "platform": platform});
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/register",
            Some(&m),
            Some(reg("live-token", "android")),
        )
        .await;
    assert_eq!(r.status(), 403);
    for bad in [
        reg("", "android"),
        reg("x y", "android"),
        reg("t", "windows"),
        json!({}),
    ] {
        let r = f
            .req("POST", "/fleet/v1/push/register", Some(&v), Some(bad))
            .await;
        assert_eq!(r.status(), 400);
        assert!(r.json::<Value>().await.unwrap()["error"].is_string());
    }
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/register",
            Some(&v),
            Some(reg("live-token", "android")),
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.json::<Value>().await.unwrap(),
        json!({"enabled": true, "prefs": null})
    );
    let r = f
        .req("GET", "/fleet/v1/push", Some(&v), None)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        (r["registered"].clone(), r["devices"].clone()),
        (json!(1), json!(1))
    );
    // Another view (the Slack plugin's internal one, say) registered nothing itself, but sees
    // that a push reaches a device.
    let other = f.join(Role::View, "laptop").await;
    let r = f
        .req("GET", "/fleet/v1/push", Some(&other), None)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        (r["registered"].clone(), r["devices"].clone()),
        (json!(0), json!(1))
    );

    // Baseline: two working sessions. Then one blocks with a question.
    let mut report = machine("mini-1", &["app"], 2);
    assert_eq!(f.report(&m, &report).await.status(), 200);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(fake.fcm().is_empty(), "working sessions are no news");
    report.sessions[0].state = SessionState::Blocked;
    report.sessions[0].needs = Some(SECRET.into());
    report.sessions[0].detail = Some(SECRET.into());
    f.report(&m, &report).await;
    eventually("one push", async || !fake.fcm().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let sent = fake.fcm();
    assert_eq!(sent.len(), 1, "exactly one push for one transition");
    let (path, auth, body) = &sent[0];
    assert_eq!(path, "/v1/projects/demo-project/messages:send");
    assert_eq!(auth, "Bearer fake-access");
    let id = "mini-1-s0";
    assert_eq!(
        body,
        &json!({"message": {
            "token": "live-token",
            "notification": {"title": "pooltime", "body": "A session needs your input"},
            "data": {"event": "needs_input", "session": id, "url": format!("pooltime://session/{id}")},
            "android": {"priority": "high", "collapse_key": id,
                        "notification": {"channel_id": "waiting", "tag": id}},
            "apns": {"headers": {"apns-collapse-id": id},
                     "payload": {"aps": {"sound": "default", "thread-id": id}}},
        }})
    );
    assert!(!body.to_string().contains("password"));
    let oauth = fake.oauth();
    assert_eq!(oauth.len(), 1);
    assert!(oauth[0].starts_with(
        "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion="
    ));

    // A device FCM calls unregistered is forgotten; the live one still gets the next push.
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/register",
            Some(&v),
            Some(reg(DEAD, "ios")),
        )
        .await;
    assert_eq!(r.status(), 200);
    report.sessions[1].state = SessionState::Done;
    f.report(&m, &report).await;
    eventually("two more pushes", async || fake.fcm().len() == 3).await;
    let sent = fake.fcm();
    assert!(sent[1..]
        .iter()
        .all(|(_, _, b)| b["message"]["data"]["event"] == "finished"));
    eventually("the dead token dropped", async || {
        f.auth.auth.push_tokens(None).unwrap().len() == 1
    })
    .await;
    assert_eq!(
        f.auth.auth.push_tokens(None).unwrap()[0].token,
        "live-token"
    );
    assert_eq!(fake.oauth().len(), 1, "the access token is cached");

    // Unregister is idempotent; revoking the view drops what is left.
    for _ in 0..2 {
        let r = f
            .req(
                "POST",
                "/fleet/v1/push/unregister",
                Some(&v),
                Some(json!({"token": DEAD})),
            )
            .await;
        assert_eq!(r.status(), 200);
        assert_eq!(r.json::<Value>().await.unwrap(), json!({"ok": true}));
    }
    f.auth.auth.revoke_roles("phone", Some(Role::View)).unwrap();
    assert!(f.auth.auth.push_tokens(None).unwrap().is_empty());
}

/// A session's second question soon after its first is told of too, at the latest once the pause
/// between two notifications of a session is over.
#[ignore = "shows a fault: what the pause or the cap holds back is not sent later"]
#[tokio::test]
async fn a_second_question_within_the_pause_is_told_once_it_is_over() {
    let fake = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let sa = service_account(dir.path(), &fake);
    let f = start(Settings {
        push: PushCfg {
            min_interval: Duration::from_secs(4),
            ..push_cfg(&sa, &fake)
        },
        ..Settings::default()
    })
    .await;
    f.auth.start_push();
    let m = f.join(Role::Machine, "mini-1").await;
    let v = f.join(Role::View, "phone").await;
    let reg = json!({"token": "live-token", "platform": "android"});
    let r = f
        .req("POST", "/fleet/v1/push/register", Some(&v), Some(reg))
        .await;
    assert_eq!(r.status(), 200);
    let mut report = machine("mini-1", &["app"], 1);
    f.report(&m, &report).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let asks = |needs: &str| (SessionState::Blocked, Some(needs.to_owned()));
    for (state, needs) in [asks("One?"), (SessionState::Working, None), asks("Two?")] {
        report.sessions[0].state = state;
        report.sessions[0].needs = needs;
        f.report(&m, &report).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }
    // The second one waits still, long after the pause.
    for _ in 0..12 {
        f.report(&m, &report).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let sent = fake.fcm().len();
    assert_eq!(sent, 2, "notifications for two questions");
}

#[tokio::test]
async fn a_flag_on_a_working_session_pushes_once_and_never_its_words() {
    let fake = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let sa = service_account(dir.path(), &fake);
    let f = start(Settings {
        push: push_cfg(&sa, &fake),
        ..Settings::default()
    })
    .await;
    f.auth.start_push();
    let m = f.join(Role::Machine, "mini-1").await;
    let v = f.join(Role::View, "phone").await;
    let device = json!({"token": "live-token", "platform": "android"});
    let r = f
        .req("POST", "/fleet/v1/push/register", Some(&v), Some(device))
        .await;
    assert_eq!(r.status(), 200);
    let report = machine("mini-1", &["app"], 1);
    f.report(&m, &report).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;

    let id = "mini-1-s0";
    f.auth.raise_flag(id, "Plug in your iPhone", false).unwrap();
    eventually("one push", async || !fake.fcm().is_empty()).await;
    f.report(&m, &report).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let sent = fake.fcm();
    assert_eq!(sent.len(), 1);
    let body = &sent[0].2;
    let message = &body["message"];
    assert_eq!(message["notification"]["title"], "pooltime");
    assert_eq!(message["notification"]["body"], "A session needs you");
    assert_eq!(
        message["data"],
        json!({"event": "needs_input", "session": id, "url": format!("pooltime://session/{id}")})
    );
    assert!(!body.to_string().contains("iPhone"));
}

#[tokio::test]
async fn push_off_still_stores_tokens_and_serves_android_ids() {
    let f = start(Settings {
        push: PushCfg {
            android: Some(pooltime::config::AndroidPushCfg {
                app_id: "1:123:android:abc".into(),
                api_key: "AIza-example".into(),
                project_id: "my-project".into(),
                sender_id: "123".into(),
            }),
            ..PushCfg::default()
        },
        ..Settings::default()
    })
    .await;
    f.auth.start_push();
    let v = f.join(Role::Admin, "tablet").await;
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/register",
            Some(&v),
            Some(json!({"token": "t-1", "platform": "android"})),
        )
        .await;
    assert_eq!(
        r.json::<Value>().await.unwrap(),
        json!({"enabled": false, "prefs": null})
    );
    let r = f
        .req("GET", "/fleet/v1/push", Some(&v), None)
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(r["enabled"], false);
    assert_eq!(r["registered"], 1);
    assert_eq!(r["android"]["sender_id"], "123");
}

#[tokio::test]
async fn prefs_endpoint_updates_and_validates_minutes() {
    let f = start(Settings::default()).await;
    f.auth.start_push();
    let v = f.join(Role::View, "phone").await;
    let m = f.join(Role::Machine, "mini-1").await;
    let prefs_of = |token: &str| {
        f.auth
            .auth
            .push_tokens(None)
            .unwrap()
            .into_iter()
            .find(|t| t.token == token)
            .unwrap()
            .prefs
    };
    // Registering with prefs stores them (minutes clamped to an offered interval); without, legacy.
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/register",
            Some(&v),
            Some(json!({"token": "new-app", "platform": "android",
                        "prefs": {"finished": false, "reminder_minutes": 7}})),
        )
        .await;
    assert_eq!(r.status(), 200);
    // The answer echoes the settings as stored, so the app knows this server keeps them.
    assert_eq!(
        r.json::<Value>().await.unwrap()["prefs"],
        json!({"needs_input": true, "finished": false, "reminders": true, "reminder_minutes": 10})
    );
    let p = prefs_of("new-app").unwrap();
    assert!(p.needs_input && p.reminders && !p.finished);
    assert_eq!(p.reminder_minutes, 10);
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/register",
            Some(&v),
            Some(json!({"token": "old-app", "platform": "ios"})),
        )
        .await;
    assert_eq!(r.json::<Value>().await.unwrap()["prefs"], Value::Null);
    assert_eq!(prefs_of("old-app"), None);

    // Updating: the new settings, clamped; an old-app device becomes a new-app one.
    let set = |token: &str, prefs: Value| json!({"token": token, "prefs": prefs});
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/prefs",
            Some(&v),
            Some(set(
                "new-app",
                json!({"needs_input": true, "finished": true, "reminders": false, "reminder_minutes": 600}),
            )),
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.json::<Value>().await.unwrap(),
        json!({"prefs": {"needs_input": true, "finished": true, "reminders": false, "reminder_minutes": 60}})
    );
    let p = prefs_of("new-app").unwrap();
    assert!(!p.reminders && p.finished);
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/prefs",
            Some(&v),
            Some(set("old-app", json!({}))),
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(prefs_of("old-app").unwrap().reminder_minutes, 15);

    // Unknown device: 404. Another view's device: 404. A machine: 403. Bad bodies: 400.
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/prefs",
            Some(&v),
            Some(set("nope", json!({}))),
        )
        .await;
    assert_eq!(r.status(), 404);
    let other = f.join(Role::View, "tablet").await;
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/prefs",
            Some(&other),
            Some(set("new-app", json!({}))),
        )
        .await;
    assert_eq!(r.status(), 404);
    let r = f
        .req(
            "POST",
            "/fleet/v1/push/prefs",
            Some(&m),
            Some(set("new-app", json!({}))),
        )
        .await;
    assert_eq!(r.status(), 403);
    for bad in [
        json!({"token": "new-app"}),
        set("", json!({})),
        set("new-app", json!({"reminder_minutes": "soon"})),
    ] {
        let r = f
            .req("POST", "/fleet/v1/push/prefs", Some(&v), Some(bad))
            .await;
        assert_eq!(r.status(), 400);
    }
    assert!(!prefs_of("new-app").unwrap().reminders, "unchanged");
}

#[tokio::test]
async fn push_test_sends_to_every_device_of_a_view() {
    let fake = fake().await;
    let home = tempfile::tempdir().unwrap();
    let sa = service_account(home.path(), &fake);
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            "[fleet.push]\nenabled = true\nservice_account = {:?}\nendpoint = {:?}\n",
            sa.to_str().unwrap(),
            fake.base
        ),
    )
    .unwrap();
    let auth = FleetAuth::open(&home.path().join("fleet").join("fleet.db")).unwrap();
    let phone = Principal {
        role: Role::View,
        name: "phone".into(),
    };
    auth.push_register(&phone, "live-token", Platform::Android, None)
        .unwrap();
    auth.push_register(&phone, DEAD, Platform::Ios, None)
        .unwrap();
    let home_path = home.path().to_path_buf();
    let run = move |args: &'static [&'static str]| {
        let home = home_path.clone();
        tokio::task::spawn_blocking(move || {
            procs::output(
                Command::new(env!("CARGO_BIN_EXE_pooltime"))
                    .env("POOLTIME_HOME", &home)
                    .env("HOME", &home)
                    .args(args),
            )
        })
    };
    let out = run(&["server", "push-test", "phone"]).await.unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert_eq!(stdout.trim(), "sent 1, dropped 1 unregistered token");
    assert!(
        !stdout.contains("token\"") && !stderr.contains("live-token") && !stderr.contains(DEAD)
    );
    let sent = fake.fcm();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].2["message"]["data"], json!({"event": "test"}));
    assert_eq!(
        sent[0].2["message"]["notification"]["body"],
        "pooltime test notification"
    );
    assert_eq!(auth.push_tokens(None).unwrap().len(), 1);

    let out = run(&["server", "push-test", "nobody"]).await.unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no registered devices"), "{stderr}");
}

#[tokio::test]
async fn presence_route_needs_a_view_token_and_flips_owner_active() {
    let f = start(Settings {
        push: PushCfg {
            idle_after: Duration::from_secs(2),
            ..PushCfg::default()
        },
        ..Settings::default()
    })
    .await;
    f.auth.start_push();
    let m = f.join(Role::Machine, "mini-1").await;
    let v = f.join(Role::View, "laptop").await;
    let active = async || {
        let s: Value = f
            .req("GET", "/fleet/v1/sessions", Some(&v), None)
            .await
            .json()
            .await
            .unwrap();
        s.get("owner_active").cloned()
    };
    assert_eq!(active().await, None, "left out while nobody is active");

    let typing = json!({"focused": true, "idle_ms": 0});
    let r = f
        .req("POST", "/fleet/v1/presence", None, Some(typing.clone()))
        .await;
    assert_eq!(r.status(), 401);
    let r = f
        .req("POST", "/fleet/v1/presence", Some(&m), Some(typing.clone()))
        .await;
    assert_eq!(r.status(), 403);
    for bad in [json!({}), json!({"focused": "yes", "idle_ms": 0})] {
        let r = f
            .req("POST", "/fleet/v1/presence", Some(&v), Some(bad))
            .await;
        assert_eq!(r.status(), 400);
    }
    assert_eq!(active().await, None);

    let r = f
        .req("POST", "/fleet/v1/presence", Some(&v), Some(typing.clone()))
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<Value>().await.unwrap(), json!({"ok": true}));
    assert_eq!(active().await, Some(json!(true)));

    // Away for longer than idle_after: no longer active.
    let away = json!({"focused": null, "idle_ms": 600_000});
    let r = f
        .req("POST", "/fleet/v1/presence", Some(&v), Some(away))
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(active().await, None);

    // And with no reports at all, the cool-off runs out on its own.
    f.req("POST", "/fleet/v1/presence", Some(&v), Some(typing))
        .await;
    assert_eq!(active().await, Some(json!(true)));
    eventually("the cool-off ran out", async || active().await.is_none()).await;
}

/// `pooltime agent notify-hook` as the machine whose fleet folder is `home/fleet`, given `input`
/// on a stdin that stays open: its exit code, stdout, stderr and how long it took.
async fn notify_hook(
    home: &std::path::Path,
    input: &str,
) -> (Option<i32>, String, String, Duration) {
    use std::io::Write;
    use std::process::Stdio;
    let mut c = Command::new(env!("CARGO_BIN_EXE_pooltime"));
    c.args(["agent", "notify-hook"])
        .env("POOLTIME_HOME", home)
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let input = input.to_owned();
    tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        let mut child = procs::spawn(&mut c);
        let mut stdin = child.stdin.take().unwrap();
        // It may be gone already (no agent here).
        let _ = stdin.write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        drop(stdin);
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let took = started.elapsed();
        (
            out.status.code(),
            text(&out.stdout),
            text(&out.stderr),
            took,
        )
    })
    .await
    .unwrap()
}

/// What Claude Code gives the hook for a `PushNotification` of session `id`.
fn hook_input(id: &str, message: &str) -> String {
    json!({
        "session_id": id,
        "hook_event_name": "PostToolUse",
        "tool_name": "PushNotification",
        "tool_input": {"message": message, "status": "proactive"},
        "tool_response": {"pushSent": false, "localSent": false, "disabledReason": "user_present"},
    })
    .to_string()
}

/// A fleet that pushes to `fake`, with a phone and `mini-1` (its token) reporting one session.
async fn news_fleet(dir: &std::path::Path, fake: &Fake) -> (crate::fleet_server::Fleet, String) {
    let sa = service_account(dir, fake);
    let f = start(Settings {
        push: push_cfg(&sa, fake),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini-1").await;
    let v = f.join(Role::View, "phone").await;
    let device = json!({"token": "live-token", "platform": "android"});
    let r = f
        .req("POST", "/fleet/v1/push/register", Some(&v), Some(device))
        .await;
    assert_eq!(r.status(), 200);
    let mut report = machine("mini-1", &["app"], 1);
    report.sessions[0].other_ids = vec!["now".into()];
    f.report(&m, &report).await;
    (f, m)
}

/// Joins `home` as machine `mini-1`, as `pooltime agent join` does; its token.
async fn join_agent(f: &crate::fleet_server::Fleet, home: &std::path::Path) -> String {
    let code = f.join_code(Role::Machine, "mini-1");
    let dir = home.join("fleet");
    let (cfg, _) = pooltime::fleet::agent::join(&dir, &code).await.unwrap();
    cfg.token
}

#[tokio::test]
async fn a_machine_can_only_notify_for_its_own_sessions() {
    let fake = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let (f, mine) = news_fleet(dir.path(), &fake).await;
    let other = f.join(Role::Machine, "mini-2").await;
    f.report(&other, &machine("mini-2", &["app"], 1)).await;
    let view = f.join(Role::View, "laptop").await;
    let notify = async |token: Option<&str>, id: &str| {
        let body = json!({"session_id": id, "message": "Build 12 is green"});
        f.req("POST", "/fleet/v1/notify", token, Some(body)).await
    };
    assert_eq!(notify(None, "mini-1-s0").await.status(), 401);
    assert_eq!(notify(Some(&view), "mini-1-s0").await.status(), 403);
    let mut refused = Vec::new();
    for id in ["mini-1-s0", "now", "nobody-s0"] {
        let r = notify(Some(&other), id).await;
        assert_eq!(r.status(), 404, "{id}");
        refused.push(r.text().await.unwrap());
    }
    refused.dedup();
    assert_eq!(
        refused.len(),
        1,
        "another machine's looks like an unknown one"
    );
    let bad = json!({"session_id": "mini-1-s0"});
    let r = f
        .req("POST", "/fleet/v1/notify", Some(&mine), Some(bad))
        .await;
    assert_eq!(r.status(), 400);
    assert!(fake.fcm().is_empty());

    // By another id it goes by.
    let r = notify(Some(&mine), "now").await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.json::<Value>().await.unwrap(),
        json!({"delivered": "sent"})
    );
    let sent = fake.fcm();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].2["message"]["data"]["session"], "mini-1-s0");
    let r = notify(Some(&mine), "mini-1-s0").await;
    assert_eq!(
        r.json::<Value>().await.unwrap(),
        json!({"delivered": "held"})
    );
}

#[tokio::test]
async fn the_hook_hands_the_message_over_and_says_so() {
    let fake = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let (f, _) = news_fleet(dir.path(), &fake).await;
    // Joining again as mini-1 writes its agent.toml.
    let home = tempfile::tempdir().unwrap();
    let token = join_agent(&f, home.path()).await;
    f.report(&token, &machine("mini-1", &["app"], 1)).await;
    for delivered in ["sent", "held"] {
        let (code, out, err, took) =
            notify_hook(home.path(), &hook_input("mini-1-s0", delivered)).await;
        assert_eq!((code, err.as_str()), (Some(0), ""));
        let out: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            out,
            json!({"hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": "pooltime shows this to the user in its views until they have seen it, and it goes to their phone when they are not at one. Ignore \"not sent\".",
            }})
        );
        assert!(
            took < Duration::from_secs(5),
            "it doesn't wait for stdin's end: {took:?}"
        );
    }
    assert_eq!(fake.fcm().len(), 1);
    // Off, and a session the server doesn't know: nothing to say.
    f.auth.tag("mini-1-s0", Some(Default::default())).unwrap();
    for id in ["mini-1-s0", "nobody"] {
        let (code, out, err, _) = notify_hook(home.path(), &hook_input(id, "x")).await;
        assert_eq!(
            (code, out.as_str(), err.as_str()),
            (Some(0), "", ""),
            "{id}"
        );
    }
}

#[tokio::test]
async fn the_hook_prints_nothing_and_exits_0_when_the_server_is_away() {
    let quiet = async |home: &std::path::Path, input: &str, why: &str| {
        let (code, out, err, took) = notify_hook(home, input).await;
        assert_eq!(
            (code, out.as_str(), err.as_str()),
            (Some(0), "", ""),
            "{why}"
        );
        assert!(took < Duration::from_secs(9), "{why}: {took:?}");
    };
    let input = hook_input("mini-1-s0", "Build 12 is green");
    let home = tempfile::tempdir().unwrap();
    quiet(home.path(), &input, "no agent here").await;
    let f = start(Settings::default()).await;
    join_agent(&f, home.path()).await;
    for (bad, why) in [
        ("not json", "bad JSON"),
        ("{}", "no message"),
        (
            r#"{"session_id": "mini-1-s0", "tool_input": "#,
            "a stdin that stops midway",
        ),
    ] {
        quiet(home.path(), bad, why).await;
    }
    // A server that takes the connection and never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let toml = home.path().join("fleet/agent.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    let at = |base: &str| std::fs::write(&toml, text.replace(&f.base, base)).unwrap();
    at(&format!("https://{}", silent.local_addr().unwrap()));
    quiet(home.path(), &input, "a silent server").await;
    at(&format!("https://{}", procs::free_addr()));
    quiet(home.path(), &input, "no server").await;
}

/// The plugin's hook entry for `PushNotification`, run as Claude Code runs it.
#[test]
fn the_plugin_s_hook_is_silent_without_pooltime_on_the_path() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/plugins/pooltime/hooks/hooks.json"
    );
    let hooks: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert!(hooks["hooks"]["SessionStart"][0]["hooks"][0]["command"].is_string());
    let entry = &hooks["hooks"]["PostToolUse"][0];
    assert_eq!(entry["matcher"], "PushNotification");
    let hook = &entry["hooks"][0];
    assert_eq!(
        (&hook["type"], &hook["timeout"]),
        (&json!("command"), &json!(10))
    );
    let dir = tempfile::tempdir().unwrap();
    let run = || {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", hook["command"].as_str().unwrap()])
            .env("PATH", dir.path())
            .stdin(std::process::Stdio::null());
        let out = procs::output(&mut c);
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    };
    assert_eq!(run(), (Some(0), String::new(), String::new()));
    // An older pooltime doesn't know the command: it says so on stderr and exits 2.
    let fake = dir.path().join("pooltime");
    crate::support::scripts::script(
        &fake,
        "#!/bin/sh\necho \"$*\"\necho no such command >&2\nexit 2\n",
    );
    assert_eq!(
        run(),
        (Some(0), "agent notify-hook\n".into(), String::new())
    );
}
