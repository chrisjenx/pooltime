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
    host_calls: Arc<Mutex<Vec<(String, Value)>>>,
    frames: mpsc::UnboundedSender<String>,
    acks: Arc<Mutex<Vec<String>>>,
    /// What `host.push` answers; `None` = the fleet can't be reached (a `SOURCE` error).
    push: Arc<Mutex<Option<Value>>>,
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
            at: None,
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
                preview: None,
            })
            .collect(),
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    // Generous: slow CI runners (macOS Intel) can take seconds to schedule the plugin task.
    for _ in 0..3000 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn start() -> Harness {
    start_with(HashMap::new()).await
}

async fn start_with(kv_init: HashMap<String, Value>) -> Harness {
    start_opts(kv_init, json!({}), Some(json!({}))).await
}

/// `config` is merged over the test settings; `push` is `host.push`'s first answer.
async fn start_opts(
    kv_init: HashMap<String, Value>,
    config: Value,
    push: Option<Value>,
) -> Harness {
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
    let mut cfg = json!({"user": OWNER, "grace": "0s", "quiet_hours": "off", "presence": false,
                         "slack_api_url": base});
    for (k, v) in config.as_object().cloned().unwrap_or_default() {
        cfg[k] = v;
    }
    let init = json!({"protocol_versions": [1], "host": {"name": "pooltime", "version": "1"},
        "plugin": {"name": "slack", "data_dir": "/tmp/x"},
        "config": cfg,
        "granted": crate::CAPABILITIES, "source": "local"});
    let r: InitializeResult = host.call(methods::INITIALIZE, &init).await.unwrap();
    assert_eq!(r.name, "slack");

    let replies = Arc::new(Mutex::new(Vec::new()));
    let peeks: Arc<Mutex<HashMap<String, Peek>>> = Arc::default();
    let kv: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(kv_init));
    let host_calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let push = Arc::new(Mutex::new(push));
    let (h, o, rp, pk, kv2, hc, pu) = (
        host.clone(),
        order.clone(),
        replies.clone(),
        peeks.clone(),
        kv.clone(),
        host_calls.clone(),
        push.clone(),
    );
    tokio::spawn(async move {
        while let Some(m) = host_in.recv().await {
            let Inbound::Request { id, method, params } = m else {
                continue;
            };
            o.lock().unwrap().push(format!("host:{method}"));
            hc.lock().unwrap().push((method.clone(), params.clone()));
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
                "host.push" => pu
                    .lock()
                    .unwrap()
                    .clone()
                    .ok_or_else(|| RpcError::new(codes::SOURCE, "reach the fleet server")),
                "repos.list" => Ok(json!({"repos": [
                    {"machine": "mini-1", "name": "app", "path": "/Users/me/git/app"},
                    {"machine": "laptop", "name": "app", "path": "/Users/me/git/app"}]})),
                "sessions.start" => Ok(json!({"machine": "mini-1", "session_id": "s-new"})),
                "files.read" => Ok(json!({"data": "iVBORw==", "bytes": 4})),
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
        host_calls,
        frames,
        acks,
        push,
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

    fn changed(&self, sid: &str, state: &str) {
        self.host.notify(
            methods::EVENT,
            &Event {
                kind: events::SESSION_CHANGED.into(),
                at: 2,
                session: Some(session(sid, state)),
                ..Event::default()
            },
        );
    }

    fn cards(&self) -> usize {
        self.slack.calls("chat.postMessage").len()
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

    fn host_calls(&self, method: &str) -> Vec<Value> {
        self.host_calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }

    fn send(&self, frame: Value) {
        self.frames.send(frame.to_string()).unwrap();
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
    // The card is saved to KV through the host after it is posted, so it may land a moment later.
    until("the card tracked in KV", || {
        h.kv.lock().unwrap().contains_key("card/s1")
    })
    .await;

    h.click("e1", "answer_1", json!({"s": "s1", "t": "tu1", "o": 1}));
    until("the reply", || !h.replies.lock().unwrap().is_empty()).await;
    assert_eq!(
        h.replies.lock().unwrap()[0],
        ("s1".to_string(), "B (Recommended)".to_string())
    );
    // The plugin acks before it handles the click, but the fake socket records that ack on its
    // own task, so the reply can be seen first.
    until("the ack", || !h.acks.lock().unwrap().is_empty()).await;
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
    // The refused submit ran nothing: the questions are still cached, so a second one is
    // refused the same way, and no "needs an answer" note was posted.
    h.frames
        .send(
            json!({"envelope_id": "e3b", "type": "interactive", "payload": {
                "type": "view_submission", "user": {"id": OWNER},
                "view": {"callback_id": "answer_modal",
                         "private_metadata": "{\"s\":\"s2\",\"t\":\"tu1\"}",
                         "state": {"values": {}}}}})
            .to_string(),
        )
        .unwrap();
    until("the second ack", || h.acks.lock().unwrap().len() >= 3).await;
    let ack: Value = serde_json::from_str(&h.acks.lock().unwrap()[2]).unwrap();
    assert_eq!(ack["payload"]["response_action"], "errors");
    assert!(h
        .slack
        .calls("chat.postMessage")
        .iter()
        .all(|c| !c.body.to_string().contains("needs an answer")));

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
async fn a_cancelled_answer_modal_forgets_its_questions() {
    let h = start().await;
    h.waiting("s3", question("s3", vec![q("Fruit?", &["Apple", "Pear"])]));
    h.card_for("s3").await;
    h.click("c1", "reply", json!({"s": "s3"}));
    until("views.update", || !h.slack.calls("views.update").is_empty()).await;
    let submit = |id: &str| {
        json!({"envelope_id": id, "type": "interactive", "payload": {
            "type": "view_submission", "user": {"id": OWNER},
            "view": {"callback_id": "answer_modal",
                     "private_metadata": "{\"s\":\"s3\",\"t\":\"tu1\"}",
                     "state": {"values": {}}}}})
        .to_string()
    };
    h.frames.send(submit("c2")).unwrap();
    until("the ack", || h.acks.lock().unwrap().len() >= 2).await;
    let ack: Value = serde_json::from_str(&h.acks.lock().unwrap()[1]).unwrap();
    assert_eq!(ack["payload"]["response_action"], "errors");
    h.frames
        .send(
            json!({"envelope_id": "c3", "type": "interactive", "payload": {
                "type": "view_closed", "user": {"id": OWNER},
                "view": {"callback_id": "answer_modal",
                         "private_metadata": "{\"s\":\"s3\",\"t\":\"tu1\"}"}}})
            .to_string(),
        )
        .unwrap();
    until("the close ack", || h.acks.lock().unwrap().len() >= 3).await;
    // Nothing cached any more: a late submit is not validated in the ack.
    h.frames.send(submit("c4")).unwrap();
    until("the last ack", || h.acks.lock().unwrap().len() >= 4).await;
    let ack: Value = serde_json::from_str(&h.acks.lock().unwrap()[3]).unwrap();
    assert!(ack.get("payload").is_none(), "{ack}");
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
async fn a_reply_with_a_file_or_also_sent_to_the_channel_counts() {
    let h = start().await;
    h.waiting("s8", question("s8", vec![q("Which?", &["A", "B"])]));
    let ts = h.card_for("s8").await;
    let send = |id: &str, subtype: &str, text: &str| {
        let event = json!({"type": "message", "subtype": subtype, "channel_type": "im",
            "user": OWNER, "channel": "D0123456789", "ts": format!("300.{id}"),
            "thread_ts": ts, "text": text, "files": [{"id": "F1"}]});
        let frame = json!({"envelope_id": id, "type": "events_api", "payload": {"event": event}});
        h.frames.send(frame.to_string()).unwrap();
    };
    send("1", "message_changed", "an edit is no reply");
    // A file alone is said not to arrive.
    send("2", "file_share", "");
    until("the note", || {
        let posts = h.slack.calls("chat.postMessage");
        posts.iter().any(|c| {
            c.body["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("Files don't"))
        })
    })
    .await;
    assert!(h.replies.lock().unwrap().is_empty());
    send("3", "thread_broadcast", "take B");
    until("the reply", || !h.replies.lock().unwrap().is_empty()).await;
    let replies = h.replies.lock().unwrap().clone();
    assert_eq!(replies, vec![("s8".to_string(), "take B".to_string())]);
    // It had a file too: that one is said not to arrive.
    until("the second note", || {
        let posts = h.slack.calls("chat.postMessage");
        posts
            .iter()
            .any(|c| c.body["text"] == "Files don't reach the job: it got only your text.")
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

#[tokio::test]
async fn dismiss_and_stop_delete_the_card() {
    let h = start().await;
    h.waiting("s5", question("s5", vec![q("Which?", &["A"])]));
    let ts5 = h.card_for("s5").await;
    h.click("d1", "dismiss", json!({"s": "s5"}));
    until("dismissed", || {
        h.slack
            .calls("chat.delete")
            .iter()
            .any(|c| c.body["ts"] == ts5.as_str())
    })
    .await;
    assert!(
        h.replies.lock().unwrap().is_empty(),
        "dismiss doesn't answer"
    );

    h.waiting("s6", question("s6", vec![q("Which?", &["A"])]));
    let ts6 = h.card_for("s6").await;
    h.click("d2", "stop", json!({"s": "s6"}));
    until("stopped", || {
        h.slack
            .calls("chat.delete")
            .iter()
            .any(|c| c.body["ts"] == ts6.as_str())
    })
    .await;
    assert_eq!(h.host_calls("sessions.stop")[0]["session_id"], "s6");
    h.shutdown().await;
}

#[tokio::test]
async fn images_the_session_pointed_at_go_into_the_card_thread() {
    let h = start().await;
    h.slack.on(
        "files.getUploadURLExternal",
        vec![json!({"ok": true, "upload_url": "http://127.0.0.1:9/nowhere", "file_id": "F1"})],
    );
    let mut p = question("s7", vec![q("Which mock?", &["A", "B"])]);
    p.images = vec!["/Users/me/git/app/mock.png".into()];
    h.waiting("s7", p);
    h.card_for("s7").await;
    until("the image read", || !h.host_calls("files.read").is_empty()).await;
    let read = &h.host_calls("files.read")[0];
    assert_eq!(read["machine"], "mini-1");
    assert_eq!(read["path"], "/Users/me/git/app/mock.png");
    until("the upload", || {
        !h.slack.calls("files.getUploadURLExternal").is_empty()
    })
    .await;
    let up = &h.slack.calls("files.getUploadURLExternal")[0];
    assert_eq!(up.body["filename"], "mock.png");
    assert_eq!(up.body["length"], "4");
    h.shutdown().await;
}

#[tokio::test]
async fn watch_posts_a_live_message_and_unwatch_deletes_it() {
    let h = start().await;
    h.waiting("s8", question("s8", vec![q("Which?", &["A"])]));
    h.card_for("s8").await;
    h.click("w1", "watch", json!({"s": "s8"}));
    until("the watch message", || {
        h.slack
            .calls("chat.postMessage")
            .iter()
            .any(|c| c.body["text"] == "Watching Job s8")
    })
    .await;
    let n = h.slack.calls("chat.postMessage").len();
    let watch_ts = format!("100.{n}");
    // A second Watch replaces the first message instead of orphaning it.
    h.click("w1b", "watch", json!({"s": "s8"}));
    until("the first watch message deleted", || {
        h.slack
            .calls("chat.delete")
            .iter()
            .any(|c| c.body["ts"] == watch_ts.as_str())
    })
    .await;
    let n = h.slack.calls("chat.postMessage").len();
    let watch_ts = format!("100.{n}");
    h.click("w2", "unwatch", json!({"s": "s8"}));
    until("the watch deletion", || {
        h.slack
            .calls("chat.delete")
            .iter()
            .any(|c| c.body["ts"] == watch_ts.as_str())
    })
    .await;
    h.shutdown().await;
}

#[tokio::test]
async fn home_tab_and_launch_modal() {
    let h = start().await;
    h.waiting("s9", question("s9", vec![q("Which?", &["A"])]));
    h.card_for("s9").await;
    h.send(
        json!({"envelope_id": "h1", "type": "events_api", "payload": {"event": {
        "type": "app_home_opened", "user": OWNER, "tab": "home"}}}),
    );
    until("views.publish", || {
        !h.slack.calls("views.publish").is_empty()
    })
    .await;
    let home = &h.slack.calls("views.publish")[0];
    assert_eq!(home.body["user_id"], OWNER);
    assert!(home.body["view"].to_string().contains("Job s9"));

    let mark = h.order.lock().unwrap().len();
    h.click("h2", "launch", json!({}));
    until("the launch modal", || {
        h.slack
            .calls("views.update")
            .iter()
            .any(|c| c.body["view"]["callback_id"] == "launch_modal")
    })
    .await;
    let after: Vec<String> = h.order.lock().unwrap()[mark..].to_vec();
    let open = after.iter().position(|e| e == "slack:views.open").unwrap();
    let repos = after.iter().position(|e| e == "host:repos.list").unwrap();
    assert!(open < repos, "{after:?}");

    h.send(json!({"envelope_id": "h3", "type": "interactive", "payload": {
        "type": "view_submission", "user": {"id": OWNER},
        "view": {"callback_id": "launch_modal", "private_metadata": "D0123456789",
                 "state": {"values": {
                    "prompt": {"v": {"value": "fix the build"}},
                    "repo": {"v": {"selected_option": {"value": crate::blocks::repo_value(Some("laptop"), "app")}}},
                    "model": {"v": {"selected_option": {"value": "sonnet"}}},
                    "name": {"v": {"value": null}}}}}}}));
    until("sessions.start", || {
        !h.host_calls("sessions.start").is_empty()
    })
    .await;
    let start = &h.host_calls("sessions.start")[0];
    assert_eq!(
        (
            &start["prompt"],
            &start["repo"],
            &start["machine"],
            &start["model"]
        ),
        (
            &json!("fix the build"),
            &json!("app"),
            &json!("laptop"),
            &json!("sonnet")
        )
    );
    until("the confirmation", || {
        !h.slack.calls("chat.postEphemeral").is_empty()
    })
    .await;
    h.shutdown().await;
}

#[tokio::test]
async fn a_restart_deletes_stale_cards_and_watches_found_in_kv() {
    let card = crate::app::CardRec {
        channel: "D0123456789".into(),
        ts: "50.1".into(),
        replies: vec!["50.2".into()],
        files: vec!["F9".into()],
        ..crate::app::CardRec::default()
    };
    let watch = json!({"channel": "D0123456789", "ts": "60.1", "until": 1});
    let kv: HashMap<String, Value> = [
        ("card/gone".to_string(), serde_json::to_value(card).unwrap()),
        ("watch/gone".to_string(), watch),
    ]
    .into();
    let h = start_with(kv).await;
    until("stale deletes", || {
        let deleted: Vec<Value> = h
            .slack
            .calls("chat.delete")
            .iter()
            .map(|c| c.body["ts"].clone())
            .collect();
        ["50.1", "50.2", "60.1"]
            .iter()
            .all(|t| deleted.contains(&json!(t)))
            && !h.slack.calls("files.delete").is_empty()
    })
    .await;
    until("KV cleaned", || {
        let kv = h.kv.lock().unwrap();
        !kv.contains_key("card/gone") && !kv.contains_key("watch/gone")
    })
    .await;
    h.shutdown().await;
}

/// The phone gets `needs_input` pushes: on, for that event, to one device.
fn app_on() -> Option<Value> {
    Some(json!({"enabled": true, "events": ["needs_input", "finished"], "devices": 1}))
}

#[tokio::test]
async fn with_the_app_registered_slack_defers_then_escalates_once() {
    let h = start_opts(HashMap::new(), json!({"escalate_after": "1s"}), app_on()).await;
    h.waiting("s1", question("s1", vec![q("Which?", &["A", "B"])]));
    until("the push check", || !h.host_calls("host.push").is_empty()).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(h.cards(), 0, "deferred to the app");
    // Still waiting a second into the wait: one card.
    h.card_for("s1").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(h.cards(), 1, "escalated once, never again");
    // A second session within the minute: the cached answer, no second ask.
    h.waiting("s2", question("s2", vec![q("Which?", &["A", "B"])]));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(h.host_calls("host.push").len(), 1, "cached");
    assert_eq!(h.cards(), 1, "s2 deferred too");
    h.shutdown().await;
}

#[tokio::test]
async fn an_escalation_is_cancelled_when_the_session_stops_waiting() {
    let h = start_opts(HashMap::new(), json!({"escalate_after": "1s"}), app_on()).await;
    h.waiting("s1", question("s1", vec![q("Which?", &["A", "B"])]));
    until("the push check", || !h.host_calls("host.push").is_empty()).await;
    // Answered on the phone.
    h.changed("s1", "working");
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert_eq!(h.cards(), 0);
    h.shutdown().await;
}

#[tokio::test]
async fn escalation_off_never_posts_while_the_app_covers_it() {
    let h = start_opts(HashMap::new(), json!({"escalate_after": "off"}), app_on()).await;
    h.waiting("s1", question("s1", vec![q("Which?", &["A", "B"])]));
    until("the push check", || !h.host_calls("host.push").is_empty()).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(h.cards(), 0);
    h.shutdown().await;
}

#[tokio::test]
async fn slack_posts_as_before_when_the_app_does_not_cover_it() {
    let cases = [
        (
            "push off",
            json!({}),
            Some(json!({"enabled": false, "events": ["needs_input"], "devices": 1})),
        ),
        (
            "event off",
            json!({}),
            Some(json!({"enabled": true, "events": ["finished"], "devices": 1})),
        ),
        (
            "no device",
            json!({}),
            Some(json!({"enabled": true, "events": ["needs_input"], "devices": 0})),
        ),
        ("fleet unreachable", json!({}), None),
        ("defer_to_app off", json!({"defer_to_app": false}), app_on()),
    ];
    for (why, config, push) in cases {
        let h = start_opts(HashMap::new(), config, push).await;
        h.waiting("s1", question("s1", vec![q("Which?", &["A", "B"])]));
        tokio::time::timeout(Duration::from_secs(10), h.card_for("s1"))
            .await
            .unwrap_or_else(|_| panic!("{why}: no card"));
        if why == "defer_to_app off" {
            assert!(
                h.host_calls("host.push").is_empty(),
                "{why}: not even asked"
            );
        }
        h.shutdown().await;
    }
}

#[tokio::test]
async fn a_failed_check_is_cached_for_the_minute_and_slack_keeps_posting() {
    let h = start_opts(HashMap::new(), json!({}), None).await;
    h.waiting("s1", question("s1", vec![q("Which?", &["A", "B"])]));
    h.card_for("s1").await;
    *h.push.lock().unwrap() = app_on();
    h.waiting("s2", question("s2", vec![q("Which?", &["A", "B"])]));
    h.card_for("s2").await;
    assert_eq!(h.host_calls("host.push").len(), 1, "the failure is cached");
    h.shutdown().await;
}
