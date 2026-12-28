//! Replies against real Claude Code (#451), sent as the phone app sends them: an answer reaches the
//! session's open question while a subagent's permission prompt stands in front of it, and a reply
//! sent again under its `send_id` arrives once.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::rig::{self, Machine, Rig, Setup};
use super::{gate, worktree};
use crate::support::fake_anthropic::{Recorded, Reply};

/// What the owner's first message holds, and what the subagent is told.
const BEGIN: &str = "BEGIN-WITH-A-SUBAGENT";
const SUBTASK: &str = "SUBTASK-TOUCH-A-FILE";
const DIALOG: &str = "toolu_question";
const QUESTION: &str = "Which color?";

/// Sessions of `m`'s profile ask before they run a command, and a hook notes when they do
/// ([`prompted`]). With `question_hook` the hook the pooltime plugin runs beside a question is there
/// too, as this build's own and for `m`'s agent.
fn ask_first(m: &Machine, question_hook: bool) {
    let file = m.config.join("settings.json");
    let mut v: Value = serde_json::from_str(&rig::read(&file)).unwrap();
    let home = m.fleet.parent().unwrap().display();
    let hook = |matcher: &str, command: String| {
        json!({"matcher": matcher, "hooks": [
            {"type": "command", "command": command, "timeout": 600}]})
    };
    let mut hooks = vec![hook("Bash", format!("touch '{home}/prompted'; exit 0"))];
    if question_hook {
        let pooltime = env!("CARGO_BIN_EXE_pooltime");
        let command = format!("POOLTIME_HOME='{home}' '{pooltime}' agent dialog-hook");
        hooks.push(hook("AskUserQuestion", command));
    }
    v["permissions"] = json!({"defaultMode": "default"});
    // As in the plugin: with this one an open question is in the transcript.
    let open = hook("AskUserQuestion", "exit 0".to_owned());
    v["hooks"] = json!({ "PermissionRequest": hooks, "PreToolUse": [open] });
    std::fs::write(&file, v.to_string()).unwrap();
}

/// The file that is there once a session of `m` has asked for a yes to a command.
fn prompted(m: &Machine) -> PathBuf {
    m.fleet.with_file_name("prompted")
}

/// Wait for `file` (within a model's answer, which is made off the async workers' way), for as long
/// as a session may take.
fn wait_for(file: &Path) {
    tokio::task::block_in_place(|| {
        let until = Instant::now() + rig::SESSION_WAIT;
        while !file.exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

/// Everything the user's messages of a request hold as text (no tool results).
fn user_text(body: &Value) -> String {
    let messages = body["messages"].as_array().into_iter().flatten();
    let texts = messages
        .filter(|m| m["role"] == "user")
        .flat_map(|m| match &m["content"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(b) => b
                .iter()
                .filter_map(|b| b["text"].as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        });
    texts.collect::<Vec<_>>().join("\n")
}

fn has_tool(body: &Value, name: &str) -> bool {
    let tools = body["tools"].as_array();
    tools.is_some_and(|t| t.iter().any(|t| t["name"] == name))
}

/// The scripted model: the session starts a subagent, which wants to run a command that needs a yes,
/// and asks its question once that prompt is open (`prompted`), behind it. "ok" to anything else.
fn model(r: &Recorded, prompted: &Path) -> Reply {
    let body = r.json();
    let stream = body["stream"].as_bool().unwrap_or(false);
    let (said, all) = (user_text(&body), body["messages"].to_string());
    if said.contains(SUBTASK) && has_tool(&body, "Bash") && !all.contains("toolu_touch") {
        let input = json!({"command": "touch made-by-the-subagent", "description": "Make a file"});
        return rig::tool_call("toolu_touch", "Bash", &input, stream);
    }
    if said.contains(BEGIN) && !said.contains(SUBTASK) && has_tool(&body, "AskUserQuestion") {
        if !all.contains("toolu_agent") {
            let input = json!({"description": "Make a file", "prompt": SUBTASK,
                               "subagent_type": "general-purpose", "run_in_background": true});
            return rig::tool_call("toolu_agent", "Agent", &input, stream);
        }
        if !all.contains(DIALOG) {
            wait_for(prompted);
            let input = json!({"questions": [{"question": QUESTION, "header": "Color",
                "multiSelect": false, "options": [
                    {"label": "Red", "description": "Warm"},
                    {"label": "Blue", "description": "Cold"}]}]});
            return rig::tool_call(DIALOG, "AskUserQuestion", &input, stream)
                .delay_headers(Duration::from_secs(2));
        }
    }
    rig::answer("ok", stream)
}

/// The result the session gave the model for its question.
fn answered(rig: &Rig) -> Option<String> {
    let asked = rig.fake.requests_to("/v1/messages");
    asked.iter().find_map(|r| {
        let body = r.json();
        let messages = body["messages"].as_array()?;
        let mut blocks = messages
            .iter()
            .filter_map(|m| m["content"].as_array())
            .flatten();
        let of = |b: &&Value| b["type"] == "tool_result" && b["tool_use_id"] == DIALOG;
        blocks.find(of).map(|b| b["content"].to_string())
    })
}

async fn reply(rig: &Rig, sid: &str, body: Value) -> (u16, Value) {
    let path = format!("/fleet/v1/sessions/{sid}/reply");
    let r = rig
        .view
        .req("POST", &path)
        .json(&body)
        .send()
        .await
        .unwrap();
    let code = r.status().as_u16();
    let out = r.json().await.unwrap_or(Value::Null);
    (code, out)
}

/// How often `text` was given to the session as its user's own message.
fn typed(transcript: &Path, text: &str) -> usize {
    let t = rig::read(transcript);
    let rows = t
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok());
    rows.filter(|r| r["type"] == "user" && r["message"].to_string().contains(text))
        .count()
}

/// A session with a question open and, in front of it, its subagent's permission prompt. With
/// `question_hook`, the hook beside the question waits for its answer.
async fn at_a_prompt(rig: &Rig, question_hook: bool) -> rig::Session {
    let s = rig.start_session(&worktree(rig, "ask")).await;
    let (code, out) = reply(rig, &s.sid, json!({ "text": BEGIN })).await;
    assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
    rig.wait(
        "the subagent's prompt beside the question",
        rig::SESSION_WAIT,
        async |r| {
            let t = rig::read(&r.laptop.transcript(&s.sid)?);
            (t.contains(DIALOG) && prompted(&r.laptop).exists()).then_some(())
        },
    )
    .await;
    if question_hook {
        rig.wait("the hook beside it", rig::SESSION_WAIT, async |r| {
            let snap = r.view.snapshot().await?;
            let its = snap.sessions.iter().find(|x| x.info.session_id == s.sid)?;
            (its.info.dialog_hook.as_deref() == Some(DIALOG)).then_some(())
        })
        .await;
    } else {
        // Let the question open behind it.
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    assert!(!s.folder.join("made-by-the-subagent").exists());
    assert_eq!(answered(rig), None);
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_an_answer_gets_past_a_permission_prompt_once() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let file = prompted(&rig.laptop);
    rig.fake
        .route("/v1/messages", move |r: &Recorded, _| model(r, &file));
    ask_first(&rig.laptop, true);
    let s = at_a_prompt(&rig, true).await;

    let mut body = json!({"text": "Blue", "send_id": "answer-1", "dialog": DIALOG,
                          "answers": [{"question": QUESTION, "picked": ["Blue"]}]});
    let (code, out) = reply(&rig, &s.sid, body.clone()).await;
    assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
    let got = rig
        .wait(
            "the answer to reach the question",
            rig::SESSION_WAIT,
            async |r| answered(r),
        )
        .await;
    assert!(got.contains("Blue"), "{got}");
    // The prompt in front was left alone.
    assert!(!s.folder.join("made-by-the-subagent").exists());

    // Sent again, as after a connection that broke: taken, and nothing more reaches the session.
    body["tried_ms_ago"] = json!(3000);
    let (code, out) = reply(&rig, &s.sid, body).await;
    assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
    tokio::time::sleep(Duration::from_secs(20)).await;
    let t = rig.laptop.transcript(&s.sid).unwrap();
    assert_eq!(typed(&t, "Blue"), 1, "only the question's result");
    // Nor does a copy wait for later: what a session has queued goes in its transcript.
    assert!(!rig::read(&t).contains("\"content\":\"Blue\""));
}

/// What makes the first test's case the one of #451: with no hook beside the question, Claude Code
/// queues the same answer behind the prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_without_the_hook_an_answer_waits_behind_the_prompt() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let file = prompted(&rig.laptop);
    rig.fake
        .route("/v1/messages", move |r: &Recorded, _| model(r, &file));
    ask_first(&rig.laptop, false);
    let s = at_a_prompt(&rig, false).await;
    let (code, _) = reply(&rig, &s.sid, json!({"text": "Blue"})).await;
    assert_eq!(code, 200);
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert_eq!(answered(&rig), None);
    let t = rig::read(&rig.laptop.transcript(&s.sid).unwrap());
    assert!(
        t.contains("\"content\":\"Blue\""),
        "queued behind the question"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_message_sent_again_arrives_once() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let s = rig.start_session(&worktree(&rig, "once")).await;
    let text = "The message that is sent three times";
    let mut body = json!({"text": text, "send_id": "message-1"});
    for ago in [None, Some(2000), Some(25_000)] {
        if let Some(ago) = ago {
            body["tried_ms_ago"] = json!(ago);
        }
        let (code, out) = reply(&rig, &s.sid, body.clone()).await;
        assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
        rig.wait("the message to arrive", rig::SESSION_WAIT, async |r| {
            (typed(&r.laptop.transcript(&s.sid)?, text) > 0).then_some(())
        })
        .await;
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
    assert_eq!(typed(&rig.laptop.transcript(&s.sid).unwrap(), text), 1);
}
