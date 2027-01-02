use std::path::PathBuf;

use serde_json::{json, Value};

use super::*;

const SID: &str = "e32fa35d-7832-2222-3333-444444444444";

/// A session that was woken with "go on", with no service to reach: the files of its job.
struct Fx {
    dir: tempfile::TempDir,
    woke: Woke,
}

impl Fx {
    fn new() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("jobs/e32fa35d")).unwrap();
        let since = crate::util::now_ms() - 1_000;
        let f = Fx {
            woke: Woke {
                session_id: SID.into(),
                key: SID.into(),
                job_id: "e32fa35d".into(),
                text: "from before\ngo on".into(),
                since,
            },
            dir,
        };
        f.talk(&[]);
        f
    }

    fn cli(&self) -> ClaudeCli {
        let mut cli = ClaudeCli::new(vec!["false".into()]);
        cli.config_dir = Some(self.dir.path().to_owned());
        cli.control_socket = Some(self.dir.path().join("none"));
        cli
    }

    fn file(&self) -> PathBuf {
        self.dir.path().join("t.jsonl")
    }

    fn state(&self, state: &str, queued: Option<&str>) {
        let v = json!({"sessionId": SID, "state": state, "queuedPrompt": queued,
            "linkScanPath": self.file()});
        let file = self.dir.path().join("jobs/e32fa35d/state.json");
        std::fs::write(file, v.to_string()).unwrap();
    }

    fn talk(&self, rows: &[Value]) {
        let rows: Vec<String> = rows.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(self.file(), rows.concat()).unwrap();
    }

    async fn fate(&self) -> Fate {
        self.cli().fate(&self.woke, true).await
    }
}

fn at(ms: u64) -> String {
    let t = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).unwrap();
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

fn user(ms: u64, text: &str) -> Value {
    json!({"type": "user", "timestamp": at(ms), "message": {"role": "user", "content": text}})
}

#[tokio::test]
async fn only_a_crash_without_the_message_in_the_conversation_is_a_loss() {
    let f = Fx::new();
    for state in ["crashed", "resuming"] {
        f.state(state, None);
        assert_eq!(f.fate().await, Fate::Lost, "{state}");
    }
    for state in ["starting", "running", "working", "done", "failed"] {
        f.state(state, None);
        assert_eq!(f.fate().await, Fate::Unknown, "{state}");
    }
    // It waits for the next start, which gets it.
    f.state("crashed", Some("from before\ngo on"));
    assert_eq!(f.fate().await, Fate::Unread);
    f.state("stopped", None);
    assert_eq!(f.fate().await, Fate::Stopped);

    f.state("crashed", None);
    let now = f.woke.since + 10;
    // The same words from before, and some that only waited in the process that is gone.
    let waits = json!({"type": "queue-operation", "operation": "enqueue", "timestamp": at(now),
        "content": "from before\ngo on"});
    f.talk(&[user(f.woke.since - 5_000, "from before\ngo on"), waits]);
    assert_eq!(f.fate().await, Fate::Lost);
    f.talk(&[user(now, "from before\ngo on")]);
    assert_eq!(f.fate().await, Fate::Over);
    // A conversation that can't be read says nothing.
    std::fs::remove_file(f.file()).unwrap();
    assert!(matches!(f.fate().await, Fate::Unread | Fate::Lost));
    // Its user stopped it since.
    f.talk(&[]);
    jobfiles::set_stopped(f.dir.path(), "e32fa35d");
    assert_eq!(f.fate().await, Fate::Over);
}

#[tokio::test]
async fn one_that_was_read_or_stopped_is_not_sent_again() {
    let long = Duration::from_secs(60);
    let f = Fx::new();
    f.state("crashed", None);
    f.talk(&[user(f.woke.since + 10, "from before\ngo on")]);
    assert!(
        !f.cli()
            .read_or_again(&f.woke, &Turn::new(&f.woke), long)
            .await
    );
    f.talk(&[]);
    jobfiles::set_stopped(f.dir.path(), "e32fa35d");
    assert!(
        !f.cli()
            .read_or_again(&f.woke, &Turn::new(&f.woke), long)
            .await
    );
}

#[test]
fn whatever_goes_to_the_session_next_ends_it() {
    let woke = |key: &str| Woke {
        key: key.into(),
        session_id: format!("{key}-other-id"),
        ..Fx::new().woke
    };
    let (one, two) = (Turn::new(&woke("lost-1")), Turn::new(&woke("lost-2")));
    assert!(!one.over() && !two.over());
    super::super::model::note_reply("lost-1-other-id");
    assert!(one.over() && !two.over());
    let again = Turn::new(&woke("lost-2"));
    assert!(two.over() && !again.over());
    drop(two);
    assert!(!again.over());
}

#[tokio::test]
async fn words_of_a_person_since_are_newer_and_others_are_not() {
    let f = Fx::new();
    f.state("running", None);
    let now = f.woke.since + 10;
    let from = |kind: &str| {
        let mut row = user(now, "a word");
        row["origin"] = json!({"kind": kind});
        row
    };
    let restarted = format!(
        "Continue from where you left off. Note: {}",
        arrived::RESTARTED
    );
    f.talk(&[
        from("peer"),
        from("task-notification"),
        user(now, &restarted),
        user(f.woke.since - 5_000, "an older word"),
    ]);
    assert_eq!(f.fate().await, Fate::Unknown);
    f.talk(&[from("human")]);
    assert_eq!(f.fate().await, Fate::Newer);
    let during = json!({"type": "attachment", "timestamp": at(now), "attachment":
        {"type": "queued_command", "prompt": "don't", "origin": {"kind": "human"}}});
    let result = |text: &str| {
        json!({"type": "user", "timestamp": at(now), "message": {"content":
            [{"type": "tool_result", "tool_use_id": "t1", "content": text}]}})
    };
    let mut answer = result("Your questions have been answered");
    answer["toolUseResult"] = json!({"answers": {"Go on?": "No"}});
    for row in [during, answer, result("User has approved your plan.")] {
        f.talk(&[row]);
        assert_eq!(f.fate().await, Fate::Newer);
    }
    f.talk(&[result("a file's text")]);
    assert_eq!(f.fate().await, Fate::Unknown);
    f.talk(&[from("human"), user(now, "from before\ngo on")]);
    assert_eq!(f.fate().await, Fate::Over);
}
