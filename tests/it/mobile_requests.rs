//! What the phone app sends, given to the server's real routes. The app's tests write the
//! requests down (`RequestsTest.kt`); the server has to take each of them, and read all of its
//! body.

use std::time::Duration;

use pooltime::fleet::proto::{
    MachineReport, SessionInfo, SessionState, PROTOCOL_VERSION, VERSION_HEADER,
};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::uploads::UploadSettings;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use crate::fleet_server::{machine, start_in, Fleet};

/// Fields that the server takes whatever they hold, by the end of their route.
const ANY: &[(&str, &str)] = &[
    ("/answer", "shown"),
    ("/setup/approve", "shown"),
    ("/weights", "weight"),
];

#[tokio::test]
async fn the_server_takes_what_the_phone_app_sends() {
    let root = env!("CARGO_MANIFEST_DIR");
    let read = |p: &str| std::fs::read_to_string(format!("{root}/apps/mobile/core/src/{p}"));
    let text = read("commonTest/fixtures/sent/requests.json").unwrap();
    let mut requests: Vec<Value> = serde_json::from_str(&text).unwrap();
    every_request_has_an_example(
        &read("commonMain/kotlin/dev/pooltime/core/net/FleetApi.kt").unwrap(),
        &requests,
    );
    // A session that is on its way elsewhere takes nothing more.
    requests.sort_by_key(|r| r["path"].as_str().unwrap().ends_with("/move"));

    let f = start_in(|dir| Settings {
        command_wait: Duration::from_millis(5),
        uploads: Some(UploadSettings::under(dir.join("uploads"))),
        ..Settings::default()
    })
    .await;
    let view = f.join(Role::Admin, "phone").await;
    for (name, sessions) in [("mini-1", vec![session()]), ("mini-2", vec![])] {
        let token = f.join(Role::Machine, name).await;
        let report = MachineReport {
            capabilities: CAPABILITIES.split(' ').map(String::from).collect(),
            sessions,
            ..machine(name, &["app"], 0)
        };
        assert_eq!(f.report(&token, &report).await.status(), 200);
    }

    let number = regex::Regex::new(r"[?&][a-z_]+=([0-9]+)").unwrap();
    for r in &requests {
        let (method, path) = (r["method"].as_str().unwrap(), r["path"].as_str().unwrap());
        let body = r.get("body");
        // First with each field spoiled: a route that takes that doesn't read the field (or
        // never gets to the body, and then the check below would say nothing).
        let any = |field: &str| {
            ANY.iter()
                .any(|(route, f)| path.ends_with(route) && *f == field)
        };
        for (field, spoiled) in body.map(|b| spoiled(b, &any)).unwrap_or_default() {
            let (status, said) = send(&f, &view, method, path, Some(&spoiled)).await;
            assert!(
                matches!(status, 400 | 422),
                "{method} {path}: the server doesn't read `{field}` ({status} {said})"
            );
        }
        // The same for the numbers in the query; a text takes anything.
        for found in number.captures_iter(path) {
            let value = found.get(1).unwrap().range();
            let mut spoiled = path.to_owned();
            spoiled.replace_range(value, "~");
            let (status, said) = send(&f, &view, method, &spoiled, body).await;
            assert_eq!(status, 400, "{method} {spoiled}: not read ({said})");
        }
        let (status, said) = send(&f, &view, method, path, body).await;
        let unknown = status == 404 && !said.contains("\"error\"");
        assert!(
            !matches!(status, 400 | 405 | 415 | 422 | 426) && !unknown,
            "{method} {path}: the server refuses it ({status} {said})"
        );
    }
}

const CAPABILITIES: &str = "dispatch stop remove pin rename order reply files images peek model \
    transcript transcript_at list_files rewind profiles tunnel tunnel_any_port uploads move \
    home_folder session_model dialog_answers shown_answers reply_after prompt_answers_2";

fn session() -> SessionInfo {
    SessionInfo {
        session_id: "s1".into(),
        job_id: "s1".into(),
        name: "fix login".into(),
        cwd: "/r/app".into(),
        project_dir: "/r/app".into(),
        project: "acme/app".into(),
        state: SessionState::Working,
        ..SessionInfo::default()
    }
}

/// The status and the body; status 0 where the route still waits for the machine, which has then
/// taken the request.
async fn send(
    f: &Fleet,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> (u16, String) {
    let mut req = f
        .client
        .request(
            method.parse().unwrap(),
            format!("{}/fleet/v1{path}", f.base),
        )
        .header(VERSION_HEADER, PROTOCOL_VERSION)
        .bearer_auth(token)
        .timeout(Duration::from_secs(2));
    if let Some(body) = body {
        req = req.json(body);
    }
    match req.send().await {
        Ok(r) => {
            let status = r.status().as_u16();
            // The live streams never end.
            let said = match status {
                200..=299 => String::new(),
                _ => r.text().await.unwrap(),
            };
            (status, said)
        }
        Err(e) if e.is_timeout() => (0, String::new()),
        Err(e) => panic!("{method} {path}: {e}"),
    }
}

/// `body` once for each of its fields, at any depth, with that field holding what it never would.
fn spoiled(body: &Value, any: &dyn Fn(&str) -> bool) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    match body {
        Value::Object(all) => {
            for (k, v) in all {
                let with = |v: Value| {
                    let mut all = all.clone();
                    all.insert(k.clone(), v);
                    Value::Object(all)
                };
                if any(k) {
                    continue;
                }
                let wrong = if v.is_object() {
                    json!("~")
                } else {
                    json!({"~": 0})
                };
                out.push((k.clone(), with(wrong)));
                out.extend(
                    spoiled(v, any)
                        .into_iter()
                        .map(|(f, v)| (format!("{k}.{f}"), with(v))),
                );
            }
        }
        // The first stands for all.
        Value::Array(all) if !all.is_empty() => {
            for (f, v) in spoiled(&all[0], any) {
                let mut all = all.clone();
                all[0] = v;
                out.push((f, Value::Array(all)));
            }
        }
        _ => {}
    }
    out
}

/// Every path that the app's client names is in the example.
fn every_request_has_an_example(client: &str, requests: &[Value]) {
    let named = regex::Regex::new(r#""(/[a-z][^"?]*)"#).unwrap();
    let hole = regex::Regex::new(r"\\\$\\\{.*?\\\}|\\\$[a-z]+").unwrap();
    for path in named.captures_iter(client).map(|c| c[1].to_owned()) {
        // The pool's own API, passed on as it is.
        if path.starts_with("/pool/") {
            continue;
        }
        let pattern = format!(
            "{}(\\?|$)",
            hole.replace_all(&regex::escape(&path), "[^?]*")
        );
        let pattern = regex::Regex::new(&pattern).unwrap();
        assert!(
            requests
                .iter()
                .any(|r| pattern.is_match(r["path"].as_str().unwrap())),
            "FleetApi.kt names {path}, and no request in the example does: add the call to RequestsTest.kt"
        );
    }
}
