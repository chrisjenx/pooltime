use super::*;
use crate::fleet::claude::chain::sample as b;
use crate::fleet::rewind::RewindMode;
use serde_json::json;

const OTHER_SID: &str = "5e55105e-0000-4000-8000-000000000000";

/// Each fake gets its own session (the session lock is per process).
static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// A synthetic session in its own config dir and git checkout, and a fake `claude` that logs
/// every call and acts like Claude Code's rewind flags:
///
/// - prompt 1 (`u(1)`) created `a.txt`; prompt 10 (`u(10)`) edited it and created `b.txt`;
/// - on disk now: `a.txt` = "two", `b.txt` = "bee"; the backup of `a.txt` at prompt 10 is "one".
struct Fake {
    dir: tempfile::TempDir,
    sid: String,
    job: String,
}

fn history(kind: &str, v: serde_json::Value) -> serde_json::Value {
    let mut v = v;
    v["type"] = json!(kind);
    v
}

fn rows() -> Vec<serde_json::Value> {
    let none = json!({"backupFileName": null, "version": 1, "backupTime": "2026-12-13T10:00:00Z"});
    vec![
        history(
            "file-history-snapshot",
            json!({"messageId": b::u(1), "snapshot": {"messageId": b::u(1), "trackedFileBackups": {}}, "isSnapshotUpdate": false}),
        ),
        b::prompt(1, None, "create a.txt"),
        b::tool_use(2, 1, "m1", "t1"),
        history(
            "file-history-delta",
            json!({"snapshotMessageId": b::u(1), "trackingPath": "a.txt", "backup": none}),
        ),
        b::tool_result(3, 2, "t1"),
        b::text(4, 3, "m2", "created"),
        b::system(5, 4, "turn_duration"),
        history(
            "file-history-snapshot",
            json!({"messageId": b::u(10), "snapshot": {"messageId": b::u(10), "trackedFileBackups": {
                "a.txt": {"backupFileName": "aaaaaaaaaaaaaaaa@v2", "version": 2, "backupTime": "2026-12-13T10:01:00Z"}
            }}, "isSnapshotUpdate": false}),
        ),
        b::prompt(10, Some(5), "edit a.txt and create b.txt"),
        b::tool_use(11, 10, "m3", "t2"),
        history(
            "file-history-delta",
            json!({"snapshotMessageId": b::u(10), "trackingPath": "b.txt", "backup": none}),
        ),
        b::tool_result(12, 11, "t2"),
        b::text(13, 12, "m4", "edited"),
        b::system(14, 13, "turn_duration"),
    ]
}

const SCRIPT: &str = r#"echo "$PWD|$*|ckpt=$CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING" >> "$FAKE_DIR/calls.log"
case "$1" in
  --version) echo "${FAKE_VERSION:-2.1.346} (Claude Code)" ;;
  agents) if [ -f "$FAKE_DIR/stopped" ]; then cat "$FAKE_DIR/agents-stopped.json"; else cat "$FAKE_DIR/agents.json"; fi ;;
  stop) touch "$FAKE_DIR/stopped"; echo "stopped $2" ;;
  respawn) rm -f "$FAKE_DIR/stopped"; echo "restarted $2" ;;
  -p)
    if [ ! -f "$FAKE_DIR/stopped" ] && grep -q '"pid"' "$FAKE_DIR/agents.json"; then
      echo "Error: That session is running in the background ($3)." >&2; exit 1
    fi
    case "$4" in
      --rewind-files)
        [ -n "$SLOW_REWIND" ] && sleep "$SLOW_REWIND"
        [ "$CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING" = 1 ] || { echo "Error: Failed to rewind: File rewinding is not enabled." >&2; exit 1; }
        echo "Files rewound to state at message $5" ;;
      --resume-session-at)
        [ -n "$NO_CUT" ] && exit 0
        printf '{"type":"system","subtype":"local_command","uuid":"00000000-0000-4000-8000-000000000998","parentUuid":"%s","isSidechain":false,"content":"%s"}\n' "$5" "$6" >> "$FAKE_TRANSCRIPT"
        printf '{"type":"system","subtype":"local_command","uuid":"00000000-0000-4000-8000-000000000999","parentUuid":"00000000-0000-4000-8000-000000000998","isSidechain":false,"content":"<local-command-stdout>x</local-command-stdout>"}\n' >> "$FAKE_TRANSCRIPT" ;;
    esac ;;
esac
"#;

impl Fake {
    fn new(state: &str, running: bool) -> Fake {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sid = format!("5e55105e-0000-4000-8000-{n:012}");
        let job = format!("5e5510{n:02}");
        let (sid_s, job_s) = (sid.as_str(), job.as_str());
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = crate::fleet::git::git(&repo, args).unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "one").unwrap();
        git(&["add", "a.txt"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "one",
        ]);
        std::fs::write(repo.join("a.txt"), "two").unwrap();
        std::fs::write(repo.join("b.txt"), "bee").unwrap();
        let repo = repo.canonicalize().unwrap();

        let cfg = root.join("cfg");
        let transcript = cfg.join("projects/-repo").join(format!("{sid_s}.jsonl"));
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, b::jsonl(&rows())).unwrap();
        let backups = cfg.join("file-history").join(sid_s);
        std::fs::create_dir_all(&backups).unwrap();
        std::fs::write(backups.join("aaaaaaaaaaaaaaaa@v2"), "one").unwrap();
        let job_dir = cfg.join("jobs").join(job_s);
        std::fs::create_dir_all(&job_dir).unwrap();
        std::fs::write(
            job_dir.join("state.json"),
            json!({"sessionId": sid_s, "name": "n", "state": state, "cwd": repo, "linkScanPath": transcript})
                .to_string(),
        )
        .unwrap();
        let row = |pid: bool| {
            let mut r = json!({"id": job_s, "sessionId": sid_s, "name": "n", "cwd": repo, "kind": "background", "state": state});
            if pid {
                r["pid"] = json!(4242);
                r["status"] = json!(if state == "working" { "busy" } else { "idle" });
            }
            json!([r]).to_string()
        };
        std::fs::write(root.join("agents.json"), row(running)).unwrap();
        std::fs::write(root.join("agents-stopped.json"), row(false)).unwrap();
        std::fs::write(root.join("claude.sh"), SCRIPT).unwrap();
        Fake {
            dir,
            sid: sid.clone(),
            job: job.clone(),
        }
    }

    fn cli(&self) -> ClaudeCli {
        let mut cli = ClaudeCli::new(vec![
            "sh".into(),
            self.dir.path().join("claude.sh").display().to_string(),
        ]);
        cli.env
            .insert("FAKE_DIR".into(), self.dir.path().display().to_string());
        cli.env.insert(
            "FAKE_TRANSCRIPT".into(),
            self.transcript().display().to_string(),
        );
        cli.config_dir = Some(self.dir.path().join("cfg"));
        cli
    }

    fn transcript(&self) -> PathBuf {
        self.dir
            .path()
            .join("cfg/projects/-repo")
            .join(format!("{}.jsonl", self.sid))
    }

    fn repo(&self) -> PathBuf {
        self.dir.path().join("repo").canonicalize().unwrap()
    }

    /// The calls after `--version` and `agents`, as `args|checkpointing`.
    fn steps(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("calls.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (_, rest) = l.split_once('|')?;
                Some(rest.to_owned())
            })
            .filter(|l| !l.starts_with("--version") && !l.starts_with("agents"))
            .collect()
    }
}

fn req(uuid: &str, mode: RewindMode) -> RewindRequest {
    RewindRequest {
        message_uuid: uuid.into(),
        mode,
        force: false,
        dry_run: false,
    }
}

#[test]
fn versions_are_gated_on_the_tested_range() {
    let gate = Gate::default();
    assert!(supported(Some("2.1.346"), &gate).is_ok());
    assert!(supported(Some("2.1.400"), &gate).is_ok());
    let old = supported(Some("2.1.345"), &gate).unwrap_err();
    assert!(
        old.contains("2.1.346") && old.contains("any_claude_version"),
        "{old}"
    );
    assert!(supported(Some("2.2.0"), &gate).is_err());
    assert!(supported(None, &gate).is_err());
    let any = Gate {
        any_version: true,
        ..Gate::default()
    };
    assert!(supported(Some("1.0.0"), &any).is_ok());
    let off = Gate {
        enabled: false,
        any_version: true,
    };
    assert!(supported(Some("2.1.346"), &off)
        .unwrap_err()
        .contains("turned off"));
}

#[tokio::test]
async fn points_are_the_live_prompts_with_what_a_restore_changes() {
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    let pts = fake
        .cli()
        .rewind_points(sid, &Gate::default())
        .await
        .unwrap();
    assert!(pts.supported && !pts.busy);
    assert_eq!(pts.cc_version.as_deref(), Some("2.1.346"));
    let p = &pts.points;
    assert_eq!(p.len(), 2);
    assert_eq!(
        (p[0].uuid.as_str(), p[0].text.as_str()),
        (&*b::u(1), "create a.txt")
    );
    assert!(
        !p[0].conversation,
        "nothing before the first prompt to cut at"
    );
    assert!(p[0].code);
    assert_eq!(p[0].files, ["a.txt", "b.txt"], "neither existed then");
    assert_eq!(p[1].uuid, b::u(10));
    assert!(p[1].conversation && p[1].code);
    assert_eq!(p[1].files, ["a.txt", "b.txt"]);
    assert_eq!(p[1].at.as_deref(), Some("2026-12-13T10:10:00.000Z"));
    // Nothing ran but the listing and the version.
    assert!(fake.steps().is_empty(), "{:?}", fake.steps());

    let old = fake.cli();
    let mut old = old;
    old.env.insert("FAKE_VERSION".into(), "2.1.100".into());
    let pts = old.rewind_points(sid, &Gate::default()).await.unwrap();
    assert!(!pts.supported && pts.unsupported.unwrap().contains("2.1.100"));
    assert_eq!(pts.points.len(), 2, "the timeline still shows");
}

#[tokio::test]
async fn a_missing_backup_or_snapshot_makes_code_unavailable() {
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    std::fs::remove_file(
        fake.dir
            .path()
            .join("cfg/file-history")
            .join(sid)
            .join("aaaaaaaaaaaaaaaa@v2"),
    )
    .unwrap();
    let pts = fake
        .cli()
        .rewind_points(sid, &Gate::default())
        .await
        .unwrap();
    assert!(!pts.points[1].code);
    assert!(pts.points[1]
        .code_unavailable
        .as_deref()
        .unwrap()
        .contains("a.txt is gone"));
    assert!(pts.points[0].code, "the first prompt needs no backup");
    let err = fake
        .cli()
        .rewind(sid, &req(&b::u(10), RewindMode::Both), &Gate::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("cannot be restored"), "{err}");
    assert!(fake.steps().is_empty(), "refused before anything ran");
}

#[tokio::test]
async fn both_runs_stop_files_cut_and_restart_in_that_order() {
    let fake = Fake::new("done", true);
    let (sid, job) = (fake.sid.as_str(), fake.job.as_str());
    let out = fake
        .cli()
        .rewind(sid, &req(&b::u(10), RewindMode::Both), &Gate::default())
        .await
        .unwrap();
    let repo = fake.repo().display().to_string();
    assert_eq!(
        fake.steps(),
        [
            format!("stop {job}|ckpt="),
            format!("-p --resume {sid} --rewind-files {}|ckpt=1", b::u(10)),
            format!(
                "-p --resume {sid} --resume-session-at {} /status|ckpt=",
                b::u(5)
            ),
            format!("respawn {job}|ckpt="),
        ]
    );
    let calls = std::fs::read_to_string(fake.dir.path().join("calls.log")).unwrap();
    assert!(
        calls
            .lines()
            .filter(|l| l.contains("-p --resume"))
            .all(|l| l.starts_with(&repo)),
        "the flags run in the session's folder"
    );
    assert_eq!(out.prompt, "edit a.txt and create b.txt");
    assert_eq!(
        (out.restore, out.delete),
        (vec!["a.txt".to_owned()], vec!["b.txt".to_owned()])
    );
    assert!(out.restarted && !out.dry_run);
    // The work tree, untracked file included, is kept in the safety ref.
    let r = out.safety_ref.unwrap();
    assert!(
        r.starts_with(&format!("refs/pooltime/rewind/{sid}/")),
        "{r}"
    );
    let show =
        |spec: &str| crate::fleet::git::git_out(&fake.repo(), &["show", spec]).unwrap_or_default();
    assert_eq!(show(&format!("{r}:a.txt")), "two");
    assert_eq!(show(&format!("{r}:b.txt")), "bee");
    let at = crate::fleet::git::git_out(&fake.repo(), &["rev-parse", &r]).unwrap();
    assert_eq!(out.safety_commit.as_deref(), Some(at.trim()));
    // The checkout's own index is untouched: b.txt is still untracked.
    let status = crate::fleet::git::git_out(&fake.repo(), &["status", "--porcelain"]).unwrap();
    assert!(
        status.contains("?? b.txt") && status.contains(" M a.txt"),
        "{status}"
    );
    // The cut is the live end now: the rewound prompt is gone from the points.
    let pts = fake
        .cli()
        .rewind_points(sid, &Gate::default())
        .await
        .unwrap();
    assert_eq!(pts.points.len(), 1);
}

#[tokio::test]
async fn conversation_only_runs_no_file_restore_and_a_stopped_session_stays_stopped() {
    let fake = Fake::new("done", false);
    let (sid, job) = (fake.sid.as_str(), fake.job.as_str());
    let out = fake
        .cli()
        .rewind(
            sid,
            &req(&b::u(10), RewindMode::Conversation),
            &Gate::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        fake.steps(),
        [
            format!("stop {job}|ckpt="),
            format!(
                "-p --resume {sid} --resume-session-at {} /status|ckpt=",
                b::u(5)
            ),
        ]
    );
    assert!(out.restore.is_empty() && out.delete.is_empty() && out.safety_ref.is_none());
    assert!(!out.restarted);
}

#[tokio::test]
async fn code_only_to_the_first_prompt_and_conversation_to_it_is_refused() {
    let fake = Fake::new("done", true);
    let (sid, job) = (fake.sid.as_str(), fake.job.as_str());
    let err = fake
        .cli()
        .rewind(
            sid,
            &req(&b::u(1), RewindMode::Conversation),
            &Gate::default(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("first message"), "{err}");
    assert!(fake.steps().is_empty());
    let out = fake
        .cli()
        .rewind(sid, &req(&b::u(1), RewindMode::Code), &Gate::default())
        .await
        .unwrap();
    assert_eq!(out.delete, ["a.txt", "b.txt"]);
    assert_eq!(
        fake.steps(),
        [
            format!("stop {job}|ckpt="),
            format!("-p --resume {sid} --rewind-files {}|ckpt=1", b::u(1)),
            format!("respawn {job}|ckpt="),
        ]
    );
}

#[tokio::test]
async fn only_prompts_of_the_live_conversation_are_accepted() {
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    for bad in [
        b::u(77),            // unknown
        b::u(11),            // an assistant row
        "--help".to_owned(), // a flag
        "../x".to_owned(),   // not an id
    ] {
        let err = fake
            .cli()
            .rewind(sid, &req(&bad, RewindMode::Both), &Gate::default())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("not one of the session's prompts") || err.contains("not a message id"),
            "{bad}: {err}"
        );
    }
    // Once rewound away, a prompt is on a dead branch.
    fake.cli()
        .rewind(
            sid,
            &req(&b::u(10), RewindMode::Conversation),
            &Gate::default(),
        )
        .await
        .unwrap();
    let err = fake
        .cli()
        .rewind(
            sid,
            &req(&b::u(10), RewindMode::Conversation),
            &Gate::default(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("rewound away"), "{err}");
}

#[tokio::test]
async fn a_running_turn_needs_force() {
    let fake = Fake::new("working", true);
    let (sid, job) = (fake.sid.as_str(), fake.job.as_str());
    let cli = fake.cli();
    let pts = cli.rewind_points(sid, &Gate::default()).await.unwrap();
    assert!(pts.busy);
    let err = cli
        .rewind(
            sid,
            &req(&b::u(10), RewindMode::Conversation),
            &Gate::default(),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("middle of a turn"), "{err}");
    assert!(fake.steps().is_empty());
    let mut forced = req(&b::u(10), RewindMode::Conversation);
    forced.force = true;
    cli.rewind(sid, &forced, &Gate::default()).await.unwrap();
    assert_eq!(fake.steps()[0], format!("stop {job}|ckpt="));
}

#[tokio::test]
async fn an_untested_version_is_refused_unless_allowed() {
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    let mut cli = fake.cli();
    cli.env.insert("FAKE_VERSION".into(), "2.3.0".into());
    let err = cli
        .rewind(sid, &req(&b::u(10), RewindMode::Both), &Gate::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("tested with Claude Code"), "{err}");
    assert!(fake.steps().is_empty());
    let any = Gate {
        any_version: true,
        ..Gate::default()
    };
    cli.rewind(sid, &req(&b::u(10), RewindMode::Both), &any)
        .await
        .unwrap();
    assert_eq!(fake.steps().len(), 4);
}

#[tokio::test]
async fn a_dry_run_changes_nothing() {
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    let mut r = req(&b::u(10), RewindMode::Both);
    r.dry_run = true;
    let out = fake.cli().rewind(sid, &r, &Gate::default()).await.unwrap();
    assert!(out.dry_run && out.safety_ref.is_none());
    assert_eq!((out.restore.len(), out.delete.len()), (1, 1));
    assert!(fake.steps().is_empty());
    let refs =
        crate::fleet::git::git_out(&fake.repo(), &["for-each-ref", "refs/pooltime"]).unwrap();
    assert!(refs.trim().is_empty());
}

#[tokio::test]
async fn a_cut_that_did_not_happen_is_an_error() {
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    let mut cli = fake.cli();
    cli.env.insert("NO_CUT".into(), "1".into());
    let err = cli
        .rewind(
            sid,
            &req(&b::u(10), RewindMode::Conversation),
            &Gate::default(),
        )
        .await
        .unwrap_err();
    let err = format!("{err:#}");
    assert!(
        err.contains("does not end at the cut") && err.contains("done so far: stopped"),
        "{err}"
    );
}

#[tokio::test]
async fn a_reply_waits_for_a_rewind_and_a_second_rewind_is_refused() {
    let fake = Fake::new("done", true);
    let (sid, job) = (fake.sid.as_str(), fake.job.as_str());
    let mut slow = fake.cli();
    slow.env.insert("SLOW_REWIND".into(), "1".into());
    let owned = sid.to_owned();
    let rewind = tokio::spawn(async move {
        slow.rewind(&owned, &req(&b::u(10), RewindMode::Code), &Gate::default())
            .await
    });
    // Let the rewind take the lock and reach the slow step.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !fake.steps().iter().any(|s| s.contains("--rewind-files")) {
        assert!(
            std::time::Instant::now() < deadline,
            "the rewind did not start"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let err = fake
        .cli()
        .rewind(sid, &req(&b::u(10), RewindMode::Code), &Gate::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("busy with another rewind"), "{err}");
    // The reply waits for the rewind (its slow step sleeps a second; a reply alone takes about
    // the 300 ms a test restart is waited for), then is queued and delivered by a restart.
    let t0 = std::time::Instant::now();
    fake.cli().reply_session(sid, "carry on").await.unwrap();
    assert!(
        t0.elapsed() >= std::time::Duration::from_millis(700),
        "the reply did not wait: {:?}",
        t0.elapsed()
    );
    rewind.await.unwrap().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while fake
        .steps()
        .iter()
        .filter(|s| s.starts_with("respawn"))
        .count()
        < 2
    {
        assert!(std::time::Instant::now() < deadline, "{:?}", fake.steps());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let steps = fake.steps();
    let files = steps
        .iter()
        .position(|s| s.contains("--rewind-files"))
        .unwrap();
    let first_respawn = steps.iter().position(|s| s.starts_with("respawn")).unwrap();
    assert!(files < first_respawn, "{steps:?}");
    let state: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            fake.dir
                .path()
                .join("cfg/jobs")
                .join(job)
                .join("state.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(state["queuedPrompt"], "carry on");
}

#[test]
fn the_safety_ref_is_skipped_outside_git_and_on_a_clean_tree() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(safety_ref(dir.path(), OTHER_SID).unwrap(), None);
    let git = |args: &[&str]| {
        assert!(crate::fleet::git::git(dir.path(), args)
            .unwrap()
            .status
            .success())
    };
    git(&["init", "-q"]);
    // No commit yet, but a file: kept with no parent.
    std::fs::write(dir.path().join("new.txt"), "n").unwrap();
    let (r, _) = safety_ref(dir.path(), OTHER_SID).unwrap().unwrap();
    assert_eq!(
        crate::fleet::git::git_out(dir.path(), &["show", &format!("{r}:new.txt")]).unwrap(),
        "n"
    );
    git(&["add", "new.txt"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "commit",
        "-qm",
        "x",
    ]);
    assert_eq!(
        safety_ref(dir.path(), OTHER_SID).unwrap(),
        None,
        "clean: HEAD is the safety"
    );
    assert!(safety_ref(dir.path(), "--bad").is_err());
}
