//! A session stays as it was made, whatever Claude Code writes into its `state.json` meanwhile. The fake
//! `claude` does what the real one (2.1.358) was seen to do: it reads the file as it ends a session, and
//! writes its copy back once `claude stop` has returned.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use super::*;

const JOB: &str = "a1b2c3d4";

/// Ends the session and writes the file as it was before, 300 ms after `stop` returned.
const LATE: &str = r#"cp "$S" "$FAKE_DIR/old"; rm -f "$FAKE_DIR/up"
(sleep 0.3; sed 's/"state": *"[a-z]*"/"state":"stopped"/' "$FAKE_DIR/old" > "$FAKE_DIR/new"
 mv "$FAKE_DIR/new" "$S"; touch "$FAKE_DIR/wrote") > /dev/null 2>&1 &"#;
/// Ends it before `stop` returns.
const AT_ONCE: &str = r#"rm -f "$FAKE_DIR/up"
sed 's/"state": *"[a-z]*"/"state":"stopped"/' "$S" > "$FAKE_DIR/new"; mv "$FAKE_DIR/new" "$S""#;
/// Says at once that it was stopped; its process goes on for a moment, and writes the file as it was.
const LINGERS: &str = r#"cp "$S" "$FAKE_DIR/old"
sed 's/"state": *"[a-z]*"/"state":"stopped"/' "$S" > "$FAKE_DIR/new"; mv "$FAKE_DIR/new" "$S"
(sleep 0.3; cp "$FAKE_DIR/old" "$FAKE_DIR/new"; mv "$FAKE_DIR/new" "$S"
 rm -f "$FAKE_DIR/up"; touch "$FAKE_DIR/wrote") > /dev/null 2>&1 &"#;
/// The file as the test began, flags and all.
const OLD_FLAGS: &str = r#"cp "$FAKE_DIR/first" "$S""#;

struct Fake {
    dir: tempfile::TempDir,
    /// Its own, as locks and marks are the whole process's.
    sid: String,
}

impl Fake {
    /// A session with all its tools that runs, and how it is ended.
    fn new(stop: &str) -> Fake {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let f = Fake {
            dir: tempfile::tempdir().unwrap(),
            sid: format!("{JOB}-0000-0000-00f1-{n:012}"),
        };
        std::fs::create_dir_all(f.job()).unwrap();
        let state = json!({"sessionId": f.sid, "state": "working", "keep": 1,
            "respawnFlags": ["--name=n", "--model", "opus"]});
        for file in [f.job().join("state.json"), f.path("first")] {
            std::fs::write(file, state.to_string()).unwrap();
        }
        let row = json!({"id": JOB, "sessionId": f.sid, "name": "n", "cwd": "/r",
            "kind": "background", "state": "working"});
        let mut up = row.clone();
        up["pid"] = json!(4_000_000);
        f.put("down.json", &json!([row]).to_string());
        f.put("up.json", &json!([up]).to_string());
        f.put("up", "");
        f.put("stop.sh", stop);
        f.put("agents.sh", "");
        let script = r#"echo "$1" >> "$FAKE_DIR/calls"
S="$FAKE_DIR/cfg/jobs/a1b2c3d4/state.json"
case "$1" in
  agents) . "$FAKE_DIR/agents.sh"
    if [ -e "$FAKE_DIR/up" ]; then cat "$FAKE_DIR/up.json"; else cat "$FAKE_DIR/down.json"; fi ;;
  stop) . "$FAKE_DIR/stop.sh" ;;
  respawn) cp "$S" "$FAKE_DIR/start"; mv "$FAKE_DIR/start" "$FAKE_DIR/started"; touch "$FAKE_DIR/up"
    sed 's/"state": *"[a-z]*"/"state":"working"/' "$S" > "$FAKE_DIR/run"; mv "$FAKE_DIR/run" "$S" ;;
esac
"#;
        f.put("claude.sh", script);
        f
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn put(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    fn job(&self) -> PathBuf {
        self.path("cfg/jobs").join(JOB)
    }

    fn cli(&self) -> ClaudeCli {
        let script = self.path("claude.sh").display().to_string();
        let mut cli = ClaudeCli::new(vec!["sh".into(), script]);
        let dir = self.dir.path().display().to_string();
        cli.env.insert("FAKE_DIR".into(), dir);
        cli.config_dir = Some(self.path("cfg"));
        cli
    }

    fn state(&self) -> Value {
        let text = std::fs::read_to_string(self.job().join("state.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// Whether it can only read by the flags in `v`.
    fn only_reads(v: &Value) -> bool {
        let flags = v["respawnFlags"].as_array().unwrap();
        is_on(
            &flags
                .iter()
                .map(|f| f.as_str().unwrap().into())
                .collect::<Vec<_>>(),
        )
    }

    /// The file it is started with from now on, once it is: a restart goes on behind its answer.
    async fn starts(&self) -> Value {
        let until = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(v) = self.started() {
                std::fs::remove_file(self.path("started")).unwrap();
                return v;
            }
            assert!(tokio::time::Instant::now() < until);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn started(&self) -> Option<Value> {
        let text = std::fs::read_to_string(self.path("started")).ok()?;
        Some(serde_json::from_str(&text).unwrap())
    }

    fn calls(&self, what: &str) -> usize {
        let all = std::fs::read_to_string(self.path("calls")).unwrap_or_default();
        all.lines().filter(|l| *l == what).count()
    }

    async fn hold(&self) -> Result<()> {
        self.cli()
            .set_read_only(&self.sid, Some(only()), None)
            .await
    }

    /// Once the late write of [`LATE`] is there.
    async fn settled(&self) {
        let until = tokio::time::Instant::now() + Duration::from_secs(20);
        while !self.path("wrote").exists() {
            assert!(tokio::time::Instant::now() < until);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn only() -> Vec<String> {
    flags(
        "fleet",
        json!({"type": "http", "url": "https://fleet.example/x"}),
    )
}

#[tokio::test]
async fn what_claude_code_writes_as_it_ends_the_session_does_not_undo_it() {
    let f = Fake::new(LATE);
    f.hold().await.unwrap();
    f.settled().await;
    assert!(Fake::only_reads(&f.state()), "{}", f.state());
    assert_eq!(f.state()["keep"], 1);
    assert!(!f.path("up").exists());
}

#[tokio::test]
async fn nor_does_what_its_process_writes_after_the_word_that_it_was_stopped() {
    let f = Fake::new(LINGERS);
    f.hold().await.unwrap();
    assert!(f.path("wrote").exists(), "its flags wait for the process");
    assert_eq!(f.calls("stop"), 1);
    assert!(Fake::only_reads(&f.state()), "{}", f.state());
}

#[test]
fn a_session_is_seen_to_once_at_a_time() {
    let (dir, other) = (Path::new("/a"), Path::new("/b"));
    let one = Lost::take(dir, "s").unwrap();
    assert!(Lost::take(dir, "s").is_none());
    assert!(Lost::take(dir, "s").is_none(), "the one held stays so");
    assert!(Lost::take(dir, "t").is_some() && Lost::take(other, "s").is_some());
    drop(one);
    assert!(Lost::take(dir, "s").is_some());
}

#[tokio::test]
async fn one_whose_work_was_over_is_held_though_nothing_says_that_it_was_stopped() {
    let f = Fake::new(r#"rm -f "$FAKE_DIR/up""#);
    let done = f.state().to_string().replace("working", "done");
    f.put(&format!("cfg/jobs/{JOB}/state.json"), &done);
    f.hold().await.unwrap();
    assert!(Fake::only_reads(&f.state()), "{}", f.state());
    assert_eq!(f.state()["state"], "done");
}

#[tokio::test]
async fn nor_does_it_undo_the_way_back_or_lose_what_the_session_is_told() {
    let f = Fake::new(AT_ONCE);
    f.hold().await.unwrap();
    f.cli().respawn(JOB).await.unwrap();
    assert!(Fake::only_reads(&f.starts().await));
    f.put("stop.sh", LATE);
    let cli = f.cli();
    let on = cli.set_read_only(&f.sid, None, Some("you may work now"));
    on.await.unwrap();
    f.settled().await;
    let with = f.starts().await;
    assert!(!Fake::only_reads(&with), "{with}");
    assert_eq!(with["queuedPrompt"], "you may work now");
    assert!(!Fake::only_reads(&f.state()), "{}", f.state());
}

#[tokio::test]
async fn one_that_is_still_starting_is_stopped_too() {
    let f = Fake::new(LATE);
    // Claude Code lists it without a process for a moment.
    std::fs::remove_file(f.path("up")).unwrap();
    f.hold().await.unwrap();
    assert_eq!(f.calls("stop"), 1);
    assert!(Fake::only_reads(&f.state()), "{}", f.state());
}

#[tokio::test]
async fn one_that_is_being_restarted_is_held_once_that_is_over() {
    let f = Fake::new(AT_ONCE);
    let restart = crate::fleet::claude::lock::restarting(&f.sid);
    let cli = f.cli();
    let hold = cli.set_read_only(&f.sid, Some(only()), None);
    tokio::pin!(hold);
    let early = tokio::time::timeout(Duration::from_millis(300), &mut hold).await;
    assert!(early.is_err(), "{early:?}");
    assert_eq!(f.calls("stop"), 0);
    drop(restart);
    hold.await.unwrap();
    assert!(Fake::only_reads(&f.state()), "{}", f.state());
}

#[tokio::test]
async fn flags_lost_later_are_back_before_it_starts() {
    let f = Fake::new(AT_ONCE);
    f.hold().await.unwrap();
    std::fs::copy(f.path("first"), f.job().join("state.json")).unwrap();
    assert!(f.cli().only_reads(&f.sid).await.unwrap(), "it isn't moved");
    f.cli().respawn(JOB).await.unwrap();
    assert!(Fake::only_reads(&f.starts().await));
}

#[tokio::test]
async fn it_does_not_start_when_it_cannot_be_told() {
    let f = Fake::new(AT_ONCE);
    f.hold().await.unwrap();
    std::fs::copy(f.path("first"), f.job().join("state.json")).unwrap();
    f.put(&format!("cfg/jobs/{JOB}/{}", jobfiles::READ_ONLY), "cut of");
    assert!(f.cli().respawn(JOB).await.is_err());
    assert_eq!(f.started(), None);
}

#[tokio::test]
async fn it_is_not_said_to_be_held_while_the_flags_do_not_stay() {
    let f = Fake::new(AT_ONCE);
    f.put("agents.sh", OLD_FLAGS);
    let why = f.hold().await.unwrap_err().to_string();
    assert!(why.contains("don't stay"), "{why}");
    // Nor while it goes on running.
    let f = Fake::new("true");
    assert!(f.hold().await.is_err());
    assert!(!Fake::only_reads(&f.state()), "no report says so either");
}

#[tokio::test]
async fn it_is_stopped_though_that_cannot_be_noted() {
    let f = Fake::new(AT_ONCE);
    // As a session could leave it while it had all its tools.
    std::fs::create_dir(f.job().join(jobfiles::READ_ONLY)).unwrap();
    assert!(f.hold().await.is_err(), "it is tried again");
    assert!(!f.path("up").exists());
    assert!(Fake::only_reads(&f.state()), "{}", f.state());
    // A link is not followed, and a note that can't be read stops what runs.
    std::fs::remove_dir(f.job().join(jobfiles::READ_ONLY)).unwrap();
    f.put("elsewhere", "mine");
    std::os::unix::fs::symlink(f.path("elsewhere"), f.job().join(jobfiles::READ_ONLY)).unwrap();
    std::fs::copy(f.path("first"), f.job().join("state.json")).unwrap();
    f.put("up", "");
    assert!(f.cli().hold_again(&f.sid).await.is_err());
    assert!(!f.path("up").exists());
    f.hold().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(f.path("elsewhere")).unwrap(),
        "mine"
    );
    assert!(f.cli().before_start(JOB).await.is_ok());
}

#[tokio::test]
async fn each_listing_sees_to_one_that_lost_them() {
    let f = Fake::new(AT_ONCE);
    f.hold().await.unwrap();
    let lose = || std::fs::copy(f.path("first"), f.job().join("state.json")).unwrap();
    lose();
    f.put("up", "");
    let cli = f.cli();
    let rows = cli.list_without_prs().await.unwrap();
    assert!(!rows[0].read_only);
    for seen_to in cli.hold_pass(&rows) {
        seen_to.await.unwrap();
    }
    assert!(Fake::only_reads(&f.state()), "{}", f.state());
    assert!(!f.path("up").exists(), "what ran with all its tools ended");
    // Let work since that listing, it is left alone.
    cli.set_read_only(&f.sid, None, None).await.unwrap();
    let stops = f.calls("stop");
    assert!(
        cli.hold_pass(&rows).is_empty(),
        "without a note it is the user's"
    );
    f.starts().await;
    crate::fleet::claude::lock::wait_restarts(&f.sid, Duration::from_secs(20))
        .await
        .unwrap();
    cli.hold_again(&f.sid).await.unwrap();
    assert!(!Fake::only_reads(&f.state()));
    assert_eq!(f.calls("stop"), stops);
}
