//! Port tunnels through a scratch fleet server on loopback: grants, pairing, and (with a real
//! agent) bytes to a local HTTP and websocket server.

use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pooltime::fleet::proto::{MachineReport, PortInfo};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use pooltime::fleet::tls::{self, Trust};
use pooltime::fleet::tunnel::client::{Dialer, Ws};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use crate::fleet_server::{machine, start, Fleet};

/// The server's certificate in a file, as an agent pins it.
async fn pinned_cert(f: &Fleet, dir: &tempfile::TempDir) -> PathBuf {
    let pem = tls::join_trust(&f.base, &f.fingerprint).await.unwrap();
    let path = dir.path().join("server.pem");
    std::fs::write(&path, pem).unwrap();
    path
}

fn with_ports(mut m: MachineReport, caps: &[&str], ports: &[u16]) -> MachineReport {
    m.capabilities.extend(caps.iter().map(|c| c.to_string()));
    m.sessions[0].ports = ports
        .iter()
        .map(|p| PortInfo {
            port: *p,
            process: "node".into(),
        })
        .collect();
    m
}

async fn grant(f: &Fleet, view: &str, body: Value) -> (u16, Value) {
    let r = f
        .req("POST", "/fleet/v1/tunnels", Some(view), Some(body))
        .await;
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn grant_refuses_unowned_port() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "laptop").await;
    let old = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "phone").await;
    f.report(
        &m,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[5173]),
    )
    .await;
    f.report(
        &old,
        &with_ports(machine("mini", &["app"], 1), &[], &[5173]),
    )
    .await;

    let (status, body) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
    assert_eq!(status, 200, "{body}");
    let id = body["id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    assert_eq!(body["expires_in"], 30);

    let (status, body) = grant(&f, &v, json!({"machine": "laptop", "port": 5432})).await;
    assert_eq!(status, 403, "{body}");
    assert!(body["error"].as_str().unwrap().contains("5432"), "{body}");
    // A machine whose agent doesn't open tunnels, and one that isn't there.
    let (status, _) = grant(&f, &v, json!({"machine": "mini", "port": 5173})).await;
    assert_eq!(status, 409);
    let (status, _) = grant(&f, &v, json!({"machine": "nowhere", "port": 5173})).await;
    assert_eq!(status, 404);
    // Only views ask for tunnels.
    let r = f
        .req(
            "POST",
            "/fleet/v1/tunnels",
            Some(&m),
            Some(json!({"machine": "laptop", "port": 5173})),
        )
        .await;
    assert_eq!(r.status(), 403);
    // The snapshot says this server pairs tunnels.
    let snap: Value = f
        .req("GET", "/fleet/v1/sessions", Some(&v), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(snap["server_capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("tunnel")));
    assert_eq!(snap["sessions"][0]["ports"][0]["port"], 5173);
}

#[tokio::test]
async fn grant_refuses_any_port_without_capability() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(
        &m,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[]),
    )
    .await;
    let any = json!({"machine": "laptop", "port": 6379, "any_port": true});
    let (status, body) = grant(&f, &v, any.clone()).await;
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("any_port"),
        "{body}"
    );
    f.report(
        &m,
        &with_ports(
            machine("laptop", &["app"], 1),
            &["tunnel", "tunnel_any_port"],
            &[],
        ),
    )
    .await;
    let (status, body) = grant(&f, &v, any).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn limits_return_429_over_http() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(
        &m,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[5173]),
    )
    .await;
    for _ in 0..32 {
        let (status, _) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
        assert_eq!(status, 200);
    }
    let (status, body) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
    assert_eq!(status, 429, "{body}");
}

async fn next_data(ws: &mut Ws) -> Message {
    loop {
        match tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("a frame in time")
        {
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(m)) => return m,
            other => panic!("websocket ended: {other:?}"),
        }
    }
}

#[tokio::test]
async fn agent_side_needs_that_machines_token() {
    let f = start(Settings::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let cert = pinned_cert(&f, &dir).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let mini = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "phone").await;
    f.report(
        &laptop,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[5173]),
    )
    .await;
    f.report(
        &mini,
        &with_ports(machine("mini", &["app"], 1), &["tunnel"], &[]),
    )
    .await;
    let (_, body) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
    let id = body["id"].as_str().unwrap().to_owned();
    let dial = |token: &str| Dialer::new(&f.base, Trust::Pinned, &cert, token).unwrap();

    // The agent can't come before the view.
    let early = dial(&laptop)
        .dial(&format!("/fleet/v1/tunnels/{id}/agent"))
        .await
        .err()
        .unwrap();
    assert!(early.to_string().contains("404"), "{early}");

    let mut view = dial(&v)
        .dial(&format!("/fleet/v1/tunnels/{id}/view"))
        .await
        .unwrap();
    // The machine is asked to open it.
    let polled: Value = f
        .req("GET", "/fleet/v1/commands?wait=5", Some(&laptop), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(polled[0]["command"]["kind"], "open_tunnel");
    assert_eq!(polled[0]["command"]["id"], id.as_str());
    assert_eq!(polled[0]["command"]["port"], 5173);

    for (token, status) in [(&mini, "403"), (&v, "403")] {
        let e = dial(token)
            .dial(&format!("/fleet/v1/tunnels/{id}/agent"))
            .await
            .err()
            .unwrap();
        assert!(e.to_string().contains(status), "{e}");
    }
    let mut agent = dial(&laptop)
        .dial(&format!("/fleet/v1/tunnels/{id}/agent"))
        .await
        .unwrap();
    view.send(Message::Binary(b"GET / HTTP/1.1\r\n\r\n".to_vec().into()))
        .await
        .unwrap();
    assert_eq!(
        next_data(&mut agent).await,
        Message::Binary(b"GET / HTTP/1.1\r\n\r\n".to_vec().into())
    );
    agent
        .send(Message::Binary(b"HTTP/1.1 200 OK\r\n".to_vec().into()))
        .await
        .unwrap();
    assert_eq!(
        next_data(&mut view).await,
        Message::Binary(b"HTTP/1.1 200 OK\r\n".to_vec().into())
    );
    // The id is used up.
    let again = dial(&v)
        .dial(&format!("/fleet/v1/tunnels/{id}/view"))
        .await
        .err()
        .unwrap();
    assert!(again.to_string().contains("404"), "{again}");
    // The agent closing closes the view, and the tunnel is forgotten.
    agent.close(None).await.unwrap();
    assert!(matches!(next_data(&mut view).await, Message::Close(_)));
    crate::support::eventually("tunnel forgotten", || async { f.auth.tunnel_count() == 0 }).await;
}

#[tokio::test]
async fn an_agent_refusal_closes_the_view_with_its_message() {
    let f = start(Settings::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let cert = pinned_cert(&f, &dir).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(
        &laptop,
        &with_ports(machine("laptop", &["app"], 1), &["tunnel"], &[5173]),
    )
    .await;
    let (_, body) = grant(&f, &v, json!({"machine": "laptop", "port": 5173})).await;
    let id = body["id"].as_str().unwrap().to_owned();
    let mut view = Dialer::new(&f.base, Trust::Pinned, &cert, &v)
        .unwrap()
        .dial(&format!("/fleet/v1/tunnels/{id}/view"))
        .await
        .unwrap();
    let polled: Value = f
        .req("GET", "/fleet/v1/commands?wait=5", Some(&laptop), None)
        .await
        .json()
        .await
        .unwrap();
    let cid = polled[0]["id"].as_str().unwrap();
    let r = f
        .req(
            "POST",
            &format!("/fleet/v1/commands/{cid}/result"),
            Some(&laptop),
            Some(json!({"ok": false, "error": "nothing is listening on 5173 on laptop"})),
        )
        .await;
    assert_eq!(r.status(), 204);
    match next_data(&mut view).await {
        Message::Close(Some(frame)) => {
            assert_eq!(
                frame.reason.as_str(),
                "nothing is listening on 5173 on laptop"
            )
        }
        m => panic!("expected a close, got {m:?}"),
    }
}
