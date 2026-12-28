use super::*;
use crate::fleet::claude::actions::APPROVE_PROJECT_MCP;
use serde_json::json;

fn strs(v: &[Value]) -> Vec<&str> {
    v.iter().map(|x| x.as_str().unwrap()).collect()
}

#[test]
fn a_flag_is_replaced_in_every_form_and_others_keep_their_order() {
    let flags = vec![
        json!("--name=x"),
        json!("--model"),
        json!("haiku"),
        json!("--effort=low"),
        json!("--verbose"),
    ];
    let out = with_flag(flags.clone(), "--model", Some("sonnet"));
    assert_eq!(
        strs(&out),
        ["--name=x", "--effort=low", "--verbose", "--model", "sonnet"]
    );
    let out = with_flag(out, "--effort", Some("max"));
    assert_eq!(
        strs(&out),
        [
            "--name=x",
            "--verbose",
            "--model",
            "sonnet",
            "--effort",
            "max"
        ]
    );
    // Removing, and a bare flag at the end or before another flag.
    assert_eq!(
        strs(&with_flag(flags, "--model", None)),
        ["--name=x", "--effort=low", "--verbose"]
    );
    assert_eq!(
        strs(&with_flag(
            vec![json!("--model"), json!("--verbose")],
            "--model",
            None
        )),
        ["--verbose"]
    );
    assert!(with_flag(vec![], "--effort", None).is_empty());
}

#[test]
fn a_flag_value_is_read_in_either_form() {
    let f = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        flag_value(&f(&["--name=x", "--model", "opus"]), "--model").as_deref(),
        Some("opus")
    );
    assert_eq!(
        flag_value(&f(&["--effort=high"]), "--effort").as_deref(),
        Some("high")
    );
    assert_eq!(flag_value(&f(&["--model", "--x"]), "--model"), None);
    assert_eq!(flag_value(&f(&["--model"]), "--model"), None);
    assert_eq!(flag_value(&f(&[]), "--effort"), None);
}

#[test]
fn values_are_checked() {
    assert!(check(Some("sonnet"), None).is_ok());
    assert!(check(Some("default"), Some("default")).is_ok());
    assert!(check(None, Some("xhigh")).is_ok());
    assert!(check(None, None).is_err());
    assert!(check(Some("--help"), None).is_err());
    assert!(check(None, Some("ultra")).is_err());
}

fn assistant(model: &str, effort: Option<&str>, sidechain: bool) -> String {
    let mut row = json!({
        "type": "assistant",
        "isSidechain": sidechain,
        "message": {"role": "assistant", "model": model, "content": []},
    });
    if let Some(e) = effort {
        row["effort"] = json!(e);
    }
    row.to_string()
}

#[test]
fn the_last_answer_skips_subagents_and_placeholders() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("s.jsonl");
    let lines = [
        assistant("claude-haiku-5-5", Some("medium"), false),
        json!({"type": "user", "message": {"role": "user", "content": "/effort high"}}).to_string(),
        assistant("claude-sonnet-5-5", Some("high"), false),
        assistant("claude-haiku-5-5", Some("low"), true),
        assistant("<synthetic>", None, false),
        "not json".to_owned(),
    ];
    std::fs::write(&t, lines.join("\n") + "\n").unwrap();
    assert_eq!(
        last_answer(&t),
        Answer {
            model: Some("claude-sonnet-5-5".into()),
            effort: Some("high".into()),
            context: None,
        }
    );
    // A new answer is seen (the cache keys on length and mtime).
    let mut more = std::fs::read_to_string(&t).unwrap();
    more.push_str(&assistant("claude-opus-5-5", None, false));
    more.push('\n');
    std::fs::write(&t, more).unwrap();
    assert_eq!(
        last_answer(&t),
        Answer {
            model: Some("claude-opus-5-5".into()),
            effort: None,
            context: None,
        }
    );
    assert_eq!(last_answer(&dir.path().join("none")), Answer::default());
}

#[test]
fn an_answer_far_from_the_end_is_found_with_the_wider_read() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("s.jsonl");
    let filler = json!({"type": "user", "message": {"content": "x".repeat(1000)}}).to_string();
    let mut text = assistant("claude-fable-5-2", Some("max"), false) + "\n";
    for _ in 0..400 {
        text.push_str(&filler);
        text.push('\n');
    }
    assert!(text.len() as u64 > TAIL);
    std::fs::write(&t, text).unwrap();
    assert_eq!(last_answer(&t).model.as_deref(), Some("claude-fable-5-2"));
}

#[test]
fn info_reads_flags_env_and_answer() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("s.jsonl");
    std::fs::write(&t, assistant("claude-opus-5-5", Some("high"), false) + "\n").unwrap();
    let job = super::super::state::parse(
        &json!({
            "respawnFlags": ["--name=n", "--effort", "high", "--model", "opus"],
            "providerEnv": {"CLAUDE_CODE_EFFORT_LEVEL": "low"},
        })
        .to_string(),
    )
    .unwrap();
    let got = info("sid-info", Some(&job), Some(&t), Tuned::default());
    assert_eq!(
        got,
        ModelInfo {
            model: Some("claude-opus-5-5".into()),
            effort: Some("high".into()),
            model_flag: Some("opus".into()),
            effort_flag: Some("high".into()),
            effort_fixed_by: Some("CLAUDE_CODE_EFFORT_LEVEL".into()),
            pending: None,
            context_tokens: None,
        }
    );
    assert_eq!(
        info("sid-none", None, None, Tuned::default()),
        ModelInfo::default()
    );
}

/// A fake `claude`: logs its argv, serves `agents.json`, fails `stop` of job `boom`.
struct Fake {
    dir: tempfile::TempDir,
    sid: String,
    job: String,
}

impl Fake {
    fn new(job: &str, sid: &str, state: &str, running: bool) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("claude.sh"),
            r#"echo "$*" >> "$FAKE_DIR/calls.log"
case "$1" in
  agents) cat "$FAKE_DIR/agents.json" ;;
  stop) [ "$2" = "boom" ] && { echo "no such job" >&2; exit 3; }; true ;;
  respawn) [ -n "$SLOW_RESPAWN" ] && sleep "$SLOW_RESPAWN"; true ;;
esac
"#,
        )
        .unwrap();
        let jobdir = dir.path().join("cfg/jobs").join(job);
        std::fs::create_dir_all(&jobdir).unwrap();
        std::fs::write(
            jobdir.join("state.json"),
            json!({
                "sessionId": sid,
                "state": state,
                "respawnFlags": ["--name=n", "--model", "haiku"],
                "keep": 1,
            })
            .to_string(),
        )
        .unwrap();
        let f = Fake {
            dir,
            sid: sid.to_owned(),
            job: job.to_owned(),
        };
        f.set_state(state, running);
        f
    }

    /// The listing's row: a running one is `busy` while working, else `idle`.
    fn set_state(&self, state: &str, running: bool) {
        let status = if state == "working" { "busy" } else { "idle" };
        self.set_row(state, running.then_some(status));
    }

    /// The listing's row, running with `status` when given (stopped without).
    fn set_row(&self, state: &str, status: Option<&str>) {
        let mut row = json!({
            "id": self.job, "sessionId": self.sid, "name": "n", "cwd": "/r",
            "kind": "background", "state": state,
        });
        if let Some(st) = status {
            row["pid"] = json!(4_000_000);
            row["status"] = json!(st);
        }
        std::fs::write(
            self.dir.path().join("agents.json"),
            json!([row]).to_string(),
        )
        .unwrap();
    }

    /// Change the job's `state.json`.
    fn edit_job(&self, f: impl FnOnce(&mut serde_json::Map<String, Value>)) {
        let p = self
            .dir
            .path()
            .join("cfg/jobs")
            .join(&self.job)
            .join("state.json");
        let mut v = self.state();
        f(v.as_object_mut().unwrap());
        std::fs::write(p, v.to_string()).unwrap();
    }

    fn cli(&self) -> ClaudeCli {
        let mut cli = ClaudeCli::new(vec![
            "sh".into(),
            self.dir.path().join("claude.sh").display().to_string(),
        ]);
        cli.env
            .insert("FAKE_DIR".into(), self.dir.path().display().to_string());
        cli.config_dir = Some(self.dir.path().join("cfg"));
        cli
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("calls.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.starts_with("agents"))
            .map(str::to_owned)
            .collect()
    }

    /// [`Fake::calls`] once there are `n` (a restart may carry on after the change answers).
    async fn calls_after(&self, n: usize) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while self.calls().len() < n && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.calls()
    }

    fn state(&self) -> Value {
        let p = self
            .dir
            .path()
            .join("cfg/jobs")
            .join(&self.job)
            .join("state.json");
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    fn flags(&self) -> Vec<String> {
        self.state()["respawnFlags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    }
}

#[tokio::test]
async fn a_stopped_session_only_gets_new_flags() {
    let f = Fake::new(
        "a1b2c3d4",
        "a1b2c3d4-0000-0000-0000-00000000000a",
        "done",
        false,
    );
    let got = f
        .cli()
        .set_model(&f.sid, Some("sonnet"), Some("low"), false)
        .await;
    assert_eq!(got.unwrap(), model_change::NEXT_START);
    assert_eq!(
        f.flags(),
        ["--name=n", "--model", "sonnet", "--effort", "low"]
    );
    assert_eq!(f.state()["keep"], 1);
    assert!(f.calls().is_empty(), "{:?}", f.calls());
}

#[tokio::test]
async fn an_idle_running_session_is_stopped_patched_and_restarted() {
    let f = Fake::new(
        "b1b2c3d4",
        "b1b2c3d4-0000-0000-0000-00000000000b",
        "done",
        true,
    );
    let got = f
        .cli()
        .set_model(&f.sid, Some("default"), Some("max"), false)
        .await;
    assert_eq!(got.unwrap(), model_change::APPLIED);
    assert_eq!(
        f.flags(),
        ["--name=n", "--effort", "max", APPROVE_PROJECT_MCP]
    );
    assert_eq!(
        f.calls_after(2).await,
        ["stop b1b2c3d4", "respawn b1b2c3d4"]
    );
}

#[tokio::test]
async fn a_change_mid_turn_waits_for_the_turn_to_end() {
    let f = Fake::new(
        "c1b2c3d4",
        "c1b2c3d4-0000-0000-0000-00000000000c",
        "working",
        true,
    );
    let cli = f.cli();
    let got = cli.set_model(&f.sid, Some("opus"), None, false).await;
    assert_eq!(got.unwrap(), model_change::AFTER_TURN);
    assert_eq!(f.flags(), ["--name=n", "--model", "haiku"]);
    assert!(f.calls().is_empty());
    let pending = cli.list().await.unwrap()[0]
        .model_info
        .clone()
        .unwrap()
        .pending
        .unwrap();
    assert_eq!(pending.model.as_deref(), Some("opus"));
    assert_eq!(pending.error, None);

    // Still working: nothing happens.
    cli.apply_pending(&cli.list().await.unwrap());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(f.calls().is_empty());

    f.set_state("done", true);
    cli.apply_pending(&cli.list().await.unwrap());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while pending_of(&f.sid).is_some() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(pending_of(&f.sid), None);
    assert_eq!(
        f.flags(),
        ["--name=n", "--model", "opus", APPROVE_PROJECT_MCP]
    );
    assert_eq!(
        f.calls_after(2).await,
        ["stop c1b2c3d4", "respawn c1b2c3d4"]
    );
}

#[tokio::test]
async fn a_failed_change_after_the_turn_is_kept_with_its_error() {
    let f = Fake::new(
        "boom",
        "d1b2c3d4-0000-0000-0000-00000000000d",
        "working",
        true,
    );
    let cli = f.cli();
    assert_eq!(
        cli.set_model(&f.sid, None, Some("high"), false)
            .await
            .unwrap(),
        model_change::AFTER_TURN
    );
    f.set_state("done", true);
    cli.apply_pending(&cli.list().await.unwrap());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while pending_of(&f.sid).is_some_and(|p| p.error.is_none())
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let p = pending_of(&f.sid).unwrap();
    assert!(p.error.unwrap().contains("no such job"));
    assert_eq!(p.effort.as_deref(), Some("high"));
    // Not tried again.
    cli.apply_pending(&cli.list().await.unwrap());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(f.calls(), ["stop boom"]);
    // A new choice replaces it.
    f.set_state("done", false);
    assert_eq!(
        cli.set_model(&f.sid, None, Some("low"), false)
            .await
            .unwrap(),
        model_change::NEXT_START
    );
    assert_eq!(pending_of(&f.sid), None);
}

#[tokio::test]
async fn bad_values_and_unknown_sessions_are_refused() {
    let f = Fake::new(
        "e1b2c3d4",
        "e1b2c3d4-0000-0000-0000-00000000000e",
        "done",
        false,
    );
    let cli = f.cli();
    assert!(cli
        .set_model(&f.sid, Some("a b"), None, false)
        .await
        .is_err());
    assert!(cli
        .set_model(&f.sid, None, Some("huge"), false)
        .await
        .is_err());
    assert!(cli.set_model(&f.sid, None, None, false).await.is_err());
    assert!(cli
        .set_model("unknown", Some("opus"), None, false)
        .await
        .is_err());
    assert_eq!(f.flags(), ["--name=n", "--model", "haiku"]);
}

#[tokio::test]
async fn background_work_after_the_turn_makes_the_change_wait() {
    let f = Fake::new(
        "f1b2c3d4",
        "f1b2c3d4-0000-0000-0000-00000000000f",
        "done",
        true,
    );
    f.edit_job(|o| {
        o.insert(
            "inFlight".into(),
            json!({"tasks": 1, "queued": 0, "kinds": ["local_bash"]}),
        );
    });
    let cli = f.cli();
    assert_eq!(
        cli.set_model(&f.sid, Some("opus"), None, false)
            .await
            .unwrap(),
        model_change::AFTER_TURN
    );
    assert!(f.calls().is_empty());
    // Still running: not applied.
    cli.apply_pending(&cli.list().await.unwrap());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(f.calls().is_empty());
    // Done: applied.
    f.edit_job(|o| {
        o.remove("inFlight");
    });
    cli.apply_pending(&cli.list().await.unwrap());
    assert_eq!(
        f.calls_after(2).await,
        ["stop f1b2c3d4", "respawn f1b2c3d4"]
    );
}

#[tokio::test]
async fn a_scheduled_wake_up_is_not_restarted_away() {
    let f = Fake::new(
        "a2b2c3d4",
        "a2b2c3d4-0000-0000-0000-00000000000a",
        "done",
        true,
    );
    f.edit_job(|o| {
        o.insert(
            "inFlight".into(),
            json!({"tasks": 1, "queued": 0, "kinds": ["session_cron"]}),
        );
    });
    let err = f
        .cli()
        .set_model(&f.sid, Some("opus"), None, false)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("scheduled wake-up"), "{err}");
    assert!(f.calls().is_empty());
    assert_eq!(f.flags(), ["--name=n", "--model", "haiku"]);
}

#[tokio::test]
async fn a_session_claude_calls_working_but_that_sits_idle_is_changed_at_once() {
    let f = Fake::new(
        "b2b2c3d4",
        "b2b2c3d4-0000-0000-0000-00000000000b",
        "working",
        true,
    );
    // `working`, but not busy, nothing in flight and no recent transcript: idle.
    f.set_row("working", Some("idle"));
    let got = f
        .cli()
        .set_model(&f.sid, None, Some("low"), false)
        .await
        .unwrap();
    assert_eq!(got, model_change::APPLIED);
    assert_eq!(
        f.calls_after(2).await,
        ["stop b2b2c3d4", "respawn b2b2c3d4"]
    );
}

#[tokio::test]
async fn a_reply_just_sent_or_a_fresh_transcript_counts_as_a_turn() {
    let f = Fake::new(
        "c2b2c3d4",
        "c2b2c3d4-0000-0000-0000-00000000000c",
        "done",
        true,
    );
    note_reply(&f.sid);
    assert_eq!(
        f.cli()
            .set_model(&f.sid, Some("opus"), None, false)
            .await
            .unwrap(),
        model_change::AFTER_TURN
    );
    let g = Fake::new(
        "d2b2c3d4",
        "d2b2c3d4-0000-0000-0000-00000000000d",
        "done",
        true,
    );
    let t = g.dir.path().join("t.jsonl");
    std::fs::write(&t, "{}\n").unwrap();
    g.edit_job(|o| {
        o.insert("linkScanPath".into(), json!(t.display().to_string()));
    });
    assert_eq!(
        g.cli()
            .set_model(&g.sid, Some("opus"), None, false)
            .await
            .unwrap(),
        model_change::AFTER_TURN
    );
    assert!(f.calls().is_empty() && g.calls().is_empty());
}

#[tokio::test]
async fn a_restart_that_carries_on_keeps_the_session_marked_as_restarting() {
    let f = Fake::new(
        "e2b2c3d4",
        "e2b2c3d4-0000-0000-0000-00000000000e",
        "done",
        true,
    );
    let mut cli = f.cli();
    cli.env.insert("SLOW_RESPAWN".into(), "1".into());
    assert_eq!(
        cli.set_model(&f.sid, Some("opus"), None, false)
            .await
            .unwrap(),
        model_change::APPLIED
    );
    // RESTART_WAIT (300 ms in tests) passed; the respawn still runs, and a move would wait.
    assert!(super::super::lock::is_restarting(&f.sid));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while super::super::lock::is_restarting(&f.sid) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!super::super::lock::is_restarting(&f.sid));
}

#[tokio::test]
async fn a_change_that_waited_too_long_fails_instead_of_lapsing() {
    let f = Fake::new(
        "f2b2c3d4",
        "f2b2c3d4-0000-0000-0000-00000000000f",
        "working",
        true,
    );
    let cli = f.cli();
    assert_eq!(
        cli.set_model(&f.sid, Some("opus"), None, false)
            .await
            .unwrap(),
        model_change::AFTER_TURN
    );
    pending().get_mut(&f.sid).unwrap().since -= PENDING_KEPT_MS;
    cli.apply_pending(&cli.list().await.unwrap());
    let p = pending_of(&f.sid).unwrap();
    assert!(p.error.unwrap().contains("stayed busy"));
    assert!(f.calls().is_empty());
}

/// `claude respawn` is under way (a message woke it), its process not listed yet: a change
/// written now could miss that start, or be lost in it.
#[tokio::test]
async fn a_change_while_the_session_starts_waits_for_it() {
    let f = Fake::new(
        "b7b2c3d4",
        "b7b2c3d4-0000-0000-0000-00000000000b",
        "done",
        false,
    );
    let before = f.flags();
    let marked = super::super::lock::restarting(&f.sid);
    let got = f.cli().set_model(&f.sid, Some("opus"), None, false).await;
    assert_eq!(got.unwrap(), model_change::AFTER_TURN);
    assert_eq!(f.flags(), before);
    drop(marked);
    let got = f.cli().set_model(&f.sid, Some("opus"), None, false).await;
    assert_eq!(got.unwrap(), model_change::NEXT_START);
}

/// What the plugin's hook says in the process of `f`'s row.
fn hooked(f: &Fake, more: Value) {
    let mut v = json!({"pid": 4_000_000});
    v.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    let file = f.dir.path().join("cfg/jobs").join(&f.job);
    std::fs::write(file.join("pooltime-tune.hook.json"), v.to_string()).unwrap();
}

async fn model_info(f: &Fake) -> ModelInfo {
    let rows = f.cli().list().await.unwrap();
    rows[0].model_info.clone().unwrap()
}

/// What waits for the session: its model and effort.
fn waits(f: &Fake) -> Option<(Option<String>, Option<String>)> {
    pending_of(&f.sid).map(|p| (p.model, p.effort))
}

fn some(s: &str) -> Option<String> {
    Some(s.to_owned())
}

/// Passes over the sessions until `f` has no waiting change.
async fn settle(f: &Fake) {
    let cli = f.cli();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while waits(f).is_some() && tokio::time::Instant::now() < deadline {
        cli.apply_pending(&cli.list().await.unwrap());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(waits(f), None);
}

#[tokio::test]
async fn a_tune_restarts_nothing_and_leaves_the_flags() {
    let f = Fake::new(
        "a7b2c3d4",
        "a7b2c3d4-0000-0000-0000-0000000000a7",
        "working",
        true,
    );
    hooked(&f, json!({}));
    let cli = f.cli();
    let got = cli.set_model(&f.sid, Some("sonnet"), None, true).await;
    assert_eq!(got.unwrap(), model_change::NEXT_REQUEST);
    let got = cli.set_model(&f.sid, None, Some("low"), true).await;
    assert_eq!(got.unwrap(), model_change::NEXT_REQUEST);
    assert_eq!(f.flags(), ["--name=n", "--model", "haiku"]);
    let info = model_info(&f).await;
    assert_eq!(info.model_flag, some("sonnet"));
    assert_eq!(info.effort_flag, some("low"));
    assert_eq!(info.pending, None);
    // The hook found that the model doesn't answer.
    let at = crate::util::now_ms() + 1;
    hooked(&f, json!({"failed": {"model": "sonnet", "at": at}}));
    let info = model_info(&f).await;
    assert_eq!(info.model_flag, some("haiku"));
    let p = info.pending.unwrap();
    assert_eq!(p.model, some("sonnet"));
    assert!(p.error.unwrap().contains("no answer"));
    assert!(f.calls().is_empty(), "{:?}", f.calls());

    // The user's change in a view goes in the flags and takes the tune's place, also when the
    // flag is what it was.
    f.set_state("done", false);
    let got = cli.set_model(&f.sid, Some("haiku"), None, false).await;
    assert_eq!(got.unwrap(), model_change::NEXT_START);
    let info = model_info(&f).await;
    assert_eq!(info.model_flag, some("haiku"));
    assert_eq!(info.effort_flag, some("low"));
}

#[tokio::test]
async fn a_waiting_choice_of_the_user_wins_over_a_tune_and_the_rest_adds_up() {
    for hook in [true, false] {
        let id = if hook { "a8b2c3d4" } else { "a9b2c3d4" };
        let f = Fake::new(
            id,
            &format!("{id}-0000-0000-0000-0000000000a8"),
            "working",
            true,
        );
        if hook {
            hooked(&f, json!({}));
        }
        let cli = f.cli();
        let got = cli.set_model(&f.sid, Some("opus"), None, false).await;
        assert_eq!(got.unwrap(), model_change::AFTER_TURN);
        let e = cli
            .set_model(&f.sid, Some("sonnet"), Some("max"), true)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("the user just picked"), "{e:#}");
        assert_eq!(waits(&f), Some((some("opus"), None)));
        // One that sets something else leaves the user's as it is.
        cli.set_model(&f.sid, None, Some("low"), true)
            .await
            .unwrap();
        let low = (!hook).then(|| "low".to_owned());
        assert_eq!(waits(&f), Some((some("opus"), low)));
        // A session's own earlier one may be replaced, by either.
        cli.set_model(&f.sid, None, Some("max"), true)
            .await
            .unwrap();
        cli.set_model(&f.sid, None, Some("high"), false)
            .await
            .unwrap();
        assert_eq!(waits(&f), Some((some("opus"), some("high"))));
        f.set_state("done", true);
        settle(&f).await;
        assert_eq!(
            f.flags()[..5],
            ["--name=n", "--model", "opus", "--effort", "high"]
        );
    }
}

#[tokio::test]
async fn a_tune_without_the_hook_is_a_restart() {
    let f = Fake::new(
        "b7b2c3d4",
        "b7b2c3d4-0000-0000-0000-0000000000b7",
        "done",
        true,
    );
    // Left by an earlier process.
    hooked(&f, json!({"pid": 3_999_999}));
    let got = f.cli().set_model(&f.sid, Some("sonnet"), None, true).await;
    assert_eq!(got.unwrap(), model_change::APPLIED);
    assert_eq!(
        f.calls_after(2).await,
        ["stop b7b2c3d4", "respawn b7b2c3d4"]
    );
    assert_eq!(f.flags()[..3], ["--name=n", "--model", "sonnet"]);
}

#[tokio::test]
async fn a_waiting_tune_gives_way_to_a_later_pick_in_the_session() {
    let f = Fake::new(
        "c7b2c3d4",
        "c7b2c3d4-0000-0000-0000-0000000000c7",
        "working",
        true,
    );
    let got = f
        .cli()
        .set_model(&f.sid, Some("sonnet"), Some("low"), true)
        .await;
    assert_eq!(got.unwrap(), model_change::AFTER_TURN);
    // `/model fable` in a terminal: Claude Code keeps it in the flags.
    f.edit_job(|j| {
        j.insert(
            "respawnFlags".into(),
            json!(["--name=n", "--model", "fable"]),
        );
    });
    f.set_state("done", true);
    settle(&f).await;
    assert_eq!(
        f.flags()[..5],
        ["--name=n", "--model", "fable", "--effort", "low"]
    );
}

#[tokio::test]
async fn a_tune_by_restart_waits_while_a_terminal_has_the_session_open() {
    let f = Fake::new(
        "d7b2c3d4",
        "d7b2c3d4-0000-0000-0000-0000000000d7",
        "done",
        true,
    );
    // Stands for `claude attach <session>`; ends when its input does.
    let script = f.dir.path().join("claude");
    std::fs::write(&script, "cat").unwrap();
    let mut terminal = std::process::Command::new("sh")
        .arg(&script)
        .args(["attach", &f.sid])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let cli = f.cli();
    let got = cli.set_model(&f.sid, Some("sonnet"), None, true).await;
    assert_eq!(got.unwrap(), model_change::AFTER_TURN);
    for _ in 0..3 {
        cli.apply_pending(&cli.list().await.unwrap());
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(f.calls().is_empty(), "{:?}", f.calls());
    assert_eq!(waits(&f), Some((some("sonnet"), None)));
    terminal.kill().unwrap();
    terminal.wait().unwrap();
    settle(&f).await;
    assert_eq!(
        f.calls_after(2).await,
        ["stop d7b2c3d4", "respawn d7b2c3d4"]
    );
}

#[test]
fn an_answer_says_how_large_the_conversation_is() {
    let row = json!({
        "type": "assistant",
        "message": {"model": "claude-opus-5-5", "content": [], "usage": {
            "input_tokens": 2, "cache_read_input_tokens": 1000,
            "cache_creation_input_tokens": 30, "output_tokens": 4,
        }},
    });
    let got = answer_of(&row.to_string()).unwrap();
    assert_eq!(got.context, Some(1036));
}
