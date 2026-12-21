use super::*;
use serde_json::json;

const NOW: &str = "2.1.400";
const OLD: &str = "2.1.399";
const IDLE: Option<Duration> = Some(Duration::from_secs(600));

/// A fake `claude` with one running session: `respawn` logs, fails with `$FAKE_DIR/fail` there,
/// and else moves the session to the version in `$FAKE_DIR/installed`.
struct Fake {
    dir: tempfile::TempDir,
    sid: String,
    job: String,
    pid: u32,
}

impl Fake {
    /// `n` makes the ids unique: what was asked and tried is kept by session, process-wide.
    fn new(n: u32) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let f = Fake {
            sid: format!("{n:08x}-0000-4000-8000-000000000000"),
            job: format!("{n:08x}"),
            pid: 4_100_000 + n,
            dir,
        };
        std::fs::write(
            f.path("claude.sh"),
            r#"case "$1" in
  agents) cat "$FAKE_DIR/agents.json" ;;
  respawn)
    echo "$*" >> "$FAKE_DIR/calls.log"
    [ -f "$FAKE_DIR/fail" ] && { echo "no good" >&2; exit 1; }
    for f in "$FAKE_DIR"/cfg/sessions/*.json; do
      printf '{"jobId":"%s","version":"%s"}' "$2" "$(cat "$FAKE_DIR/installed")" > "$f"
    done ;;
esac
"#,
        )
        .unwrap();
        for d in [format!("cfg/jobs/{}", f.job), "cfg/sessions".into()] {
            std::fs::create_dir_all(f.path(&d)).unwrap();
        }
        std::fs::write(f.path("installed"), NOW).unwrap();
        f.running(OLD);
        f.job_file(json!({}));
        f.row("done", "idle", true);
        f
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn running(&self, version: &str) {
        let v = json!({"jobId": self.job, "version": version});
        let file = self.path(&format!("cfg/sessions/{}.json", self.pid));
        std::fs::write(file, v.to_string()).unwrap();
    }

    /// Last active long ago, plus `more`.
    fn job_file(&self, more: Value) {
        let mut v = json!({
            "sessionId": self.sid, "state": "done", "cliVersion": OLD,
            "updatedAt": "2026-01-01T00:00:00.000Z",
        });
        let o = v.as_object_mut().unwrap();
        o.extend(more.as_object().unwrap().clone());
        let file = self.path(&format!("cfg/jobs/{}/state.json", self.job));
        std::fs::write(file, v.to_string()).unwrap();
    }

    fn row(&self, state: &str, status: &str, up: bool) {
        let mut row = json!({
            "id": self.job, "sessionId": self.sid, "name": "n", "cwd": self.dir.path(),
            "kind": "background", "state": state, "status": status,
        });
        if up {
            row["pid"] = json!(self.pid);
        }
        std::fs::write(self.path("agents.json"), json!([row]).to_string()).unwrap();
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

    /// A pass over a fresh listing; what it says of the session.
    async fn pass(&self, installed: &str, idle: Option<Duration>) -> ClaudeInfo {
        let cli = self.cli();
        let mut l = cli.list().await.unwrap();
        cli.respawn_pass(&mut l, Some(installed), idle);
        l[0].claude.clone().unwrap_or_default()
    }

    /// Passes until `done` (other tests' respawns may hold the one slot for a moment).
    async fn until(
        &self,
        idle: Option<Duration>,
        done: impl Fn(&ClaudeInfo) -> bool,
    ) -> ClaudeInfo {
        for _ in 0..200 {
            let i = self.pass(NOW, idle).await;
            if done(&i) {
                return i;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never happened: {:?}", self.pass(NOW, idle).await);
    }

    /// Several passes, with time for a respawn between them.
    async fn settle(&self, idle: Option<Duration>) {
        for _ in 0..6 {
            self.pass(NOW, idle).await;
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }
}

#[test]
fn only_an_older_version_is_outdated() {
    assert!(is_older("2.1.99", "2.1.100"));
    assert!(!is_older("2.1.100", "2.1.100"));
    assert!(!is_older("2.1.101", "2.1.100"));
    assert!(!is_older("odd", "2.1.100"));
}

#[tokio::test]
async fn an_idle_outdated_session_is_respawned_once() {
    let f = Fake::new(0xa1);
    let i = f.pass(NOW, None).await;
    assert_eq!((i.version.as_str(), i.update.as_deref()), (OLD, Some(NOW)));
    let i = f.until(IDLE, |i| i.version == NOW).await;
    assert_eq!(i.update, None);
    // Its job file still names the old version, as Claude Code leaves it until the next turn.
    f.settle(IDLE).await;
    assert_eq!(f.calls(), 1);
}

#[tokio::test]
async fn a_schedule_does_not_hold_it_back() {
    let f = Fake::new(0xa2);
    f.job_file(json!({"inFlight": {"tasks": 1, "queued": 0, "kinds": ["session_cron"]}}));
    f.until(IDLE, |i| i.version == NOW).await;
}

#[tokio::test]
async fn a_session_with_something_to_lose_is_left_alone() {
    let f = Fake::new(0xa3);
    // Off.
    f.settle(None).await;
    // Subagents or shells still running.
    f.job_file(json!({"inFlight": {"tasks": 1, "queued": 0, "kinds": ["local_bash"]}}));
    f.settle(IDLE).await;
    // Mid-turn, and waiting for an answer.
    f.job_file(json!({}));
    f.row("working", "busy", true);
    f.settle(IDLE).await;
    f.row("blocked", "waiting", true);
    f.settle(IDLE).await;
    // Active a moment ago.
    f.row("done", "idle", true);
    let t = f.path("t.jsonl");
    std::fs::write(&t, "{}\n").unwrap();
    f.job_file(json!({"linkScanPath": t}));
    f.settle(IDLE).await;
    assert_eq!(f.calls(), 0);
}

#[tokio::test]
async fn a_failed_respawn_stops_the_automatic_ones_until_a_newer_version() {
    let f = Fake::new(0xa4);
    std::fs::write(f.path("fail"), "").unwrap();
    let i = f.until(IDLE, |i| i.error.is_some()).await;
    assert!(i.error.unwrap().contains("no good"));
    f.settle(IDLE).await;
    assert_eq!(f.calls(), 1);
    // A newer one is installed: tried again.
    std::fs::remove_file(f.path("fail")).unwrap();
    std::fs::write(f.path("installed"), "2.1.401").unwrap();
    for _ in 0..200 {
        if f.pass("2.1.401", IDLE).await.version == "2.1.401" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(f.calls(), 2);
}

#[tokio::test]
async fn asked_for_it_happens_now_or_when_the_work_ends() {
    let f = Fake::new(0xa5);
    f.running(NOW);
    // Whatever version it runs.
    let got = f.cli().respawn_session(&f.sid).await.unwrap();
    assert_eq!((got, f.calls()), (model_change::APPLIED, 1));
    // Busy: later, with the automatic ones off.
    f.row("working", "busy", true);
    let got = f.cli().respawn_session(&f.sid).await.unwrap();
    assert_eq!(got, model_change::AFTER_TURN);
    assert!(f.pass(NOW, None).await.pending);
    f.settle(None).await;
    assert_eq!(f.calls(), 1);
    f.row("done", "idle", true);
    f.until(None, |i| !i.pending).await;
    assert_eq!(f.calls(), 2);
    // Stopped: nothing to do.
    f.row("done", "idle", false);
    let got = f.cli().respawn_session(&f.sid).await.unwrap();
    assert_eq!((got, f.calls()), (model_change::NEXT_START, 2));
    assert!(f.cli().respawn_session("unknown").await.is_err());
}
