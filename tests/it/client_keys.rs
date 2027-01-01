//! Client keys: made and removed over the management API, taken by the pool's inference routes
//! and by the fleet server's relay, and nothing else.

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use pooltime::config::FleetCfg;
use pooltime::fleet::server::{self, SavedJoin, SavedTrust};
use pooltime::fleet::tls;
use pooltime::store::journal::{self, AttemptRow, RequestRow};
use pooltime::store::usage_history::{insert_sample, Point, WINDOW_7D};
use serde_json::{json, Value};
use support::fake_anthropic::{FakeAnthropic, Reply, MESSAGES};
use support::{Boot, Booted, Pool};

const MGMT: &str = "mgmt-test-key";

struct Rig {
    pool: Pool,
    srv: Booted,
    fake: FakeAnthropic,
    /// The fleet server's base URL and a client that trusts its certificate.
    relay: String,
    tls: reqwest::Client,
    fleet: tokio::task::JoinHandle<()>,
}

/// A pool with an open or keyed front door, and its fleet server beside it on TLS.
async fn rig(proxy_key: Option<&str>) -> Rig {
    let fake = FakeAnthropic::start().await;
    let pool = Pool::new();
    let fleet_dir = pool.dir.path().join("fleet");
    let hosted = server::Hosted::open(&fleet_dir, &FleetCfg::default()).unwrap();
    let (policy, _) = support::fast_policy();
    let srv = pool
        .boot(Boot {
            fleet: Some(hosted.clone()),
            proxy_key: proxy_key.map(str::to_owned),
            ..Boot::default().provider(Arc::new(pool.provider(&fake, policy)))
        })
        .await;
    hosted.set_pool(
        pooltime::server::router(srv.app.clone()),
        srv.app.mgmt_key.clone(),
        srv.addr.port(),
        None,
        false,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let fleet = tokio::spawn(async move {
        let _ = hosted.serve_on(listener).await;
    });
    let pem = std::fs::read_to_string(fleet_dir.join("tls").join("cert.pem")).unwrap();
    Rig {
        pool,
        srv,
        fake,
        relay: format!("https://127.0.0.1:{port}/fleet/v1/inference"),
        tls: tls::pinned_client(&pem).unwrap(),
        fleet,
    }
}

impl Rig {
    async fn api(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut r = reqwest::Client::new()
            .request(
                method.parse().unwrap(),
                format!("http://{}{path}", self.srv.addr),
            )
            .bearer_auth(MGMT);
        if let Some(b) = body {
            r = r.json(&b);
        }
        let r = r.send().await.unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn add(&self, name: &str) -> String {
        let (s, v) = self
            .api("POST", "/api/v1/keys", Some(json!({ "name": name })))
            .await;
        assert_eq!(s, 200, "{v}");
        v["key"].as_str().unwrap().to_string()
    }

    /// A message to the pool itself, or through the fleet server; the key as `x-api-key` (what
    /// Claude Code does with `ANTHROPIC_API_KEY`) or as a bearer token.
    async fn message(&self, relayed: bool, key: Option<&str>, bearer: bool) -> (u16, String) {
        let base = if relayed {
            self.relay.clone()
        } else {
            format!("http://{}", self.srv.addr)
        };
        let mut r = self
            .tls
            .post(format!("{base}/v1/messages"))
            .header("anthropic-version", "2023-06-01")
            .json(&json!({"model": "claude-sonnet-4-5", "max_tokens": 8,
                          "messages": [{"role": "user", "content": "hi"}]}));
        r = match key {
            Some(k) if bearer => r.bearer_auth(k),
            Some(k) => r.header("x-api-key", k),
            None => r,
        };
        let r = r.send().await.unwrap();
        if key.is_some_and(|k| k.starts_with("ptc_")) {
            assert!(!r.headers().contains_key("x-pool-account"));
        }
        (r.status().as_u16(), r.text().await.unwrap())
    }

    fn replies(&self, n: usize) {
        self.fake.script(
            MESSAGES,
            (0..n)
                .map(|_| {
                    Reply::json(
                        200,
                        &json!({"id": "msg_1", "type": "message", "role": "assistant",
                               "model": "claude", "content": [],
                               "usage": {"input_tokens": 7, "output_tokens": 5}}),
                    )
                })
                .collect(),
        );
    }

    async fn listed(&self) -> Value {
        // Journal rows are written behind the answer: flush them.
        self.pool.store.exec(|_| Ok(())).await.unwrap();
        self.api("GET", "/api/v1/keys", None).await.1
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.fleet.abort();
    }
}

#[tokio::test]
async fn a_client_key_buys_inference_directly_and_over_the_relay_until_removed() {
    let r = rig(Some("pool-proxy-key")).await;
    let key = r.add("ci").await;
    r.replies(4);
    for relayed in [false, true] {
        for bearer in [false, true] {
            let (s, body) = r.message(relayed, Some(&key), bearer).await;
            assert_eq!(s, 200, "relayed {relayed}, bearer {bearer}: {body}");
        }
    }
    // The key never goes upstream: the account's own token does.
    let sent = r.fake.requests_to(MESSAGES);
    assert_eq!(sent.len(), 4);
    assert!(!format!("{sent:?}").contains(&key));

    // Usage, under its own name, once the journal has the rows.
    let mut v = Value::Null;
    for _ in 0..100 {
        v = r.listed().await;
        if v["keys"][0]["last_24h"]["requests"] == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let k = &v["keys"][0];
    assert_eq!(k["name"], "ci");
    assert_eq!(k["client"], "key:ci");
    assert!(k["last_used"].is_string(), "{v}");
    // No account's usage was sampled: the estimate is unknown, not zero.
    let used = json!({"requests": 4, "errors": 0, "tokens": 48, "sessions": 0, "est_subs": null});
    for window in ["last_24h", "last_7d", "last_30d"] {
        assert_eq!(k[window], used, "{window}");
        assert_eq!(v["pool"][window], json!({"est_subs": null}), "{window}");
    }
    assert_eq!(v["pool"]["accounts"], 1);
    assert!(!v.to_string().contains("ptc_"), "listed without the key");

    let (s, _) = r.api("DELETE", "/api/v1/keys/ci", None).await;
    assert_eq!(s, 200);
    for relayed in [false, true] {
        let (s, body) = r.message(relayed, Some(&key), false).await;
        assert_eq!(s, 401);
        assert!(body.contains("authentication_error"), "{body}");
    }
    assert_eq!(r.fake.requests_to(MESSAGES).len(), 4);
    assert_eq!(r.listed().await["keys"], json!([]));
}

/// What a key used, in subscriptions: its account's sampled use, split by weighted tokens.
#[tokio::test]
async fn a_key_reports_its_part_of_the_subscriptions() {
    let r = rig(Some("pool-proxy-key")).await;
    r.add("ci").await;
    r.add("idle").await;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    r.pool
        .store
        .exec(move |c| {
            // The account went from 10% to 50% of its week in the last minutes.
            for (ts, util) in [(now - 120, 0.1), (now - 60, 0.5)] {
                let reset = Some(now + 3 * 86_400);
                insert_sample(c, "work", WINDOW_7D, &Point { ts, util, reset })?;
            }
            // `ci`: two sessions, a quarter of the weight; the rest is somebody else's.
            // It came first: only what was used since the journal's oldest request is split.
            for (id, ts, client, session, input) in [
                ("a", now + 1, Some("key:ci"), "s1", 100),
                ("b", now + 1, Some("key:ci"), "s2", 100),
                ("c", now - 120, None, "s3", 600),
            ] {
                let row = RequestRow {
                    id: id.into(),
                    ts,
                    path: Some(MESSAGES.into()),
                    outcome: "completed".into(),
                    client: client.map(str::to_owned),
                    session_hash: Some(session.into()),
                    input_tokens: Some(input),
                    ..RequestRow::default()
                };
                let attempt = AttemptRow {
                    n: 1,
                    account: "work".into(),
                    provider: "anthropic".into(),
                    outcome: "completed".into(),
                    ..AttemptRow::default()
                };
                journal::insert(c, &row, &[attempt])?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let v = r.listed().await;
    let oldest = time::OffsetDateTime::from_unix_timestamp(now - 120).unwrap();
    let format = &time::format_description::well_known::Rfc3339;
    assert_eq!(v["recorded_since"], oldest.format(format).unwrap());
    for window in ["last_24h", "last_7d", "last_30d"] {
        let (ci, idle) = (&v["keys"][0][window], &v["keys"][1][window]);
        assert_eq!(ci["est_subs"], 0.1, "{window}: {v}");
        assert_eq!(ci["sessions"], 2, "{window}");
        assert_eq!(
            idle["est_subs"], 0.0,
            "{window}: used nothing, which is known"
        );
        assert_eq!(v["pool"][window]["est_subs"], 0.4, "{window}");
    }
}

/// A pool with no proxy key is open on its own port; the relay never is, and a removed client key
/// is refused on both.
#[tokio::test]
async fn an_open_pool_is_not_open_through_the_relay() {
    let r = rig(None).await;
    r.replies(1);
    assert_eq!(r.message(false, None, false).await.0, 200);
    let made_up = format!("ptc_{}", "0".repeat(64));
    for (key, bearer) in [
        (None, false),
        (Some("anything"), false),
        (Some("anything"), true),
        (Some(made_up.as_str()), false),
        (Some(made_up.as_str()), true),
    ] {
        assert_eq!(r.message(true, key, bearer).await.0, 401, "{key:?}");
    }
    assert_eq!(r.message(false, Some(&made_up), false).await.0, 401);
    assert_eq!(r.fake.requests_to(MESSAGES).len(), 1);
}

#[tokio::test]
async fn a_client_key_opens_nothing_but_inference() {
    let r = rig(Some("pool-proxy-key")).await;
    let key = r.add("ci").await;
    let http = &r.tls;
    let pool = format!("http://{}", r.srv.addr);
    for (method, path) in [
        ("GET", "/api/v1/keys"),
        ("POST", "/api/v1/keys"),
        ("DELETE", "/api/v1/keys/ci"),
        ("GET", "/api/v1/requests"),
        ("POST", "/api/v1/accounts"),
    ] {
        let resp = http
            .request(method.parse().unwrap(), format!("{pool}{path}"))
            .bearer_auth(&key)
            .json(&json!({"name": "x"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 401, "{method} {path}");
    }
    let fleet = r.relay.trim_end_matches("/inference");
    for path in ["/snapshot", "/commands", "/pool/api/v1/status"] {
        let resp = http
            .get(format!("{fleet}{path}"))
            .header("x-pooltime-fleet", "1")
            .bearer_auth(&key)
            .send()
            .await
            .unwrap();
        assert!(!resp.status().is_success(), "{path}");
    }
    // Paths beside the inference ones are refused on the relay with a live key too.
    for path in ["/api/v1/keys", "/mcp", "/health", "/v1/%2e%2e/api/v1/keys"] {
        let resp = http
            .get(format!("{}{path}", r.relay))
            .bearer_auth(&key)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403, "{path}");
    }
    let models = http
        .get(format!("{}/v1/models", r.relay))
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap();
    assert_eq!(models.status(), 200);
}

#[tokio::test]
async fn the_api_checks_names_and_who_asks() {
    let r = rig(None).await;
    r.add("ci").await;
    let post = |name: Value| r.api("POST", "/api/v1/keys", Some(json!({ "name": name })));
    assert_eq!(post(json!("ci")).await.0, 409);
    assert_eq!(post(json!("a b")).await.0, 400);
    assert_eq!(post(json!(7)).await.0, 400);
    assert_eq!(r.api("DELETE", "/api/v1/keys/nope", None).await.0, 404);
    let anon = reqwest::get(format!("http://{}/api/v1/keys", r.srv.addr))
        .await
        .unwrap();
    assert_eq!(anon.status(), 401);

    // The address to use is known only when any system trusts the server's certificate.
    assert_eq!(r.listed().await["base_url"], Value::Null);
    let fleet_dir = r.pool.dir.path().join("fleet");
    let join = |trust| SavedJoin {
        url: "https://fleet.example.com/".into(),
        trust,
    };
    join(SavedTrust::Pinned).save(&fleet_dir).unwrap();
    assert_eq!(r.listed().await["base_url"], Value::Null);
    join(SavedTrust::System).save(&fleet_dir).unwrap();
    assert_eq!(
        r.listed().await["base_url"],
        "https://fleet.example.com/fleet/v1/inference"
    );
}

/// An earlier key's requests don't count for a new key of the same name.
#[tokio::test]
async fn a_new_key_of_an_old_name_starts_from_nothing() {
    let r = rig(None).await;
    r.add("ci").await;
    r.pool
        .store
        .exec(|c| {
            for (id, age, outcome) in [("old", 3600, "completed"), ("new", -1, "error")] {
                c.execute(
                    "INSERT INTO journal_requests (id, ts, outcome, client, input_tokens)
                     VALUES (?1, unixepoch() - ?2, ?3, 'key:ci', 10)",
                    (id, age, outcome),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        r.listed().await["keys"][0]["last_7d"],
        json!({"requests": 1, "errors": 1, "tokens": 10, "sessions": 0, "est_subs": null})
    );
    let (_, v) = r
        .api(
            "GET",
            "/api/v1/requests?client=key:ci&errors_only=true",
            None,
        )
        .await;
    assert_eq!(v["requests"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["requests"][0]["client"], "key:ci");
    let (_, v) = r
        .api("GET", "/api/v1/requests?client=key:other", None)
        .await;
    assert_eq!(v["requests"], json!([]));
}

/// An admin view manages the keys through the fleet server (what `pooltime keys` does on a machine
/// that only has a view); a plain view and a machine don't.
#[tokio::test]
async fn an_admin_view_manages_keys_through_the_fleet_server() {
    use pooltime::cli::client::Client;
    use pooltime::fleet::server::auth::{CodeTrust, JoinCode, Role, JOIN_TTL};
    let r = rig(None).await;
    let server = r.relay.trim_end_matches("/fleet/v1/inference");
    let auth = &r.srv.app.fleet.as_ref().unwrap().auth;
    let token = |role, name: &str| {
        let code = auth
            .create_join_code(role, name, JOIN_TTL, server, CodeTrust::Pinned("00"))
            .unwrap();
        auth.redeem(&JoinCode::decode(&code).unwrap().code)
            .unwrap()
            .0
    };
    let admin = Client::via_fleet(server, r.tls.clone(), token(Role::Admin, "me"));
    let made = admin
        .post("/api/v1/keys", json!({"name": "ci"}))
        .await
        .unwrap();
    let key = made["key"].as_str().unwrap().to_string();
    r.replies(1);
    assert_eq!(r.message(true, Some(&key), false).await.0, 200);
    let listed = admin.get("/api/v1/keys").await.unwrap();
    assert_eq!(listed["keys"][0]["name"], "ci");
    for (role, name) in [(Role::View, "tv"), (Role::Machine, "mini")] {
        let other = Client::via_fleet(server, r.tls.clone(), token(role, name));
        assert!(other.get("/api/v1/keys").await.is_err(), "{name}");
        assert!(other.delete("/api/v1/keys/ci").await.is_err(), "{name}");
    }
    // Beside a machine's own token a client key is only passed on, and that token never is.
    r.replies(1);
    let both = r
        .tls
        .post(format!("{}/v1/messages", r.relay))
        .bearer_auth(token(Role::Machine, "mini-2"))
        .header("x-api-key", &key)
        .json(&json!({"model": "claude-sonnet-4-5", "max_tokens": 8,
                      "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(both.status(), 200);
    admin.delete("/api/v1/keys/ci").await.unwrap();
    assert_eq!(r.message(true, Some(&key), false).await.0, 401);
}
