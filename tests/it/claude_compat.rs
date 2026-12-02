//! Real Claude Code against the internals the agent reads (`claude agents --json`, a `--bg`
//! session's `state.json`, stop and remove), answered by the fake upstream so no model is called.
//! Runs only with `POOLTIME_CLAUDE_COMPAT=1` (the compat CI job): it needs `claude` on `PATH` and
//! starts Claude Code's background supervisor for a temporary config dir.

use std::time::{Duration, Instant};

use pooltime::fleet::claude::ClaudeCli;
use pooltime::fleet::proto::SessionStatus;
use serde_json::json;

use crate::support::fake_anthropic::{FakeAnthropic, Reply};

fn event(name: &str, data: serde_json::Value) -> (Duration, String) {
    (Duration::ZERO, format!("event: {name}\ndata: {data}\n\n"))
}

/// A one-word answer, streamed or not as asked.
fn answer(stream: bool) -> Reply {
    let usage = json!({"input_tokens": 1, "output_tokens": 1});
    if !stream {
        return Reply::json(
            200,
            &json!({"id": "msg_c", "type": "message", "role": "assistant", "model": "claude",
                    "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
                    "usage": usage}),
        );
    }
    Reply::sse(vec![
        event(
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_c", "type": "message",
                   "role": "assistant", "model": "claude", "content": [], "usage": usage}}),
        ),
        event(
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "text", "text": ""}}),
        ),
        event(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "text_delta", "text": "ok"}}),
        ),
        event(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        event(
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                   "usage": {"output_tokens": 1}}),
        ),
        event("message_stop", json!({"type": "message_stop"})),
    ])
}

async fn until<T>(what: &str, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::test]
async fn real_claude_code_matches_what_the_agent_reads() {
    if std::env::var_os("POOLTIME_CLAUDE_COMPAT").is_none() {
        return;
    }
    let fake = FakeAnthropic::start().await;
    fake.route("/v1/messages", |r, _| {
        answer(r.json()["stream"].as_bool().unwrap_or(false))
    });
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("claude");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    let repo = repo.canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    std::fs::write(
        config.join("settings.json"),
        json!({"env": {"ANTHROPIC_BASE_URL": fake.url(), "ANTHROPIC_AUTH_TOKEN": "compat"}})
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        config.join(".claude.json"),
        json!({"hasCompletedOnboarding": true,
               "projects": {repo.to_string_lossy(): {"hasTrustDialogAccepted": true}}})
        .to_string(),
    )
    .unwrap();
    let mut cli = ClaudeCli::new(vec!["claude".into()]);
    cli.config_dir = Some(config.clone());
    cli.env
        .insert("CLAUDE_CONFIG_DIR".into(), config.to_string_lossy().into());

    assert!(cli.list().await.expect("claude agents --json").is_empty());
    let d = cli
        .dispatch(&repo, "compat", "say ok")
        .await
        .expect("claude --bg");
    let row = until("the session in claude agents --json", async || {
        cli.list()
            .await
            .ok()?
            .into_iter()
            .find(|s| s.session_id == d.session_id)
    })
    .await;
    assert!(!row.degraded, "state.json no longer parses: {row:?}");
    // The turn reaches the gateway and ends; state.json carries the answer and the idle status.
    let row = until("the session to answer and wait", async || {
        let rows = cli.list().await.ok()?;
        rows.into_iter().find(|s| {
            s.session_id == d.session_id
                && s.status == Some(SessionStatus::Idle)
                && s.detail.as_deref() == Some("ok")
        })
    })
    .await;
    assert!(!row.degraded, "state.json no longer parses: {row:?}");
    assert!(row.created_at.is_some(), "no createdAt: {row:?}");
    let auth = fake.requests_to("/v1/messages")[0]
        .header("authorization")
        .map(str::to_owned);
    assert_eq!(
        auth.as_deref(),
        Some("Bearer compat"),
        "the gateway env was not used"
    );
    cli.stop_session(&d.session_id).await.expect("stop");
    cli.remove_session(&d.session_id).await.expect("remove");
    until("the session to go", async || {
        let rows = cli.list().await.ok()?;
        (!rows.iter().any(|s| s.session_id == d.session_id)).then_some(())
    })
    .await;
    // The supervisor this config dir started.
    let _ = std::process::Command::new("claude")
        .args(["daemon", "stop", "--any"])
        .env("CLAUDE_CONFIG_DIR", &config)
        .status();
}
