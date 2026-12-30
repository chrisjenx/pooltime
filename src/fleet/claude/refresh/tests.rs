use super::*;
use serde_json::json;

const NOW: &str = "2.1.400";
const OLD: &str = "2.1.399";
const IDLE: Option<Duration> = Some(Duration::from_secs(600));

/// A fake `claude` with running sessions, each a row in `rows/<job>`. `respawn` logs, then does
/// what a file in `$FAKE_DIR` says: `slow` (takes that many seconds), `fail` (exits 1), `keep`
/// (stays on its version), `die` (comes back, then is gone), else runs the version in
/// `installed`.
struct Fake {
    dir: tempfile::TempDir,
    /// Session id, job id and pid of each.
    s: Vec<(String, String, u32)>,
}

impl Fake {
    /// `n` makes the ids unique: what was asked is kept by session, process-wide.
    fn new(n: u32) -> Fake {
        Fake::with(n, 1)
    }

    fn with(n: u32, count: u32) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let s = (0..count)
            .map(|i| {
                let job = format!("{:08x}", n * 16 + i);
                let sid = format!("{job}-0000-4000-8000-000000000000");
                (sid, job, 4_100_000 + n * 16 + i)
            })
            .collect();
        let f = Fake { dir, s };
        std::fs::write(
            f.path("claude.sh"),
            r#"cd "$FAKE_DIR"
case "$1" in
  agents)
    [ -f nolist ] && exit 1
    printf '['; sep=; for r in rows/*; do printf '%s' "$sep"; cat "$r"; sep=,; done; printf ']' ;;
  respawn)
    echo "$2" >> calls.log
    [ -f slow ] && sleep "$(cat slow)"
    [ -f fail ] && { echo "no good" >&2; exit 1; }
    [ -f keep ] && exit 0
    [ -f die ] && { sed 's/,"pid":[0-9]*//' "rows/$2" > r; mv r "rows/$2"; exit 0; }
    printf '{"jobId":"%s","version":"%s"}' "$2" "$(cat installed)" > "cfg/sessions/$(cat "pids/$2").json" ;;
esac
"#,
        )
        .unwrap();
        for d in ["cfg/sessions", "rows", "pids"] {
            std::fs::create_dir_all(f.path(d)).unwrap();
        }
        std::fs::write(f.path("installed"), NOW).unwrap();
        for i in 0..f.s.len() {
            let (_, job, pid) = &f.s[i];
            std::fs::create_dir_all(f.path(&format!("cfg/jobs/{job}"))).unwrap();
            std::fs::write(f.path(&format!("pids/{job}")), pid.to_string()).unwrap();
            f.running(i, OLD);
            f.job_file(i, json!({}));
            f.row(i, "done", "idle", true);
        }
        f
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn sid(&self) -> &str {
        &self.s[0].0
    }

    fn running(&self, i: usize, version: &str) {
        let (_, job, pid) = &self.s[i];
        let v = json!({"jobId": job, "version": version});
        std::fs::write(
            self.path(&format!("cfg/sessions/{pid}.json")),
            v.to_string(),
        )
        .unwrap();
    }

    /// Last active long ago, plus `more`.
    fn job_file(&self, i: usize, more: Value) {
        let (sid, job, _) = &self.s[i];
        let mut v = json!({
            "sessionId": sid, "state": "done", "cliVersion": OLD,
            "updatedAt": "2026-01-01T00:00:00.000Z",
        });
        let o = v.as_object_mut().unwrap();
        o.extend(more.as_object().unwrap().clone());
        let file = self.path(&format!("cfg/jobs/{job}/state.json"));
        std::fs::write(file, v.to_string()).unwrap();
    }

    fn row(&self, i: usize, state: &str, status: &str, up: bool) {
        let (sid, job, pid) = &self.s[i];
        let mut row = json!({
            "id": job, "sessionId": sid, "name": "n", "cwd": self.dir.path(),
            "kind": "background", "state": state, "status": status,
        });
        if up {
            row["pid"] = json!(pid);
        }
        std::fs::write(self.path(&format!("rows/{job}")), row.to_string()).unwrap();
    }

    fn cli(&self) -> ClaudeCli {
        let script = self.path("claude.sh").display().to_string();
        let mut cli = ClaudeCli::new(vec!["sh".into(), script]);
        let dir = self.dir.path().display().to_string();
        cli.env.insert("FAKE_DIR".into(), dir);
        cli.config_dir = Some(self.path("cfg"));
        cli
    }

    fn calls(&self) -> usize {
        std::fs::read_to_string(self.path("calls.log"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// A pass over a fresh listing; what it says of each session.
    async fn pass(&self, installed: &str, idle: Option<Duration>) -> Vec<ClaudeInfo> {
        let cli = self.cli();
        let mut l = cli.list().await.unwrap();
        cli.respawn_pass(&mut l, Some(installed), idle, true, || ());
        l.sort_by(|a, b| a.job_id.cmp(&b.job_id));
        l.into_iter()
            .map(|s| s.claude.unwrap_or_default())
            .collect()
    }

    /// Passes until `done` (other tests' respawns may hold the one slot for a moment).
    async fn until(
        &self,
        installed: &str,
        idle: Option<Duration>,
        done: impl Fn(&[ClaudeInfo]) -> bool,
    ) -> Vec<ClaudeInfo> {
        for _ in 0..400 {
            let i = self.pass(installed, idle).await;
            if done(&i) {
                return i;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never happened: {:?}", self.pass(installed, idle).await);
    }

    /// Passes until a session was respawned and its trial started; when that was. A session is
    /// seen on the new version a moment before its trial starts, and on a slow machine a pass may
    /// already end the trial: so none runs once a respawn is under way (it holds the slot until
    /// its trial is there).
    async fn on_trial(&self) -> u64 {
        let dir = self.path("cfg");
        let started = || auto().trials.get(&dir).map(|t| t.since);
        for _ in 0..4000 {
            let none_under_way = Slot::take().is_some();
            if let Some(since) = started() {
                return since;
            }
            if none_under_way {
                self.pass(NOW, IDLE).await;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no trial started");
    }

    /// Passes for longer than a trial takes.
    async fn settle(&self, idle: Option<Duration>) {
        for _ in 0..12 {
            self.pass(NOW, idle).await;
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }
}

fn halted(i: &[ClaudeInfo]) -> bool {
    i.iter().any(|c| c.error.is_some())
}

#[test]
fn only_an_older_version_is_outdated() {
    assert!(is_older("2.1.99", "2.1.100"));
    assert!(!is_older("2.1.100", "2.1.100"));
    assert!(!is_older("2.1.101", "2.1.100"));
    assert!(!is_older("odd", "2.1.100"));
}

/// Trying for a slot that is taken must not free it.
#[tokio::test]
async fn one_slot_is_held_until_it_is_let_go() {
    // Other tests take it too, for moments.
    let slot = loop {
        match Slot::take() {
            Some(s) => break s,
            None => tokio::time::sleep(Duration::from_millis(1)).await,
        }
    };
    for _ in 0..3 {
        assert!(Slot::take().is_none());
    }
    drop(slot);
}

/// However long one takes, no other starts beside it.
#[tokio::test]
async fn a_slow_respawn_keeps_the_others_waiting() {
    let f = Fake::with(14, 4);
    std::fs::write(f.path("slow"), "1.5").unwrap();
    std::fs::write(f.path("fail"), "").unwrap();
    f.until(NOW, IDLE, halted).await;
    f.settle(IDLE).await;
    assert_eq!(f.calls(), 1);
}

/// Rows of an earlier listing are marked, and nothing is done by them.
#[tokio::test]
async fn an_old_listing_only_marks() {
    let f = Fake::new(15);
    let cli = f.cli();
    let mut l = cli.list().await.unwrap();
    for _ in 0..5 {
        cli.respawn_pass(&mut l, Some(NOW), IDLE, false, || ());
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert_eq!(l[0].claude.as_ref().unwrap().update.as_deref(), Some(NOW));
    assert_eq!(f.calls(), 0);
}

#[tokio::test]
async fn an_idle_outdated_session_is_respawned_once() {
    let f = Fake::new(1);
    let i = &f.pass(NOW, None).await[0];
    assert_eq!((i.version.as_str(), i.update.as_deref()), (OLD, Some(NOW)));
    let i = f.until(NOW, IDLE, |i| i[0].version == NOW).await;
    assert_eq!(i[0].update, None);
    // Its job file still names the old version, as Claude Code leaves it until the next turn.
    f.settle(IDLE).await;
    assert_eq!(f.calls(), 1);
}

#[tokio::test]
async fn a_schedule_does_not_hold_it_back() {
    let f = Fake::new(2);
    let cron = json!({"inFlight": {"tasks": 1, "queued": 0, "kinds": ["session_cron"]}});
    f.job_file(0, cron);
    f.until(NOW, IDLE, |i| i[0].version == NOW).await;
}

#[tokio::test]
async fn a_session_with_something_to_lose_is_left_alone() {
    let f = Fake::new(3);
    // Off.
    f.settle(None).await;
    // Subagents or shells still running.
    let shell = json!({"inFlight": {"tasks": 1, "queued": 0, "kinds": ["local_bash"]}});
    f.job_file(0, shell);
    f.settle(IDLE).await;
    f.job_file(0, json!({}));
    // Mid-turn or waiting for an answer, whatever state is listed with it.
    for (state, status) in [
        ("working", "busy"),
        ("blocked", "waiting"),
        ("done", "busy"),
        ("done", "waiting"),
    ] {
        f.row(0, state, status, true);
        f.settle(IDLE).await;
    }
    f.row(0, "done", "idle", true);
    // Active a moment ago.
    let t = f.path("t.jsonl");
    std::fs::write(&t, "{}\n").unwrap();
    f.job_file(0, json!({"linkScanPath": t}));
    f.settle(IDLE).await;
    assert_eq!(f.calls(), 0);
}

#[tokio::test]
async fn a_moving_or_restarting_session_is_left_alone_and_stops_nothing() {
    let f = Fake::new(4);
    super::super::lock::set_moving(f.sid(), "mini-2");
    f.settle(IDLE).await;
    // Marked between the listing and the lock.
    let due = Due {
        installed: NOW.into(),
        idle: Duration::from_secs(600),
    };
    f.cli()
        .respawn_auto(&f.path("cfg"), f.sid(), due.clone())
        .await;
    super::super::lock::clear_moving(f.sid());
    let mark = super::super::lock::restarting(f.sid());
    f.settle(IDLE).await;
    let tried = f.cli().try_respawn(f.sid(), None).await.unwrap();
    assert!(matches!(tried, Tried::NotNow));
    drop(mark);
    // Nor does a listing that fails.
    std::fs::write(f.path("nolist"), "").unwrap();
    f.cli().respawn_auto(&f.path("cfg"), f.sid(), due).await;
    std::fs::remove_file(f.path("nolist")).unwrap();
    assert!(!halted(&f.pass(NOW, None).await));
    assert_eq!(f.calls(), 0);
}

#[tokio::test]
async fn what_changed_before_its_turn_came_is_seen() {
    let f = Fake::new(5);
    let due = Due {
        installed: NOW.into(),
        idle: Duration::from_secs(600),
    };
    // Someone else's restart brought it to the new version meanwhile.
    f.running(0, NOW);
    let tried = f.cli().try_respawn(f.sid(), Some(due)).await.unwrap();
    assert!(matches!(tried, Tried::NotNow));
    assert_eq!(f.calls(), 0);
}

/// A release that can't restart sessions, leaves them on the old version, or dies costs one
/// session, not all of them; a newer one is tried again.
#[tokio::test]
async fn a_broken_release_stops_at_the_first_session() {
    for (n, how) in [(6, "fail"), (7, "keep"), (8, "die")] {
        let f = Fake::with(n, 3);
        std::fs::write(f.path(how), "").unwrap();
        let i = f.until(NOW, IDLE, halted).await;
        let why = i.iter().find_map(|c| c.error.clone()).unwrap();
        let want = match how {
            "fail" => "no good",
            "keep" => "on its old version",
            _ => "not running",
        };
        assert!(why.contains(want), "{how}: {why}");
        f.settle(IDLE).await;
        assert_eq!(f.calls(), 1, "{how}");
        std::fs::remove_file(f.path(how)).unwrap();
        std::fs::write(f.path("installed"), "2.1.401").unwrap();
        let up = |i: &[ClaudeInfo]| i.iter().filter(|c| c.version == "2.1.401").count();
        let all = if how == "die" { 2 } else { 3 };
        f.until("2.1.401", IDLE, |i| up(i) == all).await;
    }
}

/// Down or unreadable for a reason of its own: no verdict on the release.
#[tokio::test]
async fn a_session_stopped_or_moved_during_its_trial_stops_nothing() {
    let f = Fake::with(12, 1);
    f.on_trial().await;
    f.cli().stop(&f.s[0].1).await.unwrap();
    f.row(0, "done", "idle", false);
    f.settle(IDLE).await;
    assert!(!auto().halted.contains_key(&f.path("cfg")));

    let f = Fake::with(13, 1);
    f.on_trial().await;
    super::super::lock::set_moving(f.sid(), "mini-2");
    f.row(0, "done", "idle", false);
    f.settle(IDLE).await;
    assert!(!auto().halted.contains_key(&f.path("cfg")));
    // The move given up, it runs again: the trial ends well.
    super::super::lock::clear_moving(f.sid());
    f.row(0, "done", "idle", true);
    f.settle(IDLE).await;
    let a = auto();
    assert!(!a.halted.contains_key(&f.path("cfg")) && !a.trials.contains_key(&f.path("cfg")));
}

#[tokio::test]
async fn the_next_session_waits_until_the_first_proved_good() {
    let f = Fake::with(9, 2);
    let new = |i: &[ClaudeInfo]| i.iter().filter(|c| c.version == NOW).count();
    let ended = f.on_trial().await;
    f.until(NOW, IDLE, |i| new(i) == 2).await;
    assert!(crate::util::now_ms() - ended >= SETTLE_MS);
    assert_eq!(f.calls(), 2);
}

#[tokio::test]
async fn asked_for_it_happens_now_or_when_the_work_ends() {
    let f = Fake::new(10);
    f.running(0, NOW);
    // Whatever version it runs.
    let got = f.cli().respawn_session(f.sid()).await.unwrap();
    assert_eq!((got, f.calls()), (model_change::APPLIED, 1));
    // Busy: later, with the automatic ones off.
    f.row(0, "working", "busy", true);
    let got = f.cli().respawn_session(f.sid()).await.unwrap();
    assert_eq!(got, model_change::AFTER_TURN);
    assert!(f.pass(NOW, None).await[0].pending);
    f.settle(None).await;
    assert_eq!(f.calls(), 1);
    f.row(0, "done", "idle", true);
    f.until(NOW, None, |i| !i[0].pending).await;
    assert_eq!(f.calls(), 2);
    // One that stops while it waits needs none: not restarted again when it is back.
    f.row(0, "working", "busy", true);
    f.cli().respawn_session(f.sid()).await.unwrap();
    f.row(0, "done", "idle", false);
    f.pass(NOW, None).await;
    let got = f.cli().respawn_session(f.sid()).await.unwrap();
    assert_eq!(got, model_change::NEXT_START);
    f.row(0, "done", "idle", true);
    f.settle(None).await;
    assert_eq!(f.calls(), 2);
    assert!(f.cli().respawn_session("unknown").await.is_err());
}

/// A reply meanwhile must not find a job that is just starting: the lock is held to the end,
/// also after the answer went out.
#[tokio::test]
async fn a_long_restart_answers_early_and_keeps_the_lock_to_its_end() {
    let f = Fake::new(11);
    let wait = super::super::actions::RESTART_WAIT;
    let secs = wait.as_secs_f32() + 1.0;
    std::fs::write(f.path("slow"), secs.to_string()).unwrap();
    std::fs::write(f.path("fail"), "").unwrap();
    let got = f.cli().respawn_session(f.sid()).await.unwrap();
    assert_eq!(got, model_change::APPLIED);
    assert!(super::super::lock::take(f.sid()).is_err());
    assert!(super::super::lock::is_restarting(f.sid()));
    // Its failure shows once it ends.
    f.until(NOW, None, halted).await;
    assert!(super::super::lock::take(f.sid()).is_ok());
}
