//! What Claude Code says of a session that asks something: never `idle`. The agent goes by that where
//! the transcript says something else ([`pooltime::fleet::agent::dialogs`]): were it wrong, a message
//! would go out over an open question.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use pooltime::fleet::claude::ClaudeCli;
use serde_json::{json, Value};

use super::{answer, event, profile, repo_in, trust, until, Term};
use crate::support::fake_anthropic::{FakeAnthropic, Recorded, Reply};

/// How long each session is looked at once it asks.
const LOOK: Duration = Duration::from_secs(8);

/// One message with all these calls, each an id, a tool and its input.
fn calls(all: &[(&str, &str, Value)], stream: bool) -> Reply {
    let usage = json!({"input_tokens": 1, "output_tokens": 1});
    let id = format!("msg_{}", all[0].0);
    if !stream {
        let of = |(id, name, input): &(&str, &str, Value)| json!({"type": "tool_use", "id": id, "name": name, "input": input});
        let content: Vec<Value> = all.iter().map(of).collect();
        return Reply::json(
            200,
            &json!({"id": id, "type": "message", "role": "assistant", "model": "claude",
                    "content": content, "stop_reason": "tool_use", "usage": usage}),
        );
    }
    let mut out = vec![event(
        "message_start",
        json!({"type": "message_start", "message": {"id": id, "type": "message",
               "role": "assistant", "model": "claude", "content": [], "usage": usage}}),
    )];
    for (i, (id, name, input)) in all.iter().enumerate() {
        out.push(event(
            "content_block_start",
            json!({"type": "content_block_start", "index": i,
                   "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}),
        ));
        out.push(event(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": i,
                   "delta": {"type": "input_json_delta", "partial_json": input.to_string()}}),
        ));
        out.push(event(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": i}),
        ));
    }
    out.push(event(
        "message_delta",
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"},
               "usage": {"output_tokens": 1}}),
    ));
    out.push(event("message_stop", json!({"type": "message_stop"})));
    Reply::sse(out)
}

/// The scripted model: each session asks what its first message names, and a subagent what its task does.
fn model(r: &Recorded) -> Reply {
    let body = r.json();
    let stream = body["stream"].as_bool().unwrap_or(false);
    let (all, tools) = (body["messages"].to_string(), body["tools"].to_string());
    let has = |name: &str| tools.contains(&format!("\"name\":\"{name}\""));
    let question = json!({"questions": [{"question": "Which color?", "header": "Color",
        "multiSelect": false, "options": [{"label": "Red", "description": "Warm"},
                                          {"label": "Blue", "description": "Cold"}]}]});
    let bash = |what: &str| json!({"command": format!("echo {what} >> ran"), "description": "Write a line"});
    let said = |what: &str| all.contains(what);
    let once = |id: &str| !all.contains(id);
    // The session's own messages have the task too, in the call that starts the subagent.
    let sub = !said("CASE-");
    if sub && said("TASK-ASK") && has("AskUserQuestion") && once("toolu_subq") {
        return calls(&[("toolu_subq", "AskUserQuestion", question)], stream);
    }
    if sub && said("TASK-RUN") && has("Bash") && once("toolu_subrun") {
        return calls(&[("toolu_subrun", "Bash", bash("sub"))], stream);
    }
    if said("CASE-ALONE") && has("AskUserQuestion") && once("toolu_alone") {
        return calls(&[("toolu_alone", "AskUserQuestion", question)], stream);
    }
    if said("CASE-BESIDE") && has("AskUserQuestion") && once("toolu_beside") {
        let list = || json!({"pattern": "*.md"});
        let all = [
            ("toolu_glob1", "Glob", list()),
            ("toolu_glob2", "Glob", list()),
            ("toolu_beside", "AskUserQuestion", question),
        ];
        return calls(&all, stream);
    }
    if said("CASE-PLAN") && once("toolu_plan") && has("Bash") {
        if once("toolu_enter") {
            return calls(&[("toolu_enter", "EnterPlanMode", json!({}))], stream);
        }
        if once("toolu_write") {
            // Claude Code names the plan's file.
            let at = all.find("/plans/").expect("a plan's file");
            let ends = |c: char| c.is_whitespace() || matches!(c, '`' | '"');
            let from = all[..at].rfind(ends).unwrap() + 1;
            let file = &all[from..at + all[at..].find(".md").unwrap() + 3];
            let input = json!({"file_path": file, "content": "1. Do it."});
            return calls(&[("toolu_write", "Write", input)], stream);
        }
        return calls(&[("toolu_plan", "ExitPlanMode", json!({}))], stream);
    }
    if said("CASE-PROMPT") && has("Bash") && once("toolu_prompt") {
        return calls(&[("toolu_prompt", "Bash", bash("own"))], stream);
    }
    for (case, task, id) in [
        ("CASE-SUB-RUN", "TASK-RUN", "toolu_agent_run"),
        ("CASE-SUB-ASK", "TASK-ASK", "toolu_agent_ask"),
    ] {
        if said(case) && has("Agent") && once(id) {
            let input = json!({"description": "A task", "prompt": task,
                               "subagent_type": "general-purpose", "run_in_background": true});
            return calls(&[(id, "Agent", input)], stream);
        }
    }
    answer(stream)
}

/// What the hook beside each dialog was told, by session.
fn asked(file: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    (text.lines().filter_map(|l| serde_json::from_str(l).ok())).collect()
}

/// Every status that the session has for `time`.
async fn seen(cli: &ClaudeCli, sid: &str, time: Duration) -> BTreeSet<String> {
    let end = Instant::now() + time;
    let mut all = BTreeSet::new();
    while Instant::now() < end {
        if let Ok(rows) = cli.list().await {
            if let Some(s) = rows.iter().find(|s| s.session_id == sid) {
                all.insert(format!("{:?} / {:?}", s.status, s.waiting_for));
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    all
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claude_code_is_never_idle_at_what_it_asks() {
    if std::env::var_os("POOLTIME_CLAUDE_COMPAT").is_none() {
        return;
    }
    let fake = FakeAnthropic::start().await;
    fake.route("/v1/messages", |r, _| model(r));
    let dir = tempfile::tempdir().unwrap();
    let (config, cli, _supervisor) = profile(dir.path(), &fake);
    let repo = repo_in(dir.path(), "repo");
    trust(&config, &[&repo]);
    let file = dir.path().join("asked");
    // As the plugin's: it waits beside what is asked, and never answers.
    let hook = format!("(cat; echo) >> '{}'; sleep 300", file.display());
    let settings = config.join("settings.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    v["permissions"] = json!({"defaultMode": "default"});
    v["hooks"] = json!({"PermissionRequest": [{"matcher": "^(?!EnterPlanMode$|Write$)", "hooks": [
        {"type": "command", "command": hook, "timeout": 600}]}]});
    std::fs::write(&settings, v.to_string()).unwrap();

    let cases = ["ALONE", "BESIDE", "PLAN", "PROMPT", "SUB-RUN", "SUB-ASK"];
    let mut sessions = Vec::new();
    for case in cases {
        let d = cli.dispatch(&repo, case, &format!("CASE-{case}")).await;
        sessions.push((case, d.expect("claude --bg")));
    }
    let of = |sid: &str| asked(&file).into_iter().find(|h| h["session_id"] == sid);
    let looks = sessions.iter().map(|(case, d)| async {
        let end = Instant::now() + Duration::from_secs(90);
        let mut asks = None;
        while asks.is_none() && Instant::now() < end {
            asks = of(&d.session_id);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let seen = seen(&cli, &d.session_id, LOOK).await;
        (*case, asks, seen)
    });
    let (mut idle, mut quiet, mut unsaid) = (Vec::new(), Vec::new(), Vec::new());
    for (case, asks, seen) in futures_util::future::join_all(looks).await {
        let sub = asks.as_ref().is_some_and(|a| !a["agent_id"].is_null());
        let tool = asks.as_ref().map(|a| a["tool_name"].to_string());
        println!("{case}: asks {tool:?}, a subagent's: {sub}, says {seen:?}");
        if !case.starts_with("SUB") {
            if asks.is_none() || sub {
                quiet.push(case);
            }
            if seen.iter().any(|s| s.contains("Idle")) {
                idle.push(case);
            }
            if !seen.iter().any(|s| s.contains("Waiting")) {
                unsaid.push(case);
            }
        }
    }
    assert!(quiet.is_empty(), "never asked: {quiet:?}");
    assert!(unsaid.is_empty(), "not said to wait: {unsaid:?}");
    assert!(idle.is_empty(), "idle at an open dialog: {idle:?}");

    // Started again with its question open, after it was stopped and after its process was killed: the
    // question is gone then. Were it asked again, the session would have to say so.
    let mut again = Vec::new();
    for (i, how) in ["stopped", "killed"].into_iter().enumerate() {
        let d = &sessions[i].1;
        match how {
            "stopped" => cli.stop_session(&d.session_id).await.expect("stop"),
            _ => {
                let rows = cli.list().await.unwrap();
                let pid = rows.iter().find(|s| s.session_id == d.session_id);
                let pid = pid.and_then(|s| s.pid).expect("its process");
                let kill = std::process::Command::new("kill")
                    .args(["-9", &pid.to_string()])
                    .status();
                assert!(kill.unwrap().success());
            }
        }
        let before = asked(&file).len();
        let t = Term::start(&config, &repo, &["attach", &d.job_id]);
        let row = until("the session to run again", async || {
            let rows = cli.list().await.ok()?;
            let its = rows.into_iter().find(|s| s.session_id == d.session_id);
            its.filter(|s| s.status.is_some())
        })
        .await;
        let after = seen(&cli, &d.session_id, LOOK / 2).await;
        // It may run under another of its ids now.
        let its = |h: &Value| h["session_id"].as_str().is_some_and(|id| row.is(id));
        let asks = asked(&file)[before..].iter().any(its);
        println!("{how} and resumed: asks again: {asks}, says {after:?}");
        t.close();
        if asks && after.iter().any(|s| s.contains("Idle")) {
            again.push(how);
        }
    }
    assert!(again.is_empty(), "idle though it asks again: {again:?}");
    for (_, d) in &sessions {
        let _ = cli.stop_session(&d.session_id).await;
        let _ = cli.remove_session(&d.session_id).await;
    }
}
