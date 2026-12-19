//! Attach streams through a scratch fleet server on loopback: grants and refusals, and the
//! pairing of a view's websocket with an agent's.

use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use pooltime::fleet::tls::{self, Trust};
use pooltime::fleet::tunnel::client::Dialer;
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

fn with_caps(caps: &[&str]) -> pooltime::fleet::proto::MachineReport {
    let mut m = machine("laptop", &["app"], 1);
    m.capabilities.extend(caps.iter().map(|c| c.to_string()));
    m
}

async fn grant(f: &Fleet, token: &str, machine: &str) -> (u16, Value) {
    let r = f
        .req(
            "POST",
            "/fleet/v1/attach",
            Some(token),
            Some(json!({ "machine": machine })),
        )
        .await;
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

async fn next_data<S, E>(ws: &mut S) -> Message
where
    S: futures_util::Stream<Item = Result<Message, E>> + Unpin,
    E: std::fmt::Debug,
{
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
async fn attach_grant_refusals() {
    let f = start(Settings::default()).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let old = f.join(Role::Machine, "mini-1").await;
    let v = f.join(Role::View, "phone").await;
    f.report(&laptop, &with_caps(&["attach"])).await;
    f.report(&old, &machine("mini-1", &["app"], 1)).await;

    let (status, body) = grant(&f, &v, "laptop").await;
    assert_eq!(status, 200, "{body}");
    let id = body["id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(body["expires_in"], 30);

    // Unknown, and an agent that doesn't open sessions.
    let (status, _) = grant(&f, &v, "nowhere").await;
    assert_eq!(status, 404);
    let (status, body) = grant(&f, &v, "mini-1").await;
    assert_eq!(status, 409, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("does not open sessions"),
        "{body}"
    );
    // Only a joined view's token: not a machine's, not the daemon's own.
    let (status, _) = grant(&f, &laptop, "laptop").await;
    assert_eq!(status, 403);
    let plugins = f
        .auth
        .auth
        .issue_internal("plugins:daemon", Role::View)
        .unwrap();
    let (status, body) = grant(&f, &plugins, "laptop").await;
    assert_eq!(status, 403, "{body}");
}

#[tokio::test]
async fn attach_pairs_view_and_agent() {
    let f = start(Settings::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let cert = pinned_cert(&f, &dir).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(&laptop, &with_caps(&["attach"])).await;
    let (_, body) = grant(&f, &v, "laptop").await;
    let id = body["id"].as_str().unwrap().to_owned();
    let dial = |token: &str| Dialer::new(&f.base, Trust::Pinned, &cert, token).unwrap();

    // The agent can't come before the view.
    let early = dial(&laptop)
        .dial(&format!("/fleet/v1/attach/{id}/agent"))
        .await
        .err()
        .unwrap();
    assert!(early.to_string().contains("404"), "{early}");

    let mut view = dial(&v)
        .dial(&format!("/fleet/v1/attach/{id}/view"))
        .await
        .unwrap();
    let polled: Value = f
        .req("GET", "/fleet/v1/commands?wait=5", Some(&laptop), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(polled[0]["command"]["kind"], "open_attach");
    assert_eq!(polled[0]["command"]["id"], id.as_str());

    let mut agent = dial(&laptop)
        .dial(&format!("/fleet/v1/attach/{id}/agent"))
        .await
        .unwrap();
    let start_frame = r#"{"t":"start","session":"s","cols":80,"rows":24,"term":"xterm"}"#;
    view.send(Message::Text(start_frame.into())).await.unwrap();
    assert_eq!(
        next_data(&mut agent).await,
        Message::Text(start_frame.into())
    );
    view.send(Message::Binary(b"\x1b[A".to_vec().into()))
        .await
        .unwrap();
    assert_eq!(
        next_data(&mut agent).await,
        Message::Binary(b"\x1b[A".to_vec().into())
    );
    let exit = r#"{"t":"exit","code":0}"#;
    agent.send(Message::Text(exit.into())).await.unwrap();
    assert_eq!(next_data(&mut view).await, Message::Text(exit.into()));
    agent
        .send(Message::Binary(b"\x1b[2Jhello".to_vec().into()))
        .await
        .unwrap();
    assert_eq!(
        next_data(&mut view).await,
        Message::Binary(b"\x1b[2Jhello".to_vec().into())
    );
    // The id is used up, and closing the agent closes the view and frees the place.
    let again = dial(&v)
        .dial(&format!("/fleet/v1/attach/{id}/view"))
        .await
        .err()
        .unwrap();
    assert!(again.to_string().contains("404"), "{again}");
    agent.close(None).await.unwrap();
    assert!(matches!(next_data(&mut view).await, Message::Close(_)));
    crate::support::eventually("attach forgotten", || async { f.auth.tunnel_count() == 0 }).await;
}

#[tokio::test]
async fn an_attach_grant_is_not_good_for_the_tunnel_routes() {
    let f = start(Settings::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let cert = pinned_cert(&f, &dir).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(&laptop, &with_caps(&["attach"])).await;
    let (_, body) = grant(&f, &v, "laptop").await;
    let id = body["id"].as_str().unwrap().to_owned();
    let dial = Dialer::new(&f.base, Trust::Pinned, &cert, &v).unwrap();
    let wrong = dial
        .dial(&format!("/fleet/v1/tunnels/{id}/view"))
        .await
        .err()
        .unwrap();
    assert!(wrong.to_string().contains("404"), "{wrong}");
    // Spent either way.
    let right = dial
        .dial(&format!("/fleet/v1/attach/{id}/view"))
        .await
        .err()
        .unwrap();
    assert!(right.to_string().contains("404"), "{right}");
    assert_eq!(f.auth.tunnel_count(), 0);
}

#[tokio::test]
async fn attach_grant_refuses_an_offline_machine() {
    let f = start(Settings {
        stale_after: Duration::from_millis(300),
        ..Settings::default()
    })
    .await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let v = f.join(Role::View, "phone").await;
    f.report(&laptop, &with_caps(&["attach"])).await;
    assert_eq!(grant(&f, &v, "laptop").await.0, 200);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let (status, body) = grant(&f, &v, "laptop").await;
    assert_eq!(status, 409, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("offline"),
        "{body}"
    );
}
