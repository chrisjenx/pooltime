use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::Router;
use serde_json::{json, Value};

use super::*;
use crate::fleet::agent::inference::{bind, relay_url};
use crate::fleet::server::InFlight;

const TOKEN: &str = "ptf_machine_token";
const FLEET: &str = "/fleet/v1/fleet-mcp/claude";

/// What a stand-in server answers next (its last answer stays) and the requests it got.
#[derive(Clone, Default)]
struct Server {
    answers: Arc<Mutex<Vec<(u16, &'static str)>>>,
    got: Arc<Mutex<Vec<(String, HeaderMap)>>>,
    /// More headers on every answer.
    extra: Vec<(&'static str, &'static str)>,
}

impl Server {
    fn answering(answers: &[(u16, &'static str)]) -> Server {
        Server {
            answers: Arc::new(Mutex::new(answers.to_vec())),
            got: Arc::default(),
            extra: Vec::new(),
        }
    }

    fn with(mut self, name: &'static str, value: &'static str) -> Server {
        self.extra.push((name, value));
        self
    }

    fn count(&self) -> usize {
        self.got.lock().unwrap().len()
    }

    async fn listen(&self, l: tokio::net::TcpListener) {
        let app = Router::new().fallback(answer).with_state(self.clone());
        tokio::spawn(async move { axum::serve(l, app).await });
    }

    async fn start(&self) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        self.listen(l).await;
        url
    }
}

async fn answer(State(s): State<Server>, req: Request) -> Response {
    let uri = req.uri().to_string();
    s.got.lock().unwrap().push((uri, req.headers().clone()));
    let (status, kind) = {
        let mut a = s.answers.lock().unwrap();
        match a.len() {
            0 | 1 => a.first().copied().unwrap_or((200, "application/json")),
            _ => a.remove(0),
        }
    };
    let status = StatusCode::from_u16(status).unwrap();
    if kind == "text/event-stream" {
        let open = futures_util::stream::pending::<Result<bytes::Bytes, std::io::Error>>();
        return (
            status,
            [(header::CONTENT_TYPE, kind)],
            Body::from_stream(open),
        )
            .into_response();
    }
    let mut r = (status, [(header::CONTENT_TYPE, kind)], r#"{"said":"this"}"#).into_response();
    for (k, v) in &s.extra {
        r.headers_mut().insert(*k, HeaderValue::from_static(v));
    }
    r
}

const OK: (u16, &str) = (200, "application/json");
/// As a reverse proxy answers by itself.
const LIMITED: (u16, &str) = (429, "text/plain");
const NO_BACKEND: (u16, &str) = (502, "text/plain");

/// The key of every relay here but in the tests about keys.
const KEY: &str = "ptl_test";

async fn relay_to(server: &str, hold: Duration, in_flight: InFlight) -> String {
    let mut relay = Relay::with_client(reqwest::Client::new(), server, TOKEN).counted_in(in_flight);
    relay.mcp_hold = hold;
    let l = bind(0).await.unwrap();
    let url = relay_url(l.local_addr().unwrap().port());
    let key = relay.mcp_key.now.clone();
    *key.lock().unwrap() = KEY.into();
    tokio::spawn(relay.serve_as_is(l));
    url
}

/// Long enough for every retry a test needs, however busy the machine.
const LONG: Duration = Duration::from_secs(60);

fn post(relay: &str, path: &str, method: &str) -> reqwest::RequestBuilder {
    reqwest::Client::new()
        .post(format!("{relay}{path}"))
        .bearer_auth(KEY)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method}))
}

#[tokio::test]
async fn a_429_while_connecting_is_waited_out_and_never_seen() {
    let server = Server::answering(&[LIMITED, LIMITED, OK]);
    let relay = relay_to(&server.start().await, LONG, InFlight::default()).await;
    let r = post(&relay, FLEET, "initialize")
        .header("mcp-session-id", "s-1")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<Value>().await.unwrap(), json!({"said": "this"}));
    let got = server.got.lock().unwrap();
    assert_eq!(got.len(), 3);
    for (uri, h) in got.iter() {
        assert_eq!(uri, FLEET);
        assert_eq!(h[header::AUTHORIZATION], format!("Bearer {TOKEN}"));
        assert_eq!(h["mcp-session-id"], "s-1");
        assert!(!format!("{h:?}").contains(KEY));
    }
}

/// A 429 makes Claude Code give a server up for the session's whole life; a 503 doesn't.
#[tokio::test]
async fn a_limit_that_lasts_is_a_503_while_connecting_and_told_to_a_call() {
    let server = Server::answering(&[LIMITED]);
    let hold = Duration::from_millis(500);
    let relay = relay_to(&server.start().await, hold, InFlight::default()).await;
    let r = post(&relay, FLEET, "initialize").send().await.unwrap();
    assert_eq!(r.status(), 503);
    let said = r.json::<Value>().await.unwrap();
    assert!(
        said["error"]
            .as_str()
            .unwrap()
            .contains("too many requests"),
        "{said}"
    );
    let r = post(&relay, FLEET, "tools/call").send().await.unwrap();
    assert_eq!(r.status(), 429);
}

#[tokio::test]
async fn a_server_that_restarts_is_waited_for() {
    // Nothing listens at first.
    let port = crate::test_ports::reserve();
    let at = format!("http://127.0.0.1:{port}");
    let relay = relay_to(&at, LONG, InFlight::default()).await;
    let server = Server::answering(&[NO_BACKEND, OK]);
    let call = tokio::spawn(post(&relay, FLEET, "tools/list").send());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!call.is_finished(), "held while nothing listens");
    let l = tokio::net::TcpListener::bind(("127.0.0.1", port)).await;
    server.listen(l.unwrap()).await;
    assert_eq!(call.await.unwrap().unwrap().status(), 200);
    assert_eq!(server.count(), 2, "the proxy's own 502 was held too");
}

#[tokio::test]
async fn a_tool_call_that_may_have_run_is_not_sent_again() {
    let server = Server::answering(&[NO_BACKEND, OK]);
    let relay = relay_to(&server.start().await, LONG, InFlight::default()).await;
    let r = post(&relay, FLEET, "tools/call").send().await.unwrap();
    assert_eq!(r.status(), 502);
    assert_eq!(server.count(), 1);

    // What a limit refused didn't run.
    let server = Server::answering(&[LIMITED, OK]);
    let relay = relay_to(&server.start().await, LONG, InFlight::default()).await;
    let r = post(&relay, FLEET, "tools/call").send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(server.count(), 2);
}

/// The servers behind the broker answer for themselves: a 5xx in JSON isn't the proxy's.
#[tokio::test]
async fn a_tool_servers_own_error_comes_back_as_it_is() {
    let server = Server::answering(&[(503, "application/json"), OK]);
    let relay = relay_to(&server.start().await, LONG, InFlight::default()).await;
    let r = post(&relay, "/fleet/v1/mcp/claude/linear", "initialize")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn only_this_machines_sessions_get_through() {
    let server = Server::answering(&[OK]);
    let relay = relay_to(&server.start().await, LONG, InFlight::default()).await;
    let plain = reqwest::Client::new().post(format!("{relay}{FLEET}"));
    let of = |k: &str| plain.try_clone().unwrap().bearer_auth(k);
    for r in [
        plain.try_clone().unwrap(),
        of("wrong"),
        // The relay has no use for the token itself: nobody should send it here.
        of(TOKEN),
        of("ptl_another"),
    ] {
        assert_eq!(r.send().await.unwrap().status(), 401);
    }
    // A web page.
    let page = of(KEY).header(header::ORIGIN, "https://example.com");
    assert_eq!(page.send().await.unwrap().status(), 403);
    assert_eq!(server.count(), 0);
}

/// A session reads the new one; the old one is refused.
#[tokio::test]
async fn the_key_is_a_new_one_each_time_the_relay_listens() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    assert!(local_key(d.path()).is_err(), "none before it listens");
    let server = Server::answering(&[OK]);
    let mut relay = Relay::with_client(reqwest::Client::new(), &server.start().await, TOKEN);
    relay.mcp_key = Key::new(Some(d.path()));
    let mut seen = Vec::new();
    for _ in 0..2 {
        let l = bind(0).await.unwrap();
        let url = relay_url(l.local_addr().unwrap().port());
        let task = tokio::spawn(relay.clone().serve(l));
        let ask = |key: String| {
            reqwest::Client::new()
                .post(format!("{url}{FLEET}"))
                .bearer_auth(key)
                .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
                .send()
        };
        // Answered once it serves, so the key is there.
        assert_eq!(ask("wrong".into()).await.unwrap().status(), 401);
        let key = local_key(d.path()).unwrap();
        assert!(!key.contains(TOKEN));
        assert_eq!(ask(key.clone()).await.unwrap().status(), 200);
        for old in &seen {
            assert_eq!(ask(String::clone(old)).await.unwrap().status(), 401);
        }
        seen.push(key);
        task.abort();
    }
    assert_ne!(seen[0], seen[1]);
    let mode = std::fs::metadata(d.path().join(KEY_FILE)).unwrap();
    assert_eq!(mode.permissions().mode() & 0o777, 0o600);
}

/// Another user of the machine who got hold of the key has no use for it.
#[tokio::test]
async fn another_users_program_is_refused_even_with_the_key() {
    let server = Server::answering(&[OK]);
    let mut relay = Relay::with_client(reqwest::Client::new(), &server.start().await, TOKEN);
    relay.mcp_caller = |_, _| false;
    *relay.mcp_key.now.lock().unwrap() = KEY.into();
    let l = bind(0).await.unwrap();
    let url = relay_url(l.local_addr().unwrap().port());
    tokio::spawn(relay.serve_as_is(l));
    for method in ["initialize", "tools/call"] {
        let r = post(&url, FLEET, method).send().await.unwrap();
        assert_eq!(r.status(), 503);
    }
    assert_eq!(server.count(), 0);
}

/// Sessions read the key from the file, so the relay takes the one they can read until a new one
/// is written.
#[tokio::test]
async fn a_key_that_cant_be_written_is_not_taken_and_tried_again() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("fleet");
    std::fs::create_dir(&dir).unwrap();
    let key = Key::new(Some(&dir));
    assert!(key.renew());
    let first = local_key(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, "in the way").unwrap();
    assert!(!key.renew());
    assert!(key.is(&first));
    let again = key.clone();
    let task = tokio::spawn(async move { again.renew_every(Duration::from_millis(5)).await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!task.is_finished());
    std::fs::remove_file(&dir).unwrap();
    std::fs::create_dir(&dir).unwrap();
    task.await.unwrap();
    assert!(!key.is(&first));
    assert!(key.is(&local_key(&dir).unwrap()));
}

/// An agent about to restart waits for calls under way, not for the streams sessions keep open.
#[tokio::test]
async fn an_open_stream_does_not_hold_a_restart_up_but_a_call_does() {
    let server = Server::answering(&[(200, "text/event-stream")]);
    let in_flight = InFlight::default();
    let relay = relay_to(&server.start().await, LONG, in_flight.clone()).await;
    let stream = reqwest::Client::new()
        .get(format!("{relay}{FLEET}"))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), 200);
    assert_eq!(in_flight.count(), 0);
    let call = post(&relay, FLEET, "tools/call").send().await.unwrap();
    assert_eq!(call.status(), 200);
    assert_eq!(in_flight.count(), 1);
}

/// An agent that waits to restart (up to 5 minutes) still connects the sessions that start.
#[tokio::test]
async fn a_restart_that_waits_keeps_no_session_from_connecting() {
    let server = Server::answering(&[OK]);
    let in_flight = InFlight::default();
    in_flight.close();
    let relay = relay_to(&server.start().await, LONG, in_flight).await;
    for method in ["initialize", "tools/list", "tools/call"] {
        let sent = post(&relay, FLEET, method).send();
        let r = tokio::time::timeout(LONG, sent).await.expect(method);
        assert_eq!(r.unwrap().status(), 200, "{method}");
    }
}

#[tokio::test]
async fn a_long_retry_after_is_held_to_the_end_and_tried_once_more() {
    let server = Server::answering(&[LIMITED, OK]).with("retry-after", "600");
    let hold = Duration::from_millis(500);
    let relay = relay_to(&server.start().await, hold, InFlight::default()).await;
    let r = post(&relay, FLEET, "initialize").send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(server.count(), 2);

    // A call is told at once: its session decides.
    let server = Server::answering(&[LIMITED, OK]).with("retry-after", "600");
    let relay = relay_to(&server.start().await, LONG, InFlight::default()).await;
    let r = post(&relay, FLEET, "tools/call").send().await.unwrap();
    assert_eq!(r.status(), 429);
    assert_eq!(r.headers()["retry-after"], "600");
}

/// A tool server's own error page is its answer, not the proxy's.
#[tokio::test]
async fn an_error_page_the_broker_passed_on_is_not_held() {
    let server = Server::answering(&[(503, "text/html"), OK]).with(MCP_UPSTREAM_HEADER, "1");
    let relay = relay_to(&server.start().await, LONG, InFlight::default()).await;
    let r = post(&relay, "/fleet/v1/mcp/claude/linear", "initialize")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    assert_eq!(server.count(), 1);
}

#[test]
fn only_the_mcp_endpoints_are_relayed() {
    for yes in [
        "/fleet/v1/pool-mcp",
        "/fleet/v1/fleet-mcp/claude-personal",
        "/fleet/v1/mcp/claude/linear",
        "/fleet/v1/mcp/claude/linear/repo/git__github.com__me__app",
        "/fleet/v1/mcp/claude/linear/repo/path__a%25b",
    ] {
        assert!(relayed(yes), "{yes}");
    }
    for no in [
        "/fleet/v1/pool-mcp/x",
        "/fleet/v1/fleet-mcp/",
        "/fleet/v1/fleet-mcp/a/b",
        "/fleet/v1/fleet-mcp/..",
        "/fleet/v1/fleet-mcp/%2e%2e",
        "/fleet/v1/fleet-mcp/a%2fb",
        "/fleet/v1/mcp/claude",
        "/fleet/v1/mcp/claude/linear/other/x",
        "/fleet/v1/mcp/claude/../x",
        "/fleet/v1/mcp-broker",
        "/fleet/v1/machines",
        "/fleet/v1/secrets/login",
        "/v1/messages",
    ] {
        assert!(!relayed(no), "{no}");
    }
}
