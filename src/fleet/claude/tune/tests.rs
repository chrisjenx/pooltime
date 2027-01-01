use super::*;
use serde_json::json;

const SID: &str = "s-tune-1";

/// A profile with a job `abc` that `claude agents` lists.
struct Job(tempfile::TempDir);

impl Job {
    /// With `flags`; its last answer ran on Opus at high.
    fn new(flags: Value) -> Job {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("jobs/abc")).unwrap();
        std::fs::write(
            dir.path().join("claude.sh"),
            "case \"$1\" in agents) cat \"$0.json\";; *) echo \"$*\" >> \"$0.calls\";; esac\n",
        )
        .unwrap();
        let job = Job(dir);
        job.answered("claude-opus-5-5");
        job.flags(flags);
        job.runs(Some(7), 0);
        job
    }

    fn cfg(&self) -> &Path {
        self.0.path()
    }

    fn put(&self, file: &str, v: Value) {
        std::fs::write(self.cfg().join("jobs/abc").join(file), v.to_string()).unwrap();
    }

    /// Its last answer, at high effort.
    fn answered(&self, model: &str) {
        let row = json!({"type": "assistant", "effort": "high",
                         "message": {"model": model, "usage": {"input_tokens": 5}}});
        std::fs::write(self.cfg().join("t.jsonl"), format!("{row}\n")).unwrap();
    }

    fn flags(&self, flags: Value) {
        let state = json!({"sessionId": SID, "state": "done", "respawnFlags": flags,
                           "linkScanPath": self.cfg().join("t.jsonl")});
        self.put("state.json", state);
    }

    fn state(&self) -> JobState {
        super::super::state::read(self.cfg(), "abc").unwrap()
    }

    /// Listed as running as `pid`, or stopped.
    fn runs(&self, pid: Option<u32>, started: u64) {
        let mut row = json!({"id": "abc", "sessionId": SID, "kind": "background", "cwd": "/r",
                             "state": "done", "startedAt": started});
        if let Some(p) = pid {
            row["pid"] = json!(p);
            row["status"] = json!("idle");
        }
        std::fs::write(self.cfg().join("claude.sh.json"), json!([row]).to_string()).unwrap();
    }

    fn cli(&self) -> ClaudeCli {
        let script = self.cfg().join("claude.sh").display().to_string();
        let mut cli = ClaudeCli::new(vec!["sh".into(), script]);
        cli.config_dir = Some(self.cfg().to_owned());
        cli
    }

    fn set(&self, model: Option<&str>, effort: Option<&str>) -> Option<String> {
        super::set(self.cfg(), "abc", &self.state(), model, effort, "lead").unwrap()
    }

    fn tuned(&self) -> Option<Tuned> {
        current(self.cfg(), "abc", &self.state().respawn_flags, None)
    }

    fn on(&self) -> (Option<String>, Option<String>) {
        let t = self.tuned().unwrap_or_default();
        (t.model, t.effort)
    }

    /// As if all that happened to it had been an hour earlier.
    fn an_hour_later(&self) {
        let back = |v: &mut Value| {
            if let Some(at) = v.as_u64() {
                *v = json!(at.saturating_sub(3_600_000));
            }
        };
        let (mut tune, mut hook) = (self.file(FILE), self.file(HOOK_FILE));
        for f in [&mut tune, &mut hook] {
            for key in ["/model/at", "/effort/at", "/failed/at"] {
                f.pointer_mut(key).map(back);
            }
            for key in ["/picked/model", "/picked/effort"] {
                f.pointer_mut(key).map(back);
            }
        }
        for (name, v) in [(FILE, tune), (HOOK_FILE, hook)] {
            if v.is_object() {
                self.put(name, v);
            }
        }
    }

    /// Why nothing can be set for it now.
    fn refuses(&self) -> String {
        let before = self.file(FILE);
        let e = super::set(self.cfg(), "abc", &self.state(), Some("sonnet"), None, "x");
        assert_eq!(self.file(FILE), before);
        e.unwrap_err().to_string()
    }

    fn file(&self, name: &str) -> Value {
        load(self.cfg(), "abc", name)
    }
}

fn some(s: &str) -> Option<String> {
    Some(s.to_owned())
}

fn later() -> u64 {
    now_ms() + 60_000
}

/// The hook itself is tested with `claude plugin test plugins/pooltime`.
#[test]
fn the_plugin_loads_a_hook_that_uses_these_files() {
    let hooks = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/pooltime/hooks");
    let v: Value =
        serde_json::from_slice(&std::fs::read(hooks.join("hooks.json")).unwrap()).unwrap();
    assert_eq!(v["modules"], json!(["./tune.js"]));
    let js = std::fs::read_to_string(hooks.join("tune.js")).unwrap();
    for name in [FILE, HOOK_FILE] {
        assert!(js.contains(&format!("\"{name}\"")), "{name}");
    }
    assert!(js.contains("const HOLD = 10 * 60_000;"));
    assert_eq!(HOLD_MS, 10 * 60_000);
}

#[test]
fn what_was_set_says_who_when_and_over_what() {
    let job = Job::new(json!(["--model", "opus"]));
    assert_eq!(job.tuned(), None);
    let before = now_ms();
    assert_eq!(job.set(Some("sonnet"), None), None);
    job.set(None, Some("low"));
    let t = job.tuned().unwrap();
    assert_eq!((t.model, t.effort), (some("sonnet"), some("low")));
    // The flag, and what the last answer says where there is none.
    assert_eq!(t.from.model, some("opus"));
    assert_eq!(t.from.effort, some("high"));
    assert_eq!((t.by.as_str(), t.failed), ("lead", None));
    assert!(t.at >= before);
    // As the hook reads it.
    let v = job.file(FILE);
    assert_eq!(v["model"]["value"], "sonnet");
    assert_eq!(v["model"]["own"], "opus");
    assert!(v["model"]["at"].as_u64().unwrap() >= before);
    assert!(v["effort"].get("own").is_none());
    // The hook knows better what the session had.
    job.put(
        HOOK_FILE,
        json!({"own": {"model": "claude-opus-5-5[1m]", "effort": "max"}}),
    );
    let from = job.tuned().unwrap().from;
    assert_eq!(from.model, some("claude-opus-5-5[1m]"));
    assert_eq!(own_model(job.cfg(), "abc"), from.model);
    for bad in ["{\"mod", "[]", "{\"model\": 3}"] {
        std::fs::write(job.cfg().join("jobs/abc").join(FILE), bad).unwrap();
        assert_eq!(job.tuned(), None, "{bad}");
    }
}

#[test]
fn a_later_pick_wins_and_a_still_later_tune_wins_over_that() {
    let job = Job::new(json!(["--model", "opus", "--effort=high"]));
    let both = || job.set(Some("sonnet"), Some("low"));
    both();
    // Picked in the session, as the hook notes it; its clock may be ahead.
    job.put(
        HOOK_FILE,
        json!({"pid": 7, "picked": {"model": later()}, "own": {"model": "claude-opus-5-5"}}),
    );
    assert_eq!(job.on(), (None, some("low")));
    job.an_hour_later();
    // The caller hears of it, whether it stays or not.
    let stays = job.set(None, Some("max")).unwrap();
    assert_eq!(
        stays,
        "The user picked its model (opus) themselves: that stays."
    );
    let over = both().unwrap();
    assert!(
        over.starts_with("The user had picked its model (opus) themselves: this"),
        "{over}"
    );
    assert_eq!(job.on(), (some("sonnet"), some("low")));
    assert_eq!(both(), None, "said once");
    // Picked while the hook was off: only the flags tell.
    job.flags(json!(["--model", "opus", "--effort", "max"]));
    assert_eq!(job.on(), (some("sonnet"), None));
    let over = both().unwrap();
    assert_eq!(
        over,
        "The user had picked its effort (max) themselves: this replaces it."
    );
    job.flags(json!(["--model", "fable", "--effort", "max"]));
    assert_eq!(job.on(), (None, some("low")));
}

#[test]
fn what_the_session_had_before_the_first_tune_stays_known() {
    let job = Job::new(json!([]));
    job.set(Some("sonnet"), None);
    // Answered on it, by a hook that didn't say what was before.
    job.answered("claude-sonnet-5-5-later");
    job.set(None, Some("low"));
    assert_eq!(job.tuned().unwrap().from.model, some("claude-opus-5-5"));
}

#[test]
fn a_pick_in_a_view_takes_back_what_was_set() {
    let job = Job::new(json!(["--model", "opus", "--effort", "high"]));
    job.set(Some("sonnet"), Some("low"));
    // The same model as before: the flags don't tell.
    picked(job.cfg(), "abc", true, false).unwrap();
    assert_eq!(job.on(), (None, some("low")));
    job.an_hour_later();
    let over = job.set(Some("sonnet"), None).unwrap();
    assert_eq!(
        over,
        "The user had picked its model (opus) themselves: this replaces it."
    );
    assert_eq!(job.on(), (some("sonnet"), some("low")));
}

#[test]
fn a_pick_stands_until_something_is_set_over_it() {
    let job = Job::new(json!(["--model", "opus"]));
    let stands = || pick(job.cfg(), "abc", &job.state().respawn_flags);
    assert_eq!(stands(), None);
    let day = now_ms() - 24 * 3_600_000;
    job.put(HOOK_FILE, json!({"pid": 7, "picked": {"model": day}}));
    assert_eq!(stands(), Some(day));
    // Another effort is not over the model.
    job.set(None, Some("low"));
    assert_eq!(stands(), Some(day));
    job.set(Some("sonnet"), None);
    assert_eq!(stands(), None);
    // It went unanswered, so the session is back on the pick.
    job.put(
        HOOK_FILE,
        json!({"pid": 7, "picked": {"model": day}, "failed": {"at": now_ms() + 1000}}),
    );
    assert_eq!(stands(), Some(day));
    picked(job.cfg(), "abc", false, true).unwrap();
    assert!(stands().unwrap() > day);
}

#[test]
fn what_the_owner_picked_cant_be_tuned_over_for_ten_minutes() {
    const MIN: u64 = 60_000;
    let job = Job::new(json!(["--model", "opus", "--effort", "max"]));
    let typed = |ago: u64| {
        let at = now_ms() - ago;
        job.put(HOOK_FILE, json!({"pid": 7, "picked": {"model": at}}));
    };
    typed(0);
    assert_eq!(
        job.refuses(),
        "the user picked its model (opus) themselves, which took effect less than a minute ago: \
         leave it unless they ask for a change. fleet_tune can't change it for 10 minutes after that"
    );
    typed(9 * MIN);
    assert!(job.refuses().contains("took effect 9 minutes ago"));
    // The effort alone neither: the pick was for the session.
    assert!(super::set(job.cfg(), "abc", &job.state(), None, Some("low"), "x").is_err());
    // In a view.
    typed(20 * MIN);
    picked(job.cfg(), "abc", false, true).unwrap();
    assert!(job.refuses().contains("picked its effort (max) themselves"));
    picked(job.cfg(), "abc", true, true).unwrap();
    assert!(job
        .refuses()
        .contains("its model (opus) and its effort (max)"));
    job.flags(json!([]));
    assert!(job
        .refuses()
        .contains("its model (default) and its effort (default)"));
    // After that it works, and says so.
    let job = Job::new(json!(["--model", "opus"]));
    let at = now_ms() - 10 * MIN - 1;
    job.put(HOOK_FILE, json!({"pid": 7, "picked": {"model": at}}));
    assert_eq!(
        job.set(Some("sonnet"), None).unwrap(),
        "The user had picked its model (opus) themselves: this replaces it."
    );
    assert_eq!(job.on().0, some("sonnet"));
}

/// The hook notes a pick a moment after it is made.
#[test]
fn a_tune_that_crossed_with_a_pick_does_not_hold() {
    let job = Job::new(json!(["--model", "opus"]));
    job.set(Some("sonnet"), Some("low"));
    let at = job.file(FILE)["model"]["at"].as_u64().unwrap();
    let hook = |picked: u64| json!({"pid": 7, "picked": {"model": picked}});
    job.put(HOOK_FILE, hook(at - 12));
    assert_eq!(job.on(), (None, some("low")));
    // The next one hears of the pick.
    job.an_hour_later();
    let note = job.set(Some("sonnet"), None).unwrap();
    assert!(note.contains("picked its model (opus)"), "{note}");
    job.put(HOOK_FILE, hook(at - HOLD_MS - 3_600_000));
    assert_eq!(job.on().0, some("sonnet"));
}

#[test]
fn a_clock_that_was_set_back_blocks_nothing() {
    let job = Job::new(json!(["--model", "opus"]));
    let ahead = now_ms() + 24 * 3_600_000;
    job.put(HOOK_FILE, json!({"pid": 7, "picked": {"model": ahead}}));
    job.set(Some("sonnet"), None);
    assert_eq!(job.on().0, some("sonnet"));
}

#[test]
fn a_pick_goes_along_with_a_move() {
    let (from, to) = (Job::new(json!([])), Job::new(json!([])));
    from.put(HOOK_FILE, json!({"pid": 7}));
    assert_eq!(carry(from.cfg(), "abc"), None);
    let hook = json!({"pid": 7, "picked": {"model": now_ms()}});
    from.put(HOOK_FILE, hook);
    let carried = carry(from.cfg(), "abc").unwrap();
    restore(to.cfg(), "abc", Some(&carried)).unwrap();
    assert!(to.refuses().contains("the user picked its model"));
}

#[test]
fn the_default_picked_in_a_view_names_the_model_to_restart_on() {
    let flags = |settings: Option<&str>| {
        let job = Job::new(json!([
            "--launch-model-request",
            "default",
            "--model",
            "claude-x"
        ]));
        if let Some(s) = settings {
            std::fs::write(job.cfg().join("settings.json"), s).unwrap();
        }
        super::super::jobfiles::set_flags(job.cfg(), "abc", Some("default"), None).unwrap();
        job.state().respawn_flags
    };
    // `claude respawn` writes out what it means.
    assert_eq!(flags(None), ["--model", "default"]);
    assert_eq!(flags(Some("{}")), ["--model", "default"]);
    // The profile's own setting, which `default` would pass over.
    let set = r#"{"model": "opus[1m]"}"#;
    assert_eq!(flags(Some(set)), ["--model", "opus[1m]"]);
}

#[test]
fn a_tune_over_the_default_outlives_the_model_it_is_written_out_as() {
    let job = Job::new(json!(["--model", "default"]));
    job.set(Some("sonnet"), None);
    assert_eq!(job.tuned().unwrap().from.model, some("claude-opus-5-5"));
    job.flags(json!([
        "--launch-model-request",
        "default",
        "--model",
        "claude-x"
    ]));
    assert_eq!(job.on().0, some("sonnet"));
}

#[test]
fn a_move_knows_its_own_model_also_without_the_hooks_note() {
    let job = Job::new(json!([]));
    assert_eq!(own_model(job.cfg(), "abc"), None);
    job.set(Some("sonnet"), None);
    std::fs::write(job.cfg().join("jobs/abc").join(HOOK_FILE), "{\"own").unwrap();
    assert_eq!(own_model(job.cfg(), "abc"), some("claude-opus-5-5"));
}

#[test]
fn a_model_that_claude_code_adds_is_no_pick() {
    let job = Job::new(json!([]));
    job.set(Some("sonnet"), Some("low"));
    job.flags(json!(["--model", "opus", "--effort", "max"]));
    assert_eq!(job.on(), (some("sonnet"), None));
}

#[test]
fn what_went_unanswered_shows_as_failed_until_it_is_set_again() {
    let job = Job::new(json!([]));
    job.set(Some("sonnet"), Some("low"));
    let at = later();
    job.put(HOOK_FILE, json!({"pid": 7, "failed": {"at": at}}));
    let t = job.tuned().unwrap();
    assert_eq!((t.model, t.failed), (some("sonnet"), Some(at)));
    let note = job.set(None, Some("max")).unwrap();
    assert_eq!(
        note,
        "What was set for it before (sonnet at low effort) went unanswered, so it had gone back \
         to its own."
    );
    // The model stays off.
    let t = job.tuned().unwrap();
    assert_eq!((t.model, t.effort, t.failed), (None, some("max"), None));
}

#[test]
fn a_move_takes_it_along_without_the_process() {
    let job = Job::new(json!(["--model", "opus"]));
    assert_eq!(carry(job.cfg(), "abc"), None);
    job.set(Some("sonnet"), None);
    let own = json!({"model": "claude-opus-5-5", "effort": "high", "flag": "opus"});
    job.put(
        HOOK_FILE,
        json!({"pid": 7, "own": own, "misses": {"of": 1, "count": 1}}),
    );
    let sent = serde_json::to_string(&carry(job.cfg(), "abc").unwrap()).unwrap();
    let got: Carried = serde_json::from_str(&sent).unwrap();

    let there = tempfile::tempdir().unwrap();
    let dir = there.path().join("jobs/abc");
    assert!(!alone_in(&dir));
    restore(there.path(), "abc", Some(&got)).unwrap();
    assert!(alone_in(&dir), "no job yet");
    let hook: Value = load(there.path(), "abc", HOOK_FILE);
    assert_eq!(hook, json!({"own": own, "misses": {"of": 1, "count": 1}}));
    let flags = ["--model".to_owned(), "opus".to_owned()];
    let t = current(there.path(), "abc", &flags, None).unwrap();
    assert_eq!(t, job.tuned().unwrap());
    std::fs::write(dir.join("state.json"), "{}").unwrap();
    assert!(!alone_in(&dir));
    // The next time it comes without any.
    restore(there.path(), "abc", None).unwrap();
    assert_eq!(current(there.path(), "abc", &flags, None), None);
    assert!(dir.join("state.json").exists());
    restore(there.path(), "other", None).unwrap();
    assert!(!there.path().join("jobs/other").exists());
    assert!(restore(there.path(), "../x", Some(&got)).is_err());
}

#[tokio::test]
async fn a_running_session_takes_it_without_a_restart_or_new_flags() {
    let job = Job::new(json!(["--model", "opus"]));
    job.put(HOOK_FILE, json!({"pid": 7}));
    let cli = job.cli();
    let got = cli.tune(SID, Some("sonnet"), Some("low"), "lead").await;
    assert_eq!(got.unwrap(), (model_change::NEXT_REQUEST, None));
    let info = cli.list().await.unwrap()[0].model_info.clone().unwrap();
    let t = info.tuned.unwrap();
    assert_eq!((t.model, t.effort), (some("sonnet"), some("low")));
    // What it last ran on and its flags are told as they are.
    assert_eq!(info.model, some("claude-opus-5-5"));
    assert_eq!(info.model_flag, some("opus"));
    assert_eq!(info.context_tokens, Some(5));
    assert_eq!(job.state().respawn_flags, ["--model", "opus"]);
    // Asleep: with its next message.
    job.runs(None, 0);
    let got = cli.tune(SID, Some("haiku"), None, "lead").await;
    assert_eq!(got.unwrap(), (model_change::NEXT_START, None));
    assert_eq!(job.on(), (some("haiku"), some("low")));
    assert_eq!(job.state().respawn_flags, ["--model", "opus"]);
    assert!(!job.cfg().join("claude.sh.calls").exists(), "no restart");
}

#[tokio::test]
async fn a_session_without_the_hook_is_refused() {
    let job = Job::new(json!([]));
    let cli = job.cli();
    let refused = || async {
        let e = cli.tune(SID, Some("sonnet"), None, "lead").await;
        assert!(!job.cfg().join("jobs/abc").join(FILE).exists());
        e.unwrap_err().to_string()
    };
    // Running since before the plugin had it, and asleep since.
    assert_eq!(refused().await, NO_HOOK);
    job.runs(None, 0);
    assert_eq!(refused().await, NO_HOOK);
    // Just started, or in a process that hasn't said so (yet).
    job.runs(Some(7), now_ms());
    assert_eq!(refused().await, STARTING);
    job.runs(Some(8), 0);
    job.put(HOOK_FILE, json!({"pid": 7}));
    assert_eq!(refused().await, STARTING);
}

#[tokio::test]
async fn what_was_set_shows_only_while_the_process_has_the_hook() {
    let job = Job::new(json!([]));
    job.set(Some("sonnet"), None);
    let shown = || async {
        let row = job.cli().list().await.unwrap().remove(0);
        row.model_info.unwrap().tuned.and_then(|t| t.model)
    };
    // Running as 7: no word from a hook, or from an earlier process's.
    assert_eq!(shown().await, None);
    job.put(HOOK_FILE, json!({"pid": 6}));
    assert_eq!(shown().await, None);
    job.put(HOOK_FILE, json!({"pid": 7}));
    assert_eq!(shown().await, some("sonnet"));
    // Asleep: it holds again with the next start.
    job.runs(None, 0);
    job.put(HOOK_FILE, json!({"pid": 6}));
    assert_eq!(shown().await, some("sonnet"));
}

#[tokio::test]
async fn what_the_session_or_its_user_decides_is_not_tuned_over() {
    let job = Job::new(json!(["--model=opusplan"]));
    job.put(HOOK_FILE, json!({"pid": 7}));
    let cli = job.cli();
    let e = cli.tune(SID, None, Some("low"), "lead").await.unwrap_err();
    assert!(e.to_string().contains("opusplan"), "{e}");
    for (m, e) in [
        (Some("default"), None),
        (None, Some("default")),
        (None, None),
    ] {
        assert!(cli.tune(SID, m, e, "lead").await.is_err());
    }
    assert!(!job.cfg().join("jobs/abc").join(FILE).exists());
}
