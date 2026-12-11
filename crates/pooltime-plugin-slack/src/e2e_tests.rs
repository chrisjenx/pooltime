//! End to end: the plugin's `run` against a fake pooltime host (an SDK `Peer` over an in-memory
//! pipe) and a fake Slack (Web API on 127.0.0.1 plus a Socket Mode websocket on ws://127.0.0.1).
//! Nothing leaves the machine.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pooltime_plugin::{
    codes, events, methods, Event, Inbound, InitializeResult, OpenQuestion, Peek, Peer, Plugin,
    Question, QuestionOption, RpcError, Session,
};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::slack::api::fake::{serve, Fake};

const OWNER: &str = "U0123456789";

struct Harness {
    host: Peer,
    slack: Fake,
    order: Arc<Mutex<Vec<String>>>,
    replies: Arc<Mutex<Vec<(String, String)>>>,
    peeks: Arc<Mutex<HashMap<String, Peek>>>,
    kv: Arc<Mutex<HashMap<String, Value>>>,
    frames: mpsc::UnboundedSender<String>,
    acks: Arc<Mutex<Vec<String>>>,
    plugin: tokio::task::JoinHandle<anyhow::Result<()>>,
}

fn session(sid: &str, state: &str) -> Session {
    Session {
        session_id: sid.into(),
        job_id: format!("job-{sid}"),
        machine: "mini-1".into(),
        name: format!("Job {sid}"),
        cwd: "/Users/me/git/app".into(),
        project: "acme/app".into(),
        state: state.into(),
        needs: Some("Pick one".into()),
        ..Session::default()
    }
}

fn question(sid: &str, qs: Vec<Question>) -> Peek {
    Peek {
        session_id: sid.into(),
        machine: "mini-1".into(),
        question: Some(OpenQuestion {
            tool_use_id: "tu1".into(),
            questions: qs,
        }),
        said: vec!["Here are the options.".into()],
        transcript: true,
        ..Peek::default()
    }
}

fn q(text: &str, labels: &[&str]) -> Question {
    Question {
        question: text.into(),
        header: Some("H".into()),
        multi_select: false,
        options: labels
            .iter()
            .map(|l| QuestionOption {
                label: l.to_string(),
                description: None,
            })
            .collect(),
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn start() -> Harness {
    let slack = Fake::default();
    let order = slack.order.clone();
    let base = serve(slack.clone()).await;

    // Socket Mode: one websocket; the test pushes frames, acks are collected.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!("ws://{}/link", l.local_addr().unwrap());
    let (frames, mut frames_rx) = mpsc::unbounded_channel::<String>();
    let acks = Arc::new(Mutex::new(Vec::new()));
    let acks2 = acks.clone();
    tokio::spawn(async move {
        let (sock, _) = l.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(sock).await.unwrap();
        let (mut tx, mut rx) = ws.split();
        tx.send(Message::Text(json!({"type": "hello"}).to_string().into()))
            .await
            .unwrap();
        loop {
            tokio::select! {
                f = frames_rx.recv() => match f {
                    Some(f) => tx.send(Message::Text(f.into())).await.unwrap(),
                    None => break,
                },
                m = rx.next() => match m {
                    Some(Ok(Message::Text(t))) => acks2.lock().unwrap().push(t.to_string()),
                    Some(Ok(_)) => {}
                    _ => break,
                },
            }
        }
    });
    slack.on(
        "apps.connections.open",
        vec![json!({"ok": true, "url": ws_url})],
    );
    slack.on(
        "conversations.open",
        vec![json!({"ok": true, "channel": {"id": "D0123456789"}})],
    );
    slack.on(
        "chat.postMessage",
        (1..50)
            .map(|i| json!({"ok": true, "ts": format!("100.{i}"), "channel": "D0123456789"}))
            .collect(),
    );
    slack.on(
        "views.open",
        vec![json!({"ok": true, "view": {"id": "V1"}})],
    );

    let (h_io, p_io) = tokio::io::duplex(1 << 20);
    let (hr, hw) = tokio::io::split(h_io);
    let (pr, pw) = tokio::io::split(p_io);
    let (host, mut host_in) = Peer::spawn(hr, hw);
    let plugin = tokio::spawn(async move {
        let p = Plugin::start_on(pr, pw, crate::NAME, crate::VERSION)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        crate::run(p).await
    });
    let init = json!({"protocol_versions": [1], "host": {"name": "pooltime", "version": "1"},
        "plugin": {"name": "slack", "data_dir": "/tmp/x"},
        "config": {"user": OWNER, "grace": "0s", "quiet_hours": "off", "presence": false,
                   "slack_api_url": base},
        "granted": crate::CAPABILITIES, "source": "local"});
    let r: InitializeResult = host.call(methods::INITIALIZE, &init).await.unwrap();
    assert_eq!(r.name, "slack");

    let replies = Arc::new(Mutex::new(Vec::new()));
    let peeks: Arc<Mutex<HashMap<String, Peek>>> = Arc::default();
    let kv: Arc<Mutex<HashMap<String, Value>>> = Arc::default();
    let (h, o, rp, pk, kv2) = (
        host.clone(),
        order.clone(),
        replies.clone(),
        peeks.clone(),
        kv.clone(),
    );
    tokio::spawn(async move {
        while let Some(m) = host_in.recv().await {
            let Inbound::Request { id, method, params } = m else {
                continue;
            };
            o.lock().unwrap().push(format!("host:{method}"));
            let p = |k: &str| params[k].as_str().unwrap_or("").to_string();
            let r: Result<Value, RpcError> = match method.as_str() {
                "events.subscribe" => Ok(json!({"sessions": [], "machines": []})),
                "secrets.get" => match p("name").as_str() {
                    "bot_token" => Ok(json!({"value": "xoxb-FAKE"})),
                    "app_token" => Ok(json!({"value": "xapp-FAKE"})),
                    _ => Err(RpcError::new(codes::NOT_FOUND, "no such secret")),
                },
                "kv.get" => Ok(json!({"value": kv2.lock().unwrap().get(&p("key")).cloned()})),
                "kv.set" => {
                    kv2.lock()
                        .unwrap()
                        .insert(p("key"), params["value"].clone());
                    Ok(Value::Null)
                }
                "kv.delete" => {
                    kv2.lock().unwrap().remove(&p("key"));
                    Ok(Value::Null)
                }
                "kv.list" => {
                    let pre = p("prefix");
                    let keys: Vec<String> = kv2
                        .lock()
                        .unwrap()
                        .keys()
                        .filter(|k| k.starts_with(&pre))
                        .cloned()
                        .collect();
                    Ok(json!({"keys": keys}))
                }
                "sessions.peek" => {
                    let got = pk.lock().unwrap().get(&p("session_id")).cloned();
                    got.map(|x| serde_json::to_value(x).unwrap())
                        .ok_or_else(|| RpcError::new(codes::NOT_FOUND, "no such session"))
                }
                "sessions.reply" => {
                    rp.lock().unwrap().push((p("session_id"), p("text")));
                    Ok(json!({"machine": "mini-1"}))
                }
                "host.presence" => Ok(json!({})),
                _ => Ok(json!({})),
            };
            h.respond(id, r);
        }
    });
    Harness {
        host,
        slack,
        order,
        replies,
        peeks,
        kv,
        frames,
        acks,
        plugin,
    }
}

impl Harness {
    fn waiting(&self, sid: &str, peek: Peek) {
        self.peeks.lock().unwrap().insert(sid.into(), peek.clone());
        self.host.notify(
            methods::EVENT,
            &Event {
                kind: events::SESSION_WAITING.into(),
                at: 1,
                session: Some(session(sid, "blocked")),
                peek: Some(peek),
                ..Event::default()
            },
        );
    }

    fn click(&self, envelope: &str, action: &str, value: Value) {
        self.frames
            .send(
                json!({"envelope_id": envelope, "type": "interactive", "payload": {
                    "type": "block_actions", "user": {"id": OWNER}, "trigger_id": "T-1",
                    "actions": [{"action_id": action, "value": value.to_string()}]}})
                .to_string(),
            )
            .unwrap();
    }

    async fn card_for(&self, sid: &str) -> String {
        let needle = format!("Job {sid}");
        until("the card", || {
            self.slack
                .calls("chat.postMessage")
                .iter()
                .any(|c| c.body["text"].as_str().is_some_and(|t| t.contains(&needle)))
        })
        .await;
        let ts = self
            .slack
            .calls("chat.postMessage")
            .iter()
            .position(|c| c.body["text"].as_str().is_some_and(|t| t.contains(&needle)))
            .unwrap();
        format!("100.{}", ts + 1)
    }

    async fn shutdown(self) {
        let ack = self.host.call_raw(methods::SHUTDOWN, Value::Null).await;
        assert!(ack.is_ok());
        tokio::time::timeout(Duration::from_secs(5), self.plugin)
            .await
            .expect("run returns after shutdown")
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn a_waiting_session_gets_a_card_and_a_button_answers_it() {
    let h = start().await;
    h.waiting(
        "s1",
        question("s1", vec![q("Which?", &["A", "B (Recommended)"])]),
    );
    let ts = h.card_for("s1").await;
    let card = &h.slack.calls("chat.postMessage")[0];
    assert_eq!(card.auth, "Bearer xoxb-FAKE");
    assert_eq!(card.body["channel"], "D0123456789");
    let blocks = card.body["blocks"].to_string();
    assert!(
        blocks.contains("answer_1") && blocks.contains("mini-1"),
        "{blocks}"
    );
    assert!(
        h.kv.lock().unwrap().contains_key("card/s1"),
        "tracked in KV"
    );

    h.click("e1", "answer_1", json!({"s": "s1", "t": "tu1", "o": 1}));
    until("the reply", || !h.replies.lock().unwrap().is_empty()).await;
    assert_eq!(
        h.replies.lock().unwrap()[0],
        ("s1".to_string(), "B (Recommended)".to_string())
    );
    assert!(h.acks.lock().unwrap()[0].contains("\"e1\""));
    until("the card's deletion", || {
        h.slack
            .calls("chat.delete")
            .iter()
            .any(|c| c.body["ts"] == ts.as_str())
    })
    .await;
    until("KV cleanup", || {
        !h.kv.lock().unwrap().contains_key("card/s1")
    })
    .await;
    h.shutdown().await;
}

#[tokio::test]
async fn answer_opens_the_loading_modal_before_peeking_then_fills_it() {
    let h = start().await;
    h.waiting(
        "s2",
        question(
            "s2",
            vec![q("Fruit?", &["Apple", "Pear"]), q("Size?", &["S", "L"])],
        ),
    );
    h.card_for("s2").await;
    let mark = h.order.lock().unwrap().len();
    h.click("e2", "reply", json!({"s": "s2"}));
    until("views.update", || !h.slack.calls("views.update").is_empty()).await;
    let after: Vec<String> = h.order.lock().unwrap()[mark..].to_vec();
    let open = after.iter().position(|e| e == "slack:views.open").unwrap();
    let peek = after
        .iter()
        .position(|e| e == "host:sessions.peek")
        .unwrap();
    assert!(open < peek, "views.open must come first (D14): {after:?}");
    let opened = &h.slack.calls("views.open")[0];
    assert_eq!(opened.body["trigger_id"], "T-1");
    assert!(opened.body["view"].to_string().contains("Loading"));
    let update = &h.slack.calls("views.update")[0];
    assert_eq!(update.body["view_id"], "V1");
    assert_eq!(update.body["view"]["callback_id"], "answer_modal");

    // Submitting with nothing picked is refused in the ack.
    h.frames
        .send(
            json!({"envelope_id": "e3", "type": "interactive", "payload": {
                "type": "view_submission", "user": {"id": OWNER},
                "view": {"callback_id": "answer_modal",
                         "private_metadata": "{\"s\":\"s2\",\"t\":\"tu1\"}",
                         "state": {"values": {}}}}})
            .to_string(),
        )
        .unwrap();
    until("the ack", || h.acks.lock().unwrap().len() >= 2).await;
    let ack: Value = serde_json::from_str(&h.acks.lock().unwrap()[1]).unwrap();
    assert_eq!(ack["payload"]["response_action"], "errors");

    // A full answer goes as one "Q = A; …" line.
    h.frames
        .send(
            json!({"envelope_id": "e4", "type": "interactive", "payload": {
                "type": "view_submission", "user": {"id": OWNER},
                "view": {"callback_id": "answer_modal",
                         "private_metadata": "{\"s\":\"s2\",\"t\":\"tu1\"}",
                         "state": {"values": {
                            "q0": {"v": {"selected_option": {"value": "1"}}},
                            "q1": {"v": {"selected_option": {"value": "0"}}}}}}}})
            .to_string(),
        )
        .unwrap();
    until("the reply", || !h.replies.lock().unwrap().is_empty()).await;
    assert_eq!(h.replies.lock().unwrap()[0].1, "Fruit? = Pear; Size? = S");
    h.shutdown().await;
}

#[tokio::test]
async fn clicks_from_someone_else_are_ignored_and_thread_replies_reach_the_session() {
    let h = start().await;
    h.waiting("s3", question("s3", vec![q("Which?", &["A", "B"])]));
    let ts = h.card_for("s3").await;
    h.frames
        .send(
            json!({"envelope_id": "x1", "type": "interactive", "payload": {
                "type": "block_actions", "user": {"id": "U9999999999"},
                "actions": [{"action_id": "answer_0", "value": "{\"s\":\"s3\",\"t\":\"tu1\",\"o\":0}"}]}})
            .to_string(),
        )
        .unwrap();
    h.frames
        .send(
            json!({"envelope_id": "x2", "type": "events_api", "payload": {"event": {
                "type": "message", "channel_type": "im", "user": OWNER, "channel": "D0123456789",
                "ts": "200.1", "thread_ts": ts, "text": "do &lt;both&gt;"}}})
            .to_string(),
        )
        .unwrap();
    until("the reply", || !h.replies.lock().unwrap().is_empty()).await;
    let replies = h.replies.lock().unwrap().clone();
    assert_eq!(replies, vec![("s3".to_string(), "do <both>".to_string())]);
    until("the card's deletion", || {
        !h.slack.calls("chat.delete").is_empty()
    })
    .await;
    h.shutdown().await;
}

#[tokio::test]
async fn removing_a_session_deletes_its_card() {
    let h = start().await;
    h.waiting("s4", question("s4", vec![q("Which?", &["A"])]));
    h.card_for("s4").await;
    h.host.notify(
        methods::EVENT,
        &Event {
            kind: events::SESSION_REMOVED.into(),
            at: 2,
            session: Some(session("s4", "blocked")),
            ..Event::default()
        },
    );
    until("the card's deletion", || {
        !h.slack.calls("chat.delete").is_empty()
    })
    .await;
    h.shutdown().await;
}
