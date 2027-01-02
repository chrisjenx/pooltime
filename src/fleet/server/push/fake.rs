//! A fake OAuth token endpoint and FCM on loopback, for tests of the push path (the pattern of
//! `tests/it/fleet_push.rs`). The service account's RSA key is generated per run; none is
//! committed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der};
use aws_lc_rs::rsa::KeySize;
use aws_lc_rs::signature::RsaKeyPair;
use axum::extract::State;
use axum::http::Uri;
use axum::response::IntoResponse;
use base64::Engine;
use serde_json::{json, Value};

use crate::config::PushCfg;
use crate::fleet::server::auth::{FleetAuth, Platform, Principal, Role};

#[derive(Clone)]
pub(crate) struct FakeFcm {
    base: String,
    sent: Arc<Mutex<Vec<Value>>>,
    refused: Refused,
    busy: Arc<AtomicBool>,
}

/// The device tokens a push to is refused (403).
type Refused = Arc<Mutex<Vec<String>>>;

impl FakeFcm {
    /// The `message` of each push received, in order.
    pub(crate) fn messages(&self) -> Vec<Value> {
        self.sent.lock().unwrap().clone()
    }

    /// Refuses pushes to `tokens` from now on, and to no others.
    pub(crate) fn refuse(&self, tokens: &[&str]) {
        *self.refused.lock().unwrap() = tokens.iter().map(|t| t.to_string()).collect();
    }

    /// Answers each push with 429 from now on (`true`), or takes them again.
    pub(crate) fn busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::SeqCst);
    }

    /// The `(event, session)` of each push received.
    pub(crate) fn events(&self) -> Vec<(String, String)> {
        self.messages()
            .iter()
            .map(|m| {
                let d = &m["data"];
                (
                    d["event"].as_str().unwrap_or_default().to_string(),
                    d["session"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    /// Waits until `n` pushes have arrived (or fails after ten seconds).
    pub(crate) async fn wait_for(&self, n: usize) {
        for _ in 0..1000 {
            if self.messages().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("expected {n} pushes, got {:?}", self.events());
    }

    /// A push config pointing at this fake, with its service account written under `dir`.
    pub(crate) fn cfg(&self, dir: &Path) -> PushCfg {
        PushCfg {
            enabled: true,
            service_account: Some(self.service_account(dir)),
            endpoint: self.base.clone(),
            ..PushCfg::default()
        }
    }

    fn service_account(&self, dir: &Path) -> PathBuf {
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
            "token_uri": format!("{}/token", self.base),
        });
        std::fs::write(&path, sa.to_string()).unwrap();
        path
    }
}

/// Registers one device (`live-token`) of view `phone`, so pushes have somewhere to go, with the
/// app's notification settings `prefs` (`None`: an app from before categories).
pub(crate) fn register_phone_with(auth: &FleetAuth, prefs: Option<&super::PushPrefs>) {
    let phone = Principal {
        role: Role::View,
        name: "phone".into(),
    };
    auth.push_register(&phone, "live-token", Platform::Android, prefs)
        .unwrap();
}

/// What the fake's handler shares with its [`FakeFcm`].
type Shared = (Arc<Mutex<Vec<Value>>>, Refused, Arc<AtomicBool>);

async fn handle(
    State((sent, refused, busy)): State<Shared>,
    uri: Uri,
    body: String,
) -> axum::response::Response {
    if uri.path() == "/token" {
        return axum::Json(
            json!({"access_token": "fake-access", "expires_in": 3600, "token_type": "Bearer"}),
        )
        .into_response();
    }
    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let token = v["message"]["token"].as_str().unwrap_or_default();
    if refused.lock().unwrap().iter().any(|t| t == token) {
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    if busy.load(Ordering::SeqCst) {
        let wait = [("retry-after", "1")];
        return (axum::http::StatusCode::TOO_MANY_REQUESTS, wait).into_response();
    }
    sent.lock().unwrap().push(v["message"].clone());
    axum::Json(json!({"name": "projects/demo-project/messages/1"})).into_response()
}

pub(crate) async fn fake_fcm() -> FakeFcm {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let refused = Refused::default();
    let busy = Arc::new(AtomicBool::new(false));
    let app = axum::Router::new().fallback(handle).with_state((
        sent.clone(),
        refused.clone(),
        busy.clone(),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    FakeFcm {
        base,
        sent,
        refused,
        busy,
    }
}
