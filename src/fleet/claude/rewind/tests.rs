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
  respawn)
    touch "$FAKE_DIR/respawning"
    [ -n "$SLOW_RESPAWN" ] && sleep "$SLOW_RESPAWN"
    rm -f "$FAKE_DIR/stopped"
    echo "$PWD|respawn-done|" >> "$FAKE_DIR/calls.log"
    echo "restarted $2" ;;
  -p)
    if [ ! -f "$FAKE_DIR/stopped" ] && grep -q '"pid"' "$FAKE_DIR/agents.json"; then
      echo "Error: That session is running in the background ($3)." >&2; exit 1
    fi
    case "$4" in
      --rewind-files)
        [ -n "$SLOW_REWIND" ] && sleep "$SLOW_REWIND"
        [ "$CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING" = 1 ] || { echo "Error: Failed to rewind: File rewinding is not enabled." >&2; exit 1; }
        echo "$PWD|rewind-files-done|" >> "$FAKE_DIR/calls.log"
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

    /// [`Fake::steps`] once the background restart has run: the answer waits for it only
    /// briefly, which a loaded test runner can outlast.
    async fn steps_restarted(&self) -> Vec<String> {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let steps = self.steps();
            if steps.iter().any(|s| s.starts_with("respawn")) || std::time::Instant::now() > until {
                return steps;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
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
            .filter(|l| {
                !l.starts_with("--version")
                    && !l.starts_with("agents")
                    && !l.starts_with("rewind-files-done")
                    && !l.starts_with("respawn-done")
            })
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

/// A session that moved here without an earlier copy that held a secret: no code rewind over it
/// (it says why), and the conversation still rewinds.
#[tokio::test]
async fn a_backup_a_move_held_back_only_stops_the_code_rewinds_that_need_it() {
    use crate::fleet::agent::moves::conversation;
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    let cfg = fake.dir.path().join("cfg");
    let backup = cfg
        .join("file-history")
        .join(sid)
        .join("aaaaaaaaaaaaaaaa@v2");
    std::fs::write(&backup, "API_TOKEN=VALUE-A-FAKE\n").unwrap();
    let conv = conversation::files(&cfg, &conversation::Ids::of(&cfg, None, sid).unwrap());
    assert_eq!(conv.left.len(), 1);
    assert_eq!(conv.left[0].path, "a.txt");
    assert!(conv.files.iter().all(|(p, _)| *p != backup));
    // As on the target: only what was carried is there.
    std::fs::remove_file(&backup).unwrap();
    let pts = fake
        .cli()
        .rewind_points(sid, &Gate::default())
        .await
        .unwrap();
    assert!(pts.points[0].code && !pts.points[1].code);
    let why = pts.points[1].code_unavailable.as_deref().unwrap();
    assert!(why.contains("stays behind when a session moves"), "{why}");
    assert!(pts.points[1].conversation);
    fake.cli()
        .rewind(
            sid,
            &req(&b::u(10), RewindMode::Conversation),
            &Gate::default(),
        )
        .await
        .unwrap();
}

/// After a `/clear` or a resume the session runs a conversation with an id of its own: that is the one to
/// cut, and the copies of its files are under it.
#[tokio::test]
async fn a_session_that_was_cleared_is_rewound_in_the_conversation_it_runs_now() {
    let fake = Fake::new("done", true);
    let (sid, job) = (fake.sid.as_str(), fake.job.as_str());
    let now = format!("c1ea4ed0-{}", &sid[9..]);
    let cfg = fake.dir.path().join("cfg");
    let (old, new) = (
        fake.transcript(),
        cfg.join(format!("projects/-repo/{now}.jsonl")),
    );
    std::fs::rename(&old, &new).unwrap();
    std::fs::write(&old, "").unwrap();
    let copies = cfg.join("file-history");
    std::fs::rename(copies.join(sid), copies.join(&now)).unwrap();
    let state = cfg.join("jobs").join(job).join("state.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    v["resumeSessionId"] = json!(now);
    v["linkScanPath"] = json!(new);
    std::fs::write(&state, v.to_string()).unwrap();
    let mut cli = fake.cli();
    cli.env
        .insert("FAKE_TRANSCRIPT".into(), new.display().to_string());
    let out = cli
        .rewind(sid, &req(&b::u(10), RewindMode::Both), &Gate::default())
        .await
        .unwrap();
    assert_eq!(out.restore, ["a.txt"]);
    let steps = fake.steps_restarted().await;
    assert!(
        steps[1].starts_with(&format!("-p --resume {now} --rewind-files")),
        "{steps:?}"
    );
    assert!(
        steps[2].starts_with(&format!("-p --resume {now} --resume-session-at")),
        "{steps:?}"
    );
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
        fake.steps_restarted().await,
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
        fake.steps_restarted().await,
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
    // The first rewind's restart holds the lock until it ends (slow on a loaded runner).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while crate::fleet::claude::lock::take(sid).is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "the restart never ended"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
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
    assert_eq!(fake.steps_restarted().await.len(), 4);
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
        err.contains("does not end at the cut") && err.contains("Nothing was changed"),
        "{err}"
    );
    assert!(err.contains("started again"), "{err}");
}

#[tokio::test]
async fn a_failure_after_the_files_names_the_safety_ref_and_restarts_the_session() {
    let fake = Fake::new("done", true);
    let (sid, job) = (fake.sid.as_str(), fake.job.as_str());
    let mut cli = fake.cli();
    cli.env.insert("NO_CUT".into(), "1".into());
    let err = cli
        .rewind(sid, &req(&b::u(10), RewindMode::Both), &Gate::default())
        .await
        .unwrap_err();
    let err = format!("{err:#}");
    assert!(err.contains("The files were restored"), "{err}");
    let refs = crate::fleet::git::git_out(
        &fake.repo(),
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/pooltime",
        ],
    )
    .unwrap();
    let (name, commit) = refs.trim().split_once(' ').unwrap();
    assert!(err.contains(name) && err.contains(commit), "{err}");
    assert!(err.contains("the session was started again"), "{err}");
    assert_eq!(
        fake.steps_restarted().await.last().unwrap(),
        &format!("respawn {job}|ckpt=")
    );
}

#[tokio::test]
async fn a_failed_step_leaves_a_stopped_session_stopped_and_says_so() {
    let fake = Fake::new("done", false);
    let sid = fake.sid.as_str();
    let mut cli = fake.cli();
    cli.env.insert("NO_CUT".into(), "1".into());
    let err = format!(
        "{:#}",
        cli.rewind(
            sid,
            &req(&b::u(10), RewindMode::Conversation),
            &Gate::default()
        )
        .await
        .unwrap_err()
    );
    assert!(err.contains("stopped, as it was"), "{err}");
    assert!(!fake.steps().iter().any(|s| s.starts_with("respawn")));
}

#[tokio::test]
async fn ignored_files_are_kept_and_files_outside_the_checkout_are_flagged() {
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    let repo = fake.repo();
    let outside = tempfile::tempdir().unwrap();
    let out_file = outside.path().canonicalize().unwrap().join("outside.txt");
    std::fs::write(repo.join(".gitignore"), ".env.local\n").unwrap();
    std::fs::write(repo.join(".env.local"), "local=1").unwrap();
    std::fs::write(&out_file, "o").unwrap();
    // Both were first touched during prompt 10's turn: a restore to it deletes them.
    let none = json!({"backupFileName": null, "version": 1});
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(fake.transcript())
        .unwrap();
    for path in [".env.local".to_owned(), out_file.display().to_string()] {
        let row = json!({"type": "file-history-delta", "snapshotMessageId": b::u(10), "trackingPath": path, "backup": none});
        std::io::Write::write_all(&mut f, format!("{row}\n").as_bytes()).unwrap();
    }
    let pts = fake
        .cli()
        .rewind_points(sid, &Gate::default())
        .await
        .unwrap();
    let out_path = out_file.display().to_string();
    assert!(pts.points[1].files.contains(&".env.local".to_owned()));
    assert_eq!(pts.points[1].uncovered, std::slice::from_ref(&out_path));
    let mut dry = req(&b::u(10), RewindMode::Code);
    dry.dry_run = true;
    let out = fake
        .cli()
        .rewind(sid, &dry, &Gate::default())
        .await
        .unwrap();
    assert_eq!(out.uncovered, std::slice::from_ref(&out_path));
    let out = fake
        .cli()
        .rewind(sid, &req(&b::u(10), RewindMode::Code), &Gate::default())
        .await
        .unwrap();
    let r = out.safety_ref.unwrap();
    assert_eq!(
        crate::fleet::git::git_out(&repo, &["show", &format!("{r}:.env.local")]).unwrap(),
        "local=1",
        "the ignored file is in the safety ref"
    );
    assert_eq!(out.uncovered, [out_path]);
}

#[tokio::test]
async fn a_dry_run_of_a_busy_session_needs_no_force() {
    let fake = Fake::new("working", true);
    let sid = fake.sid.as_str();
    let mut r = req(&b::u(10), RewindMode::Both);
    r.dry_run = true;
    let out = fake.cli().rewind(sid, &r, &Gate::default()).await.unwrap();
    assert!(out.dry_run && !out.delete.is_empty());
    assert!(fake.steps().is_empty());
}

#[tokio::test]
async fn prompts_from_before_a_compaction_cannot_be_rewound_to() {
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    let rows = vec![
        json!({"type": "system", "subtype": "compact_boundary", "uuid": b::u(30), "parentUuid": null, "logicalParentUuid": b::u(14), "isSidechain": false}),
        {
            let mut s = b::prompt(31, Some(30), "This session is being continued");
            s["isCompactSummary"] = json!(true);
            s
        },
        history(
            "file-history-snapshot",
            json!({"messageId": b::u(40), "snapshot": {"messageId": b::u(40), "trackedFileBackups": {}}}),
        ),
        b::prompt(40, Some(31), "after the compaction"),
        b::text(41, 40, "m9", "ok"),
    ];
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(fake.transcript())
        .unwrap();
    std::io::Write::write_all(&mut f, b::jsonl(&rows).as_bytes()).unwrap();
    let pts = fake
        .cli()
        .rewind_points(sid, &Gate::default())
        .await
        .unwrap();
    let p = &pts.points;
    assert_eq!(p.len(), 3);
    for old in &p[..2] {
        assert!(!old.conversation && !old.code, "{old:?}");
        assert!(old
            .conversation_unavailable
            .as_deref()
            .unwrap()
            .contains("compacted"));
        assert!(old
            .code_unavailable
            .as_deref()
            .unwrap()
            .contains("compacted"));
    }
    assert!(p[2].conversation && p[2].code);
    let err = fake
        .cli()
        .rewind(sid, &req(&b::u(10), RewindMode::Code), &Gate::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("compacted"), "{err}");
    assert!(fake.steps().is_empty(), "refused before the stop");
}

#[test]
fn only_not_a_repository_means_no_checkout() {
    assert!(not_a_repo(
        "fatal: not a git repository (or any of the parent directories): .git"
    ));
    assert!(!not_a_repo(
        "fatal: detected dubious ownership in repository at '/x'"
    ));
    assert!(!not_a_repo(
        "fatal: not a git repository: /x/.git/worktrees/gone"
    ));
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(checkout_top(dir.path()).unwrap(), None);
    // A .git file pointing nowhere is a broken checkout, not "no checkout".
    std::fs::write(
        dir.path().join(".git"),
        "gitdir: /nonexistent/pooltime-test\n",
    )
    .unwrap();
    assert!(checkout_top(dir.path()).is_err());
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
    // The reply waits for the rewind, its restart included: the restart it starts itself (no
    // service here, so it queues the text and restarts the session) comes after the rewind's
    // restart has finished.
    fake.cli().reply_session(sid, "carry on").await.unwrap();
    rewind.await.unwrap().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let log = || {
        std::fs::read_to_string(fake.dir.path().join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.split_once('|').map_or(l, |(_, r)| r).to_owned())
            .collect::<Vec<_>>()
    };
    while log().iter().filter(|s| s.starts_with("respawn ")).count() < 2 {
        assert!(std::time::Instant::now() < deadline, "{:?}", log());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let calls = log();
    let files_done = calls
        .iter()
        .position(|s| s.starts_with("rewind-files-done"))
        .unwrap();
    let rewind_restart = calls
        .iter()
        .position(|s| s.starts_with("respawn "))
        .unwrap();
    let rewind_restarted = calls
        .iter()
        .position(|s| s.starts_with("respawn-done"))
        .unwrap();
    let reply_restart = calls
        .iter()
        .rposition(|s| s.starts_with("respawn "))
        .unwrap();
    assert!(
        files_done < rewind_restart
            && rewind_restart < rewind_restarted
            && rewind_restarted < reply_restart,
        "{calls:?}"
    );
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

/// A fake background service on `sock`. `has` says the job is there once the file `respawning`
/// exists (the fake's respawn makes it), or is unknown with `None` (a service without `has`);
/// replies are answered with `reply`.
struct Service {
    /// The texts of the replies it was sent.
    replies: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// How many times it was asked `has`.
    asked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

fn fake_service(sock: &Path, respawning: Option<PathBuf>, reply: serde_json::Value) -> Service {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let service = Service {
        replies: Default::default(),
        asked: Default::default(),
    };
    let listener = tokio::net::UnixListener::bind(sock).unwrap();
    let (seen, asked) = (service.replies.clone(), service.asked.clone());
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            if tokio::io::BufReader::new(read)
                .read_line(&mut line)
                .await
                .is_err()
            {
                continue;
            }
            let req: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
            let unknown = json!({"ok": false, "code": "EUNKNOWN", "error": "malformed request"});
            let answer = match req["op"].as_str() {
                Some("has") => {
                    asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    match &respawning {
                        Some(file) => {
                            let up = file.exists();
                            json!({"ok": true, "op": "has", "present": up, "alive": up, "ready": false})
                        }
                        None => unknown,
                    }
                }
                Some("reply") => {
                    seen.lock()
                        .unwrap()
                        .push(req["text"].as_str().unwrap_or("").to_owned());
                    reply.clone()
                }
                _ => unknown,
            };
            let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
        }
    });
    service
}

fn calls(fake: &Fake) -> Vec<String> {
    std::fs::read_to_string(fake.dir.path().join("calls.log"))
        .unwrap_or_default()
        .lines()
        .map(|l| l.split_once('|').map_or(l, |(_, r)| r).to_owned())
        .collect()
}

async fn wait_for_respawn_done(fake: &Fake) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !calls(fake).iter().any(|c| c.starts_with("respawn-done")) {
        assert!(std::time::Instant::now() < deadline, "{:?}", calls(fake));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_reply_during_a_slow_restart_goes_to_the_new_worker() {
    let fake = Fake::new("done", true);
    let (sid, job) = (fake.sid.as_str(), fake.job.as_str());
    let sock = fake.dir.path().join("d.sock");
    let service = fake_service(
        &sock,
        Some(fake.dir.path().join("respawning")),
        json!({"ok": true, "op": "reply"}),
    );
    let mut cli = fake.cli();
    cli.env.insert("SLOW_RESPAWN".into(), "5".into());
    cli.set_control_socket(sock);
    let out = cli
        .rewind(sid, &req(&b::u(10), RewindMode::Code), &Gate::default())
        .await
        .unwrap();
    assert!(out.restarted);
    // The service has the new worker while `claude respawn` still runs: the reply is let
    // through to it, instead of waiting out the respawn (or failing after the lock's wait).
    cli.reply_session(sid, "carry on").await.unwrap();
    assert!(
        !calls(&fake).iter().any(|c| c.starts_with("respawn-done")),
        "the reply waited for the whole respawn: {:?}",
        calls(&fake)
    );
    assert_eq!(*service.replies.lock().unwrap(), ["carry on"]);
    wait_for_respawn_done(&fake).await;
    // One restart only, and nothing queued for a second one.
    let restarts = calls(&fake)
        .iter()
        .filter(|c| c.starts_with("respawn "))
        .count();
    assert_eq!(restarts, 1, "{:?}", calls(&fake));
    let state = std::fs::read_to_string(
        fake.dir
            .path()
            .join("cfg/jobs")
            .join(job)
            .join("state.json"),
    )
    .unwrap();
    assert!(!state.contains("queuedPrompt"), "{state}");
}

#[tokio::test]
async fn without_the_service_a_reply_waits_for_the_whole_restart() {
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    // A service that can't say whether it has the worker (no `has`): asked once, not again.
    let sock = fake.dir.path().join("d.sock");
    let service = fake_service(&sock, None, json!({"ok": true, "op": "reply"}));
    let mut cli = fake.cli();
    cli.env.insert("SLOW_RESPAWN".into(), "1".into());
    cli.set_control_socket(sock);
    cli.rewind(sid, &req(&b::u(10), RewindMode::Code), &Gate::default())
        .await
        .unwrap();
    cli.reply_session(sid, "carry on").await.unwrap();
    // The reply got the lock only once the respawn had ended.
    let log = calls(&fake);
    assert!(log.iter().any(|c| c.starts_with("respawn-done")), "{log:?}");
    assert_eq!(
        service.asked.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "asked again after it could not say"
    );
    assert_eq!(*service.replies.lock().unwrap(), ["carry on"]);
}

#[tokio::test]
async fn a_reply_behind_a_rewind_and_a_restart_answers_within_its_deadline() {
    let fake = Fake::new("done", true);
    let sid = fake.sid.as_str();
    let sock = fake.dir.path().join("d.sock");
    let service = fake_service(
        &sock,
        None,
        json!({"ok": false, "code": "ERESPAWNING", "error": "the session is restarting"}),
    );
    let mut cli = fake.cli();
    cli.set_control_socket(sock);
    // A rewind holds the lock for a while, then the session stays restarting.
    let held = crate::fleet::claude::lock::take(sid).unwrap();
    let hold = std::time::Duration::from_millis(700);
    tokio::spawn(async move {
        tokio::time::sleep(hold).await;
        drop(held);
    });
    let budget = std::time::Duration::from_secs(2);
    let started = std::time::Instant::now();
    let err = cli
        .reply_session_within(sid, "carry on", None, false, budget)
        .await
        .unwrap_err()
        .to_string();
    let took = started.elapsed();
    assert!(
        took >= hold && took <= budget + std::time::Duration::from_millis(200),
        "{took:?}"
    );
    assert!(err.contains("restarting"), "{err}");
    assert!(!service.replies.lock().unwrap().is_empty(), "it tried");
}

#[tokio::test]
async fn a_safety_ref_that_fails_after_the_stop_changes_nothing_and_restarts() {
    let fake = Fake::new("done", true);
    let (sid, job) = (fake.sid.as_str(), fake.job.as_str());
    // A file where the refs/pooltime folder would go: the ref can't be created.
    std::fs::write(fake.repo().join(".git/refs/pooltime"), "not a folder").unwrap();
    let err = fake
        .cli()
        .rewind(sid, &req(&b::u(10), RewindMode::Both), &Gate::default())
        .await
        .unwrap_err();
    let err = format!("{err:#}");
    assert!(err.contains("Nothing was changed"), "{err}");
    assert!(err.contains("safety ref"), "{err}");
    assert!(err.contains("the session was started again"), "{err}");
    let steps = fake.steps_restarted().await;
    assert_eq!(
        steps,
        [format!("stop {job}|ckpt="), format!("respawn {job}|ckpt=")],
        "no flag ran"
    );
    assert_eq!(
        std::fs::read_to_string(fake.repo().join("a.txt")).unwrap(),
        "two"
    );
}

#[test]
fn a_file_named_like_pathspec_magic_is_kept_as_itself() {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(crate::fleet::git::git(dir.path(), args)
            .unwrap()
            .status
            .success())
    };
    git(&["init", "-q"]);
    std::fs::write(dir.path().join(".gitignore"), ":foo\n*.star\n").unwrap();
    std::fs::write(dir.path().join(":foo"), "colon").unwrap();
    std::fs::write(dir.path().join("*.star"), "star").unwrap();
    let files = [":foo".to_owned(), "*.star".to_owned()];
    let (r, _) = safety_ref(dir.path(), dir.path(), OTHER_SID, &files)
        .unwrap()
        .unwrap();
    let show = |path: &str| {
        crate::fleet::git::git_out(dir.path(), &["show", &format!("{r}:{path}")]).unwrap()
    };
    assert_eq!(show(":foo"), "colon");
    assert_eq!(show("*.star"), "star");
}

#[test]
fn files_left_out_of_a_snapshot_are_names_not_patterns() {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(crate::fleet::git::git(dir.path(), args)
            .unwrap()
            .status
            .success())
    };
    git(&["init", "-q"]);
    std::fs::write(dir.path().join("creds[1].yml"), "left out").unwrap();
    std::fs::write(dir.path().join("creds1.yml"), "kept").unwrap();
    let (_, c) = snapshot_ref_leaving(
        dir.path(),
        dir.path(),
        "refs/pooltime/test/leave",
        "test",
        &[],
        &["creds[1].yml".to_owned()],
    )
    .unwrap()
    .unwrap();
    let listed = crate::fleet::git::git_out(dir.path(), &["ls-tree", "--name-only", &c]).unwrap();
    assert_eq!(listed.trim(), "creds1.yml");
}

#[test]
fn any_number_of_files_can_be_left_out() {
    let dir = tempfile::tempdir().unwrap();
    assert!(crate::fleet::git::git(dir.path(), &["init", "-q"])
        .unwrap()
        .status
        .success());
    // Longer in all than a command line may be.
    let names: Vec<String> = (0..12_000)
        .map(|i| format!("held/{i:05}-{}.pem", "n".repeat(100)))
        .collect();
    std::fs::create_dir(dir.path().join("held")).unwrap();
    for n in &names {
        std::fs::write(dir.path().join(n), "x").unwrap();
    }
    std::fs::write(dir.path().join("kept.txt"), "k").unwrap();
    let name = "refs/pooltime/test/many";
    let (_, c) = snapshot_ref_leaving(dir.path(), dir.path(), name, "test", &[], &names)
        .unwrap()
        .unwrap();
    let args = ["ls-tree", "-r", "--name-only", &c];
    let listed = crate::fleet::git::git_out(dir.path(), &args).unwrap();
    assert_eq!(listed.trim(), "kept.txt");
}

#[test]
fn the_safety_ref_is_skipped_outside_git_and_on_a_clean_tree() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(checkout_top(dir.path()).unwrap(), None);
    let git = |args: &[&str]| {
        assert!(crate::fleet::git::git(dir.path(), args)
            .unwrap()
            .status
            .success())
    };
    git(&["init", "-q"]);
    // No commit yet, but a file: kept with no parent.
    std::fs::write(dir.path().join("new.txt"), "n").unwrap();
    let (r, _) = safety_ref(dir.path(), dir.path(), OTHER_SID, &[])
        .unwrap()
        .unwrap();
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
        safety_ref(dir.path(), dir.path(), OTHER_SID, &[]).unwrap(),
        None,
        "clean: HEAD is the safety"
    );
    // Two rewinds in a row each get their own ref; none is ever moved.
    std::fs::write(dir.path().join("new.txt"), "changed").unwrap();
    let (a, _) = safety_ref(dir.path(), dir.path(), OTHER_SID, &[])
        .unwrap()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let (b, _) = safety_ref(dir.path(), dir.path(), OTHER_SID, &[])
        .unwrap()
        .unwrap();
    assert_ne!(a, b);
    assert!(safety_ref(dir.path(), dir.path(), "--bad", &[]).is_err());
}

#[tokio::test]
async fn a_reply_found_by_a_leftover_job_file_is_sent_to_the_listed_job() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let fake = Fake::new("working", true);
    let (sid, job) = (fake.sid.as_str(), fake.job.as_str());
    let cfg = fake.dir.path().join("cfg/jobs");
    // A leftover folder names the session; the live job's own file has lost its session id.
    std::fs::create_dir_all(cfg.join("0ld0ld00")).unwrap();
    std::fs::write(
        cfg.join("0ld0ld00/state.json"),
        json!({"sessionId": sid}).to_string(),
    )
    .unwrap();
    std::fs::write(
        cfg.join(job).join("state.json"),
        json!({"name": "n"}).to_string(),
    )
    .unwrap();
    let sock = fake.dir.path().join("d.sock");
    let listener = tokio::net::UnixListener::bind(&sock).unwrap();
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = asked.clone();
    let live = job.to_owned();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            let _ = tokio::io::BufReader::new(read).read_line(&mut line).await;
            let req: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
            let short = req["short"].as_str().unwrap_or("").to_owned();
            let answer = if short == live {
                json!({"ok": true, "op": "reply"})
            } else {
                json!({"ok": false, "code": "ENOJOB", "error": "no such job"})
            };
            seen.lock().unwrap().push(short);
            let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
        }
    });
    let mut cli = fake.cli();
    cli.set_control_socket(sock);
    cli.reply_session(sid, "carry on").await.unwrap();
    assert_eq!(*asked.lock().unwrap(), ["0ld0ld00", job]);
    // Sent to the live job: nothing queued, nothing restarted.
    assert!(!calls(&fake).iter().any(|c| c.starts_with("respawn")));
    assert!(!std::fs::read_to_string(cfg.join("0ld0ld00/state.json"))
        .unwrap()
        .contains("queuedPrompt"));
}

#[tokio::test]
async fn a_reply_finds_its_job_without_starting_claude() {
    let fake = Fake::new("working", true);
    let sid = fake.sid.as_str();
    let sock = fake.dir.path().join("d.sock");
    let service = fake_service(&sock, None, json!({"ok": true, "op": "reply"}));
    let mut cli = fake.cli();
    cli.set_control_socket(sock);
    cli.reply_session(sid, "carry on").await.unwrap();
    assert!(calls(&fake).is_empty(), "{:?}", calls(&fake));
    assert_eq!(*service.replies.lock().unwrap(), ["carry on"]);
}

#[test]
fn an_edit_in_the_same_second_as_the_last_add_is_kept() {
    // Git trusts a cached index entry whose stat matches only when the index is newer than the
    // file. Pin the file and the index to one instant (and ignore ctime) so the entry is "racily
    // clean": the safety ref must still see the new content, not the cached "one".
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(crate::fleet::git::git(dir.path(), args)
            .unwrap()
            .status
            .success())
    };
    let pin = |path: &std::path::Path, at: std::time::SystemTime| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    };
    let t0 = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
    let a = dir.path().join("a.txt");
    git(&["init", "-q"]);
    git(&["config", "core.trustctime", "false"]);
    std::fs::write(&a, "one").unwrap();
    pin(&a, t0);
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
    std::fs::write(&a, "two").unwrap();
    pin(&a, t0);
    pin(&dir.path().join(".git/index"), t0);
    let (r, _) = safety_ref(dir.path(), dir.path(), OTHER_SID, &[])
        .unwrap()
        .unwrap();
    assert_eq!(
        crate::fleet::git::git_out(dir.path(), &["show", &format!("{r}:a.txt")]).unwrap(),
        "two"
    );
}

#[test]
fn a_staged_file_git_was_told_to_pass_over_can_be_left_out() {
    use crate::fleet::git::git;
    for flag in ["--skip-worktree", "--assume-unchanged"] {
        let dir = tempfile::tempdir().unwrap();
        let ok = |args: &[&str]| assert!(git(dir.path(), args).unwrap().status.success());
        ok(&["init", "-q"]);
        for f in ["held.txt", "kept.txt"] {
            std::fs::write(dir.path().join(f), "x").unwrap();
        }
        ok(&["add", "held.txt"]);
        ok(&["update-index", flag, "held.txt"]);
        // One the index doesn't have goes with it.
        std::fs::write(dir.path().join("new.txt"), "x").unwrap();
        let name = "refs/pooltime/test/flag";
        let leave = ["held.txt".to_owned(), "new.txt".to_owned()];
        let (_, c) = snapshot_ref_leaving(dir.path(), dir.path(), name, "test", &[], &leave)
            .expect(flag)
            .unwrap();
        let args = ["ls-tree", "-r", "--name-only", &c];
        let listed = crate::fleet::git::git_out(dir.path(), &args).unwrap();
        assert_eq!(listed.trim(), "kept.txt", "{flag}");
    }
}
