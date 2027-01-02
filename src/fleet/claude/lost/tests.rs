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
        self.cli().fate(&self.woke).await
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
    assert_eq!(f.fate().await, Fate::Unknown);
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
    assert_eq!(f.fate().await, Fate::Unknown);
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

/// A start failed, and another reply was queued behind the first one: that looks after both.
#[test]
fn a_reply_queued_behind_another_takes_it_over() {
    let woke = |key: &str, text: &str| Woke {
        key: key.into(),
        text: text.into(),
        ..Fx::new().woke
    };
    let first = Turn::new(&woke("one", "go on"));
    // Another session's, and one that came once the first was given to a process.
    let others = [woke("two", "go on\nand more"), woke("one", "go on with it")];
    let others = others.map(|w| Turn::new(&w));
    assert!(!first.over());
    let both = Turn::new(&woke("one", "go on\nand more"));
    assert!(first.over() && !both.over());
    assert!(others.iter().all(|t| !t.over()));
    drop(first);
    assert!(!both.over());
}
