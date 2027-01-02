//! Replies against real Claude Code (#451), sent as the phone app sends them: an answer reaches the
//! session's open question while a subagent's permission prompt stands in front of it, and a reply
//! sent again under its `send_id` arrives once. And answers that another session passes on
//! (`fleet_answer`): after the agent restarted, and with no hook beside the question.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pooltime::fleet::proto::{OpenPlan, SessionStatus};
use serde_json::{json, Value};

use super::rig::{self, Machine, Rig, Setup};
use super::{gate, worktree};
use crate::support::fake_anthropic::{Recorded, Reply};
use crate::support::procs;

/// What the owner's first message holds, and what the subagent is told.
const BEGIN: &str = "BEGIN-WITH-A-SUBAGENT";
const SUBTASK: &str = "SUBTASK-TOUCH-A-FILE";
const DIALOG: &str = "toolu_question";
const QUESTION: &str = "Which color?";
/// The tools whose prompt has the plugin's hook for answers beside it.
const ASKS: &str = "AskUserQuestion|ExitPlanMode";

/// Sessions of `m`'s profile ask before they run a command, and a hook notes when they do
/// ([`prompted`]). With `question_hook` the hook the pooltime plugin runs beside a question or plan is there
/// too, with this build and for `m`'s agent.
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
        let bin = procs::with_pooltime(&m.fleet.with_file_name("bin"));
        let env = format!(
            "export POOLTIME_HOME='{home}' PATH='{}':\"$PATH\"",
            bin.display()
        );
        hooks.push(hook(ASKS, format!("{env}; {}", procs::question_hook())));
    }
    v["permissions"] = json!({"defaultMode": "default"});
    // As in the plugin: with this one an open question is in the transcript.
    let open = hook(ASKS, "exit 0".to_owned());
    v["hooks"] = json!({ "PermissionRequest": hooks, "PreToolUse": [open] });
    std::fs::write(&file, v.to_string()).unwrap();
}

/// Beside every permission prompt of `m`'s profile, the hook the pooltime plugin runs there, with this
/// build and for `m`'s agent. After [`ask_first`].
fn prompt_hook(m: &Machine) {
    let file = m.config.join("settings.json");
    let mut v: Value = serde_json::from_str(&rig::read(&file)).unwrap();
    let home = m.fleet.parent().unwrap().display();
    let bin = procs::with_pooltime(&m.fleet.with_file_name("bin"));
    let command = format!(
        "export POOLTIME_HOME='{home}' PATH='{}':\"$PATH\"; {}",
        bin.display(),
        procs::prompt_hook()
    );
    let all = v["hooks"]["PermissionRequest"].as_array_mut().unwrap();
    all.push(
        json!({"matcher": "^(?!AskUserQuestion$|ExitPlanMode$)", "hooks": [
        {"type": "command", "command": command, "timeout": 600}]}),
    );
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
pub(super) fn user_text(body: &Value) -> String {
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

pub(super) fn has_tool(body: &Value, name: &str) -> bool {
    let tools = body["tools"].as_array();
    tools.is_some_and(|t| t.iter().any(|t| t["name"] == name))
}

/// What the session asks its owner.
fn question() -> Value {
    json!({"questions": [{"question": QUESTION, "header": "Color", "multiSelect": false,
        "options": [{"label": "Red", "description": "Warm"},
                    {"label": "Blue", "description": "Cold"}]}]})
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
            return rig::tool_call(DIALOG, "AskUserQuestion", &question(), stream)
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

pub(super) async fn reply(rig: &Rig, sid: &str, body: Value) -> (u16, Value) {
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

/// With no hook beside the question the same answer would go to the background service, and the prompt
/// is in front (#451, #602).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_without_the_hook_no_answer_goes_to_the_prompt() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let file = prompted(&rig.laptop);
    rig.fake
        .route("/v1/messages", move |r: &Recorded, _| model(r, &file));
    ask_first(&rig.laptop, false);
    let s = at_a_prompt(&rig, false).await;
    refuses(&rig, &s.sid, "Blue").await;
    assert_eq!(answered(&rig), None);
    assert!(!s.folder.join("made-by-the-subagent").exists());
}

/// The session's prompt is up, as its machine reports it. Claude Code says what it needs a moment before it
/// says that it waits, which on a slow machine is long enough to look in between.
async fn prompt_is_up(rig: &Rig, sid: &str) {
    rig.wait("the prompt to be up", rig::SESSION_WAIT, async |r| {
        let snap = r.view.snapshot().await?;
        let its = snap.sessions.iter().find(|x| x.info.session_id == sid)?;
        (its.info.status == Some(SessionStatus::Waiting)).then_some(())
    })
    .await;
}

/// `text` is not sent to the session, which stands at a permission prompt: Claude Code has nothing of it.
async fn refuses(rig: &Rig, sid: &str, text: &str) {
    let (code, out) = reply(rig, sid, json!({ "text": text })).await;
    assert_eq!((code, &out["result"]["ok"]), (200, &json!(false)), "{out}");
    let why = out["result"]["error"].to_string();
    assert!(why.contains("permission prompt"), "{out}");
    let (code, out) = reply(rig, sid, json!({"text": text, "send_id": "r-1"})).await;
    assert_eq!((code, &out["code"]), (409, &json!("try_again")), "{out}");
    tokio::time::sleep(Duration::from_secs(5)).await;
    let t = rig::read(&rig.laptop.transcript(sid).unwrap());
    assert!(!t.contains(&format!("\"content\":\"{text}\"")), "{t}");
}

/// The scripted model: "RUN-IT" has the session run a command that needs a yes, "PLAN-IT" show a plan.
fn asks_or_plans(r: &Recorded) -> Reply {
    let body = r.json();
    let stream = body["stream"].as_bool().unwrap_or(false);
    let (said, all) = (user_text(&body), body["messages"].to_string());
    let call = |id: &str, name: &str, input: Value| rig::tool_call(id, name, &input, stream);
    if said.contains("RUN-IT") && !all.contains("toolu_run") {
        return call(
            "toolu_run",
            "Bash",
            json!({"command": "touch ran", "description": "Run"}),
        );
    }
    if said.contains("PLAN-IT") && !all.contains("toolu_plan") {
        if !all.contains("toolu_enter") {
            return call("toolu_enter", "EnterPlanMode", json!({}));
        }
        if !all.contains("toolu_write") {
            // Claude Code names the plan's file.
            let at = all.find("/plans/").expect("a plan's file");
            let ends = |c: char| c.is_whitespace() || matches!(c, '`' | '"');
            let from = all[..at].rfind(ends).unwrap() + 1;
            let file = &all[from..at + all[at..].find(".md").unwrap() + 3];
            let input = json!({"file_path": file, "content": "1. Do it."});
            return call("toolu_write", "Write", input);
        }
        return call("toolu_plan", "ExitPlanMode", json!({}));
    }
    rig::answer("ok", stream)
}

/// No words go to a permission prompt (#602), nor to a plan (#617), which Claude Code says is one too: with
/// no hook beside it, those that name it go nowhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_no_words_go_to_a_permission_prompt() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    rig.fake
        .route("/v1/messages", |r: &Recorded, _| asks_or_plans(r));
    ask_first(&rig.laptop, false);
    for (name, says, needs) in [
        ("run", "RUN-IT", "approve Bash"),
        ("plan", "PLAN-IT", "approve plan"),
    ] {
        let s = rig.start_session(&worktree(&rig, name)).await;
        let (code, out) = reply(&rig, &s.sid, json!({ "text": says })).await;
        assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
        rig.wait("the prompt", rig::SESSION_WAIT, async |r| {
            let job = r.laptop.job(&s.sid);
            job["needs"].as_str()?.starts_with(needs).then_some(())
        })
        .await;
        prompt_is_up(&rig, &s.sid).await;
        refuses(&rig, &s.sid, "yes").await;
        assert!(!s.folder.join("ran").exists());
        if name == "plan" {
            let mut named = json!({"text": APPROVE, "dialog": "toolu_plan"});
            let (code, out) = reply(&rig, &s.sid, named.clone()).await;
            assert_eq!((code, &out["result"]["ok"]), (200, &json!(false)), "{out}");
            named["send_id"] = json!("p-1");
            let (code, out) = reply(&rig, &s.sid, named).await;
            assert_eq!((code, &out["code"]), (409, &json!("refused")), "{out}");
            tokio::time::sleep(Duration::from_secs(5)).await;
            let t = rig::read(&rig.laptop.transcript(&s.sid).unwrap());
            assert!(!t.contains("go ahead"), "it was queued: {t}");
            assert_eq!(result_of(&rig, &s.sid, "toolu_plan"), None);
        }
    }
}

/// What the phone app sends for its plan card's buttons.
const APPROVE: &str = "Yes, go ahead with the plan.";
const REFUSE: &str = "No, keep planning: write the TEST first";

/// The result that the session gave the model for the call `id`: whether it is an error, and its text.
fn result_of(rig: &Rig, sid: &str, id: &str) -> Option<(bool, String)> {
    let t = rig::read(&rig.laptop.transcript(sid)?);
    let rows = t
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok());
    let mut blocks = rows
        .filter_map(|r| r["message"]["content"].as_array().cloned())
        .flatten();
    let its = blocks.find(|b| b["type"] == "tool_result" && b["tool_use_id"] == id)?;
    Some((its["is_error"] == true, its["content"].to_string()))
}

/// The plan that the session shows, as its machine reports it to every view.
async fn plan_of(rig: &Rig, sid: &str) -> OpenPlan {
    rig.wait("the plan", rig::SESSION_WAIT, async |r| {
        let snap = r.view.snapshot().await?;
        let its = snap.sessions.iter().find(|x| x.info.session_id == sid)?;
        its.info.plan.clone()
    })
    .await
}

/// A plan is approved and another sent back with a remark, as the phone app's buttons do it and as
/// `pooltime view` does (#617): the view has no `send_id`. The second one is open while the agent
/// restarts, as for an update.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_plan_is_approved_or_sent_back_from_a_view() {
    let Some(_one) = gate().await else { return };
    let mut rig = Rig::new(Setup::default()).await;
    rig.fake
        .route("/v1/messages", |r: &Recorded, _| asks_or_plans(r));
    ask_first(&rig.laptop, true);
    for (name, text, app) in [
        ("app-yes", APPROVE, true),
        ("app-no", REFUSE, true),
        ("view-yes", "yes", false),
        ("view-no", "write the TEST first", false),
    ] {
        let s = rig.start_session(&worktree(&rig, name)).await;
        let (code, out) = reply(&rig, &s.sid, json!({ "text": "PLAN-IT" })).await;
        assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
        let plan = plan_of(&rig, &s.sid).await;
        assert_eq!((&*plan.id, &*plan.text), ("toolu_plan", "1. Do it."));
        if name == "app-no" {
            rig.laptop.stop();
            tokio::time::sleep(Duration::from_secs(3)).await;
            rig.laptop.start();
        }
        // For another plan, whatever it says.
        let (code, out) = reply(&rig, &s.sid, json!({"text": "yes", "dialog": "toolu_x"})).await;
        assert_eq!((code, &out["code"]), (409, &json!("moved_on")), "{out}");
        assert_eq!(result_of(&rig, &s.sid, "toolu_plan"), None);

        let mut body = json!({"text": text, "dialog": plan.id});
        if app {
            body["send_id"] = json!(name);
        }
        let (code, out) = reply(&rig, &s.sid, body.clone()).await;
        assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
        let (failed, said) = result_of(&rig, &s.sid, "toolu_plan").expect("the plan's result");
        let on = rig::read(&rig.laptop.transcript(&s.sid).unwrap());
        let on = on.lines().find_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            Some(v["version"].as_str()?.to_owned())
        });
        eprintln!("{name}, Claude Code {}: {said}", on.unwrap_or_default());
        match text {
            APPROVE | "yes" => assert!(!failed && said.contains("approved your plan"), "{said}"),
            _ => assert!(failed && said.contains("write the TEST first"), "{said}"),
        }
        // Sent again it changes nothing, and nothing waits behind the plan.
        let (code, _) = reply(&rig, &s.sid, body).await;
        assert_eq!(code, if app { 200 } else { 409 });
        tokio::time::sleep(Duration::from_secs(3)).await;
        let t = rig::read(&rig.laptop.transcript(&s.sid).unwrap());
        assert!(!t.contains(&format!("\"content\":\"{text}\"")), "{t}");
    }
}

/// The session's process ended while its plan was open: the plan is open nowhere, and the owner's words
/// start the session again as a message.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_words_to_a_plan_whose_process_is_gone_wake_the_session() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    rig.fake
        .route("/v1/messages", |r: &Recorded, _| asks_or_plans(r));
    ask_first(&rig.laptop, true);
    let s = rig.start_session(&worktree(&rig, "gone")).await;
    let (code, out) = reply(&rig, &s.sid, json!({ "text": "PLAN-IT" })).await;
    assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
    let plan = plan_of(&rig, &s.sid).await;
    rig.laptop.cli.stop_session(&s.sid).await.unwrap();
    rig.wait("its hook to end", rig::SESSION_WAIT, async |r| {
        let snap = r.view.snapshot().await?;
        let mut all = snap.sessions.iter();
        let its = all.find(|x| x.info.session_id == s.sid)?;
        its.info.plan.is_none().then_some(())
    })
    .await;
    let body = json!({"text": REFUSE, "dialog": plan.id, "send_id": "gone"});
    let (code, out) = reply(&rig, &s.sid, body).await;
    assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
    rig.wait("the words", rig::SESSION_WAIT, async |r| {
        (typed(&r.laptop.transcript(&s.sid)?, REFUSE) == 1).then_some(())
    })
    .await;
    let t = rig::read(&rig.laptop.transcript(&s.sid).unwrap());
    assert!(!t.contains("User has approved your plan"), "{t}");
}

/// Claude Code starts a session whose process crashed anew, but without the message it was started with
/// (#880): a reply that woke it is given to it again, and once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_reply_whose_process_crashes_as_it_wakes_still_arrives() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let s = rig.start_session(&worktree(&rig, "woken")).await;
    let text = "WAKE-UP-AND-GO-ON";
    let typed = |r: &Rig| {
        let t = r.laptop.transcript(&s.sid);
        t.map_or(0, |t| typed(&t, text))
    };
    rig.laptop.cli.stop_session(&s.sid).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (answer, ()) = tokio::join!(
        reply(&rig, &s.sid, json!({"text": text, "send_id": "crash"})),
        async { tokio::task::block_in_place(|| rig.laptop.crash_next(&s.sid)) },
    );
    assert_eq!(answer.1["result"]["ok"], json!(true), "{}", answer.1);
    assert_eq!(typed(&rig), 0, "it was read before its process was killed");
    rig.wait("the reply", rig::SESSION_WAIT, async |r| {
        (typed(r) == 1).then_some(())
    })
    .await;
    // Once, also a while later.
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(typed(&rig), 1);
}

/// The same, and its user writes again before the session is back: what they said first never comes last.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_lost_reply_never_comes_after_a_newer_one() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let s = rig.start_session(&worktree(&rig, "twice")).await;
    let typed = |r: &Rig, text: &str| {
        let t = r.laptop.transcript(&s.sid);
        t.map_or(0, |t| typed(&t, text))
    };
    let (first, second) = ("FIRST-DELETE-IT", "SECOND-KEEP-IT");
    rig.laptop.cli.stop_session(&s.sid).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    tokio::join!(
        reply(&rig, &s.sid, json!({"text": first, "send_id": "first"})),
        async { tokio::task::block_in_place(|| rig.laptop.crash_next(&s.sid)) },
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (_, out) = reply(&rig, &s.sid, json!({"text": second, "send_id": "second"})).await;
    assert_eq!(out["result"]["ok"], json!(true), "{out}");
    rig.wait("the second", rig::SESSION_WAIT, async |r| {
        (typed(r, second) == 1).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!((typed(&rig, first), typed(&rig, second)), (0, 1));
}

/// The answer of `fleet_answer` from a session on the laptop: whether it failed, and its words.
async fn pass_on(rig: &Rig, sid: &str, answers: Value) -> (bool, String) {
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "fleet_answer",
        "arguments": {"session": sid, "dialog": DIALOG, "answers": answers}}});
    let r = rig.mcp(&call).await;
    let text = r["result"]["content"][0]["text"].as_str();
    let text = text.unwrap_or_else(|| panic!("{r}")).to_owned();
    (r["result"]["isError"] == true, text)
}

/// The answer passed on was taken. If not, whether it got lost or only its confirmation: what the agent
/// did, how the question ended, and whether the model has the answer after all.
async fn took(rig: &Rig, sid: &str, failed: bool, said: &str) {
    if !failed && said.contains("took the answer") {
        return;
    }
    let (since, mut model) = (Instant::now(), None);
    while model.is_none() && since.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(200)).await;
        model = answered(rig).map(|a| (since.elapsed(), a));
    }
    let log = rig::read(&rig.laptop.log);
    let about = [
        ": reply ",
        "answer to a dialog",
        "no text to the dialog",
        "WARN",
    ];
    let log = log.lines().filter(|l| about.iter().any(|a| l.contains(a)));
    let t = rig::read(&rig.laptop.transcript(sid).unwrap());
    let rows = (t.lines()).filter_map(|l| serde_json::from_str::<Value>(l).ok());
    let rows = rows.skip_while(|r| !r["message"]["content"].to_string().contains(DIALOG));
    let rows = rows.map(|r| {
        let (kind, at) = (&r["type"], &r["timestamp"]);
        format!(
            "{at} {kind} {} {}",
            r["message"]["content"], r["toolUseResult"]
        )
    });
    panic!(
        "{said}\n--- the model got, after that: {model:?}\n--- the agent\n{}\n--- the session\n{}",
        log.collect::<Vec<_>>().join("\n"),
        rows.collect::<Vec<_>>().join("\n"),
    );
}

/// A session at its open question, with nothing in front of it.
async fn at_a_question(rig: &Rig, question_hook: bool) -> rig::Session {
    ask_first(&rig.laptop, question_hook);
    asks(rig, "ask", question_hook).await
}

/// [`at_a_question`] in the worktree `name`, once the profile is set up.
async fn asks(rig: &Rig, name: &str, question_hook: bool) -> rig::Session {
    rig.fake.route("/v1/messages", |r: &Recorded, _| {
        let body = r.json();
        let stream = body["stream"].as_bool().unwrap_or(false);
        let asks = user_text(&body).contains(BEGIN) && has_tool(&body, "AskUserQuestion");
        if asks && !body["messages"].to_string().contains(DIALOG) {
            return rig::tool_call(DIALOG, "AskUserQuestion", &question(), stream);
        }
        rig::answer("ok", stream)
    });
    let s = rig.start_session(&worktree(rig, name)).await;
    let (code, out) = reply(rig, &s.sid, json!({ "text": BEGIN })).await;
    assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
    rig.wait("the question", rig::SESSION_WAIT, async |r| {
        let snap = r.view.snapshot().await?;
        let its = snap.sessions.iter().find(|x| x.info.session_id == s.sid)?;
        let hook = its.info.dialog_hook.is_some();
        (its.info.dialog.as_deref() == Some(DIALOG) && hook == question_hook).then_some(())
    })
    .await;
    s
}

/// An update restarts the agent while the question is open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_question_is_answered_after_the_agent_restarted() {
    let Some(_one) = gate().await else { return };
    let mut rig = Rig::new(Setup::default()).await;
    let s = at_a_question(&rig, true).await;
    rig.laptop.stop();
    // Longer than the hook looks for another one.
    tokio::time::sleep(Duration::from_secs(5)).await;
    rig.laptop.start();
    let hooks = |log: &str| log.matches("a hook waits beside a dialog").count();
    rig.wait("the hook to come back", rig::SESSION_WAIT, async |r| {
        (hooks(&rig::read(&r.laptop.log)) == 2).then_some(())
    })
    .await;
    let blue = json!([{"question": QUESTION, "picked": ["Blue"], "note": "a dark one"}]);
    let (failed, said) = pass_on(&rig, &s.sid, blue).await;
    took(&rig, &s.sid, failed, &said).await;
    let got = rig
        .wait("the answer", rig::SESSION_WAIT, async |r| answered(r))
        .await;
    assert!(got.contains("Blue") && got.contains("a dark one"), "{got}");
    let t = rig.laptop.transcript(&s.sid).unwrap();
    assert_eq!(typed(&t, "Blue"), 1, "only the question's result");
}

/// The scripted model: "OWN" has the session run a command that needs a yes, and "SUB" a subagent of
/// its. Each run is a line in the file `ran`.
fn runs_a_command(r: &Recorded) -> Reply {
    let body = r.json();
    let stream = body["stream"].as_bool().unwrap_or(false);
    let (said, all) = (user_text(&body), body["messages"].to_string());
    let run = |id: &str| {
        let input = json!({"command": "echo once >> ran", "description": "Write a line"});
        rig::tool_call(id, "Bash", &input, stream)
    };
    let bash = has_tool(&body, "Bash");
    if bash && said.contains(SUBTASK) && !all.contains("toolu_sub_ran") {
        return run("toolu_sub_ran");
    }
    if bash && said.contains("RUN-IT-YOURSELF") && !all.contains("toolu_own_ran") {
        return run("toolu_own_ran");
    }
    let sub = said.contains("HAVE-IT-RUN") && has_tool(&body, "Agent");
    if sub && !all.contains("toolu_agent") {
        let input = json!({"description": "Write a line", "prompt": SUBTASK,
                           "subagent_type": "general-purpose", "run_in_background": true});
        return rig::tool_call("toolu_agent", "Agent", &input, stream);
    }
    rig::answer("ok", stream)
}

/// The permission prompts of the session that take an answer from a view.
async fn prompts(rig: &Rig, sid: &str) -> Option<Vec<Value>> {
    let path = format!("/fleet/v1/sessions/{sid}/prompt");
    let r = rig.view.req("GET", &path).send().await.ok()?;
    let all: Value = r.json().await.ok()?;
    let all = all["prompts"].as_array()?.clone();
    (!all.is_empty()).then_some(all)
}

/// An update restarts the agent while a permission prompt is open: one that the session shows, and a
/// subagent's, which nothing shows but the views.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_permission_prompt_is_allowed_after_the_agent_restarted() {
    let Some(_one) = gate().await else { return };
    let mut rig = Rig::new(Setup::default()).await;
    rig.fake
        .route("/v1/messages", |r: &Recorded, _| runs_a_command(r));
    ask_first(&rig.laptop, false);
    prompt_hook(&rig.laptop);
    rig.laptop.stop();
    rig.laptop.answers_prompts();
    rig.laptop.start();
    for (name, says) in [("own", "RUN-IT-YOURSELF"), ("subagent", "HAVE-IT-RUN")] {
        let s = rig.start_session(&worktree(&rig, name)).await;
        let (code, out) = reply(&rig, &s.sid, json!({ "text": says })).await;
        assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
        let before = rig
            .wait("the prompt", rig::SESSION_WAIT, async |r| {
                prompts(r, &s.sid).await
            })
            .await;
        rig.laptop.stop();
        // As long as an agent takes to hand over to the next.
        tokio::time::sleep(Duration::from_secs(2)).await;
        rig.laptop.start();
        let hooks = |log: &str| {
            log.matches("a hook came back beside a permission prompt")
                .count()
        };
        let came = if name == "own" { 1 } else { 2 };
        rig.wait("the hook to come back", rig::SESSION_WAIT, async |r| {
            (hooks(&rig::read(&r.laptop.log)) == came).then_some(())
        })
        .await;
        let now = rig
            .wait("the prompt again", rig::SESSION_WAIT, async |r| {
                prompts(r, &s.sid).await
            })
            .await;
        assert_eq!(now, before, "{name}: the same one");
        let ran = s.folder.join("ran");
        assert!(!ran.exists(), "{name}");

        let path = format!("/fleet/v1/sessions/{}/prompt", s.sid);
        let yes = json!({"id": now[0]["id"], "digest": now[0]["digest"], "decision": "allow"});
        let allow = async || {
            let r = rig.view.req("POST", &path).json(&yes).send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        };
        let (code, said) = allow().await;
        assert_eq!(code, 200, "{name}: {said}");
        rig.wait("the command to run", rig::SESSION_WAIT, async |_| {
            ran.exists().then_some(())
        })
        .await;
        let (code, said) = allow().await;
        assert_eq!(code, 409, "{name}: {said}");
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(rig::read(&ran), "once\n", "{name}");
    }
}

/// The processes of `m`'s hooks beside a question, by their ids: the plugin's shell and pooltime.
fn hooks_of(m: &Machine) -> Vec<String> {
    let home = m.fleet.parent().unwrap().display().to_string();
    let out =
        procs::output(std::process::Command::new("ps").args(["-axwwo", "pid=,ppid=,command="]));
    let all = String::from_utf8_lossy(&out.stdout).into_owned();
    let rows: Vec<Vec<&str>> = (all.lines())
        .map(|l| l.split_whitespace().collect())
        .collect();
    let shells = rows
        .iter()
        .filter(|r| r.join(" ").contains(&home) && r.contains(&"dialog-hook"));
    let shells: Vec<&str> = shells.map(|r| r[0]).collect();
    let its = |r: &&Vec<&str>| shells.contains(&r[0]) || shells.contains(&r[1]);
    rows.iter().filter(its).map(|r| r[0].to_owned()).collect()
}

/// However the session ends, nothing goes on waiting for its answer. With no agent, which would let a
/// hook go once the session is back with another beside the same question.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_the_hook_of_a_session_that_is_gone_ends() {
    let Some(_one) = gate().await else { return };
    let mut rig = Rig::new(Setup::default()).await;
    ask_first(&rig.laptop, true);
    for how in ["stopped", "killed"] {
        let s = asks(&rig, how, true).await;
        let row = rig.laptop.row(&s.sid).await.unwrap().unwrap();
        let pid = row["pid"].to_string();
        rig.laptop.stop();
        let hooks = hooks_of(&rig.laptop);
        assert!(hooks.len() >= 2, "{hooks:?}");
        match how {
            "killed" => {
                procs::output(std::process::Command::new("kill").args(["-9", &pid]));
            }
            _ => rig.laptop.cli.stop_session(&s.sid).await.unwrap(),
        }
        rig.wait("its hook to end", rig::SESSION_WAIT, async |r| {
            let now = hooks_of(&r.laptop);
            (!now.iter().any(|h| hooks.contains(h))).then_some(())
        })
        .await;
        rig.laptop.start();
    }
}

/// No hook waits: the question's one text, and never a message.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_an_answer_passed_on_needs_no_hook_for_one_question() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let s = at_a_question(&rig, false).await;
    let blue = json!([{"question": QUESTION, "picked": ["Blue"], "note": "a dark one"}]);
    let (failed, said) = pass_on(&rig, &s.sid, blue).await;
    took(&rig, &s.sid, failed, &said).await;
    let got = rig
        .wait("the answer", rig::SESSION_WAIT, async |r| answered(r))
        .await;
    assert!(got.contains("Blue") && got.contains("a dark one"), "{got}");
    let t = rig.laptop.transcript(&s.sid).unwrap();
    assert_eq!(typed(&t, "Blue"), 1, "only the question's result");
}

/// Something stands in front of the question: Claude Code would keep the text for later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_an_answer_passed_on_never_waits_behind_a_prompt() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let file = prompted(&rig.laptop);
    rig.fake
        .route("/v1/messages", move |r: &Recorded, _| model(r, &file));
    ask_first(&rig.laptop, false);
    let s = at_a_prompt(&rig, false).await;
    let blue = json!([{"question": QUESTION, "picked": ["Blue"]}]);
    let (failed, said) = pass_on(&rig, &s.sid, blue).await;
    assert!(failed && said.ends_with("Nothing was sent."), "{said}");
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(answered(&rig), None);
    let t = rig::read(&rig.laptop.transcript(&s.sid).unwrap());
    assert!(!t.contains("\"content\":\"Blue\""), "it was queued");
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

const LOOKED: &str = "I looked at it.\n\nShall I merge #12?\n\n- Merge now\n- Wait";

/// The owner's answer to what a session asked in its text, as the phone app sends it: it is the next
/// message of its user, whatever that session was told before, also with a command in the background.
/// Never while the session is at work or stopped, and then nothing of it waits for later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_an_answer_to_a_message_is_the_next_one_of_its_user() {
    let Some(_one) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    rig.fake.route("/v1/messages", |r: &Recorded, _| {
        let body = r.json();
        let stream = body["stream"].as_bool().unwrap_or(false);
        let (said, all) = (user_text(&body), body["messages"].to_string());
        for (word, id, behind) in [
            ("WAIT-IT", "toolu_wait", false),
            ("SHELL-IT", "toolu_shell", true),
        ] {
            if said.contains(word) && !all.contains(id) {
                let input = json!({"command": if behind { "sleep 300" } else { "sleep 8" },
                    "description": "Wait", "run_in_background": behind});
                return rig::tool_call(id, "Bash", &input, stream);
            }
        }
        rig::answer(LOOKED, stream)
    });
    let s = rig.start_session(&worktree(&rig, "ask")).await;
    let last = async || {
        let path = format!("/fleet/v1/sessions/{}/peek", s.sid);
        let r = rig.view.req("POST", &path).json(&json!({})).send().await;
        let v: Value = r.unwrap().json().await.unwrap();
        v["result"]["peek"]["last"].clone()
    };
    let body = |id: &str, last: &Value, label: &str| {
        json!({"text": label, "send_id": id, "after": {"id": last["id"], "line": "Shall I merge #12?"},
               "answers": [{"question": "Shall I merge #12?", "picked": [label]}]})
    };
    // Sent until the session takes it: its turn may just be ending.
    let press = async |body: &Value| {
        rig.wait("the answer to be taken", rig::SESSION_WAIT, async |_| {
            let (code, out) = reply(&rig, &s.sid, body.clone()).await;
            (out["code"] != "try_again").then_some((code, out))
        })
        .await
    };
    let answer = |label: &str| format!("You asked: “Shall I merge #12?”\n\n{label}");
    // After a `/clear` it runs another conversation: the question from before is over there.
    let first = last().await;
    let runs = super::clear(&rig, &rig.laptop, &s, "the kiwi conversation").await;
    let (code, out) = press(&body("a-7", &first, "Wait")).await;
    assert_eq!((code, &out["code"]), (409, &json!("moved_on")), "{out}");
    let mut before = last().await;
    for (n, tell) in ["WAIT-IT", "SHELL-IT"].into_iter().enumerate() {
        let (code, out) = reply(&rig, &s.sid, json!({ "text": tell })).await;
        assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
        if n == 1 {
            // At work since the last one.
            let (code, out) = reply(&rig, &s.sid, body("late", &before, "Wait")).await;
            assert_eq!(code, 409, "{out}");
            assert_ne!(out["code"], "not_as_shown", "{out}");
        }
        let asked = rig
            .wait("the question", rig::SESSION_WAIT, async |_| {
                let last = last().await;
                (last["text"] == LOOKED && last["id"] != before["id"]).then_some(last)
            })
            .await;
        let label = ["Yes", "Merge now"][n];
        let id = format!("a-{n}");
        let (code, out) = press(&body(&id, &asked, label)).await;
        assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
        rig.wait("the session to have it", rig::SESSION_WAIT, async |r| {
            let t = rig::read(&r.laptop.transcript(&runs)?);
            let rows = t
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok());
            let mut its = rows.filter(|r| r["message"]["content"] == *answer(label));
            let row = its.next()?;
            assert_eq!(
                (&row["type"], &row["origin"]["kind"]),
                (&json!("user"), &json!("human"))
            );
            assert!(its.next().is_none());
            Some(())
        })
        .await;
        let mut again = body(&id, &asked, label);
        again["tried_ms_ago"] = json!(900);
        let (code, out) = reply(&rig, &s.sid, again).await;
        assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
        let (code, out) = reply(&rig, &s.sid, body("other", &asked, "No")).await;
        assert_eq!(
            (code, &out["code"]),
            (409, &json!("answered_first")),
            "{out}"
        );
        before = rig
            .wait("its next question", rig::SESSION_WAIT, async |_| {
                let last = last().await;
                (last["text"] == LOOKED && last["id"] != asked["id"]).then_some(last)
            })
            .await;
    }
    // A stopped one is left alone.
    let path = format!("/fleet/v1/sessions/{}/stop", s.sid);
    let r = rig.view.req("POST", &path).send().await.unwrap();
    assert!(r.status().is_success());
    let (code, out) = press(&body("a-9", &before, "Wait")).await;
    assert_eq!((code, &out["code"]), (409, &json!("not_as_shown")), "{out}");
    assert_eq!(rig.laptop.job(&s.sid)["queuedPrompt"], Value::Null);
    let t = rig::read(&rig.laptop.transcript(&runs).unwrap());
    assert!(!t.contains("\\n\\nWait\""), "{t}");
}

/// The scripted model: "ASK-IT" starts a command that goes on in the background, then asks; "RUN-IT"
/// has a command run that needs a yes.
fn asks_beside_a_shell(r: &Recorded) -> Reply {
    let body = r.json();
    let stream = body["stream"].as_bool().unwrap_or(false);
    let (said, all) = (user_text(&body), body["messages"].to_string());
    let call = |id: &str, name: &str, input: Value| rig::tool_call(id, name, &input, stream);
    if said.contains("ASK-IT") && has_tool(&body, "AskUserQuestion") {
        if !all.contains("toolu_shell") {
            let input = json!({"command": "sh beat.sh", "description": "Beat",
                "run_in_background": true});
            return call("toolu_shell", "Bash", input);
        }
        if !all.contains(DIALOG) {
            return call(DIALOG, "AskUserQuestion", question());
        }
        return rig::answer("I go on without it.", stream);
    }
    asks_or_plans(r)
}

/// What `list_close_dialog` says to the session `from`: whether it failed, and its words.
async fn closes(rig: &Rig, from: &str, args: Value) -> (bool, String) {
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "list_close_dialog", "arguments": args}});
    let v = rig.mcp_from(from, &call).await;
    let text = v["result"]["content"][0]["text"].as_str();
    let text = text.unwrap_or_else(|| panic!("{v}")).to_owned();
    (v["result"]["isError"] == true, text)
}

/// An assistant closes a question that is over (#462): the session goes on in the same process, with what
/// runs in its background, and reads that nobody answered. A permission prompt it can't close, nor a
/// question that has its answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_question_closed_as_no_longer_needed_lets_its_session_go_on() {
    let Some(_one) = gate().await else { return };
    let setup = Setup {
        messages: true,
        ..Setup::default()
    };
    let rig = Rig::new(setup).await;
    rig.fake
        .route("/v1/messages", |r: &Recorded, _| asks_beside_a_shell(r));
    ask_first(&rig.laptop, true);
    // The shell needs no yes, and the other command does.
    let file = rig.laptop.config.join("settings.json");
    let mut v: Value = serde_json::from_str(&rig::read(&file)).unwrap();
    v["permissions"]["allow"] = json!(["Bash(sh beat.sh)"]);
    std::fs::write(&file, v.to_string()).unwrap();

    // Without a GitHub remote, a folder is a project: all of them in one.
    let shop = worktree(&rig, "shop");
    let assistant = rig.start_session(&shop).await.sid;
    let lists = rig.lists();
    // The project is read a moment after the session is there.
    let project_of = async |id: &str| {
        rig.wait("the session's project", rig::SESSION_WAIT, async |r| {
            let snap = r.view.snapshot().await?;
            let its = snap.sessions.iter().find(|x| x.info.session_id == id)?;
            (!its.info.project.is_empty()).then(|| its.info.project.clone())
        })
        .await
    };
    let project = project_of(&assistant).await;
    let now = pooltime::util::now_ms();
    let list = lists
        .make(&rig::PROFILE[1..], &project, "Shop", now)
        .unwrap()
        .id;
    let running = json!({"assistant": assistant, "running": "on"});
    let r = rig.view.req("POST", &format!("/fleet/v1/lists/{list}"));
    assert!(r.json(&running).send().await.unwrap().status().is_success());

    let s = rig.start_session(&shop).await;
    // It ends with its folder, and by itself: stopping Claude Code leaves it running.
    let script = "i=0\nwhile [ -e beat.sh ] && [ $((i += 1)) -lt 1800 ] && sleep 1; do echo on >> beats; done\n";
    std::fs::write(s.folder.join("beat.sh"), script).unwrap();
    let (code, out) = reply(&rig, &s.sid, json!({ "text": "ASK-IT" })).await;
    assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
    let beats = || rig::read(&s.folder.join("beats")).lines().count();
    rig.wait(
        "the question beside the shell",
        rig::SESSION_WAIT,
        async |r| {
            let snap = r.view.snapshot().await?;
            let its = snap.sessions.iter().find(|x| x.info.session_id == s.sid)?;
            (its.info.dialog_hook.as_deref() == Some(DIALOG) && s.folder.join("beats").exists())
                .then_some(())
        },
    )
    .await;
    assert_eq!(project_of(&s.sid).await, project);
    let pid = async || rig.laptop.row(&s.sid).await.unwrap().unwrap()["pid"].clone();
    let before = pid().await;

    let (failed, said) = closes(&rig, &assistant, json!({"session": s.sid})).await;
    assert!(
        !failed && said.contains(DIALOG) && said.contains(QUESTION),
        "{said}"
    );
    assert_eq!(answered(&rig), None, "only looked at");
    let why = "the page was dropped";
    let args = json!({"session": s.sid, "dialog": DIALOG, "why": why});
    let (failed, said) = closes(&rig, &assistant, args.clone()).await;
    assert!(!failed && said.contains("the session goes on"), "{said}");
    rig.wait("the session to go on", rig::SESSION_WAIT, async |r| {
        let t = rig::read(&r.laptop.transcript(&s.sid)?);
        t.contains("I go on without it.").then_some(())
    })
    .await;
    let (error, told) = result_of(&rig, &s.sid, DIALOG).unwrap();
    eprintln!("it was told: {told}");
    assert!(error && told.contains("Nobody answered this question") && told.contains(why));
    assert!(told.contains("not your user's answer"), "{told}");
    assert_eq!(pid().await, before, "the same process");
    let then = beats();
    rig.wait("its shell to go on", rig::SESSION_WAIT, async |_| {
        (beats() > then + 1).then_some(())
    })
    .await;
    let closed = lists.closings(&list).unwrap();
    assert!(matches!(&closed[..], [c] if c.sure && c.why == why && c.asked == QUESTION));

    // It is over: there is nothing to close a second time.
    let (failed, said) = closes(&rig, &assistant, args).await;
    assert!(failed && said.ends_with("Nothing was closed."), "{said}");

    // A permission prompt is only its owner's.
    let p = rig.start_session(&shop).await;
    let (code, out) = reply(&rig, &p.sid, json!({ "text": "RUN-IT" })).await;
    assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
    rig.wait("the prompt", rig::SESSION_WAIT, async |r| {
        let snap = r.view.snapshot().await?;
        let its = snap.sessions.iter().find(|x| x.info.session_id == p.sid)?;
        let needs = its.info.needs.as_deref()?;
        needs.starts_with("approve Bash").then_some(())
    })
    .await;
    prompt_is_up(&rig, &p.sid).await;
    let args = json!({"session": p.sid, "dialog": "toolu_run", "why": why});
    let (failed, said) = closes(&rig, &assistant, args).await;
    assert!(failed && said.contains("only your user's"), "{said}");
    assert_eq!(result_of(&rig, &p.sid, "toolu_run"), None);
    assert!(!p.folder.join("ran").exists());
}
